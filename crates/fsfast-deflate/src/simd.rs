//! Hardware kernels of the two checksums: the only module of the crate
//! with `unsafe` (plan decision D14).
//!
//! # What is unsafe here, and why it is sound
//!
//! The `unsafe` blocks in this file are of two kinds, and there is no
//! `unsafe fn`, no `transmute`, no pointer arithmetic and no unchecked
//! index:
//!
//! 1. A call of a function marked `#[target_feature(enable = ...)]` from a
//!    function that is not (one per kernel, in the functions directly
//!    below `mod arch`). Such a call is undefined behaviour only if the
//!    CPU lacks the feature, and each call sits directly behind the
//!    runtime detection of exactly the features the callee names.
//! 2. On aarch64 only, one load of sixteen bytes through a pointer
//!    (`load_u8`), whose pointer is that of a `&[u8; 16]`. It is there for
//!    speed and says what it costs to do without. On x86_64 a vector is
//!    built from integers by value (`u64::from_le_bytes`, then
//!    `_mm_set_epi64x`), which the compiler turns into one unaligned load,
//!    so that side has no pointer at all.
//!
//! Everything else is safe code: data is walked through slices and arrays
//! (`as_chunks`), and inside a `#[target_feature]` function the intrinsics
//! used take and return values and are safe functions. So no kernel can
//! read outside its slice, whatever its arithmetic does. A mistake in a
//! kernel can produce a wrong checksum but not memory unsafety, and a
//! wrong checksum is what the differential tests in `checksum.rs` look
//! for: every kernel the CPU has against the portable code, for every
//! length 0..=4096, every offset 0..64 and random splits.
//!
//! # Detection
//!
//! `is_aarch64_feature_detected!` / `is_x86_feature_detected!` are asked
//! on every call. The standard library caches the answer in an atomic
//! after the first question (and answers at compile time for features the
//! target always has, as on Apple silicon), so the cost is a load and a
//! branch; a second cache here would add nothing.
//!
//! # Targets
//!
//! aarch64 (little-endian, with NEON in the ABI) and x86_64 have kernels;
//! every other target gets the two functions below returning `None`, and
//! the portable code of `checksum.rs` does all the work, as it does on a
//! CPU without the features.
#![allow(unsafe_code)]

/// The CRC register after `data`, from the register `c` (both without the
/// conditioning of RFC 1952), or `None` when no kernel applies: the CPU
/// lacks the instructions or `data` is too short to gain.
#[inline]
pub(crate) fn crc32(c: u32, data: &[u8]) -> Option<u32> {
    arch::crc32(c, data)
}

/// The two Adler-32 sums after the whole blocks at the start of `data`,
/// both below 65521 as they were on entry, and the rest of `data` that the
/// caller has to add; or `None` when no kernel applies.
#[inline]
pub(crate) fn adler32(s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32, &[u8])> {
    arch::adler32(s1, s2, data)
}

/// A CRC kernel on its own, for the tests: `None` when the CPU lacks it or
/// the input is shorter than it takes.
#[cfg(test)]
pub(crate) type CrcKernel = fn(u32, &[u8]) -> Option<u32>;
/// An Adler-32 kernel on its own, for the tests.
#[cfg(test)]
pub(crate) type AdlerKernel = for<'a> fn(u32, u32, &'a [u8]) -> Option<(u32, u32, &'a [u8])>;

/// Every CRC kernel compiled for this target, by name.
#[cfg(test)]
pub(crate) fn crc_kernels() -> &'static [(&'static str, CrcKernel)] {
    arch::CRC_KERNELS
}

/// Every Adler-32 kernel compiled for this target, by name.
#[cfg(test)]
pub(crate) fn adler_kernels() -> &'static [(&'static str, AdlerKernel)] {
    arch::ADLER_KERNELS
}

