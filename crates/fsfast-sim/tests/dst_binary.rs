//! Runs the `dst` executable (with the libc interposer linked in): the
//! canary table with the interposer, a self-check including the
//! cross-process replay, and a short seeded run.

use std::process::Command;

fn dst(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run dst");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn canaries_with_interposer() {
    let (ok, text) = dst(&["canaries"]);
    assert!(ok, "{text}");
    assert!(text.contains("interposer true"), "{text}");
}

#[test]
fn selfcheck_with_interposer() {
    let (ok, text) = dst(&["selfcheck", "--seeds", "2"]);
    assert!(ok, "{text}");
}

#[test]
fn run_and_replay() {
    let (ok, text) = dst(&["run", "--world", "all", "--seeds", "20", "--jobs", "2"]);
    assert!(ok, "{text}");
    let (ok, a) = dst(&[
        "replay",
        "--world",
        "memory",
        "--seed",
        "0x2a",
        "--hash-only",
    ]);
    assert!(ok, "{a}");
    let (_, b) = dst(&["replay", "--world", "memory", "--seed", "42", "--hash-only"]);
    assert_eq!(a, b);
    assert!(a.starts_with("hash 0x"), "{a}");
    let (ok, full) = dst(&["replay", "--world", "memory", "--seed", "42"]);
    assert!(ok, "{full}");
    assert!(full.contains("OpStart") && full.contains("PASS"), "{full}");
}
