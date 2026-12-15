//! Just enough AML to read the `\_S5` sleep type package without an
//! interpreter. ACPI 6.6 section 7.4.2.6 and Table 7.11 define the package.
//! Section 20.2.5.1 encodes DefName as NameOp (0x08), a NameString and the
//! object. Section 20.2.5.4 encodes DefPackage as PackageOp (0x12),
//! PkgLength (20.2.4), NumElements and the elements. Integer constants use
//! ZeroOp, OneOp or a Byte, Word, DWord or QWord prefix (20.2.3).
//!
//! The reader cannot evaluate conditions or methods. It accepts only a
//! literal package defined unconditionally and rejects anything ambiguous,
//! so an unusual table leaves power-off unavailable instead of writing a
//! guessed sleep type.
//!
//! Every term before the package must still be measured. An operand such
//! as an OperationRegion offset may call a method, and a call is encoded
//! as a name followed by its arguments (section 20.2.5.4, MethodInvocation).
//! As in ACPICA's table load, a name is a call only if a method of that name
//! was defined earlier in the table or declared External, and then it takes
//! that many arguments. The reader finds the definition by walking the table
//! again, entering only scopes whose bytes contain the name. It allocates
//! nothing, so it runs before the kernel heap exists.

/// Why the sleep type is unavailable, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub reason: &'static str,
    /// Byte offset in the AML passed to `soft_off_types`.
    pub offset: usize,
}

enum Halt {
    /// A lookup reached the reference it resolves or found its target.
    Stop,
    Fail(Error),
}
type Result<T> = core::result::Result<T, Halt>;

const NAME_OP: u8 = 0x08;
const PACKAGE_OP: u8 = 0x12;
const ROOT: u8 = b'\\';
const PARENT: u8 = b'^';
const S5: Seg = *b"_S5_";
/// Namespace depth. Firmware paths are rarely more than eight deep.
const MAX_PATH: usize = 16;
/// Scopes, operands and lookups in progress. Each level takes well under
/// 1 KiB of the 512 KiB kernel stack.
const MAX_NESTING: u16 = 160;
/// Operands measured once. A Latitude 5420 DSDT needs 5.
const MEASURED: usize = 1024;
/// Terms read plus 1 per 64 bytes scanned. A 384 KiB Latitude 5420 DSDT
/// costs about 8,000.
const BUDGET: u32 = 5_000_000;

type Seg = [u8; 4];

/// Decode PkgLength at the start of `bytes`. Returns the encoded length,
/// which counts the PkgLength bytes themselves, and the bytes used.
fn package_length(bytes: &[u8]) -> core::result::Result<(usize, usize), &'static str> {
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
fn integer(bytes: &[u8]) -> core::result::Result<(u64, usize), &'static str> {
    let width = match bytes.first() {
        Some(0x00) => return Ok((0, 1)),
        Some(0x01) => return Ok((1, 1)),
        Some(&op) if width(op).is_some() => width(op).unwrap_or(0),
        Some(_) => return Err("\\_S5 element is not a constant"),
        None => return Err("truncated \\_S5 package"),
    };
    let data = bytes.get(1..=width).ok_or("truncated \\_S5 package")?;
    let value = data.iter().rev().fold(0u64, |n, &b| n << 8 | u64::from(b));
    Ok((value, width + 1))
}

/// Bytes after a ByteConst, WordConst, DWordConst or QWordConst prefix.
fn width(op: u8) -> Option<usize> {
    match op {
        0x0a => Some(1),
        0x0b => Some(2),
        0x0c => Some(4),
        0x0e => Some(8),
        _ => None,
    }
}

fn leads_name(op: u8) -> bool {
    matches!(op, ROOT | PARENT | b'_' | b'A'..=b'Z' | 0x2e | 0x2f)
}

/// Operand encodings, section 20.2.5.4.
#[derive(Clone, Copy)]
enum Arg {
    Term,
    /// SuperName: a name or a reference that can be written.
    Super,
    /// SuperName or NullName.
    Target,
    Bytes(usize),
    Name,
}

fn operands(op: u8) -> Option<&'static [Arg]> {
    use Arg::*;
    Some(match op {
        0x70 | 0x9d => &[Term, Super], // Store, CopyObject
        // RefOf, Increment, Decrement, SizeOf, ObjectType
        0x71 | 0x75 | 0x76 | 0x87 | 0x8e => &[Super],
        // Add, Concat, Subtract, Multiply, ShiftLeft, ShiftRight, And,
        // Nand, Or, Nor, Xor, ConcatRes, Mod, Index, ToString
        0x72..=0x74 | 0x77 | 0x79..=0x7f | 0x84 | 0x85 | 0x88 | 0x9c => &[Term, Term, Target],
        0x78 => &[Term, Term, Target, Target], // Divide
        // Not, FindSetLeftBit, FindSetRightBit, ToBuffer,
        // ToDecimalString, ToHexString, ToInteger
        0x80..=0x82 | 0x96..=0x99 => &[Term, Target],
        0x83 | 0x92 => &[Term], // DerefOf, LNot
        0x86 => &[Super, Term], // Notify
        0x89 => &[Term, Bytes(1), Term, Bytes(1), Term, Term], // Match
        0x90 | 0x91 | 0x93..=0x95 => &[Term, Term], // LAnd, LOr, LEqual, LGreater, LLess
        0x9e => &[Term, Term, Term, Target], // Mid
        _ => return None,
    })
}

