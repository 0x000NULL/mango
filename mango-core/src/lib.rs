//! Mango's GameCube core: the Gekko, the memory map, the VI and PI, disc images, and the boot HLE.
//! No dependencies and no GPU: the renderers (mango-sw, mango-gpu) sit beside it.

pub mod ai;
pub mod audio;
pub mod boot;
pub mod bus;
pub mod card;
pub mod cpu;
pub mod di;
pub mod disc;
pub mod dol;
pub mod dsp;
pub mod exi;
pub mod font;
pub mod gx;
pub mod icache;
#[cfg(test)]
mod icache_tests;
pub mod pi;
pub mod si;
pub mod state;
pub mod stream;
pub mod tty;
pub mod vi;

use boot::{BootError, BootInfo};
use bus::Bus;
use cpu::{Cpu, Halt};
use disc::Disc;

/// The CPU engine (M6, docs/M6-DESIGN.md). Every engine runs the same machine: the same
/// instructions, interrupts, cycles and RAM, so states and goldens do not depend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// `Cpu::step` for every instruction: the reference.
    Interp,
    /// `Cpu::run_fast`: polling only where something can happen, idle loops skipped.
    Fast,
    /// `run_fast` with the JIT's compiled blocks (`Gamecube::jit`, installed by mango-jit; plain
    /// `Fast` where none is installed).
    Jit,
}

impl Engine {
    /// `MANGO_ENGINE=interp|fast` (the reference when unset).
    pub fn from_env() -> Engine {
        match std::env::var("MANGO_ENGINE").as_deref() {
            Ok("fast") => Engine::Fast,
            Ok("jit") => Engine::Jit,
            _ => Engine::Interp,
        }
    }
}

/// The console.
pub struct Gamecube {
    pub cpu: Cpu,
    pub bus: Bus,
    pub boot: BootInfo,
    /// Fields run since boot.
    pub fields: u64,
    pub engine: Engine,
    /// run_fast's caches and switches (not state).
    pub fast: cpu::Fast,
    /// The compiled-code engine (mango-jit's, where the platform has one; not state).
    pub jit: Option<Box<dyn cpu::Compiled>>,
}

impl Gamecube {
    /// Power on with a disc and boot it through its apploader.
    pub fn with_disc(mut disc: Disc) -> Result<Self, BootError> {
        let mut cpu = Cpu::new();
        let mut bus = Bus::new();
        let boot = boot::boot_disc(&mut cpu, &mut bus, &mut disc)?;
        // The disc stays in the drive, for the game's own reads.
        bus.di.disc = Some(disc);
        Ok(Gamecube::new(cpu, bus, boot))
    }

    /// Power on and start a bare DOL (homebrew), with no disc in the drive.
    pub fn with_dol(dol: &[u8]) -> Result<Self, BootError> {
        let mut cpu = Cpu::new();
        let mut bus = Bus::new();
        let boot = boot::boot_dol(&mut cpu, &mut bus, dol)?;
        Ok(Gamecube::new(cpu, bus, boot))
    }

    fn new(cpu: Cpu, bus: Bus, boot: BootInfo) -> Self {
        let mut fast = cpu::Fast::default();
        fast.idle_log = std::env::var("MANGO_IDLE_LOG").is_ok_and(|v| v == "1");
        Gamecube { cpu, bus, boot, fields: 0, engine: Engine::from_env(), fast, jit: None }
    }

    /// Run to the start of the next video field (the VI's frame line 0 or the second field's first
    /// line), a line at a time so the VI's display interrupts land on their lines.
    pub fn run_frame(&mut self) -> Result<(), Halt> {
        loop {
            let cpl = self.bus.vi.cycles_per_line();
            let next = (self.cpu.cycles / cpl + 1) * cpl;
            match self.engine {
                Engine::Interp => self.cpu.run(&mut self.bus, next)?,
                Engine::Fast => self.cpu.run_fast(&mut self.bus, next, &mut self.fast)?,
                Engine::Jit => self.cpu.run_compiled(&mut self.bus, next, &mut self.fast, self.jit.as_deref_mut())?,
            }
            let line = self.bus.vi.frame_line(next);
            self.bus.vi.start_line(line);
            if line == 0 || line == self.bus.vi.field_lines(false) {
                self.fields += 1;
                self.bus.end_field();
                self.bus.si.vblank();
                return Ok(());
            }
        }
    }

    /// The sound made since the last call, 48 kHz stereo frames (`audio::RATE`), appended to
    /// `out`: as long as the emulated time since then.
    pub fn drain_audio(&mut self, out: &mut Vec<[i16; 2]>) {
        self.bus.audio_pump();
        out.append(&mut self.bus.audio.frames);
    }

    /// The picture on screen as RGBA: (width, height, pixels), scanned out of RAM.
    pub fn frame(&self) -> (u32, u32, Vec<u8>) {
        self.bus.vi.scan_out(&self.bus.ram)
    }

