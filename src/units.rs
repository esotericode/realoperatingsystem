//! Sizes for people to read.
use core::fmt::{self, Write};

/// A byte count in the largest binary unit it fills, truncated to one
/// decimal so a size is never overstated: `127 MiB`, `476.9 GiB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bytes(pub u64);

impl Bytes {
    fn write(&self, f: &mut impl Write) -> fmt::Result {
        const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
        let mut unit = 0;
        while unit < UNITS.len() && self.0 >> (10 * (unit + 1)) != 0 {
            unit += 1;
        }
        if unit == 0 {
            return write!(f, "{} bytes", self.0);
        }
        let scale = 1u64 << (10 * unit);
        let (whole, rest) = (self.0 / scale, self.0 % scale);
        let name = UNITS[unit - 1];
        if rest == 0 {
            write!(f, "{whole} {name}")
        } else {
            // rest < scale <= 2^40, so the product fits.
            write!(f, "{whole}.{} {name}", rest * 10 / scale)
        }
    }
}

/// Text short enough for a stack buffer, such as a size.
struct Short {
    bytes: [u8; 24],
    len: usize,
}
impl Write for Short {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl fmt::Display for Bytes {
    /// Honors width and alignment, so sizes can fill a column.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = Short {
            bytes: [0; 24],
            len: 0,
        };
        self.write(&mut text)?;
        // Only whole &str pieces were copied in, so this is UTF-8.
        f.pad(core::str::from_utf8(&text.bytes[..text.len]).map_err(|_| fmt::Error)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    #[test]
    fn sizes_use_the_largest_unit_without_rounding_up() {
        let cases = [
            (0, "0 bytes"),
            (512, "512 bytes"),
            (1023, "1023 bytes"),
            (1024, "1 KiB"),
            (1536, "1.5 KiB"),
            (1 << 20, "1 MiB"),
            ((1 << 20) - 1, "1023.9 KiB"),
            (127 << 20, "127 MiB"),
            (64 << 20, "64 MiB"),
            (512_110_190_592, "476.9 GiB"),
            (1 << 40, "1 TiB"),
            (u64::MAX, "16777215.9 TiB"),
        ];
        for (bytes, text) in cases {
            assert_eq!(format!("{}", Bytes(bytes)), text, "{bytes}");
        }
        assert_eq!(
            format!("[{:<8}|{:>8}]", Bytes(1 << 20), Bytes(512)),
            "[1 MiB   |512 bytes]"
        );
    }
}
