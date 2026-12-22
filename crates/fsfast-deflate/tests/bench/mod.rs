//! The benchmark harness: inputs, interleaved timing and the table.
//!
//! Shared by `tests/throughput.rs` (ours against flate2's default
//! backend) and by scratch projects outside the repository that add
//! competitors which are not dependencies here (see `docs/BENCHMARKS.md`).
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::time::Instant;

/// One implementation under measurement.
pub trait Codec {
    /// The name in the table.
    fn name(&self) -> String;
    /// Raw DEFLATE of `data` at `level` (1, 6 or 9).
    fn deflate(&self, data: &[u8], level: u8) -> Vec<u8>;
    /// Inflates a raw DEFLATE stream of `size` bytes of output.
    fn inflate(&self, data: &[u8], size: usize) -> Vec<u8>;
    /// Decodes a gzip file (`gzip` true) or a zlib stream of `size` bytes
    /// of output, checksum included; `None` if there is no such form.
    fn container_decode(&self, _data: &[u8], _size: usize, _gzip: bool) -> Option<Vec<u8>> {
        None
    }
    /// Writes a gzip file or a zlib stream at level 6.
    fn container_encode(&self, _data: &[u8], _gzip: bool) -> Option<Vec<u8>> {
        None
    }
    /// The CRC-32 of `data` alone; `None` if the codec does not offer it.
    fn crc32(&self, _data: &[u8]) -> Option<u32> {
        None
    }
    /// The Adler-32 of `data` alone; `None` if the codec does not offer
    /// it.
    fn adler32(&self, _data: &[u8]) -> Option<u32> {
        None
    }
    /// Compresses the packets as one zlib stream flushed after each packet
    /// (RFC 4253, 6.2), at level 6; `None` if there is no streaming form.
    fn ssh_compress(&self, _packets: &[&[u8]]) -> Option<Vec<Vec<u8>>> {
        None
    }
    /// Decompresses such packets, none of which is larger than
    /// `max_packet` uncompressed; returns the total size.
    fn ssh_decompress(&self, _packets: &[Vec<u8>], _max_packet: usize) -> Option<usize> {
        None
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 32) as u8).collect()
    }
}

