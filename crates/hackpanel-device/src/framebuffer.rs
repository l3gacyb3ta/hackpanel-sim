//! 1-bit framebuffer addressed both by pixel and by 8x8 region.

use crate::protocol::{Bitboard, BITBOARD_LEN, REGION_SIZE};

#[derive(Debug, Clone)]
pub struct Framebuffer {
    width: usize,
    height: usize,
    /// Bytes per pixel row. Always `width / 8`.
    stride: usize,
    bits: Vec<u8>,
    /// Bumped on every mutation so the renderer can skip untouched frames.
    generation: u64,
}

impl Framebuffer {
    /// Both dimensions are rounded up to a whole number of 8x8 regions, and
    /// clamped to the 256 regions per axis that an 8-bit coordinate can address.
    pub fn new(width: u32, height: u32) -> Self {
        let regions_x = ((width as usize).div_ceil(REGION_SIZE)).clamp(1, 256);
        let regions_y = ((height as usize).div_ceil(REGION_SIZE)).clamp(1, 256);
        let width = regions_x * REGION_SIZE;
        let height = regions_y * REGION_SIZE;
        let stride = width / 8;
        Framebuffer {
            width,
            height,
            stride,
            bits: vec![0; stride * height],
            generation: 1,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn regions_x(&self) -> usize {
        self.width / REGION_SIZE
    }

    pub fn regions_y(&self) -> usize {
        self.height / REGION_SIZE
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn in_bounds(&self, region_x: u8, region_y: u8) -> bool {
        (region_x as usize) < self.regions_x() && (region_y as usize) < self.regions_y()
    }

    pub fn fill(&mut self, lit: bool) {
        self.bits.fill(if lit { 0xFF } else { 0x00 });
        self.generation += 1;
    }

    pub fn get_pixel(&self, x: usize, y: usize) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        self.bits[y * self.stride + x / 8] & (0x80 >> (x % 8)) != 0
    }

    pub fn set_pixel(&mut self, x: usize, y: usize, lit: bool) {
        if x >= self.width || y >= self.height {
            return;
        }
        let mask = 0x80 >> (x % 8);
        let byte = &mut self.bits[y * self.stride + x / 8];
        if lit {
            *byte |= mask;
        } else {
            *byte &= !mask;
        }
        self.generation += 1;
    }

    /// Read one region back as a bitboard. Out-of-range regions read as dark.
    pub fn region(&self, region_x: u8, region_y: u8) -> Bitboard {
        let mut out = [0u8; BITBOARD_LEN];
        if !self.in_bounds(region_x, region_y) {
            return out;
        }
        // A region is 8 pixels wide and byte-aligned, so each of its rows is
        // exactly one byte of the framebuffer.
        let base = region_y as usize * REGION_SIZE * self.stride + region_x as usize;
        for (row, slot) in out.iter_mut().enumerate() {
            *slot = self.bits[base + row * self.stride];
        }
        out
    }

    pub fn set_region(&mut self, region_x: u8, region_y: u8, board: &Bitboard) {
        if !self.in_bounds(region_x, region_y) {
            return;
        }
        let base = region_y as usize * REGION_SIZE * self.stride + region_x as usize;
        for (row, byte) in board.iter().enumerate() {
            self.bits[base + row * self.stride] = *byte;
        }
        self.generation += 1;
    }

    pub fn clear_region(&mut self, region_x: u8, region_y: u8, lit: bool) {
        self.set_region(region_x, region_y, &[if lit { 0xFF } else { 0x00 }; BITBOARD_LEN]);
    }

    /// Number of lit pixels. Used by the debug UI.
    pub fn lit_count(&self) -> u32 {
        self.bits.iter().map(|b| b.count_ones()).sum()
    }

    /// Expand into an RGBA8 buffer, `dst` being `width * height * 4` bytes.
    ///
    /// `on`/`off` are the lit and unlit colours; the simulator uses them to
    /// imitate the backlight of a real panel.
    pub fn blit_rgba(&self, dst: &mut [u8], on: [u8; 4], off: [u8; 4]) {
        debug_assert_eq!(dst.len(), self.width * self.height * 4);
        for y in 0..self.height {
            let row = &self.bits[y * self.stride..(y + 1) * self.stride];
            let out_row = &mut dst[y * self.width * 4..(y + 1) * self.width * 4];
            for (x, px) in out_row.chunks_exact_mut(4).enumerate() {
                let lit = row[x / 8] & (0x80 >> (x % 8)) != 0;
                px.copy_from_slice(if lit { &on } else { &off });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimensions_snap_to_whole_regions() {
        let fb = Framebuffer::new(321, 479);
        assert_eq!((fb.width(), fb.height()), (328, 480));
        assert_eq!((fb.regions_x(), fb.regions_y()), (41, 60));
    }

    #[test]
    fn region_writes_land_at_the_right_pixels() {
        let mut fb = Framebuffer::new(320, 480);
        // A single lit pixel at the top-left of region (2, 3).
        fb.set_region(2, 3, &[0x80, 0, 0, 0, 0, 0, 0, 0]);
        assert!(fb.get_pixel(16, 24));
        assert!(!fb.get_pixel(17, 24));
        assert!(!fb.get_pixel(16, 25));
        assert_eq!(fb.region(2, 3), [0x80, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn fill_then_clear_region() {
        let mut fb = Framebuffer::new(320, 480);
        fb.fill(true);
        assert_eq!(fb.lit_count(), 320 * 480);
        fb.clear_region(0, 0, false);
        assert_eq!(fb.region(0, 0), [0; 8]);
        assert_eq!(fb.lit_count(), 320 * 480 - 64);
    }
}
