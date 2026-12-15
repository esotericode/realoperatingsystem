//! Just enough AML to read the `\_S5` sleep type package without an
//! interpreter. ACPI 6.6 section 7.4.2.6 and Table 7.11 define the package.
//! Section 20.2.5.1 encodes DefName as NameOp (0x08), a NameString and the
//! object. Section 20.2.5.4 encodes DefPackage as PackageOp (0x12),
//! PkgLength (20.2.4), NumElements and the elements. Integer constants use
//! ZeroOp, OneOp or a Byte, Word, DWord or QWord prefix (20.2.3).
//!
//! The reader cannot evaluate conditions or methods. Accept only literal
//! packages and reject anything ambiguous, so an unusual table leaves
//! power-off unavailable instead of writing a guessed sleep type.
type Result<T> = core::result::Result<T, &'static str>;

const NAME_OP: u8 = 0x08;
const PACKAGE_OP: u8 = 0x12;
const ROOT: u8 = b'\\';

/// Decode PkgLength at the start of `bytes`. Returns the encoded length,
/// which counts the PkgLength bytes themselves, and the bytes used.
fn package_length(bytes: &[u8]) -> Result<(usize, usize)> {
    let lead = *bytes.first().ok_or("truncated package length")?;
    let follow = usize::from(lead >> 6);
    if follow == 0 {
        return Ok((usize::from(lead & 0x3f), 1));
    }
    if lead & 0x30 != 0 {
        return Err("invalid package length");
    }
    let tail = bytes.get(1..=follow).ok_or("truncated package length")?;
    let length = tail
        .iter()
        .enumerate()
        .fold(usize::from(lead & 0x0f), |n, (i, &b)| {
            n | usize::from(b) << (4 + 8 * i)
        });
    Ok((length, follow + 1))
}

/// Decode one integer constant. Returns the value and the bytes used.
fn integer(bytes: &[u8]) -> Result<(u64, usize)> {
    let width = match bytes.first() {
        Some(0x00) => return Ok((0, 1)),
        Some(0x01) => return Ok((1, 1)),
        Some(0x0a) => 1,
        Some(0x0b) => 2,
        Some(0x0c) => 4,
        Some(0x0e) => 8,
        Some(_) => return Err("\\_S5 element is not a constant"),
        None => return Err("truncated \\_S5 package"),
    };
    let data = bytes.get(1..=width).ok_or("truncated \\_S5 package")?;
    let value = data.iter().rev().fold(0u64, |n, &b| n << 8 | u64::from(b));
    Ok((value, width + 1))
}