/// The repository's own Rust sources, concatenated (and repeated, if they
/// are fewer than `size` bytes).
fn text(size: usize) -> Vec<u8> {
    fn walk(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path
                    .file_name()
                    .is_some_and(|n| n != "target" && n != ".git")
                {
                    walk(&path, files);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let root = std::env::var("FSFAST_BENCH_SOURCES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates"));
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    let mut once = Vec::new();
    for file in files {
        once.extend(std::fs::read(file).unwrap_or_default());
    }
    assert!(!once.is_empty(), "no sources found under {root:?}");
    let mut out = Vec::with_capacity(size + once.len());
    while out.len() < size {
        out.extend_from_slice(&once);
    }
    out.truncate(size);
    out
}

/// JSON lines as a service logs them: repeated keys, a few values that
/// vary (time, ids, paths, durations).
fn log(size: usize) -> Vec<u8> {
    use std::io::Write;
    let mut rng = Rng(0x5eed_1234);
    let levels = ["INFO", "INFO", "INFO", "DEBUG", "WARN", "ERROR"];
    let methods = ["GET", "GET", "GET", "PUT", "HEAD", "DELETE", "POST"];
    let buckets = ["warehouse", "landing-zone", "ml-artifacts", "tmp"];
    let dirs = [
        "year=2026",
        "events",
        "parquet",
        "checkpoints",
        "_delta_log",
    ];
    let mut out = Vec::with_capacity(size + 512);
    let mut time = 1_797_000_000_000u64;
    while out.len() < size {
        time += rng.below(40);
        let status = if rng.below(50) == 0 { 503 } else { 200 };
        writeln!(
            out,
            "{{\"ts\":{time},\"level\":\"{}\",\"target\":\"fsfast::s3::client\",\"req\":\"{:016x}\",\"method\":\"{}\",\"bucket\":\"{}\",\"key\":\"{}/{}/part-{:05}-{:08x}.snappy.parquet\",\"status\":{status},\"bytes\":{},\"elapsed_us\":{},\"retries\":{}}}",
            levels[rng.below(6) as usize],
            rng.next(),
            methods[rng.below(7) as usize],
            buckets[rng.below(4) as usize],
            dirs[rng.below(5) as usize],
            dirs[rng.below(5) as usize],
            rng.below(2000),
            rng.next() as u32,
            rng.below(8 << 20),
            500 + rng.below(90_000),
            rng.below(50) / 48,
        )
        .unwrap();
    }
    out.truncate(size);
    out
}

/// Stretches of text, random bytes, zeros, little-endian counters and log
/// lines in turn, 16 to 272 KiB each.
fn mixed(size: usize, text: &[u8], log: &[u8]) -> Vec<u8> {
    let mut rng = Rng(77);
    let mut out = Vec::with_capacity(size + (1 << 19));
    let mut kind = 0u32;
    while out.len() < size {
        let n = (16 << 10) + rng.below(256 << 10) as usize;
        let at = out.len();
        match kind % 5 {
            0 => out.extend(text.iter().cycle().skip(at % text.len()).take(n)),
            1 => out.extend(rng.bytes(n)),
            2 => out.resize(at + n, 0),
            3 => {
                let base = rng.next() as u32;
                for i in 0..(n / 4) as u32 {
                    out.extend_from_slice(&base.wrapping_add(i * 3).to_le_bytes());
                }
            }
            _ => out.extend(log.iter().cycle().skip(at % log.len()).take(n)),
        }
        kind += 1;
    }
    out.truncate(size);
    out
}

fn mib_per_s(bytes: usize, seconds: f64) -> f64 {
    bytes as f64 / (1 << 20) as f64 / seconds
}

/// Runs every closure once per round, in turn, so that a disturbance of
/// the machine hits all of them alike. Returns per closure the fastest and
/// the median time in seconds.
fn interleaved(runs: usize, fs: &mut [&mut dyn FnMut()]) -> Vec<(f64, f64)> {
    let mut times = vec![Vec::with_capacity(runs); fs.len()];
    for _ in 0..runs {
        for (f, t) in fs.iter_mut().zip(&mut times) {
            let start = Instant::now();
            f();
            t.push(start.elapsed().as_secs_f64());
        }
    }
    times
        .into_iter()
        .map(|mut t| {
            t.sort_by(f64::total_cmp);
            (t[0], t[t.len() / 2])
        })
        .collect()
}

fn row(what: &str, bytes: usize, names: &[String], times: &[(f64, f64)], ratios: Option<&[f64]>) {
    let mut line = format!("| {what:<34} |");
    for (i, (name, (min, median))) in names.iter().zip(times).enumerate() {
        let ratio = ratios.map_or(String::new(), |r| format!(" r={:.4}", r[i]));
        line.push_str(&format!(
            " {name} {:8.1} / {:8.1}{ratio} |",
            mib_per_s(bytes, *min),
            mib_per_s(bytes, *median)
        ));
    }
    if let (Some((ours, _)), Some(best)) = (
        times.first(),
        times.iter().skip(1).map(|t| t.0).min_by(f64::total_cmp),
    ) {
        line.push_str(&format!(" ours/best other {:.2} |", best / ours));
    }
    println!("{line}");
}

/// Measures every codec on every input and prints the table. Settings
/// from the environment: `FSFAST_BENCH_MIB` (input size, default 16),
/// `FSFAST_BENCH_RUNS` (default 9), `FSFAST_BENCH_FILTER` (only rows
/// whose label contains this).
pub fn run(codecs: &[&dyn Codec]) {
    let size = env_usize("FSFAST_BENCH_MIB", 16) << 20;
    let runs = env_usize("FSFAST_BENCH_RUNS", 9);
    let filter = std::env::var("FSFAST_BENCH_FILTER").unwrap_or_default();
    let wanted = |label: &str| filter.split(',').any(|f| label.contains(f));
    let names: Vec<String> = codecs.iter().map(|c| c.name()).collect();
    println!(
        "input {} MiB, {runs} runs interleaved, cells: MiB/s of uncompressed data, fastest / median; r = compressed size / input size",
        size >> 20
    );

    let text = text(size);
    let log = log(size);
    let random = Rng(99).bytes(size);
    let mixed = mixed(size, &text, &log);
    for (name, input) in [
        ("text", &text),
        ("log", &log),
        ("mixed", &mixed),
        ("random", &random),
    ] {
        for level in [1u8, 6, 9] {
            let label = format!("{name} deflate L{level}");
            let streams: Vec<Vec<u8>> = codecs.iter().map(|c| c.deflate(input, level)).collect();
            if wanted(&label) {
                let mut closures: Vec<Box<dyn FnMut()>> = codecs
                    .iter()
                    .map(|c| {
                        Box::new(move || {
                            std::hint::black_box(c.deflate(input, level));
                        }) as Box<dyn FnMut()>
                    })
                    .collect();
                let mut refs: Vec<&mut dyn FnMut()> = closures
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn FnMut())
                    .collect();
                let times = interleaved(runs, &mut refs);
                let ratios: Vec<f64> = streams
                    .iter()
                    .map(|s| s.len() as f64 / input.len() as f64)
                    .collect();
                row(&label, input.len(), &names, &times, Some(&ratios));
            }
            if level != 6 && !(level == 1 && name == "text") {
                continue;
            }
            for (maker, stream) in names.iter().zip(&streams) {
                let label = format!("{name} inflate of {maker} L{level}");
                if !wanted(&label) {
                    continue;
                }
                for c in codecs {
                    assert!(c.inflate(stream, input.len()) == *input, "{}", c.name());
                }
                let mut closures: Vec<Box<dyn FnMut()>> = codecs
                    .iter()
                    .map(|c| {
                        Box::new(move || {
                            std::hint::black_box(c.inflate(stream, input.len()));
                        }) as Box<dyn FnMut()>
                    })
                    .collect();
                let mut refs: Vec<&mut dyn FnMut()> = closures
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn FnMut())
                    .collect();
                let times = interleaved(runs, &mut refs);
                row(&label, input.len(), &names, &times, None);
            }
        }
    }

    // The checksums alone, over the whole input in one call and in pieces
    // of 4 KiB (what a decoder with a small output buffer does).
    type Sum = fn(&dyn Codec, &[u8]) -> Option<u32>;
    let sums: [(&str, Sum); 2] = [
        ("crc32", |c, d| c.crc32(d)),
        ("adler32", |c, d| c.adler32(d)),
    ];
    for (what, sum) in sums {
        let with: Vec<&&dyn Codec> = codecs
            .iter()
            .filter(|c| sum(**c, &random).is_some())
            .collect();
        let names: Vec<String> = with.iter().map(|c| c.name()).collect();
        let first = with.first().and_then(|c| sum(**c, &random));
        for c in &with {
            assert_eq!(sum(**c, &random), first, "{}", c.name());
        }
        for (pieces, piece) in [("whole", size), ("4 KiB pieces", 4 << 10)] {
            let label = format!("random {what} {pieces}");
            if !wanted(&label) {
                continue;
            }
            let random = &random;
            let mut closures: Vec<Box<dyn FnMut()>> = with
                .iter()
                .map(|c| {
                    Box::new(move || {
                        for part in random.chunks(piece) {
                            std::hint::black_box(sum(**c, std::hint::black_box(part)));
                        }
                    }) as Box<dyn FnMut()>
                })
                .collect();
            let mut refs: Vec<&mut dyn FnMut()> = closures
                .iter_mut()
                .map(|c| &mut **c as &mut dyn FnMut())
                .collect();
            let times = interleaved(runs, &mut refs);
            row(&label, size, &names, &times, None);
        }
    }

    // The containers, whose checksums are part of the work: gzip
    // (CRC-32) and zlib (Adler-32) of the text and of random bytes (where
    // the checksum is nearly all of the work).
    for (name, input) in [("text", &text), ("random", &random)] {
        for (container, gzip) in [("gzip", true), ("zlib", false)] {
            let stream = if gzip {
                fsfast_deflate::gzip::compress(input, fsfast_deflate::Level::DEFAULT)
            } else {
                fsfast_deflate::zlib::compress(input, fsfast_deflate::Level::DEFAULT)
            };
            let with: Vec<&&dyn Codec> = codecs
                .iter()
                .filter(|c| c.container_decode(&stream, input.len(), gzip).as_ref() == Some(input))
                .collect();
            let names: Vec<String> = with.iter().map(|c| c.name()).collect();
            let label = format!("{name} {container} decode L6");
            if wanted(&label) {
                let stream = &stream;
                let mut closures: Vec<Box<dyn FnMut()>> = with
                    .iter()
                    .map(|c| {
                        Box::new(move || {
                            std::hint::black_box(c.container_decode(stream, input.len(), gzip));
                        }) as Box<dyn FnMut()>
                    })
                    .collect();
                let mut refs: Vec<&mut dyn FnMut()> = closures
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn FnMut())
                    .collect();
                let times = interleaved(runs, &mut refs);
                row(&label, input.len(), &names, &times, None);
            }
            let label = format!("{name} {container} encode L6");
            if wanted(&label) {
                let sizes: Vec<f64> = with
                    .iter()
                    .map(|c| {
                        c.container_encode(input, gzip).map_or(0, |s| s.len()) as f64
                            / input.len() as f64
                    })
                    .collect();
                let mut closures: Vec<Box<dyn FnMut()>> = with
                    .iter()
                    .map(|c| {
                        Box::new(move || {
                            std::hint::black_box(c.container_encode(input, gzip));
                        }) as Box<dyn FnMut()>
                    })
                    .collect();
                let mut refs: Vec<&mut dyn FnMut()> = closures
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn FnMut())
                    .collect();
                let times = interleaved(runs, &mut refs);
                row(&label, input.len(), &names, &times, Some(&sizes));
            }
        }
    }

    // SSH: one stream per direction, flushed per packet. 4 MiB of each
    // input in packets of each size (1 MiB for the smallest).
    for (name, input) in [("text", &text), ("log", &log)] {
        for packet in [100usize, 1 << 10, 32 << 10] {
            let total = if packet == 100 { 1 << 20 } else { 4 << 20 }.min(size);
            let data = &input[..total];
            let packets: Vec<&[u8]> = data.chunks(packet).collect();
            let label = format!("{name} ssh compress {packet} B packets");
            let with: Vec<(&&dyn Codec, Vec<Vec<u8>>)> = codecs
                .iter()
                .filter_map(|c| c.ssh_compress(&packets).map(|s| (c, s)))
                .collect();
            let names: Vec<String> = with.iter().map(|(c, _)| c.name()).collect();
            if wanted(&label) {
                let mut closures: Vec<Box<dyn FnMut()>> = with
                    .iter()
                    .map(|(c, _)| {
                        let packets = &packets;
                        Box::new(move || {
                            std::hint::black_box(c.ssh_compress(packets));
                        }) as Box<dyn FnMut()>
                    })
                    .collect();
                let mut refs: Vec<&mut dyn FnMut()> = closures
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn FnMut())
                    .collect();
                let times = interleaved(runs, &mut refs);
                let ratios: Vec<f64> = with
                    .iter()
                    .map(|(_, s)| s.iter().map(Vec::len).sum::<usize>() as f64 / total as f64)
                    .collect();
                row(&label, total, &names, &times, Some(&ratios));
            }
            for (maker, stream) in &with {
                let label = format!("{name} ssh decompress {packet} B of {}", maker.name());
                if !wanted(&label) {
                    continue;
                }
                // The limit a transport passes is its largest packet, not
                // the size of the one at hand (RFC 4253, 6.1: 32768 bytes
                // of uncompressed payload must be accepted).
                let packet = 32_768;
                for (c, _) in &with {
                    assert_eq!(
                        c.ssh_decompress(stream, packet),
                        Some(total),
                        "{}",
                        c.name()
                    );
                }
                let mut closures: Vec<Box<dyn FnMut()>> = with
                    .iter()
                    .map(|(c, _)| {
                        Box::new(move || {
                            std::hint::black_box(c.ssh_decompress(stream, packet));
                        }) as Box<dyn FnMut()>
                    })
                    .collect();
                let mut refs: Vec<&mut dyn FnMut()> = closures
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn FnMut())
                    .collect();
                let times = interleaved(runs, &mut refs);
                row(&label, total, &names, &times, None);
            }
        }
    }
}

