//! Configuration strings and paths: Azure connection strings and SAS
//! tokens, AWS config/credentials files and `credential_process` command
//! lines, S3 paths/ARNs/endpoints and SigV4 canonicalisation of untrusted
//! keys and queries, SMB/Azure/GCS/core path helpers, and the `fsf` CLI's
//! argument, location, `--opt` and size parsers.

use std::time::{Duration, UNIX_EPOCH};

use arbitrary::Unstructured;
use fsfast_http_transport::Url;
use fsfast_http_transport::header::HeaderMap;

use crate::alloc::{Budget, check};

fn lossy(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

/// `azure_connstr`: connection strings, SAS detection/normalisation and
/// the Azure URL/path helpers. `quote` round-trips through `unquote`.
pub fn azure_connstr(data: &[u8]) {
    check("azure_connstr", data.len(), Budget::DEFAULT, || {
        let s = lossy(data);
        if let Ok(c) = fsfast_azure::connstr::ConnectionString::parse(&s) {
            let _ = format!("{c:?}");
        }
        let _ = fsfast_azure::connstr::is_sas_token(&s);
        let _ = fsfast_azure::auth::sas::normalize_sas(&s);
        let _ = fsfast_azure::auth::token::normalize_authority(&s);
        let _ = fsfast_azure::path::strip_protocol(&s);
        let _ = fsfast_azure::path::kwargs_from_url(&s);
        for va in [false, true] {
            let p = fsfast_azure::path::split_path(&s, va);
            let _ = p.full();
            let _ = fsfast_azure::path::split_dir_path(&s, va);
        }
        for keep in [false, true] {
            let q = fsfast_azure::path::quote(&s, keep);
            assert_eq!(fsfast_azure::path::unquote(&q), s, "azure quote/unquote");
        }
        let _ = fsfast_azure::path::unquote(&s);
        0
    });
}

/// `aws_config`: `~/.aws/config` and `~/.aws/credentials` (the input split
/// at the first NUL byte), profile lookups, configured endpoints, and
/// `credential_process` command-line splitting.
pub fn aws_config(data: &[u8]) {
    check("aws_config", data.len(), Budget::DEFAULT, || {
        let s = lossy(data);
        let (config, creds) = s.split_once('\0').unwrap_or((&s, ""));
        let _ = fsfast_s3::profile::parse_ini(config);
        let files = fsfast_s3::profile::ProfileFiles::from_texts(Some(config), Some(creds));
        let env = fsfast_s3::profile::Env::from_map([("AWS_ENDPOINT_URL_STS", "")]);
        for p in ["default", "dev", "a b"] {
            let _ = files.profile(p);
            let _ = files.get(p, "region");
            let _ = files.nested(p, "s3", "addressing_style");
            let _ = files.endpoint_url(p, "s3");
            let _ = fsfast_s3::profile::configured_endpoint(&env, &files, p, "s3");
            if let Some(cmd) = files.get(p, "credential_process") {
                let _ = fsfast_s3::credentials::shell_split(cmd);
            }
        }
        let _ = fsfast_s3::credentials::shell_split(config);
        0
    });
}

/// `s3_paths`: s3fs path splitting (with access-point ARNs), virtual-host
/// checks, endpoint parsing, URL building, SigV4 signing and presigning of
/// untrusted keys and query values, and the percent-encoding round trip.
pub fn s3_paths(data: &[u8]) {
    check("s3_paths", data.len(), Budget::DEFAULT, || {
        let s = lossy(data);
        let _ = fsfast_s3::path::strip_protocol(&s);
        let _ = fsfast_s3::path::parent(&s);
        for va in [false, true] {
            let p = fsfast_s3::path::split_path(&s, va);
            let _ = p.full();
            let _ = p.is_arn();
            let _ = fsfast_s3::path::is_virtual_hostable(&p.bucket, false);
            let _ = fsfast_s3::path::is_virtual_hostable(&p.bucket, true);
        }
        // Percent-encoding round trip (keys are encoded once, `/` kept).
        for keep in [false, true] {
            let enc = fsfast_s3::encode::uri_encode(&s, keep);
            assert_eq!(
                fsfast_s3::encode::url_decode_plus(&enc),
                s,
                "uri_encode round trip"
            );
        }
        let _ = fsfast_s3::encode::url_decode_plus(&s);
        let _ = fsfast_s3::endpoint::Addressing::parse(&s);
        let _ = fsfast_s3::endpoint::Endpoint::custom(&s);
        // A request for bucket/key from the input, signed and presigned.
        let (bucket, key) = s.split_once('/').unwrap_or(("bucket", &s));
        let mut u = Unstructured::new(data);
        let query: Vec<(String, String)> = (0..u.int_in_range(0..=3u8).unwrap_or(0))
            .map(|i| {
                let k: String = u.arbitrary().unwrap_or_default();
                let v: String = u.arbitrary().unwrap_or_default();
                (if i == 0 { "versionId".to_owned() } else { k }, v)
            })
            .collect();
        let creds = fsfast_s3::credentials::Credentials::new(
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            Some("token".into()),
            None,
        );
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for ep in [
            fsfast_s3::endpoint::Endpoint::aws(),
            fsfast_s3::endpoint::Endpoint::custom("http://127.0.0.1:9000").unwrap(),
        ] {
            let Ok(url) = ep.url(Some(bucket), Some(key), &query, "us-east-1") else {
                continue;
            };
            check_signing(&url, &creds, now);
        }
        if let Ok(url) = Url::parse(&s) {
            check_signing(&url, &creds, now);
        }
        0
    });
}

fn check_signing(
    url: &Url,
    creds: &fsfast_s3::credentials::Credentials,
    now: std::time::SystemTime,
) {
    let _ = fsfast_s3::sigv4::host_header(url);
    let _ = fsfast_s3::sigv4::canonical_query(url);
    let signer = fsfast_s3::sigv4::Signer::new("s3");
    let mut h = HeaderMap::new();
    let _ = signer.sign(
        "GET",
        url,
        &mut h,
        fsfast_s3::sigv4::UNSIGNED_PAYLOAD,
        creds,
        "us-east-1",
        now,
    );
    let _ = signer.presign(
        "GET",
        url,
        creds,
        "us-east-1",
        now,
        Duration::from_secs(3600),
    );
}

/// `paths`: the protocol-stripping, parent and kwargs helpers of the SMB,
/// GCS and core path modules (fsspec `_strip_protocol`,
/// `_get_kwargs_from_urls`, `_parent`).
pub fn paths(data: &[u8]) {
    check("paths", data.len(), Budget::DEFAULT, || {
        let s = lossy(data);
        let _ = fsfast_smb::config::strip_protocol(&s);
        let _ = fsfast_smb::config::get_kwargs_from_urls(&s);
        let _ = fsfast_smb::config::parent(&s);
        let _ = fsfast_smb::config::parse_dialect(&s);
        let _ = fsfast_gcs::path::strip_protocol(&s);
        let _ = fsfast_gcs::path::parent(&s);
        for va in [false, true] {
            let _ = fsfast_gcs::path::split_path(&s, va).full();
        }
        let _ = fsfast_gcs::path::quote(&s);
        let _ = fsfast_gcs::path::quote_keep_slash(&s);
        let _ = fsfast_core::path::normalize(&s);
        let _ = fsfast_core::path::parent(&s);
        let _ = fsfast_core::path::basename(&s);
        let (a, b) = s.split_once('\0').unwrap_or((&s, "x"));
        let _ = fsfast_core::path::join(a, b);
        let _ = fsfast_core::path::depth_below(a, b);
        let anc = fsfast_core::path::ancestors(&s);
        assert!(anc.len() <= s.len() + 1, "more ancestors than characters");
        0
    });
}

/// `cli_args`: the `fsf` command line. The input split at NUL bytes is the
/// argument vector (after `fsf`); each argument also goes through the
/// location, `--opt` and size parsers. Oracles: no panic; a size that
/// parses re-parses from its decimal form; `redact_url` never keeps the
/// password of a `user:password@` URL.
pub fn cli_args(data: &[u8]) {
    check("cli_args", data.len(), Budget::DEFAULT, || {
        let s = lossy(data);
        let args: Vec<&str> = s.split('\0').collect();
        let argv = std::iter::once("fsf").chain(args.iter().copied());
        let _ = fsfast_cli::cli::parse_args(argv);
        for a in &args {
            let _ = fsfast_cli::target::scheme(a);
            let _ = fsfast_cli::target::parse_location(a);
            let _ = fsfast_cli::options::parse_opt(a);
            let _ = fsfast_cli::options::auto_value(a);
            if let Ok(n) = fsfast_cli::units::parse_size(a) {
                assert_eq!(
                    fsfast_cli::units::parse_size(&n.to_string()).ok(),
                    Some(n),
                    "parse_size({a:?}) = {n} does not re-parse"
                );
                let _ = fsfast_cli::units::format_bytes(n);
            }
            let red = fsfast_cli::target::redact_url(a);
            if let Some(i) = a.find("://") {
                let auth_start = i + 3;
                let auth_end = a[auth_start..]
                    .find(['/', '?', '#'])
                    .map_or(a.len(), |j| auth_start + j);
                let authority = &a[auth_start..auth_end];
                if let Some(at) = authority.rfind('@')
                    && let Some((user, pw)) = authority[..at].split_once(':')
                    && pw.len() >= 4
                    // `***` is the redaction marker itself.
                    && !pw.contains('*')
                    && !user.contains(pw)
                    && !a[..auth_start].contains(pw)
                    && !authority[at..].contains(pw)
                    && !a[auth_end..].contains(pw)
                {
                    assert!(
                        !red.contains(pw),
                        "redact_url({a:?}) leaked the password: {red}"
                    );
                }
            }
        }
        0
    });
}

/// Seed inputs for the configuration and CLI targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for c in [
        "DefaultEndpointsProtocol=https;AccountName=acct;AccountKey=a2V5;EndpointSuffix=core.windows.net",
        "UseDevelopmentStorage=true",
        "BlobEndpoint=http://127.0.0.1:10000/devstoreaccount1;SharedAccessSignature=sv=2021&sig=abc%3D",
        "AccountName=a;AccountKey=k;BlobEndpoint=https://a.blob.core.windows.net/;SecondaryEndpoint=x",
        "abfs://container@account.dfs.core.windows.net/dir/file%20name.txt?versionid=2024",
        "?sv=2021-08-06&ss=b&srt=sco&sp=rl&se=2030-01-01T00:00:00Z&sig=x%2By",
    ] {
        out.push(("azure_connstr", c.as_bytes().to_vec()));
    }
    out.push((
        "aws_config",
        b"[default]\nregion = eu-west-1\ns3 =\n  addressing_style = path\n  endpoint_url = http://x\n\
          [profile dev]\nsource_profile = default\nrole_arn = arn:aws:iam::1:role/r\n\
          credential_process = /bin/creds --profile \"dev x\" 'a b' c\\ d\nservices = svc\n\
          [services svc]\ns3 =\n  endpoint_url = http://svc\n[sso-session s]\nsso_region = us-east-1\n\
          \0[default]\naws_access_key_id = AK\naws_secret_access_key = SK # comment\n[dev]\naws_session_token=T\n"
            .to_vec(),
    ));
    for p in [
        "s3://bucket/key/with spaces/and+plus?versionId=abc",
        "arn:aws:s3:us-east-1:123456789012:accesspoint/my-ap/some/key",
        "arn:aws:s3-outposts:us-west-2:123:outpost/op-1/accesspoint/ap/k",
        "my.bucket.with.dots/a/../b/./c",
        "https://s3.eu-west-1.amazonaws.com/b/k?x-id=GetObject&partNumber=1",
    ] {
        out.push(("s3_paths", p.as_bytes().to_vec()));
    }
    for p in [
        "smb://user:pw@server:445/share/dir/file.txt",
        "//server/share\\dir\\x",
        "gs://bucket/obj#123",
        "gcs://b/a/b/c/",
        "a/b/../c\0d",
        "3.1.1",
    ] {
        out.push(("paths", p.as_bytes().to_vec()));
    }
    for a in [
        "ls\0-l\0s3://bucket/dir/",
        "cp\0-r\0--opt\0s3:anon=true\0./local dir/\0memory://x/",
        "cat\0https://user:secret@example.com/f.txt",
        "bench\x00--size\x001.5GiB\x00--block-size\x004K\x00--seed\x0042\x00memory://b",
        "rm\0-r\0abfs://",
        "info\0Grüße/日本語\0file:x",
        "--opt\0endpoint_url:=\"http://x\"\0ls\0simplecache::s3://b",
    ] {
        out.push(("cli_args", a.as_bytes().to_vec()));
    }
    out
}
