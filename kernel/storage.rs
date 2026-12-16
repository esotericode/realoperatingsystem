//! The shell's files and where they are kept. Without a usable data disk
//! everything stays in RAM for one boot, as before. With a RealOS disk,
//! every change is written through, and flushed, before the shell reports
//! it as saved. A disk holding anything else is never written. Other
//! drives are read-only. `disk` lists their partitions.
use crate::{
    console::{Console, Ink},
    disk::{self, Controller, MAX_CONTROLLERS},
    hardware::Serial,
    memory::Memory,
};
use core::fmt::Write;
use realos::{
    files::{Document, RamFiles},
    gpt::{self, Sectors},
    pci::Function,
    store::{self, Found},
    units::Bytes,
};

/// Where a change was kept.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    Ram,
    Disk,
}

#[derive(Clone, Copy)]
enum State {
    Absent,
    Failed(&'static str),
    Found(Found),
}

/// A drive other than the data disk. RealOS only reads it.
#[allow(
    clippy::large_enum_variant,
    reason = "at most five slots, so a failed one wastes under 500 bytes"
)]
enum Drive {
    Ready(Controller),
    Failed(Function, &'static str),
}

pub struct Storage {
    pub files: RamFiles,
    disk: Option<Controller>,
    state: State,
    // A failed flush can leave the state of the disk uncertain.
    last_error: Option<&'static str>,
    drives: [Option<Drive>; MAX_CONTROLLERS],
    other: Option<Function>,
    others: usize,
}

impl Storage {
    /// Start each drive and read the data disk, the first that carries the
    /// launcher's serial. Errors leave the files in RAM.
    pub fn start(memory: &mut Memory) -> Self {
        let search = disk::search();
        let mut storage = Self {
            files: RamFiles::default(),
            disk: None,
            state: State::Absent,
            last_error: None,
            drives: [const { None }; MAX_CONTROLLERS],
            other: search.other,
            others: search.others,
        };
        for (slot, function) in search.allowed.into_iter().enumerate() {
            let Some(function) = function else { continue };
            let may_write = storage.disk.is_none();
            storage.drives[slot] = match Controller::start(memory, function, may_write) {
                Ok(disk) if disk.writable() => {
                    storage.mount(disk);
                    None
                }
                Ok(drive) => Some(Drive::Ready(drive)),
                Err(e) => {
                    let _ = writeln!(Serial, "[disk] NVMe at {} unavailable: {e}", function.at);
                    Some(Drive::Failed(function, e))
                }
            };
        }
        storage
    }

    fn mount(&mut self, mut disk: Controller) {
        self.state = if !disk.whole_blocks() {
            State::Failed("disk size is not a whole number of blocks")
        } else {
            match store::probe(&mut disk) {
                Ok(Found::Ready(volume)) => match store::load(&mut disk, &volume) {
                    Ok(files) => {
                        self.files = files;
                        State::Found(Found::Ready(volume))
                    }
                    Err(store::DAMAGED) => State::Found(Found::Damaged),
                    Err(e) => State::Failed(e),
                },
                Ok(found) => State::Found(found),
                Err(e) => State::Failed(e),
            }
        };
        let _ = writeln!(Serial, "[disk] {}", self.summary());
        self.disk = Some(disk);
    }

    fn controllers(&mut self) -> impl Iterator<Item = &mut Controller> {
        let drives = self.drives.iter_mut().flatten();
        let ready = drives.filter_map(|drive| match drive {
            Drive::Ready(c) => Some(c),
            Drive::Failed(..) => None,
        });
        self.disk.iter_mut().chain(ready)
    }

    fn summary(&self) -> &'static str {
        match self.state {
            State::Absent => "no data disk",
            State::Failed(_) => "data disk unavailable",
            State::Found(Found::Ready(_)) => "RealOS files loaded",
            State::Found(Found::Unformatted) => "empty, not formatted",
            State::Found(Found::Foreign) => "holds other data, left unchanged",
            State::Found(Found::Damaged) => "damaged, left unchanged",
            State::Found(Found::TooSmall) => "too small, left unchanged",
        }
    }

