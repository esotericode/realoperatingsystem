//! A small landscape drawn from scratch in 512 x 112 logical pixels.
//! The sun, water and stars share the time-of-day palette. No image files.
use crate::video::{BG, Video, mix};

#[derive(Clone, Copy, Default)]
pub enum Sky {
    #[default]
    Dusk,
    Night,
    Dawn,
}
impl Sky {
    pub fn next(self) -> Self {
        match self {
            Self::Dusk => Self::Night,
            Self::Night => Self::Dawn,
            Self::Dawn => Self::Dusk,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Dusk => "Dusk",
            Self::Night => "Night",
            Self::Dawn => "Dawn",
        }
    }
}

pub fn height(v: &Video) -> usize {
    (v.w * 112 / 512).min(v.h * 2 / 5)
}

struct Art<'a> {
    v: &'a mut Video,
    h: usize,
}
impl Art<'_> {
    fn block(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        // Ignore empty spans where a ridge meets or crosses the waterline.
        if w <= 0 || h <= 0 {
            return;
        }
        let px = |u: i32| u.clamp(0, 512) as usize * self.v.w / 512;
        let py = |u: i32| u.clamp(0, 112) as usize * self.h / 112;
        let (x0, y0) = (px(x), py(y));
        self.v.rect(x0, y0, px(x + w) - x0, py(y + h) - y0, c);
    }
    fn dot(&mut self, x: i32, y: i32, c: u32) {
        self.block(x, y, 1, 1, c);
    }
    fn pine(&mut self, x: i32, y: i32, h: i32, c: u32) {
        self.block(x, y - h, 1, h + 2, c);
        for i in 2..h - 1 {
            let r = (i * 3 / 10 - (3 - (i % 4)) / 2).max(0);
            self.block(x - r, y - h + i, r * 2 + 1, 1, c);
        }
    }
    fn wordmark(&mut self) {
        // Six hand-drawn glyphs. Low rows cast a violet pixel shadow.
        const LOGO: [(i32, [u8; 9]); 6] = [
            (7, [126, 127, 99, 99, 126, 124, 110, 103, 99]),
            (6, [0, 0, 30, 51, 63, 48, 48, 51, 30]),
            (6, [0, 0, 30, 3, 31, 51, 51, 51, 31]),
            (4, [12, 12, 12, 12, 12, 12, 12, 12, 7]),
            (7, [62, 127, 99, 99, 99, 99, 99, 127, 62]),
            (7, [62, 127, 96, 112, 62, 7, 3, 127, 62]),
        ];
        for shadow in [true, false] {
            let mut x = 27;
            for (idx, (width, rows)) in LOGO.into_iter().enumerate() {
                for (j, row) in rows.into_iter().enumerate() {
                    let ink = if shadow {
                        0x342958
                    } else if idx < 4 {
                        mix(0xfffdf2, 0xffe3cf, j as u32 * 22)
                    } else {
                        mix(0xffe779, 0xff805f, j as u32 * 30)
                    };
                    for k in 0..width {
                        if row & (1 << (width - k - 1)) != 0 {
                            let d = if shadow { 2 } else { 0 };
                            self.block(x + 4 * k + d, 31 + 4 * j as i32 + d * 2, 4, 4, ink);
                        }
                    }
                }
                x += 4 * (width + 1);
            }
        }
    }
}

fn ridge(points: &[(i32, i32)], x: i32) -> i32 {
    for pair in points.windows(2) {
        let [(l, a), (r, b)] = [pair[0], pair[1]];
        if x <= r {
            return a + (x - l) * (b - a) / (r - l);
        }
    }
    points.last().unwrap().1
}

pub struct Random(pub u32);
impl Random {
    pub fn pick(&mut self, n: i32) -> i32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        ((self.0 >> 8) % (n as u32)) as i32
    }
}

