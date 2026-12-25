//! CRC-32C with the CPU's instructions: the only module of the crate with
//! `unsafe` (`docs/phases/dependencies-plan.md`, decision D9).
//!
//! # What is unsafe here, and why it is sound
//!
//! One block: the call of [`kernel`], which is compiled for a CPU feature
//! (`#[target_feature]`), from [`update`], which is not. Such a call is
//! undefined behaviour only on a CPU without the feature, and it sits
//! directly behind the run-time detection of that feature. There is no
//! `unsafe fn`, no pointer and no unchecked index: data is walked through
//! slices and arrays, and the intrinsics take and return integers. A mistake
//! in the kernel can give a wrong checksum but not touch memory it should
//! not, and a wrong checksum is what the tests look for.
//!
//! The standard library caches the detection in an atomic, so asking on
//! every call costs a load and a branch.
//!
//! # Speed
//!
//! The instruction takes 8 bytes and gives its result after about three
//! cycles, but a new one can start every cycle. One chain, where each waits
//! for the one before, uses a third of that. So a block is cut into three
//! lanes of equal length whose chains run side by side; the first two results
//! are then moved forward over the lanes behind them (a multiplication by a
//! fixed power of x, four table lookups). Long lanes make those rare, short
//! ones serve small inputs.
//!
//! # Targets
//!
//! x86-64 with SSE 4.2 and aarch64 with the CRC extension share the kernel
//! and differ in the two instructions. Everywhere else [`update`] is `None`.
#![allow(unsafe_code)]

/// The register after `data`, or `None` when the CPU has no instructions for
/// CRC-32C.
#[inline]
pub(super) fn update(register: u32, data: &[u8]) -> Option<u32> {
    #[cfg(target_arch = "x86_64")]
    let detected = std::arch::is_x86_feature_detected!("sse4.2");
    #[cfg(target_arch = "aarch64")]
    let detected = std::arch::is_aarch64_feature_detected!("crc");

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if detected {
        // SAFETY: `kernel` is a safe function apart from the CPU feature it
        // is compiled for ("sse4.2" or "crc"), which was detected just above.
        return Some(unsafe { lanes::kernel(register, data) });
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = (register, data);
    None
}

/// The two instructions of x86-64.
#[cfg(target_arch = "x86_64")]
mod instructions {
    use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    /// The instruction for 8 bytes works on a 64-bit register whose upper
    /// half is zero. Kept in that form, a chain has no conversions in it.
    pub(super) type Register = u64;

    #[inline]
    #[target_feature(enable = "sse4.2")]
    pub(super) fn word(register: Register, bytes: [u8; 8]) -> Register {
        _mm_crc32_u64(register, u64::from_le_bytes(bytes))
    }

    #[inline]
    #[target_feature(enable = "sse4.2")]
    pub(super) fn byte(register: Register, byte: u8) -> Register {
        _mm_crc32_u8(register as u32, byte).into()
    }
}

/// The two instructions of aarch64.
#[cfg(target_arch = "aarch64")]
mod instructions {
    use std::arch::aarch64::{__crc32cb, __crc32cd};

    pub(super) type Register = u32;

    #[inline]
    #[target_feature(enable = "crc")]
    pub(super) fn word(register: Register, bytes: [u8; 8]) -> Register {
        __crc32cd(register, u64::from_le_bytes(bytes))
    }

    #[inline]
    #[target_feature(enable = "crc")]
    pub(super) fn byte(register: Register, byte: u8) -> Register {
        __crc32cb(register, byte)
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod lanes {
    use super::super::{byte_table, lookup, x_to_the_bytes};
    use super::instructions::{Register, byte, word};

    /// Multiplies a register by a fixed polynomial with four lookups.
    struct Multiplier([[u32; 256]; 4]);

    impl Multiplier {
        /// Appends `n` zero bytes to the message of a register.
        const fn zero_bytes(n: u64) -> Self {
            let factor = x_to_the_bytes(n);
            Self([
                byte_table(factor, 0),
                byte_table(factor, 8),
                byte_table(factor, 16),
                byte_table(factor, 24),
            ])
        }

        #[inline(always)]
        fn apply(&self, register: u32) -> u32 {
            let Self([t0, t1, t2, t3]) = self;
            let [b0, b1, b2, b3] = register.to_le_bytes();
            lookup(t0, b0) ^ lookup(t1, b1) ^ lookup(t2, b2) ^ lookup(t3, b3)
        }
    }

    /// Bytes in a lane of a long block and of a short one.
    const LONG: usize = 8192;
    const SHORT: usize = 256;
    static OVER_LONG: Multiplier = Multiplier::zero_bytes(LONG as u64);
    static OVER_SHORT: Multiplier = Multiplier::zero_bytes(SHORT as u64);

    #[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse4.2"))]
    #[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
    pub(super) fn kernel(register: u32, data: &[u8]) -> u32 {
        let register = Register::from(register);
        let (register, data) = blocks::<LONG>(register, data, &OVER_LONG);
        let (mut register, data) = blocks::<SHORT>(register, data, &OVER_SHORT);
        let (words, tail) = data.as_chunks();
        for &w in words {
            register = word(register, w);
        }
        for &b in tail {
            register = byte(register, b);
        }
        register as u32
    }

    /// Takes the blocks of three lanes of `LANE` bytes at the start of
    /// `data`; gives the register after them and the rest of `data`.
    /// `over_lane` appends `LANE` zero bytes.
    #[inline]
    #[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse4.2"))]
    #[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
    fn blocks<'a, const LANE: usize>(
        mut register: Register,
        data: &'a [u8],
        over_lane: &Multiplier,
    ) -> (Register, &'a [u8]) {
        let mut blocks = data.chunks_exact(3 * LANE);
        for block in &mut blocks {
            let (first, rest) = block.split_at(LANE);
            let (second, third) = rest.split_at(LANE);
            let (mut r1, mut r2) = (0, 0);
            for ((&a, &b), &c) in (first.as_chunks().0.iter())
                .zip(second.as_chunks().0)
                .zip(third.as_chunks().0)
            {
                register = word(register, a);
                r1 = word(r1, b);
                r2 = word(r2, c);
            }
            let joined = over_lane.apply(register as u32) ^ r1 as u32;
            register = Register::from(over_lane.apply(joined)) ^ r2;
        }
        (register, blocks.remainder())
    }
}
