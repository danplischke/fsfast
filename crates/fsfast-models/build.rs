//! Generate the model sources (docs/dst/concurrency.md).
//!
//! For each checker (`loom`, `shuttle`) and each variant (`base` plus one
//! per planted mutant), copy the production sources of fsfast-engine's pure
//! state machines into `OUT_DIR`:
//!
//! * `src/elastic.rs` (debt accounting over a semaphore),
//! * `src/sm/window.rs` (AIMD limit/epoch/success CAS loops),
//! * `src/sm/budget.rs` (memory budget accounting, resize, resize-aware wait),
//! * `src/sm/upload.rs` (part-uploader scheduling policy),
//! * fsfast-core's `src/stream/ready.rs` (which futures of a set were woken),
//!
//! with their `use` lines pointed at the checker's primitives
//! (`crate::<checker>_rt`), the production tests cut off, inner doc comments
//! turned into plain comments (not allowed in an `include!`d file) and
//! `pub(crate)` widened to `pub` (the model tests are integration tests).
//! A mutant variant additionally applies one textual change to one file.
//!
//! Every rewrite and every mutant must match exactly once. Otherwise the
//! generated file is a `compile_error!` naming the rule, so a production
//! change breaks the models loudly instead of silently testing stale code:
//! update the rule here (and the mutant table in docs/dst/concurrency.md).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// One production file and the imports to rewrite (`{rt}` = checker).
struct Source {
    module: &'static str,
    path: &'static str,
    imports: &'static [(&'static str, &'static str)],
}

const SOURCES: &[Source] = &[
    Source {
        module: "elastic",
        path: "elastic.rs",
        imports: &[
            (
                "use std::sync::atomic::{AtomicUsize, Ordering};",
                "use crate::{rt}_rt::atomic::{AtomicUsize, Ordering};",
            ),
            (
                "use tokio::sync::Semaphore;",
                "use crate::{rt}_rt::Semaphore;",
            ),
        ],
    },
    Source {
        module: "window",
        path: "sm/window.rs",
        imports: &[(
            "use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};",
            "use crate::{rt}_rt::atomic::{AtomicU64, AtomicUsize, Ordering};",
        )],
    },
    Source {
        module: "budget",
        path: "sm/budget.rs",
        imports: &[
            (
                "use std::sync::atomic::{AtomicUsize, Ordering};",
                "use crate::{rt}_rt::atomic::{AtomicUsize, Ordering};",
            ),
            ("use parking_lot::Mutex;", "use crate::{rt}_rt::Mutex;"),
            ("use tokio::sync::Notify;", "use crate::{rt}_rt::Notify;"),
            (
                "use crate::elastic::{ElasticSemaphore, MAX_PERMITS};",
                "use super::elastic::{ElasticSemaphore, MAX_PERMITS};",
            ),
        ],
    },
    Source {
        module: "upload",
        path: "sm/upload.rs",
        imports: &[],
    },
    // The ready queue of `fsfast_core::stream::FuturesUnordered`.
    Source {
        module: "stream_ready",
        path: "../../fsfast-core/src/stream/ready.rs",
        imports: &[
            (
                "use std::sync::atomic::{AtomicBool, Ordering};",
                "use ::{rt}::sync::atomic::{AtomicBool, Ordering};",
            ),
            (
                "use std::sync::{Mutex, MutexGuard, PoisonError};",
                "use ::{rt}::sync::{Mutex, MutexGuard};\nuse std::sync::PoisonError;",
            ),
        ],
    },
];

/// A planted bug: in `module`, `from` (exactly once) becomes `to`.
struct Mutant {
    id: &'static str,
    module: &'static str,
    class: &'static str,
    what: &'static str,
    from: &'static str,
    to: &'static str,
}

