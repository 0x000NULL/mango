//! The boot HLE (no IPL, ever). It leaves the machine as the IPL would: the low-memory globals
//! (YAGCD 4.2.1), bi2.bin in memory, block address translation on, and then runs the disc's own
//! apploader through its three calls (YAGCD 13.3, 18.2.3): the entry point hands back Init, Main
//! and Close; Init gets a report callback; Main is called until it returns 0, each call asking for
//! a disc read we perform; Close returns the game's entry point.
//!
//! Every constant here is from YAGCD or the PEM, or is our own choice; CLEAN-ROOM lists each.

use crate::bus::Bus;
use crate::cpu::{Cpu, HID0_DCE, HID0_ICE, Halt, msr};
use crate::disc::{APPLOADER_ADDRESS, BI2_SIZE, Disc, DiscError};
use crate::dol::{DolError, DolHeader};
use std::fmt;

/// Returning here ends a call into guest code (our choice: inside the IPL's former load area,
/// YAGCD 4.2.4.1, which nothing occupies once the IPL is gone).
pub const RETURN_TRAP: u32 = 0x8130_0000;
/// The report callback the apploader's Init receives: a call here is printed to the boot log.
pub const REPORT_TRAP: u32 = 0x8130_0010;
/// Three words the apploader's entry point and Main write their results to.
const SCRATCH: u32 = 0x8130_0040;
/// Where bi2.bin goes (our choice; YAGCD 13.2 only says it goes to the address in 800000F4h).
pub const BI2_ADDRESS: u32 = 0x8130_0100;
/// The stack the apploader's calls run on, just below the trampolines.
const BOOT_STACK: u32 = 0x812F_FF00;
/// A call into the apploader that runs longer than this is hung.
const CALL_LIMIT: u64 = 200_000_000;
/// Main's passes: real apploaders use a dozen or so; a runaway one is stopped.
const MAIN_LIMIT: u32 = 100_000;

/// The low-memory globals (YAGCD 4.2.1), as physical addresses.
pub mod lowmem {
    pub const DISC_ID: u32 = 0x00;
    pub const BOOT_MAGIC: u32 = 0x20;
    pub const VERSION: u32 = 0x24;
    pub const MEMORY_SIZE: u32 = 0x28;
    pub const CONSOLE_TYPE: u32 = 0x2C;
    pub const ARENA_LO: u32 = 0x30;
    pub const ARENA_HI: u32 = 0x34;
    pub const FST_ADDRESS: u32 = 0x38;
    pub const FST_MAX_LENGTH: u32 = 0x3C;
    pub const TV_MODE: u32 = 0xCC;
    pub const SIMULATED_MEMORY_SIZE: u32 = 0xF0;
    pub const BI2_ADDRESS: u32 = 0xF4;
    pub const BUS_CLOCK: u32 = 0xF8;
    pub const CPU_CLOCK: u32 = 0xFC;
}

/// YAGCD 4.2.1.1.2: "normal boot".
pub const BOOT_MAGIC_NORMAL: u32 = 0x0D15_EA5E;
/// YAGCD 4.2.1.1.2: "The latest production board".
pub const CONSOLE_RETAIL: u32 = 3;
pub const MEMORY_SIZE: u32 = 0x0180_0000;
pub const BUS_CLOCK: u32 = 162_000_000;
pub const CPU_CLOCK: u32 = 486_000_000;

#[derive(Debug)]
pub enum BootError {
    Disc(DiscError),
    Dol(DolError),
    Halt(Halt),
    /// The apploader did not return within CALL_LIMIT cycles, or asked for too many reads.
    Hung(&'static str),
    BadRead {
        dst: u32,
        len: u32,
    },
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootError::Disc(e) => write!(f, "{e}"),
            BootError::Dol(e) => write!(f, "{e}"),
            BootError::Halt(h) => write!(f, "the CPU stopped during boot: {h:?}"),
            BootError::Hung(what) => write!(f, "the apploader hung ({what})"),
            BootError::BadRead { dst, len } => write!(f, "the apploader asked for a read to {dst:08x} ({len:x} bytes) outside RAM"),
        }
    }
}

impl std::error::Error for BootError {}

impl From<DiscError> for BootError {
    fn from(e: DiscError) -> Self {
        BootError::Disc(e)
    }
}

impl From<DolError> for BootError {
    fn from(e: DolError) -> Self {
        BootError::Dol(e)
    }
}

impl From<Halt> for BootError {
    fn from(h: Halt) -> Self {
        BootError::Halt(h)
    }
}

/// A cached or uncached logical RAM address (8xxxxxxx / Cxxxxxxx) as physical, as the IPL's BATs
/// map them.
fn physical(addr: u32) -> u32 {
    addr & 0x01FF_FFFF
}

