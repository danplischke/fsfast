//! The command line of `fsf`, pinned.
//!
//! These tests were written against the clap 4 definition before it was
//! replaced by the parser of `fsfast_cli::args` (docs/phases/
//! dependencies-plan.md, step 1.11) and passed against it first. They pin
//! what a command line means: the parsed structure for valid input, and for
//! invalid input the fact of rejection, the exit code and the stream. They
//! do not pin the wording of help and error texts.
//!
//! No specification defines this command line, so every test is tagged
//! `// spec: none`.

#![cfg(all(feature = "memory", feature = "local"))]

use std::ffi::OsString;
use std::process::{Command, Output};

use fsfast_cli::bench::BenchConfig;
use fsfast_cli::cli::{Cli, Cmd, parse_args};

/// A compact, exact rendering of a parsed command line: the command, then
/// every global setting that differs from its default.
fn render(c: &Cli) -> String {
    let mut s = match &c.command {
        Cmd::Bench { url, config } => format!("Bench {{ url: {url:?}{} }}", bench_diff(config)),
        other => format!("{other:?}"),
    };
    for (on, name) in [
        (c.test_services, "test-services"),
        (c.json, "json"),
        (c.stats, "stats"),
        (c.quiet, "quiet"),
    ] {
        if on {
            s.push_str(&format!(" +{name}"));
        }
    }
    if c.verbose != 0 {
        s.push_str(&format!(" verbose={}", c.verbose));
    }
    if let Some(p) = &c.record {
        s.push_str(&format!(" record={p:?}"));
    }
    for o in &c.opts {
        let scope = o.scope.map(|p| format!("{p}:")).unwrap_or_default();
        s.push_str(&format!(" opt[{scope}{}={:?}]", o.key, o.value));
    }
    s
}

/// The fields of a benchmark configuration that differ from the default.
fn bench_diff(c: &BenchConfig) -> String {
    let d = BenchConfig::default();
    let mut s = String::new();
    let mut put = |name: &str, differs: bool, value: String| {
        if differs {
            s.push_str(&format!(", {name}: {value}"));
        }
    };
    put(
        "workloads",
        c.workloads != d.workloads,
        format!("{:?}", c.workloads),
    );
    put("size", c.size != d.size, c.size.to_string());
    put(
        "file_size",
        c.file_size != d.file_size,
        c.file_size.to_string(),
    );
    put("count", c.count != d.count, c.count.to_string());
    put(
        "concurrency",
        c.concurrency != d.concurrency,
        c.concurrency.to_string(),
    );
    put(
        "io_concurrency",
        c.io_concurrency != d.io_concurrency,
        format!("{:?}", c.io_concurrency),
    );
    put(
        "block_size",
        c.block_size != d.block_size,
        format!("{:?}", c.block_size),
    );
    put(
        "range_size",
        c.range_size != d.range_size,
        c.range_size.to_string(),
    );
    put("ranges", c.ranges != d.ranges, c.ranges.to_string());
    put("dirs", c.dirs != d.dirs, format!("{:?}", c.dirs));
    put(
        "info_count",
        c.info_count != d.info_count,
        format!("{:?}", c.info_count),
    );
    put(
        "iterations",
        c.iterations != d.iterations,
        c.iterations.to_string(),
    );
    put("warmup", c.warmup != d.warmup, c.warmup.to_string());
    put("seed", c.seed != d.seed, c.seed.to_string());
    put("keep", c.keep != d.keep, c.keep.to_string());
    put("create", c.create != d.create, c.create.to_string());
    put("dest", c.dest != d.dest, format!("{:?}", c.dest));
    s
}

/// What the library makes of `fsf ARGS`: the rendering, or `REJECTED` for
/// anything that does not yield a command to run (usage error, invalid
/// value, help, version; the binary tests below tell those apart).
fn outcome(args: &[&str]) -> String {
    let mut v = vec!["fsf"];
    v.extend_from_slice(args);
    match parse_args(v) {
        Ok(c) => render(&c),
        Err(_) => "REJECTED".to_owned(),
    }
}

const REJECTED: &str = "REJECTED";

