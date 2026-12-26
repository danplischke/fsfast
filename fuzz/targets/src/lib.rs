//! Structure-aware fuzz targets for every parser and codec in fsfast
//! (DST plan, section 4.8).
//!
//! Each target is a plain `fn(&[u8])` that panics when an oracle fails:
//!
//! * **no panic** in the code under test;
//! * **bounded allocation**: the peak of live heap bytes during the call
//!   stays below a budget proportional to the input length
//!   ([`alloc::check`]);
//! * **round trip**: for codecs with both directions, whatever decodes
//!   re-encodes and decodes to the same value, and values built from the
//!   input (`*_roundtrip` targets) survive `decode(encode(v)) == v`;
//! * **differential** where a reference is cheap: the S3 and Azure XML
//!   parsers against each other, the three ISO 8601 parsers against each
//!   other, the ssh_config glob matcher against a reference matcher, the
//!   DEFLATE decoders against flate2, the HTTP value types against the
//!   `http` crate, the HTTP/1.1 response head against `httparse`, the
//!   chunked decoder and the HPACK decoder against a second one each, the
//!   JSON parser and writer against `serde_json`.
//!   The HTTP/2 frame codec writes again what it read.
//!
//! The same functions are driven by libFuzzer (`fuzz/fuzz_targets/*.rs`,
//! nightly, `cargo fuzz`) and by a deterministic replay of the committed
//! corpora and regressions on the pinned stable toolchain
//! (`tests/replay.rs`). See `docs/dst/fuzzing.md`.

/// Installs the allocator that [`alloc::check`] measures with, in the final
/// binary.
pub use fsfast_testkit::install_measuring_allocator as install_counting_allocator;

pub mod alloc;
pub mod config;
pub mod deflate;
pub mod ftp;
pub mod h1;
pub mod h2_conn;
pub mod h2_frames;
pub mod hpack;
pub mod http;
pub mod http_fields;
pub mod json;
mod naive;
pub mod objstore;
pub mod sftp;
pub mod smb;
pub mod ssh;
pub mod ssh_session;
pub mod ssh_transport;
pub mod text;

use std::path::{Path, PathBuf};

/// A fuzz target: its name (also the libFuzzer binary and the corpus
/// directory name) and its entry point.
pub type Target = (&'static str, fn(&[u8]));

/// Every target, in the order the nightly job runs them.
pub const TARGETS: &[Target] = &[
    ("smb_frame", smb::smb_frame),
    ("smb_message", smb::smb_message),
    ("smb_fscc", smb::smb_fscc),
    ("smb_auth", smb::smb_auth),
    ("smb_transform", smb::smb_transform),
    ("smb_roundtrip", smb::smb_roundtrip),
    ("sftp_packet", sftp::sftp_packet),
    ("sftp_frames", sftp::sftp_frames),
    ("sftp_roundtrip", sftp::sftp_roundtrip),
    ("s3_xml", objstore::s3_xml),
    ("azure_xml", objstore::azure_xml),
    ("gcs_json", objstore::gcs_json),
    ("http_links", http::http_links),
    ("http_headers", http::http_headers),
    ("no_proxy", http::no_proxy),
    ("http_fields", http_fields::http_fields),
    ("h1_response", h1::h1_response),
    ("h1_body", h1::h1_body),
    ("h2_frames", h2_frames::h2_frames),
    ("h2_conn", h2_conn::h2_conn),
    ("hpack_decode", hpack::hpack_decode),
    ("hpack_roundtrip", hpack::hpack_roundtrip),
    ("ssh_config", sftp::ssh_config),
    ("known_hosts", sftp::known_hosts),
    ("sftp_url", sftp::sftp_url),
    ("azure_connstr", config::azure_connstr),
    ("aws_config", config::aws_config),
    ("s3_paths", config::s3_paths),
    ("paths", config::paths),
    ("cli_args", config::cli_args),
    ("deflate_inflate", deflate::deflate_inflate),
    ("deflate_zlib", deflate::deflate_zlib),
    ("deflate_gzip", deflate::deflate_gzip),
    ("deflate_ssh", deflate::deflate_ssh),
    ("deflate_roundtrip", deflate::deflate_roundtrip),
    ("ssh_private_key", ssh::ssh_private_key),
    ("ssh_public_key", ssh::ssh_public_key),
    ("ssh_wire", ssh::ssh_wire),
    ("ssh_kex", ssh::ssh_kex),
    ("ssh_kex_dh", ssh::ssh_kex_dh),
    ("ssh_transport", ssh_transport::ssh_transport),
    (
        "ssh_transport_packets",
        ssh_transport::ssh_transport_packets,
    ),
    ("ssh_auth", ssh_session::ssh_auth),
    ("ssh_channel", ssh_session::ssh_channel),
    ("ssh_agent", ssh_session::ssh_agent),
    ("ssh_verify", ssh_session::ssh_verify),
    ("text_codecs", text::text_codecs),
    ("http_date", text::http_date),
    ("json", json::json),
    ("ftp_reply", ftp::ftp_reply),
    ("ftp_mlsx", ftp::ftp_mlsx),
    ("ftp_list", ftp::ftp_list),
    ("ftp_passive", ftp::ftp_passive),
];

/// The entry point of target `name`.
pub fn target(name: &str) -> Option<fn(&[u8])> {
    TARGETS.iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
}

/// Seed inputs for every target, built from valid encodings and the
/// existing test vectors (`gen-seeds` writes them under `fuzz/corpus/`).
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out = smb::seeds();
    out.extend(smb_reference_seeds());
    out.extend(sftp::seeds());
    out.extend(objstore::seeds());
    out.extend(http::seeds());
    out.extend(http_fields::seeds());
    out.extend(h1::seeds());
    out.extend(h2_frames::seeds());
    out.extend(h2_conn::seeds());
    out.extend(hpack::seeds());
    out.extend(config::seeds());
    out.extend(deflate::seeds());
    out.extend(ssh::seeds());
    out.extend(ssh_transport::seeds());
    out.extend(ssh_session::seeds());
    out.extend(text::seeds());
    out.extend(json::seeds());
    out.extend(ftp::seeds());
    out
}