/// The same after ExtOpPrefix (0x5b).
fn extended_operands(op: u8) -> Option<&'static [Arg]> {
    use Arg::*;
    Some(match op {
        0x12 => &[Super, Target],              // CondRefOf
        0x1f => &[Term; 6],                    // LoadTable
        0x20 => &[Name, Super],                // Load
        0x21 | 0x22 => &[Term],                // Stall, Sleep
        0x23 => &[Super, Bytes(2)],            // Acquire
        0x24 | 0x26 | 0x27 | 0x2a => &[Super], // Signal, Reset, Release, Unload
        0x25 => &[Super, Term],                // Wait
        0x28 | 0x29 => &[Term, Target],        // FromBCD, ToBCD
        0x30 | 0x33 => &[],                    // Revision, Timer
        0x32 => &[Bytes(1), Bytes(4), Term],   // Fatal
        _ => return None,
    })
}

/// An absolute namespace path.
#[derive(Clone, Copy)]
struct Path {
    segs: [Seg; MAX_PATH],
    len: usize,
}

impl PartialEq for Path {
    fn eq(&self, other: &Self) -> bool {
        self.segs() == other.segs()
    }
}

impl Path {
    const ROOT: Self = Self {
        segs: [[0; 4]; MAX_PATH],
        len: 0,
    };
    fn segs(&self) -> &[Seg] {
        &self.segs[..self.len]
    }
    fn child(mut self, seg: Seg) -> Option<Self> {
        *self.segs.get_mut(self.len)? = seg;
        self.len += 1;
        Some(self)
    }
    fn parent(mut self) -> Option<Self> {
        self.len = self.len.checked_sub(1)?;
        Some(self)
    }
}

/// Objects present before any table loads (ACPI 6.6 section 5.3.1).
fn predefined(path: &Path) -> Option<Kind> {
    let [seg] = path.segs() else {
        return path.segs().is_empty().then_some(Kind::Object);
    };
    match seg {
        b"_OSI" => Some(Kind::Method(1)),
        b"_GPE" | b"_PR_" | b"_SB_" | b"_SI_" | b"_TZ_" | b"_GL_" | b"_OS_" | b"_REV" => {
            Some(Kind::Object)
        }
        _ => None,
    }
}

/// A NameString (section 20.2.2) before resolution.
#[derive(Clone, Copy)]
struct Name<'a> {
    root: bool,
    up: usize,
    segs: &'a [u8],
}

impl Name<'_> {
    /// A lone NameSeg also searches enclosing scopes (section 5.3).
    fn searches(&self) -> bool {
        !self.root && self.up == 0 && self.segs.len() == 4
    }
    /// What the name denotes from `scope` without searching.
    fn within(&self, scope: Path) -> Option<Path> {
        let mut path = if self.root { Path::ROOT } else { scope };
        for _ in 0..self.up {
            path = path.parent()?;
        }
        self.segs
            .as_chunks::<4>()
            .0
            .iter()
            .try_fold(path, |p, &s| p.child(s))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Missing,
    Object,
    Method(u8),
}

/// What a walk looks for: the first definition of `target`, or with
/// `sleep`, every definition of `\_S5` as a sleep package.
struct Find {
    target: Path,
    sleep: bool,
    found: Option<Kind>,
    external: Option<Kind>,
    types: Option<(u8, u8)>,
}

#[derive(Clone, Copy)]
struct Span {
    at: usize,
    end: usize,
}

struct Parser<'a> {
    aml: &'a [u8],
    /// A lookup sees only what the table defines before the reference,
    /// as ACPICA's namespace does while loading.
    limit: usize,
    nesting: u16,
    budget: u32,
    lookups: u32,
    /// Ends of operands whose size depended on a lookup, so later lookups
    /// that pass them never repeat it. When full, later ones are measured
    /// again each time, within the budget.
    measured: [(usize, usize); MEASURED],
    used: usize,
}

fn fail<T>(reason: &'static str, offset: usize) -> Result<T> {
    Err(Halt::Fail(Error { reason, offset }))
}

impl<'a> Parser<'a> {
    fn peek(&self, s: &Span) -> Option<u8> {
        (s.at < s.end).then(|| self.aml[s.at])
    }

