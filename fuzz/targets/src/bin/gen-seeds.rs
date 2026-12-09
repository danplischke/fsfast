//! Write the seed inputs of every target to `fuzz/corpus/<target>/`.
//!
//! `cargo run -p fsfast-fuzz-targets --bin gen-seeds` (idempotent: file
//! names are a hash of the content, existing files are kept).

fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn main() -> std::io::Result<()> {
    let root = fsfast_fuzz_targets::fuzz_dir().join("corpus");
    let mut n = 0;
    for (target, data) in fsfast_fuzz_targets::seeds() {
        assert!(
            fsfast_fuzz_targets::target(target).is_some(),
            "seed for unknown target {target}"
        );
        let dir = root.join(target);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("seed-{:016x}", fnv1a(&data)));
        if !path.exists() {
            std::fs::write(&path, &data)?;
            n += 1;
        }
    }
    for (target, _) in fsfast_fuzz_targets::TARGETS {
        std::fs::create_dir_all(root.join(target))?;
    }
    println!("wrote {n} new seed files under {}", root.display());
    Ok(())
}