/// The smbprotocol/pyspnego reference vectors of `fsfast-smb-proto`
/// (`src/reference_vectors.rs`) as seeds.
fn smb_reference_seeds() -> Vec<(&'static str, Vec<u8>)> {
    const SRC: &str = include_str!("../../../crates/fsfast-smb-proto/src/reference_vectors.rs");
    let mut out = Vec::new();
    for line in SRC.lines() {
        let Some(rest) = line.trim().strip_prefix("pub(crate) const ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(": &str = \"") else {
            continue;
        };
        let Some(hex) = value.strip_suffix("\";") else {
            continue;
        };
        let Some(bytes) = decode_hex(hex) else {
            continue;
        };
        let target = if name.starts_with("NTLM_") || name.starts_with("SPNEGO_") {
            "smb_auth"
        } else if name.starts_with("MSG_") {
            "smb_frame"
        } else if name.starts_with("ENC_AES") || name.starts_with("SIGN_") {
            "smb_transform"
        } else if name.starts_with("FSCTL_") {
            "smb_fscc"
        } else {
            continue;
        };
        let bytes = match target {
            "smb_frame" => {
                let mut v = vec![64u8];
                v.extend_from_slice(&[0, 0, 0, 0]);
                let n = bytes.len() as u32;
                v[2..5].copy_from_slice(&n.to_be_bytes()[1..]);
                v.extend_from_slice(&bytes);
                v
            }
            "smb_fscc" => [
                vec![if name.contains("INTERFACES") { 7 } else { 11 }],
                bytes,
            ]
            .concat(),
            _ => bytes,
        };
        out.push((target, bytes));
    }
    out
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// `fuzz/` (the directory holding `corpus/` and `regressions/`).
pub fn fuzz_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("fuzz/targets has a parent")
        .to_path_buf()
}

/// The files of `fuzz/<kind>/<target>/`, sorted (deterministic order);
/// empty when the directory does not exist.
pub fn inputs(kind: &str, target: &str) -> Vec<PathBuf> {
    let dir = fuzz_dir().join(kind).join(target);
    let mut v: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .filter(|p| {
                // README/notes next to the inputs are not inputs.
                !p.extension().is_some_and(|e| e == "md")
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    v.sort();
    v
}