const MUTANTS: &[Mutant] = &[
    Mutant {
        id: "lost_wakeup_resize",
        module: "budget",
        class: "lost wake-up",
        what: "resize wakes the waiters before it stores the new capacity: a waiter re-reads the old capacity, keeps its stale clamp and is never woken again",
        from: "            self.capacity.store(new, Ordering::Release);\n        }\n        self.resized.notify_waiters();",
        to: "            self.resized.notify_waiters(); // MUTANT: wake before the store\n            self.capacity.store(new, Ordering::Release);\n        }",
    },
    Mutant {
        id: "lost_wakeup_arm",
        module: "budget",
        class: "lost wake-up",
        what: "the waiter reads the capacity before it registers for resize notifications: a resize in between is missed",
        from: "            let resized = self.resized.notified();\n            tokio::pin!(resized);\n            resized.as_mut().enable();\n            let want = bytes.min(self.capacity());",
        to: "            let want = bytes.min(self.capacity()); // MUTANT: read before arming\n            let resized = self.resized.notified();\n            tokio::pin!(resized);\n            resized.as_mut().enable();",
    },
    Mutant {
        id: "permit_leak",
        module: "elastic",
        class: "permit leak",
        what: "try_acquire keeps the excess of a grant when debt appeared concurrently (between reconcile and repay) instead of handing it back",
        from: "                // Debt appeared concurrently: it takes precedence.\n                self.give(n as usize - paid);",
        to: "                // MUTANT: the excess is not handed back\n                let _ = paid;",
    },
    Mutant {
        id: "double_release",
        module: "elastic",
        class: "double release",
        what: "reconcile returns every forgotten permit when another thread repaid part of the debt concurrently, although part of them already repaid debt",
        from: "                self.sem.add_permits(got - paid);",
        to: "                self.sem.add_permits(got); // MUTANT: the repaid part released again",
    },
    Mutant {
        id: "budget_underflow",
        module: "elastic",
        class: "budget underflow",
        what: "repay reads the debt and subtracts it non-atomically (check-then-act): two concurrent releases both repay the same debt and the counter wraps below zero",
        from: "            match self.debt.compare_exchange_weak(\n                debt,\n                debt - pay,\n                Ordering::AcqRel,\n                Ordering::Acquire,\n            ) {\n                Ok(_) => return pay,\n                Err(actual) => debt = actual,\n            }",
        to: "            // MUTANT: check-then-act instead of a CAS\n            self.debt.fetch_sub(pay, Ordering::AcqRel);\n            if pay > 0 { return pay; }\n            debt = 0;",
    },
    Mutant {
        id: "resize_race",
        module: "budget",
        class: "budget underflow",
        what: "resize runs without its lock: two concurrent resizes read the same old capacity and the semaphore's permits no longer match the stored capacity",
        from: "            let _l = self.resize_lock.lock();",
        to: "            let _l = (); // MUTANT: no resize lock",
    },
    Mutant {
        id: "aimd_lost_update",
        module: "window",
        class: "permit leak (lost update)",
        what: "the decrease writes the new limit with a plain store instead of a CAS: an increase between the load and the store is lost while its permit stays in the semaphore",
        from: "            match self\n                .limit\n                .compare_exchange_weak(cur, new, Ordering::AcqRel, Ordering::Acquire)\n            {",
        to: "            // MUTANT: store instead of CAS\n            match {\n                self.limit.store(new, Ordering::Release);\n                Ok::<usize, usize>(cur)\n            } {",
    },
    Mutant {
        id: "aimd_set_limit_lost_update",
        module: "window",
        class: "permit leak (lost update)",
        what: "set_limit writes the target with a plain store instead of a CAS: a concurrent increase or decrease between its load and its store is lost, while the permit change that went with it stays applied, and the callback reports a stale delta",
        from: "            match self\n                .limit\n                .compare_exchange_weak(cur, target, Ordering::AcqRel, Ordering::Acquire)\n            {",
        to: "            // MUTANT: store instead of CAS\n            match {\n                self.limit.store(target, Ordering::Release);\n                Ok::<usize, usize>(cur)\n            } {",
    },
    Mutant {
        id: "aimd_double_grow",
        module: "window",
        class: "lost update (double increase)",
        what: "count_success resets the success counter with an unconditional swap instead of a CAS from the value it counted: two threads that both counted `s >= limit` both grow the limit (two increases for one window)",
        from: "                .compare_exchange(s, 0, Ordering::AcqRel, Ordering::Acquire)\n                .is_ok()",
        to: "                .swap(0, Ordering::AcqRel) // MUTANT: no CAS\n                < usize::MAX",
    },
    Mutant {
        id: "aimd_epoch_ignored",
        module: "window",
        class: "lost update (several decreases per epoch)",
        what: "decrease ignores the result of its epoch CAS, so every throttle of one epoch shrinks the limit again (planted in production by the p1-concurrency review)",
        from: "            .compare_exchange(epoch, epoch + 1, Ordering::AcqRel, Ordering::Acquire)\n            .is_err()\n        {",
        to: "            .compare_exchange(epoch, epoch + 1, Ordering::AcqRel, Ordering::Acquire)\n            .is_err()\n            && false // MUTANT: the epoch CAS result is ignored\n        {",
    },
    Mutant {
        id: "aimd_slow_start_uncapped",
        module: "window",
        class: "ceiling overrun (lost update)",
        what: "slow start grows the limit with a fetch_add instead of the bounded CAS of `increase`: two successes that both read a limit below the threshold or `max_limit` both grow it, past the threshold or the maximum (the user's `limit_per_host` ceiling)",
        from: "            self.increase(max_limit.min(self.slow_start_until), on_grow);",
        to: "            // MUTANT: unbounded growth\n            on_grow(self.limit.fetch_add(1, Ordering::AcqRel) + 1);",
    },
    Mutant {
        id: "aimd_slow_start_past_threshold",
        module: "window",
        class: "threshold overrun (stale read)",
        what: "slow start bounds its CAS by `max_limit` only: successes that all read a limit below the threshold each grow it, past the threshold (sequentially the threshold check alone stops at it, so only concurrent successes show it)",
        from: "            self.increase(max_limit.min(self.slow_start_until), on_grow);",
        to: "            self.increase(max_limit, on_grow); // MUTANT: threshold not a bound",
    },
    Mutant {
        id: "aimd_slow_start_forever",
        module: "window",
        class: "missed phase change",
        what: "slow start ignores the decrease epoch, so the limit keeps doubling after the endpoint signalled overload",
        from: "        if limit < self.slow_start_until && self.epoch() == 0 {",
        to: "        if limit < self.slow_start_until { // MUTANT: the first decrease does not end slow start",
    },
    Mutant {
        id: "budget_no_reclamp",
        module: "budget",
        class: "lost wake-up (stale clamp)",
        what: "a waiter woken by a resize never restarts with the new clamp, so after a shrink it keeps waiting for more bytes than the budget has (planted in production by the p1-concurrency review)",
        from: "                        if bytes.min(self.capacity()) != want {",
        to: "                        if false { // MUTANT: never re-clamps",
    },
    Mutant {
        id: "resize_store_unlocked",
        module: "budget",
        class: "lost update",
        what: "resize stores the new capacity after releasing its lock: two resizes adjust the permits in one order and store the capacities in the other (planted in production by the p1-concurrency review)",
        from: "            self.capacity.store(new, Ordering::Release);\n        }\n        self.resized.notify_waiters();",
        to: "        }\n        self.capacity.store(new, Ordering::Release); // MUTANT: after the lock\n        self.resized.notify_waiters();",
    },
    Mutant {
        id: "elastic_overtake",
        module: "elastic",
        class: "admission beyond capacity (overtakes debt)",
        what: "acquire keeps a grant it received while debt is outstanding instead of repaying the debt with it: an acquirer is admitted while the permits held already exceed a shrunk capacity (the accounting stays exact, so no end-state check sees it)",
        from: "            // A grant received while debt is outstanding repays it first.\n            let paid = self.repay(n as usize);",
        to: "            // MUTANT: a grant received while debt is outstanding is kept\n            let paid = 0;",
    },
    Mutant {
        id: "upload_force_busy",
        module: "upload",
        class: "over-commit bound",
        what: "reserve_step over-commits the budget while one of the upload's own parts is still in flight, so one upload can hold two forced parts at once",
        from: "    } else if in_flight == 0 {",
        to: "    } else if in_flight <= 1 { // MUTANT: over-commit with a part in flight",
    },
    Mutant {
        id: "upload_slot",
        module: "upload",
        class: "scheduling bound",
        what: "the uploader admits one part more than its concurrency (off by one in the slot check)",
        from: "    in_flight >= concurrency",
        to: "    in_flight > concurrency // MUTANT: off by one",
    },
    Mutant {
        id: "ready_park_races",
        module: "stream_ready",
        class: "lost wake-up",
        what: "park looks for entries and stores the task's waker in two critical sections: a wake-up in between is not seen and finds no waker",
        from: "        // Only the waker of the most recent poll is to be woken",
        to: "        drop(state); // MUTANT: the lock is given up in between\n        let mut state = self.lock();\n        // Only the waker of the most recent poll is to be woken",
    },
    Mutant {
        id: "ready_begin_store",
        module: "stream_ready",
        class: "lost wake-up (memory ordering)",
        what: "begin_poll clears the flag with a store instead of a swap: what a thread wrote before a wake-up that found the flag set need not be visible to the poll",
        from: "        self.queued.swap(false, Ordering::AcqRel);",
        to: "        self.queued.store(false, Ordering::Release); // MUTANT: no swap",
    },
    Mutant {
        id: "ready_begin_late",
        module: "stream_ready",
        class: "lost wake-up",
        what: "a wake-up sets the flag after it has queued the future: the poll in between clears a flag that is not set yet, and later wake-ups find it set with no entry",
        from: "        if !self.queued.swap(true, Ordering::AcqRel) {\n            self.queue.enqueue(Entry {\n                slot: self.slot,\n                key: self.key,\n            });\n        }",
        to: "        // MUTANT: the flag is set last\n        if !self.queued.load(Ordering::Acquire) {\n            self.queue.enqueue(Entry {\n                slot: self.slot,\n                key: self.key,\n            });\n            self.queued.store(true, Ordering::Release);\n        }",
    },
    Mutant {
        id: "ready_retire_reads",
        module: "stream_ready",
        class: "stale wake-up",
        what: "retire only looks whether the node is queued instead of marking it: a later wake-up queues a node whose future is done, and which may serve another by then",
        from: "        self.queued.swap(true, Ordering::AcqRel)\n",
        to: "        self.queued.load(Ordering::Acquire) // MUTANT: not marked\n",
    },
];

