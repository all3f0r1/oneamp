//! Android 15 runs on devices with pages of 16 KB, and Google Play asks for
//! libraries that load there. The NDK does it by itself from version 28 on.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
    }
}