/// The machine state the IPL leaves before it starts the apploader: BATs mapping 80000000h
/// (cached) and C0000000h (uncached) onto the first 256 MB, translation on, exceptions at 0,
/// FP available, both L1 caches on (PEM 7.4 for the BAT encodings; the choice of BATs and of
/// HID0 is ours).
pub fn ipl_cpu_state(cpu: &mut Cpu) {
    cpu.hid0 = HID0_ICE | HID0_DCE;
    cpu.ibat = [0x8000_1FFF, 0x0000_0002, 0, 0, 0, 0, 0, 0];
    cpu.dbat = [0x8000_1FFF, 0x0000_0002, 0xC000_1FFF, 0x0000_002A, 0, 0, 0, 0];
    cpu.msr = msr::FP | msr::ME | msr::IR | msr::DR | msr::RI;
}

/// The low-memory globals the IPL sets (YAGCD 4.2.1: the B entries, and the A entries an apploader
/// would set that we set for it). `disc_id` is boot.bin's first 20h bytes, or zeros for a DOL.
pub fn ipl_lowmem(bus: &mut Bus, disc_id: &[u8; 0x20], pal: bool) {
    bus.ram_slice_mut(lowmem::DISC_ID, 0x20).copy_from_slice(disc_id);
    bus.ram_write32(lowmem::BOOT_MAGIC, BOOT_MAGIC_NORMAL);
    bus.ram_write32(lowmem::VERSION, 1);
    bus.ram_write32(lowmem::MEMORY_SIZE, MEMORY_SIZE);
    bus.ram_write32(lowmem::CONSOLE_TYPE, CONSOLE_RETAIL);
    bus.ram_write32(lowmem::TV_MODE, pal as u32);
    bus.ram_write32(lowmem::SIMULATED_MEMORY_SIZE, MEMORY_SIZE);
    bus.ram_write32(lowmem::BUS_CLOCK, BUS_CLOCK);
    bus.ram_write32(lowmem::CPU_CLOCK, CPU_CLOCK);
    // The system call vector (YAGCD 4.2.2: 80000C00h). Retail apploaders flush a range with dcbf
    // and then `sc`, expecting the IPL's handler to finish the cache sync; what that handler
    // does is not public. Ours is `isync; rfi` (there is no instruction cache to sync). The
    // game's OS installs its own vectors later. Our choice: CLEAN-ROOM.
    bus.ram_write32(SC_VECTOR, 0x4C00_012C);
    bus.ram_write32(SC_VECTOR + 4, 0x4C00_0064);
}

/// The physical address of the system call vector.
const SC_VECTOR: u32 = 0xC00;

/// Call guest code at `func` with r3.. = `args`, until it returns to RETURN_TRAP. Calls to
/// REPORT_TRAP are printed into `log`. Returns r3.
fn call(cpu: &mut Cpu, bus: &mut Bus, log: &mut Vec<String>, func: u32, args: &[u32]) -> Result<u32, BootError> {
    for (i, &a) in args.iter().enumerate() {
        cpu.gpr[3 + i] = a;
    }
    cpu.gpr[1] = BOOT_STACK;
    cpu.gpr[13] = 0x8140_0000;
    cpu.lr = RETURN_TRAP;
    cpu.pc = func;
    let start = cpu.cycles;
    loop {
        match cpu.pc {
            RETURN_TRAP => return Ok(cpu.gpr[3]),
            REPORT_TRAP => {
                let line = format_report(cpu, bus);
                log.push(line.trim_end_matches('\n').to_owned());
                cpu.pc = cpu.lr;
            }
            _ => cpu.step(bus)?,
        }
        if cpu.cycles - start > CALL_LIMIT {
            return Err(BootError::Hung("a call did not return"));
        }
    }
}

fn read_cstr(bus: &Bus, addr: u32) -> String {
    let mut s = Vec::new();
    let mut pa = physical(addr);
    while (pa as usize) < bus.ram.len() && s.len() < 1024 {
        let b = bus.ram[pa as usize];
        if b == 0 {
            break;
        }
        s.push(b);
        pa += 1;
    }
    String::from_utf8_lossy(&s).into_owned()
}