    fn take(&self, s: &mut Span, n: usize) -> Result<&'a [u8]> {
        if s.end - s.at < n {
            return fail("truncated AML term", s.at);
        }
        s.at += n;
        Ok(&self.aml[s.at - n..s.at])
    }

    fn byte(&self, s: &mut Span) -> Result<u8> {
        Ok(self.take(s, 1)?[0])
    }

    // The opcode has already been consumed. Bound all reads of the package
    // to its own extent, even when more bytes follow in the table.
    fn package(&self, s: &mut Span) -> Result<Span> {
        let start = s.at;
        let (length, used) = match package_length(&self.aml[start..s.end]) {
            Ok(decoded) => decoded,
            Err(e) => return fail(e, start),
        };
        self.take(s, length)?;
        if length < used {
            return fail("short AML package", start);
        }
        Ok(Span {
            at: start + used,
            end: start + length,
        })
    }

    // A field width, also encoded as PkgLength.
    fn bits(&self, s: &mut Span) -> Result<()> {
        match package_length(&self.aml[s.at..s.end]) {
            Ok((_, used)) => self.take(s, used).map(|_| ()),
            Err(e) => fail(e, s.at),
        }
    }

    fn spend(&mut self, cost: u32, at: usize) -> Result<()> {
        match self.budget.checked_sub(cost) {
            Some(left) => {
                self.budget = left;
                Ok(())
            }
            None => fail("AML too complex", at),
        }
    }

    // Callers restore the level unless the whole parse fails. A lookup
    // restores it after a Stop.
    fn enter(&mut self, at: usize) -> Result<()> {
        if self.nesting >= MAX_NESTING {
            return fail("AML nests too deeply", at);
        }
        self.nesting += 1;
        Ok(())
    }

    // NameString, section 20.2.2.
    fn name(&self, s: &mut Span) -> Result<Name<'a>> {
        let start = s.at;
        let mut name = Name {
            root: false,
            up: 0,
            segs: &[],
        };
        if self.peek(s) == Some(ROOT) {
            s.at += 1;
            name.root = true;
        } else {
            while self.peek(s) == Some(PARENT) {
                s.at += 1;
                name.up += 1;
            }
        }
        let count = match self.peek(s) {
            Some(0x00) => {
                s.at += 1;
                0
            }
            Some(0x2e) => {
                s.at += 1;
                2
            }
            Some(0x2f) => {
                s.at += 1;
                match self.byte(s)? {
                    0 => return fail("empty AML name", start),
                    n => usize::from(n),
                }
            }
            _ => 1,
        };
        name.segs = self.take(s, 4 * count)?;
        for (i, &b) in name.segs.iter().enumerate() {
            if !(b == b'_' || b.is_ascii_uppercase() || (i % 4 != 0 && b.is_ascii_digit())) {
                return fail("invalid AML name", start);
            }
        }
        Ok(name)
    }

    fn place(&self, name: Name, scope: Path, at: usize) -> Result<Path> {
        name.within(scope)
            .map_or_else(|| fail("AML name outside the namespace", at), Ok)
    }

    fn string(&self, s: &mut Span) -> Result<()> {
        match self.aml[s.at..s.end].iter().position(|&b| b == 0) {
            Some(n) => self.take(s, n + 1).map(|_| ()),
            None => fail("unterminated AML string", s.at),
        }
    }

    // The object of a Name. Buffers and packages are skipped whole, so their
    // bytes are never read as terms.
    fn data(&self, s: &mut Span) -> Result<()> {
        let at = s.at;
        match self.byte(s)? {
            0x11..=0x13 => {
                self.package(s)?;
            } // Buffer, Package, VarPackage
            0x0d => self.string(s)?,
            0x00 | 0x01 | 0xff => {} // Zero, One, Ones
            op if width(op).is_some() => {
                self.take(s, width(op).unwrap_or(0))?;
            }
            0x5b if self.peek(s) == Some(0x30) => s.at += 1, // Revision
            _ => return fail("unsupported AML data", at),
        }
        Ok(())
    }

    fn sleep_package(&self, s: &mut Span) -> Result<(u8, u8)> {
        let at = s.at;
        if self.byte(s)? != PACKAGE_OP {
            return fail("\\_S5 is not a package", at);
        }
        let mut body = self.package(s)?;
        let count = self.byte(&mut body)?;
        if count < 2 {
            return fail("short \\_S5 package", at);
        }
        let mut types = [0; 2];
        for i in 0..count {
            let (value, used) = match integer(&self.aml[body.at..body.end]) {
                Ok(decoded) => decoded,
                Err(e) => return fail(e, body.at),
            };
            if let Some(slot) = types.get_mut(usize::from(i)) {
                // PM1 SLP_TYP is a three-bit field.
                if value > 7 {
                    return fail("invalid \\_S5 sleep type", body.at);
                }
                *slot = value as u8;
            }
            body.at += used;
        }
        if body.at != body.end {
            return fail("extra \\_S5 package data", body.at);
        }
        Ok((types[0], types[1]))
    }

    /// TermArg: data, a name or call, or an expression.
    fn term_arg(&mut self, s: &mut Span, scope: Path) -> Result<()> {
        let start = s.at;
        if let Some(&(_, end)) = self.measured[..self.used]
            .iter()
            .find(|m| m.0 == start && m.1 <= s.end)
        {
            s.at = end;
            return Ok(());
        }
        self.spend(1, start)?;
        self.enter(start)?;
        let lookups = self.lookups;
        match self.byte(s)? {
            0x00 | 0x01 | 0xff => {}
            op if width(op).is_some() => {
                self.take(s, width(op).unwrap_or(0))?;
            }
            0x0d => self.string(s)?,
            0x11..=0x13 => {
                self.package(s)?;
            }
            0x60..=0x6e => return fail("method variable outside a method", start),
            0x5b => {
                let op = self.byte(s)?;
                let Some(args) = extended_operands(op) else {
                    return fail("unsupported AML expression", start);
                };
                self.operands(s, scope, args)?;
            }
            op if leads_name(op) => {
                s.at = start;
                self.call(s, scope)?;
            }
            op => {
                let Some(args) = operands(op) else {
                    return fail("unsupported AML expression", start);
                };
                self.operands(s, scope, args)?;
            }
        }
        self.nesting -= 1;
        if self.lookups != lookups
            && let Some(slot) = self.measured.get_mut(self.used)
        {
            *slot = (start, s.at);
            self.used += 1;
        }
        Ok(())
    }

    fn operands(&mut self, s: &mut Span, scope: Path, args: &[Arg]) -> Result<()> {
        for &arg in args {
            match arg {
                Arg::Term => self.term_arg(s, scope)?,
                Arg::Super => self.super_name(s, scope)?,
                Arg::Target if self.peek(s) == Some(0) => s.at += 1,
                Arg::Target => self.super_name(s, scope)?,
                Arg::Bytes(n) => {
                    self.take(s, n)?;
                }
                Arg::Name => {
                    self.name(s)?;
                }
            }
        }
        Ok(())
    }

    fn super_name(&mut self, s: &mut Span, scope: Path) -> Result<()> {
        let start = s.at;
        match self.peek(s) {
            Some(op) if leads_name(op) => {
                let name = self.name(s)?;
                if let Kind::Method(1..) = self.kind(name, scope, start)? {
                    return fail("method call as an AML target", start);
                }
            }
            Some(0x5b) if self.aml.get(start + 1) == Some(&0x31) => {
                self.take(s, 2)?;
            } // Debug
            Some(0x71 | 0x83 | 0x88) => self.term_arg(s, scope)?, // RefOf, DerefOf, Index
            Some(0x60..=0x6e) => return fail("method variable outside a method", start),
            _ => return fail("unsupported AML target", start),
        }
        Ok(())
    }

    /// A name in operand position: a reference, or a call that takes the
    /// arguments of an earlier method of that name.
    fn call(&mut self, s: &mut Span, scope: Path) -> Result<Kind> {
        let start = s.at;
        let name = self.name(s)?;
        let kind = self.kind(name, scope, start)?;
        if let Kind::Method(args) = kind {
            for _ in 0..args {
                self.term_arg(s, scope)?;
            }
        }
        Ok(kind)
    }

    /// Resolve a reference made at `at` from `scope`.
    fn kind(&mut self, name: Name, scope: Path, at: usize) -> Result<Kind> {
        if at >= self.limit {
            return Err(Halt::Stop);
        }
        if !name.searches() {
            let path = self.place(name, scope, at)?;
            return self.lookup(path, at);
        }
        let mut candidate = Some(scope);
        while let Some(c) = candidate {
            let path = self.place(name, c, at)?;
            match self.lookup(path, at)? {
                Kind::Missing => candidate = c.parent(),
                kind => return Ok(kind),
            }
        }
        Ok(Kind::Missing)
    }

    /// What `target` is when the table reaches `before`.
    fn lookup(&mut self, target: Path, before: usize) -> Result<Kind> {
        if let Some(kind) = predefined(&target) {
            return Ok(kind);
        }
        let saved = (self.limit, self.nesting);
        self.enter(before)?;
        self.lookups += 1;
        self.limit = before;
        let mut find = Find {
            target,
            sleep: false,
            found: None,
            external: None,
            types: None,
        };
        let all = Span {
            at: 0,
            end: self.aml.len(),
        };
        let walked = self.terms(all, Path::ROOT, &mut find, false);
        (self.limit, self.nesting) = saved;
        match walked {
            Ok(()) | Err(Halt::Stop) => Ok(find.found.or(find.external).unwrap_or(Kind::Missing)),
            Err(e) => Err(e),
        }
    }

    /// Whether a definition of the target could lie in `body`: its name
    /// always contains the final NameSeg.
    fn mentions(&mut self, body: Span, find: &Find) -> Result<bool> {
        let end = body.end.min(self.limit);
        if body.at >= end {
            return Ok(false);
        }
        let seg = find.target.segs().last().copied().unwrap_or_default();
        let bytes = &self.aml[body.at..end];
        self.spend(bytes.len() as u32 / 64 + 1, body.at)?;
        Ok(bytes.windows(4).any(|w| w == seg))
    }

    fn define(
        &self,
        find: &mut Find,
        path: Path,
        kind: Kind,
        conditional: bool,
        at: usize,
    ) -> Result<()> {
        if path != find.target {
            return Ok(());
        }
        if find.sleep {
            return fail(
                match (conditional, kind) {
                    (true, _) => "\\_S5 is defined conditionally",
                    (_, Kind::Method(_)) => "\\_S5 is a method",
                    _ => "\\_S5 is not a package",
                },
                at,
            );
        }
        if conditional {
            return fail("AML name defined conditionally", at);
        }
        find.found = Some(kind);
        Err(Halt::Stop)
    }

    fn named(
        &mut self,
        s: &mut Span,
        scope: Path,
        find: &mut Find,
        conditional: bool,
    ) -> Result<Path> {
        let at = s.at;
        let name = self.name(s)?;
        let path = self.place(name, scope, at)?;
        self.define(find, path, Kind::Object, conditional, at)?;
        Ok(path)
    }

    fn body(&mut self, body: Span, path: Path, find: &mut Find, conditional: bool) -> Result<()> {
        if self.mentions(body, find)? {
            self.terms(body, path, find, conditional)?;
        }
        Ok(())
    }

    /// FieldList, section 20.2.5.2. Field units belong to `scope`.
    fn fields(
        &mut self,
        mut body: Span,
        scope: Path,
        find: &mut Find,
        conditional: bool,
    ) -> Result<()> {
        if !self.mentions(body, find)? {
            return Ok(());
        }
        while body.at < body.end {
            let start = body.at;
            if start >= self.limit {
                return Err(Halt::Stop);
            }
            match self.byte(&mut body)? {
                0x00 => self.bits(&mut body)?, // ReservedField
                0x01 => {
                    self.take(&mut body, 2)?;
                } // AccessField
                0x02 if self.peek(&body) == Some(0x11) => {
                    body.at += 1;
                    self.package(&mut body)?;
                } // ConnectField with a buffer
                0x02 => {
                    self.name(&mut body)?;
                } // ConnectField with a name
                0x03 => {
                    self.take(&mut body, 3)?;
                } // ExtendedAccessField
                _ => {
                    body.at = start;
                    let seg = self.take(&mut body, 4)?;
                    let name = Name {
                        root: false,
                        up: 0,
                        segs: seg,
                    };
                    if !seg.iter().enumerate().all(|(i, &b)| {
                        b == b'_' || b.is_ascii_uppercase() || (i > 0 && b.is_ascii_digit())
                    }) {
                        return fail("invalid AML field", start);
                    }
                    let path = self.place(name, scope, start)?;
                    self.bits(&mut body)?;
                    self.define(find, path, Kind::Object, conditional, start)?;
                }
            }
        }
        Ok(())
    }

    /// A TermList in `scope`. Entered for the root, then only for bodies
    /// that mention the target.
    fn terms(
        &mut self,
        mut s: Span,
        scope: Path,
        find: &mut Find,
        conditional: bool,
    ) -> Result<()> {
        self.enter(s.at)?;
        while s.at < s.end {
            let start = s.at;
            if start >= self.limit {
                return Err(Halt::Stop);
            }
            self.spend(1, start)?;
            match self.byte(&mut s)? {
                NAME_OP => {
                    let at = s.at;
                    let name = self.name(&mut s)?;
                    let path = self.place(name, scope, at)?;
                    if find.sleep && path == find.target && !conditional {
                        let types = self.sleep_package(&mut s)?;
                        if find.types.is_some_and(|t| t != types) {
                            return fail("conflicting \\_S5 packages", start);
                        }
                        find.types = Some(types);
                    } else {
                        self.define(find, path, Kind::Object, conditional, at)?;
                        self.data(&mut s)?;
                    }
                }
                0x06 => {
                    // Alias
                    let source = self.name(&mut s)?;
                    let at = s.at;
                    let alias = self.name(&mut s)?;
                    let path = self.place(alias, scope, at)?;
                    if path == find.target {
                        let kind = match find.sleep {
                            true => Kind::Object,
                            false => self.kind(source, scope, start)?,
                        };
                        self.define(find, path, kind, conditional, at)?;
                    }
                }
                0x10 => {
                    // Scope
                    let mut body = self.package(&mut s)?;
                    let at = body.at;
                    let name = self.name(&mut body)?;
                    let path = self.place(name, scope, at)?;
                    self.body(body, path, find, conditional)?;
                }
                0x14 => {
                    // Method. ACPICA does not load its body into the namespace.
                    let mut body = self.package(&mut s)?;
                    let at = body.at;
                    let name = self.name(&mut body)?;
                    let flags = self.byte(&mut body)?;
                    let path = self.place(name, scope, at)?;
                    self.define(find, path, Kind::Method(flags & 7), conditional, at)?;
                }
                0x15 => {
                    // External (section 20.2.5.2) declares an object that
                    // another table defines.
                    let at = s.at;
                    let name = self.name(&mut s)?;
                    let object = self.byte(&mut s)?;
                    let args = self.byte(&mut s)?;
                    if object == 8 && args > 7 {
                        return fail("invalid External argument count", start);
                    }
                    let path = self.place(name, scope, at)?;
                    if path == find.target && !find.sleep {
                        find.external = Some(match object {
                            8 => Kind::Method(args),
                            _ => Kind::Object,
                        });
                    }
                }
                0x5b => self.extended(&mut s, start, scope, find, conditional)?,
                0x8a..=0x8d | 0x8f => {
                    // CreateDWordField, CreateWordField, CreateByteField,
                    // CreateBitField, CreateQWordField
                    self.term_arg(&mut s, scope)?;
                    self.term_arg(&mut s, scope)?;
                    self.named(&mut s, scope, find, conditional)?;
                }
                0xa0 | 0xa2 => {
                    // If, While: a predicate, then a TermList
                    let mut body = self.package(&mut s)?;
                    if self.mentions(body, find)? {
                        self.term_arg(&mut body, scope)?;
                        self.terms(body, scope, find, true)?;
                    }
                }
                0xa1 => {
                    // Else
                    let body = self.package(&mut s)?;
                    if self.mentions(body, find)? {
                        self.terms(body, scope, find, true)?;
                    }
                }
                0xa3 => {} // Noop
                op if leads_name(op) => {
                    // Module-level code may call a method.
                    s.at = start;
                    if !matches!(self.call(&mut s, scope)?, Kind::Method(_)) {
                        return fail("unsupported AML term", start);
                    }
                }
                op if operands(op).is_some() => {
                    s.at = start;
                    self.term_arg(&mut s, scope)?;
                }
                _ => return fail("unsupported AML term", start),
            }
        }
        self.nesting -= 1;
        Ok(())
    }

    fn extended(
        &mut self,
        s: &mut Span,
        start: usize,
        scope: Path,
        find: &mut Find,
        conditional: bool,
    ) -> Result<()> {
        match self.byte(s)? {
            0x01 => {
                self.named(s, scope, find, conditional)?;
                self.take(s, 1)?;
            } // Mutex
            0x02 => {
                self.named(s, scope, find, conditional)?;
            } // Event
            0x80 => {
                // OperationRegion: space, offset and length
                self.named(s, scope, find, conditional)?;
                self.take(s, 1)?;
                self.term_arg(s, scope)?;
                self.term_arg(s, scope)?;
            }
            0x81 => {
                // Field
                let mut body = self.package(s)?;
                self.name(&mut body)?;
                self.take(&mut body, 1)?;
                self.fields(body, scope, find, conditional)?;
            }
            0x86 => {
                // IndexField
                let mut body = self.package(s)?;
                self.name(&mut body)?;
                self.name(&mut body)?;
                self.take(&mut body, 1)?;
                self.fields(body, scope, find, conditional)?;
            }
            0x87 => {
                // BankField
                let mut body = self.package(s)?;
                self.name(&mut body)?;
                self.name(&mut body)?;
                self.term_arg(&mut body, scope)?;
                self.take(&mut body, 1)?;
                self.fields(body, scope, find, conditional)?;
            }
            op @ (0x82..=0x85) => {
                // Device, Processor, PowerResource, ThermalZone
                let mut body = self.package(s)?;
                let path = self.named(&mut body, scope, find, conditional)?;
                self.take(
                    &mut body,
                    match op {
                        0x83 => 6, // ProcID, PblkAddr, PblkLen
                        0x84 => 3, // SystemLevel, ResourceOrder
                        _ => 0,
                    },
                )?;
                self.body(body, path, find, conditional)?;
            }
            0x88 => {
                // DataRegion
                self.named(s, scope, find, conditional)?;
                for _ in 0..3 {
                    self.term_arg(s, scope)?;
                }
            }
            0x13 => {
                // CreateField
                for _ in 0..3 {
                    self.term_arg(s, scope)?;
                }
                self.named(s, scope, find, conditional)?;
            }
            _ => {
                s.at = start;
                self.term_arg(s, scope)?;
            }
        }
        Ok(())
    }
}