/// flate2 with whatever backend it was built with.
pub struct Flate2(pub &'static str);

impl Codec for Flate2 {
    fn name(&self) -> String {
        self.0.to_string()
    }
    fn deflate(&self, data: &[u8], level: u8) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::DeflateEncoder::new(
            Vec::with_capacity(data.len() / 2),
            flate2::Compression::new(u32::from(level)),
        );
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }
    fn inflate(&self, data: &[u8], size: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(size);
        flate2::Decompress::new(false)
            .decompress_vec(data, &mut out, flate2::FlushDecompress::Finish)
            .unwrap();
        out
    }
    fn container_decode(&self, data: &[u8], size: usize, gzip: bool) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut out = Vec::with_capacity(size);
        if gzip {
            flate2::read::GzDecoder::new(data)
                .read_to_end(&mut out)
                .ok()?;
        } else {
            flate2::read::ZlibDecoder::new(data)
                .read_to_end(&mut out)
                .ok()?;
        }
        Some(out)
    }
    fn crc32(&self, data: &[u8]) -> Option<u32> {
        // crc32fast; flate2 does not export an Adler-32.
        let mut c = flate2::Crc::new();
        c.update(data);
        Some(c.sum())
    }
    fn container_encode(&self, data: &[u8], gzip: bool) -> Option<Vec<u8>> {
        use std::io::Write;
        let out = Vec::with_capacity(data.len() / 2);
        let level = flate2::Compression::new(6);
        if gzip {
            let mut e = flate2::write::GzEncoder::new(out, level);
            e.write_all(data).ok()?;
            e.finish().ok()
        } else {
            let mut e = flate2::write::ZlibEncoder::new(out, level);
            e.write_all(data).ok()?;
            e.finish().ok()
        }
    }
    fn ssh_compress(&self, packets: &[&[u8]]) -> Option<Vec<Vec<u8>>> {
        // What OpenSSH does (packet.c, compress_buffer): deflate with
        // Z_PARTIAL_FLUSH until the output buffer is not filled.
        let mut z = flate2::Compress::new(flate2::Compression::new(6), true);
        let mut all = Vec::with_capacity(packets.len());
        for packet in packets {
            let mut out = Vec::with_capacity(packet.len() / 2 + 64);
            let mut rest = *packet;
            loop {
                let before = z.total_in();
                z.compress_vec(rest, &mut out, flate2::FlushCompress::Partial)
                    .unwrap();
                rest = &rest[(z.total_in() - before) as usize..];
                if rest.is_empty() && out.len() < out.capacity() {
                    break;
                }
                out.reserve(out.capacity().max(64));
            }
            all.push(out);
        }
        Some(all)
    }
    fn ssh_decompress(&self, packets: &[Vec<u8>], max_packet: usize) -> Option<usize> {
        let mut z = flate2::Decompress::new(true);
        let mut out = Vec::with_capacity(max_packet + 64);
        let mut total = 0;
        for packet in packets {
            out.clear();
            let mut rest = &packet[..];
            loop {
                let before = z.total_in();
                z.decompress_vec(rest, &mut out, flate2::FlushDecompress::Sync)
                    .unwrap();
                rest = &rest[(z.total_in() - before) as usize..];
                if rest.is_empty() && out.len() < out.capacity() {
                    break;
                }
                out.reserve(out.capacity());
            }
            total += out.len();
        }
        Some(total)
    }
}

