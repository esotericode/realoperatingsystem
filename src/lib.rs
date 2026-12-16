#![no_std]

//! Shared, hardware-independent parts of the RealOS shell.
extern crate alloc;

pub mod acpi;
mod aml;
pub mod clock;
pub mod cpu;
mod editor;
pub mod files;
pub mod frames;
pub mod gpt;
pub mod heap;
pub mod i8042;
mod keyboard;
pub mod lock;
pub mod mailbox;
pub mod nvme;
pub mod paging;
pub mod path;
pub mod pci;
pub mod power;
pub mod rtc;
#[cfg(test)]
mod scarce;
pub mod sched;
pub mod selftest;
pub mod stop;
pub mod store;
pub mod timer;
pub mod units;
pub mod wait;

pub use editor::{Editor, LIMIT as LINE_LIMIT, Line};
pub use keyboard::{Key, Keyboard};
