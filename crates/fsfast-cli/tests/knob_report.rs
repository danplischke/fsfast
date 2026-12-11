//! The `knobs()` reports of every backend (ADR-0004 step 6): values equal
//! the effective values the backend uses, defaults equal a default
//! instance's values, and sources follow the pin table — absent and
//! forwarded options are `default`, explicit wire-shaping ones
//! `user-pinned` and explicit concurrency ones `user-ceiling` (owner
//! decision 8: concurrency options are ceilings).

use fsfast_core::{EXPLICIT_KEYS_OPTION, FileSystem, Options, Value};
use fsfast_engine::tune::pins::{Knob, KnobReport, KnobSource};

fn opts(pairs: &[(&str, Value)]) -> Options {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn listed(keys: &[&str]) -> (&'static str, Value) {
    (
        EXPLICIT_KEYS_OPTION,
        Value::List(keys.iter().map(|k| Value::Str((*k).into())).collect()),
    )
}

fn s3(pairs: &[(&str, Value)]) -> fsfast_s3::S3FileSystem {
    let env = fsfast_s3::profile::Env::from_map::<[(&str, &str); 0], _, _>([]);
    let mut o = opts(&[
        ("anon", Value::Bool(true)),
        ("endpoint_url", Value::Str("http://127.0.0.1:9".into())),
    ]);
    o.extend(opts(pairs));
    fsfast_s3::S3FileSystem::with_options(fsfast_s3::S3Options::parse_with_env(o, env).unwrap())
}

fn check(r: &KnobReport, k: Knob, value: u64, source: KnobSource) {
    let s = r.get(k).unwrap_or_else(|| panic!("{k:?} missing"));
    assert_eq!((s.value, s.source), (value, source), "{k:?}");
    assert!(s.lo <= s.value && s.value <= s.hi, "{k:?} bounds");
}

#[test]
fn s3_defaults_forwarded_and_explicit() {
    let fs = s3(&[]);
    let r = fs.knobs();
    let o = fs.options();
    check(
        &r,
        Knob::RequestSize,
        o.request_size as u64,
        KnobSource::Default,
    );
    check(&r, Knob::PartSize, o.part_size as u64, KnobSource::Default);
    check(&r, Knob::StreamsPerRead, 16, KnobSource::Default);
    check(&r, Knob::EndpointConcurrency, 256, KnobSource::Default);
    let h = fs.io_hints();
    check(&r, Knob::CoalesceGap, h.coalesce_gap, KnobSource::Default);
    check(&r, Knob::MaxCoalesced, h.max_coalesced, KnobSource::Default);
    for st in r.knobs.values() {
        assert_eq!(
            st.value, st.default,
            "a default instance reports its defaults"
        );
    }

    // The Python class forwards max_concurrency=10 although the user set
    // nothing: value 10, source default.
    let fs = s3(&[("max_concurrency", Value::Int(10)), listed(&[])]);
    check(&fs.knobs(), Knob::StreamsPerRead, 10, KnobSource::Default);

    // The same value set by the user is a ceiling (decision 8).
    let fs = s3(&[
        ("max_concurrency", Value::Int(10)),
        (
            "config_kwargs",
            Value::Map(opts(&[("max_pool_connections", Value::Int(50))])),
        ),
        listed(&["max_concurrency", "config_kwargs"]),
    ]);
    let r = fs.knobs();
    check(&r, Knob::StreamsPerRead, 10, KnobSource::UserCeiling);
    check(&r, Knob::UploadConcurrency, 10, KnobSource::UserCeiling);
    check(&r, Knob::EndpointConcurrency, 50, KnobSource::UserCeiling);
    check(&r, Knob::RequestSize, 8 << 20, KnobSource::Default);

    // No list at all (a Rust caller): everything present is explicit.
    let fs = s3(&[("default_block_size", Value::Int(8 << 20))]);
    let r = fs.knobs();
    check(&r, Knob::PartSize, 8 << 20, KnobSource::UserPinned);
}

#[test]
fn other_backends_report_their_effective_values() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _g = rt.enter();

    let env = fsfast_gcs::GcsEnv::from_pairs::<[(&str, &str); 0], _, _>([]);
    let gcs = fsfast_gcs::GCSFileSystem::from_options_with_env(
        opts(&[
            ("token", Value::Str("anon".into())),
            ("block_size", Value::Int(8 << 20)),
            listed(&["block_size"]),
        ]),
        env,
    )
    .unwrap();
    let r = gcs.knobs();
    check(
        &r,
        Knob::UploadChunkSize,
        gcs.options().upload_chunk_size as u64,
        KnobSource::UserPinned,
    );
    check(
        &r,
        Knob::RequestSize,
        gcs.io_hints().request_size as u64,
        KnobSource::Default,
    );

    let az = fsfast_azure::AzureBlobFileSystem::from_options_with_env(
        opts(&[
            ("account_name", Value::Str("acct".into())),
            ("anon", Value::Bool(true)),
            ("upload_concurrency", Value::Int(16)),
        ]),
        &|_| None,
    )
    .unwrap();
    let r = az.knobs();
    check(&r, Knob::UploadConcurrency, 16, KnobSource::UserCeiling);
    check(
        &r,
        Knob::UploadChunkSize,
        az.config().upload_block_size() as u64,
        KnobSource::Default,
    );
    check(
        &r,
        Knob::StreamsPerRead,
        az.io_hints().max_concurrency as u64,
        KnobSource::Default,
    );

    let http =
        fsfast_http::HttpFileSystem::from_options(opts(&[("block_size", Value::Int(1 << 20))]))
            .unwrap();
    let r = http.knobs();
    check(&r, Knob::RequestSize, 1 << 20, KnobSource::UserPinned);
    check(
        &r,
        Knob::StreamsPerRead,
        http.io_hints().max_concurrency as u64,
        KnobSource::Default,
    );

    let smb = fsfast_smb::SmbFileSystem::from_options(opts(&[
        ("host", Value::Str("127.0.0.1".into())),
        ("max_inflight", Value::Int(32)),
    ]))
    .unwrap();
    let r = smb.knobs();
    check(&r, Knob::SmbMaxInflight, 32, KnobSource::UserCeiling);
    check(
        &r,
        Knob::SmbReadChunk,
        smb.config().read_chunk_size as u64,
        KnobSource::Default,
    );
    assert_eq!(smb.signals(), Default::default(), "no connection yet");

    let sftp = fsfast_sftp::SftpFileSystem::from_options(opts(&[
        ("host", Value::Str("127.0.0.1".into())),
        ("connections", Value::Int(8)),
    ]))
    .unwrap();
    let r = sftp.knobs();
    check(&r, Knob::Connections, 8, KnobSource::UserCeiling);
    check(
        &r,
        Knob::SftpMaxInflight,
        sftp.config().max_inflight as u64,
        KnobSource::Default,
    );
    assert_eq!(
        sftp.signals().inflight_max,
        sftp.config().max_inflight as u64
    );
}
