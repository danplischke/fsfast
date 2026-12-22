//! Command-line definition and dispatch.

use std::ffi::OsString;
use std::io::Write;

use fsfast_core::{Error, ErrorKind, Result};

use crate::args::{Action, Command, Matches, Opt, Positional, Program, Stop};
use crate::bench::{BenchConfig, Workload};
use crate::options::{OptSpec, OptionSet, parse_opt};
use crate::target::Session;
use crate::units::parse_size;
use crate::{backends, bench, commands, ops};

/// Parsed command line.
#[derive(Debug, Clone)]
pub struct Cli {
    /// `--opt` values.
    pub opts: Vec<OptSpec>,
    /// `--test-services`.
    pub test_services: bool,
    /// `--json`.
    pub json: bool,
    /// `--stats`.
    pub stats: bool,
    /// `-q`.
    pub quiet: bool,
    /// `-v` count.
    pub verbose: u8,
    /// `--record PATH`: write a workload trace (ADR-0004 step 8).
    pub record: Option<std::path::PathBuf>,
    /// The command.
    pub command: Cmd,
}

/// A subcommand.
#[derive(Debug, Clone)]
pub enum Cmd {
    /// List a directory.
    Ls { url: String, long: bool },
    /// Metadata of one path.
    Info { url: String },
    /// Recursive listing.
    Find {
        url: String,
        maxdepth: Option<usize>,
        withdirs: bool,
        long: bool,
    },
    /// Print a file (or a byte range).
    Cat {
        url: String,
        start: Option<u64>,
        end: Option<u64>,
    },
    /// Copy files.
    Cp {
        src: String,
        dst: String,
        recursive: bool,
        jobs: usize,
    },
    /// Delete files or trees.
    Rm { urls: Vec<String>, recursive: bool },
    /// Create directories.
    Mkdir { urls: Vec<String>, parents: bool },
    /// Run benchmark workloads.
    Bench { url: String, config: BenchConfig },
    /// List compiled-in protocols.
    Protocols,
}

const ABOUT: &str = "fsf: fsfast's command line (manual file operations and benchmarks)";

const AFTER_HELP: &str = "\
LOCATIONS are URLs such as s3://bucket/key, gs://bucket/key, abfs://container/blob,
smb://user:pw@host/share/path, sftp://user@host/path, https://host/file, memory://path,
or local paths. Paths follow each backend's fsspec rules.

OPTIONS for backends (fsspec storage_options names) come from, lowest precedence first:
  --test-services          the scripts/test-services.sh env settings (FSFAST_TEST_*)
  FSF_OPTS='{...}'         JSON object applied like unscoped --opt values
  FSF_OPTS_<PROTO>='{...}' JSON object for one protocol (FSF_OPTS_S3, FSF_OPTS_GS, ...)
  the URL itself           e.g. host/username/password of smb:// and sftp:// URLs
  --opt [PROTO:]KEY=VALUE  VALUE is JSON when it is a number, bool, null, object or array
  --opt [PROTO:]KEY:=JSON  VALUE must be JSON (use :='\"123\"' for numeric-looking strings)
Unscoped options apply to the network backends of the command (not file/memory).

EXAMPLES:
  fsf --test-services ls -l s3://bucket/dir
  fsf --opt endpoint_url=http://127.0.0.1:9000 --opt key=K --opt secret=S cat s3://b/k
  fsf cp -r -j 32 ./data s3://bucket/data/
  fsf --test-services bench s3://bucket --workloads W1,W3,W6 --size 256MiB --json";

const fn flag(long: &'static str, short: Option<char>, help: &'static str) -> Opt {
    Opt {
        long,
        short,
        action: Action::Flag,
        value: "",
        default: None,
        help,
    }
}

/// An option with a value. Later occurrences override earlier ones, so
/// wrappers such as bench/run.py can append overrides to a preset argument
/// list.
const fn value(
    long: &'static str,
    short: Option<char>,
    value: &'static str,
    default: Option<&'static str>,
    help: &'static str,
) -> Opt {
    Opt {
        long,
        short,
        action: Action::Last,
        value,
        default,
        help,
    }
}

