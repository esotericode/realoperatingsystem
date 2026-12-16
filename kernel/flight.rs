//! Fixed-point star flight. Repaint just the old and new star positions.
use crate::{
    clock, hardware,
    scene::Random,
    video::{BG, MUTED, Video, mix},
};
use core::time::Duration;
use realos::{Key, Keyboard};

// 50 frames a second. The wait sleeps until a key or the next frame.
pub const FRAME: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Default)]
struct Star {
    x: i32,
    y: i32,
    depth: i32,
    px: i32,
    py: i32,
    dx: i32,
    dy: i32,
}

impl Star {
    // Project a streak along the star's path. The previous projection stays
    // in the star so a turn or a change of speed erases exactly the old pixels.
    fn paint(&self, v: &mut Video, color: u32) {
        if self.depth == 0 {
            return;
        }
        let steps = self.dx.abs().max(self.dy.abs()).max(1);
        let size = 1 + (256 - self.depth) as usize / 74;
        for t in 0..=steps {
            let x = self.px + self.dx * t / steps;
            let y = self.py + self.dy * t / steps;
            let intensity = (270 - self.depth).min(255) * (steps - t) / steps;
            let ink = mix(BG, color, intensity as u32);
            let width = if t == 0 { size } else { size.min(2) };
            v.rect(x as usize, y as usize, width, width, ink);
        }
    }
}

pub fn fly(v: &mut Video, kb: &mut Keyboard) {
    let mut rng = Random(512);
    let mut stars = [Star::default(); 440];
    let (w, h) = (v.w as i32, v.h as i32 - v.ch as i32 * 2);
    let (mut cx, mut cy, mut speed) = (w / 2, h / 2, 4);
    v.rect(0, 0, v.w, v.h, BG);
    let help = "Arrows  steer     Space  boost     Esc  return";
    v.label(
        (v.w - v.cw * help.len()) / 2,
        v.h - v.ch * 3 / 2,
        help,
        MUTED,
    );
    let mut frame = clock::after(FRAME);
    let mut first = true;
    loop {
        // Input comes first. A queued key returns even after the frame
        // is due, and the frame follows once the queue is empty.
        if let Some(byte) = hardware::byte(Some(frame)) {
            match kb.decode(byte) {
                Some(Key::Cancel | Key::Enter) => return,
                Some(Key::Left) => cx = (cx - w / 20).max(w / 8),
                Some(Key::Right) => cx = (cx + w / 20).min(7 * w / 8),
                Some(Key::Up) => cy = (cy - h / 20).max(h / 8),
                Some(Key::Down) => cy = (cy + h / 20).min(7 * h / 8),
                Some(Key::Text(b' ')) => speed = if speed == 4 { 12 } else { 4 },
                _ => {}
            }
            continue;
        }
        let now = clock::now();
        // Keep the cadence when a wakeup is slightly late. After a
        // missed frame, skip the backlog instead of repainting in a burst.
        frame = frame + FRAME;
        if frame <= now {
            frame = now + FRAME;
        }
        for star in &stars {
            star.paint(v, BG);
        }
        for (i, s) in stars.iter_mut().enumerate() {
            s.depth -= speed;
            if s.depth <= 0 {
                s.x = rng.pick(w * 2) - w;
                s.y = rng.pick(h * 2) - h;
                s.depth = if first { 1 + rng.pick(255) } else { 256 };
            }
            let (x, y) = (cx + s.x * 84 / s.depth, cy + s.y * 84 / s.depth);
            if x < 0 || y < 0 || x >= w - 4 || y >= h - 4 {
                s.depth = 0;
                continue;
            }
            (s.px, s.py) = (x, y);
            let shutter = if speed > 4 { 22 } else { 3 };
            s.dx = (cx - x) * shutter / (s.depth + shutter);
            s.dy = (cy - y) * shutter / (s.depth + shutter);
            let color = [0xc2bbff, 0xffcf99, 0x71eee4, 0xf9f3ff][i % 4];
            s.paint(v, color);
        }
        first = false;
    }
}