/// What both architectures share: the constants and the folding loop.
#[cfg(any(
    target_arch = "x86_64",
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )
))]
mod common {
    /// The modulus of the Adler-32 sums.
    pub(super) const ADLER_BASE: u64 = 65521;
    /// Bytes after which the Adler-32 sums must be reduced (RFC 1950, 8.2).
    /// The kernels reduce after 5552 bytes (blocks of 16) or 5536 (blocks
    /// of 32), computing in `u64` what the vectors collected, so nothing
    /// can wrap: by the definition of this number the sums of that many
    /// bytes, started below 65521, are below 2^32.
    pub(super) const ADLER_NMAX: usize = 5552;

    /// Carry-less folding starts at four lanes of 16 bytes.
    pub(super) const FOLD_MIN: usize = 64;
    /// From here more lanes (sixteen on aarch64, eight on x86_64, which
    /// has sixteen vector registers in all): more multiplications in
    /// flight than the one dependency chain per lane allows with four.
    /// The longer collapse is paid back from a few hundred bytes on.
    pub(super) const FOLD_WIDE_MIN: usize = 512;

    /// x^n modulo the CRC-32 polynomial x^32 + x^26 + ... + 1 (04C11DB7),
    /// bit i of the result being the coefficient of x^i.
    const fn x_to_the(n: u32) -> u32 {
        let mut r: u32 = 1;
        let mut i = 0;
        while i < n {
            let carry = r & 0x8000_0000 != 0;
            r <<= 1;
            if carry {
                r ^= 0x04c1_1db7;
            }
            i += 1;
        }
        r
    }

    /// The two multipliers that move a 128-bit remainder `bits` bits
    /// forward in the message ("Fast CRC Computation for Generic
    /// Polynomials Using PCLMULQDQ Instruction", Gopal et al., Intel
    /// 2009, section "Folding").
    ///
    /// The CRC is bit-reflected: the lowest bit of a byte is the highest
    /// power of x. A 64-bit register `A` then stands for the polynomial
    /// a(x) with bit i at x^(63-i), and the carry-less product of two such
    /// registers, read as a 128-bit register, is a(x)·b(x)·x. A remainder
    /// `lo·x^64 + hi` moved forward by D bits is `lo·x^(D+64) + hi·x^D`,
    /// so the low half is multiplied by x^(D+63) and the high half by
    /// x^(D-1), both modulo the polynomial. A value r(x) of degree below
    /// 32, bit-reversed and shifted left by one, is the register of
    /// r(x)·x^31; hence the exponents D+32 and D-32.
    pub(super) const fn fold_key(bits: u32) -> [u64; 2] {
        [
            (x_to_the(bits + 32).reverse_bits() as u64) << 1,
            (x_to_the(bits - 32).reverse_bits() as u64) << 1,
        ]
    }

    pub(super) const KEY_128: [u64; 2] = fold_key(128);
    pub(super) const KEY_256: [u64; 2] = fold_key(256);
    pub(super) const KEY_512: [u64; 2] = fold_key(512);
    pub(super) const KEY_1024: [u64; 2] = fold_key(1024);
    pub(super) const KEY_2048: [u64; 2] = fold_key(2048);

    /// The key that moves a lane forward by `lanes` lanes.
    #[inline]
    pub(super) const fn key_for(lanes: usize) -> [u64; 2] {
        match lanes {
            1 => KEY_128,
            2 => KEY_256,
            4 => KEY_512,
            8 => KEY_1024,
            _ => KEY_2048,
        }
    }