/// Check a table of `(arguments, expected outcome)` and report every row
/// that differs, not only the first.
#[track_caller]
fn check(cases: &[(&[&str], &str)]) {
    let mut bad = Vec::new();
    for (args, want) in cases {
        let got = outcome(args);
        if got != *want {
            bad.push(format!("fsf {args:?}\n   want {want}\n    got {got}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} differ:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

// ---- valid command lines ------------------------------------------------

// spec: none
// Pins the command line of fsf as it was with clap 4: every subcommand,
// with no option and with each of its own options.
#[test]
fn every_subcommand_and_each_of_its_options() {
    check(&[
        (&["ls", "x"], r#"Ls { url: "x", long: false }"#),
        (&["ls", "-l", "x"], r#"Ls { url: "x", long: true }"#),
        (&["ls", "--long", "x"], r#"Ls { url: "x", long: true }"#),
        (&["info", "s3://b/k"], r#"Info { url: "s3://b/k" }"#),
        (
            &["find", "x"],
            r#"Find { url: "x", maxdepth: None, withdirs: false, long: false }"#,
        ),
        (
            &["find", "x", "--maxdepth", "2"],
            r#"Find { url: "x", maxdepth: Some(2), withdirs: false, long: false }"#,
        ),
        (
            &["find", "x", "--withdirs"],
            r#"Find { url: "x", maxdepth: None, withdirs: true, long: false }"#,
        ),
        (
            &["find", "x", "-l"],
            r#"Find { url: "x", maxdepth: None, withdirs: false, long: true }"#,
        ),
        (
            &["find", "x", "--long"],
            r#"Find { url: "x", maxdepth: None, withdirs: false, long: true }"#,
        ),
        (&["cat", "x"], r#"Cat { url: "x", start: None, end: None }"#),
        (
            &["cat", "x", "--start", "5"],
            r#"Cat { url: "x", start: Some(5), end: None }"#,
        ),
        (
            &["cat", "x", "--end", "10"],
            r#"Cat { url: "x", start: None, end: Some(10) }"#,
        ),
        (
            &["cat", "x", "--start", "7", "--end", "7"],
            r#"Cat { url: "x", start: Some(7), end: Some(7) }"#,
        ),
        (
            &["cp", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: false, jobs: 8 }"#,
        ),
        (
            &["cp", "-r", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: true, jobs: 8 }"#,
        ),
        (
            &["cp", "--recursive", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: true, jobs: 8 }"#,
        ),
        (
            &["cp", "-j", "32", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: false, jobs: 32 }"#,
        ),
        (
            &["cp", "--jobs", "1", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: false, jobs: 1 }"#,
        ),
        (&["rm", "a"], r#"Rm { urls: ["a"], recursive: false }"#),
        (
            &["rm", "-r", "a", "b", "c"],
            r#"Rm { urls: ["a", "b", "c"], recursive: true }"#,
        ),
        (
            &["rm", "--recursive", "a"],
            r#"Rm { urls: ["a"], recursive: true }"#,
        ),
        (&["mkdir", "a"], r#"Mkdir { urls: ["a"], parents: false }"#),
        (
            &["mkdir", "-p", "a", "b"],
            r#"Mkdir { urls: ["a", "b"], parents: true }"#,
        ),
        (
            &["mkdir", "--parents", "a"],
            r#"Mkdir { urls: ["a"], parents: true }"#,
        ),
        (&["protocols"], "Protocols"),
        (&["bench", "memory://b"], r#"Bench { url: "memory://b" }"#),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: every option of
// `bench`, in its long and (where there is one) short form.
#[test]
fn every_bench_option() {
    check(&[
        (
            &["bench", "x", "--workloads", "W1,W6"],
            r#"Bench { url: "x", workloads: [W1, W6] }"#,
        ),
        (
            &["bench", "x", "-w", "w3"],
            r#"Bench { url: "x", workloads: [W3] }"#,
        ),
        (&["bench", "x", "-w", "all"], r#"Bench { url: "x" }"#),
        (
            &["bench", "x", "--size", "1MiB"],
            r#"Bench { url: "x", size: 1048576 }"#,
        ),
        (
            &["bench", "x", "--file-size", "1k"],
            r#"Bench { url: "x", file_size: 1024 }"#,
        ),
        (
            &["bench", "x", "--count", "10"],
            r#"Bench { url: "x", count: 10 }"#,
        ),
        (
            &["bench", "x", "--concurrency", "4"],
            r#"Bench { url: "x", concurrency: 4 }"#,
        ),
        (
            &["bench", "x", "-c", "5"],
            r#"Bench { url: "x", concurrency: 5 }"#,
        ),
        (
            &["bench", "x", "--io-concurrency", "2"],
            r#"Bench { url: "x", io_concurrency: Some(2) }"#,
        ),
        (
            &["bench", "x", "--block-size", "64KiB"],
            r#"Bench { url: "x", block_size: Some(65536) }"#,
        ),
        (
            &["bench", "x", "--range-size", "4k"],
            r#"Bench { url: "x", range_size: 4096 }"#,
        ),
        (
            &["bench", "x", "--ranges", "20"],
            r#"Bench { url: "x", ranges: 20 }"#,
        ),
        (
            &["bench", "x", "--dirs", "3"],
            r#"Bench { url: "x", dirs: Some(3) }"#,
        ),
        (
            &["bench", "x", "--info-count", "0"],
            r#"Bench { url: "x", info_count: Some(0) }"#,
        ),
        (
            &["bench", "x", "--iterations", "2"],
            r#"Bench { url: "x", iterations: 2 }"#,
        ),
        (
            &["bench", "x", "-n", "9"],
            r#"Bench { url: "x", iterations: 9 }"#,
        ),
        (
            &["bench", "x", "--warmup", "0"],
            r#"Bench { url: "x", warmup: 0 }"#,
        ),
        (
            &["bench", "x", "--seed", "7"],
            r#"Bench { url: "x", seed: 7 }"#,
        ),
        (
            &["bench", "x", "--dest", "/tmp/y"],
            r#"Bench { url: "x", dest: Some("/tmp/y") }"#,
        ),
        (
            &["bench", "x", "--keep"],
            r#"Bench { url: "x", keep: true }"#,
        ),
        (
            &["bench", "x", "--create"],
            r#"Bench { url: "x", create: true }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: the options that
// belong to the program are accepted before the subcommand and after it,
// in long and short form.
#[test]
fn program_options_before_and_after_the_subcommand() {
    check(&[
        (
            &["--json", "ls", "x"],
            r#"Ls { url: "x", long: false } +json"#,
        ),
        (
            &["ls", "x", "--json"],
            r#"Ls { url: "x", long: false } +json"#,
        ),
        (
            &["ls", "--json", "x"],
            r#"Ls { url: "x", long: false } +json"#,
        ),
        (
            &["--stats", "ls", "x"],
            r#"Ls { url: "x", long: false } +stats"#,
        ),
        (
            &["ls", "x", "--stats"],
            r#"Ls { url: "x", long: false } +stats"#,
        ),
        (
            &["--test-services", "ls", "x"],
            r#"Ls { url: "x", long: false } +test-services"#,
        ),
        (
            &["ls", "x", "--test-services"],
            r#"Ls { url: "x", long: false } +test-services"#,
        ),
        (&["-q", "ls", "x"], r#"Ls { url: "x", long: false } +quiet"#),
        (
            &["ls", "x", "--quiet"],
            r#"Ls { url: "x", long: false } +quiet"#,
        ),
        (
            &["-v", "ls", "x"],
            r#"Ls { url: "x", long: false } verbose=1"#,
        ),
        (
            &["ls", "x", "--verbose"],
            r#"Ls { url: "x", long: false } verbose=1"#,
        ),
        (
            &["ls", "x", "-vvv"],
            r#"Ls { url: "x", long: false } verbose=3"#,
        ),
        (
            &["--record", "t.jsonl", "ls", "x"],
            r#"Ls { url: "x", long: false } record="t.jsonl""#,
        ),
        (
            &["ls", "x", "--record", "t.jsonl"],
            r#"Ls { url: "x", long: false } record="t.jsonl""#,
        ),
        (
            &["--opt", "key=a", "ls", "x"],
            r#"Ls { url: "x", long: false } opt[key=Str("a")]"#,
        ),
        (
            &["ls", "x", "-o", "key=a"],
            r#"Ls { url: "x", long: false } opt[key=Str("a")]"#,
        ),
        (
            &[
                "--test-services",
                "--json",
                "--stats",
                "-q",
                "-vv",
                "protocols",
            ],
            "Protocols +test-services +json +stats +quiet verbose=2",
        ),
        // Every subcommand takes them.
        (&["info", "x", "--json"], r#"Info { url: "x" } +json"#),
        (
            &["cat", "x", "-q"],
            r#"Cat { url: "x", start: None, end: None } +quiet"#,
        ),
        (
            &["rm", "x", "--stats"],
            r#"Rm { urls: ["x"], recursive: false } +stats"#,
        ),
        (
            &["mkdir", "x", "-v"],
            r#"Mkdir { urls: ["x"], parents: false } verbose=1"#,
        ),
        (
            &["bench", "x", "--json", "-q"],
            r#"Bench { url: "x" } +json +quiet"#,
        ),
        (
            &["protocols", "-o", "anon=true"],
            "Protocols opt[anon=Bool(true)]",
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: a program option
// given on both sides of the subcommand. `--opt` values are all kept, in
// order; for the others the side after the subcommand replaces the side
// before it (clap does not merge global values), which shows for `-v`.
#[test]
fn program_options_on_both_sides_of_the_subcommand() {
    check(&[
        (
            &[
                "-o",
                "a=1",
                "--opt",
                "b=x",
                "ls",
                "x",
                "--opt",
                "memory:c=2",
                "-o",
                "a=3",
            ],
            r#"Ls { url: "x", long: false } opt[a=Int(1)] opt[b=Str("x")] opt[memory:c=Int(2)] opt[a=Int(3)]"#,
        ),
        (
            &["--json", "ls", "x", "--json"],
            r#"Ls { url: "x", long: false } +json"#,
        ),
        (
            &["-q", "--stats", "ls", "x", "--json"],
            r#"Ls { url: "x", long: false } +json +stats +quiet"#,
        ),
        (
            &["-v", "ls", "-vv", "x"],
            r#"Ls { url: "x", long: false } verbose=2"#,
        ),
        (
            &["-vvv", "ls", "-v", "x"],
            r#"Ls { url: "x", long: false } verbose=1"#,
        ),
        (
            &["--record", "a", "ls", "x", "--record", "b"],
            r#"Ls { url: "x", long: false } record="b""#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: `--name value`,
// `--name=value`, and that only the first `=` separates.
#[test]
fn long_option_values() {
    check(&[
        (
            &["cat", "x", "--start=5", "--end", "9"],
            r#"Cat { url: "x", start: Some(5), end: Some(9) }"#,
        ),
        (
            &["ls", "x", "--opt=key=a=b"],
            r#"Ls { url: "x", long: false } opt[key=Str("a=b")]"#,
        ),
        (
            &["ls", "x", "--opt", "key:=\"5\""],
            r#"Ls { url: "x", long: false } opt[key=Str("5")]"#,
        ),
        (
            &["ls", "x", "--record=a=b"],
            r#"Ls { url: "x", long: false } record="a=b""#,
        ),
        (
            &["bench", "x", "--workloads=W2", "--dest=memory://d"],
            r#"Bench { url: "x", workloads: [W2], dest: Some("memory://d") }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: `-j 4`, `-j4` and
// `-j=4` are the same.
#[test]
fn short_option_values() {
    let four = r#"Cp { src: "a", dst: "b", recursive: false, jobs: 4 }"#;
    check(&[
        (&["cp", "-j", "4", "a", "b"], four),
        (&["cp", "-j4", "a", "b"], four),
        (&["cp", "-j=4", "a", "b"], four),
        (
            &["ls", "x", "-okey=a"],
            r#"Ls { url: "x", long: false } opt[key=Str("a")]"#,
        ),
        (
            &["ls", "x", "-o=key=a"],
            r#"Ls { url: "x", long: false } opt[key=Str("a")]"#,
        ),
        (
            &["bench", "x", "-wW1", "-c2", "-n=4"],
            r#"Bench { url: "x", workloads: [W1], concurrency: 2, iterations: 4 }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: short flags bundle,
// and the last letter of a bundle may be an option that takes a value
// (attached or as the next argument).
#[test]
fn short_flags_bundle() {
    check(&[
        (&["ls", "-lq", "x"], r#"Ls { url: "x", long: true } +quiet"#),
        (
            &["ls", "-qlvv", "x"],
            r#"Ls { url: "x", long: true } +quiet verbose=2"#,
        ),
        (
            &["cp", "-rj4", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: true, jobs: 4 }"#,
        ),
        (
            &["cp", "-rj", "4", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: true, jobs: 4 }"#,
        ),
        (
            &["cp", "-rqj=4", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: true, jobs: 4 } +quiet"#,
        ),
        (
            &["rm", "-rqokey=a", "x"],
            r#"Rm { urls: ["x"], recursive: true } +quiet opt[key=Str("a")]"#,
        ),
        // After an option that takes a value, the rest of the bundle is
        // the value, whatever it looks like.
        (&["cp", "-jr", "a", "b"], REJECTED),
        (
            &["ls", "x", "-ok=lq"],
            r#"Ls { url: "x", long: false } opt[k=Str("lq")]"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: options may come
// before, between and after positional arguments.
#[test]
fn options_around_positionals() {
    let cp = r#"Cp { src: "a", dst: "b", recursive: true, jobs: 2 }"#;
    let rm = r#"Rm { urls: ["a", "b", "c"], recursive: true } +quiet"#;
    check(&[
        (&["cp", "-r", "-j", "2", "a", "b"], cp),
        (&["cp", "a", "-r", "b", "-j", "2"], cp),
        (&["cp", "a", "b", "-j", "2", "-r"], cp),
        (&["cp", "-j", "2", "a", "-r", "b"], cp),
        (&["rm", "-r", "-q", "a", "b", "c"], rm),
        (&["rm", "a", "-r", "b", "-q", "c"], rm),
        (&["rm", "a", "b", "c", "-rq"], rm),
        (
            &["bench", "--size", "1MiB", "x", "--keep"],
            r#"Bench { url: "x", size: 1048576, keep: true }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: after `--`
// everything is a positional argument, whatever it looks like; `--` before
// the subcommand does not introduce one.
#[test]
fn double_dash_ends_the_options() {
    check(&[
        (&["ls", "--", "-l"], r#"Ls { url: "-l", long: false }"#),
        (
            &["ls", "-l", "--", "--json"],
            r#"Ls { url: "--json", long: true }"#,
        ),
        (&["ls", "--", "--"], r#"Ls { url: "--", long: false }"#),
        (&["ls", "x", "--"], r#"Ls { url: "x", long: false }"#),
        (&["ls", "--", "x"], r#"Ls { url: "x", long: false }"#),
        (
            &["rm", "a", "--", "-r", "--help", "-o", "k=v"],
            r#"Rm { urls: ["a", "-r", "--help", "-o", "k=v"], recursive: false }"#,
        ),
        (
            &["cp", "-r", "--", "-a", "--b"],
            r#"Cp { src: "-a", dst: "--b", recursive: true, jobs: 8 }"#,
        ),
        (&["ls", "--", "-l", "--json"], REJECTED),
        (&["ls", "--"], REJECTED),
        (&["--", "ls", "x"], REJECTED),
        (&["protocols", "--"], "Protocols"),
        (&["protocols", "--", "x"], REJECTED),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: a flag may be
// repeated; of a repeated value option the last one counts; `--opt`
// collects; `-v` counts; `--record` twice on one side is an error.
#[test]
fn repeated_options() {
    check(&[
        (
            &["ls", "-l", "-l", "--long", "x"],
            r#"Ls { url: "x", long: true }"#,
        ),
        (&["ls", "-ll", "x"], r#"Ls { url: "x", long: true }"#),
        (
            &[
                "ls", "x", "--json", "--json", "-q", "-qq", "--stats", "--stats",
            ],
            r#"Ls { url: "x", long: false } +json +stats +quiet"#,
        ),
        (
            &["--test-services", "--test-services", "ls", "x"],
            r#"Ls { url: "x", long: false } +test-services"#,
        ),
        (
            &[
                "cat",
                "x",
                "--start",
                "1",
                "--start=2",
                "--end",
                "9",
                "--end",
                "8",
            ],
            r#"Cat { url: "x", start: Some(2), end: Some(8) }"#,
        ),
        // Only the last value is looked at: an earlier invalid one is not
        // an error.
        (
            &["cat", "x", "--start", "bad", "--start", "3"],
            r#"Cat { url: "x", start: Some(3), end: None }"#,
        ),
        (
            &["cp", "-j", "2", "-j3", "--jobs=5", "a", "b"],
            r#"Cp { src: "a", dst: "b", recursive: false, jobs: 5 }"#,
        ),
        (
            &[
                "find",
                "x",
                "--maxdepth",
                "1",
                "--maxdepth",
                "4",
                "--withdirs",
                "--withdirs",
            ],
            r#"Find { url: "x", maxdepth: Some(4), withdirs: true, long: false }"#,
        ),
        (
            &[
                "bench", "x", "--size", "1MiB", "--size", "2MiB", "-w", "W1", "-w", "W2", "--dest",
                "a", "--dest", "b", "--keep", "--keep", "--create", "--create",
            ],
            r#"Bench { url: "x", workloads: [W2], size: 2097152, keep: true, create: true, dest: Some("b") }"#,
        ),
        (
            &["-v", "--verbose", "-vv", "ls", "x"],
            r#"Ls { url: "x", long: false } verbose=4"#,
        ),
        (
            &["ls", "x", "-o", "a=1", "-o", "a=1", "--opt=a=2"],
            r#"Ls { url: "x", long: false } opt[a=Int(1)] opt[a=Int(1)] opt[a=Int(2)]"#,
        ),
        (&["ls", "x", "--record", "a", "--record", "b"], REJECTED),
        (&["--record", "a", "--record=b", "ls", "x"], REJECTED),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: an empty value is a
// value. Whether it is a valid one is up to the option.
#[test]
fn empty_values() {
    check(&[
        (&["ls", ""], r#"Ls { url: "", long: false }"#),
        (
            &["ls", "x", "--record="],
            r#"Ls { url: "x", long: false } record="""#,
        ),
        (
            &["ls", "x", "--record", ""],
            r#"Ls { url: "x", long: false } record="""#,
        ),
        (
            &["ls", "x", "--opt", "k="],
            r#"Ls { url: "x", long: false } opt[k=Str("")]"#,
        ),
        (
            &["bench", "x", "--dest="],
            r#"Bench { url: "x", dest: Some("") }"#,
        ),
        (&["ls", "x", "--opt="], REJECTED),
        (&["ls", "x", "--opt", ""], REJECTED),
        (&["ls", "x", "-o="], REJECTED),
        (&["cat", "x", "--start="], REJECTED),
        (&["cat", "x", "--start", ""], REJECTED),
        (&["cp", "a", "b", "-j="], REJECTED),
        (&["bench", "x", "--size="], REJECTED),
        (&["bench", "x", "--workloads="], REJECTED),
        (&["", "x"], REJECTED),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: an argument that
// starts with `-` is never taken as the value of the option before it; it
// has to be attached with `=` (or follow a short option directly). A
// single `-` is an ordinary value.
#[test]
fn values_that_start_with_a_dash() {
    check(&[
        (&["ls", "x", "--record", "-x"], REJECTED),
        (&["ls", "x", "--record", "--json"], REJECTED),
        (&["ls", "x", "--record", "-l"], REJECTED),
        (&["ls", "x", "-o", "-k=v"], REJECTED),
        (&["bench", "x", "--dest", "-d"], REJECTED),
        (&["cat", "x", "--start", "-5"], REJECTED),
        (&["cp", "a", "b", "-j", "-1"], REJECTED),
        (
            &["ls", "x", "--record=-x"],
            r#"Ls { url: "x", long: false } record="-x""#,
        ),
        (
            &["ls", "x", "--record=--json"],
            r#"Ls { url: "x", long: false } record="--json""#,
        ),
        (
            &["ls", "x", "-o-k=v"],
            r#"Ls { url: "x", long: false } opt[-k=Str("v")]"#,
        ),
        (
            &["bench", "x", "--dest=-d"],
            r#"Bench { url: "x", dest: Some("-d") }"#,
        ),
        // Attached, a negative number reaches the option, which refuses it.
        (&["cat", "x", "--start=-5"], REJECTED),
        (&["cp", "a", "b", "-j-1"], REJECTED),
        (&["bench", "x", "--seed=-1"], REJECTED),
        // A negative number is not a positional either.
        (&["ls", "-5"], REJECTED),
        (&["rm", "a", "-1"], REJECTED),
        // A single dash.
        (&["ls", "-"], r#"Ls { url: "-", long: false }"#),
        (
            &["ls", "x", "--record", "-"],
            r#"Ls { url: "x", long: false } record="-""#,
        ),
        (
            &["cp", "-", "-"],
            r#"Cp { src: "-", dst: "-", recursive: false, jobs: 8 }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: `--` is not a value
// and does not make the argument after it one: an option that wants a
// value and meets `--` has none.
#[test]
fn double_dash_after_an_option_that_wants_a_value() {
    check(&[
        (&["ls", "--record", "--", "a", "b"], REJECTED),
        (&["ls", "--record", "--", "a"], REJECTED),
        (&["ls", "x", "--record", "--"], REJECTED),
        (&["cp", "-j", "--", "a", "b"], REJECTED),
        (
            &["ls", "--record=--", "x"],
            r#"Ls { url: "x", long: false } record="--""#,
        ),
    ]);
}

// ---- rejected command lines ---------------------------------------------

// spec: none
// Pins the command line of fsf as it was with clap 4: unknown options and
// subcommands are errors; long options are not abbreviated; names are
// case-sensitive; an option of one subcommand is unknown to another and to
// the program.
#[test]
fn unknown_names_abbreviations_and_case() {
    check(&[
        (&["frobnicate"], REJECTED),
        (&["frobnicate", "x"], REJECTED),
        (&["l", "x"], REJECTED),
        (&["list", "x"], REJECTED),
        (&["LS", "x"], REJECTED),
        (&["Ls", "x"], REJECTED),
        (&["ls", "x", "--nonsense"], REJECTED),
        (&["ls", "x", "-x"], REJECTED),
        (&["--nonsense", "ls", "x"], REJECTED),
        (&["-x", "ls", "x"], REJECTED),
        // Abbreviations.
        (&["ls", "x", "--lon"], REJECTED),
        (&["ls", "x", "--jso"], REJECTED),
        (&["--jso", "ls", "x"], REJECTED),
        (&["--rec", "a", "ls", "x"], REJECTED),
        (&["cat", "x", "--star", "1"], REJECTED),
        (&["bench", "x", "--iter", "2"], REJECTED),
        (&["bench", "x", "--workload", "W1"], REJECTED),
        (&["ls", "x", "--verb"], REJECTED),
        // Case.
        (&["ls", "x", "--JSON"], REJECTED),
        (&["ls", "x", "--Long"], REJECTED),
        (&["ls", "x", "-L"], REJECTED),
        (&["ls", "x", "-Q"], REJECTED),
        (&["cp", "-R", "a", "b"], REJECTED),
        (&["cp", "-J", "2", "a", "b"], REJECTED),
        (&["ls", "x", "-O", "k=v"], REJECTED),
        // Another command's option.
        (&["-l", "ls", "x"], REJECTED),
        (&["--long", "ls", "x"], REJECTED),
        (&["-r", "rm", "x"], REJECTED),
        (&["--keep", "bench", "x"], REJECTED),
        (&["ls", "x", "-r"], REJECTED),
        (&["info", "x", "-l"], REJECTED),
        (&["cat", "x", "--maxdepth", "1"], REJECTED),
        (&["rm", "x", "-p"], REJECTED),
        (&["mkdir", "x", "-r"], REJECTED),
        (&["cp", "a", "b", "-c", "2"], REJECTED),
        (&["protocols", "-l"], REJECTED),
        // A bundle with one unknown letter.
        (&["ls", "x", "-lx"], REJECTED),
        (&["ls", "x", "-xl"], REJECTED),
        // The version option belongs to the program only.
        (&["ls", "x", "-V"], REJECTED),
        (&["ls", "x", "--version"], REJECTED),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: an option that takes
// a value and is last, or is followed by another option, is an error.
#[test]
fn missing_values() {
    check(&[
        (&["--opt"], REJECTED),
        (&["-o"], REJECTED),
        (&["--record"], REJECTED),
        (&["ls", "x", "--opt"], REJECTED),
        (&["ls", "x", "-o"], REJECTED),
        (&["ls", "x", "--record"], REJECTED),
        (&["ls", "--record", "x"], REJECTED),
        (&["cat", "x", "--start"], REJECTED),
        (&["cat", "x", "--start", "--end", "5"], REJECTED),
        (&["cat", "x", "--start", "5", "--start"], REJECTED),
        (&["cat", "x", "--end"], REJECTED),
        (&["find", "x", "--maxdepth"], REJECTED),
        (&["cp", "a", "b", "-j"], REJECTED),
        (&["cp", "a", "b", "-rj"], REJECTED),
        (&["cp", "a", "b", "-j", "-r"], REJECTED),
        (&["cp", "a", "b", "--jobs"], REJECTED),
        (&["bench", "x", "--size"], REJECTED),
        (&["bench", "x", "-w"], REJECTED),
        (&["bench", "x", "-c"], REJECTED),
        (&["bench", "x", "-n"], REJECTED),
        (&["bench", "x", "--dest"], REJECTED),
        (&["bench", "x", "--seed", "--keep"], REJECTED),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: a flag takes no
// value in any spelling.
#[test]
fn flags_take_no_value() {
    check(&[
        (&["ls", "x", "--json=true"], REJECTED),
        (&["ls", "x", "--json="], REJECTED),
        (&["ls", "x", "--long=1"], REJECTED),
        (&["ls", "x", "-l=1"], REJECTED),
        (&["ls", "x", "-q=1"], REJECTED),
        (&["ls", "x", "--quiet=false"], REJECTED),
        (&["ls", "x", "--stats=1"], REJECTED),
        (&["ls", "x", "--test-services=1"], REJECTED),
        (&["ls", "x", "--verbose=2"], REJECTED),
        (&["ls", "x", "-v=2"], REJECTED),
        (&["ls", "x", "-v2"], REJECTED),
        (&["cp", "a", "b", "-r=1"], REJECTED),
        (&["bench", "x", "--keep=1"], REJECTED),
        (&["bench", "x", "--create=yes"], REJECTED),
        (&["find", "x", "--withdirs=1"], REJECTED),
        (&["mkdir", "x", "--parents=1"], REJECTED),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: the number of
// positional arguments of each subcommand.
#[test]
fn positional_counts() {
    check(&[
        (&[], REJECTED),
        (&["--json"], REJECTED),
        (&["-o", "k=v"], REJECTED),
        (&["ls"], REJECTED),
        (&["ls", "-l"], REJECTED),
        (&["ls", "a", "b"], REJECTED),
        (&["info"], REJECTED),
        (&["info", "a", "b"], REJECTED),
        (&["find"], REJECTED),
        (&["find", "a", "b"], REJECTED),
        (&["cat"], REJECTED),
        (&["cat", "a", "b"], REJECTED),
        (&["cp"], REJECTED),
        (&["cp", "a"], REJECTED),
        (&["cp", "a", "b", "c"], REJECTED),
        (&["rm"], REJECTED),
        (&["rm", "-r"], REJECTED),
        (&["mkdir"], REJECTED),
        (&["mkdir", "-p"], REJECTED),
        (&["protocols", "x"], REJECTED),
        (&["bench"], REJECTED),
        (&["bench", "a", "b"], REJECTED),
        // A subcommand name after the subcommand is a positional.
        (&["ls", "ls"], r#"Ls { url: "ls", long: false }"#),
        (&["ls", "help"], r#"Ls { url: "help", long: false }"#),
        (
            &["rm", "rm", "bench"],
            r#"Rm { urls: ["rm", "bench"], recursive: false }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: values the options
// refuse. Numbers are unsigned decimals with surrounding white space
// allowed; sizes take binary and decimal suffixes.
#[test]
fn invalid_and_borderline_values() {
    check(&[
        (&["cat", "x", "--start", "x"], REJECTED),
        (&["cat", "x", "--start", "5x"], REJECTED),
        (&["cat", "x", "--start", "1.5"], REJECTED),
        (&["cat", "x", "--start", "0x10"], REJECTED),
        (&["cat", "x", "--start", "18446744073709551616"], REJECTED),
        (
            &["cat", "x", "--start", "18446744073709551615"],
            r#"Cat { url: "x", start: Some(18446744073709551615), end: None }"#,
        ),
        (
            &["cat", "x", "--start", " 5 "],
            r#"Cat { url: "x", start: Some(5), end: None }"#,
        ),
        (
            &["cat", "x", "--start", "+5"],
            r#"Cat { url: "x", start: Some(5), end: None }"#,
        ),
        (&["cat", "x", "--start", "9", "--end", "1"], REJECTED),
        (&["find", "x", "--maxdepth", "deep"], REJECTED),
        (
            &["find", "x", "--maxdepth", "0"],
            r#"Find { url: "x", maxdepth: Some(0), withdirs: false, long: false }"#,
        ),
        (&["cp", "-j", "0", "a", "b"], REJECTED),
        (&["cp", "-j", "many", "a", "b"], REJECTED),
        (&["--opt", "novalue", "ls", "x"], REJECTED),
        (&["ls", "x", "--opt", "novalue"], REJECTED),
        (&["ls", "x", "--opt", "=v"], REJECTED),
        (&["ls", "x", "--opt", "nope:k=v"], REJECTED),
        (&["ls", "x", "--opt", "k:=notjson"], REJECTED),
        (&["bench", "x", "--size", "12Q"], REJECTED),
        (&["bench", "x", "-w", "W9"], REJECTED),
        (&["bench", "x", "-w", ""], REJECTED),
        (&["bench", "x", "-n", "0"], REJECTED),
        (&["bench", "x", "-c", "0"], REJECTED),
        (&["bench", "x", "--io-concurrency", "0"], REJECTED),
        (&["bench", "x", "--block-size", "0"], REJECTED),
        (&["bench", "x", "--dirs", "0"], REJECTED),
        (&["bench", "x", "--count", "ten"], REJECTED),
        (
            &["bench", "x", "--range-size", "2MiB", "--size", "1MiB"],
            REJECTED,
        ),
        (
            &[
                "bench",
                "x",
                "--range-size",
                "2MiB",
                "--size",
                "1MiB",
                "-w",
                "W1",
            ],
            r#"Bench { url: "x", workloads: [W1], size: 1048576, range_size: 2097152 }"#,
        ),
        // Values are not checked for being locations: that is the
        // command's business.
        (
            &["ls", "nope://x y"],
            r#"Ls { url: "nope://x y", long: false }"#,
        ),
    ]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: `-h`, `--help`, the
// `help` subcommand and `--version` do not yield a command to run, also
// when the rest of the line is incomplete.
#[test]
fn help_and_version_yield_no_command() {
    check(&[
        (&["--help"], REJECTED),
        (&["-h"], REJECTED),
        (&["help"], REJECTED),
        (&["help", "ls"], REJECTED),
        (&["--version"], REJECTED),
        (&["-V"], REJECTED),
        (&["ls", "--help"], REJECTED),
        (&["ls", "x", "-h"], REJECTED),
        (&["ls", "x", "-lh"], REJECTED),
        (&["bench", "x", "--help"], REJECTED),
    ]);
}

// ---- the binary: exit codes and streams ---------------------------------

fn fsf<S: Into<OsString> + Clone>(args: &[S]) -> Output {
    let args: Vec<OsString> = args.iter().cloned().map(Into::into).collect();
    Command::new(env!("CARGO_BIN_EXE_fsf"))
        .args(args)
        // The tests pin parsing, not the environment's option defaults.
        .env_remove("FSF_OPTS")
        .output()
        .expect("run fsf")
}

/// Exit code 0, the text on stdout, nothing on stderr.
#[track_caller]
fn printed(args: &[&str]) -> String {
    let out = fsf(args);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "fsf {args:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(!stdout.trim().is_empty(), "fsf {args:?}: empty stdout");
    assert!(stderr.is_empty(), "fsf {args:?}: stderr:\n{stderr}");
    stdout
}

/// Exit code 2, the text on stderr, nothing on stdout.
#[track_caller]
fn refused<S: Into<OsString> + Clone + std::fmt::Debug>(args: &[S]) -> String {
    let out = fsf(args);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.code(),
        Some(2),
        "fsf {args:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.is_empty(), "fsf {args:?}: stdout:\n{stdout}");
    assert!(!stderr.trim().is_empty(), "fsf {args:?}: empty stderr");
    stderr
}

const SUBCOMMANDS: &[&str] = &[
    "ls",
    "info",
    "find",
    "cat",
    "cp",
    "rm",
    "mkdir",
    "protocols",
    "bench",
];

// spec: none
// Pins the command line of fsf as it was with clap 4: help goes to stdout
// with exit code 0, for the program and for every subcommand, as `--help`,
// `-h` and `help NAME`; the program's help names every subcommand.
#[test]
fn help_is_printed_to_stdout_with_exit_code_0() {
    let top = printed(&["--help"]);
    assert_eq!(printed(&["-h"]), top);
    assert_eq!(printed(&["help"]), top);
    for name in SUBCOMMANDS {
        assert!(
            top.lines()
                .any(|l| l.trim_start().starts_with(&format!("{name} "))),
            "the program's help does not list {name}:\n{top}"
        );
        let long = printed(&[name, "--help"]);
        assert_ne!(long, top);
        assert_eq!(printed(&[name, "-h"]), long, "{name} -h");
        assert_eq!(printed(&["help", name]), long, "help {name}");
    }
    assert!(top.lines().any(|l| l.trim_start().starts_with("help ")));
    // Program options before the subcommand do not change that.
    assert_eq!(printed(&["--json", "-q", "help"]), top);
    assert_eq!(
        printed(&["-o", "k=v", "ls", "--help"]),
        printed(&["ls", "--help"])
    );
    // `help` has a help of its own.
    printed(&["help", "help"]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: `--version` and `-V`
// print "fsf VERSION" to stdout with exit code 0.
#[test]
fn version_is_printed_to_stdout_with_exit_code_0() {
    let want = format!("fsf {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(printed(&["--version"]), want);
    assert_eq!(printed(&["-V"]), want);
    assert_eq!(printed(&["-q", "--json", "--version"]), want);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: arguments are read
// from left to right and the first help or version option, or the first
// error, decides; what follows is not looked at. Missing arguments and
// invalid values are only reported for a line that was read to its end.
#[test]
fn the_first_help_or_error_decides() {
    // Help first: later errors do not matter.
    printed(&["--help", "--nonsense"]);
    printed(&["--help", "frobnicate"]);
    printed(&["ls", "--help", "--nonsense"]);
    printed(&["ls", "-h", "a", "b", "c"]);
    printed(&["--version", "--nonsense"]);
    printed(&["--version", "ls"]);
    assert_eq!(printed(&["--help", "ls"]), printed(&["--help"]));
    assert_eq!(printed(&["--help", "--version"]), printed(&["--help"]));
    assert_eq!(printed(&["--version", "--help"]), printed(&["--version"]));
    // Error first.
    refused(&["--nonsense", "--help"]);
    refused(&["ls", "--nonsense", "--help"]);
    refused(&["ls", "a", "b", "--help"]);
    refused(&["frobnicate", "--help"]);
    refused(&["ls", "--record", "a", "--record", "b", "--help"]);
    // Missing arguments and invalid values lose against help.
    printed(&["ls", "--help"]);
    printed(&["cp", "a", "--help"]);
    printed(&["cat", "x", "--start", "bad", "--help"]);
    printed(&["--opt", "novalue", "ls", "x", "-h"]);
    printed(&["bench", "x", "-n", "0", "--help"]);
    // In a bundle the help letter ends the reading too.
    printed(&["ls", "-hx"]);
    printed(&["ls", "-lh", "--nonsense"]);
    refused(&["ls", "-xh"]);
    // Help is not a value, and takes none.
    refused(&["ls", "--record", "--help"]);
    refused(&["ls", "--record", "-h"]);
    refused(&["ls", "--help=1"]);
    refused(&["--version=1"]);
    // After `--`, and as a value, `--help` is not an option.
    refused(&["ls", "--", "--help", "x"]);
    refused(&["ls", "a", "b", "--record=--help"]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: `help` takes
// subcommand names only.
#[test]
fn help_subcommand_errors() {
    refused(&["help", "nope"]);
    refused(&["help", "--help"]);
    refused(&["help", "-h"]);
    refused(&["help", "ls", "--help"]);
    refused(&["help", "--json"]);
    refused(&["help", "-q", "ls"]);
    refused(&["help", "ls", "extra"]);
    refused(&["help", "LS"]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: no arguments at all
// prints the help to stderr and exits with 2; a line without a subcommand
// is a usage error.
#[test]
fn no_subcommand_is_exit_code_2() {
    let none: &[&str] = &[];
    let text = refused(none);
    for name in SUBCOMMANDS {
        assert!(
            text.lines()
                .any(|l| l.trim_start().starts_with(&format!("{name} "))),
            "no arguments: the text does not list {name}:\n{text}"
        );
    }
    refused(&["--json"]);
    refused(&["-q", "-v"]);
    refused(&["-o", "k=v"]);
}

// spec: none
// Pins the command line of fsf as it was with clap 4: usage errors exit
// with 2, write to stderr and leave stdout empty. One of each kind; the
// library tests above cover the shapes.
#[test]
fn usage_errors_are_exit_code_2_on_stderr() {
    for args in [
        &["frobnicate"][..],
        &["ls"],
        &["ls", "a", "b"],
        &["cp", "a"],
        &["rm"],
        &["protocols", "x"],
        &["ls", "x", "--nonsense"],
        &["ls", "x", "-x"],
        &["ls", "x", "--jso"],
        &["ls", "x", "--JSON"],
        &["LS", "x"],
        &["ls", "x", "--json=true"],
        &["ls", "x", "--record"],
        &["ls", "x", "--record", "-x"],
        &["ls", "x", "--record", "a", "--record", "b"],
        &["cp", "a", "b", "-j"],
        &["ls", "-5"],
        &["ls", "x", "-V"],
        &["--", "ls", "x"],
        &["-l", "ls", "x"],
    ] {
        refused(args);
    }
}

// spec: none
// Pins the command line of fsf as it was with clap 4: a value an option
// refuses is exit code 2 on stderr as well, and the message names the
// option.
#[test]
fn invalid_values_are_exit_code_2_on_stderr() {
    for (args, names) in [
        (&["cat", "x", "--start", "x"][..], "--start"),
        (&["cat", "x", "--start="], "--start"),
        (&["cat", "x", "--start=-5"], "--start"),
        (&["cat", "x", "--start", "9", "--end", "1"], "--end"),
        (&["find", "x", "--maxdepth", "deep"], "--maxdepth"),
        (&["cp", "-j", "0", "a", "b"], "--jobs"),
        (&["cp", "-j", "many", "a", "b"], "--jobs"),
        (&["--opt", "novalue", "ls", "x"], "--opt"),
        (&["ls", "x", "--opt="], "--opt"),
        (&["bench", "x", "--size", "12Q"], "--size"),
        (&["bench", "x", "-w", "W9"], "W9"),
        (&["bench", "x", "-n", "0"], "--iterations"),
        (&["bench", "x", "--count", "ten"], "--count"),
    ] {
        let text = refused(args);
        assert!(text.contains(names), "fsf {args:?}: {text}");
    }
}

// spec: none
// Pins the command line of fsf as it was with clap 4: an argument that is
// not UTF-8 is a usage error wherever it stands (as a location, an option
// value, a subcommand or an option name). Unix only: on Windows the
// arguments are UTF-16 and an unpaired surrogate is the equivalent, which
// no test here constructs.
#[cfg(unix)]
#[test]
fn arguments_that_are_not_utf8_are_usage_errors() {
    use std::os::unix::ffi::OsStringExt;
    let raw = |b: &[u8]| OsString::from_vec(b.to_vec());
    let s = |t: &str| OsString::from(t);
    refused(&[s("ls"), raw(b"\xff")]);
    refused(&[s("ls"), raw(b"dir/\xff\xfe.txt")]);
    refused(&[s("rm"), s("a"), raw(b"b\xff")]);
    refused(&[s("ls"), s("x"), s("--opt"), raw(b"k=\xff")]);
    refused(&[s("ls"), s("x"), raw(b"--opt=k=\xff")]);
    refused(&[s("ls"), s("x"), s("--record"), raw(b"\xff")]);
    refused(&[s("ls"), s("x"), raw(b"--record=\xff")]);
    refused(&[s("ls"), s("x"), raw(b"-o\xff=1")]);
    refused(&[raw(b"\xff")]);
    refused(&[raw(b"l\xff"), s("x")]);
    refused(&[raw(b"--js\xff"), s("ls"), s("x")]);
    refused(&[s("ls"), s("--"), raw(b"\xff")]);
    // Help before it still wins.
    let out = fsf(&[s("ls"), s("--help"), raw(b"\xff")]);
    assert_eq!(out.status.code(), Some(0));
}

// ---- the help texts and the parser agree --------------------------------

use fsfast_cli::args::{Action, Opt, StopKind, UsageKind};
use fsfast_cli::cli::PROGRAM;

/// Whether the parser knows `spelling` (`--name` or `-n`) in `command`
/// (`None`: before the subcommand). It is given a value where it takes
/// one; any outcome other than "unknown option" or "takes no value" means
/// it is known.
fn accepted(command: Option<&str>, spelling: &str, takes_value: bool) -> bool {
    let mut line: Vec<String> = vec!["fsf".into()];
    line.extend(command.map(str::to_owned));
    line.push(spelling.to_owned());
    if takes_value {
        line.push("1".into());
    }
    match parse_args(line) {
        Err(Ok(stop)) => !matches!(
            stop.kind(),
            StopKind::Usage(
                UsageKind::UnknownOption | UsageKind::MissingValue | UsageKind::UnexpectedValue
            )
        ),
        _ => true,
    }
}

/// The lines of the section `title` of a help text.
fn section<'a>(help: &'a str, title: &str) -> Vec<&'a str> {
    help.lines()
        .skip_while(|l| *l != title)
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .collect()
}

/// The option spellings in the left column of an options line
/// (`  -o, --opt <X>  text`): the short letter if any, the long name, and
/// whether a value name follows.
fn spellings(line: &str) -> (Option<String>, String, bool) {
    let left = line.trim_start();
    let left = left.split("  ").next().unwrap_or(left);
    let mut short = None;
    let mut long = String::new();
    for word in left.split([' ', ',']).filter(|w| !w.is_empty()) {
        if let Some(name) = word.strip_prefix("--") {
            long = name.trim_end_matches("...").to_owned();
        } else if word.starts_with('-') {
            short = Some(word.to_owned());
        }
    }
    (short, long, left.contains('<'))
}

fn check_options(command: Option<&str>, options: &[Opt], help: &str) {
    let at = command.unwrap_or("fsf");
    let lines = section(help, "Options:");
    // Every option of the table is in the help, with its short form, its
    // value name, its default and its description, and the parser takes
    // both spellings.
    for o in options {
        let takes_value = o.action.takes_value();
        let line = lines
            .iter()
            .find(|l| spellings(l).1 == o.long)
            .unwrap_or_else(|| panic!("{at}: --{} is not in the help:\n{help}", o.long));
        let (short, _, value) = spellings(line);
        assert_eq!(
            short,
            o.short.map(|c| format!("-{c}")),
            "{at} --{}: {line}",
            o.long
        );
        assert_eq!(value, takes_value, "{at} --{}: {line}", o.long);
        if takes_value {
            assert!(!o.value.is_empty(), "{at} --{} has no value name", o.long);
            assert!(line.contains(&format!("<{}>", o.value)), "{at}: {line}");
        }
        assert!(!o.help.is_empty(), "{at} --{} has no description", o.long);
        assert!(line.contains(o.help), "{at}: {line}");
        if let Some(d) = o.default {
            assert!(line.contains(&format!("[default: {d}]")), "{at}: {line}");
        }
        assert!(
            accepted(command, &format!("--{}", o.long), takes_value),
            "{at}: the parser does not take --{}",
            o.long
        );
        if let Some(c) = o.short {
            assert!(
                accepted(command, &format!("-{c}"), takes_value),
                "{at}: the parser does not take -{c}"
            );
        }
    }
    // Every option in the help is taken by the parser as the help spells
    // it, and nothing is listed twice.
    assert_eq!(lines.len(), options.len(), "{at}:\n{help}");
    let mut seen = Vec::new();
    for line in &lines {
        let (short, long, value) = spellings(line);
        assert!(!long.is_empty(), "{at}: no option in {line:?}");
        assert!(
            accepted(command, &format!("--{long}"), value),
            "{at}: the help lists --{long}, the parser refuses it"
        );
        if let Some(s) = &short {
            assert!(
                accepted(command, s, value),
                "{at}: the help lists {s}, the parser refuses it"
            );
            assert!(!seen.contains(s), "{at}: {s} twice");
            seen.push(s.clone());
        }
        let long = format!("--{long}");
        assert!(!seen.contains(&long), "{at}: {long} twice");
        seen.push(long);
    }
}

// spec: none
// Our own rule, so that help cannot drift from the parser: every option
// the parser accepts is in the help text of its command with its short
// form, value name, default and description, and every option a help text
// lists is accepted, for the program and for every subcommand. The help
// texts are the ones the binary prints.
#[test]
fn help_lists_exactly_the_options_the_parser_accepts() {
    let top = printed(&["--help"]);
    check_options(None, PROGRAM.options, &top);
    assert_eq!(top, PROGRAM.help());
    let listed: Vec<&str> = section(&top, "Commands:")
        .iter()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    let mut known: Vec<&str> = PROGRAM.commands.iter().map(|c| c.name).collect();
    assert_eq!(known, SUBCOMMANDS, "the table and this file's list");
    known.push("help");
    assert_eq!(listed, known);
    for c in PROGRAM.commands {
        let help = printed(&[c.name, "--help"]);
        assert_eq!(help, PROGRAM.command_help(c));
        assert!(help.starts_with(c.about), "{help}");
        check_options(Some(c.name), c.options, &help);
        // The positional arguments: in the usage line and described.
        let usage = help
            .lines()
            .find(|l| l.starts_with("Usage: "))
            .expect("usage line");
        let arguments = section(&help, "Arguments:");
        assert_eq!(arguments.len(), c.positionals.len(), "{help}");
        for (p, line) in c.positionals.iter().zip(&arguments) {
            let shown = format!("<{}>{}", p.name, if p.many { "..." } else { "" });
            assert!(usage.contains(&shown), "{usage}");
            assert!(line.trim_start().starts_with(&shown), "{line}");
            assert!(line.contains(p.help) && !p.help.is_empty(), "{line}");
        }
        // Every command has a help option and no version option.
        assert!(c.options.iter().any(|o| o.action == Action::Help));
        assert!(!c.options.iter().any(|o| o.action == Action::Version));
    }
}

// spec: none
// Our own rule: a default the help states is the default the program
// uses. Giving the stated value changes nothing, except for the four
// defaults that are described in words (the value comes from the backend
// or from another option).
#[test]
fn stated_defaults_are_the_real_defaults() {
    const IN_WORDS: &[&str] = &["io-concurrency", "block-size", "dirs", "info-count"];
    let mut checked = 0;
    for c in PROGRAM.commands {
        let mut base: Vec<&str> = vec![c.name];
        base.extend(c.positionals.iter().map(|_| "x"));
        let plain = outcome(&base);
        assert_ne!(plain, REJECTED, "{base:?}");
        for o in c.options {
            let Some(default) = o.default else { continue };
            let given = format!("--{}={default}", o.long);
            let mut line = base.clone();
            line.push(&given);
            if IN_WORDS.contains(&o.long) {
                assert_eq!(outcome(&line), REJECTED, "{line:?}");
            } else {
                assert_eq!(outcome(&line), plain, "{line:?}");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 11);
}

// spec: none
// Our own rule: a usage error names the offending argument and says where
// the help is; an invalid value names its option and does the same.
#[test]
fn errors_name_the_argument_and_point_to_help() {
    for (args, names, help) in [
        (
            &["ls", "x", "--nonsense"][..],
            "'--nonsense'",
            "'fsf ls --help'",
        ),
        (&["ls", "x", "-lx"], "'-x'", "'fsf ls --help'"),
        (&["--nonsense"], "'--nonsense'", "'fsf --help'"),
        (&["frobnicate"], "'frobnicate'", "'fsf --help'"),
        (&["ls", "a", "b"], "'b'", "'fsf ls --help'"),
        (&["cp", "a"], "<DST>", "'fsf cp --help'"),
        (&["rm"], "<URLS>...", "'fsf rm --help'"),
        (
            &["ls", "x", "--record"],
            "'--record <PATH>'",
            "'fsf ls --help'",
        ),
        (&["cat", "x", "--start", "-5"], "'-5'", "'fsf cat --help'"),
        (
            &["ls", "x", "--json=true"],
            "'--json=true'",
            "'fsf ls --help'",
        ),
        (
            &["ls", "x", "--record", "a", "--record", "b"],
            "'--record <PATH>'",
            "'fsf ls --help'",
        ),
        (&["-q"], "subcommand", "'fsf --help'"),
        (&["help", "nope"], "'nope'", "'fsf help help'"),
        (&["cat", "x", "--start", "x"], "--start", "'fsf cat --help'"),
        (
            &["bench", "x", "--size", "12Q"],
            "--size",
            "'fsf bench --help'",
        ),
        (&["--opt", "novalue", "ls", "x"], "--opt", "'fsf ls --help'"),
    ] {
        let text = refused(args);
        assert!(text.starts_with("fsf: error: "), "fsf {args:?}: {text}");
        assert!(text.contains(names), "fsf {args:?}: {text}");
        assert!(text.contains(help), "fsf {args:?}: {text}");
    }
    // A near miss is pointed out.
    assert!(refused(&["ls", "x", "--jso"]).contains("'--json'"));
    assert!(refused(&["bench", "x", "--iter", "2"]).contains("'--iterations'"));
    assert!(refused(&["mkdr", "x"]).contains("'mkdir'"));
    assert!(refused(&["--long", "ls", "x"]).contains("subcommand ls, find"));
    assert!(refused(&["-r", "rm", "x"]).contains("subcommand cp, rm"));
}
