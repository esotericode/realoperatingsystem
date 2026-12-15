//! Text files and directories for one boot, held on the kernel heap. An
//! open document is an independent working copy. A failed save or a
//! canceled edit leaves the last save intact. Every allocation is fallible: when
//! memory runs out, the document and the tree stay exactly as they were.
//! Paths are parsed by crate::path and resolved here.
use crate::{
    Key,
    path::{MAX_NAME, Path, Step, check_name},
};
use alloc::vec::Vec;
use core::fmt;

/// Largest document. It bounds the editor's work per key.
pub const MAX_BYTES: usize = 1 << 20;
/// Most files and directories, not counting the root. Lookups scan the
/// whole table, so this also bounds the work per command.
pub const MAX_ENTRIES: usize = 1024;
pub use crate::path::MAX_DEPTH;

const ROOT: usize = usize::MAX;
const NOT_FOUND: &str = "No such file or directory.";
const NOT_DIRECTORY: &str = "Not a directory.";
const IS_DIRECTORY: &str = "That is a directory. Try ls or cd.";

/// Why a document refused an insertion. Nothing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Full,
    OutOfMemory,
}

// An exact-size copy, or None when memory is short.
fn copy(text: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(text.len()).ok()?;
    copy.extend_from_slice(text);
    Some(copy)
}

// Room for one more byte. Doubling keeps typing fast and never passes
// MAX_BYTES. Near exhaustion, grow by a single byte instead.
fn reserve_one(text: &mut Vec<u8>) -> bool {
    if text.len() < text.capacity() {
        return true;
    }
    let doubled = (text.capacity() * 2).clamp(64, MAX_BYTES);
    text.try_reserve_exact(doubled - text.len()).is_ok() || text.try_reserve_exact(1).is_ok()
}

fn as_str(text: &[u8]) -> &str {
    core::str::from_utf8(text).expect("ASCII document")
}

pub struct Document {
    text: Vec<u8>,
    cursor: usize,
    // Always the row containing cursor and its first byte. Keeping these
    // in sync avoids counting all preceding newlines on every redraw.
    row: usize,
    line_start: usize,
    preferred: Option<usize>,
    pub dirty: bool,
}
impl Document {
    pub fn text(&self) -> &str {
        as_str(&self.text)
    }

    pub fn byte_len(&self) -> usize {
        self.text.len()
    }
    // All offsets are byte offsets. Input is printable ASCII plus LF.
    fn start_at(&self, offset: usize) -> usize {
        self.text[..offset]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |n| n + 1)
    }
    fn end(&self) -> usize {
        self.text[self.cursor..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(self.text.len(), |n| self.cursor + n)
    }
    pub fn position(&self) -> (usize, usize) {
        (self.row, self.cursor - self.line_start)
    }

    /// Paint from the cursor's line or a few lines above it. Only validate
    /// the visible bytes as UTF-8. Long single-line notes can be much wider
    /// than the screen.
    pub fn visible_lines(
        &self,
        above: usize,
        left: usize,
        width: usize,
    ) -> impl Iterator<Item = &str> {
        let mut start = self.line_start;
        for _ in 0..above.min(self.row) {
            start = self.start_at(start - 1);
        }
        self.text[start..].split(|&b| b == b'\n').map(move |line| {
            let tail = line.get(left..).unwrap_or_default();
            as_str(&tail[..width.min(tail.len())])
        })
    }
    fn left(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor -= 1;
        if self.cursor < self.line_start {
            self.row -= 1;
            self.line_start = self.start_at(self.cursor);
        }
    }
    fn right(&mut self) {
        if let Some(&b) = self.text.get(self.cursor) {
            self.cursor += 1;
            if b == b'\n' {
                self.row += 1;
                self.line_start = self.cursor;
            }
        }
    }
    fn vertical(&mut self, up: bool) {
        let start = self.line_start;
        let goal = *self.preferred.get_or_insert(self.cursor - start);
        if up {
            if start == 0 {
                return;
            }
            self.cursor = start;
            self.left();
            self.cursor = self.cursor.min(self.line_start + goal);
        } else {
            let end = self.end();
            if end == self.text.len() {
                return;
            }
            self.cursor = end;
            self.right();
            // Stop at the preferred column even on a very long next line.
            let limit = (self.cursor + goal).min(self.text.len());
            self.cursor = self.text[self.cursor..limit]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(limit, |n| self.cursor + n);
        }
    }

    /// An error means the insertion was refused and nothing changed.
    pub fn edit(&mut self, key: Key) -> Result<(), Refused> {
        if !matches!(key, Key::Up | Key::Down) {
            self.preferred = None;
        }
        let i = self.cursor;
        let len = self.text.len();
        match key {
            Key::Left => self.left(),
            Key::Right => self.right(),
            Key::Home => self.cursor = self.line_start,
            Key::End => self.cursor = self.end(),
            Key::Up => self.vertical(true),
            Key::Down => self.vertical(false),
            Key::Backspace | Key::Delete => {
                if (key == Key::Backspace && i == 0) || (key == Key::Delete && i == len) {
                    return Ok(());
                }
                if key == Key::Backspace {
                    self.left();
                }
                self.text.remove(self.cursor);
                self.dirty = true;
            }
            Key::Text(32..=126) | Key::Enter => {
                if len == MAX_BYTES {
                    return Err(Refused::Full);
                }
                if !reserve_one(&mut self.text) {
                    return Err(Refused::OutOfMemory);
                }
                let ch = if let Key::Text(ch) = key { ch } else { b'\n' };
                // Capacity is reserved, so this cannot allocate.
                self.text.insert(i, ch);
                self.right();
                self.dirty = true;
            }
            _ => {}
        }
        Ok(())
    }
}