    /// Whether saves reach the disk.
    pub fn durable(&self) -> bool {
        matches!(self.state, State::Found(Found::Ready(_)))
    }
    /// Why the last disk write failed, if any.
    pub fn last_error(&self) -> Option<&'static str> {
        self.last_error
    }

    /// One line at boot when a data disk is attached, and one for each
    /// drive that failed to start.
    pub fn banner(&self, c: &mut Console) {
        for drive in self.drives.iter().flatten() {
            if let Drive::Failed(f, e) = drive {
                let rest = if self.durable() {
                    ""
                } else {
                    " Files stay in RAM."
                };
                c.styled(
                    Ink::Error,
                    format_args!("NVMe drive at {} unavailable: {e}.{rest}\n", f.at),
                );
            }
        }
        match self.state {
            State::Absent => {}
            State::Failed(e) => c.styled(
                Ink::Error,
                format_args!("Data disk unavailable: {e}. Files stay in RAM.\n"),
            ),
            State::Found(Found::Ready(_)) => {
                let n = self.files.file_count();
                let s = if n == 1 { "" } else { "s" };
                c.styled(
                    Ink::Dim,
                    format_args!("Data disk ready. {n} file{s} loaded. Saves go to the disk.\n"),
                );
            }
            State::Found(Found::Unformatted) => c.text(
                Ink::Dim,
                "Empty data disk found. Type format to keep files on it.\n",
            ),
            State::Found(found) => {
                let what = match found {
                    Found::Foreign => "holds other data",
                    Found::Damaged => "is damaged",
                    _ => "is smaller than 1 MiB",
                };
                c.styled(
                    Ink::Error,
                    format_args!(
                        "The data disk {what}. RealOS leaves it unchanged. Files stay in RAM.\n"
                    ),
                );
            }
        }
    }

    /// The disk command.
    pub fn report(&mut self, c: &mut Console) {
        match (&self.disk, self.state) {
            (None, _) => c.text(Ink::Plain, "No data disk. Files stay in RAM.\n"),
            (Some(d), state) => {
                let _ = writeln!(
                    c,
                    "Data disk    NVMe at {}    {}",
                    d.function.at,
                    d.identity.model()
                );
                capacity(c, d);
                match state {
                    State::Found(Found::Ready(v)) => {
                        let _ = writeln!(
                            c,
                            "Contents     RealOS files, save {}, {} KiB of {} MiB",
                            v.sequence(),
                            v.used().div_ceil(1024),
                            v.capacity() >> 20
                        );
                        if let Some(e) = self.last_error {
                            c.styled(
                                Ink::Error,
                                format_args!("Last write failed: {e}. Disk and RAM may differ.\n"),
                            );
                        }
                    }
                    State::Found(Found::Unformatted) => {
                        c.text(
                            Ink::Plain,
                            "Contents     Empty. Type format to keep files on it.\n",
                        );
                    }
                    _ => {
                        let _ = writeln!(c, "Contents     {}", self.summary());
                    }
                }
            }
        }
        for drive in self.drives.iter_mut().flatten() {
            match drive {
                Drive::Failed(f, e) => c.styled(
                    Ink::Error,
                    format_args!("Drive        NVMe at {}    unavailable: {e}\n", f.at),
                ),
                Drive::Ready(d) => {
                    let _ = writeln!(
                        c,
                        "Drive        NVMe at {}    {}    read-only",
                        d.function.at,
                        d.identity.model()
                    );
                    capacity(c, d);
                    partitions(c, d);
                }
            }
        }
        if let Some(f) = self.other {
            let more = match self.others {
                1 => "",
                _ => " and others",
            };
            c.styled(
                Ink::Dim,
                format_args!(
                    "NVMe {:04x}:{:04x} at {}{more} left alone. This build uses only QEMU's drives.\n",
                    f.vendor, f.device, f.at
                ),
            );
        }
    }

    /// Persist a directory change already made in RAM, or stage an editor
    /// save that can still be canceled if writing fails.
    pub fn commit(&mut self, edit: Option<(&str, &mut Document)>) -> Result<Kept, &'static str> {
        let (Some(disk), State::Found(Found::Ready(volume))) = (&mut self.disk, &mut self.state)
        else {
            if let Some((name, doc)) = edit {
                self.files.save(name, doc)?;
            }
            return Ok(Kept::Ram);
        };
        let mut write = |files: &RamFiles| {
            let result = store::save(disk, volume, files);
            self.last_error = result.err();
            if let Err(e) = result {
                let _ = writeln!(Serial, "[disk] save failed: {e}");
            }
            result
        };
        match edit {
            Some((name, doc)) => self.files.save_through(name, doc, write)?,
            None => write(&self.files)?,
        }
        Ok(Kept::Disk)
    }

    /// Whether format can run, or why not.
    pub fn can_format(&self) -> Result<(), &'static str> {
        match self.state {
            State::Found(Found::Unformatted) => Ok(()),
            State::Found(Found::Ready(_)) => Err("The data disk is already formatted."),
            State::Absent => Err("No data disk. Files stay in RAM."),
            _ => Err("RealOS formats only an empty data disk."),
        }
    }
    /// Format an empty disk and save the current files on it.
    pub fn format(&mut self) -> Result<(), &'static str> {
        self.can_format()?;
        let disk = self.disk.as_mut().ok_or("no data disk")?;
        let volume = store::format(disk, &self.files)?;
        self.state = State::Found(Found::Ready(volume));
        self.last_error = None;
        Ok(())
    }

    /// Stop the drives before a restart or power-off.
    pub fn park(&mut self) {
        self.controllers().for_each(Controller::park);
    }
    /// Start them again when the restart or power-off failed. A drive that
    /// does not restart reports why when it is next read.
    pub fn resume(&mut self) {
        let failed = self.disk.as_mut().and_then(|disk| disk.resume().err());
        let data = usize::from(self.disk.is_some());
        for c in self.controllers().skip(data) {
            if let Err(e) = c.resume() {
                let _ = writeln!(
                    Serial,
                    "[disk] NVMe at {} restart failed: {e}",
                    c.function.at
                );
            }
        }
        if let Some(e) = failed {
            let _ = writeln!(Serial, "[disk] restart failed: {e}");
            self.state = State::Failed(e);
        }
    }
}