    /// Defines `lanes::<N>`, the folding loop, for the architecture whose
    /// module has `V` (a 128-bit vector), `load`, `fold`, `xor` and
    /// `store`. The loop is the same on both; only the target features of
    /// the function differ, and a function with target features cannot be
    /// generic over them.
    ///
    /// `lanes::<N>(c, data, key)`, with `key` the key for `N` lanes,
    /// returns sixteen bytes and the last `data.len() % 16` bytes of
    /// `data` such that the CRC register after `data`, started from `c`,
    /// is the register after those sixteen bytes and then the rest,
    /// started from zero. `None` if `data` is shorter than `16 * N`.
    ///
    /// Why that holds: from a zero register the CRC is linear in the
    /// message (it is message(x)·x^32 modulo the polynomial), a register
    /// `c` is the same as `c` xored into the first four bytes, and every
    /// step replaces a part of the message by something congruent to it
    /// modulo the polynomial.
    macro_rules! fold_lanes {
        ($features:literal) => {
            #[target_feature(enable = $features)]
            fn lanes<const N: usize>(
                c: u32,
                data: &[u8],
                key: [u64; 2],
            ) -> Option<([u8; 16], &[u8])> {
                const { assert!(N.is_power_of_two() && N <= 16) };
                let (blocks, tail) = data.as_chunks::<16>();
                let (first, blocks) = blocks.split_first_chunk::<N>()?;
                let mut x = [load(&[0; 16]); N];
                for (lane, block) in x.iter_mut().zip(first) {
                    *lane = load(block);
                }
                if let Some(lane) = x.first_mut() {
                    *lane = xor(*lane, load(&u128::from(c).to_le_bytes()));
                }
                // N lanes, each moved forward by N lanes per step: N
                // dependency chains that do not wait for each other.
                let (groups, blocks) = blocks.as_chunks::<N>();
                for group in groups {
                    for (lane, block) in x.iter_mut().zip(group) {
                        *lane = xor(fold(*lane, key), load(block));
                    }
                }
                // Halve: the first half is moved onto the second, which
                // is one level of latency per halving instead of one per
                // lane.
                let mut n = N;
                while n > 1 {
                    let half = n / 2;
                    let key = common::key_for(half);
                    let (front, back) = x.split_at_mut(half);
                    for (to, from) in back.iter_mut().zip(front.iter()) {
                        *to = xor(*to, fold(*from, key));
                    }
                    for (to, from) in front.iter_mut().zip(back.iter()) {
                        *to = *from;
                    }
                    n = half;
                }
                let mut one = x.first().copied()?;
                // Fewer than N blocks are left.
                for block in blocks {
                    one = xor(fold(one, common::KEY_128), load(block));
                }
                Some((store(one), tail))
            }
        };
    }
    pub(super) use fold_lanes;

    #[cfg(test)]
    mod tests {
        use super::*;

