//! US keyboard, i8042 translation enabled. See the set 1 tables at
//! https://wiki.osdev.org/PS/2_Keyboard#Scan_Code_Set_1
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Key {
    Text(u8),
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Backspace,
    Delete,
    Enter,
    Cancel,
    Clear,
    Save,
}

#[derive(Default)]
pub struct Keyboard {
    extended: bool,
    pause_bytes: u8,
    shifts: u8,
    ctrl: u8,
    caps: bool,
    caps_down: bool,
}

impl Keyboard {
    pub fn decode(&mut self, byte: u8) -> Option<Key> {
        if self.pause_bytes != 0 {
            self.pause_bytes -= 1;
            return None;
        }
        match byte {
            0xe0 => {
                self.extended = true;
                return None;
            }
            0xe1 => {
                self.extended = false;
                self.pause_bytes = 5;
                return None;
            }
            _ => {}
        }
        let ext = core::mem::take(&mut self.extended);
        let down = byte & 0x80 == 0;
        let code = byte & 0x7f;
        let modifier = |bits: &mut u8, mask: u8| {
            if down {
                *bits |= mask;
            } else {
                *bits &= !mask;
            }
        };
        match (ext, code) {
            (false, 0x2a) => modifier(&mut self.shifts, 1),
            (false, 0x36) => modifier(&mut self.shifts, 2),
            (_, 0x1d) => modifier(&mut self.ctrl, if ext { 2 } else { 1 }),
            (false, 0x3a) => {
                if down && !self.caps_down {
                    self.caps = !self.caps;
                }
                self.caps_down = down;
            }
            _ if !down => {}
            (_, 0x1c) => return Some(Key::Enter),
            (true, _) => {
                return Some(match code {
                    0x48 => Key::Up,
                    0x50 => Key::Down,
                    0x4b => Key::Left,
                    0x4d => Key::Right,
                    0x47 => Key::Home,
                    0x4f => Key::End,
                    0x53 => Key::Delete,
                    _ => return None,
                });
            }
            (false, 1) => return Some(Key::Cancel),
            (false, 14) => return Some(Key::Backspace),
            (false, _) if self.ctrl != 0 => {
                return match code {
                    0x26 => Some(Key::Clear),
                    0x1f => Some(Key::Save),
                    0x2e => Some(Key::Cancel),
                    _ => None,
                };
            }
            _ => {
                let (start, plain, shifted): (u8, &[u8], &[u8]) = match code {
                    2..=13 => (2, b"1234567890-=", b"!@#$%^&*()_+"),
                    16..=27 => (16, b"qwertyuiop[]", b"QWERTYUIOP{}"),
                    30..=41 => (30, b"asdfghjkl;'\x60", b"ASDFGHJKL:\"~"),
                    43..=53 => (43, b"\\zxcvbnm,./", b"|ZXCVBNM<>?"),
                    57 => return Some(Key::Text(b' ')),
                    _ => return None,
                };
                let i = (code - start) as usize;
                let upper = (self.shifts != 0) ^ (self.caps && plain[i].is_ascii_alphabetic());
                return Some(Key::Text(if upper { shifted[i] } else { plain[i] }));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modifiers_and_caps_are_independent() {
        let mut kb = Keyboard::default();
        for code in [42, 54, 170] {
            assert_eq!(kb.decode(code), None);
        }
        assert_eq!(kb.decode(30), Some(Key::Text(b'A')));
        for code in [58, 58, 186] {
            kb.decode(code);
        }
        assert_eq!(kb.decode(30), Some(Key::Text(b'a')));
        assert_eq!(kb.decode(2), Some(Key::Text(b'!')));
        kb.decode(182);
        assert_eq!(kb.decode(30), Some(Key::Text(b'A')));
        assert_eq!(kb.decode(2), Some(Key::Text(b'1')));
    }

    #[test]
    fn extended_breaks_pause_and_control() {
        let mut kb = Keyboard::default();
        for b in [0xe1, 29, 69, 0xe1, 157, 197, 0xe0, 0xcb, 0xe0] {
            assert_eq!(kb.decode(b), None);
        }
        assert_eq!(kb.decode(0x4b), Some(Key::Left));
        kb.decode(0x1d);
        assert_eq!(kb.decode(0x26), Some(Key::Clear));
        kb.decode(0x9d);
        assert_eq!(kb.decode(0x26), Some(Key::Text(b'l')));
    }

    #[test]
    fn all_byte_pairs_are_safe() {
        for a in 0..=255 {
            for b in 0..=255 {
                let mut kb = Keyboard::default();
                kb.decode(a);
                if let Some(Key::Text(ch)) = kb.decode(b) {
                    assert!((32..=126).contains(&ch));
                }
            }
        }
    }
}
