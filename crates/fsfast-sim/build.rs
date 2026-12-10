//! 1. Export the libc interposer's symbols from the `dst` binary's dynamic
//!    symbol table, so lookups through `dlsym(RTLD_DEFAULT, ...)` (std's and
//!    getrandom's way to find `getrandom`) resolve to the overrides in
//!    src/bin/dst/interpose.rs. Direct calls (std's `clock_gettime`) bind to
//!    them at link time anyway. Linux only. The same flags go to integration
//!    tests: tests/spike_wire.rs links the same overrides (the other test
//!    binaries define none of these symbols, and the flag is then inert).
//!
//! 2. Generate the shuttle model of `fsfast-engine`'s `ElasticSemaphore`
//!    (Phase 0 spike 2, tests/spike_shuttle.rs): the production source of
//!    crates/fsfast-engine/src/elastic.rs with its two imports pointed at
//!    shuttle's atomics and a tokio-semantics semaphore built on shuttle,
//!    plus one mutant that the model must catch. Nothing else uses the
//!    generated files; if the source no longer matches the rewrite, the
//!    generated file is a `compile_error!` and only that test fails to build.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        for sym in ["clock_gettime", "getrandom", "getentropy"] {
            println!("cargo:rustc-link-arg-bin=dst=-Wl,--export-dynamic-symbol={sym}");
            println!("cargo:rustc-link-arg-tests=-Wl,--export-dynamic-symbol={sym}");
        }
    }
    shuttle_model();
}

/// One textual rewrite: `from` must occur exactly once.
struct Rewrite {
    from: &'static str,
    to: &'static str,
}

const IMPORTS: [Rewrite; 2] = [
    Rewrite {
        from: "use std::sync::atomic::{AtomicUsize, Ordering};",
        to: "use shuttle::sync::atomic::{AtomicUsize, Ordering};",
    },
    Rewrite {
        from: "use tokio::sync::Semaphore;",
        to: "use super::semaphore::Semaphore;",
    },
];

/// The mutant: `reconcile` drops the excess it forgot when another thread
/// repaid the debt concurrently (permits leak; capacity silently shrinks).
const MUTANT: Rewrite = Rewrite {
    from: "self.sem.add_permits(got - paid);",
    to: "let _ = (got, paid); // MUTANT: excess not returned",
};

fn rewrite(src: &str, rules: &[&Rewrite]) -> Result<String, String> {
    // Production tests stay out of the model; inner doc comments are not
    // allowed in an `include!`d file.
    let body = src.split("#[cfg(test)]").next().unwrap_or(src);
    let mut out = body.replace("//!", "//");
    for r in rules {
        match out.matches(r.from).count() {
            1 => out = out.replace(r.from, r.to),
            n => {
                return Err(format!(
                    "expected `{}` once in elastic.rs, found {n}",
                    r.from
                ));
            }
        }
    }
    Ok(out)
}

fn shuttle_model() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let src_path = Path::new(&manifest).join("../fsfast-engine/src/elastic.rs");
    println!("cargo:rerun-if-changed={}", src_path.display());
    let out_dir = std::env::var("OUT_DIR").unwrap_or_default();
    let src = std::fs::read_to_string(&src_path)
        .map_err(|e| format!("cannot read {}: {e}", src_path.display()));
    let plain: Vec<&Rewrite> = IMPORTS.iter().collect();
    let mut mutant = plain.clone();
    mutant.push(&MUTANT);
    for (name, rules) in [("elastic_model.rs", &plain), ("elastic_mutant.rs", &mutant)] {
        let text = match src
            .as_deref()
            .map_err(Clone::clone)
            .and_then(|s| rewrite(s, rules))
        {
            Ok(t) => t,
            Err(e) => format!(
                "compile_error!({:?});\n",
                format!("shuttle model of ElasticSemaphore: {e} (update fsfast-sim/build.rs)")
            ),
        };
        let path = Path::new(&out_dir).join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, text).expect("write the generated model");
        }
    }
}
