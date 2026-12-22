//! Checked element access for the table-heavy code.
//!
//! The workspace lints forbid `x[i]` outside tests. These two helpers are
//! the same bounds check without the panic: reading out of range gives the
//! default value and writing out of range does nothing. Every caller keeps
//! its indices in range by construction (masked indices into power-of-two
//! tables, counters bounded by the lengths they index), so the fallback is
//! never taken; where the index is masked to the table size the compiler
//! removes the check.

/// `s[i]`, or the default value when `i` is out of range.
#[inline(always)]
pub(crate) fn at<T: Copy + Default>(s: &[T], i: usize) -> T {
    s.get(i).copied().unwrap_or_default()
}

/// `s[i] = v`; nothing when `i` is out of range.
#[inline(always)]
pub(crate) fn set<T>(s: &mut [T], i: usize, v: T) {
    if let Some(slot) = s.get_mut(i) {
        *slot = v;
    }
}

/// `s[i] += 1`, saturating; nothing when `i` is out of range.
#[inline(always)]
pub(crate) fn bump(s: &mut [u32], i: usize) {
    if let Some(slot) = s.get_mut(i) {
        *slot = slot.saturating_add(1);
    }
}
