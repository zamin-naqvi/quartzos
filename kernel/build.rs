//! Point the linker at our higher-half linker script using an absolute path,
//! so the build works regardless of the directory cargo invokes the linker from.

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rustc-link-arg=-no-pie");
    println!("cargo:rustc-link-arg=-znoexecstack");
    println!("cargo:rerun-if-changed=linker.ld");
}
