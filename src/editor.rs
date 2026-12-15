use crate::Key;
// Leave room for the longest path command and one maximum-length path.
pub const LIMIT: usize = "mkdir ".len() + crate::path::MAX_PATH;
const HISTORY: usize = 8;

#[derive(Clone, Copy)]
pub struct Line {
    bytes: [u8; LIMIT],
    len: usize,
    overflow: bool,
}
impl Default for Line {
    fn default() -> Self {
        Self {
            bytes: [0; LIMIT],
            len: 0,
            overflow: false,
        }
    }
}
impl Line {
    pub fn text(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect("ASCII input")
    }
}

#[derive(Default)]
pub struct Editor {
    line: Line,
    cursor: usize,
    history: [Line; HISTORY],
    count: usize,
    depth: usize,
    draft: Line,
}
impl Editor {
    pub fn line(&self) -> &str {
        self.line.text()
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    /// Never run or remember a partial command. A dropped byte can change
    /// which file an operation such as rm would affect.
    pub fn submit(&mut self) -> Option<Line> {
        let line = core::mem::take(&mut self.line);
        self.cursor = 0;
        self.depth = 0;
        if line.overflow {
            return None;
        }
        if !line.text().trim().is_empty() && line.text() != self.history[0].text() {
            self.history.rotate_right(1);
            self.history[0] = line;
            self.count = (self.count + 1).min(HISTORY);
        }
        Some(line)
    }
    pub fn edit(&mut self, key: Key) {
        let i = self.cursor;
        let Line {
            bytes,
            len,
            overflow,
        } = &mut self.line;
        match key {
            Key::Text(c) if *len < LIMIT && (32..=126).contains(&c) => {
                bytes.copy_within(i..*len, i + 1);
                bytes[i] = c;
                *len += 1;
                self.cursor += 1;
            }
            Key::Text(32..=126) => *overflow = true,
            Key::Backspace if i > 0 => {
                bytes.copy_within(i..*len, i - 1);
                self.cursor -= 1;
                *len -= 1;
            }
            Key::Delete if i < *len => {
                bytes.copy_within(i + 1..*len, i);
                *len -= 1;
            }
            Key::Left => self.cursor = i.saturating_sub(1),
            Key::Right => self.cursor = (i + 1).min(*len),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = *len,
            Key::Up if self.depth < self.count => {
                if self.depth == 0 {
                    self.draft = self.line;
                }
                self.line = self.history[self.depth];
                self.cursor = self.line.len;
                self.depth += 1;
            }
            Key::Down if self.depth > 0 => {
                self.depth -= 1;
                self.line = if self.depth == 0 {
                    self.draft
                } else {
                    self.history[self.depth - 1]
                };
                self.cursor = self.line.len;
            }
            Key::Cancel => {
                self.depth = 0;
                self.cursor = 0;
                *len = 0;
                *overflow = false;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edit_in_middle() {
        let mut e = Editor::default();
        for c in b"acx" {
            e.edit(Key::Text(*c));
        }
        for k in [
            Key::Backspace,
            Key::Left,
            Key::Text(b'b'),
            Key::Home,
            Key::Delete,
        ] {
            e.edit(k);
        }
        assert_eq!(e.submit().unwrap().text(), "bc");
        assert_eq!((e.line(), e.cursor()), ("", 0));
    }
    #[test]
    fn bounded_input_and_recovery() {
        let mut e = Editor::default();
        for _ in 0..LIMIT + 7 {
            e.edit(Key::Text(b'1'));
        }
        e.edit(Key::Home);
        e.edit(Key::Text(b'a'));
        assert_eq!(e.line().len(), LIMIT);
        e.edit(Key::Cancel);
        e.edit(Key::Text(255));
        assert_eq!(e.line(), "");
    }
    #[test]
    fn truncated_input_is_never_executed_or_recalled() {
        let mut e = Editor::default();
        e.edit(Key::Text(b'x'));
        e.submit().unwrap();
        for _ in 0..=LIMIT {
            e.edit(Key::Text(b'a'));
        }
        e.edit(Key::Up);
        e.edit(Key::Down);
        e.edit(Key::Backspace);
        assert!(e.submit().is_none());
        e.edit(Key::Up);
        assert_eq!(e.submit().unwrap().text(), "x");
        for _ in 0..LIMIT {
            e.edit(Key::Text(b'b'));
        }
        assert_eq!(e.submit().unwrap().text().len(), LIMIT);
    }
    #[test]
    fn history_restores_draft_and_evicts_oldest() {
        let mut e = Editor::default();
        for c in b"0123456789" {
            e.edit(Key::Text(*c));
            e.submit().unwrap();
        }
        e.edit(Key::Text(b'x'));
        for _ in 0..10 {
            e.edit(Key::Up);
        }
        assert_eq!(e.line(), "2");
        for _ in 0..10 {
            e.edit(Key::Down);
        }
        assert_eq!(e.line(), "x");
    }
}