pub fn paint(v: &mut Video, sky: Sky) {
    let h = height(v);
    let mut a = Art { v, h };
    let mut rng = Random(183);
    let [top, mid, edge, sun, base, far, near, water] = match sky {
        Sky::Dusk => [
            0x171538, 0x644591, 0xff977b, 0xfff4ad, 0xff9e67, 0x975381, 0x443377, 0x664f9e,
        ],
        Sky::Night => [
            0x060920, 0x192e69, 0x4194aa, 0xe4fffa, 0x82d6ef, 0x326194, 0x162b5a, 0x244876,
        ],
        Sky::Dawn => [
            0x193b61, 0x458da9, 0xffc89d, 0xffffde, 0xffcd79, 0x8384aa, 0x365579, 0x6297b7,
        ],
    };
    let night = matches!(sky, Sky::Night);
    let (sx, sy, r): (i32, i32, i32) = if night { (362, 38, 23) } else { (362, 54, 30) };
    // Horizontal color bands, with extra light toward the horizon.
    for y in 0..86 {
        let band = if y < 42 {
            mix(top, mid, (y * 6) as u32)
        } else {
            mix(mid, edge, ((y - 42) * 255 / 43) as u32)
        };
        for x in (0..512).step_by(4) {
            let t = (200i32 - (sx - x).abs()).max(0) * (90 - (sy - y).abs()).max(0) / 185;
            a.block(x, y, 4, 1, mix(band, edge, t as u32));
        }
    }
    for _ in 0..240 {
        let (x, y) = (rng.pick(512), rng.pick(if night { 73 } else { 52 }));
        let c = mix(mid, 0xfff6d9, (50 + rng.pick(205)) as u32);
        if rng.pick(16) == 0 {
            a.block(x - 1, y, 3, 1, c);
            a.block(x, y - 2, 1, 5, c);
            a.dot(x, y, 0xffffff);
        } else {
            a.dot(x, y, c);
        }
    }
    for (x, y, len) in [(241, 28, 15), (284, 15, 7), (455, 23, 20)] {
        for t in 0..len {
            a.dot(x + t, y - t / 2, mix(0xfff3ce, mid, (t * 230 / len) as u32));
        }
    }
    for y in -r..=r {
        for x in -r..=r {
            if x * x + y * y > r * r {
                continue;
            }
            if night && (x - 9) * (x - 9) + (y + 6) * (y + 6) < r * r {
                continue;
            }
            let tone = mix(sun, base, ((r + y) * 220 / (2 * r)) as u32);
            if !night && y > 3 && [5, 12, 18, 19, 24, 25].contains(&y) {
                continue;
            }
            a.dot(sx + x, sy + y, tone);
        }
    }
    for _ in 0..35 {
        let (x, y) = (rng.pick(512), 43 + rng.pick(33));
        if x < 215 || (sx - x).abs() < 20 {
            continue;
        }
        let c = mix(mid, edge, (y - 41) as u32 * 6);
        let w = rng.pick(39) + 7;
        a.block(x, y, w, 1, c);
        a.block(x + w / 3, y - 1, w / 2, 1, c);
    }
    for y in 86..112 {
        a.block(0, y, 512, 1, mix(water, BG, (y - 86) as u32 * 9));
        for _ in 0..15 {
            let x = 250 + rng.pick(190);
            let c = if (x - sx).abs() < 9 + rng.pick(19) {
                mix(water, sun, rng.pick(230) as u32)
            } else {
                mix(water, near, rng.pick(230) as u32)
            };
            a.block(x, y, 1 + rng.pick(12), 1, c);
        }
    }
    let distant = &[
        (0, 55),
        (47, 78),
        (128, 70),
        (192, 82),
        (247, 49),
        (275, 70),
        (305, 58),
        (346, 81),
        (379, 72),
        (413, 51),
        (452, 71),
        (496, 42),
        (512, 52),
    ];
    let middle = &[
        (0, 66),
        (26, 78),
        (60, 74),
        (107, 88),
        (160, 75),
        (195, 85),
        (228, 66),
        (246, 72),
        (276, 52),
        (316, 79),
        (343, 85),
        (386, 82),
        (428, 60),
        (468, 72),
        (512, 49),
    ];
    for x in 0..512 {
        let y = ridge(distant, x) + rng.pick(3) - 1;
        a.block(x, y, 1, 86 - y, far);
        if y < 68 && x % 6 != 0 {
            a.block(x, y, 1, rng.pick(5) + 1, mix(far, edge, 95));
        }
        let y = ridge(middle, x) + rng.pick(3) - 1;
        let slope = if (248..277).contains(&x) || (385..429).contains(&x) {
            near
        } else {
            mix(near, far, 66)
        };
        a.block(x, y, 1, 86 - y, slope);
        if (277..307).contains(&x) || (428..446).contains(&x) {
            a.block(x, y, 1, rng.pick(5) + 1, mix(far, edge, 100));
        }
    }
    let bank = &[
        (0, 67),
        (75, 92),
        (161, 84),
        (232, 82),
        (313, 93),
        (357, 101),
        (400, 91),
        (464, 69),
        (512, 63),
    ];
    let shore = &[
        (0, 78),
        (35, 89),
        (105, 97),
        (157, 91),
        (217, 95),
        (280, 101),
        (332, 108),
        (369, 110),
        (403, 101),
        (429, 88),
        (450, 84),
        (475, 83),
        (512, 72),
    ];
    for x in 0..512 {
        let y = ridge(bank, x);
        let c = mix(near, BG, 127);
        if !(312..402).contains(&x) {
            let shore_y = 94 + (312 - x).clamp(0, 24) / 6;
            a.block(x, y, 1, shore_y - y, c);
            if rng.pick(3) == 0 && !(305..=406).contains(&x) {
                a.pine(x, y, 3 + rng.pick(9), c);
            }
        }
    }
    for x in 0..512 {
        let y = ridge(shore, x) + rng.pick(2);
        a.block(x, y, 1, 112 - y, BG);
        if !(280..404).contains(&x) && !(430..474).contains(&x) && rng.pick(4) == 0 {
            a.pine(
                x,
                y,
                3 + rng.pick(8)
                    + if !(20..487).contains(&x) {
                        rng.pick(25)
                    } else {
                        0
                    },
                BG,
            );
        }
    }
    // The observatory on the right bank.
    for (x, y, h) in [
        (11, 84, 32),
        (20, 87, 19),
        (222, 97, 20),
        (413, 102, 17),
        (475, 88, 31),
        (495, 88, 44),
        (506, 85, 36),
    ] {
        a.pine(x, y, h, BG);
    }
    a.block(441, 69, 18, 18, BG);
    a.block(437, 68, 26, 2, BG);
    for row in 0..8 {
        a.block(448 - row, 56 + row, 4 + 2 * row, 1, BG);
    }
    a.block(449, 49, 1, 9, BG);
    a.block(449, 49, 2, 2, 0xff9271);
    a.block(441, 63, 18, 5, BG);
    for x in [442, 446, 450, 454] {
        a.block(x, 64, 3, 4, sun);
        a.block(x, 67, 3, 1, base);
    }
    a.block(445, 74, 3, 4, base);
    a.block(451, 74, 3, 4, sun);
    a.block(0, 110, 512, 2, BG);
    a.wordmark();
}