enum Kind {
    Free,
    Directory,
    File(Vec<u8>),
}

// The tree is a table. Each node names its parent by index and the root has
// no node. A removed node becomes Free and its slot is reused, so indices of
// live nodes never change. Every live node's parent is the root or a live
// directory, because only empty directories can be removed.
struct Node {
    name: [u8; MAX_NAME],
    len: u8,
    parent: usize,
    kind: Kind,
}
impl Node {
    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.len)]).expect("ASCII name")
    }
    fn live(&self) -> bool {
        !matches!(self.kind, Kind::Free)
    }
    fn size(&self) -> Option<usize> {
        match &self.kind {
            Kind::File(text) => Some(text.len()),
            _ => None,
        }
    }
    fn entry(&self) -> Entry<'_> {
        Entry {
            name: self.name(),
            size: self.size(),
        }
    }
}

/// One line of a listing. `size` is None for a directory.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: &'a str,
    pub size: Option<usize>,
}

/// A directory's absolute path, displayed as `/notes/2026`.
#[derive(Clone, Copy)]
pub struct Location<'a> {
    files: &'a RamFiles,
    id: usize,
}
impl fmt::Display for Location<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Directories nest at most MAX_DEPTH levels.
        let mut chain = [ROOT; MAX_DEPTH];
        let (mut depth, mut id) = (0, self.id);
        while id != ROOT {
            chain[depth] = id;
            depth += 1;
            id = self.files.nodes[id].parent;
        }
        if depth == 0 {
            return f.write_str("/");
        }
        for &id in chain[..depth].iter().rev() {
            write!(f, "/{}", self.files.nodes[id].name())?;
        }
        Ok(())
    }
}

pub struct RamFiles {
    nodes: Vec<Node>,
    // The shell's current directory. It is always a live directory, since
    // remove() refuses it and each of its ancestors contains it.
    cwd: usize,
    entries: usize,
}
type WriteThrough<'a> = dyn FnMut(&RamFiles) -> Result<(), &'static str> + 'a;

impl Default for RamFiles {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            cwd: ROOT,
            entries: 0,
        }
    }
}

impl RamFiles {
    fn is_dir(&self, id: usize) -> bool {
        id == ROOT || matches!(self.nodes[id].kind, Kind::Directory)
    }
    fn file(&self, id: usize) -> Option<&Vec<u8>> {
        match &self.nodes.get(id)?.kind {
            Kind::File(text) => Some(text),
            _ => None,
        }
    }
    fn children(&self, dir: usize) -> impl Iterator<Item = (usize, &Node)> {
        self.nodes
            .iter()
            .enumerate()
            .filter(move |(_, n)| n.live() && n.parent == dir)
    }
    fn level(&self, mut id: usize) -> usize {
        let mut level = 0;
        while id != ROOT {
            level += 1;
            id = self.nodes[id].parent;
        }
        level
    }

