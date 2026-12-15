//! The shell's files and where they are kept. Without a usable data disk
//! everything stays in RAM for one boot, as before. With a RealOS disk,
//! every change is written through, and flushed, before the shell reports
//! it as saved. A disk holding anything else is never written.
use crate::{
    console::{Console, Ink},
    disk::{self, Controller},
    hardware::Serial,
    memory::Memory,
};
use core::fmt::Write;
use realos::{
    files::{Document, RamFiles},
    pci::Function,
    store::{self, Disk, Found},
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

pub struct Storage {
    pub files: RamFiles,
    disk: Option<Controller>,
    state: State,
    // A failed flush can leave the state of the disk uncertain.
    last_error: Option<&'static str>,
    other: Option<Function>,
    others: usize,
}

impl Storage {
    /// Find and read the data disk. Errors leave the files in RAM.
    pub fn start(memory: &mut Memory) -> Self {
        let search = disk::search();
        let mut storage = Self {
            files: RamFiles::default(),
            disk: None,
            state: State::Absent,
            last_error: None,
            other: search.other,
            others: search.others,
        };
        let Some(function) = search.allowed else {
            return storage;
        };
        let mut disk = match Controller::start(memory, function) {
            Ok(disk) => disk,
            Err(e) => {
                storage.state = State::Failed(e);
                let _ = writeln!(Serial, "[disk] unavailable: {e}");
                return storage;
            }
        };
        storage.state = match store::probe(&mut disk) {
            Ok(Found::Ready(volume)) => match store::load(&mut disk, &volume) {
                Ok(files) => {
                    storage.files = files;
                    State::Found(Found::Ready(volume))
                }
                Err(store::DAMAGED) => State::Found(Found::Damaged),
                Err(e) => State::Failed(e),
            },
            Ok(found) => State::Found(found),
            Err(e) => State::Failed(e),
        };
        let _ = writeln!(Serial, "[disk] {}", storage.summary());
        storage.disk = Some(disk);
        storage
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

    /// One line at boot when a data disk is attached.
    pub fn banner(&self, c: &mut Console) {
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
    pub fn report(&self, c: &mut Console) {
        match (&self.disk, self.state) {
            (None, State::Absent) => c.text(Ink::Plain, "No data disk. Files stay in RAM.\n"),
            (None, State::Failed(e)) => {
                c.styled(Ink::Error, format_args!("Data disk unavailable: {e}.\n"));
            }
            (Some(d), state) => {
                let _ = writeln!(
                    c,
                    "Data disk    NVMe at {}    {}",
                    d.function.at,
                    d.identity.model()
                );
                let _ = writeln!(
                    c,
                    "Capacity     {} MiB    {}-byte sectors",
                    d.blocks() / ((1 << 20) / store::BLOCK as u64),
                    d.namespace.sector_size
                );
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
            _ => {}
        }
        if let Some(f) = self.other {
            let more = match self.others {
                1 => "",
                _ => " and others",
            };
            c.styled(
                Ink::Dim,
                format_args!(
                    "NVMe {:04x}:{:04x} at {}{more} left alone. This build uses only QEMU's disk.\n",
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

    /// Stop the disk before a restart or power-off.
    pub fn park(&mut self) {
        if let Some(disk) = &mut self.disk {
            disk.park();
        }
    }
    /// Start it again when the restart or power-off failed.
    pub fn resume(&mut self) {
        if let Some(disk) = &mut self.disk
            && let Err(e) = disk.resume()
        {
            let _ = writeln!(Serial, "[disk] restart failed: {e}");
            self.state = State::Failed(e);
        }
    }
}