fn capacity(c: &mut Console, d: &Controller) {
    let size = Sectors::sector_size(d);
    let _ = writeln!(
        c,
        "Capacity     {}    {size}-byte sectors",
        Bytes(d.namespace.sectors.saturating_mul(size as u64))
    );
}

/// List a read-only drive's GUID partition table.
fn partitions(c: &mut Console, d: &mut Controller) {
    let table = match gpt::read(d) {
        Ok(table) => table,
        Err(e @ (gpt::NONE | gpt::MBR)) => {
            let _ = writeln!(
                c,
                "Partitions   None. {}",
                if e == gpt::NONE {
                    "The drive has no partition table."
                } else {
                    "The drive uses an MBR, which RealOS does not read."
                }
            );
            return;
        }
        Err(e) => {
            c.styled(Ink::Error, format_args!("Partitions   Unreadable: {e}.\n"));
            return;
        }
    };
    let list = table.partitions();
    let _ = writeln!(
        c,
        "Partitions   GPT    {} of {} entries used",
        list.len(),
        table.slots
    );
    match (table.from_backup, table.damage) {
        (true, Some(e)) => c.styled(
            Ink::Error,
            format_args!("             Primary table: {e}. Listed from the backup.\n"),
        ),
        (false, Some(e)) => c.styled(
            Ink::Error,
            format_args!("             Backup table: {e}.\n"),
        ),
        _ => {}
    }
    if list.is_empty() {
        return;
    }
    c.text(
        Ink::Dim,
        "  #  Start      Size       Type                Name\n",
    );
    let size = Sectors::sector_size(d) as u64;
    for p in list {
        let start = Bytes(p.first.saturating_mul(size));
        let length = Bytes(p.sectors().saturating_mul(size));
        let _ = match p.kind.kind() {
            Some(kind) => write!(c, "{:>3}  {start:<10} {length:<10} {kind:<19} ", p.number),
            None => write!(c, "{:>3}  {start:<10} {length:<10} {} ", p.number, p.kind),
        };
        let _ = writeln!(c, "{}", p.name());
    }
}
