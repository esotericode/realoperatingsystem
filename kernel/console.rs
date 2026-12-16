use crate::{
    hardware::Serial,
    scene::{self, Sky},
    video::{BG, GOLD, MINT, MUTED, Video, WHITE},
};
use core::fmt::{self, Write};
use realos::Editor;

const MAX: usize = 200 * 64;
// "realos ", the current directory's name and " > ".
const PROMPT: usize = 7 + realos::path::MAX_NAME + 3;
// Even the smallest supported viewport must fit a line and its cursor.
const _: () = assert!(PROMPT + realos::LINE_LIMIT < 60 * 8);
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Ink {
    Plain,
    Heading,
    Command,
    Accent,
    Prompt,
    Cursor,
    Dim,
    Error,
}
#[derive(Copy, Clone, PartialEq, Eq)]
struct Cell(u8, Ink);
const BLANK: Cell = Cell(b' ', Ink::Plain);

pub struct Console {
    pub video: Video,
    sky: Option<Sky>,
    cells: [Cell; MAX],
    previous: [Cell; MAX],
    row: usize,
    col: usize,
    cols: usize,
    rows: usize,
    left: usize,
    ink: Ink,
    edit_len: usize,
    memory: u64,
    prompt: [u8; PROMPT],
    prompt_len: usize,
}

impl Console {
    pub fn new(video: Video, memory: u64) -> Self {
        let left = video.w * 27 / 512;
        let cols = ((video.w - 2 * left) / video.cw).min(200);
        let (_, rows) = Self::layout(&video, false);
        assert!(cols >= 60 && Self::layout(&video, true).1 >= 8);
        let mut console = Self {
            video,
            sky: None,
            cells: [BLANK; MAX],
            previous: [BLANK; MAX],
            row: 0,
            col: 0,
            cols,
            rows,
            left,
            ink: Ink::Plain,
            edit_len: 0,
            memory,
            prompt: [0; PROMPT],
            prompt_len: 0,
        };
        console.set_place("/");
        console
    }

    fn layout(v: &Video, landscape: bool) -> (usize, usize) {
        let top = if landscape {
            scene::height(v) + v.ch / 2
        } else {
            v.ch * 3 / 2
        };
        (top, ((v.h - top - v.ch * 2) / v.ch).min(64))
    }

    pub fn sky(&self) -> Option<Sky> {
        self.sky
    }

    pub fn next_sky(&self) -> Sky {
        self.sky.map(Sky::next).unwrap_or_default()
    }

    pub fn set_sky(&mut self, sky: Option<Sky>) {
        let was_visible = self.sky.is_some();
        self.sky = sky;
        if was_visible != sky.is_some() {
            self.backdrop();
        } else if let Some(sky) = sky {
            scene::paint(&mut self.video, sky);
        }
    }