        // spec: none
        // The folding constants of the Intel paper named at `fold_key`, as
        // zlib (crc32_simd.c, k1k2/k3k4), the Linux kernel and every other
        // user of the method print them for the CRC-32 of gzip: ours are
        // computed, these are the published values.
        #[test]
        fn fold_keys_are_the_published_constants() {
            assert_eq!(KEY_512, [0x0001_5444_2bd4, 0x0001_c6e4_1596]);
            assert_eq!(KEY_128, [0x0001_7519_97d0, 0x0000_ccaa_009e]);
            // x^32 modulo the polynomial is the polynomial without its
            // top bit, and x^31 is itself.
            assert_eq!(x_to_the(32), 0x04c1_1db7);
            assert_eq!(x_to_the(31), 0x8000_0000);
            assert_eq!(key_for(4), KEY_512);
            assert_eq!(key_for(16), KEY_2048);
        }
    }
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod arch {
    use super::common::{self, ADLER_BASE, ADLER_NMAX, FOLD_MIN, FOLD_WIDE_MIN, fold_lanes};
    use std::arch::aarch64::{
        __crc32b, __crc32d, uint8x16_t, uint64x2_t, vaddq_u32, vaddvq_u32, vaddw_high_u8, vaddw_u8,
        vcreate_u16, vdupq_n_u16, vdupq_n_u32, veorq_u64, vget_high_u16, vget_low_u8, vget_low_u16,
        vgetq_lane_u64, vld1q_u8, vmlal_u16, vmull_p64, vmull_u16, vpadalq_u8, vpadalq_u16,
        vpaddlq_u8, vreinterpretq_u64_p128, vreinterpretq_u64_u8,
    };
    use std::arch::is_aarch64_feature_detected as detected;

    /// Blocks of 32 bytes between two reductions of the Adler-32 sums.
    const ADLER_GROUP: usize = ADLER_NMAX / 32;

    #[inline]
    pub(super) fn crc32(c: u32, data: &[u8]) -> Option<u32> {
        let folded = if data.len() >= FOLD_WIDE_MIN {
            crc_fold_16(c, data)
        } else if data.len() >= FOLD_MIN {
            crc_fold_4(c, data)
        } else {
            None
        };
        folded.or_else(|| crc_ext(c, data))
    }

    #[inline]
    pub(super) fn adler32(s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32, &[u8])> {
        adler_neon(s1, s2, data)
    }

    #[cfg(test)]
    pub(super) const CRC_KERNELS: &[(&str, super::CrcKernel)] = &[
        ("aarch64 crc", crc_ext),
        ("aarch64 pmull, 4 lanes", crc_fold_4),
        ("aarch64 pmull, 16 lanes", crc_fold_16),
    ];
    #[cfg(test)]
    pub(super) const ADLER_KERNELS: &[(&str, super::AdlerKernel)] = &[("aarch64 neon", adler_neon)];

    /// The CRC-32 instructions, eight bytes at a time: any length.
    fn crc_ext(c: u32, data: &[u8]) -> Option<u32> {
        if !detected!("crc") {
            return None;
        }
        // SAFETY: `crc_ext_impl` needs the `crc` feature, which the CPU
        // was just found to have. It reads `data` through the slice only.
        Some(unsafe { crc_ext_impl(c, data) })
    }

    /// Carry-less folding in four lanes: 64 bytes or more.
    fn crc_fold_4(c: u32, data: &[u8]) -> Option<u32> {
        if data.len() < 64 || !(detected!("neon") && detected!("aes") && detected!("crc")) {
            return None;
        }
        // SAFETY: `crc_fold_impl` needs `neon`, `aes` (PMULL) and `crc`,
        // which the CPU was just found to have. It reads `data` through
        // the slice only.
        unsafe { crc_fold_impl::<4>(c, data) }
    }

    /// Carry-less folding in sixteen lanes: 256 bytes or more.
    fn crc_fold_16(c: u32, data: &[u8]) -> Option<u32> {
        if data.len() < 256 || !(detected!("neon") && detected!("aes") && detected!("crc")) {
            return None;
        }
        // SAFETY: as in `crc_fold_4`: `neon`, `aes` and `crc` were just
        // detected, and the callee reads `data` through the slice only.
        unsafe { crc_fold_impl::<16>(c, data) }
    }

    /// NEON sums over blocks of 32 bytes: 32 bytes or more.
    fn adler_neon(s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32, &[u8])> {
        if data.len() < 32 || !detected!("neon") {
            return None;
        }
        // SAFETY: `adler_neon_impl` needs `neon`, which the CPU was just
        // found to have. It reads `data` through the slice only.
        Some(unsafe { adler_neon_impl(s1, s2, data) })
    }

    #[target_feature(enable = "crc")]
    fn crc_ext_impl(mut c: u32, data: &[u8]) -> u32 {
        let (words, tail) = data.as_chunks::<8>();
        for word in words {
            c = __crc32d(c, u64::from_le_bytes(*word));
        }
        for &byte in tail {
            c = __crc32b(c, byte);
        }
        c
    }

    #[target_feature(enable = "neon,aes,crc")]
    fn crc_fold_impl<const N: usize>(c: u32, data: &[u8]) -> Option<u32> {
        let (state, tail) = lanes::<N>(c, data, common::key_for(N))?;
        // The sixteen bytes and the rest, from a zero register (see
        // `fold_lanes`): two and at most three instructions.
        Some(crc_ext_impl(crc_ext_impl(0, &state), tail))
    }

    type V = uint64x2_t;

    #[inline]
    #[target_feature(enable = "neon")]
    fn load(block: &[u8; 16]) -> V {
        // Lane 0 is the first eight bytes, lowest byte first (the target
        // is little-endian, see the `cfg` of this module).
        vreinterpretq_u64_u8(load_u8(block))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn store(v: V) -> [u8; 16] {
        let lo = u128::from(vgetq_lane_u64::<0>(v));
        let hi = u128::from(vgetq_lane_u64::<1>(v));
        ((hi << 64) | lo).to_le_bytes()
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn xor(a: V, b: V) -> V {
        veorq_u64(a, b)
    }

    /// `v` moved forward: its low half times the first key xor its high
    /// half times the second (two PMULL).
    #[inline]
    #[target_feature(enable = "neon,aes")]
    fn fold(v: V, key: [u64; 2]) -> V {
        let [k_lo, k_hi] = key;
        let lo = vmull_p64(vgetq_lane_u64::<0>(v), k_lo);
        let hi = vmull_p64(vgetq_lane_u64::<1>(v), k_hi);
        veorq_u64(vreinterpretq_u64_p128(lo), vreinterpretq_u64_p128(hi))
    }

    fold_lanes!("neon,aes");

    /// Sixteen bytes as a vector, byte i in lane i.
    ///
    /// The one load through a pointer in this file. Building the vector
    /// from two integers by value, as the x86_64 code does, is not folded
    /// into one load here: the compiler emits a load of eight bytes and an
    /// insert of the other eight per vector, which costs the folding loop
    /// a fifth of its speed (measured on an M1 Max: 41 800 against
    /// 53 500 MiB/s).
    #[inline]
    #[target_feature(enable = "neon")]
    fn load_u8(block: &[u8; 16]) -> uint8x16_t {
        // SAFETY: `vld1q_u8` reads sixteen bytes from its pointer, with no
        // requirement on alignment. The pointer comes from a reference to
        // an array of exactly sixteen bytes, which is valid for reads of
        // that size for as long as the borrow lasts, and the read happens
        // within this call.
        unsafe { vld1q_u8(block.as_ptr()) }
    }

    /// Four 16-bit weights `first, first - 1, first - 2, first - 3` as the
    /// integer `vcreate_u16` takes (lane 0 in the low bits).
    const fn weights(first: u64) -> u64 {
        first | ((first - 1) << 16) | ((first - 2) << 32) | ((first - 3) << 48)
    }

    #[target_feature(enable = "neon")]
    fn adler_neon_impl(s1: u32, s2: u32, data: &[u8]) -> (u32, u32, &[u8]) {
        let (blocks, _) = data.as_chunks::<16>();
        let (pairs, _) = blocks.as_chunks::<2>();
        let (mut s1, mut s2) = (u64::from(s1), u64::from(s2));
        for group in pairs.chunks(ADLER_GROUP) {
            // Per block of 32 bytes b0..b31: s1 grows by their sum, s2 by
            // 32 times the s1 before the block plus 32·b0 + 31·b1 + ... +
            // b31. `sums` collects the sums (four lanes), `before` the
            // sum of `sums` before each block, and `columns` how often
            // each of the 32 positions held which total (at most
            // 173 · 255 per lane, which fits 16 bits); the weights are
            // applied once per group.
            let mut sums = vdupq_n_u32(0);
            let mut before = vdupq_n_u32(0);
            let mut column_0 = vdupq_n_u16(0);
            let mut column_1 = vdupq_n_u16(0);
            let mut column_2 = vdupq_n_u16(0);
            let mut column_3 = vdupq_n_u16(0);
            for [first, second] in group {
                let d0 = load_u8(first);
                let d1 = load_u8(second);
                before = vaddq_u32(before, sums);
                sums = vpadalq_u16(sums, vpadalq_u8(vpaddlq_u8(d0), d1));
                column_0 = vaddw_u8(column_0, vget_low_u8(d0));
                column_1 = vaddw_high_u8(column_1, d0);
                column_2 = vaddw_u8(column_2, vget_low_u8(d1));
                column_3 = vaddw_high_u8(column_3, d1);
            }
            let mut weighted = vmull_u16(vget_low_u16(column_0), vcreate_u16(weights(32)));
            weighted = vmlal_u16(weighted, vget_high_u16(column_0), vcreate_u16(weights(28)));
            weighted = vmlal_u16(weighted, vget_low_u16(column_1), vcreate_u16(weights(24)));
            weighted = vmlal_u16(weighted, vget_high_u16(column_1), vcreate_u16(weights(20)));
            weighted = vmlal_u16(weighted, vget_low_u16(column_2), vcreate_u16(weights(16)));
            weighted = vmlal_u16(weighted, vget_high_u16(column_2), vcreate_u16(weights(12)));
            weighted = vmlal_u16(weighted, vget_low_u16(column_3), vcreate_u16(weights(8)));
            weighted = vmlal_u16(weighted, vget_high_u16(column_3), vcreate_u16(weights(4)));
            // In u64 and exact: every term is part of the true s2, which
            // is below 2^32 before the reduction (`ADLER_NMAX`).
            let bytes = 32 * group.len() as u64;
            s2 = (s2
                + s1 * bytes
                + 32 * u64::from(vaddvq_u32(before))
                + u64::from(vaddvq_u32(weighted)))
                % ADLER_BASE;
            s1 = (s1 + u64::from(vaddvq_u32(sums))) % ADLER_BASE;
        }
        let rest = data.get(pairs.len() * 32..).unwrap_or_default();
        (s1 as u32, s2 as u32, rest)
    }
}

#[cfg(target_arch = "x86_64")]
mod arch {
    use super::common::{self, ADLER_BASE, ADLER_NMAX, FOLD_MIN, FOLD_WIDE_MIN, fold_lanes};
    use crate::checksum::crc32_portable;
    use std::arch::is_x86_feature_detected as detected;
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_add_epi32, _mm_clmulepi64_si128, _mm_cvtsi128_si32,
        _mm_cvtsi128_si64, _mm_madd_epi16, _mm_maddubs_epi16, _mm_sad_epu8, _mm_set_epi8,
        _mm_set_epi64x, _mm_set1_epi16, _mm_setzero_si128, _mm_shuffle_epi32, _mm_unpackhi_epi64,
        _mm_xor_si128, _mm256_add_epi32, _mm256_castsi256_si128, _mm256_extracti128_si256,
        _mm256_madd_epi16, _mm256_maddubs_epi16, _mm256_sad_epu8, _mm256_set_epi8,
        _mm256_set_epi64x, _mm256_set1_epi16, _mm256_setzero_si256,
    };

    #[inline]
    pub(super) fn crc32(c: u32, data: &[u8]) -> Option<u32> {
        if data.len() >= FOLD_WIDE_MIN {
            crc_fold_8(c, data)
        } else if data.len() >= FOLD_MIN {
            crc_fold_4(c, data)
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn adler32(s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32, &[u8])> {
        adler_avx2(s1, s2, data).or_else(|| adler_ssse3(s1, s2, data))
    }

    #[cfg(test)]
    pub(super) const CRC_KERNELS: &[(&str, super::CrcKernel)] = &[
        ("x86_64 pclmulqdq, 4 lanes", crc_fold_4),
        ("x86_64 pclmulqdq, 8 lanes", crc_fold_8),
    ];
    #[cfg(test)]
    pub(super) const ADLER_KERNELS: &[(&str, super::AdlerKernel)] =
        &[("x86_64 ssse3", adler_ssse3), ("x86_64 avx2", adler_avx2)];

    /// Carry-less folding in four lanes: 64 bytes or more.
    fn crc_fold_4(c: u32, data: &[u8]) -> Option<u32> {
        if data.len() < 64 || !(detected!("pclmulqdq") && detected!("sse2")) {
            return None;
        }
        // SAFETY: `crc_fold_impl` needs `pclmulqdq` and `sse2`, which the
        // CPU was just found to have. It reads `data` through the slice
        // only.
        unsafe { crc_fold_impl::<4>(c, data) }
    }

    /// Carry-less folding in eight lanes: 128 bytes or more. Not sixteen
    /// as on aarch64: with the keys and a temporary they would not fit the
    /// sixteen registers, and the loop would go through the stack.
    fn crc_fold_8(c: u32, data: &[u8]) -> Option<u32> {
        if data.len() < 128 || !(detected!("pclmulqdq") && detected!("sse2")) {
            return None;
        }
        // SAFETY: as in `crc_fold_4`: `pclmulqdq` and `sse2` were just
        // detected, and the callee reads `data` through the slice only.
        unsafe { crc_fold_impl::<8>(c, data) }
    }

    /// SSSE3 sums over blocks of 16 bytes: 16 bytes or more.
    fn adler_ssse3(s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32, &[u8])> {
        if data.len() < 16 || !detected!("ssse3") {
            return None;
        }
        // SAFETY: `adler_ssse3_impl` needs `ssse3`, which the CPU was
        // just found to have. It reads `data` through the slice only.
        Some(unsafe { adler_ssse3_impl(s1, s2, data) })
    }

    /// AVX2 sums over blocks of 32 bytes: 32 bytes or more.
    fn adler_avx2(s1: u32, s2: u32, data: &[u8]) -> Option<(u32, u32, &[u8])> {
        if data.len() < 32 || !detected!("avx2") {
            return None;
        }
        // SAFETY: `adler_avx2_impl` needs `avx2`, which the CPU was just
        // found to have. It reads `data` through the slice only.
        Some(unsafe { adler_avx2_impl(s1, s2, data) })
    }

    #[target_feature(enable = "pclmulqdq,sse2")]
    fn crc_fold_impl<const N: usize>(c: u32, data: &[u8]) -> Option<u32> {
        let (state, tail) = lanes::<N>(c, data, common::key_for(N))?;
        // The sixteen bytes and the rest (fewer than sixteen), from a
        // zero register (see `fold_lanes`), with the tables: one step of
        // sixteen and at most fifteen of one.
        Some(crc32_portable(crc32_portable(0, &state), tail))
    }

    type V = __m128i;

    /// The two 64-bit words of sixteen bytes, first eight bytes first.
    #[inline(always)]
    fn words(block: &[u8; 16]) -> (u64, u64) {
        let v = u128::from_le_bytes(*block);
        (v as u64, (v >> 64) as u64)
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn load(block: &[u8; 16]) -> V {
        let (lo, hi) = words(block);
        _mm_set_epi64x(hi as i64, lo as i64)
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn store(v: V) -> [u8; 16] {
        let lo = u128::from(_mm_cvtsi128_si64(v) as u64);
        let hi = u128::from(_mm_cvtsi128_si64(_mm_unpackhi_epi64(v, v)) as u64);
        ((hi << 64) | lo).to_le_bytes()
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn xor(a: V, b: V) -> V {
        _mm_xor_si128(a, b)
    }

    /// `v` moved forward: its low half times the first key xor its high
    /// half times the second (two PCLMULQDQ).
    #[inline]
    #[target_feature(enable = "pclmulqdq,sse2")]
    fn fold(v: V, key: [u64; 2]) -> V {
        let [k_lo, k_hi] = key;
        let k = _mm_set_epi64x(k_hi as i64, k_lo as i64);
        _mm_xor_si128(
            _mm_clmulepi64_si128::<0x00>(v, k),
            _mm_clmulepi64_si128::<0x11>(v, k),
        )
    }

    fold_lanes!("pclmulqdq,sse2");

    /// The sum of the four 32-bit lanes.
    #[inline]
    #[target_feature(enable = "sse2")]
    fn sum_lanes(v: __m128i) -> u64 {
        // Lanes 0 + 2 and 1 + 3, then the two of them.
        let pairs = _mm_add_epi32(v, _mm_unpackhi_epi64(v, v));
        let all = _mm_add_epi32(pairs, _mm_shuffle_epi32::<0b01>(pairs));
        u64::from(_mm_cvtsi128_si32(all) as u32)
    }

    /// The sum of the eight 32-bit lanes.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn sum_lanes_256(v: __m256i) -> u64 {
        sum_lanes(_mm_add_epi32(
            _mm256_castsi256_si128(v),
            _mm256_extracti128_si256::<1>(v),
        ))
    }

    #[target_feature(enable = "ssse3")]
    fn adler_ssse3_impl(s1: u32, s2: u32, data: &[u8]) -> (u32, u32, &[u8]) {
        let (blocks, rest) = data.as_chunks::<16>();
        let (mut s1, mut s2) = (u64::from(s1), u64::from(s2));
        let zero = _mm_setzero_si128();
        let ones = _mm_set1_epi16(1);
        // Byte 0 (the last argument) is added to s2 sixteen times.
        let weights = _mm_set_epi8(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
        for group in blocks.chunks(ADLER_NMAX / 16) {
            // Per block of 16 bytes b0..b15: s1 grows by their sum, s2
            // by 16 times the s1 before the block plus 16·b0 + ... + b15.
            // `sums` collects the sums (PSADBW: two lanes), `before` the
            // sum of `sums` before each block, `weighted` the weighted
            // bytes (PMADDUBSW: pairs, at most 255 · 31 in 16 bits; then
            // PMADDWD by ones: pairs of those in 32 bits).
            let mut sums = zero;
            let mut before = zero;
            let mut weighted = zero;
            for block in group {
                let d = load(block);
                before = _mm_add_epi32(before, sums);
                sums = _mm_add_epi32(sums, _mm_sad_epu8(d, zero));
                weighted = _mm_add_epi32(
                    weighted,
                    _mm_madd_epi16(_mm_maddubs_epi16(d, weights), ones),
                );
            }
            // In u64 and exact: every term is part of the true s2, which
            // is below 2^32 before the reduction (`ADLER_NMAX`).
            let bytes = 16 * group.len() as u64;
            s2 = (s2 + s1 * bytes + 16 * sum_lanes(before) + sum_lanes(weighted)) % ADLER_BASE;
            s1 = (s1 + sum_lanes(sums)) % ADLER_BASE;
        }
        (s1 as u32, s2 as u32, rest)
    }

    #[target_feature(enable = "avx2")]
    fn adler_avx2_impl(s1: u32, s2: u32, data: &[u8]) -> (u32, u32, &[u8]) {
        let (blocks, _) = data.as_chunks::<16>();
        let (pairs, _) = blocks.as_chunks::<2>();
        let (mut s1, mut s2) = (u64::from(s1), u64::from(s2));
        let zero = _mm256_setzero_si256();
        let ones = _mm256_set1_epi16(1);
        // Byte 0 (the last argument) is added to s2 thirty-two times.
        let weights = _mm256_set_epi8(
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27, 28, 29, 30, 31, 32,
        );
        for group in pairs.chunks(ADLER_NMAX / 32) {
            // As in `adler_ssse3_impl`, with blocks of 32 bytes (the
            // weighted pairs are at most 255 · 63, which fits 16 bits
            // with a sign).
            let mut sums = zero;
            let mut before = zero;
            let mut weighted = zero;
            for [first, second] in group {
                let (w0, w1) = words(first);
                let (w2, w3) = words(second);
                let d = _mm256_set_epi64x(w3 as i64, w2 as i64, w1 as i64, w0 as i64);
                before = _mm256_add_epi32(before, sums);
                sums = _mm256_add_epi32(sums, _mm256_sad_epu8(d, zero));
                weighted = _mm256_add_epi32(
                    weighted,
                    _mm256_madd_epi16(_mm256_maddubs_epi16(d, weights), ones),
                );
            }
            let bytes = 32 * group.len() as u64;
            s2 = (s2 + s1 * bytes + 32 * sum_lanes_256(before) + sum_lanes_256(weighted))
                % ADLER_BASE;
            s1 = (s1 + sum_lanes_256(sums)) % ADLER_BASE;
        }
        let rest = data.get(pairs.len() * 32..).unwrap_or_default();
        (s1 as u32, s2 as u32, rest)
    }
}

/// Every other target: no kernels.
#[cfg(not(any(
    target_arch = "x86_64",
    all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )
)))]
mod arch {
    #[inline]
    pub(super) fn crc32(_c: u32, _data: &[u8]) -> Option<u32> {
        None
    }

    #[inline]
    pub(super) fn adler32(_s1: u32, _s2: u32, _data: &[u8]) -> Option<(u32, u32, &[u8])> {
        None
    }

    #[cfg(test)]
    pub(super) const CRC_KERNELS: &[(&str, super::CrcKernel)] = &[];
    #[cfg(test)]
    pub(super) const ADLER_KERNELS: &[(&str, super::AdlerKernel)] = &[];
}
