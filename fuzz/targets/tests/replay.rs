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

use fsfast_fuzz_targets::{TARGETS, deflate, fuzz_dir, inputs, target};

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
    no_proxy,
    http_fields,
    h1_response,
    h1_body,
    h2_frames,
    h2_conn,
    hpack_decode,
    hpack_roundtrip,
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
    text_codecs,
    http_date,
    json,
    ftp_reply,
    ftp_mlsx,
    ftp_list,
    ftp_passive,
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

/// The target names in the `targets:` lines of the nightly workflow's
/// matrix.
fn workflow_targets(workflow: &str) -> Vec<String> {
    workflow
        .lines()
        .filter_map(|l| l.trim().strip_prefix("targets:"))
        // The matrix lines, not the `targets:` input of workflow_dispatch
        // (which has nothing after the colon).
        .flat_map(str::split_whitespace)
        .map(str::to_owned)
        .collect()
}

/// What the registry and the workflow disagree about: targets no matrix
/// group runs, names in the matrix that are no target, names listed twice.
fn workflow_mismatches(workflow: &str, registry: &[&str]) -> Vec<String> {
    let listed = workflow_targets(workflow);
    let mut wrong = Vec::new();
    for t in registry {
        match listed.iter().filter(|l| l == t).count() {
            0 => wrong.push(format!("target {t} is in no group of fuzz.yml")),
            1 => {}
            n => wrong.push(format!("target {t} is in fuzz.yml {n} times")),
        }
    }
    for l in &listed {
        if !registry.contains(&l.as_str()) {
            wrong.push(format!("fuzz.yml names {l}, which is no target"));
        }
    }
    wrong
}

/// The nightly job runs the targets its matrix names
/// (`.github/workflows/fuzz.yml`), not the registry: a target that is
/// added here and not there is built every night and never run.
#[test]
fn the_nightly_workflow_runs_every_target() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/fuzz.yml");
    let workflow = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let registry: Vec<&str> = TARGETS.iter().map(|(t, _)| *t).collect();
    let wrong = workflow_mismatches(&workflow, &registry);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // The check itself, on the same file with a name taken out and with a
    // name that does not exist.
    let without = workflow.replace(" deflate_ssh", "");
    assert_ne!(without, workflow);
    assert_eq!(
        workflow_mismatches(&without, &registry),
        ["target deflate_ssh is in no group of fuzz.yml"]
    );
    let renamed = workflow.replace(" deflate_ssh", " deflate_shh");
    assert_eq!(
        workflow_mismatches(&renamed, &registry),
        [
            "target deflate_ssh is in no group of fuzz.yml",
            "fuzz.yml names deflate_shh, which is no target"
        ]
    );
    let twice = workflow.replace(" deflate_ssh", " deflate_ssh deflate_ssh");
    assert_eq!(
        workflow_mismatches(&twice, &registry),
        ["target deflate_ssh is in fuzz.yml 2 times"]
    );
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

/// A gzip member with a minimal header around the raw DEFLATE stream
/// `body`, which decodes to `data`.
fn gzip_member(body: &[u8], data: &[u8]) -> Vec<u8> {
    [
        &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255][..],
        body,
        &fsfast_deflate::crc32(data).to_le_bytes(),
        &(data.len() as u32).to_le_bytes(),
    ]
    .concat()
}

/// The differential against flate2 must not report what is a documented
/// decision (found in review, not by the fuzzer): a dynamic block that
/// announces 31 distance codes is read by us and refused by flate2
/// wherever it stands. The allow-list used to look at the first block of a
/// raw or zlib stream only, so these inputs made the targets panic.
#[test]
fn hdist_31_is_allowed_in_any_block_and_any_container() {
    // An empty stored block, then the dynamic block with HDIST = 30 that
    // decodes to "A".
    let later_block = [
        0x00, 0x00, 0x00, 0xff, 0xff, 0x05, 0xde, 0x01, 0x09, 0x00, 0x00, 0x00, 0x00, 0x90, 0x6d,
        0xfe, 0x9f, 0xe2, 0x89,
    ];
    assert_eq!(
        fsfast_deflate::inflate(&later_block, 16),
        Ok((b"A".to_vec(), 19))
    );
    let raw = [&[0, 0, 7][..], &later_block].concat();
    run_quiet(deflate::deflate_inflate, &raw).expect("raw, second block");

    let zlib = [
        &[0, 0, 7, 0x78, 0x9c][..],
        &later_block,
        &fsfast_deflate::adler32(b"A").to_be_bytes(),
    ]
    .concat();
    run_quiet(deflate::deflate_zlib, &zlib).expect("zlib, second block");

    // In a gzip member, as the first block and as a later one, and in the
    // second member of a file.
    let first_block = &later_block[5..];
    for file in [
        gzip_member(first_block, b"A"),
        gzip_member(&later_block, b"A"),
        [
            fsfast_deflate::gzip::compress(b"first", fsfast_deflate::Level::DEFAULT),
            gzip_member(&later_block, b"A"),
        ]
        .concat(),
    ] {
        assert_eq!(
            fsfast_deflate::gzip::decompress(&file, 16).map(|o| o.len() % 5),
            Ok(1)
        );
        run_quiet(deflate::deflate_gzip, &[&[0, 0, 7][..], &file].concat()).expect("gzip");
    }
}

/// Zero padding after a gzip member is read by us (as by GNU gzip and
/// CPython) and refused by flate2. The differential compares the file
/// without its padding, so a padded file is not a finding, and what is
/// wrong with a padded file besides the padding still is one.
#[test]
fn gzip_zero_padding_is_not_a_finding() {
    use fsfast_deflate::{Level, gzip};
    let a = gzip::compress(b"hi", Level::DEFAULT);
    let b = gzip::compress(b"there", Level::DEFAULT);
    let zeros = [0u8; 512];
    for (head, parts) in [
        ([0, 0, 7], &[&a[..], &zeros][..]),
        ([0, 0, 7], &[&a, &zeros[..1]]),
        ([0, 0, 7], &[&a, &zeros[..5], &b]),
        // In pieces, so that the zeros are split over calls.
        ([3, 9, 7], &[&a, &zeros[..5], &b, &zeros[..7]]),
        // Errors on both sides: garbage after the padding, a cut member.
        ([3, 9, 7], &[&a, &zeros[..5], b"xyz, and no member"]),
        ([0, 0, 7], &[&a, &zeros[..5], &b[..b.len() - 1]]),
        ([0, 0, 7], &[&zeros[..5], &a]),
    ] {
        let input = [&head[..], &parts.concat()].concat();
        run_quiet(deflate::deflate_gzip, &input).expect("deflate_gzip");
    }
    assert_eq!(
        deflate::without_gzip_padding(&[&a[..], &zeros, &b, &zeros[..3]].concat()),
        [&a[..], &b].concat()
    );
    // Not padding: zeros before the first member, zeros inside a member
    // (the MTIME field of `b`), zeros after garbage.
    let kept = [&zeros[..4], &a, b"x", &zeros[..4]].concat();
    assert_eq!(deflate::without_gzip_padding(&kept), kept);
}
