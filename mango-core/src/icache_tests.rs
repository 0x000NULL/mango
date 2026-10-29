//! The instruction cache with the machine around it (docs/M6-ICACHE.md): every path that writes
//! RAM leaves a cached line's code as it was until `icbi`; a fill reads RAM after a pending GPU
//! copy lands; a save state keeps stale lines; states of earlier versions are refused.
//!
//! The RAM-writing paths were found by searching mango-core for every write into `Bus::ram`:
//! `&mut self.ram`, `ram: &mut [u8]` parameters, `ram_write*`, `ram_slice_mut`, `bus.ram[..]`
//! and the sized `write*`. Each has a test here, through the bus as the machine drives it.

use crate::Gamecube;
use crate::boot::{self, BootInfo};
use crate::bus::Bus;
use crate::cpu::Cpu;
use crate::icache::{HID0_ICE, HID0_ICFI, HID0_ILOCK};
use crate::state::{self, StateError};

/// li r3,n and blr (the PEM's encodings: addi rD,0,SIMM; bclr 20,0).
const fn li_r3(n: u32) -> u32 {
    0x3860_0000 | n
}
const BLR: u32 = 0x4E80_0020;
/// The line under test (physical), away from low memory and the code the tests run.
const LINE: u32 = 0x0004_0000;

fn machine() -> Gamecube {
    let mut gc = Gamecube::new(Cpu::new(), Bus::new(), BootInfo::default());
    boot::ipl_cpu_state(&mut gc.cpu);
    gc
}

fn fetch(gc: &mut Gamecube, pa: u32) -> u32 {
    gc.bus.ifetch(pa, HID0_ICE)
}

/// `LINE` holds li r3,1 and is cached; `write` changes RAM there by one path; the fetch still
/// gives li r3,1 until icbi, then RAM's word.
fn stays_stale(path: &str, write: impl FnOnce(&mut Gamecube)) {
    let mut gc = machine();
    gc.bus.ram_write32(LINE, li_r3(1));
    gc.bus.ram_write32(LINE + 4, BLR);
    assert_eq!(fetch(&mut gc, LINE), li_r3(1));
    write(&mut gc);
    let now = gc.bus.ram_read32(LINE);
    assert_ne!(now, li_r3(1), "{path}: the write did not reach RAM");
    assert_eq!(fetch(&mut gc, LINE), li_r3(1), "{path}: the cached line changed");
    gc.bus.icbi(LINE);
    assert_eq!(fetch(&mut gc, LINE), now, "{path}: icbi did not refetch");
}

#[test]
fn cpu_stores_of_every_size_leave_the_cached_line() {
    stays_stale("write8", |gc| gc.bus.write8(LINE + 3, 2));
    stays_stale("write16", |gc| gc.bus.write16(LINE + 2, 2));
    stays_stale("write32", |gc| gc.bus.write32(LINE, li_r3(2)));
    stays_stale("write64", |gc| gc.bus.write64(LINE, (li_r3(2) as u64) << 32));
    // stw through the interpreter, translated (the IPL's BATs map 80000000h to 0).
    stays_stale("stw", |gc| {
        gc.cpu.gpr[3] = 0x8000_0000 | LINE;
        gc.cpu.gpr[4] = li_r3(2);
        gc.cpu.execute_one(&mut gc.bus, 0x9083_0000).unwrap(); // stw r4,0(r3)
    });
}

#[test]
fn dcbz_and_the_locked_cache_dma_leave_the_cached_line() {
    stays_stale("dcbz", |gc| {
        gc.cpu.gpr[3] = 0x8000_0000 | LINE;
        gc.cpu.execute_one(&mut gc.bus, 0x7C00_1FEC).unwrap(); // dcbz 0,r3
    });
    stays_stale("locked cache to memory", |gc| {
        gc.bus.locked[..4].copy_from_slice(&li_r3(2).to_be_bytes());
        assert!(gc.bus.locked_dma_line(LINE, crate::bus::LOCKED_BASE, false));
    });
}

#[test]
fn the_loaders_writes_leave_the_cached_line() {
    stays_stale("ram_write32", |gc| gc.bus.ram_write32(LINE, li_r3(2)));
    stays_stale("ram_slice_mut", |gc| gc.bus.ram_slice_mut(LINE, 4).copy_from_slice(&li_r3(2).to_be_bytes()));
    // The boot copies a DOL's sections and reads the apploader straight into `Bus::ram`.
    stays_stale("Bus::ram", |gc| gc.bus.ram[LINE as usize..LINE as usize + 4].copy_from_slice(&li_r3(2).to_be_bytes()));
}