    // Follow steps from the root or the current directory.
    fn walk<'a>(
        &self,
        path: Path<'a>,
        steps: impl Iterator<Item = Step<'a>>,
    ) -> Result<usize, &'static str> {
        let mut at = if path.absolute { ROOT } else { self.cwd };
        for step in steps {
            if !self.is_dir(at) {
                return Err(NOT_DIRECTORY);
            }
            at = match step {
                Step::Here => at,
                Step::Up if at == ROOT => ROOT,
                Step::Up => self.nodes[at].parent,
                Step::Name(name) => {
                    self.children(at)
                        .find(|(_, n)| n.name() == name)
                        .ok_or(NOT_FOUND)?
                        .0
                }
            };
        }
        Ok(at)
    }
    fn resolve(&self, text: &str) -> Result<usize, &'static str> {
        let path = Path::parse(text)?;
        let id = self.walk(path, path.steps())?;
        if path.directory && !self.is_dir(id) {
            return Err(NOT_DIRECTORY);
        }
        Ok(id)
    }
    // Where a missing entry would go, after checking the limits it would meet.
    fn place<'a>(&self, text: &'a str, directory: bool) -> Result<(usize, &'a str), &'static str> {
        let path = Path::parse(text)?;
        let (steps, name) = path.split_last().ok_or(NOT_FOUND)?;
        let parent = self.walk(path, steps)?;
        if !self.is_dir(parent) || (path.directory && !directory) {
            return Err(NOT_DIRECTORY);
        }
        if self.entries == MAX_ENTRIES {
            return Err("Storage full. Remove a file or directory first.");
        }
        if directory && self.level(parent) == MAX_DEPTH {
            return Err("Directories nest at most 16 levels deep.");
        }
        Ok((parent, name))
    }
    fn insert(&mut self, parent: usize, name: &str, kind: Kind) -> Result<usize, &'static str> {
        let mut node = Node {
            name: [0; MAX_NAME],
            len: name.len() as u8,
            parent,
            kind,
        };
        node.name[..name.len()].copy_from_slice(name.as_bytes());
        let id = if let Some(free) = self.nodes.iter().position(|n| !n.live()) {
            self.nodes[free] = node;
            free
        } else {
            self.nodes
                .try_reserve(1)
                .map_err(|_| "Out of memory. Nothing changed.")?;
            self.nodes.push(node);
            self.nodes.len() - 1
        };
        self.entries += 1;
        Ok(id)
    }

    /// The current directory.
    pub fn location(&self) -> Location<'_> {
        Location {
            files: self,
            id: self.cwd,
        }
    }
    /// The current directory's name, or `/` at the root.
    pub fn here(&self) -> &str {
        if self.cwd == ROOT {
            "/"
        } else {
            self.nodes[self.cwd].name()
        }
    }
    /// Files in every directory.
    pub fn file_count(&self) -> usize {
        self.nodes.iter().filter(|n| n.size().is_some()).count()
    }

    pub fn change_dir(&mut self, text: &str) -> Result<(), &'static str> {
        let id = self.resolve(text)?;
        if !self.is_dir(id) {
            return Err(NOT_DIRECTORY);
        }
        self.cwd = id;
        Ok(())
    }
    pub fn make_dir(&mut self, text: &str) -> Result<(), &'static str> {
        match self.resolve(text) {
            Ok(_) => Err("That name is already in use."),
            Err(NOT_FOUND) => {
                let (parent, name) = self.place(text, true)?;
                self.insert(parent, name, Kind::Directory).map(|_| ())
            }
            Err(e) => Err(e),
        }
    }
    /// A directory's entries, directories first and then files, each by
    /// name. A file lists itself, with its directory.
    pub fn list(&self, text: &str) -> Result<(Location<'_>, Vec<Entry<'_>>), &'static str> {
        let id = self.resolve(text)?;
        let (dir, count) = if self.is_dir(id) {
            (id, self.children(id).count())
        } else {
            (self.nodes[id].parent, 1)
        };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| "Out of memory. Cannot list the directory.")?;
        if dir == id {
            entries.extend(self.children(id).map(|(_, n)| n.entry()));
            entries.sort_unstable_by_key(|e| (e.size.is_some(), e.name));
        } else {
            entries.push(self.nodes[id].entry());
        }
        Ok((
            Location {
                files: self,
                id: dir,
            },
            entries,
        ))
    }
    pub fn read(&self, text: &str) -> Result<&str, &'static str> {
        let id = self.resolve(text)?;
        self.file(id).map(|t| as_str(t)).ok_or(IS_DIRECTORY)
    }
    /// A working copy of a file, or an empty one for a file that could be
    /// created. Nothing is created until save().
    pub fn open(&self, text: &str) -> Result<Document, &'static str> {
        let saved: &[u8] = match self.resolve(text) {
            Ok(id) => self.file(id).ok_or(IS_DIRECTORY)?,
            Err(NOT_FOUND) => {
                self.place(text, false)?;
                &[]
            }
            Err(e) => return Err(e),
        };
        Ok(Document {
            text: copy(saved).ok_or("Out of memory. Cannot open the file.")?,
            cursor: 0,
            row: 0,
            line_start: 0,
            preferred: None,
            dirty: false,
        })
    }
    /// On error the earlier save, if any, and the tree are unchanged.
    pub fn save(&mut self, text: &str, doc: &mut Document) -> Result<(), &'static str> {
        self.save_inner(text, doc, None)
    }

    /// Show the proposed tree to the writer. Keep the previous file until
    /// the writer succeeds, so a discarded draft cannot leak into a later save.
    pub fn save_through(
        &mut self,
        text: &str,
        doc: &mut Document,
        mut write: impl FnMut(&Self) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        self.save_inner(text, doc, Some(&mut write))
    }

    fn save_inner(
        &mut self,
        text: &str,
        doc: &mut Document,
        write: Option<&mut WriteThrough<'_>>,
    ) -> Result<(), &'static str> {
        const SHORT: &str = "Out of memory. Saved copy unchanged.";
        let old_len = self.nodes.len();
        let (id, previous) = match self.resolve(text) {
            Ok(id) => {
                let Some(Node {
                    kind: Kind::File(saved),
                    ..
                }) = self.nodes.get_mut(id)
                else {
                    return Err(IS_DIRECTORY);
                };
                // In RAM alone nothing can fail after copying the bytes.
                if let Some(fresh) = copy(&doc.text) {
                    (id, Kind::File(core::mem::replace(saved, fresh)))
                } else if write.is_none() && saved.capacity() >= doc.text.len() {
                    saved.clear();
                    saved.extend_from_slice(&doc.text);
                    doc.dirty = false;
                    return Ok(());
                } else {
                    return Err(SHORT);
                }
            }
            Err(NOT_FOUND) => {
                let (parent, name) = self.place(text, false)?;
                let fresh = copy(&doc.text).ok_or(SHORT)?;
                let id = self
                    .insert(parent, name, Kind::File(fresh))
                    .map_err(|_| SHORT)?;
                (id, Kind::Free)
            }
            Err(e) => return Err(e),
        };
        if let Some(write) = write
            && let Err(error) = write(self)
        {
            if matches!(previous, Kind::Free) {
                self.entries -= 1;
            }
            self.nodes[id].kind = previous;
            self.nodes.truncate(old_len);
            doc.dirty = true;
            return Err(error);
        }
        doc.dirty = false;
        Ok(())
    }
    /// Remove a file or an empty directory other than the current one.
    pub fn remove(&mut self, text: &str) -> Result<(), &'static str> {
        let id = self.resolve(text)?;
        if id == ROOT {
            return Err("The root directory cannot be removed.");
        }
        if id == self.cwd {
            return Err("You are in that directory. Use cd .. first.");
        }
        if self.children(id).next().is_some() {
            return Err("Directory not empty. Remove its contents first.");
        }
        // Dropping the kind frees a file's text.
        self.nodes[id].kind = Kind::Free;
        self.entries -= 1;
        Ok(())
    }

    /// Bytes that snapshot() produces.
    pub fn snapshot_len(&self) -> u64 {
        4 + self
            .nodes
            .iter()
            .map(|n| match &n.kind {
                Kind::Free => 1,
                Kind::Directory => 6 + u64::from(n.len),
                Kind::File(text) => 10 + u64::from(n.len) + text.len() as u64,
            })
            .sum::<u64>()
    }
    /// Encode the whole table, free slots included, so that indices and
    /// parents are stored as they are. Little-endian: a u32 slot count,
    /// then for each slot a kind byte (0 free, 1 directory, 2 file). A live
    /// slot continues with its name length, name and parent slot
    /// (u32::MAX for the root). A file then has a u32 length and its text.
    /// The current directory is not saved.
    pub fn snapshot(
        &self,
        out: &mut impl FnMut(&[u8]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        out(&(self.nodes.len() as u32).to_le_bytes())?;
        for node in &self.nodes {
            let kind = match node.kind {
                Kind::Free => {
                    out(&[FREE])?;
                    continue;
                }
                Kind::Directory => DIRECTORY,
                Kind::File(_) => FILE,
            };
            let parent = if node.parent == ROOT {
                u32::MAX
            } else {
                node.parent as u32
            };
            out(&[kind, node.len])?;
            out(node.name().as_bytes())?;
            out(&parent.to_le_bytes())?;
            if let Kind::File(text) = &node.kind {
                out(&(text.len() as u32).to_le_bytes())?;
                out(text)?;
            }
        }
        Ok(())
    }
    /// Rebuild a tree from snapshot(), reading exactly its bytes through
    /// `input`. A checksum already matched, but check every invariant the
    /// store relies on anyway, so damaged data can never break the shell.
    pub fn restore(
        input: &mut impl FnMut(&mut [u8]) -> Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        const OOM: &str = "out of memory";
        let word = |input: &mut dyn FnMut(&mut [u8]) -> Result<(), &'static str>| {
            let mut bytes = [0; 4];
            input(&mut bytes).map(|()| u32::from_le_bytes(bytes) as usize)
        };
        let count = word(input)?;
        if count > MAX_ENTRIES {
            return Err(DAMAGED);
        }
        let mut files = Self::default();
        files.nodes.try_reserve_exact(count).map_err(|_| OOM)?;
        for _ in 0..count {
            let mut head = [0; 2];
            input(&mut head[..1])?;
            if head[0] == FREE {
                files.nodes.push(Node {
                    name: [0; MAX_NAME],
                    len: 0,
                    parent: ROOT,
                    kind: Kind::Free,
                });
                continue;
            }
            input(&mut head[1..])?;
            let (kind, len) = (head[0], usize::from(head[1]));
            let mut node = Node {
                name: [0; MAX_NAME],
                len: head[1],
                parent: ROOT,
                kind: Kind::Directory,
            };
            input(node.name.get_mut(..len).ok_or(DAMAGED)?)?;
            let name = core::str::from_utf8(&node.name[..len]).map_err(|_| DAMAGED)?;
            check_name(name).map_err(|_| DAMAGED)?;
            node.parent = match word(input)? {
                0xffff_ffff => ROOT,
                parent if parent < count => parent,
                _ => return Err(DAMAGED),
            };
            node.kind = match kind {
                DIRECTORY => Kind::Directory,
                FILE => {
                    let len = word(input)?;
                    if len > MAX_BYTES {
                        return Err(DAMAGED);
                    }
                    let mut text = Vec::new();
                    text.try_reserve_exact(len).map_err(|_| OOM)?;
                    text.resize(len, 0);
                    input(&mut text)?;
                    // The editor and cat accept printable ASCII and newlines.
                    if !text.iter().all(|&b| b == b'\n' || (32..=126).contains(&b)) {
                        return Err(DAMAGED);
                    }
                    Kind::File(text)
                }
                _ => return Err(DAMAGED),
            };
            files.nodes.push(node);
            files.entries += 1;
        }
        // Parents are live directories, chains end at the root within the
        // depth limits, so there are no cycles, and names are unique in
        // each directory.
        for (id, node) in files.nodes.iter().enumerate().filter(|(_, n)| n.live()) {
            if !files.is_dir(node.parent) {
                return Err(DAMAGED);
            }
            let limit = match node.kind {
                Kind::Directory => MAX_DEPTH,
                _ => MAX_DEPTH + 1,
            };
            let (mut level, mut at) = (0, id);
            while at != ROOT {
                level += 1;
                if level > limit {
                    return Err(DAMAGED);
                }
                at = files.nodes[at].parent;
            }
            if files
                .children(node.parent)
                .any(|(other, n)| other < id && n.name() == node.name())
            {
                return Err(DAMAGED);
            }
        }
        Ok(files)
    }
}

