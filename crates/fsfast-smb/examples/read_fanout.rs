//! Measures what fsfast-py's direct `cat_file` does to an SMB handle: one
//! large read split into `part`-byte `read_at` calls, `conc` at a time
//! (`fsfast_engine::read_parallel_into`, as `DirectCat::fill`), with a
//! given `max_inflight`. Prints throughput, the peak credits outstanding
//! (sampled every millisecond; 1 credit = 64 KiB of READ in flight), the
//! latency of `info` calls on the same path (same connection) made every
//! 100 ms during the read (what the READs in flight make other operations
//! wait), and the process's peak RSS (`VmHWM`). Run one configuration per
//! process:
//!
//! ```text
//! eval "$(scripts/test-services.sh env)"
//! cargo run --release -p fsfast-smb --example read_fanout -- \
//!     --mb 256 --conc 64 --part 2097152 --max-inflight 16 --reps 3
//! ```
//!
//! Uses `FSFAST_TEST_SMB_{HOST,PORT,USER,PASSWORD,SHARE}`; the test file is
//! created once and kept (`/<share>/fsfast-fanout/big-<mb>`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use fsfast_core::{FileSystem, Options, ReadOptions, Value, WriteOptions};
use fsfast_smb::SmbFileSystem;

fn arg(name: &str, default: u64) -> u64 {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map_or(default, |v| v.parse().expect(name))
}

fn vm_hwm_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or(0)
}

#[tokio::main]
async fn main() {
    let mb = arg("--mb", 256);
    let conc = arg("--conc", 64) as usize;
    let part = arg("--part", 2 << 20) as usize;
    let max_inflight = arg("--max-inflight", 16);
    let reps = arg("--reps", 3);
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_owned());
    let share = env("FSFAST_TEST_SMB_SHARE", "data");
    let mut o = Options::new();
    o.insert(
        "host".into(),
        Value::Str(std::env::var("FSFAST_TEST_SMB_HOST").expect("FSFAST_TEST_SMB_HOST")),
    );
    o.insert(
        "port".into(),
        Value::Int(env("FSFAST_TEST_SMB_PORT", "445").parse().unwrap()),
    );
    o.insert(
        "username".into(),
        Value::Str(env("FSFAST_TEST_SMB_USER", "fsfast")),
    );
    o.insert(
        "password".into(),
        Value::Str(env("FSFAST_TEST_SMB_PASSWORD", "fsfastpw")),
    );
    o.insert("max_inflight".into(), Value::Int(max_inflight as i64));
    let fs = Arc::new(SmbFileSystem::from_options(o).unwrap());
    let dir = format!("/{share}/fsfast-fanout");
    let path = format!("{dir}/big-{mb}");
    let size = mb << 20;
    if fs.info(&path).await.map(|i| i.size).ok() != Some(size) {
        fs.mkdir(&dir, true).await.ok();
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        fs.pipe_file(&path, Bytes::from(data), &WriteOptions::default())
            .await
            .unwrap();
    }
    let base_kb = vm_hwm_kb();
    let mut rates = Vec::new();
    let mut peak = 0u64;
    let mut info_ms: Vec<f64> = Vec::new();
    for _ in 0..reps {
        let h = fs.open_read(&path, &ReadOptions::default()).await.unwrap();
        let mut dst = vec![0u8; size as usize];
        let stop = Arc::new(AtomicBool::new(false));
        let sampler = {
            let (fs, stop) = (fs.clone(), stop.clone());
            tokio::spawn(async move {
                let mut p = 0;
                while !stop.load(Ordering::Relaxed) {
                    p = p.max(fs.signals().credits_outstanding);
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                p
            })
        };
        let prober = {
            let (fs, stop, path) = (fs.clone(), stop.clone(), path.clone());
            tokio::spawn(async move {
                let mut v = Vec::new();
                tokio::time::sleep(Duration::from_millis(100)).await;
                while !stop.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    fs.info(&path).await.unwrap();
                    v.push(t.elapsed().as_secs_f64() * 1e3);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                v
            })
        };
        let t = Instant::now();
        let n = fsfast_engine::read_parallel_into(&h, 0, &mut dst, part, conc, None)
            .await
            .unwrap();
        let secs = t.elapsed().as_secs_f64();
        stop.store(true, Ordering::Relaxed);
        peak = peak.max(sampler.await.unwrap());
        info_ms.extend(prober.await.unwrap());
        assert_eq!(n as u64, size);
        assert_eq!(dst[12345], (12345 % 251) as u8);
        h.close().await.unwrap();
        rates.push(size as f64 / secs / 1e6);
    }
    info_ms.sort_by(f64::total_cmp);
    let q = |f: f64| {
        info_ms
            .get(((info_ms.len() as f64 - 1.0) * f).round() as usize)
            .copied()
            .unwrap_or(f64::NAN)
    };
    println!(
        "{{\"mb\": {mb}, \"conc\": {conc}, \"part\": {part}, \"max_inflight\": {max_inflight}, \
         \"mb_s\": {rates:.1?}, \"peak_credits\": {peak}, \"peak_inflight_mib\": {}, \
         \"info_n\": {}, \"info_p50_ms\": {:.1}, \"info_max_ms\": {:.1}, \
         \"hwm_before_mib\": {}, \"hwm_mib\": {}}}",
        peak * 64 / 1024,
        info_ms.len(),
        q(0.5),
        q(1.0),
        base_kb / 1024,
        vm_hwm_kb() / 1024
    );
}
