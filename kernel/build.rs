//! Point the linker at our higher-half linker script using an absolute path,
//! so the build works regardless of the directory cargo invokes the linker from.

use std::path::PathBuf;

/// Side length the logo is downscaled to for the boot splash.
const LOGO_SIZE: u32 = 240;

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rustc-link-arg=-no-pie");
    println!("cargo:rustc-link-arg=-znoexecstack");
    println!("cargo:rerun-if-changed=linker.ld");

    embed_logo(&dir);
    assemble_trampoline(&dir);
}

/// Assemble the AP startup trampoline (16/32/64-bit) into a flat binary with
/// nasm, for the kernel to embed and copy into low memory at runtime.
fn assemble_trampoline(manifest_dir: &str) {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let src = format!("{manifest_dir}/src/trampoline.asm");
    println!("cargo:rerun-if-changed={src}");
    let bin = out.join("trampoline.bin");
    let status = std::process::Command::new("nasm")
        .args(["-f", "bin", &src, "-o", bin.to_str().unwrap()])
        .status()
        .expect("failed to run nasm (is it installed?)");
    assert!(status.success(), "nasm failed to assemble the trampoline");
}

/// Decode the PNG logo at build time and emit a raw RGBA blob plus dimension
/// constants, so the kernel can blit it with no PNG decoder at runtime.
fn embed_logo(manifest_dir: &str) {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let logo_path = format!("{manifest_dir}/../assets/logo.png");
    println!("cargo:rerun-if-changed={logo_path}");

    let img = image::open(&logo_path)
        .expect("failed to open assets/logo.png")
        .to_rgba8();
    let scaled = image::imageops::resize(
        &img,
        LOGO_SIZE,
        LOGO_SIZE,
        image::imageops::FilterType::Lanczos3,
    );
    let (w, h) = (scaled.width(), scaled.height());

    std::fs::write(out.join("logo.bin"), scaled.as_raw()).unwrap();
    std::fs::write(
        out.join("assets_gen.rs"),
        format!(
            "pub const LOGO_W: usize = {w};\n\
             pub const LOGO_H: usize = {h};\n\
             pub static LOGO_RGBA: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/logo.bin\"));\n"
        ),
    )
    .unwrap();
}
