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
}
