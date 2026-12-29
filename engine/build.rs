//! Packs the list of addresses the program corrects when it starts (183 KB of it, all read then) into 6 KB. The window
//! is linked the same way; both need glibc 2.36 or newer, or musl 1.2.4.
fn main() {
    // Windows loads what only the now-playing panel needs when the first song plays. Loaded at the start it would take a quarter
    // of a megabyte from everyone.
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        for library in ["user32", "shell32", "shlwapi", "combase", "oleaut32", "api-ms-win-core-winrt-l1-1-0", "api-ms-win-shcore-stream-winrt-l1-1-0"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}.dll");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // The tests never open the panel, so the linker would say that they need none of these.
        println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
    }
    // The same on macOS: a library that is only named, as Foundation is for the panel, isn't loaded at the start.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-dead_strip_dylibs");
    }
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    }
}
