//! cdylib identity for the published libz42_crypto.{dylib,so}: rustc leaves the
//! macOS install name at the absolute build path and sets no Linux/Android SONAME.
//! Setting them keeps the shipped cdylib relocatable and free of build-machine paths.
//! The rlib target ignores cdylib link args.

fn main() {
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libz42_crypto.dylib"),
        Ok("linux") | Ok("android") => println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libz42_crypto.so"),
        _ => {}
    }
}
