//! Build-time embedded assets (see `build.rs`).
//!
//! `assets_gen.rs` defines `LOGO_W`, `LOGO_H`, and `LOGO_RGBA` (raw RGBA8 of the
//! downscaled QuartzOS logo).

include!(concat!(env!("OUT_DIR"), "/assets_gen.rs"));
