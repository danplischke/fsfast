//! The libc interposer (docs/DST_PLAN.md section 4.2): `clock_gettime`,
//! `getrandom` and `getentropy` defined by the `dst` executable. Each asks
//! the calling thread's world context (`fsfast_sim::interpose`); without
//! one, or with that part switched off, the call goes to the real libc
//! function, found once with `dlsym(RTLD_NEXT, ...)`.
//!
//! Linking: calls from Rust code in this executable (std's
//! `SystemTime::now`/`Instant::now` call `clock_gettime`) bind to these
//! definitions at link time; lookups through `dlsym(RTLD_DEFAULT, ...)`
//! (std's `RandomState` keys, the getrandom crate) find them because
//! build.rs exports them dynamically. Calls made inside other shared
//! libraries, and raw system calls (aws-lc), are not interposed.

use std::sync::atomic::{AtomicUsize, Ordering};

use fsfast_sim::interpose::{self, ClockKind};

/// Resolve the next definition of `name` after this executable (libc's).
fn real(slot: &AtomicUsize, name: &std::ffi::CStr) -> usize {
    let p = slot.load(Ordering::Relaxed);
    if p != 0 {
        return p;
    }
    // SAFETY: `name` is a NUL-terminated C string; RTLD_NEXT is a valid
    // pseudo-handle for dlsym.
    let p = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) } as usize;
    slot.store(p, Ordering::Relaxed);
    p
}

static REAL_CLOCK_GETTIME: AtomicUsize = AtomicUsize::new(0);
static REAL_GETRANDOM: AtomicUsize = AtomicUsize::new(0);
static REAL_GETENTROPY: AtomicUsize = AtomicUsize::new(0);

type ClockFn = unsafe extern "C" fn(libc::clockid_t, *mut libc::timespec) -> libc::c_int;
type GetrandomFn =
    unsafe extern "C" fn(*mut libc::c_void, libc::size_t, libc::c_uint) -> libc::ssize_t;
type GetentropyFn = unsafe extern "C" fn(*mut libc::c_void, libc::size_t) -> libc::c_int;

/// `clock_gettime(3)`.
///
/// # Safety
/// `tp` must be valid for writing a `timespec`, as for the libc function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(
    clk: libc::clockid_t,
    tp: *mut libc::timespec,
) -> libc::c_int {
    let kind = match clk {
        libc::CLOCK_REALTIME | libc::CLOCK_REALTIME_COARSE => Some(ClockKind::Realtime),
        libc::CLOCK_MONOTONIC
        | libc::CLOCK_MONOTONIC_RAW
        | libc::CLOCK_MONOTONIC_COARSE
        | libc::CLOCK_BOOTTIME => Some(ClockKind::Monotonic),
        _ => None,
    };
    if let Some((secs, nanos)) = kind.and_then(interpose::clock_value)
        && !tp.is_null()
    {
        // SAFETY: the caller passes a valid, writable timespec.
        unsafe {
            (*tp).tv_sec = secs as libc::time_t;
            (*tp).tv_nsec = nanos as _;
        }
        return 0;
    }
    let f = real(&REAL_CLOCK_GETTIME, c"clock_gettime");
    if f == 0 {
        // SAFETY: plain system call with the caller's arguments.
        return unsafe { libc::syscall(libc::SYS_clock_gettime, clk, tp) as libc::c_int };
    }
    // SAFETY: `f` is libc's clock_gettime, called with the caller's
    // arguments.
    unsafe { std::mem::transmute::<usize, ClockFn>(f)(clk, tp) }
}

/// `getrandom(2)` (the libc wrapper).
///
/// # Safety
/// `buf` must be valid for writing `len` bytes, as for the libc function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getrandom(
    buf: *mut libc::c_void,
    len: libc::size_t,
    flags: libc::c_uint,
) -> libc::ssize_t {
    if len > 0 && !buf.is_null() {
        // SAFETY: the caller passes `len` writable bytes at `buf`.
        let slice = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), len) };
        if interpose::fill_random(slice) {
            return len as libc::ssize_t;
        }
    } else if len == 0 && interpose::fill_random(&mut []) {
        // A zero-length request (getrandom's availability probe) draws
        // nothing and is not counted (findings.md F-spike-001). A null
        // `buf` with `len > 0` goes to libc, which reports EFAULT.
        return 0;
    }
    let f = real(&REAL_GETRANDOM, c"getrandom");
    if f == 0 {
        // SAFETY: plain system call with the caller's arguments.
        return unsafe { libc::syscall(libc::SYS_getrandom, buf, len, flags) as libc::ssize_t };
    }
    // SAFETY: `f` is libc's getrandom, called with the caller's arguments.
    unsafe { std::mem::transmute::<usize, GetrandomFn>(f)(buf, len, flags) }
}

/// `getentropy(3)`.
///
/// # Safety
/// `buf` must be valid for writing `len` bytes, as for the libc function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getentropy(buf: *mut libc::c_void, len: libc::size_t) -> libc::c_int {
    if len <= 256 && !buf.is_null() {
        // SAFETY: the caller passes `len` writable bytes at `buf`.
        let slice = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), len) };
        if interpose::fill_random(slice) {
            return 0;
        }
    }
    let f = real(&REAL_GETENTROPY, c"getentropy");
    if f == 0 {
        return -1;
    }
    // SAFETY: `f` is libc's getentropy, called with the caller's arguments.
    unsafe { std::mem::transmute::<usize, GetentropyFn>(f)(buf, len) }
}