/// A small printf for the report callback: %s %d %i %u %x %X %c %p %% with flags and widths.
fn format_report(cpu: &Cpu, bus: &Bus) -> String {
    let fmt = read_cstr(bus, cpu.gpr[3]);
    let mut out = String::new();
    let mut arg = 4;
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut spec = String::new();
        while let Some(&n) = chars.peek() {
            if n.is_ascii_digit() || n == '-' || n == '.' || n == 'l' || n == 'h' {
                spec.push(n);
                chars.next();
            } else {
                break;
            }
        }
        let Some(conv) = chars.next() else { break };
        let zero = spec.starts_with('0');
        let width: usize =
            spec.trim_start_matches(['0', '-']).split('.').next().unwrap_or("").trim_end_matches(['l', 'h']).parse().unwrap_or(0);
        let v = if arg <= 10 { cpu.gpr[arg] } else { 0 };
        let s = match conv {
            '%' => "%".to_owned(),
            's' => {
                arg += 1;
                read_cstr(bus, v)
            }
            'd' | 'i' => {
                arg += 1;
                (v as i32).to_string()
            }
            'u' => {
                arg += 1;
                v.to_string()
            }
            'x' | 'p' => {
                arg += 1;
                format!("{v:x}")
            }
            'X' => {
                arg += 1;
                format!("{v:X}")
            }
            'c' => {
                arg += 1;
                char::from(v as u8).to_string()
            }
            other => format!("%{spec}{other}"),
        };
        let pad = width.saturating_sub(s.len());
        if pad > 0 {
            out.push_str(&(if zero { "0" } else { " " }).repeat(pad));
        }
        out.push_str(&s);
    }
    out
}

/// What the boot did, for the harness's `--boot` output.
#[derive(Clone, Debug, Default)]
pub struct BootInfo {
    pub apploader_date: String,
    pub entry: u32,
    pub reads: Vec<(u32, u32, u64)>,
    pub log: Vec<String>,
}

/// Boot a disc: the IPL's state, then the disc's apploader, then into the game at its entry point.
pub fn boot_disc(cpu: &mut Cpu, bus: &mut Bus, disc: &mut Disc) -> Result<BootInfo, BootError> {
    let mut info = BootInfo::default();
    let mut id = [0u8; 0x20];
    id.copy_from_slice(&disc.header.raw[..0x20]);
    ipl_cpu_state(cpu);
    ipl_lowmem(bus, &id, disc.header.region() == b'P');
    let bi2 = disc.bi2()?;
    bus.ram_slice_mut(physical(BI2_ADDRESS), BI2_SIZE).copy_from_slice(&bi2);
    bus.ram_write32(lowmem::BI2_ADDRESS, BI2_ADDRESS);

    let app = disc.apploader()?;
    info.apploader_date = app.date.clone();
    bus.ram_slice_mut(physical(APPLOADER_ADDRESS), app.code.len()).copy_from_slice(&app.code);

    let log = &mut info.log;
    call(cpu, bus, log, app.entry, &[SCRATCH, SCRATCH + 4, SCRATCH + 8])?;
    let init = bus.ram_read32(physical(SCRATCH));
    let main = bus.ram_read32(physical(SCRATCH + 4));
    let close = bus.ram_read32(physical(SCRATCH + 8));
    call(cpu, bus, log, init, &[REPORT_TRAP])?;
    let mut passes = 0;
    loop {
        passes += 1;
        if passes > MAIN_LIMIT {
            return Err(BootError::Hung("Main never returned 0"));
        }
        let more = call(cpu, bus, log, main, &[SCRATCH, SCRATCH + 4, SCRATCH + 8])?;
        if more == 0 {
            break;
        }
        let dst = bus.ram_read32(physical(SCRATCH));
        let len = bus.ram_read32(physical(SCRATCH + 4));
        let off = bus.ram_read32(physical(SCRATCH + 8)) as u64;
        let pa = physical(dst) as usize;
        if pa + len as usize > bus.ram.len() {
            return Err(BootError::BadRead { dst, len });
        }
        disc.read(off, &mut bus.ram[pa..pa + len as usize])?;
        info.reads.push((dst, len, off));
    }
    let entry = call(cpu, bus, log, close, &[])?;
    info.entry = entry;
    enter(cpu, entry);
    Ok(info)
}

/// Boot a bare DOL (homebrew): the IPL's state with a blank disc ID, the sections loaded.
pub fn boot_dol(cpu: &mut Cpu, bus: &mut Bus, dol: &[u8]) -> Result<BootInfo, BootError> {
    let h = DolHeader::parse(dol)?;
    if h.file_end() as usize > dol.len() {
        return Err(DolError("a section runs past the end of the file").into());
    }
    ipl_cpu_state(cpu);
    ipl_lowmem(bus, &[0; 0x20], false);
    for s in &h.sections {
        let pa = physical(s.address) as usize;
        if pa + s.size as usize > bus.ram.len() {
            return Err(DolError("a section lies outside RAM").into());
        }
        bus.ram[pa..pa + s.size as usize].copy_from_slice(&dol[s.offset as usize..(s.offset + s.size) as usize]);
    }
    enter(cpu, h.entry);
    Ok(BootInfo { entry: h.entry, ..Default::default() })
}

fn enter(cpu: &mut Cpu, entry: u32) {
    cpu.gpr = [0; 32];
    cpu.lr = 0;
    cpu.ctr = 0;
    cpu.pc = entry;
}
