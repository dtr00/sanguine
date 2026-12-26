//! Packs the list of addresses the program corrects when it starts (183 KB of it, all read then) into 6 KB. The window
//! is linked the same way; both need glibc 2.36 or newer, or musl 1.2.4.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    }
}