const fn location(name: &'static str, help: &'static str) -> Positional {
    Positional {
        name,
        many: false,
        help,
    }
}

const LOCATIONS: Positional = Positional {
    name: "URLS",
    many: true,
    help: "Locations",
};

/// `--opt`: accepted before and after the subcommand, and all of them
/// count.
const OPT: Opt = Opt {
    long: "opt",
    short: Some('o'),
    action: Action::Append,
    value: "[PROTO:]KEY=VALUE",
    default: None,
    help: "Backend option (repeatable); see `fsf --help`",
};
const TEST_SERVICES: Opt = flag(
    "test-services",
    None,
    "Use the FSFAST_TEST_* settings of scripts/test-services.sh as option defaults",
);
const JSON: Opt = flag("json", None, "Machine-readable JSON output");
const STATS: Opt = flag(
    "stats",
    None,
    "Print engine request counters to stderr when done",
);
const QUIET: Opt = flag(
    "quiet",
    Some('q'),
    "Suppress progress and summary lines on stderr",
);
const RECORD: Opt = Opt {
    long: "record",
    short: None,
    action: Action::Once,
    value: "PATH",
    default: None,
    help: "Write a workload trace (JSON lines, paths as ordinals) of every backend call to PATH; a second filesystem writes PATH.2, ...",
};
const VERBOSE: Opt = Opt {
    long: "verbose",
    short: Some('v'),
    action: Action::Count,
    value: "",
    default: None,
    help: "More log output on stderr (-v info, -vv debug, -vvv trace; RUST_LOG overrides)",
};
const HELP: Opt = Opt {
    long: "help",
    short: Some('h'),
    action: Action::Help,
    value: "",
    default: None,
    help: "Print help",
};
const VERSION: Opt = Opt {
    long: "version",
    short: Some('V'),
    action: Action::Version,
    value: "",
    default: None,
    help: "Print version",
};

const LONG: Opt = flag("long", Some('l'), "Type, size, modification time and name");

/// Default of `cp --jobs`.
const CP_JOBS: usize = 8;

