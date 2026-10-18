//! Mango's GameCube core: the Gekko, the memory map, the VI and PI, disc images, and the boot HLE.
//! No dependencies and no GPU: the renderers (mango-sw, mango-gpu) sit beside it.

pub mod ai;
pub mod boot;
pub mod bus;
pub mod cpu;
pub mod di;
pub mod disc;
pub mod dol;
pub mod dsp;
pub mod exi;
pub mod gx;
pub mod pi;
pub mod si;
pub mod tty;
pub mod vi;

use boot::{BootError, BootInfo};
use bus::Bus;
use cpu::{Cpu, Halt};
use disc::Disc;

/// The console.
pub struct Gamecube {
    pub cpu: Cpu,
    pub bus: Bus,
    pub boot: BootInfo,
    /// Fields run since boot.
    pub fields: u64,
}

impl Gamecube {
    /// Power on with a disc and boot it through its apploader.
    pub fn with_disc(mut disc: Disc) -> Result<Self, BootError> {
        let mut cpu = Cpu::new();
        let mut bus = Bus::new();
        let boot = boot::boot_disc(&mut cpu, &mut bus, &mut disc)?;
        // The disc stays in the drive, for the game's own reads.
        bus.di.disc = Some(disc);
        Ok(Gamecube { cpu, bus, boot, fields: 0 })
    }

    /// Power on and start a bare DOL (homebrew), with no disc in the drive.
    pub fn with_dol(dol: &[u8]) -> Result<Self, BootError> {
        let mut cpu = Cpu::new();
        let mut bus = Bus::new();
        let boot = boot::boot_dol(&mut cpu, &mut bus, dol)?;
        Ok(Gamecube { cpu, bus, boot, fields: 0 })
    }

    /// Run to the start of the next video field (the VI's frame line 0 or the second field's first
    /// line), a line at a time so the VI's display interrupts land on their lines.
    pub fn run_frame(&mut self) -> Result<(), Halt> {
        loop {
            let cpl = self.bus.vi.cycles_per_line();
            let next = (self.cpu.cycles / cpl + 1) * cpl;
            self.cpu.run(&mut self.bus, next)?;
            let line = self.bus.vi.frame_line(next);
            self.bus.vi.start_line(line);
            if line == 0 || line == self.bus.vi.field_lines(false) {
                self.fields += 1;
                self.bus.gx.end_field(&mut self.bus.ram);
                self.bus.si.vblank();
                return Ok(());
            }
        }
    }

    /// The picture on screen as RGBA: (width, height, pixels), scanned out of RAM.
    pub fn frame(&self) -> (u32, u32, Vec<u8>) {
        self.bus.vi.scan_out(&self.bus.ram)
    }

    /// The picture on screen from the renderer when it holds the XFB (the GPU), else as `frame`.
    pub fn renderer_frame(&mut self) -> (u32, u32, Vec<u8>) {
        let layout = self.bus.vi.layout();
        if self.bus.gx.copies_pending.any() && layout.height > 0 {
            // The VI scans these lines of RAM (both fields' first and last lines bound them).
            let ends = [0, 1, layout.height.saturating_sub(2), layout.height - 1].map(|y| layout.line_address(y.min(layout.height - 1)));
            let (lo, hi) = (ends.iter().copied().min().unwrap(), ends.iter().copied().max().unwrap() + layout.width * 2);
            self.bus.gx.land(&mut self.bus.ram, lo, hi - lo);
        }
        match self.bus.gx.renderer.frame(&layout, &self.bus.ram) {
            Some(f) => f,
            None => self.frame(),
        }
    }

    /// The text our own test programs print (see `tty`).
    pub fn tty(&self) -> String {
        tty::read(&self.bus)
    }
}
