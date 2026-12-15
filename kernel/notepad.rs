//! Full-screen editor for the shell's session files. The document and file
//! store live in realos::files. This module owns only input and rendering.
use crate::storage::{Kept, Storage};
use crate::{
    console::{Console, Ink},
    hardware::{self, Serial},
    video::{BG, GOLD, MINT, MUTED, Video, WHITE},
};
use core::fmt::{self, Write};
use realos::{
    Key, Keyboard,
    files::{Document, Refused},
};

const COLS: usize = 200;
const ROWS: usize = 64;
const RULE: u32 = 0x302e4e;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Dim,
    Label,
    Accent,
    Notice,
    Cursor,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Cell(u8, Style);
const SPACE: Cell = Cell(b' ', Style::Plain);
struct Line {
    cells: [Cell; COLS],
    pos: usize,
    style: Style,
}
impl Line {
    fn new() -> Self {
        Self {
            cells: [SPACE; COLS],
            pos: 0,
            style: Style::Plain,
        }
    }
    fn at(&mut self, pos: usize, style: Style) -> &mut Self {
        self.pos = pos;
        self.style = style;
        self
    }
}
impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.pos >= COLS {
                break;
            }
            self.cells[self.pos] = Cell(b, self.style);
            self.pos += 1;
        }
        Ok(())
    }
}

struct Width(usize);
impl Write for Width {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0 += s.len();
        Ok(())
    }
}

struct View {
    previous: [[Cell; COLS]; ROWS],
    top: usize,
    left: usize,
    rows: usize,
    cols: usize,
    margin: usize,
}
impl View {
    fn new(v: &mut Video) -> Self {
        let cols = ((v.w - 2 * (v.w / 20)) / v.cw).min(COLS);
        let rows = (v.h / v.ch - 2).min(ROWS);
        let margin = (v.w - cols * v.cw) / 2;
        v.rect(0, 0, v.w, v.h, BG);
        for y in [v.ch * 5 / 2, v.ch * (rows - 1) + v.ch / 2] {
            v.rect(margin, y, cols * v.cw, 1, RULE);
        }
        Self {
            previous: [[SPACE; COLS]; ROWS],
            top: 0,
            left: 0,
            rows,
            cols,
            margin,
        }
    }

    fn render(&mut self, v: &mut Video, row: usize, line: Line) {
        for col in 0..self.cols {
            let cell = line.cells[col];
            if self.previous[row][col] == cell {
                continue;
            }
            self.previous[row][col] = cell;
            let (fg, bg, bold) = match cell.1 {
                Style::Plain => (0xd7d6ec, BG, false),
                Style::Dim => (MUTED, BG, false),
                Style::Label => (WHITE, BG, true),
                Style::Accent => (MINT, BG, true),
                Style::Notice => (GOLD, BG, true),
                Style::Cursor => (BG, MINT, true),
            };
            v.glyph(
                self.margin + col * v.cw,
                (row + 1) * v.ch,
                cell.0,
                fg,
                bg,
                bold,
            );
        }
    }

    fn paint(
        &mut self,
        v: &mut Video,
        name: &str,
        doc: &Document,
        durable: bool,
        status: &str,
        warning: bool,
    ) {
        let (row, column) = doc.position();
        let height = self.rows - 4;
        self.top = self.top.min(row).max((row + 1).saturating_sub(height));
        let digits = ((self.top + height).ilog10() as usize + 1).max(4);
        let gutter = digits + 2;
        let width = self.cols - gutter;
        self.left = self
            .left
            .min(column)
            .max((column + 1).saturating_sub(width));
        let mut title = Line::new();
        let (state, color) = match (doc.dirty, durable) {
            (true, _) => ("Unsaved", Style::Notice),
            (false, true) => ("Disk", Style::Accent),
            (false, false) => ("RAM", Style::Accent),
        };
        // Reserve space for the state and the storage note before fitting
        // the ASCII path. Keep the filename visible even at 60 columns.
        let note = match (durable, self.cols >= 70) {
            (true, true) => "Saves go to the data disk",
            (true, false) => "Data disk",
            (false, true) => "Files disappear on reboot",
            (false, false) => "RAM only",
        };
        let room = self.cols - note.len() - "Unsaved".len() - 4;
        let label = title.at(0, Style::Label);
        if name.len() > room {
            let _ = write!(label, "...{}", &name[name.len() - (room - 3)..]);
        } else {
            let _ = label.write_str(name);
        }
        let _ = title.at(name.len().min(room) + 2, color).write_str(state);
        let _ = write!(title.at(self.cols - note.len(), Style::Dim), "{note}");
        self.render(v, 0, title);

        let mut lines = doc.visible_lines(row - self.top, self.left, width);
        for i in 0..height {
            let mut line = Line::new();
            let number = self.top + i;
            if let Some(s) = lines.next() {
                let style = if number == row {
                    Style::Accent
                } else {
                    Style::Dim
                };
                let _ = write!(line.at(0, style), "{:>digits$}", number + 1);
                if self.left > 0 {
                    line.cells[digits] = Cell(b'<', Style::Dim);
                }
                let _ = line.at(gutter, Style::Plain).write_str(s);
                if number == row {
                    line.cells[gutter + column - self.left].1 = Style::Cursor;
                }
            }
            self.render(v, i + 2, line);
        }
        let mut footer = Line::new();
        let style = if warning { Style::Notice } else { Style::Dim };
        let _ = footer.at(0, style).write_str(status);
        // Measure, then right-align. The editor must not allocate per key.
        let size = doc.byte_len();
        let stats =
            |w: &mut dyn Write| write!(w, "Ln {}  Col {}   {size} bytes", row + 1, column + 1);
        let mut width = Width(0);
        let _ = stats(&mut width);
        if status.len() + 2 + width.0 <= self.cols {
            let _ = stats(footer.at(self.cols - width.0, Style::Dim));
        }
        self.render(v, self.rows - 1, footer);
    }
}