/// The command line of `fsf`: every subcommand lists its own options, then
/// the program's (which are accepted on both sides of the subcommand).
pub static PROGRAM: Program = Program {
    name: "fsf",
    version: env!("CARGO_PKG_VERSION"),
    about: ABOUT,
    after_help: AFTER_HELP,
    options: &[
        OPT,
        TEST_SERVICES,
        JSON,
        STATS,
        QUIET,
        RECORD,
        VERBOSE,
        HELP,
        VERSION,
    ],
    commands: &[
        Command {
            name: "ls",
            about: "List a directory (or a file)",
            options: &[
                LONG,
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[location("URL", "Location")],
        },
        Command {
            name: "info",
            about: "Print the fsspec info() dict of a path as JSON",
            options: &[
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[location("URL", "Location")],
        },
        Command {
            name: "find",
            about: "Recursive listing",
            options: &[
                value("maxdepth", None, "N", None, "Maximum depth"),
                flag("withdirs", None, "Include directories"),
                LONG,
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[location("URL", "Location")],
        },
        Command {
            name: "cat",
            about: "Write a file (or a byte range of it) to stdout",
            options: &[
                value("start", None, "N", None, "First byte (inclusive)"),
                value("end", None, "N", None, "End byte (exclusive)"),
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[location("URL", "Location")],
        },
        Command {
            name: "cp",
            about: "Copy files: local<->remote, remote<->remote (server-side within one filesystem)",
            options: &[
                flag("recursive", Some('r'), "Copy directories recursively"),
                value(
                    "jobs",
                    Some('j'),
                    "N",
                    Some("8"),
                    "Files copied in parallel",
                ),
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[
                location("SRC", "Source location"),
                location(
                    "DST",
                    "Destination (an existing directory or a trailing / copies into it)",
                ),
            ],
        },
        Command {
            name: "rm",
            about: "Delete files (and trees with -r)",
            options: &[
                flag("recursive", Some('r'), "Delete directories recursively"),
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[LOCATIONS],
        },
        Command {
            name: "mkdir",
            about: "Create directories (buckets/containers at the top level of object stores)",
            options: &[
                flag(
                    "parents",
                    Some('p'),
                    "Create parents; no error if it exists",
                ),
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[LOCATIONS],
        },
        Command {
            name: "protocols",
            about: "List the compiled-in protocols",
            options: &[
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[],
        },
        Command {
            name: "bench",
            about: "Run benchmark workloads against a location (everything is created under a unique prefix and removed afterwards)",
            options: &[
                value(
                    "workloads",
                    Some('w'),
                    "LIST",
                    Some("all"),
                    "Comma-separated workloads: W1 seq-read, W2 seq-write, W3 small-read, W4 small-write, W5 metadata, W6 random-read, W7 copy, W8 delete, or all",
                ),
                value(
                    "size",
                    None,
                    "SIZE",
                    Some("64MiB"),
                    "Large file size for W1/W2/W6",
                ),
                value(
                    "file-size",
                    None,
                    "SIZE",
                    Some("16KiB"),
                    "Small file size for W3/W4/W5/W7/W8",
                ),
                value("count", None, "N", Some("256"), "Number of small files"),
                value(
                    "concurrency",
                    Some('c'),
                    "N",
                    Some("16"),
                    "Operations in flight",
                ),
                value(
                    "io-concurrency",
                    None,
                    "N",
                    Some("backend hint"),
                    "Requests in flight within one large read (W1)",
                ),
                value(
                    "block-size",
                    None,
                    "SIZE",
                    Some("backend hint"),
                    "W1 read request size and W2 write chunk size",
                ),
                value(
                    "range-size",
                    None,
                    "SIZE",
                    Some("256KiB"),
                    "Length of each W6 random read",
                ),
                value(
                    "ranges",
                    None,
                    "N",
                    Some("256"),
                    "Random reads per W6 iteration",
                ),
                value(
                    "dirs",
                    None,
                    "N",
                    Some("count/64"),
                    "Directories of the W5 tree",
                ),
                value(
                    "info-count",
                    None,
                    "N",
                    Some("all"),
                    "W5: info on only the first N files, 0 for none",
                ),
                value(
                    "iterations",
                    Some('n'),
                    "N",
                    Some("3"),
                    "Measured iterations per workload",
                ),
                value("warmup", None, "N", Some("1"), "Untimed warm-up iterations"),
                value(
                    "seed",
                    None,
                    "N",
                    Some("24301"),
                    "Seed for random offsets and payload",
                ),
                value(
                    "dest",
                    None,
                    "URL",
                    None,
                    "W7: copy to this location (another filesystem) instead of within the target",
                ),
                flag("keep", None, "Do not delete the benchmark prefix"),
                flag(
                    "create",
                    None,
                    "Create the target directory/bucket when missing (and remove it afterwards)",
                ),
                OPT,
                TEST_SERVICES,
                JSON,
                STATS,
                QUIET,
                RECORD,
                VERBOSE,
                HELP,
            ],
            positionals: &[location(
                "URL",
                "Directory, bucket or container to benchmark in",
            )],
        },
    ],
};

fn usage(cmd: &str, m: impl std::fmt::Display) -> Error {
    Error::invalid_input(format!("{cmd}: {m}"))
}

fn get_num<T: std::str::FromStr>(m: &Matches, name: &str) -> Result<Option<T>> {
    match m.value(name) {
        None => Ok(None),
        Some(s) => s
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| usage(&format!("--{name}"), format!("invalid number {s:?}"))),
    }
}

fn get_size(m: &Matches, name: &str) -> Result<Option<u64>> {
    m.value(name)
        .map(|s| parse_size(s).map_err(|e| usage(&format!("--{name}"), e.message())))
        .transpose()
}

fn bench_config(m: &Matches) -> Result<BenchConfig> {
    let d = BenchConfig::default();
    let cfg = BenchConfig {
        workloads: match m.value("workloads") {
            Some(list) => Workload::parse_list(list)?,
            None => d.workloads,
        },
        size: get_size(m, "size")?.unwrap_or(d.size),
        file_size: get_size(m, "file-size")?.unwrap_or(d.file_size),
        count: get_num(m, "count")?.unwrap_or(d.count),
        concurrency: get_num(m, "concurrency")?.unwrap_or(d.concurrency),
        io_concurrency: get_num(m, "io-concurrency")?,
        block_size: get_size(m, "block-size")?
            .map(|b| usize::try_from(b).map_err(|_| usage("--block-size", "too large")))
            .transpose()?,
        range_size: get_size(m, "range-size")?.unwrap_or(d.range_size),
        ranges: get_num(m, "ranges")?.unwrap_or(d.ranges),
        dirs: get_num(m, "dirs")?,
        info_count: get_num(m, "info-count")?,
        iterations: get_num(m, "iterations")?.unwrap_or(d.iterations),
        warmup: get_num(m, "warmup")?.unwrap_or(d.warmup),
        seed: get_num(m, "seed")?.unwrap_or(d.seed),
        keep: m.flag("keep"),
        create: m.flag("create"),
        dest: m.value("dest").map(str::to_owned),
    };
    cfg.validate()?;
    Ok(cfg)
}

/// Why a command line yields no command to run.
enum Refusal {
    /// Help, version or a usage error, with its text.
    Stop(Stop),
    /// A value an option does not accept, and the subcommand it was for.
    Invalid(&'static str, Error),
}

fn parse<I, T>(args: I) -> std::result::Result<Cli, Refusal>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // The first argument is the program's own name.
    let m = PROGRAM
        .parse(args.into_iter().skip(1).map(Into::into))
        .map_err(Refusal::Stop)?;
    from_matches(&m).map_err(|e| Refusal::Invalid(m.command.name, e))
}

/// Parse a command line (the program's name first). `Err(Ok(stop))` is a
/// help, version or usage outcome to print; `Err(Err(..))` an invalid
/// value.
pub fn parse_args<I, T>(args: I) -> std::result::Result<Cli, std::result::Result<Stop, Error>>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    parse(args).map_err(|r| match r {
        Refusal::Stop(s) => Ok(s),
        Refusal::Invalid(_, e) => Err(e),
    })
}

fn from_matches(m: &Matches) -> Result<Cli> {
    // Options before the subcommand first, so later ones win.
    let opts = m
        .values("opt")
        .into_iter()
        .map(parse_opt)
        .collect::<Result<Vec<_>>>()?;
    let url = || m.positional(0).to_owned();
    let command = match m.command.name {
        "ls" => Cmd::Ls {
            url: url(),
            long: m.flag("long"),
        },
        "info" => Cmd::Info { url: url() },
        "find" => Cmd::Find {
            url: url(),
            maxdepth: get_num(m, "maxdepth")?,
            withdirs: m.flag("withdirs"),
            long: m.flag("long"),
        },
        "cat" => {
            let start = get_num(m, "start")?;
            let end = get_num(m, "end")?;
            if let (Some(s), Some(e)) = (start, end)
                && e < s
            {
                return Err(usage("cat", "--end must not be before --start"));
            }
            Cmd::Cat {
                url: url(),
                start,
                end,
            }
        }
        "cp" => {
            let jobs = get_num(m, "jobs")?.unwrap_or(CP_JOBS);
            if jobs == 0 {
                return Err(usage("cp", "--jobs must be at least 1"));
            }
            Cmd::Cp {
                src: m.positional(0).to_owned(),
                dst: m.positional(1).to_owned(),
                recursive: m.flag("recursive"),
                jobs,
            }
        }
        "rm" => Cmd::Rm {
            urls: m.positionals().to_vec(),
            recursive: m.flag("recursive"),
        },
        "mkdir" => Cmd::Mkdir {
            urls: m.positionals().to_vec(),
            parents: m.flag("parents"),
        },
        "protocols" => Cmd::Protocols,
        "bench" => Cmd::Bench {
            url: url(),
            config: bench_config(m)?,
        },
        other => return Err(usage(other, "unknown command")),
    };
    Ok(Cli {
        opts,
        test_services: m.flag("test-services"),
        json: m.flag("json"),
        stats: m.flag("stats"),
        quiet: m.flag("quiet"),
        verbose: u8::try_from(m.count("verbose")).unwrap_or(u8::MAX),
        record: m.value("record").map(std::path::PathBuf::from),
        command,
    })
}

fn init_logging(verbose: u8) {
    use tracing_subscriber::EnvFilter;
    let default = match verbose {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Run a parsed command. Returns the process exit code.
pub async fn run(cli: Cli) -> Result<i32> {
    let env = |k: &str| std::env::var(k).ok();
    let mut session = Session::new(OptionSet::new(cli.opts.clone(), cli.test_services, &env)?);
    if let Some(p) = &cli.record {
        session.record_to(p.clone());
    }
    let res = dispatch(&cli, &session).await;
    if cli.stats {
        let mut err = std::io::stderr().lock();
        for (proto, b) in session.built() {
            if let Some(s) = &b.stats {
                let c = ops::Counters::of(&s.snapshot());
                let _ = writeln!(err, "stats[{proto}]: {}", c.line());
            }
        }
    }
    session.close().await;
    res
}

async fn dispatch(cli: &Cli, session: &Session) -> Result<i32> {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr();
    let quiet = cli.quiet;
    match &cli.command {
        Cmd::Ls { url, long } => commands::ls(session, url, *long, cli.json, &mut out).await?,
        Cmd::Info { url } => commands::info(session, url, &mut out).await?,
        Cmd::Find {
            url,
            maxdepth,
            withdirs,
            long,
        } => {
            commands::find(
                session, url, *maxdepth, *withdirs, *long, cli.json, &mut out,
            )
            .await?
        }
        Cmd::Cat { url, start, end } => commands::cat(session, url, *start, *end, &mut out).await?,
        Cmd::Cp {
            src,
            dst,
            recursive,
            jobs,
        } => commands::cp(session, src, dst, *recursive, *jobs, quiet, &mut err).await?,
        Cmd::Rm { urls, recursive } => {
            let u: Vec<&str> = urls.iter().map(String::as_str).collect();
            commands::rm(session, &u, *recursive, quiet, &mut err).await?
        }
        Cmd::Mkdir { urls, parents } => {
            let u: Vec<&str> = urls.iter().map(String::as_str).collect();
            commands::mkdir(session, &u, *parents).await?
        }
        Cmd::Protocols => {
            for b in backends::BACKENDS {
                writeln!(out, "{}", b.protocols.join(" ")).map_err(commands::out_err)?;
            }
        }
        Cmd::Bench { url, config } => {
            drop(out);
            return run_bench(session, url, config, cli.json, quiet).await;
        }
    }
    Ok(0)
}

async fn run_bench(
    session: &Session,
    url: &str,
    config: &BenchConfig,
    json: bool,
    quiet: bool,
) -> Result<i32> {
    let progress = |s: &str| {
        if !quiet {
            eprintln!("fsf: {s}");
        }
    };
    let on_result = |r: &bench::WorkloadResult| {
        if !json {
            let mut o = std::io::stdout().lock();
            let _ = writeln!(o, "{}", r.human());
            let _ = o.flush();
        }
    };
    // Poll the Ctrl-C future once right away: that installs the handler
    // before the benchmark creates anything, so an early interrupt is
    // handled (with cleanup) instead of killing the process.
    let mut sigint = Box::pin(tokio::signal::ctrl_c());
    let early = futures::FutureExt::now_or_never(&mut sigint);
    let cancel = async move {
        let res = match early {
            Some(r) => r,
            None => sigint.await,
        };
        if res.is_err() {
            // No signal handling available: never cancel.
            std::future::pending::<()>().await;
        }
    };
    let report = bench::run_bench(session, url, config, &progress, &on_result, cancel).await?;
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &report.to_json())
            .map_err(|e| Error::new(ErrorKind::Io, e.to_string()))?;
        writeln!(out).map_err(commands::out_err)?;
    } else {
        let c = &report.cleanup;
        if c.ran {
            writeln!(
                out,
                "cleanup: removed {} file(s), {} director(y/ies) under {}",
                c.files, c.dirs, report.prefix
            )
            .map_err(commands::out_err)?;
        } else {
            writeln!(out, "kept {}", report.prefix).map_err(commands::out_err)?;
        }
    }
    // The benchmark's own error first: cleanup after a failure usually
    // fails the same way (a dead server) and must not bury the cause.
    if let Some(e) = &report.error {
        eprintln!("fsf: error: {e}");
    }
    for e in &report.cleanup.errors {
        if report.error.is_some() {
            eprintln!("fsf: cleanup after the error above also failed: {e}");
        } else {
            eprintln!("fsf: cleanup failed: {e}");
        }
    }
    if report.error.is_some() {
        // 128 + SIGINT, as shells report an interrupted command.
        return Ok(if report.interrupted { 130 } else { 1 });
    }
    Ok(if report.cleanup.errors.is_empty() {
        0
    } else {
        1
    })
}

/// The `fsf` entry point: parse `args`, run, return the exit code
/// (0 success, 1 failure, 2 usage error, 130 benchmark interrupted).
pub fn main_with_args<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match parse(args) {
        Ok(c) => c,
        Err(Refusal::Stop(stop)) => {
            let _ = stop.print();
            return stop.exit_code();
        }
        Err(Refusal::Invalid(command, e)) => {
            eprintln!("fsf: error: {e}\n\nFor more information, try 'fsf {command} --help'.");
            return 2;
        }
    };
    init_logging(cli.verbose);
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("fsf")
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fsf: error: cannot start the runtime: {e}");
            return 1;
        }
    };
    let code = match rt.block_on(run(cli)) {
        Ok(code) => code,
        Err(e) if commands::is_broken_pipe(&e) => 0,
        Err(e) => {
            eprintln!("fsf: error: {}", commands::error_chain(&e));
            1
        }
    };
    // Do not wait for lingering background tasks (pool reapers, ...).
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        let mut v = vec!["fsf"];
        v.extend_from_slice(args);
        match parse_args(v) {
            Ok(c) => c,
            Err(Ok(e)) => panic!("{e}"),
            Err(Err(e)) => panic!("{e}"),
        }
    }

    fn parse_err(args: &[&str]) -> bool {
        let mut v = vec!["fsf"];
        v.extend_from_slice(args);
        parse_args(v).is_err()
    }

    #[test]
    fn global_options_anywhere() {
        let c = parse(&[
            "--opt",
            "key=a",
            "ls",
            "-l",
            "memory://x",
            "-o",
            "s3:secret=b",
            "--json",
        ]);
        assert_eq!(c.opts.len(), 2);
        assert!(c.json);
        assert!(matches!(c.command, Cmd::Ls { long: true, ref url } if url == "memory://x"));
        let c = parse(&["--test-services", "-vv", "--stats", "info", "/tmp"]);
        assert!(c.test_services && c.stats);
        assert_eq!(c.verbose, 2);
    }

    #[test]
    fn subcommands() {
        let c = parse(&["cp", "-r", "-j", "4", "a", "s3://b/c/"]);
        assert!(matches!(
            c.command,
            Cmd::Cp {
                recursive: true,
                jobs: 4,
                ..
            }
        ));
        let c = parse(&["cp", "a", "b"]);
        assert!(matches!(
            c.command,
            Cmd::Cp {
                recursive: false,
                jobs: 8,
                ..
            }
        ));
        let c = parse(&["rm", "-r", "a", "b"]);
        assert!(matches!(c.command, Cmd::Rm { recursive: true, ref urls } if urls.len() == 2));
        let c = parse(&["mkdir", "-p", "x"]);
        assert!(matches!(c.command, Cmd::Mkdir { parents: true, .. }));
        let c = parse(&["cat", "--start", "5", "--end", "10", "x"]);
        assert!(matches!(
            c.command,
            Cmd::Cat {
                start: Some(5),
                end: Some(10),
                ..
            }
        ));
        let c = parse(&["find", "--maxdepth", "2", "--withdirs", "x"]);
        assert!(matches!(
            c.command,
            Cmd::Find {
                maxdepth: Some(2),
                withdirs: true,
                ..
            }
        ));
        assert!(matches!(parse(&["protocols"]).command, Cmd::Protocols));
    }

    #[test]
    fn invalid_command_lines() {
        assert!(parse_err(&[]));
        assert!(parse_err(&["ls"]));
        assert!(parse_err(&["cp", "a"]));
        assert!(parse_err(&["cp", "-j", "0", "a", "b"]));
        assert!(parse_err(&["cat", "--start", "9", "--end", "1", "x"]));
        assert!(parse_err(&["cat", "--start", "x", "y"]));
        assert!(parse_err(&["--opt", "novalue", "ls", "x"]));
        assert!(parse_err(&["bench", "x", "--size", "12Q"]));
        assert!(parse_err(&["bench", "x", "-w", "W9"]));
        assert!(parse_err(&["bench", "x", "-n", "0"]));
        assert!(parse_err(&["frobnicate"]));
    }

    #[test]
    fn bench_flags() {
        let c = parse(&[
            "bench",
            "memory://b",
            "-w",
            "W1,W6",
            "--size",
            "1MiB",
            "--file-size",
            "1k",
            "--count",
            "10",
            "-c",
            "4",
            "--io-concurrency",
            "2",
            "--block-size",
            "64KiB",
            "--range-size",
            "4k",
            "--ranges",
            "20",
            "--dirs",
            "3",
            "-n",
            "2",
            "--warmup",
            "0",
            "--seed",
            "7",
            "--keep",
            "--create",
            "--dest",
            "/tmp/x",
        ]);
        let Cmd::Bench { url, config } = c.command else {
            panic!("not bench")
        };
        assert_eq!(url, "memory://b");
        assert_eq!(config.workloads, vec![Workload::W1, Workload::W6]);
        assert_eq!(config.size, 1 << 20);
        assert_eq!(config.file_size, 1024);
        assert_eq!(config.count, 10);
        assert_eq!(config.concurrency, 4);
        assert_eq!(config.io_concurrency, Some(2));
        assert_eq!(config.block_size, Some(64 << 10));
        assert_eq!(config.range_size, 4096);
        assert_eq!(config.ranges, 20);
        assert_eq!(config.dirs, Some(3));
        assert_eq!(config.iterations, 2);
        assert_eq!(config.warmup, 0);
        assert_eq!(config.seed, 7);
        assert!(config.keep && config.create);
        assert_eq!(config.dest.as_deref(), Some("/tmp/x"));
        // Repeated value flags: the last one wins.
        let Cmd::Bench { config, .. } = parse(&[
            "bench", "x", "--size", "1MiB", "--size", "2MiB", "--keep", "--keep",
        ])
        .command
        else {
            panic!()
        };
        assert_eq!(config.size, 2 << 20);
        let Cmd::Bench { config, .. } = parse(&["bench", "x"]).command else {
            panic!()
        };
        assert_eq!(config.workloads.len(), 8);
        assert_eq!(config.iterations, 3);
    }
}
