fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Debug builds exceed the 16MB compact-unwind encoding limit for
    // __eh_frame on macOS. The linker cannot use compact encodings for the
    // remaining unwind info, which only warns about exception-handling speed.
    // Suppress that debug-only warning (see ld(1): -no_warn_eh_frame_too_large).
    if let Ok(os) = std::env::var("CARGO_CFG_TARGET_OS")
        && os == "macos"
    {
        println!("cargo:rustc-link-arg=-Wl,-no_warn_eh_frame_too_large");
    }
}