/// Cursor over a single AML term list. Never resume scanning at an
/// arbitrary byte when an operand's size is unknown.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (part, rest) = self.0.split_at_checked(n).ok_or("truncated AML term")?;
        self.0 = rest;
        Ok(part)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    // The current opcode has already been consumed. Bound all reads of the
    // package to its own extent, even when more bytes follow in the table.
    fn package(&mut self) -> Result<Reader<'a>> {
        let (length, used) = package_length(self.0)?;
        let contents = self.take(length)?.get(used..).ok_or("short AML package")?;
        Ok(Reader(contents))
    }

    // NameString, ACPI 6.6 section 20.2.2. At the root, a parent prefix
    // would leave the namespace. A root prefix is optional.
    fn name(&mut self) -> Result<&'a [u8]> {
        if self.0.first() == Some(&ROOT) {
            self.byte()?;
        }
        let count = match self.0.first() {
            Some(0x00) => {
                self.byte()?;
                0
            }
            Some(0x2e) => {
                self.byte()?;
                2
            }
            Some(0x2f) => {
                self.byte()?;
                let n = self.byte()?;
                if n == 0 {
                    return Err("empty AML name");
                }
                usize::from(n)
            }
            _ => 1,
        };
        let name = self.take(4 * count)?;
        for (i, &b) in name.iter().enumerate() {
            if !(b == b'_' || b.is_ascii_uppercase() || (i % 4 != 0 && b.is_ascii_digit())) {
                return Err("invalid AML name");
            }
        }
        Ok(name)
    }

    fn constant(&mut self) -> Result<u64> {
        let (value, n) = integer(self.0)?;
        self.take(n)?;
        Ok(value)
    }

    // Unrelated named objects often contain arbitrary resource bytes.
    // Skip the *whole* object without interpreting its data as AML terms.
    fn skip_data(&mut self) -> Result<()> {
        match self.0.first() {
            Some(0x11..=0x13) => {
                self.byte()?;
                self.package()?;
            } // Buffer, Package, VarPackage
            Some(0x0d) => {
                let end = self
                    .0
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or("unterminated AML string")?;
                self.take(end + 1)?;
            }
            Some(0xff) => {
                self.byte()?;
            } // Ones
            Some(0 | 1 | 0x0a..=0x0c | 0x0e) => {
                self.constant()?;
            }
            _ => return Err("unsupported AML data"),
        }
        Ok(())
    }

    fn sleep_package(&mut self) -> Result<(u8, u8)> {
        if self.byte()? != PACKAGE_OP {
            return Err("\\_S5 is not a package");
        }
        let mut body = self.package()?;
        let count = body.byte()?;
        if count < 2 {
            return Err("short \\_S5 package");
        }
        let mut types = [0; 2];
        for i in 0..count {
            let value = body.constant()?;
            if let Some(slot) = types.get_mut(usize::from(i)) {
                // PM1 SLP_TYP is a three-bit field.
                if value > 7 {
                    return Err("invalid \\_S5 sleep type");
                }
                *slot = value as u8;
            }
        }
        if !body.0.is_empty() {
            return Err("extra \\_S5 package data");
        }
        Ok((types[0], types[1]))
    }

    // Only follow unconditional root-level declarations and Scope (\).
    // Unsupported terms disable shutdown without affecting the rest of boot.
    fn root_terms(mut self, depth: u8, found: &mut Option<(u8, u8)>) -> Result<()> {
        if depth > 8 {
            return Err("too many nested AML scopes");
        }
        while !self.0.is_empty() {
            match self.byte()? {
                NAME_OP => {
                    if self.name()? == b"_S5_" {
                        let types = self.sleep_package()?;
                        if found.is_some_and(|f| f != types) {
                            return Err("conflicting \\_S5 packages");
                        }
                        *found = Some(types);
                    } else {
                        self.skip_data()?;
                    }
                }
                0x10 => {
                    // Scope
                    let mut scope = self.package()?;
                    if scope.name()?.is_empty() {
                        scope.root_terms(depth + 1, found)?;
                    }
                }
                0x14 => {
                    // Method
                    if self.package()?.name()? == b"_S5_" {
                        return Err("\\_S5 is a method");
                    }
                }
                0x5b => match self.byte()? {
                    0x01 => {
                        self.name()?;
                        self.byte()?;
                    } // Mutex
                    0x02 => {
                        self.name()?;
                    } // Event
                    0x80 => {
                        // OperationRegion with constant offset and length
                        self.name()?;
                        self.byte()?;
                        self.constant()?;
                        self.constant()?;
                    }
                    0x81..=0x87 => {
                        self.package()?;
                    } // fields and devices
                    _ => return Err("unsupported extended AML term"),
                },
                0xa0..=0xa2 => {
                    self.package()?;
                } // If, Else, While
                // External (ACPI 6.6 section 20.2.5.2) only names an object
                // defined in another table. Compilers place them at the root.
                0x15 => {
                    self.name()?;
                    self.take(2)?; // ObjectType, ArgumentCount
                }
                0x06 => {
                    // Alias. A second name for the _S5 package would still
                    // point to the definition this reader checks.
                    self.name()?;
                    self.name()?;
                }
                0xa3 => {} // Noop
                _ => return Err("unsupported root AML term"),
            }
        }
        Ok(())
    }
}

pub fn soft_off_types(aml: &[u8]) -> Result<(u8, u8)> {
    let mut found = None;
    Reader(aml).root_terms(0, &mut found)?;
    found.ok_or("no \\_S5 package")
}

#[cfg(test)]
mod tests {
    use super::*;

    // QEMU's DSDT: Name (_S5, Package (0x04) { Zero, Zero, Zero, Zero }).
    const QEMU: [u8; 12] = [8, b'_', b'S', b'5', b'_', 0x12, 6, 4, 0, 0, 0, 0];

    fn block(body: &[u8]) -> [u8; 64] {
        // Surround the definition with unrelated AML bytes.
        let mut aml = [0xa3; 64]; // Noop padding
        aml[10..10 + body.len()].copy_from_slice(body);
        aml
    }

    #[test]
    fn literal_packages() {
        assert_eq!(soft_off_types(&block(&QEMU)), Ok((0, 0)));
        // Typical PC firmware: Name (\_S5, Package () { 0x07, Zero, ... }).
        let pc = [
            8, b'\\', b'_', b'S', b'5', b'_', 0x12, 7, 4, 0x0a, 7, 0, 0, 0,
        ];
        assert_eq!(soft_off_types(&block(&pc)), Ok((7, 0)));
        // Word and dword prefixes, two elements, PM1b differs.
        let wide = [
            8, b'_', b'S', b'5', b'_', 0x12, 10, 2, 0x0b, 5, 0, 0x0c, 6, 0, 0, 0,
        ];
        assert_eq!(soft_off_types(&block(&wide)), Ok((5, 6)));
        // Two-byte PkgLength (lead 0x40 | low nibble, then the high bits).
        let long = [8, b'_', b'S', b'5', b'_', 0x12, 0x46, 0, 3, 1, 1, 0];
        assert_eq!(soft_off_types(&block(&long)), Ok((1, 1)));
        // Repeated identical definitions agree.
        let mut twice = [0; 24];
        twice[..12].copy_from_slice(&QEMU);
        twice[12..].copy_from_slice(&QEMU);
        assert_eq!(soft_off_types(&block(&twice)), Ok((0, 0)));
    }

