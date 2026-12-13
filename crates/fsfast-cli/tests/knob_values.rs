//! Effective knob values per backend, from defaults and from typical
//! `storage_options`, compared with the values recorded at the commit
//! before the autotuner's A0b stage (ADR-0004: A0b changes no value).
//!
//! The probe below uses only APIs that existed before A0b (parsed option
//! structs, `io_hints()`, client configs), so the same file, run in a
//! checkout of that commit with `FSFAST_KNOB_SNAPSHOT_WRITE=<path>`, wrote
//! `tests/data/knobs_before_a0b.json`. `knob_report.rs` checks that the new
//! `knobs()` reports agree with these values.
//!
//! Deliberate default changes made after A0b are edited into the JSON by
//! hand, each listed here: SFTP `hints.max_concurrency` 32 -> 64 (W4r
//! small-file throughput at rtt80-100m).

use std::collections::BTreeMap;

use fsfast_core::{FileSystem, IoHints, Options, Value};

type Snapshot = BTreeMap<String, BTreeMap<String, u64>>;

fn opts(pairs: &[(&str, Value)]) -> Options {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn map(pairs: &[(&str, Value)]) -> Value {
    Value::Map(opts(pairs))
}

fn hints(out: &mut BTreeMap<String, u64>, h: IoHints) {
    out.insert("hints.request_size".into(), h.request_size as u64);
    out.insert("hints.max_concurrency".into(), h.max_concurrency as u64);
    out.insert("hints.coalesce_gap".into(), h.coalesce_gap);
    out.insert("hints.max_coalesced".into(), h.max_coalesced);
}

fn s3(o: Options) -> BTreeMap<String, u64> {
    let env = fsfast_s3::profile::Env::from_map::<[(&str, &str); 0], _, _>([]);
    let parsed = fsfast_s3::S3Options::parse_with_env(o, env).expect("s3 options");
    let fs = fsfast_s3::S3FileSystem::with_options(parsed);
    let p = fs.options();
    let mut m = BTreeMap::new();
    hints(&mut m, fs.io_hints());
    m.insert("request_size".into(), p.request_size as u64);
    m.insert("part_size".into(), p.part_size as u64);
    m.insert("copy_part_size".into(), p.copy_part_size);
    m.insert("max_concurrency".into(), p.max_concurrency as u64);
    m.insert("default_block_size".into(), p.default_block_size as u64);
    m.insert(
        "http.max_connections_per_host".into(),
        p.http.max_connections_per_host as u64,
    );
    m.insert(
        "http.initial_connections_per_host".into(),
        p.http.initial_connections_per_host as u64,
    );
    m
}

fn gcs(o: Options) -> BTreeMap<String, u64> {
    let env = fsfast_gcs::GcsEnv::from_pairs::<[(&str, &str); 0], _, _>([]);
    let fs = fsfast_gcs::GCSFileSystem::from_options_with_env(o, env).expect("gcs");
    let p = fs.options();
    let mut m = BTreeMap::new();
    hints(&mut m, fs.io_hints());
    m.insert("request_size".into(), p.request_size as u64);
    m.insert("max_concurrency".into(), p.max_concurrency as u64);
    m.insert("upload_chunk_size".into(), p.upload_chunk_size as u64);
    m.insert(
        "http.max_connections_per_host".into(),
        fs.http_client().config().max_connections_per_host as u64,
    );
    m
}

fn azure(o: Options) -> BTreeMap<String, u64> {
    let fs = fsfast_azure::AzureBlobFileSystem::from_options_with_env(o, &|_| None).expect("az");
    let c = fs.config();
    let mut m = BTreeMap::new();
    hints(&mut m, fs.io_hints());
    m.insert("request_size".into(), c.request_size as u64);
    m.insert("max_concurrency".into(), c.max_concurrency as u64);
    m.insert("upload_concurrency".into(), c.upload_concurrency as u64);
    m.insert("upload_block_size".into(), c.upload_block_size() as u64);
    m.insert(
        "http.max_connections_per_host".into(),
        c.http.max_connections_per_host as u64,
    );
    m
}

fn http(o: Options) -> BTreeMap<String, u64> {
    let fs = fsfast_http::HttpFileSystem::from_options(o).expect("http");
    let mut m = BTreeMap::new();
    hints(&mut m, fs.io_hints());
    m.insert("block_size".into(), fs.block_size() as u64);
    m.insert(
        "http.max_connections_per_host".into(),
        fs.client().config().max_connections_per_host as u64,
    );
    m
}

fn smb(o: Options) -> BTreeMap<String, u64> {
    let fs = fsfast_smb::SmbFileSystem::from_options(o).expect("smb");
    let c = fs.config();
    let mut m = BTreeMap::new();
    hints(&mut m, fs.io_hints());
    m.insert("read_chunk_size".into(), c.read_chunk_size as u64);
    m.insert("write_chunk_size".into(), c.write_chunk_size as u64);
    m.insert("max_inflight".into(), c.max_inflight as u64);
    m.insert("max_credits".into(), u64::from(c.max_credits));
    m.insert("connections".into(), c.connections as u64);
    m
}

fn sftp(o: Options) -> BTreeMap<String, u64> {
    let fs = fsfast_sftp::SftpFileSystem::from_options(o).expect("sftp");
    let c = fs.config();
    let mut m = BTreeMap::new();
    hints(&mut m, fs.io_hints());
    m.insert(
        "read_chunk_size".into(),
        c.read_chunk_size.unwrap_or(0) as u64,
    );
    m.insert(
        "write_chunk_size".into(),
        c.write_chunk_size.unwrap_or(0) as u64,
    );
    m.insert("max_inflight".into(), c.max_inflight as u64);
    m.insert("connections".into(), c.connections as u64);
    m
}

/// Every probed case: `(name, values)`.
pub fn snapshot() -> Snapshot {
    let s3_base = [
        ("anon", Value::Bool(true)),
        ("endpoint_url", Value::Str("http://127.0.0.1:9".into())),
    ];
    let with = |base: &[(&str, Value)], more: &[(&str, Value)]| {
        let mut o = opts(base);
        o.extend(opts(more));
        o
    };
    let gcs_base = [
        ("token", Value::Str("anon".into())),
        ("endpoint_url", Value::Str("http://127.0.0.1:9".into())),
    ];
    let az_base = [
        ("account_name", Value::Str("acct".into())),
        ("anon", Value::Bool(true)),
    ];
    let mut out = Snapshot::new();
    out.insert("s3/defaults".into(), s3(opts(&s3_base)));
    // What fsfast.S3FileSystem forwards for a plain constructor call.
    out.insert(
        "s3/python-class-defaults".into(),
        s3(with(
            &s3_base,
            &[
                ("max_concurrency", Value::Int(10)),
                ("default_cache_type", Value::Str("readahead".into())),
                ("strict_delete", Value::Bool(false)),
            ],
        )),
    );
    out.insert(
        "s3/typical".into(),
        s3(with(
            &s3_base,
            &[
                ("max_concurrency", Value::Int(32)),
                ("default_block_size", Value::Int(8 << 20)),
                ("request_size", Value::Int(16 << 20)),
                ("copy_part_size", Value::Int(128 << 20)),
                (
                    "config_kwargs",
                    map(&[("max_pool_connections", Value::Int(50))]),
                ),
            ],
        )),
    );
    out.insert(
        "s3/part-and-limit".into(),
        s3(with(
            &s3_base,
            &[
                ("part_size", Value::Int(32 << 20)),
                ("limit_per_host", Value::Int(8)),
            ],
        )),
    );
    out.insert("gcs/defaults".into(), gcs(opts(&gcs_base)));
    out.insert(
        "gcs/typical".into(),
        gcs(with(
            &gcs_base,
            &[
                ("block_size", Value::Int(8 << 20)),
                ("request_size", Value::Int(4 << 20)),
                ("max_concurrency", Value::Int(8)),
                ("limit_per_host", Value::Int(64)),
            ],
        )),
    );
    out.insert("azure/defaults".into(), azure(opts(&az_base)));
    out.insert(
        "azure/typical".into(),
        azure(with(
            &az_base,
            &[
                ("blocksize", Value::Int(4 << 20)),
                ("max_concurrency", Value::Int(4)),
                ("upload_concurrency", Value::Int(16)),
                ("request_size", Value::Int(2 << 20)),
            ],
        )),
    );
    out.insert("http/defaults".into(), http(Options::new()));
    out.insert(
        "http/typical".into(),
        http(opts(&[
            ("block_size", Value::Int(1 << 20)),
            ("limit_per_host", Value::Int(4)),
        ])),
    );
    out.insert(
        "http/streaming".into(),
        http(opts(&[("block_size", Value::Int(0))])),
    );
    let smb_base = [("host", Value::Str("127.0.0.1".into()))];
    out.insert("smb/defaults".into(), smb(opts(&smb_base)));
    out.insert(
        "smb/typical".into(),
        smb(with(
            &smb_base,
            &[
                ("read_chunk_size", Value::Int(1 << 20)),
                ("write_chunk_size", Value::Int(4 << 20)),
                ("max_inflight", Value::Int(32)),
                ("max_credits", Value::Int(512)),
                ("connections", Value::Int(2)),
            ],
        )),
    );
    let sftp_base = [("host", Value::Str("127.0.0.1".into()))];
    out.insert("sftp/defaults".into(), sftp(opts(&sftp_base)));
    out.insert(
        "sftp/typical".into(),
        sftp(with(
            &sftp_base,
            &[
                ("read_chunk_size", Value::Int(64 << 10)),
                ("max_inflight", Value::Int(128)),
                ("connections", Value::Int(8)),
            ],
        )),
    );
    out
}

fn in_runtime<T>(f: impl FnOnce() -> T) -> T {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _g = rt.enter();
    f()
}

#[test]
fn knob_values_match_the_values_before_a0b() {
    let now = in_runtime(snapshot);
    let json = serde_json::to_string_pretty(&now).expect("json");
    if let Ok(path) = std::env::var("FSFAST_KNOB_SNAPSHOT_WRITE") {
        std::fs::write(&path, json + "\n").expect("write snapshot");
        eprintln!("wrote {path}");
        return;
    }
    let before: Snapshot =
        serde_json::from_str(include_str!("data/knobs_before_a0b.json")).expect("baseline");
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        now.keys().collect::<Vec<_>>()
    );
    for (case, vals) in &before {
        assert_eq!(&now[case], vals, "effective knob values changed for {case}");
    }
}