const FREE: u8 = 0;
const DIRECTORY: u8 = 1;
const FILE: u8 = 2;
/// restore() found data the store could not have written.
pub const DAMAGED: &str = "saved files are damaged";

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::scarce;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };
    fn ls<'a>(fs: &'a RamFiles, path: &str) -> Vec<Entry<'a>> {
        fs.list(path).unwrap().1
    }
    fn file(name: &str, size: usize) -> Entry<'_> {
        Entry {
            name,
            size: Some(size),
        }
    }
    fn dir(name: &str) -> Entry<'_> {
        Entry { name, size: None }
    }
    fn key(b: u8) -> Key {
        if b == b'\n' { Key::Enter } else { Key::Text(b) }
    }
    fn type_in(doc: &mut Document, text: &str) {
        for b in text.bytes() {
            doc.edit(key(b)).unwrap();
        }
    }
    #[test]
    fn failed_write_through_preserves_the_draft_and_the_previous_tree() {
        let mut fs = RamFiles::default();
        let mut doc = fs.open("note").unwrap();
        type_in(&mut doc, "original");
        for reuse in [false, true] {
            if reuse {
                fs.make_dir("spare").unwrap();
                fs.remove("spare").unwrap();
            }
            let before = fs.snapshot_len();
            let result = fs.save_through("note", &mut doc, |pending| {
                assert_eq!(pending.read("note"), Ok("original"));
                Err("disk full")
            });
            assert_eq!(result, Err("disk full"));
            assert_eq!(fs.snapshot_len(), before);
            assert_eq!(fs.entries, 0);
            assert_eq!(fs.read("note"), Err(NOT_FOUND));
            assert!(doc.dirty);
        }
        fs.save_through("note", &mut doc, |_| Ok(())).unwrap();
        type_in(&mut doc, " revision");
        assert!(
            fs.save_through("note", &mut doc, |_| Err("failed"))
                .is_err()
        );
        assert!(doc.dirty);
        assert_eq!(doc.text(), "original revision");
        assert_eq!(fs.read("note"), Ok("original"));
        fs.save_through("note", &mut doc, |_| Ok(())).unwrap();
        assert!(!doc.dirty);
        assert_eq!(fs.read("note"), Ok("original revision"));
    }

    #[test]
    fn unsaved_changes_do_not_replace_files() {
        let mut fs = RamFiles::default();
        let mut doc = fs.open("a.txt").unwrap();
        type_in(&mut doc, "first\nsecond");
        assert!(fs.read("a.txt").is_err());
        fs.save("a.txt", &mut doc).unwrap();
        assert!(!doc.dirty);
        doc.edit(Key::Backspace).unwrap();
        assert_eq!(fs.read("a.txt").unwrap(), "first\nsecond");
        assert_eq!(fs.open("a.txt").unwrap().text(), "first\nsecond");
        assert_eq!(ls(&fs, "."), [file("a.txt", 12)]);
    }
    #[test]
    fn cursor_and_viewport_match_the_text_after_mixed_edits() {
        let mut doc = RamFiles::default().open("a").unwrap();
        let keys = [
            Key::Text(b'a'),
            Key::Enter,
            Key::Right,
            Key::Left,
            Key::Down,
            Key::Up,
            Key::Delete,
            Key::Backspace,
            Key::Home,
            Key::End,
            Key::Text(b'b'),
            Key::Text(b'c'),
            Key::Enter,
        ];
        let mut state = 17u32;
        for _ in 0..2000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            doc.edit(keys[state as usize % keys.len()]).unwrap();
            let before = &doc.text()[..doc.cursor];
            let row = before.matches('\n').count();
            assert_eq!(
                doc.position(),
                (row, before.rsplit('\n').next().unwrap().len())
            );
            let expected = doc
                .text()
                .split('\n')
                .skip(row.saturating_sub(3))
                .map(|s| &s[1.min(s.len())..4.min(s.len())]);
            assert!(doc.visible_lines(3, 1, 3).take(7).eq(expected.take(7)));
        }
    }
    #[test]
    fn vertical_navigation_remembers_column_through_empty_lines() {
        let mut doc = RamFiles::default().open("a").unwrap();
        type_in(&mut doc, "abcd\n\nx\n123");
        for (key, position) in [(Key::Up, (2, 1)), (Key::Up, (1, 0)), (Key::Up, (0, 3))] {
            doc.edit(key).unwrap();
            assert_eq!(doc.position(), position);
        }
        for _ in 0..3 {
            doc.edit(Key::Down).unwrap();
        }
        assert_eq!(doc.position(), (3, 3));
        doc.edit(Key::Home).unwrap();
        doc.edit(Key::Backspace).unwrap();
        assert_eq!(doc.text(), "abcd\n\nx123");
        doc.edit(Key::Delete).unwrap();
        assert_eq!(doc.text(), "abcd\n\nx23");
    }
    #[test]
    fn longest_absolute_path_round_trips_through_the_shell() {
        let mut fs = RamFiles::default();
        let name = "z".repeat(MAX_NAME);
        for _ in 0..MAX_DEPTH {
            fs.make_dir(&name).unwrap();
            fs.change_dir(&name).unwrap();
        }
        let dir = fs.location().to_string();
        let path = format!("{dir}/{name}");
        assert_eq!(path.len(), crate::path::MAX_PATH);
        let mut doc = fs.open(&name).unwrap();
        type_in(&mut doc, "found it");
        fs.save(&name, &mut doc).unwrap();
        fs.change_dir("/").unwrap();
        let mut shell = crate::Editor::default();
        for byte in format!("edit {path}").bytes() {
            shell.edit(key(byte));
        }
        let line = shell.submit().unwrap();
        assert_eq!(
            fs.read(line.text().strip_prefix("edit ").unwrap()),
            Ok("found it")
        );
        fs.change_dir(&dir).unwrap();
        assert_eq!(fs.read(&name), Ok("found it"));
    }
    #[test]
    fn paths_reach_files_from_any_directory() {
        let mut fs = RamFiles::default();
        fs.make_dir("notes").unwrap();
        fs.make_dir("notes/2026/").unwrap();
        fs.change_dir("notes/2026").unwrap();
        assert_eq!(fs.location().to_string(), "/notes/2026");
        assert_eq!(fs.here(), "2026");
        let mut doc = fs.open("day1.txt").unwrap();
        type_in(&mut doc, "first day");
        fs.save("day1.txt", &mut doc).unwrap();
        fs.change_dir("/").unwrap();
        assert_eq!(fs.here(), "/");
        for path in [
            "notes/2026/day1.txt",
            "/notes/./2026/../2026//day1.txt",
            "notes/2026/../../notes/2026/day1.txt",
        ] {
            assert_eq!(fs.read(path), Ok("first day"), "{path}");
        }
        fs.change_dir("notes").unwrap();
        assert_eq!(fs.read("2026/day1.txt"), Ok("first day"));
        assert_eq!(fs.read("../notes/2026/day1.txt"), Ok("first day"));
        // The root is its own parent.
        fs.change_dir("../../..").unwrap();
        assert_eq!(fs.location().to_string(), "/");
        // A path from elsewhere saves over the same file.
        let mut doc = fs.open("notes/2026/day1.txt").unwrap();
        type_in(&mut doc, "the ");
        fs.save("/notes/2026/day1.txt", &mut doc).unwrap();
        fs.change_dir("notes/2026").unwrap();
        assert_eq!(fs.read("day1.txt"), Ok("the first day"));
        assert_eq!(fs.file_count(), 1);
    }
    #[test]
    fn files_and_directories_cannot_share_a_name() {
        let mut fs = RamFiles::default();
        fs.make_dir("a").unwrap();
        let mut doc = fs.open("b.txt").unwrap();
        fs.save("b.txt", &mut doc).unwrap();
        let taken = Err("That name is already in use.");
        for path in ["a", "b.txt", "/", "a/.."] {
            assert_eq!(fs.make_dir(path), taken, "{path}");
        }
        let is_dir = "That is a directory. Try ls or cd.";
        assert_eq!(fs.open("a").err(), Some(is_dir));
        assert_eq!(fs.open("/").err(), Some(is_dir));
        assert_eq!(fs.read("a"), Err(is_dir));
        assert_eq!(fs.save("a", &mut doc), Err(is_dir));
        let not_dir = "Not a directory.";
        assert_eq!(fs.change_dir("b.txt"), Err(not_dir));
        assert_eq!(fs.read("b.txt/"), Err(not_dir));
        assert_eq!(fs.read("b.txt/.."), Err(not_dir));
        assert_eq!(fs.make_dir("b.txt/c"), Err(not_dir));
        assert_eq!(fs.open("b.txt/c").err(), Some(not_dir));
        assert_eq!(fs.open("new/").err(), Some(not_dir));
        let missing = "No such file or directory.";
        assert_eq!(fs.change_dir("nowhere"), Err(missing));
        assert_eq!(fs.make_dir("x/y"), Err(missing));
        assert_eq!(fs.make_dir("x/.."), Err(missing));
        assert_eq!(fs.open("x/y.txt").err(), Some(missing));
        assert_eq!(fs.remove("x"), Err(missing));
        let name = "Use 1-24 letters, digits, dots, dashes or underscores in a name.";
        for path in ["two words", "abcdefghijklmnopqrstuvwxyz", "a/b c"] {
            assert_eq!(fs.open(path).err(), Some(name), "{path}");
        }
        assert_eq!(ls(&fs, "/"), [dir("a"), file("b.txt", 0)]);
    }
    #[test]
    fn removal_keeps_the_tree_consistent() {
        let mut fs = RamFiles::default();
        fs.make_dir("a").unwrap();
        fs.make_dir("a/b").unwrap();
        let mut doc = fs.open("a/b/f.txt").unwrap();
        fs.save("a/b/f.txt", &mut doc).unwrap();
        let not_empty = Err("Directory not empty. Remove its contents first.");
        assert_eq!(fs.remove("a"), not_empty);
        assert_eq!(fs.remove("a/b"), not_empty);
        let root = Err("The root directory cannot be removed.");
        assert_eq!(fs.remove("/"), root);
        assert_eq!(fs.remove(".."), root);
        fs.change_dir("a/b").unwrap();
        fs.remove("f.txt").unwrap();
        let in_use = Err("You are in that directory. Use cd .. first.");
        assert_eq!(fs.remove("."), in_use);
        assert_eq!(fs.remove("/a/b"), in_use);
        assert_eq!(fs.remove(".."), not_empty);
        fs.change_dir("..").unwrap();
        fs.remove("b").unwrap();
        assert!(ls(&fs, ".").is_empty());
        // Freed slots are reused without moving live entries.
        fs.make_dir("c").unwrap();
        fs.save("c/g.txt", &mut doc).unwrap();
        assert_eq!(fs.nodes.len(), 3);
        assert_eq!(fs.location().to_string(), "/a");
        fs.change_dir("c").unwrap();
        assert_eq!(fs.location().to_string(), "/a/c");
        assert_eq!(fs.file_count(), 1);
    }
    #[test]
    fn listings_show_directories_first() {
        let mut fs = RamFiles::default();
        let mut doc = fs.open("zeta.txt").unwrap();
        type_in(&mut doc, "z");
        for path in ["zeta.txt", "alpha.txt"] {
            fs.save(path, &mut doc).unwrap();
        }
        fs.make_dir("music").unwrap();
        fs.make_dir("books").unwrap();
        fs.save("books/b.txt", &mut doc).unwrap();
        let root = [
            dir("books"),
            dir("music"),
            file("alpha.txt", 1),
            file("zeta.txt", 1),
        ];
        assert_eq!(ls(&fs, "."), root);
        assert_eq!(ls(&fs, "books"), [file("b.txt", 1)]);
        let (at, one) = fs.list("books/b.txt").unwrap();
        assert_eq!(
            (at.to_string(), one),
            ("/books".into(), vec![file("b.txt", 1)])
        );
        assert!(ls(&fs, "music/").is_empty());
        assert_eq!(fs.file_count(), 3);
    }
    #[test]
    fn a_canceled_edit_creates_nothing() {
        let mut fs = RamFiles::default();
        fs.make_dir("d").unwrap();
        let mut doc = fs.open("d/draft.txt").unwrap();
        type_in(&mut doc, "never saved");
        drop(doc);
        assert_eq!(fs.read("d/draft.txt"), Err("No such file or directory."));
        assert!(ls(&fs, "d").is_empty());
        assert_eq!(fs.file_count(), 0);
    }
    #[test]
    fn entries_and_depth_are_bounded() {
        let mut fs = RamFiles::default();
        let mut doc = fs.open("a").unwrap();
        for i in 0..MAX_ENTRIES {
            fs.save(&format!("f{i}"), &mut doc).unwrap();
        }
        let full = "Storage full. Remove a file or directory first.";
        assert_eq!(fs.open("more").err(), Some(full));
        assert_eq!(fs.make_dir("more"), Err(full));
        // Saved files can still change.
        type_in(&mut doc, "x");
        fs.save("f7", &mut doc).unwrap();
        fs.remove("f3").unwrap();
        fs.make_dir("more").unwrap();
        assert_eq!((fs.read("f7"), fs.file_count()), (Ok("x"), MAX_ENTRIES - 1));

        let mut fs = RamFiles::default();
        for _ in 0..MAX_DEPTH {
            fs.make_dir("d").unwrap();
            fs.change_dir("d").unwrap();
        }
        let deep = Err("Directories nest at most 16 levels deep.");
        assert_eq!(fs.make_dir("d"), deep);
        // Files still fit in the deepest directory.
        fs.save("leaf.txt", &mut doc).unwrap();
        assert_eq!(fs.location().to_string(), "/d".repeat(MAX_DEPTH));
        fs.change_dir("/").unwrap();
        assert_eq!(fs.read(&format!("{}leaf.txt", "d/".repeat(16))), Ok("x"));
    }
    #[test]
    fn exhausted_memory_keeps_the_tree() {
        let mut fs = RamFiles::default();
        let made = {
            let _scarce = scarce::limit(600);
            (0..100)
                .take_while(|i| fs.make_dir(&format!("d{i}")).is_ok())
                .count()
        };
        assert!((1..100).contains(&made), "{made}");
        let mut doc = fs.open("new.txt").unwrap();
        type_in(&mut doc, "x");
        {
            let _scarce = scarce::limit(600);
            assert_eq!(fs.make_dir("extra"), Err("Out of memory. Nothing changed."));
            let short = Err("Out of memory. Saved copy unchanged.");
            assert_eq!(fs.save("new.txt", &mut doc), short);
            assert!(doc.dirty);
        }
        assert_eq!(ls(&fs, ".").len(), made);
        assert_eq!(fs.read("new.txt"), Err("No such file or directory."));
        fs.make_dir("extra").unwrap();
        fs.save("new.txt", &mut doc).unwrap();
        assert_eq!(ls(&fs, ".").len(), made + 2);
    }
    // Encode slots by hand: (kind, name, parent, text).
    fn raw(slots: &[(u8, &str, u32, &str)]) -> Vec<u8> {
        let mut out = (slots.len() as u32).to_le_bytes().to_vec();
        for &(kind, name, parent, text) in slots {
            out.push(kind);
            if kind == FREE {
                continue;
            }
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&parent.to_le_bytes());
            if kind == FILE {
                out.extend_from_slice(&(text.len() as u32).to_le_bytes());
                out.extend_from_slice(text.as_bytes());
            }
        }
        out
    }
    fn restored(bytes: &[u8]) -> Result<RamFiles, &'static str> {
        let mut at = 0;
        let fs = RamFiles::restore(&mut |out: &mut [u8]| {
            let end = at + out.len();
            out.copy_from_slice(bytes.get(at..end).ok_or("short")?);
            at = end;
            Ok(())
        })?;
        assert_eq!(at, bytes.len(), "trailing bytes");
        Ok(fs)
    }
    #[test]
    fn snapshots_round_trip_and_match_their_length() {
        let mut fs = RamFiles::default();
        fs.make_dir("d").unwrap();
        let mut doc = fs.open("d/f.txt").unwrap();
        type_in(&mut doc, "line one\nline two");
        fs.save("d/f.txt", &mut doc).unwrap();
        fs.save("gone", &mut doc).unwrap();
        fs.remove("gone").unwrap();
        let mut bytes = Vec::new();
        fs.snapshot(&mut |b| {
            bytes.extend_from_slice(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(bytes.len() as u64, fs.snapshot_len());
        const R: u32 = u32::MAX;
        let expected = raw(&[
            (DIRECTORY, "d", R, ""),
            (FILE, "f.txt", 0, "line one\nline two"),
            (FREE, "", 0, ""),
        ]);
        assert_eq!(bytes, expected);
        let back = restored(&bytes).unwrap();
        assert_eq!(back.read("/d/f.txt"), Ok("line one\nline two"));
        assert_eq!(
            (back.file_count(), back.entries, back.nodes.len()),
            (1, 2, 3)
        );
    }
    #[test]
    fn restore_rejects_trees_the_store_could_not_build() {
        const R: u32 = u32::MAX;
        let (d, f) = (DIRECTORY, FILE);
        let damaged: Result<(), _> = Err(DAMAGED);
        let deep: Vec<_> = (0..=MAX_DEPTH as u32)
            .map(|i| (d, "d", if i == 0 { R } else { i - 1 }, ""))
            .collect();
        let mut leaf = deep[..MAX_DEPTH].to_vec();
        leaf.push((f, "leaf", MAX_DEPTH as u32 - 1, "ok"));
        assert!(restored(&raw(&leaf)).is_ok());
        for slots in [
            &[(f, "f", R, "x"), (f, "g", 0, "y")][..],
            &[(d, "a", 1, ""), (d, "b", 0, "")],
            &[(d, "a", 0, "")],
            &[(d, "a", 5, "")],
            &[(FREE, "", 0, ""), (f, "f", 0, "")],
            &[(d, "a", R, ""), (f, "a", R, "")],
            &[(d, "..", R, "")],
            &[(f, "a b", R, "")],
            &[(f, "", R, "")],
            &[(7, "a", R, "")],
            &[(f, "a", R, "tab\there")],
            &deep,
        ] {
            assert_eq!(restored(&raw(slots)).err(), damaged.err(), "{slots:?}");
        }
        // The same name in different directories is fine.
        assert!(restored(&raw(&[(d, "a", R, ""), (f, "a", 0, "")])).is_ok());
        let mut long = raw(&[(f, "a", R, "")]);
        long[11..15].copy_from_slice(&(MAX_BYTES as u32 + 1).to_le_bytes());
        assert_eq!(restored(&long).err(), damaged.err());
        let mut many = raw(&[]);
        many[..4].copy_from_slice(&(MAX_ENTRIES as u32 + 1).to_le_bytes());
        assert_eq!(restored(&many).err(), damaged.err());
        let mut name = raw(&[(f, "a", R, "")]);
        name[5] = MAX_NAME as u8 + 1;
        assert_eq!(restored(&name).err(), damaged.err());
        let whole = raw(&[(d, "a", R, ""), (f, "b", 0, "text")]);
        for end in 0..whole.len() {
            assert_eq!(restored(&whole[..end]).err(), Some("short"), "{end}");
        }
    }
    #[test]
    fn full_document_rejects_insertions_and_recovers() {
        let mut doc = RamFiles::default().open("a").unwrap();
        for _ in 0..MAX_BYTES {
            doc.edit(Key::Text(b'a')).unwrap();
        }
        assert_eq!(doc.text.capacity(), MAX_BYTES);
        doc.edit(Key::Home).unwrap();
        assert_eq!(doc.edit(Key::Enter), Err(Refused::Full));
        assert_eq!(doc.position(), (0, 0));
        assert_eq!(doc.text().len(), MAX_BYTES);
        doc.edit(Key::Delete).unwrap();
        doc.edit(Key::Enter).unwrap();
        assert_eq!(doc.position(), (1, 0));
    }
    #[test]
    fn documents_grow_past_the_old_page_limit() {
        let mut fs = RamFiles::default();
        let line = "The quick brown fox jumps over the lazy dog. 0123456789\n";
        let text = line.repeat(200);
        let mut doc = fs.open("long.txt").unwrap();
        type_in(&mut doc, &text);
        fs.save("long.txt", &mut doc).unwrap();
        assert_eq!(ls(&fs, "."), [file("long.txt", 11_200)]);
        let reopened = fs.open("long.txt").unwrap();
        assert_eq!(reopened.text(), text);
        assert_eq!(reopened.text.capacity(), text.len());
        // Edits in the middle shift the rest of a long text.
        let mut doc = reopened;
        for _ in 0..100 {
            doc.edit(Key::Down).unwrap();
        }
        doc.edit(Key::Text(b'!')).unwrap();
        assert_eq!(doc.text()[line.len() * 100..][..2], *"!T");
        assert_eq!(doc.position(), (100, 1));
    }
    #[test]
    fn exhausted_memory_keeps_the_text() {
        let mut fs = RamFiles::default();
        let mut doc = fs.open("a").unwrap();
        let typed = {
            let _scarce = scarce::limit(200);
            (0..300u16)
                .take_while(|&i| doc.edit(key(b'a' + (i % 26) as u8)).is_ok())
                .count()
        };
        // Doubling stops at 128 bytes, then growth continues byte by byte.
        assert_eq!(typed, 200);
        let text: String = (0..200).map(|i| char::from(b'a' + i % 26)).collect();
        assert_eq!(doc.text(), text);
        {
            let _scarce = scarce::limit(200);
            assert_eq!(doc.edit(Key::Text(b'x')), Err(Refused::OutOfMemory));
            assert_eq!(doc.edit(Key::Enter), Err(Refused::OutOfMemory));
            assert_eq!((doc.text(), doc.position()), (&*text, (0, 200)));
            doc.edit(Key::Backspace).unwrap();
            doc.edit(Key::Text(b'z')).unwrap();
        }
        let text = [&text[..199], "z"].concat();
        assert_eq!(doc.text(), text);

        // A failed first save lists nothing and leaves the document unsaved.
        {
            let _scarce = scarce::limit(100);
            assert_eq!(
                fs.save("a", &mut doc),
                Err("Out of memory. Saved copy unchanged.")
            );
        }
        assert!(doc.dirty && ls(&fs, ".").is_empty());
        fs.save("a", &mut doc).unwrap();

        // A larger document cannot replace the saved copy without memory.
        type_in(&mut doc, "more");
        {
            let _scarce = scarce::limit(200);
            assert!(fs.save("a", &mut doc).is_err());
            assert!(doc.dirty);
            assert_eq!(fs.read("a"), Ok(&*text));
        }
        // Without room for a copy, a shorter text reuses the saved buffer.
        for _ in 0..104 {
            doc.edit(Key::Backspace).unwrap();
        }
        {
            let _scarce = scarce::limit(50);
            fs.save("a", &mut doc).unwrap();
            assert_eq!(fs.read("a"), Ok(&text[..100]));
            assert_eq!(
                fs.open("a").err(),
                Some("Out of memory. Cannot open the file.")
            );
        }
        assert_eq!(fs.open("a").unwrap().text(), &text[..100]);
    }
}