/// The `\_S5` sleep types for PM1a and PM1b.
pub fn soft_off_types(aml: &[u8]) -> core::result::Result<(u8, u8), Error> {
    let mut parser = Parser {
        aml,
        limit: aml.len(),
        nesting: 0,
        budget: BUDGET,
        lookups: 0,
        measured: [(0, 0); MEASURED],
        used: 0,
    };
    let mut find = Find {
        target: Path::ROOT.child(S5).unwrap_or(Path::ROOT),
        sleep: true,
        found: None,
        external: None,
        types: None,
    };
    let all = Span {
        at: 0,
        end: aml.len(),
    };
    match parser.terms(all, Path::ROOT, &mut find, false) {
        Ok(()) => find.types.ok_or(Error {
            reason: "no \\_S5 package",
            offset: aml.len(),
        }),
        Err(Halt::Fail(e)) => Err(e),
        // Only lookups stop early. Each catches its own Stop.
        Err(Halt::Stop) => Err(Error {
            reason: "AML walk stopped early",
            offset: 0,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(aml: &[u8]) -> core::result::Result<(u8, u8), &'static str> {
        soft_off_types(aml).map_err(|e| e.reason)
    }

    use alloc::vec::Vec;

    const PC: [u8; 14] = [
        8, b'\\', b'_', b'S', b'5', b'_', 0x12, 7, 4, 0x0a, 7, 0, 0, 0,
    ];

    /// An opcode, a one- or two-byte PkgLength and the body.
    fn pkg(op: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = op.to_vec();
        match body.len() + 1 {
            n @ ..64 => out.push(n as u8),
            _ => {
                let n = body.len() + 2;
                out.extend([0x40 | (n & 0xf) as u8, (n >> 4) as u8]);
            }
        }
        out.extend_from_slice(body);
        out
    }

    fn name(n: &[u8], data: &[u8]) -> Vec<u8> {
        [&[NAME_OP], n, data].concat()
    }

    /// Method (N, args) { Return (Zero) }
    fn method(n: &[u8], args: u8) -> Vec<u8> {
        pkg(&[0x14], &[n, &[args, 0xa4, 0]].concat())
    }

    /// OperationRegion (N, SystemMemory, offset, length)
    fn region(n: &[u8], offset: &[u8], length: &[u8]) -> Vec<u8> {
        [&[0x5b, 0x80], n, &[0], offset, length].concat()
    }

    fn scope(path: &[u8], body: &[&[u8]]) -> Vec<u8> {
        pkg(&[0x10], &[path, &body.concat()].concat())
    }

    fn device(n: &[u8], body: &[&[u8]]) -> Vec<u8> {
        pkg(&[0x5b, 0x82], &[n, &body.concat()].concat())
    }

    #[test]
    fn named_region_operands() {
        // The Latitude 5420 and 5521 DSDTs size regions with root names
        // and field units before \_S5. Build b0022 stopped at the first.
        let fields = [
            &b"SANV"[..],
            &[1],
            b"FLD1",
            &[8],
            &[0, 8], // Offset
            b"FLD2",
            &[16],
        ]
        .concat();
        let aml = [
            name(b"SANB", &[0x0c, 0x18, 0xf4, 0x92, 0x63]),
            name(b"SANL", &[0x0b, 0xbc, 0x01]),
            region(b"SANV", b"SANB", b"SANL"),
            pkg(&[0x5b, 0x81], &fields),
            region(b"FLDR", b"FLD2", &[0x0a, 0x10]),
            PC.to_vec(),
        ]
        .concat();
        assert_eq!(types(&aml), Ok((7, 0)));
    }

    #[test]
    fn calls_in_operands_take_their_arguments() {
        // OperationRegion (CPWR, SystemMemory, \_SB.PC00.GMHB () + 0x5000,
        // 0x1000) calls a method defined earlier in a device.
        let gmhb = [&[ROOT, 0x2f, 3][..], b"_SB_PC00GMHB"].concat();
        let add = [&[0x72][..], &gmhb, &[0x0b, 0, 0x50, 0]].concat();
        let pc00 = device(b"PC00", &[&name(b"_ADR", &[0]), &method(b"GMHB", 0)]);
        let aml = [
            scope(b"_SB_", &[&pc00]),
            region(b"CPWR", &add, &[0x0b, 0, 0x10]),
            PC.to_vec(),
        ]
        .concat();
        assert_eq!(types(&aml), Ok((7, 0)));

        // MTH2 (One, 0x10) and EXT1 (0x20), defined and declared earlier.
        let two = [&b"MTH2"[..], &[1, 0x0a, 0x10]].concat();
        let one = [&b"EXT1"[..], &[0x0a, 0x20]].concat();
        let external = [&[0x15, ROOT][..], b"EXT1", &[8, 1]].concat();
        let defined = [method(b"MTH2", 2), external];
        let aml = [defined.concat(), region(b"RGN1", &two, &one), PC.to_vec()].concat();
        assert_eq!(types(&aml), Ok((7, 0)));

        // ACPICA reads a method defined later as a plain name, so the
        // operands misalign. The reader refuses the table and says where.
        let aml = [region(b"RGN1", &two, &one), defined.concat(), PC.to_vec()].concat();
        assert_eq!(
            soft_off_types(&aml),
            Err(Error {
                reason: "unsupported AML term",
                offset: 12
            })
        );
    }

    #[test]
    fn operands_in_devices_search_enclosing_scopes() {
        // Finding BAR_ means measuring RGN0 first. Its FOO_ (One) calls the
        // root method, two scopes up.
        let call = [&b"FOO_"[..], &[1]].concat();
        let bar = [&[ROOT, 0x2f, 3][..], b"_SB_DEV0BAR_", &[1]].concat();
        let dev = device(
            b"DEV0",
            &[&region(b"RGN0", &call, &[0x0a, 2]), &method(b"BAR_", 1)],
        );
        let aml = [
            method(b"FOO_", 1),
            scope(b"_SB_", &[&dev]),
            region(b"RGN1", &bar, &[0x0a, 4]),
            PC.to_vec(),
        ]
        .concat();
        assert_eq!(types(&aml), Ok((7, 0)));

        // A nearer data object shadows the method.
        let shadow = name(b"FOO_", &[0]);
        let dev = device(
            b"DEV0",
            &[
                &shadow,
                &region(b"RGN0", b"FOO_", &[0x0a, 2]),
                &method(b"BAR_", 1),
            ],
        );
        let aml = [
            method(b"FOO_", 1),
            scope(b"_SB_", &[&dev]),
            region(b"RGN1", &bar, &[0x0a, 4]),
            PC.to_vec(),
        ]
        .concat();
        assert_eq!(types(&aml), Ok((7, 0)));
    }

    #[test]
    fn conditional_definitions_are_ambiguous() {
        let call = [&b"BAR_"[..], &[1]].concat();
        let aml = [
            pkg(&[0xa0], &[&[1][..], &method(b"BAR_", 1)].concat()),
            region(b"RGN1", &call, &[0x0a, 4]),
            PC.to_vec(),
        ]
        .concat();
        assert_eq!(types(&aml), Err("AML name defined conditionally"));
    }

    #[test]
    fn lookups_end_at_the_reference() {
        // OperationRegion (LOOP, SystemMemory, LOOP + LOOP, LOOP)
        let add = [&[0x72][..], b"LOOPLOOP", &[0]].concat();
        let aml = [region(b"LOOP", &add, b"LOOP"), PC.to_vec()].concat();
        assert_eq!(types(&aml), Ok((7, 0)));

        // Each measured region is reused by every later lookup.
        let mut aml = Vec::new();
        for i in 0..400u16 {
            let digits = [
                b'0' + (i / 100) as u8,
                b'0' + (i / 10 % 10) as u8,
                b'0' + (i % 10) as u8,
            ];
            let n = [&b"N"[..], &digits].concat();
            aml.extend(name(&n, &[1]));
            aml.extend(region(&[&b"R"[..], &digits].concat(), &n, &n));
        }
        aml.extend(PC);
        assert_eq!(types(&aml), Ok((7, 0)));
    }

    #[test]
    fn nesting_and_misplaced_terms_are_refused_where_they_occur() {
        // Not (Not (... Zero ...)), nested beyond the limit.
        let depth = usize::from(MAX_NESTING);
        let deep = [alloc::vec![0x80; depth], alloc::vec![0; depth + 1]].concat();
        let aml = [region(b"DEEP", &deep, &[1]), PC.to_vec()].concat();
        assert_eq!(types(&aml), Err("AML nests too deeply"));
        let shallow = [alloc::vec![0x80; 32], alloc::vec![0; 33]].concat();
        let aml = [region(b"DEEP", &shallow, &[1]), PC.to_vec()].concat();
        assert_eq!(types(&aml), Ok((7, 0)));

        // Local0 is valid only inside a method.
        let aml = [PC.to_vec(), region(b"RGN1", &[0x60], &[1])].concat();
        assert_eq!(
            soft_off_types(&aml),
            Err(Error {
                reason: "method variable outside a method",
                offset: 21
            })
        );
    }

    #[test]
    fn every_corrupted_byte_is_handled_without_panic() {
        let call = [&b"FOO_"[..], &[1]].concat();
        let bar = [&[ROOT, 0x2f, 3][..], b"_SB_DEV0BAR_", &[1]].concat();
        let dev = device(
            b"DEV0",
            &[&region(b"RGN0", &call, &[0x0a, 2]), &method(b"BAR_", 1)],
        );
        let good = [
            method(b"FOO_", 1),
            scope(b"_SB_", &[&dev]),
            region(b"RGN1", &bar, &[0x0a, 4]),
            PC.to_vec(),
        ]
        .concat();
        for at in 0..good.len() {
            for byte in 0..=255 {
                let mut aml = good.clone();
                aml[at] = byte;
                let _ = soft_off_types(&aml);
            }
        }
    }

    /// Replay dumped tables. On Linux, save one with
    /// `sudo cat /sys/firmware/acpi/tables/DSDT > dsdt.dat` and run
    /// `REALOS_DSDT=dsdt.dat cargo test --lib aml::tests::replay -- --ignored --nocapture`.
    /// Join several paths with colons. Keep firmware dumps out of Git.
    #[test]
    #[ignore]
    fn replay() {
        extern crate std;
        let paths = std::env::var("REALOS_DSDT").expect("set REALOS_DSDT");
        for path in paths.split(':') {
            let table = std::fs::read(path).expect("readable table");
            assert_eq!(&table[..4], b"DSDT", "{path}");
            let result = soft_off_types(&table[36..]).map_err(|e| (e.reason, e.offset + 36));
            std::println!("{path}: {result:x?}");
        }
    }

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
        assert_eq!(types(&block(&QEMU)), Ok((0, 0)));
        // Typical PC firmware: Name (\_S5, Package () { 0x07, Zero, ... }).
        let pc = [
            8, b'\\', b'_', b'S', b'5', b'_', 0x12, 7, 4, 0x0a, 7, 0, 0, 0,
        ];
        assert_eq!(types(&block(&pc)), Ok((7, 0)));
        // Word and dword prefixes, two elements, PM1b differs.
        let wide = [
            8, b'_', b'S', b'5', b'_', 0x12, 10, 2, 0x0b, 5, 0, 0x0c, 6, 0, 0, 0,
        ];
        assert_eq!(types(&block(&wide)), Ok((5, 6)));
        // Two-byte PkgLength (lead 0x40 | low nibble, then the high bits).
        let long = [8, b'_', b'S', b'5', b'_', 0x12, 0x46, 0, 3, 1, 1, 0];
        assert_eq!(types(&block(&long)), Ok((1, 1)));
        // Repeated identical definitions agree.
        let mut twice = [0; 24];
        twice[..12].copy_from_slice(&QEMU);
        twice[12..].copy_from_slice(&QEMU);
        assert_eq!(types(&block(&twice)), Ok((0, 0)));
    }

    #[test]
    fn only_root_definitions_count() {
        // A nested device namespace, opaque resource data and a method
        // body must never supply SLP_TYP.
        for prefix in [
            &[0x10, 17, b'_', b'S', b'B', b'_'][..],
            &[8, b'D', b'A', b'T', b'A', 0x11, 15, 0x0a, 12],
            &[0x14, 18, b'T', b'E', b'S', b'T', 0],
        ] {
            let mut data = [0xa3; 48];
            data[..prefix.len()].copy_from_slice(prefix);
            data[prefix.len()..prefix.len() + 12].copy_from_slice(&QEMU);
            assert_eq!(types(&data), Err("no \\_S5 package"));
            data[32..44].copy_from_slice(&QEMU);
            data[40] = 1;
            assert_eq!(types(&data), Ok((1, 0)));
        }
        // A conditional package may replace the root one, so neither counts.
        let mut data = [0xa3; 48];
        data[..3].copy_from_slice(&[0xa0, 14, 0]);
        data[3..15].copy_from_slice(&QEMU);
        assert_eq!(types(&data), Err("\\_S5 is defined conditionally"));
        data[32..44].copy_from_slice(&QEMU);
        assert_eq!(types(&data), Err("\\_S5 is defined conditionally"));
        // QEMU places the package in a Scope with a root prefix and NullName.
        let mut root = [0; 16];
        root[..4].copy_from_slice(&[0x10, 15, ROOT, 0]);
        root[4..].copy_from_slice(&QEMU);
        assert_eq!(types(&root), Ok((0, 0)));
        root[1] -= 1; // The last element would be outside its enclosing scope.
        assert!(types(&root).is_err());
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
        assert_eq!(types(&declared), Ok((0, 0)));
        declared[11] = 0x12; // An ObjectType that looks like PackageOp
        assert_eq!(types(&declared), Ok((0, 0)));
        assert!(types(&declared[..12]).is_err());
        let method = [0x14, 8, b'_', b'S', b'5', b'_', 0, 0xa4, 0];
        assert_eq!(types(&method), Err("\\_S5 is a method"));
        assert!(types(b"_S5_").is_err());
        assert!(types(&[]).is_err());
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
            assert_eq!(types(&block(body)), Err(reason), "{body:x?}");
        }
        let mut conflict = [0; 24];
        conflict[..12].copy_from_slice(&QEMU);
        conflict[12..].copy_from_slice(&QEMU);
        conflict[20] = 1;
        assert_eq!(types(&block(&conflict)), Err("conflicting \\_S5 packages"));
    }

    #[test]
    fn every_truncation_is_rejected_without_panic() {
        let pc = [
            8, b'\\', b'_', b'S', b'5', b'_', 0x12, 7, 4, 0x0a, 7, 0, 0, 0,
        ];
        for end in 0..pc.len() {
            assert!(types(&pc[..end]).is_err());
        }
        for count in [2, 3, 5, 255] {
            let mut wrong = QEMU;
            wrong[7] = count;
            assert!(types(&wrong).is_err());
        }
        for byte in 0..=255 {
            let mut probe = pc;
            probe[7] = byte;
            let _ = types(&probe);
            probe = pc;
            probe[9] = byte;
            let _ = types(&probe);
        }
    }
}
