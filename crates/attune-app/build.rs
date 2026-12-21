//! Build script for `attune-app`.
//!
//! MSVC links Windows executables with a 1 MiB main-thread stack by default
//! (compared to 8 MiB on macOS and Linux). Debug builds of `attune-app`
//! overflow 1 MiB during Rune layout and scene rendering (`0xC00000FD`), so
//! match the Unix 8 MiB stack reserve on `windows-msvc`.

#[allow(
    clippy::disallowed_methods,
    reason = "build script reads Cargo's CARGO_CFG_* variables"
)]
fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        println!("cargo:rustc-link-arg=/STACK:8388608");
    }
}
