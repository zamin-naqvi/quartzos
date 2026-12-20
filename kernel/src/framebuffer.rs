//! Trivial linear-framebuffer drawing: enough to prove the display handoff works.
//!
//! No fonts or compositor yet (those land in later phases). For now we fill the
//! screen and draw a solid bar so a successful boot is visible, not just audible
//! on the serial line.

use boot_protocol::Framebuffer;

/// A writable view over the framebuffer the bootloader handed us.
pub struct Display {
    addr: *mut u32,
    width: usize,
    height: usize,
    stride: usize, // pixels per scanline
    fb: Framebuffer,
}

impl Display {
    /// Wrap a [`Framebuffer`] description.
    ///
    /// # Safety
    /// `fb.addr` must be a mapped, writable framebuffer of the stated geometry.
    pub unsafe fn new(fb: &Framebuffer) -> Self {
        Self {
            addr: fb.addr as *mut u32,
            width: fb.width as usize,
            height: fb.height as usize,
            stride: (fb.pitch / 4) as usize,
            fb: *fb,
        }
    }

    /// Visible width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Visible height in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Write a single pixel. Out-of-bounds coordinates are ignored.
    #[inline]
    pub fn put(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let word = self.fb.pixel(r, g, b);
        unsafe { self.addr.add(y * self.stride + x).write_volatile(word) };
    }

    /// Copy an `w` x `h` block of packed pixels (already in this display's
    /// format) to (x, y): every pixel is written once, so nothing flickers.
    pub fn blit_packed(&mut self, x: usize, y: usize, w: usize, h: usize, px: &[u32]) {
        for row in 0..h {
            let yy = y + row;
            if yy >= self.height {
                break;
            }
            let n = w.min(self.width.saturating_sub(x));
            for col in 0..n {
                unsafe { self.addr.add(yy * self.stride + x + col).write_volatile(px[row * w + col]) };
            }
        }
    }

    /// The display's packed value for a colour.
    pub fn pack(&self, r: u8, g: u8, b: u8) -> u32 {
        self.fb.pixel(r, g, b)
    }

    /// Fill the whole screen with one color.
    pub fn clear(&mut self, r: u8, g: u8, b: u8) {
        let word = self.fb.pixel(r, g, b);
        for y in 0..self.height {
            let row = y * self.stride;
            for x in 0..self.width {
                unsafe { self.addr.add(row + x).write_volatile(word) };
            }
        }
    }

    /// Fill an axis-aligned rectangle, clipped to the screen.
    pub fn fill_rect(&mut self, x0: usize, y0: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        let x1 = (x0 + w).min(self.width);
        let y1 = (y0 + h).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                self.put(x, y, r, g, b);
            }
        }
    }

    /// Composite an 8-bit intensity of `color` over a white background and write
    /// it. Used for anti-aliased glyph edges (intensity 255 = solid color).
    #[inline]
    pub fn put_blended_over_white(&mut self, x: usize, y: usize, color: (u8, u8, u8), a: u8) {
        let inv = 255u16 - a as u16;
        let mix = |c: u8| ((c as u16 * a as u16 + 255 * inv) / 255) as u8;
        self.put(x, y, mix(color.0), mix(color.1), mix(color.2));
    }

    /// Blit an RGBA8 image, alpha-compositing each pixel over white. The source
    /// is `w * h` pixels, row-major, 4 bytes per pixel (R, G, B, A).
    pub fn blit_rgba_over_white(&mut self, x: usize, y: usize, w: usize, h: usize, rgba: &[u8]) {
        self.blit_rgba_over_white_alpha(x, y, w, h, rgba, 255);
    }

    /// Blit an RGBA8 image with an additional global alpha (0..=255) multiplied
    /// into each pixel's alpha. Transparent pixels are skipped (so the caller
    /// should clear the region first when fading or moving the image).
    pub fn blit_rgba_over_white_alpha(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        rgba: &[u8],
        global_alpha: u8,
    ) {
        for row in 0..h {
            for col in 0..w {
                let i = (row * w + col) * 4;
                if i + 3 >= rgba.len() {
                    continue;
                }
                let a = (rgba[i + 3] as u16 * global_alpha as u16 / 255) as u8;
                if a == 0 {
                    continue;
                }
                self.put_blended_over_white(x + col, y + row, (rgba[i], rgba[i + 1], rgba[i + 2]), a);
            }
        }
    }

    /// Fill a circle of radius `r` centered at (`cx`, `cy`), clipped to screen.
    pub fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, col: (u8, u8, u8)) {
        if r <= 0 {
            return;
        }
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    let (px, py) = (cx + dx, cy + dy);
                    if px >= 0 && py >= 0 {
                        self.put(px as usize, py as usize, col.0, col.1, col.2);
                    }
                }
            }
        }
    }

    /// Fill a horizontal pill (rounded-end bar) of height `h` with radius `h/2`.
    pub fn fill_pill(&mut self, x: usize, y: usize, w: usize, h: usize, col: (u8, u8, u8)) {
        if w == 0 || h == 0 {
            return;
        }
        let radius = (h / 2) as i32;
        let cy = y as i32 + radius;
        // Left and right round caps.
        self.fill_circle(x as i32 + radius, cy, radius, col);
        if w as i32 > 2 * radius {
            self.fill_circle(x as i32 + w as i32 - radius - 1, cy, radius, col);
            // Center bridge.
            self.fill_rect(x + radius as usize, y, w - 2 * radius as usize, h, col.0, col.1, col.2);
        }
    }
}