/// ARAM to RAM by the AR registers (YAGCD 5.6.2.2), as `tests/roms/icache` case 5 does.
#[test]
fn aram_dma_leaves_the_cached_line() {
    stays_stale("ARAM DMA", |gc| {
        gc.bus.dsp.aram[0x10_0000..0x10_0004].copy_from_slice(&li_r3(2).to_be_bytes());
        let d = crate::dsp::DSP_BASE;
        for (off, v) in [(0x20, LINE >> 16), (0x22, LINE & 0xFFFF), (0x24, 0x10), (0x26, 0), (0x28, 0x8000), (0x2A, 0x20)] {
            gc.bus.write16(d + off, v as u16);
        }
    });
}

/// EXI DMA into RAM: SRAM read on channel 0, device 1 (YAGCD 5.9, 10.5).
#[test]
fn exi_dma_leaves_the_cached_line() {
    stays_stale("EXI DMA", |gc| {
        let e = crate::exi::EXI_BASE;
        let (cs1, tstart, dma) = (2 << 7, 1, 2);
        gc.bus.write32(e, cs1);
        gc.bus.write32(e + 0x10, 0x2000_0100);
        gc.bus.write32(e + 0x0C, (3 << 4) | (1 << 2) | tstart);
        gc.bus.write32(e + 0x04, LINE);
        gc.bus.write32(e + 0x08, 64);
        gc.bus.write32(e + 0x0C, dma | tstart);
    });
}

/// DI DMA from the disc into RAM, completed by the bus's tick at its deadline.
#[test]
fn di_dma_leaves_the_cached_line() {
    use crate::disc::MemSource;
    use crate::disc::build::{DiscSpec, build_gcm};
    stays_stale("DI DMA", |gc| {
        let code = [0u8; 32];
        let dol = vec![0u8; 0x100];
        let spec = DiscSpec {
            id: *b"MNGE01",
            name: "icache test",
            apploader_date: "2026/10/29",
            apploader_code: &code,
            apploader_entry: 0x8120_0000,
            dol: &dol,
            files: &[],
        };
        let disc = crate::disc::Disc::open(Box::new(MemSource(build_gcm(&spec)))).unwrap();
        gc.bus.di = crate::di::Di::new(Some(disc));
        let d = crate::di::DI_BASE;
        for (off, v) in [(0x08, 0xA800_0000), (0x0C, 0), (0x10, 0x20), (0x14, LINE), (0x18, 0x20), (0x1C, 3)] {
            gc.bus.write32(d + off, v);
        }
        gc.bus.now = gc.bus.di.next_event();
        gc.bus.tick();
    });
}

/// The DSP's HLE microcodes write RAM too (AX's parameter blocks, Zelda's output planes); their
/// tests in `dsp::ax` and `dsp::zelda` run them over a bus's RAM: `setup` there, the line at
/// `line` cached, then `run` writes it.
pub(crate) fn hle_stays_stale(path: &str, line: u32, setup: impl FnOnce(&mut Bus), run: impl FnOnce(&mut Bus)) {
    let line = line & !31;
    let words = |bus: &mut Bus, cached: bool| -> Vec<u32> {
        (0..8).map(|k| if cached { bus.ifetch(line + 4 * k, HID0_ICE) } else { bus.ram_read32(line + 4 * k) }).collect()
    };
    let mut bus = Bus::new();
    setup(&mut bus);
    let old = words(&mut bus, true);
    run(&mut bus);
    let now = words(&mut bus, false);
    assert_ne!(now, old, "{path}: the HLE did not write the line");
    assert_eq!(words(&mut bus, true), old, "{path}: the cached line changed");
    bus.icbi(line);
    assert_eq!(words(&mut bus, true), now, "{path}: icbi did not refetch");
}

/// GPU copies: a fake renderer that keeps an EFB copy pending over `LINE` until it lands.
struct PendingCopy {
    pending: Vec<(u32, u32)>,
    word: u32,
}

impl crate::gx::Renderer for PendingCopy {
    fn efb_copy(&mut self, state: &crate::gx::GxState, _ram: &mut [u8]) {
        let dest = ((state.bp[0x4B] & 0x00FF_FFFF) << 5) & 0x01FF_FFFF;
        self.pending.push((dest, 32));
    }
    fn pending(&self) -> Vec<(u32, u32)> {
        self.pending.clone()
    }
    fn land(&mut self, ram: &mut [u8], from: u32, len: u32) {
        let word = self.word;
        self.pending.retain(|&(a, n)| {
            let hit = a < from + len && from < a + n;
            if hit {
                for k in (0..n as usize).step_by(4) {
                    ram[a as usize + k..a as usize + k + 4].copy_from_slice(&word.to_be_bytes());
                }
            }
            !hit
        });
    }
}