pub fn run(c: &mut Console, kb: &mut Keyboard, storage: &mut Storage, name: &str) {
    let mut doc = match storage.files.open(name) {
        Ok(doc) => doc,
        Err(message) => {
            c.styled(Ink::Error, format_args!("{message}\n"));
            return;
        }
    };
    let mut view = View::new(&mut c.video);
    const HELP: &str = "Ctrl+S  Save    Esc  Close";
    let mut status = if storage.files.read(name).is_err() {
        "New file    Ctrl+S  Save    Esc  Close"
    } else {
        HELP
    };
    let mut confirming = false;
    let mut warning = false;
    let _ = writeln!(Serial, "Editor opened");
    loop {
        let durable = storage.durable();
        view.paint(&mut c.video, name, &doc, durable, status, warning);
        let key = hardware::key(kb);
        status = HELP;
        warning = false;
        if key == Key::Cancel {
            if !doc.dirty || confirming {
                break;
            }
            confirming = true;
            status = "Esc again to discard    Ctrl+S to save";
            warning = true;
            let _ = writeln!(Serial, "Confirm discard");
            continue;
        }
        confirming = false;
        if key == Key::Save {
            match storage.commit(Some((name, &mut doc))) {
                Ok(Kept::Ram) => {
                    status = "Saved in RAM    Esc  Close";
                    let _ = writeln!(Serial, "Saved {} bytes in RAM", doc.byte_len());
                }
                Ok(Kept::Disk) => {
                    status = "Saved on the disk    Esc  Close";
                    let _ = writeln!(Serial, "Saved {} bytes on the disk", doc.byte_len());
                }
                Err(e) if storage.last_error() == Some(e) => {
                    status = "Disk write failed. Draft open.    Ctrl+S  Retry";
                    warning = true;
                }
                Err(e) => {
                    status = e;
                    warning = true;
                }
            }
        } else if let Err(refused) = doc.edit(key) {
            status = match refused {
                Refused::Full => "File full    1 MiB maximum",
                Refused::OutOfMemory => "Out of memory    Text unchanged",
            };
            warning = true;
        }
    }
    c.backdrop();
    let _ = writeln!(Serial, "Editor closed");
}

/// List a directory, or one file with its directory.
pub fn list(c: &mut Console, storage: &Storage, path: &str) {
    let (dir, entries) = match storage.files.list(path) {
        Ok(listing) => listing,
        Err(message) => {
            c.styled(Ink::Error, format_args!("{message}\n"));
            return;
        }
    };
    let place = match (storage.durable(), storage.last_error()) {
        (true, None) => "on the disk",
        (true, Some(_)) => "on the disk, last write failed",
        (false, _) => "in RAM, lost on reboot",
    };
    c.styled(Ink::Heading, format_args!("{dir}    {place}\n"));
    if entries.is_empty() {
        c.text(Ink::Dim, "No files. Try edit notes.txt or mkdir DIR\n");
    }
    for entry in entries {
        match entry.size {
            None => c.styled(Ink::Accent, format_args!("{}/\n", entry.name)),
            Some(len) => {
                let _ = writeln!(c, "{:<26} {len:>7} bytes", entry.name);
            }
        }
    }
}
