//! Mango's own test programs print into a mailbox in low memory, a convention of ours (not
//! hardware): at physical 1800h, in the range YAGCD 4.2.2 lists as unused by the OS:
//!
//! | offset | size | |
//! |---|---|---|
//! | 1800h | 4 | magic `MTTY` |
//! | 1804h | 4 | bytes of text written |
//! | 1808h | 4 | heartbeat: the program's main loop counts its frames here |
//! | 180Ch | 4 | status: 0 running, 1 passed, 2 failed |
//! | 1810h | 17F0h | the text |
//!
//! On a console it costs nothing and shows nothing; the harness reads it after each frame.

use crate::bus::Bus;

pub const BASE: u32 = 0x1800;
pub const MAGIC: u32 = 0x4D54_5459;
pub const TEXT: u32 = 0x1810;
pub const TEXT_MAX: u32 = 0x3000 - TEXT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Passed,
    Failed,
    Other(u32),
}

fn present(bus: &Bus) -> bool {
    bus.ram_read32(BASE) == MAGIC
}

pub fn read(bus: &Bus) -> String {
    if !present(bus) {
        return String::new();
    }
    let len = bus.ram_read32(BASE + 4).min(TEXT_MAX);
    String::from_utf8_lossy(bus.ram_slice(TEXT, len as usize)).into_owned()
}

/// The main loop's frame counter, if the program has a mailbox.
pub fn heartbeat(bus: &Bus) -> Option<u32> {
    present(bus).then(|| bus.ram_read32(BASE + 8))
}

pub fn status(bus: &Bus) -> Option<Status> {
    present(bus).then(|| match bus.ram_read32(BASE + 12) {
        0 => Status::Running,
        1 => Status::Passed,
        2 => Status::Failed,
        n => Status::Other(n),
    })
}