/// An EFB copy to `LINE` through the GX FIFO (BP 4Bh the destination, 52h the copy), left pending.
fn copy_to_line(gc: &mut Gamecube, word: u32) {
    gc.bus.gx.renderer = Box::new(PendingCopy { pending: Vec::new(), word });
    // A 64-byte FIFO at 1000h, the CP linked and reading (as `bus::tests` sets one up).
    let (base, end) = (0x1000u32, 0x103Cu32);
    let pi = crate::bus::PI_BASE;
    gc.bus.write32(pi + 0x0C, base);
    gc.bus.write32(pi + 0x10, end);
    gc.bus.write32(pi + 0x14, base);
    for (off, v) in [(0x20, base), (0x24, end), (0x34, base), (0x38, base)] {
        gc.bus.write16(0x0C00_0000 + off, v as u16);
        gc.bus.write16(0x0C00_0000 + off + 2, (v >> 16) as u16);
    }
    gc.bus.write16(0x0C00_0002, 0x11);
    let fifo = crate::bus::GX_FIFO;
    for (reg, v) in [(0x4Bu32, LINE >> 5), (0x52, 0)] {
        gc.bus.write8(fifo, 0x61);
        gc.bus.write32(fifo, reg << 24 | v);
    }
    assert!(gc.bus.copies_pending(), "the copy is pending");
}

#[test]
fn an_efb_copy_landing_leaves_the_cached_line() {
    stays_stale("EFB copy", |gc| {
        copy_to_line(gc, li_r3(2));
        gc.bus.land_all();
    });
}

/// A miss reads RAM after landing what a GPU copy has pending there: the fill sees the copy.
#[test]
fn a_fill_lands_a_pending_copy_first() {
    let mut gc = machine();
    gc.bus.ram_write32(LINE, li_r3(1));
    copy_to_line(&mut gc, li_r3(2));
    assert_eq!(gc.bus.ram_read32(LINE), li_r3(1), "not landed yet");
    assert_eq!(fetch(&mut gc, LINE), li_r3(2), "the fill landed the copy first");
    assert!(!gc.bus.copies_pending());
}

/// A locked cache still serves its hits (3.4.1.6): the cached line keeps its old code; a miss
/// reads memory and fills nothing.
#[test]
fn a_locked_cache_serves_hits_and_fills_nothing() {
    let mut gc = machine();
    gc.bus.ram_write32(LINE, li_r3(1));
    let other = LINE + 0x1000;
    gc.bus.ram_write32(other, li_r3(5));
    assert_eq!(fetch(&mut gc, LINE), li_r3(1));
    gc.bus.ram_write32(LINE, li_r3(2));
    let locked = HID0_ICE | HID0_ILOCK;
    gc.bus.hid0_written(locked);
    assert_eq!(gc.bus.ifetch(LINE, locked), li_r3(1), "a hit in the locked cache");
    assert_eq!(gc.bus.ifetch(other, locked), li_r3(5), "a miss reads memory");
    assert!(gc.bus.icache.lookup(other >> 5).is_none(), "and fills nothing");
    gc.bus.ram_write32(other, li_r3(6));
    assert_eq!(gc.bus.ifetch(other, locked), li_r3(6));
    gc.bus.hid0_written(HID0_ICE);
    assert_eq!(fetch(&mut gc, LINE), li_r3(1), "unlocked, the line is still cached");
}

/// ICE off fetches from memory and leaves the cache as it is; ICFI needs ICE (3.4.1.4-5).
#[test]
fn ice_off_reads_memory_and_icfi_needs_ice() {
    let mut gc = machine();
    gc.bus.ram_write32(LINE, li_r3(1));
    assert_eq!(fetch(&mut gc, LINE), li_r3(1));
    gc.bus.ram_write32(LINE, li_r3(2));
    assert_eq!(gc.bus.ifetch(LINE, 0), li_r3(2), "ICE off: memory");
    gc.bus.hid0_written(HID0_ICFI);
    assert_eq!(fetch(&mut gc, LINE), li_r3(1), "ICFI without ICE does nothing");
    gc.bus.hid0_written(HID0_ICE | HID0_ICFI);
    assert_eq!(fetch(&mut gc, LINE), li_r3(2), "ICFI with ICE");
}