/// This crate.
pub struct Ours;

impl Codec for Ours {
    fn name(&self) -> String {
        "ours".to_string()
    }
    fn deflate(&self, data: &[u8], level: u8) -> Vec<u8> {
        fsfast_deflate::deflate(data, fsfast_deflate::Level::new(level).unwrap())
    }
    fn inflate(&self, data: &[u8], size: usize) -> Vec<u8> {
        fsfast_deflate::inflate(data, size).unwrap().0
    }
    fn container_decode(&self, data: &[u8], size: usize, gzip: bool) -> Option<Vec<u8>> {
        if gzip {
            fsfast_deflate::gzip::decompress(data, size).ok()
        } else {
            fsfast_deflate::zlib::decompress(data, size)
                .ok()
                .map(|r| r.0)
        }
    }
    fn crc32(&self, data: &[u8]) -> Option<u32> {
        Some(fsfast_deflate::crc32(data))
    }
    fn adler32(&self, data: &[u8]) -> Option<u32> {
        Some(fsfast_deflate::adler32(data))
    }
    fn container_encode(&self, data: &[u8], gzip: bool) -> Option<Vec<u8>> {
        let level = fsfast_deflate::Level::DEFAULT;
        Some(if gzip {
            fsfast_deflate::gzip::compress(data, level)
        } else {
            fsfast_deflate::zlib::compress(data, level)
        })
    }
    fn ssh_compress(&self, packets: &[&[u8]]) -> Option<Vec<Vec<u8>>> {
        let mut z = fsfast_deflate::ssh::SshCompressor::new(fsfast_deflate::Level::DEFAULT);
        Some(
            packets
                .iter()
                .map(|packet| {
                    let mut out = Vec::with_capacity(packet.len() / 2 + 64);
                    z.compress(packet, &mut out).unwrap();
                    out
                })
                .collect(),
        )
    }
    fn ssh_decompress(&self, packets: &[Vec<u8>], max_packet: usize) -> Option<usize> {
        let mut z = fsfast_deflate::ssh::SshDecompressor::new();
        let mut out = Vec::with_capacity(max_packet + 64);
        let mut total = 0;
        for packet in packets {
            out.clear();
            z.decompress(packet, &mut out, max_packet).unwrap();
            total += out.len();
        }
        Some(total)
    }
}
