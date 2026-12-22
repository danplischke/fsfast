//! Deterministic replay of the fuzz corpora and regressions on the pinned
//! stable toolchain.
//!
//! For every target, each file of `fuzz/corpus/<target>/` and
//! `fuzz/regressions/<target>/` is run through the target with the
//! bounded-allocation oracle armed. A file listed in
//! `fuzz/regressions/known-failures.txt` is an open finding: it must still
//! fail (so a fix is noticed and the entry removed); every other file must
//! pass. The nightly fuzz job adds new corpus entries; a crasher it finds
//! becomes a regression file plus a finding in `docs/dst/findings.md`.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Mutex;

use fsfast_fuzz_targets::{TARGETS, fuzz_dir, inputs, target};

fsfast_fuzz_targets::install_counting_allocator!();

/// Panic-hook swaps are process-global; tests run in parallel.
static HOOK: Mutex<()> = Mutex::new(());

/// `fuzz/regressions/known-failures.txt`: `<target>/<file> <finding id>`
/// per line, `#` comments.
fn known_failures() -> BTreeMap<String, String> {
    let path = fuzz_dir().join("regressions").join("known-failures.txt");
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut it = l.split_whitespace();
            let file = it.next().unwrap().to_owned();
            let id = it.next().unwrap_or("?").to_owned();
            (file, id)
        })
        .collect()
}

fn run_quiet(f: fn(&[u8]), data: &[u8]) -> Result<(), String> {
    let _g = HOOK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = catch_unwind(AssertUnwindSafe(|| f(data)));
    std::panic::set_hook(prev);
    r.map_err(|e| {
        e.downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| "non-string panic".into())
    })
}

fn replay(name: &str) {
    assert!(
        fsfast_fuzz_targets::alloc::installed(),
        "the counting allocator is not installed"
    );
    let f = target(name).expect("registered target");
    let known = known_failures();
    let mut failures = Vec::new();
    let mut n = 0;
    for kind in ["corpus", "regressions"] {
        for path in inputs(kind, name) {
            let data = std::fs::read(&path).unwrap();
            let rel = format!("{name}/{}", path.file_name().unwrap().to_string_lossy());
            n += 1;
            let r = run_quiet(f, &data);
            match (known.get(&rel), r) {
                (None, Ok(())) => {}
                (None, Err(msg)) => failures.push(format!("{kind}/{rel}: {msg}")),
                (Some(_), Err(_)) => {}
                (Some(id), Ok(())) => failures.push(format!(
                    "{kind}/{rel} ({id}) no longer fails: the finding looks fixed; remove it \
                     from fuzz/regressions/known-failures.txt"
                )),
            }
        }
    }
    println!("{name}: replayed {n} inputs");
    assert!(failures.is_empty(), "{name}:\n{}", failures.join("\n"));
}

macro_rules! replay_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                replay(stringify!($name));
            }
        )+

        #[test]
        fn every_target_has_a_replay_test() {
            let tested = [$(stringify!($name)),+];
            for (t, _) in TARGETS {
                assert!(tested.contains(t), "no replay test for target {t}");
            }
            assert_eq!(tested.len(), TARGETS.len());
        }
    };
}

replay_tests!(
    smb_frame,
    smb_message,
    smb_fscc,
    smb_auth,
    smb_transform,
    smb_roundtrip,
    sftp_packet,
    sftp_frames,
    sftp_roundtrip,
    s3_xml,
    azure_xml,
    gcs_json,
    http_links,
    http_headers,
    ssh_config,
    known_hosts,
    sftp_url,
    azure_connstr,
    aws_config,
    s3_paths,
    paths,
    cli_args,
    deflate_inflate,
    deflate_zlib,
    deflate_gzip,
    deflate_ssh,
    deflate_roundtrip,
    ssh_private_key,
    ssh_public_key,
    ssh_wire,
    ssh_kex,
    ssh_kex_dh,
    ssh_transport,
    ssh_transport_packets,
    ssh_auth,
    ssh_channel,
    ssh_agent,
    ssh_verify,
);

/// Every target has a corpus directory with at least one seed, and every
/// libFuzzer binary under `fuzz/fuzz_targets/` names a registered target.
#[test]
fn corpora_and_fuzz_binaries_match_the_registry() {
    for (t, _) in TARGETS {
        assert!(
            !inputs("corpus", t).is_empty(),
            "fuzz/corpus/{t}/ is empty (run gen-seeds)"
        );
        let bin = fuzz_dir().join("fuzz_targets").join(format!("{t}.rs"));
        assert!(bin.exists(), "missing libFuzzer binary {}", bin.display());
    }
    for e in std::fs::read_dir(fuzz_dir().join("fuzz_targets")).unwrap() {
        let p = e.unwrap().path();
        let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
        assert!(
            target(&stem).is_some(),
            "fuzz binary {stem} has no registered target"
        );
    }
    for (file, _) in known_failures() {
        let p = fuzz_dir().join("regressions").join(&file);
        assert!(
            Path::new(&p).exists(),
            "known failure {file} does not exist"
        );
    }
}

/// The oracle itself: an attacker-sized allocation is caught.
#[test]
fn allocation_oracle_catches_attacker_sized_buffers() {
    use fsfast_fuzz_targets::alloc::{Budget, check};
    let r = run_quiet(
        |d| {
            check("demo", d.len(), Budget::DEFAULT, || {
                let n = u32::from_le_bytes(d[..4].try_into().unwrap()) as usize;
                std::hint::black_box(Vec::<u8>::with_capacity(n));
                0
            })
        },
        &(64u32 << 20).to_le_bytes(),
    );
    assert!(r.unwrap_err().contains("bounded-allocation oracle"));
    // Proportional allocation passes.
    check("demo", 1000, Budget::DEFAULT, || {
        std::hint::black_box(vec![0u8; 100_000]);
        0
    });
}