const CHECKERS: [&str; 2] = ["loom", "shuttle"];

fn transform(
    src: &str,
    rt: &str,
    src_rules: &Source,
    mutant: Option<&Mutant>,
) -> Result<String, String> {
    let body = match src.find("\n#[cfg(test)]\nmod tests") {
        Some(i) => &src[..i + 1],
        None => src,
    };
    let mut out = body.replace("//!", "//").replace("pub(crate) ", "pub ");
    for (from, to) in src_rules.imports {
        let to = to.replace("{rt}", rt);
        match out.matches(from).count() {
            1 => out = out.replace(from, &to),
            n => {
                return Err(format!(
                    "import `{from}` found {n} times in {}",
                    src_rules.path
                ));
            }
        }
    }
    if let Some(m) = mutant {
        match out.matches(m.from).count() {
            1 => out = out.replace(m.from, m.to),
            n => {
                return Err(format!(
                    "mutant `{}`: its text was found {n} times in {}",
                    m.id, src_rules.path
                ));
            }
        }
    }
    Ok(out)
}

fn write_if_changed(path: &Path, text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::write(path, text).expect("write a generated model file");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let engine = manifest.join("../fsfast-engine/src");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    let sources: Vec<(&Source, Result<String, String>)> = SOURCES
        .iter()
        .map(|s| {
            let p = engine.join(s.path);
            println!("cargo:rerun-if-changed={}", p.display());
            // A Windows checkout may have CRLF line endings
            // (`core.autocrlf`); the texts to replace are written with LF.
            let text = std::fs::read_to_string(&p)
                .map(|t| t.replace("\r\n", "\n"))
                .map_err(|e| format!("cannot read {}: {e}", p.display()));
            (s, text)
        })
        .collect();

    let mut tree = String::from("// Generated by crates/fsfast-models/build.rs.\n\n");
    let variants: Vec<Option<&Mutant>> = std::iter::once(None)
        .chain(MUTANTS.iter().map(Some))
        .collect();
    for rt in CHECKERS {
        let _ = writeln!(tree, "/// The models under {rt}.\npub mod under_{rt} {{");
        for v in &variants {
            let vname = v.map_or("base", |m| m.id);
            let doc = v.map_or_else(
                || "The production sources, unchanged.".to_string(),
                |m| format!("Mutant `{}` ({}): {}.", m.id, m.class, m.what),
            );
            let _ = writeln!(tree, "    #[doc = {doc:?}]\n    pub mod {vname} {{");
            for (s, text) in &sources {
                let m = v.filter(|m| m.module == s.module);
                let generated = text
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|t| transform(t, rt, s, m))
                    .unwrap_or_else(|e| {
                        format!(
                            "compile_error!({:?});\n",
                            format!("fsfast-models: {e} (update crates/fsfast-models/build.rs)")
                        )
                    });
                let file = format!("{rt}_{vname}_{}.rs", s.module);
                write_if_changed(&out_dir.join(&file), &generated);
                let _ = writeln!(
                    tree,
                    "        #[allow(dead_code, unused, clippy::all, clippy::pedantic)]\n        pub mod {} {{\n            include!(concat!(env!(\"OUT_DIR\"), \"/{file}\"));\n        }}",
                    s.module
                );
            }
            tree.push_str("    }\n");
        }
        tree.push_str("}\n\n");
    }
    // The mutant table, for the tests and the report.
    tree.push_str("/// Every planted mutant: `(id, file, class, what)`.\npub const MUTANTS: &[(&str, &str, &str, &str)] = &[\n");
    for m in MUTANTS {
        let path = SOURCES
            .iter()
            .find(|s| s.module == m.module)
            .map_or("?", |s| s.path);
        let _ = writeln!(
            tree,
            "    ({:?}, {:?}, {:?}, {:?}),",
            m.id, path, m.class, m.what
        );
    }
    tree.push_str("];\n");
    write_if_changed(&out_dir.join("models.rs"), &tree);
}