    /// The picture on screen from the renderer when it holds the XFB (the GPU; it lands what it
    /// reads of RAM), else as `frame`.
    pub fn renderer_frame(&mut self) -> (u32, u32, Vec<u8>) {
        let layout = self.bus.vi.layout();
        if let Some(f) = self.bus.renderer_frame(&layout) {
            return f;
        }
        if self.bus.gx.copies_pending.any() && layout.height > 0 {
            // The VI scans these lines of RAM (both fields' first and last lines bound them).
            let ends = [0, 1, layout.height.saturating_sub(2), layout.height - 1].map(|y| layout.line_address(y.min(layout.height - 1)));
            let (lo, hi) = (ends.iter().copied().min().unwrap(), ends.iter().copied().max().unwrap() + layout.width * 2);
            self.bus.land(lo, hi - lo);
        }
        self.frame()
    }

    /// The game a state belongs to: the disc's six-byte ID, or zeros with no disc (a DOL).
    pub fn game_id(&self) -> [u8; 6] {
        match &self.bus.di.disc {
            Some(d) => {
                let h = &d.header;
                [h.game_code[0], h.game_code[1], h.game_code[2], h.game_code[3], h.maker_code[0], h.maker_code[1]]
            }
            None => [0; 6],
        }
    }

    /// The machine as a save state (`state`). Pending GPU copies land first, so RAM is whole. An
    /// error (`StateError::Renderer`) when the renderer cannot read its part back.
    pub fn save_state(&mut self) -> Result<Vec<u8>, state::StateError> {
        use state::{Field, Writer};
        self.bus.land_all();
        let mut w = Writer::new();
        w.bytes(state::MAGIC);
        state::VERSION.put(&mut w);
        self.game_id().put(&mut w);
        w.section(b"CPU ", |w| self.cpu.put(w));
        w.section(b"ICAC", |w| self.bus.icache_put(w));
        self.bus.save_state(&mut w);
        w.section(b"MISC", |w| self.fields.put(w));
        let renderer = self.bus.gx.renderer.save_state().map_err(state::StateError::Renderer)?;
        w.section(b"RNDR", |w| w.bytes(&renderer));
        Ok(w.buf)
    }

    /// Before the app goes to the background (CORE-ABI v1.7 rule (j)): pending copies land and
    /// the renderer keeps in CPU memory what a save needs, so that until the next field runs,
    /// `save_state` and `load_state` never touch a GPU. An error when the GPU could not be read
    /// (a save would fail too); it is never a device loss.
    pub fn suspend(&mut self) -> Result<(), state::StateError> {
        self.bus.land_all();
        self.bus.gx.renderer.suspend().map_err(state::StateError::Renderer)
    }

    /// Load a save state. One for another version or game, or that does not parse whole, is
    /// refused and the machine left as it was.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), state::StateError> {
        let backup = self.save_state()?;
        match self.load_unchecked(data) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.load_unchecked(&backup).expect("the machine's own state loads");
                Err(e)
            }
        }
    }

    fn load_unchecked(&mut self, data: &[u8]) -> Result<(), state::StateError> {
        use state::{Field, Reader, StateError};
        let mut r = Reader::new(data);
        if r.take(8).map_err(|_| StateError::NotAState)? != state::MAGIC {
            return Err(StateError::NotAState);
        }
        let mut version = 0u32;
        version.get(&mut r)?;
        if version != state::VERSION {
            return Err(StateError::Version(version));
        }
        let mut id = [0u8; 6];
        id.get(&mut r)?;
        if id != self.game_id() {
            return Err(StateError::OtherGame(id));
        }
        r.section(b"CPU ", |r| self.cpu.get(r))?;
        let mut icache = None;
        r.section(b"ICAC", |r| {
            icache = Some(bus::Bus::icache_get(r)?);
            Ok(())
        })?;
        self.bus.load_state(&mut r)?;
        r.section(b"MISC", |r| self.fields.get(r))?;
        let (renderer, ram) = (&mut self.bus.gx.renderer, &self.bus.ram);
        r.section(b"RNDR", |r| {
            let n = r.remaining();
            renderer.load_state(r.take(n)?, ram).map_err(|_| StateError::Section(*b"RNDR"))
        })?;
        if !r.done() {
            return Err(StateError::Short);
        }
        // The cache's lines are rebuilt from the RAM just loaded, plus its shadows.
        let (icache, shadows) = icache.expect("read above");
        self.bus.icache_apply(icache, &shadows);
        self.bus.after_load();
        self.fast.clear();
        self.cpu.clear_fetch_line();
        if let Some(j) = &mut self.jit {
            j.flush(&mut self.bus);
        }
        Ok(())
    }

    /// The text our own test programs print (see `tty`).
    pub fn tty(&self) -> String {
        tty::read(&self.bus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state load empties the CPU's fetch-line cache: the loaded IBATs and MSR may translate the
    /// line differently.
    #[test]
    fn loading_a_state_empties_the_fetch_line() {
        let mut gc = Gamecube::new(Cpu::new(), Bus::new(), BootInfo::default());
        boot::ipl_cpu_state(&mut gc.cpu);
        gc.bus.ram_write32(0x3100, 0x3860_0001); // li r3,1
        gc.cpu.pc = 0x8000_3100;
        let state = gc.save_state().unwrap();
        gc.cpu.step(&mut gc.bus).unwrap();
        assert!(!gc.cpu.fetch_line_is_empty());
        gc.load_state(&state).unwrap();
        assert!(gc.cpu.fetch_line_is_empty());
    }
}
