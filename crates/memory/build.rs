//! The hook for failed allocations is unstable; `.cargo/config.toml` allows it
//! for this crate alone.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RUSTC_BOOTSTRAP");
    let allowed = std::env::var("RUSTC_BOOTSTRAP").unwrap_or_default();
    if allowed == "1" || allowed.split(',').any(|name| name == "lumen_memory") {
        println!("cargo:rustc-cfg=alloc_error_hook");
    } else {
        println!(
            "cargo:warning=built outside of the workspace folder (its .cargo/config.toml is not \
             read): a page without memory ends the whole browser"
        );
    }
}