/// A cache-inhibited IBAT (WIMG I) fetches from memory; real mode is cacheable (PEM 5.2).
#[test]
fn a_cache_inhibited_block_fetches_from_memory() {
    let mut gc = machine();
    gc.cpu.ibat[2] = 0x9000_0000 | 0b11 << 2 | 0x3; // BEPI 90000000h, 512 KB, Vs and Vp
    gc.cpu.ibat[3] = 0x20 | 0x2; // BRPN 0, WIMG I, PP read/write
    let (pa, ctl) = gc.cpu.translate_fetch_ctl(&mut gc.bus, 0x9000_0000 | LINE).unwrap();
    assert_eq!((pa, ctl), (LINE, 0));
    let (_, ctl) = gc.cpu.translate_fetch_ctl(&mut gc.bus, 0x8000_0000 | LINE).unwrap();
    assert_eq!(ctl & HID0_ICE, HID0_ICE);
    gc.cpu.msr &= !crate::cpu::msr::IR;
    let (_, ctl) = gc.cpu.translate_fetch_ctl(&mut gc.bus, LINE).unwrap();
    assert_eq!(ctl & HID0_ICE, HID0_ICE);
}

/// A save state keeps the stale lines (the shadows): loaded, the fetch still gives the old code,
/// and a save straight after is byte for byte the first.
#[test]
fn a_state_keeps_stale_lines() {
    let mut gc = machine();
    gc.bus.ram_write32(LINE, li_r3(1));
    gc.bus.ram_write32(LINE + 0x2000, li_r3(7));
    assert_eq!(fetch(&mut gc, LINE), li_r3(1));
    assert_eq!(fetch(&mut gc, LINE + 0x2000), li_r3(7));
    gc.bus.ram_write32(LINE, li_r3(2));
    let saved = gc.save_state().unwrap();
    let mut other = machine();
    other.load_state(&saved).unwrap();
    assert_eq!(other.bus.ram_read32(LINE), li_r3(2));
    assert_eq!(fetch(&mut other, LINE), li_r3(1), "the stale line came back");
    assert_eq!(fetch(&mut other, LINE + 0x2000), li_r3(7));
    // Not touched since the load (the fetches above hit, and hits on L0 change no PLRU bit
    // beyond what the first fetch set): the state is the same.
    let mut again = machine();
    again.load_state(&saved).unwrap();
    assert_eq!(again.save_state().unwrap(), saved, "a re-save is byte for byte the same");
}

/// The version 9 layout is this one without `ICAC`: such a state, and an older one, is refused
/// and the machine left as it was (CORE-ABI v1.7: another version is refused).
#[test]
fn states_of_earlier_versions_are_refused() {
    let mut gc = machine();
    gc.bus.ram_write32(LINE, li_r3(1));
    fetch(&mut gc, LINE);
    let v10 = gc.save_state().unwrap();
    for (version, drop_icac) in [(9u32, true), (8, true)] {
        let mut old = v10.clone();
        old[8..12].copy_from_slice(&version.to_le_bytes());
        if drop_icac {
            let at = old.windows(4).position(|w| w == b"ICAC").unwrap();
            let len = u32::from_le_bytes(old[at + 4..at + 8].try_into().unwrap()) as usize;
            old.drain(at..at + 8 + len);
        }
        gc.bus.ram_write32(LINE + 0x100, 0xDEAD_BEEF);
        let before = gc.save_state().unwrap();
        assert_eq!(gc.load_state(&old), Err(StateError::Version(version)));
        assert_eq!(gc.save_state().unwrap(), before, "version {version}: the machine is unchanged");
    }
    assert_eq!(state::VERSION, 10);
}

/// A real version 9 state, made by main at f62ad64 (`MANGO_V9_STATE`, not committed: the gate
/// makes it), is refused the same way.
#[test]
fn a_real_version_9_state_is_refused() {
    let Some(path) = std::env::var_os("MANGO_V9_STATE") else {
        eprintln!("MANGO_V9_STATE is unset: skipping");
        return;
    };
    let v9 = std::fs::read(path).unwrap();
    assert_eq!(u32::from_le_bytes(v9[8..12].try_into().unwrap()), 9);
    let mut gc = machine();
    let before = gc.save_state().unwrap();
    assert_eq!(gc.load_state(&v9), Err(StateError::Version(9)));
    assert_eq!(gc.save_state().unwrap(), before);
}