    pub fn backdrop(&mut self) {
        self.background("Up/Down  history     Ctrl+L  clear");
    }
    pub fn background(&mut self, footer: &str) {
        let v = &mut self.video;
        v.rect(0, 0, v.w, v.h, BG);
        if let Some(sky) = self.sky {
            scene::paint(v, sky);
        }
        let y = v.h - v.ch * 3 / 2;
        v.rect(self.left, y - v.ch / 3, v.w - 2 * self.left, 1, 0x302e4e);
        v.rect(self.left, y + v.ch / 2 - 3, 6, 6, MINT);
        v.label(self.left + v.cw * 2, y, "x86_64", MUTED);
        v.label(v.w - self.left - v.cw * footer.len(), y, footer, MUTED);
        self.previous.fill(BLANK);
    }
    fn scroll(&mut self) {
        let end = self.cols * self.rows;
        self.cells.copy_within(self.cols..end, 0);
        self.cells[end - self.cols..end].fill(BLANK);
        self.row -= 1;
    }
    pub fn newline(&mut self) {
        self.col = 0;
        self.row += 1;
        if self.row == self.rows {
            self.scroll();
        }
    }
    fn put(&mut self, ch: u8) {
        if ch == b'\n' {
            self.newline();
            return;
        }
        if self.col == self.cols {
            self.newline();
        }
        self.cells[self.row * self.cols + self.col] = Cell(ch, self.ink);
        self.col += 1;
    }
    pub fn text(&mut self, style: Ink, text: &str) {
        self.styled(style, format_args!("{text}"));
    }
    /// Show a temporary line until the next flush. Keep the full
    /// sequence in the serial log if a later check stalls.
    pub fn progress(&mut self, text: &str) {
        debug_assert!(self.col == 0 && text.is_ascii() && !text.contains('\n'));
        let start = self.row * self.cols;
        self.text(Ink::Command, &text[..text.len().min(self.cols)]);
        let _ = writeln!(Serial);
        self.flush();
        self.cells[start..start + self.cols].fill(BLANK);
        self.col = 0;
    }
    /// cat starts on a new row and draws once, after output is complete.
    /// Keep serial output intact but avoid scrolling a full screen for
    /// every newline of a large file. Reserve one row for the next prompt.
    pub fn print_file(&mut self, text: &str) {
        let mut visible = text;
        if let Some((cut, _)) = text.rmatch_indices('\n').nth(self.rows - 1) {
            let (prefix, tail) = text.split_at(cut + 1);
            let _ = Serial.write_str(prefix);
            self.clear();
            visible = tail;
        }
        self.text(Ink::Plain, visible);
        if !text.ends_with('\n') {
            self.text(Ink::Plain, "\n");
        }
    }
    pub fn styled(&mut self, style: Ink, args: fmt::Arguments<'_>) {
        self.ink = style;
        let _ = self.write_fmt(args);
        self.ink = Ink::Plain;
    }
    pub fn clear(&mut self) {
        self.row = 0;
        self.col = 0;
        self.edit_len = 0;
        self.cells.fill(BLANK);
    }
    /// Show the current directory's name in the prompt.
    pub fn set_place(&mut self, place: &str) {
        self.prompt_len = 0;
        for part in ["realos ", place, " > "] {
            let n = part.len().min(PROMPT - self.prompt_len);
            self.prompt[self.prompt_len..][..n].copy_from_slice(&part.as_bytes()[..n]);
            self.prompt_len += n;
        }
    }
    pub fn edit(&mut self, editor: &Editor, submit: bool) {
        let line = editor.line();
        let prompt = self.prompt;
        let prompt = &prompt[..self.prompt_len];
        let len = prompt.len() + line.len();
        while self.row + len / self.cols >= self.rows {
            self.scroll();
        }
        let base = self.row * self.cols;
        self.cells[base..base + self.edit_len].fill(BLANK);
        for (i, &c) in prompt.iter().chain(line.as_bytes()).enumerate() {
            let style = if i < prompt.len() {
                Ink::Prompt
            } else {
                Ink::Plain
            };
            self.cells[base + i] = Cell(c, style);
        }
        if submit {
            let _ = writeln!(Serial, "$ {line}");
            self.edit_len = 0;
            self.row += (len - 1) / self.cols;
            self.newline();
        } else {
            self.edit_len = len + 1;
            self.cells[base + prompt.len() + editor.cursor()].1 = Ink::Cursor;
            self.flush();
        }
    }
    pub fn flush(&mut self) {
        let v = &mut self.video;
        // Keep a full console of output even with the landscape visible.
        // Only move the viewport, keeping the entire edited line in view.
        let (top, visible) = Self::layout(v, self.sky.is_some());
        let end = self.row + self.edit_len.div_ceil(self.cols);
        let offset = end.saturating_sub(visible) * self.cols;
        for i in 0..self.cols * visible {
            let cell = self.cells[offset + i];
            if self.previous[i] == cell {
                continue;
            }
            self.previous[i] = cell;
            let (fg, bg, bold) = match cell.1 {
                Ink::Plain => (0xd7d6ec, BG, false),
                Ink::Heading => (WHITE, BG, true),
                Ink::Command => (GOLD, BG, true),
                Ink::Prompt => (MINT, BG, true),
                Ink::Accent => (0xc4a4ff, BG, true),
                Ink::Cursor => (BG, MINT, true),
                Ink::Dim => (MUTED, BG, false),
                Ink::Error => (0xff9288, BG, false),
            };
            v.glyph(
                self.left + i % self.cols * v.cw,
                top + i / self.cols * v.ch,
                cell.0,
                fg,
                bg,
                bold,
            );
        }
    }
    pub fn welcome(&mut self) {
        self.text(Ink::Heading, "Welcome to RealOS");
        self.text(Ink::Dim, concat!("  v", env!("REALOS_VERSION"), "\n\n"));
        for (name, desc) in [
            ("help", "Explore commands"),
            ("edit", "Write a note"),
            ("sky", "Show the landscape"),
            ("flight", "Fly through the stars"),
        ] {
            self.hint(name, desc);
        }
        self.newline();
    }
    pub fn hint(&mut self, command: &str, detail: &str) {
        self.ink = Ink::Command;
        let _ = write!(self, "{command:10}");
        self.ink = Ink::Plain;
        let _ = writeln!(self, "{detail}");
    }
    pub fn about(&mut self) {
        self.text(
            Ink::Heading,
            concat!("RealOS ", env!("REALOS_VERSION"), "  /  x86_64\n"),
        );
        let (w, h, m) = (self.video.w, self.video.h, self.memory);
        let _ = writeln!(self, "{w} x {h} framebuffer, 32 bpp");
        let _ = writeln!(self, "{m} MiB usable at boot");
        let drops = crate::hardware::DROPPED.load(core::sync::atomic::Ordering::Relaxed);
        let _ = writeln!(self, "Keyboard queue overflows: {drops}");
    }
}

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Serial.write_str(s)?;
        for c in s.bytes() {
            self.put(c);
        }
        Ok(())
    }
}