    #[test]
    fn only_root_definitions_count() {
        // A nested device namespace, opaque resource data, method body
        // and conditional declaration must never supply SLP_TYP.
        for prefix in [
            &[0x10, 17, b'_', b'S', b'B', b'_'][..],
            &[8, b'D', b'A', b'T', b'A', 0x11, 15, 0x0a, 12],
            &[0x14, 18, b'T', b'E', b'S', b'T', 0],
            &[0xa0, 14, 0],
        ] {
            let mut data = [0xa3; 48];
            data[..prefix.len()].copy_from_slice(prefix);
            data[prefix.len()..prefix.len() + 12].copy_from_slice(&QEMU);
            assert_eq!(soft_off_types(&data), Err("no \\_S5 package"));
            data[32..44].copy_from_slice(&QEMU);
            data[40] = 1;
            assert_eq!(soft_off_types(&data), Ok((1, 0)));
        }
        // QEMU places the package in a Scope with a root prefix and NullName.
        let mut root = [0; 16];
        root[..4].copy_from_slice(&[0x10, 15, ROOT, 0]);
        root[4..].copy_from_slice(&QEMU);
        assert_eq!(soft_off_types(&root), Ok((0, 0)));
        root[1] -= 1; // The last element would be outside its enclosing scope.
        assert!(soft_off_types(&root).is_err());
        // External (\_SB.PCI0, DeviceObj) and Alias (\_S5, S5X) are skipped
        // as whole declarations.
        let mut declared = [0xa3; 40];
        let external = [
            0x15, ROOT, 0x2e, b'_', b'S', b'B', b'_', b'P', b'C', b'I', b'0', 6, 0,
        ];
        let alias = [0x06, ROOT, b'_', b'S', b'5', b'_', b'S', b'5', b'X', b'_'];
        declared[..13].copy_from_slice(&external);
        declared[13..23].copy_from_slice(&alias);
        declared[23..35].copy_from_slice(&QEMU);
        assert_eq!(soft_off_types(&declared), Ok((0, 0)));
        declared[11] = 0x12; // An ObjectType that looks like PackageOp
        assert_eq!(soft_off_types(&declared), Ok((0, 0)));
        assert!(soft_off_types(&declared[..12]).is_err());
        let method = [0x14, 8, b'_', b'S', b'5', b'_', 0, 0xa4, 0];
        assert_eq!(soft_off_types(&method), Err("\\_S5 is a method"));
        assert!(soft_off_types(b"_S5_").is_err());
        assert!(soft_off_types(&[]).is_err());
    }

    #[test]
    fn reject_ambiguous_or_malformed_packages() {
        for (body, reason) in [
            // Name (_S5, 7)
            (
                &[8, b'_', b'S', b'5', b'_', 0x0a, 7][..],
                "\\_S5 is not a package",
            ),
            // Package with one element.
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 3, 1, 0][..],
                "short \\_S5 package",
            ),
            // A name reference instead of a constant.
            (
                &[
                    8, b'_', b'S', b'5', b'_', 0x12, 6, 2, b'S', b'L', b'P', b'5',
                ][..],
                "\\_S5 element is not a constant",
            ),
            // OnesOp, 8 and a value beyond u8 do not fit SLP_TYP.
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 4, 2, 0xff, 0][..],
                "\\_S5 element is not a constant",
            ),
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 5, 2, 0x0a, 8, 0][..],
                "invalid \\_S5 sleep type",
            ),
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 6, 2, 0x0b, 0, 1, 0][..],
                "invalid \\_S5 sleep type",
            ),
            // Elements run past PkgLength or past the table.
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 3, 2, 0x0a][..],
                "truncated \\_S5 package",
            ),
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 0x3f][..],
                "truncated AML term",
            ),
            (
                &[8, b'_', b'S', b'5', b'_', 0x12, 0x50, 1][..],
                "invalid package length",
            ),
        ] {
            assert_eq!(soft_off_types(&block(body)), Err(reason), "{body:x?}");
        }
        let mut conflict = [0; 24];
        conflict[..12].copy_from_slice(&QEMU);
        conflict[12..].copy_from_slice(&QEMU);
        conflict[20] = 1;
        assert_eq!(
            soft_off_types(&block(&conflict)),
            Err("conflicting \\_S5 packages")
        );
    }

    #[test]
    fn every_truncation_is_rejected_without_panic() {
        let pc = [
            8, b'\\', b'_', b'S', b'5', b'_', 0x12, 7, 4, 0x0a, 7, 0, 0, 0,
        ];
        for end in 0..pc.len() {
            assert!(soft_off_types(&pc[..end]).is_err());
        }
        for count in [2, 3, 5, 255] {
            let mut wrong = QEMU;
            wrong[7] = count;
            assert!(soft_off_types(&wrong).is_err());
        }
        for byte in 0..=255 {
            let mut probe = pc;
            probe[7] = byte;
            let _ = soft_off_types(&probe);
            probe = pc;
            probe[9] = byte;
            let _ = soft_off_types(&probe);
        }
    }
}
