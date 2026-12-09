//! Export the libc interposer's symbols from the `dst` binary's dynamic
//! symbol table, so lookups through `dlsym(RTLD_DEFAULT, ...)` (std's and
//! getrandom's way to find `getrandom`) resolve to the overrides in
//! src/bin/dst/interpose.rs. Direct calls (std's `clock_gettime`) bind to
//! them at link time anyway. Linux only; nothing else links the overrides.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        for sym in ["clock_gettime", "getrandom", "getentropy"] {
            println!("cargo:rustc-link-arg-bin=dst=-Wl,--export-dynamic-symbol={sym}");
        }
    }
}
