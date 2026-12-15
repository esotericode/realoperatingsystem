use limine::framebuffer::{Framebuffer, MemoryModel};
use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};

pub const BG: u32 = 0x0e1021;
pub const WHITE: u32 = 0xf5f3ff;
pub const MINT: u32 = 0x72edcf;
pub const GOLD: u32 = 0xffcc89;
pub const MUTED: u32 = 0xa39fca;

pub fn mix(a: u32, b: u32, t: u32) -> u32 {
    let channel = |s: u32| ((((a >> s) & 255) * (255 - t) + ((b >> s) & 255) * t + 127) / 255) << s;
    channel(16) | channel(8) | channel(0)
}

pub struct Video {
    address: *mut u32,
    stride: usize,
    shifts: [u8; 3],
    pub w: usize,
    pub h: usize,
    font: RasterHeight,
    pub cw: usize,
    pub ch: usize,
}
impl Video {
    /// # Safety
    /// The bootloader must map this entire framebuffer writable. The caller
    /// transfers exclusive access until shutdown. Keep these mappings intact.
    pub unsafe fn new(fb: Framebuffer<'static>) -> Self {
        let address = fb.addr().cast::<u32>();
        let (w, h, pitch) = (
            fb.width() as usize,
            fb.height() as usize,
            fb.pitch() as usize,
        );
        assert!(!address.is_null() && address.is_aligned());
        assert!(fb.memory_model() == MemoryModel::RGB && fb.bpp() == 32);
        assert!((640..=8192).contains(&w) && (480..=8192).contains(&h));
        assert!(pitch.is_multiple_of(4) && (w * 4..=65536).contains(&pitch));
        let shifts = [
            fb.red_mask_shift(),
            fb.green_mask_shift(),
            fb.blue_mask_shift(),
        ];
        assert_eq!(
            [
                fb.red_mask_size(),
                fb.green_mask_size(),
                fb.blue_mask_size()
            ],
            [8; 3]
        );
        assert!(shifts.iter().all(|&s| s <= 24 && s % 8 == 0));
        assert!(shifts[0] != shifts[1] && shifts[1] != shifts[2] && shifts[0] != shifts[2]);
        let font = match w.min(h * 16 / 9) {
            1600.. => RasterHeight::Size32,
            1100.. => RasterHeight::Size24,
            800.. => RasterHeight::Size20,
            _ => RasterHeight::Size16,
        };
        let cw = get_raster_width(FontWeight::Regular, font) + 1;
        Self {
            address,
            stride: pitch / 4,
            shifts,
            w,
            h,
            font,
            cw,
            ch: font.val() + 4,
        }
    }
    #[inline]
    fn native(&self, c: u32) -> u32 {
        ((c >> 16) << self.shifts[0])
            | (((c >> 8) & 255) << self.shifts[1])
            | ((c & 255) << self.shifts[2])
    }
    pub fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: u32) {
        if x >= self.w || y >= self.h {
            return;
        }
        let pixel = self.native(color);
        let width = w.min(self.w - x);
        for row in y..y + h.min(self.h - y) {
            for i in 0..width {
                // SAFETY: clip to validated dimensions. Only this CPU writes
                // video memory and the device observes each store.
                unsafe {
                    self.address
                        .add(row * self.stride + x + i)
                        .write_volatile(pixel);
                }
            }
        }
    }
    pub fn glyph(&mut self, x: usize, y: usize, c: u8, fg: u32, bg: u32, bold: bool) {
        self.rect(x, y, self.cw, self.ch, bg);
        if c == b' ' {
            return;
        }
        let weight = if bold {
            FontWeight::Bold
        } else {
            FontWeight::Regular
        };
        if let Some(glyph) = get_raster(c as char, weight, self.font) {
            for (j, row) in glyph.rows().enumerate() {
                for (i, &a) in row.iter().enumerate() {
                    if a > 0 {
                        self.rect(x + i, y + j + 2, 1, 1, mix(bg, fg, a.into()));
                    }
                }
            }
        }
    }
    pub fn label(&mut self, x: usize, y: usize, s: &str, color: u32) {
        for (i, c) in s.bytes().enumerate() {
            self.glyph(x + self.cw * i, y, c, color, BG, false);
        }
    }
}
