//! Copy the freshly built kernel binary into OUT_DIR so the bootloader can
//! embed it with include_bytes!. Embedding removes any runtime filesystem
//! dependency, which makes the image boot reliably across firmwares (QEMU/OVMF,
//! VirtualBox EFI, real hardware) without needing SimpleFileSystem.

use std::path::PathBuf;

fn main() {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let profile = std::env::var("PROFILE").unwrap();
    let src = format!("{manifest}/../target/x86_64-unknown-none/{profile}/kernel");
    println!("cargo:rerun-if-changed={src}");

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let dst = out.join("kernel.bin");
    std::fs::copy(&src, &dst).unwrap_or_else(|e| {
        panic!("could not copy kernel binary from {src}: {e}. Build the kernel first.")
    });
}
