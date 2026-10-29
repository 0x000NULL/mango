//! The Gekko (IBM PowerPC 750CL derivative), written from IBM's Gekko RISC Microprocessor User's
//! Manual v1.2 and the PowerPC Microprocessor Family: Programming Environments manual (PEM).
//!
//! The integer and branch units, the condition register, the SPRs, exceptions, BAT translation, the
//! time base and the decrementer (`interp`); the FPU with the paired singles and quantized loads and
//! stores (`fpu` on `softfloat`), BAT and page-table translation.

mod fast;
mod fp;
mod fpu;
#[cfg(test)]
mod fpu_tests;
mod interp;
pub mod softfloat;
#[cfg(test)]
mod tests;

pub use fast::{Compiled, Fast, Ran};
pub use fp::{double_to_single, single_to_double};
pub use fpu::fpscr;
pub use interp::{HID0_DCE, HID0_ICE, rot_mask};

use crate::bus::Bus;
use crate::icache::HID0_ILOCK;

/// MSR bits (PEM 2.3.1; bit numbers here count from the least significant bit).
pub mod msr {
    pub const POW: u32 = 1 << 18;
    pub const ILE: u32 = 1 << 16;
    pub const EE: u32 = 1 << 15;
    pub const PR: u32 = 1 << 14;
    pub const FP: u32 = 1 << 13;
    pub const ME: u32 = 1 << 12;
    pub const FE0: u32 = 1 << 11;
    pub const SE: u32 = 1 << 10;
    pub const BE: u32 = 1 << 9;
    pub const FE1: u32 = 1 << 8;
    pub const IP: u32 = 1 << 6;
    pub const IR: u32 = 1 << 5;
    pub const DR: u32 = 1 << 4;
    pub const PM: u32 = 1 << 2;
    pub const RI: u32 = 1 << 1;
    pub const LE: u32 = 1 << 0;
}

/// Exception vectors (PEM table 6-2; YAGCD 4.2.2), as offsets from 0 or FFF00000h (MSR[IP]).
pub mod vector {
    pub const SYSTEM_RESET: u32 = 0x100;
    pub const MACHINE_CHECK: u32 = 0x200;
    pub const DSI: u32 = 0x300;
    pub const ISI: u32 = 0x400;
    pub const EXTERNAL: u32 = 0x500;
    pub const ALIGNMENT: u32 = 0x600;
    pub const PROGRAM: u32 = 0x700;
    pub const FP_UNAVAILABLE: u32 = 0x800;
    pub const DECREMENTER: u32 = 0x900;
    pub const SYSTEM_CALL: u32 = 0xC00;
    pub const TRACE: u32 = 0xD00;
}

/// SRR1 bits a program exception sets (PEM 6.4.7: bits 11-15 in IBM numbering).
pub mod program {
    pub const FP: u32 = 1 << 20;
    pub const ILLEGAL: u32 = 1 << 19;
    pub const PRIVILEGED: u32 = 1 << 18;
    pub const TRAP: u32 = 1 << 17;
}

/// The bits of MSR copied into SRR1 on an exception (PEM 6.4: MSR bits 16-23, 25-27 and 30-31 in
/// IBM numbering), and the bits `rfi` restores from SRR1 (those and bits 0 and 5-9).
const SRR1_MSR_MASK: u32 = 0x0000_FF73;
const RFI_MASK: u32 = 0x87C0_FF73;

/// Why the CPU stopped on its own (rather than because the caller's budget ran out).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Halt {
    /// An instruction this build does not implement yet. Never a guest-visible exception: a gap
    /// in the emulator, reported loudly.
    Unimplemented { pc: u32, op: u32 },
    /// An instruction fetch from an address that maps to no memory with translation off or a
    /// failed fetch inside an exception vector (a machine that cannot make progress).
    BadFetch { pc: u32 },
}

/// The register file and the instruction-level state.
#[derive(Clone, Debug)]
pub struct Cpu {
    pub pc: u32,
    pub gpr: [u32; 32],
    /// Each FPR as two IEEE doubles (bits): ps0 is the architected FPR, ps1 the paired-single
    /// slot (Gekko manual 2.1.1.2).
    pub ps0: [u64; 32],
    pub ps1: [u64; 32],
    pub cr: u32,
    pub xer: u32,
    pub lr: u32,
    pub ctr: u32,
    pub msr: u32,
    pub fpscr: u32,
    pub srr0: u32,
    pub srr1: u32,
    pub dar: u32,
    pub dsisr: u32,
    pub sprg: [u32; 4],
    pub sdr1: u32,
    pub ear: u32,
    pub sr: [u32; 16],
    /// IBAT0U, IBAT0L, ... IBAT3L (SPR 528-535).
    pub ibat: [u32; 8],
    /// DBAT0U, DBAT0L, ... DBAT3L (SPR 536-543).
    pub dbat: [u32; 8],
    pub gqr: [u32; 8],
    pub hid0: u32,
    pub hid1: u32,
    pub hid2: u32,
    pub wpar: u32,
    pub dmau: u32,
    pub dmal: u32,
    pub l2cr: u32,
    pub mmcr: [u32; 2],
    pub pmc: [u32; 4],
    pub sia: u32,
    pub iabr: u32,
    pub dabr: u32,
    pub thrm: [u32; 3],
    pub ictc: u32,
    /// lwarx's reservation (a physical address), cleared by stwcx. and by exceptions.
    pub reservation: Option<u32>,
    /// CPU cycles since power-on: the clock everything else is scheduled against.
    pub cycles: u64,
    /// The time base is `cycles / TB_DIVIDER + tb_offset` (wrapping); mttb adjusts the offset.
    tb_offset: u64,
    /// The decrementer as last written, and the cycle it was written at.
    dec_value: u32,
    dec_cycle: u64,
    /// Set when the decrementer passes zero (DEC bit 0 goes 0 -> 1); taken when MSR[EE].
    pub dec_pending: bool,
    /// Exceptions taken, by vector / 100h (diagnostics).
    pub exception_counts: [u64; 32],
    /// The cycle the decrementer next passes zero.
    dec_event: u64,
    /// The interrupt line from the PI (external interrupt), sampled before every instruction.
    pub external_pending: bool,
    /// When set, every exception taken as (cycle, vector, SRR0): the engines' equality test
    /// compares them (not state; boxed to keep the register file small).
    pub exception_log: Option<Box<Vec<(u64, u32, u32)>>>,
    /// `step`'s fetch-line cache (not state; docs/M6-ICACHE.md): the 32-byte line the last fetch
    /// translated in real mode or through an IBAT (EA and PA, low bits clear) and MSR[IR,PR]
    /// then. While the PC stays in it under the same IR and PR, the translation is the same.
    /// `fetch_ea` is `u32::MAX` when empty; IBAT, SR and HID0 writes, `icbi` and a state load
    /// empty it (`clear_fetch_line`). Page-table fetches never enter it. `fetch_prev` holds the
    /// line before (EA, PA, MSR bits): run_fast steps only the instruction after each poll, and
    /// a polling loop across two lines (mrt's `vi_wait_field`) alternates between them.
    fetch_ea: u32,
    fetch_pa: u32,
    fetch_msr: u32,
    /// How fetches from the line use the instruction cache (`translate_fetch_ctl`); HID0 writes
    /// empty the fetch-line cache, so it stays current.
    fetch_ctl: u32,
    fetch_prev: (u32, u32, u32, u32),
}

/// The time base and decrementer tick at a quarter of the 162 MHz bus clock (Gekko manual 2.1.2.4:
/// "the time base ... incremented every fourth bus clock"), 40.5 MHz: one tick per 12 CPU cycles at
/// 486 MHz.
pub const TB_DIVIDER: u64 = 12;

/// The Gekko's processor version register: version 0008h (the value the Gekko manual's 2.1 note
/// gives for early hardware), revision 0100h (the first revision level it names). CLEAN-ROOM.
pub const PVR: u32 = 0x0008_0100;

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

/// Segment register fields (PEM Table 7-13) and PTE word 1 bits (Table 7-14), LSB numbering.
const SR_T: u32 = 1 << 31;
const SR_KS: u32 = 1 << 30;
const SR_KP: u32 = 1 << 29;
const SR_N: u32 = 1 << 28;
const PTE_R: u32 = 1 << 8;
const PTE_C: u32 = 1 << 7;
const PTE_G: u32 = 1 << 3;
/// DSISR causes (PEM 6.4.3): bit 1 no translation, bit 4 protection, bit 5 direct-store, bit 6
/// a store.
const DSISR_NOT_FOUND: u32 = 1 << 30;
const DSISR_PROTECTION: u32 = 1 << 27;
const DSISR_DIRECT_STORE: u32 = 1 << 26;
const DSISR_STORE: u32 = 1 << 25;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Load,
    Store,
    Fetch,
}

/// Why a translation failed.
enum Miss {
    NotFound,
    Protection,
    NoExecute,
    DirectStore,
}

/// A failed memory access: the exception (DSI, ISI, alignment) has already been raised.
#[derive(Clone, Copy, Debug)]
pub struct Fault;

impl Cpu {
    pub fn new() -> Self {
        Cpu {
            pc: 0xFFF0_0100,
            gpr: [0; 32],
            ps0: [0; 32],
            ps1: [0; 32],
            cr: 0,
            xer: 0,
            lr: 0,
            ctr: 0,
            msr: msr::IP,
            fpscr: 0,
            srr0: 0,
            srr1: 0,
            dar: 0,
            dsisr: 0,
            sprg: [0; 4],
            sdr1: 0,
            ear: 0,
            sr: [0; 16],
            ibat: [0; 8],
            dbat: [0; 8],
            gqr: [0; 8],
            hid0: 0,
            hid1: 0,
            hid2: 0,
            wpar: 0,
            dmau: 0,
            dmal: 0,
            l2cr: 0,
            mmcr: [0; 2],
            pmc: [0; 4],
            sia: 0,
            iabr: 0,
            dabr: 0,
            thrm: [0; 3],
            ictc: 0,
            reservation: None,
            cycles: 0,
            tb_offset: 0,
            dec_value: 0,
            dec_cycle: 0,
            dec_pending: false,
            exception_counts: [0; 32],
            dec_event: u64::MAX,
            external_pending: false,
            exception_log: None,
            fetch_ea: u32::MAX,
            fetch_pa: 0,
            fetch_msr: 0,
            fetch_ctl: 0,
            fetch_prev: (u32::MAX, 0, 0, 0),
        }
    }

    // ---- time base and decrementer -------------------------------------------------------------

    pub fn time_base(&self) -> u64 {
        (self.cycles / TB_DIVIDER).wrapping_add(self.tb_offset)
    }

    pub fn set_time_base(&mut self, tb: u64) {
        self.tb_offset = tb.wrapping_sub(self.cycles / TB_DIVIDER);
    }

    pub fn decrementer(&self) -> u32 {
        let ticks = (self.cycles - self.dec_cycle) / TB_DIVIDER;
        self.dec_value.wrapping_sub(ticks as u32)
    }

    pub fn set_decrementer(&mut self, value: u32) {
        // Ticks are counted from the last time-base edge, so a write keeps the phase.
        self.dec_cycle = self.cycles - self.cycles % TB_DIVIDER;
        self.dec_value = value;
        // The exception is signalled when bit 0 goes from 0 to 1 (PEM 2.3.14).
        self.dec_event = if value & 0x8000_0000 == 0 {
            self.dec_cycle + (value as u64 + 1) * TB_DIVIDER
        } else {
            // Already negative: it next passes zero after wrapping through 2^32 ticks.
            self.dec_cycle + (value as u64 + 1 + (1u64 << 32)) * TB_DIVIDER
        };
    }

    /// The next cycle at which the CPU itself needs attention (the decrementer).
    pub fn next_event(&self) -> u64 {
        self.dec_event
    }

    fn tick_events(&mut self) {
        if self.cycles >= self.dec_event {
            self.dec_pending = true;
            self.dec_event += (1u64 << 32) * TB_DIVIDER;
        }
    }

    // ---- condition register and XER -----------------------------------------------------------

    pub fn cr_field(&self, n: u32) -> u32 {
        (self.cr >> (28 - 4 * n)) & 0xF
    }

    pub fn set_cr_field(&mut self, n: u32, v: u32) {
        let shift = 28 - 4 * n;
        self.cr = (self.cr & !(0xF << shift)) | ((v & 0xF) << shift);
    }

    pub fn cr_bit(&self, bit: u32) -> bool {
        self.cr & (0x8000_0000 >> bit) != 0
    }

    pub fn set_cr_bit(&mut self, bit: u32, v: bool) {
        let m = 0x8000_0000 >> bit;
        if v { self.cr |= m } else { self.cr &= !m }
    }

    pub fn xer_so(&self) -> bool {
        self.xer & 0x8000_0000 != 0
    }

    pub fn xer_ca(&self) -> bool {
        self.xer & 0x2000_0000 != 0
    }

    pub fn set_xer_ca(&mut self, ca: bool) {
        if ca { self.xer |= 0x2000_0000 } else { self.xer &= !0x2000_0000 }
    }

    /// OV, and SO with it (SO is sticky).
    pub fn set_xer_ov(&mut self, ov: bool) {
        if ov { self.xer |= 0xC000_0000 } else { self.xer &= !0x4000_0000 }
    }

    /// CR0 from a result (Rc = 1): LT, GT, EQ against zero, and SO from XER.
    pub fn update_cr0(&mut self, r: u32) {
        let v = (r as i32).cmp(&0);
        let bits = match v {
            core::cmp::Ordering::Less => 8,
            core::cmp::Ordering::Greater => 4,
            core::cmp::Ordering::Equal => 2,
        } | self.xer_so() as u32;
        self.set_cr_field(0, bits);
    }

    // ---- exceptions -----------------------------------------------------------------------------

    /// Take an exception (PEM 6.4): SRR0 is the address to return to, SRR1 the MSR bits and
    /// `srr1_bits` (the exception-specific bits 1-4 and 10-15).
    pub fn exception(&mut self, vec: u32, srr0: u32, srr1_bits: u32) {
        self.exception_counts[(vec >> 8) as usize & 0x1F] += 1;
        self.srr0 = srr0;
        self.srr1 = (self.msr & SRR1_MSR_MASK) | srr1_bits;
        let le = if self.msr & msr::ILE != 0 { msr::LE } else { 0 };
        // Everything is cleared but ME, IP and ILE; LE becomes ILE (PEM table 6-3).
        self.msr = (self.msr & (msr::ME | msr::IP | msr::ILE)) | le;
        self.reservation = None;
        let base = if self.msr & msr::IP != 0 { 0xFFF0_0000 } else { 0 };
        self.pc = base | vec;
        if self.exception_log.is_some() {
            self.log_exception();
        }
    }

    /// Out of line, last, and reading back what it logs: `exception` is inlined into `step` and
    /// `translate_fetch`, and anything live across a push there costs them saved registers on
    /// every instruction (callgrind: +4 host instructions a guest instruction in `step`).
    #[cold]
    #[inline(never)]
    fn log_exception(&mut self) {
        // The vector is the PC's low bits (the base is 0 or FFF00000h).
        let (cycles, vec, srr0) = (self.cycles, self.pc & 0xF_FFFF, self.srr0);
        if let Some(log) = &mut self.exception_log {
            log.push((cycles, vec, srr0));
        }
    }

    pub fn rfi(&mut self) {
        self.msr = (self.msr & !RFI_MASK) | (self.srr1 & RFI_MASK);
        self.pc = self.srr0 & !3;
    }

    /// Before each instruction: the decrementer and external interrupts (PEM 6.4.5, 6.4.9), both
    /// masked by MSR[EE]. External has the higher priority (PEM table 6-5).
    fn check_interrupts(&mut self) {
        if self.msr & msr::EE == 0 {
            return;
        }
        if self.external_pending {
            let pc = self.pc;
            self.exception(vector::EXTERNAL, pc, 0);
        } else if self.dec_pending {
            self.dec_pending = false;
            let pc = self.pc;
            self.exception(vector::DECREMENTER, pc, 0);
        }
    }

    // ---- address translation ---------------------------------------------------------------------

    /// Block address translation (PEM 7.4). `Some((pa, attrs))` if a valid BAT maps `ea`;
    /// `attrs` holds the lower BAT's WIMG (bits 3-6) and PP (bits 0-1), as a PTE's word 1 does.
    pub fn bat_translate(bats: &[u32; 8], problem: bool, ea: u32) -> Option<(u32, u32)> {
        for i in 0..4 {
            let u = bats[2 * i];
            let l = bats[2 * i + 1];
            let valid = if problem { u & 1 != 0 } else { u & 2 != 0 };
            if !valid {
                continue;
            }
            let bl = (u >> 2) & 0x7FF;
            let mask = !(bl << 17) & 0xFFFE_0000;
            if ea & mask == u & mask {
                return Some(((l & mask) | (ea & !mask), l & 0x7B));
            }
        }
        None
    }

    /// The page-table search (PEM 7.5.2, 7.6; Gekko manual 5.4). Gekko has no direct-store
    /// segments (Gekko manual 8.1.3). There is no TLB model: every access searches the table,
    /// so a PTE change is seen at once (a program that relies on a stale TLB entry is a COMPAT
    /// entry). R is set on every hit, C on a permitted store (Gekko manual 5.4.1).
    fn page_translate(&self, bus: &mut Bus, ea: u32, access: Access) -> Result<(u32, u32), Miss> {
        let sr = self.sr[(ea >> 28) as usize];
        if sr & SR_T != 0 {
            return Err(Miss::DirectStore);
        }
        if access == Access::Fetch && sr & SR_N != 0 {
            return Err(Miss::NoExecute);
        }
        let vsid = sr & 0x00FF_FFFF;
        let page = (ea >> 12) & 0xFFFF;
        let api = (ea >> 22) & 0x3F;
        let hash1 = (vsid & 0x7_FFFF) ^ page;
        for (h, hash) in [(0, hash1), (1, !hash1 & 0x7_FFFF)] {
            let pteg = self.pteg_address(hash);
            let want = 0x8000_0000 | (vsid << 7) | (h << 6) | api;
            for i in 0..8 {
                let pa = pteg + 8 * i;
                if bus.read32(pa) != want {
                    continue;
                }
                let mut w1 = bus.read32(pa + 4);
                let key = if self.msr & msr::PR != 0 { sr & SR_KP != 0 } else { sr & SR_KS != 0 };
                let pp = w1 & 3;
                let allowed = match access {
                    Access::Store => matches!((key, pp), (false, 0..=2) | (true, 2)),
                    _ => !(key && pp == 0),
                };
                let mut update = PTE_R;
                if access == Access::Store && allowed {
                    update |= PTE_C;
                }
                if w1 & update != update {
                    w1 |= update;
                    bus.write32(pa + 4, w1);
                }
                if !allowed {
                    return Err(Miss::Protection);
                }
                if access == Access::Fetch && w1 & PTE_G != 0 {
                    return Err(Miss::NoExecute);
                }
                return Ok(((w1 & 0xFFFF_F000) | (ea & 0xFFF), w1 & 0x7B));
            }
        }
        Err(Miss::NotFound)
    }

    /// A PTEG's physical address from SDR1 and a 19-bit hash (PEM 7.6.1.4, Figure 7-21).
    fn pteg_address(&self, hash: u32) -> u32 {
        let org_hi = self.sdr1 & 0xFE00_0000;
        let org_mid = (self.sdr1 >> 16) & 0x1FF;
        let mask = self.sdr1 & 0x1FF;
        org_hi | ((org_mid | ((hash >> 10) & mask)) << 16) | ((hash & 0x3FF) << 6)
    }

    /// Effective to physical for a data access: the BATs, then the page table (PEM 7.4.1). A
    /// failure raises a DSI with DAR and DSISR set (PEM 6.4.3, Table 7-5; Gekko manual 8.1.3).
    pub fn translate_data(&mut self, bus: &mut Bus, ea: u32, write: bool) -> Result<u32, Fault> {
        self.translate_data_wimg(bus, ea, write).map(|(pa, _)| pa)
    }

    /// `translate_data` with the page's or block's WIMG bits (W = 8, I = 4, M = 2, G = 1). Real
    /// mode gives 0: HID0[DCE] stands for the cache there (Gekko manual 2.1.2.3).
    pub fn translate_data_wimg(&mut self, bus: &mut Bus, ea: u32, write: bool) -> Result<(u32, u32), Fault> {
        if self.msr & msr::DR == 0 {
            return Ok((ea, 0));
        }
        let result = match Self::bat_translate(&self.dbat, self.msr & msr::PR != 0, ea) {
            // Table 7-10: 00 no access, x1 read only, 10 read/write.
            Some((pa, attrs)) => {
                let pp = attrs & 3;
                if pp == 0 || (write && pp & 1 != 0) { Err(Miss::Protection) } else { Ok((pa, attrs)) }
            }
            None => self.page_translate(bus, ea, if write { Access::Store } else { Access::Load }),
        };
        match result {
            Ok((pa, attrs)) => Ok((pa, (attrs >> 3) & 0xF)),
            Err(miss) => {
                self.dar = ea;
                let cause = match miss {
                    Miss::NotFound => DSISR_NOT_FOUND,
                    Miss::Protection | Miss::NoExecute => DSISR_PROTECTION,
                    Miss::DirectStore => DSISR_DIRECT_STORE,
                };
                self.dsisr = cause | if write { DSISR_STORE } else { 0 };
                // SRR0 is the faulting instruction (PEM 6.4.3); data accesses happen only
                // in loads, stores and cache ops, after step() has moved pc past them.
                let pc = self.pc.wrapping_sub(4);
                self.exception(vector::DSI, pc, 0);
                Err(Fault)
            }
        }
    }

    /// Effective to physical for an instruction fetch; a failure raises an ISI with the cause in
    /// SRR1 (PEM 6.4.4, Table 6-10).
    pub fn translate_fetch(&mut self, bus: &mut Bus, ea: u32) -> Result<u32, Fault> {
        self.translate_fetch_ctl(bus, ea).map(|(pa, _)| pa)
    }

    /// How a fetch at `ea` through real mode or an IBAT uses the instruction cache
    /// (`translate_fetch_ctl`'s `ctl`), without side effects: for compiled code, which runs only
    /// there.
    pub fn fetch_ctl_quiet(&self, ea: u32) -> u32 {
        let ctl = self.hid0 & (HID0_ICE | HID0_ILOCK);
        if self.msr & msr::IR == 0 {
            return ctl;
        }
        match Self::bat_translate(&self.ibat, self.msr & msr::PR != 0, ea) {
            Some((_, attrs)) if attrs & 0x20 != 0 => 0,
            _ => ctl,
        }
    }

    /// `translate_fetch` with how the fetch uses the instruction cache (`Bus::ifetch`'s `ctl`):
    /// HID0's ICE and ILOCK, or 0 for a cache-inhibited page or block (WIMG I). Real mode fetches
    /// are WIMG 0001, cacheable (PEM 5.2).
    pub fn translate_fetch_ctl(&mut self, bus: &mut Bus, ea: u32) -> Result<(u32, u32), Fault> {
        let ctl = self.hid0 & (HID0_ICE | HID0_ILOCK);
        if self.msr & msr::IR == 0 {
            return Ok((ea, ctl));
        }
        let result = match Self::bat_translate(&self.ibat, self.msr & msr::PR != 0, ea) {
            Some((pa, attrs)) => {
                if attrs & 3 == 0 {
                    Err(Miss::Protection)
                } else {
                    Ok((pa, attrs))
                }
            }
            None => self.page_translate(bus, ea, Access::Fetch),
        };
        match result {
            // WIMG sits in bits 3-6 of `attrs` (I = bit 5).
            Ok((pa, attrs)) => Ok((pa, if attrs & 0x20 != 0 { 0 } else { ctl })),
            Err(miss) => {
                let cause = match miss {
                    Miss::NotFound => 0x4000_0000,
                    Miss::NoExecute | Miss::DirectStore => 0x1000_0000,
                    Miss::Protection => 0x0800_0000,
                };
                self.exception(vector::ISI, ea, cause);
                Err(Fault)
            }
        }
    }

    /// Raise an alignment exception for the access `op` makes at `ea` (PEM 6.4.6, Table 6-12):
    /// DAR = ea; DSISR[15-21] from the X form's bits 29-30, 25 and 21-24 (primary 31, and the
    /// paired-single X forms under 4) or the D form's bits 5 and 1-4; then rD/rS and rA.
    pub(super) fn alignment(&mut self, pc: u32, op: u32, ea: u32) -> Fault {
        let primary = op >> 26;
        let id = if primary == 31 || primary == 4 {
            (((op >> 1) & 3) << 15) | (((op >> 6) & 1) << 14) | (((op >> 7) & 0xF) << 10)
        } else {
            ((primary & 1) << 14) | (((primary >> 1) & 0xF) << 10)
        };
        self.dar = ea;
        self.dsisr = id | (((op >> 21) & 31) << 5) | ((op >> 16) & 31);
        self.exception(vector::ALIGNMENT, pc, 0);
        Fault
    }

    // ---- memory -----------------------------------------------------------------------------------

    pub fn read8(&mut self, bus: &mut Bus, ea: u32) -> Result<u8, Fault> {
        let pa = self.translate_data(bus, ea, false)?;
        Ok(bus.read8(pa))
    }

    pub fn read16(&mut self, bus: &mut Bus, ea: u32) -> Result<u16, Fault> {
        let pa = self.translate_data(bus, ea, false)?;
        Ok(bus.read16(pa))
    }

    pub fn read32(&mut self, bus: &mut Bus, ea: u32) -> Result<u32, Fault> {
        let pa = self.translate_data(bus, ea, false)?;
        Ok(bus.read32(pa))
    }

    pub fn read64(&mut self, bus: &mut Bus, ea: u32) -> Result<u64, Fault> {
        let pa = self.translate_data(bus, ea, false)?;
        Ok(bus.read64(pa))
    }

    pub fn write8(&mut self, bus: &mut Bus, ea: u32, v: u8) -> Result<(), Fault> {
        let pa = self.translate_data(bus, ea, true)?;
        bus.write8(pa, v);
        Ok(())
    }

    pub fn write16(&mut self, bus: &mut Bus, ea: u32, v: u16) -> Result<(), Fault> {
        let pa = self.translate_data(bus, ea, true)?;
        bus.write16(pa, v);
        Ok(())
    }

    pub fn write32(&mut self, bus: &mut Bus, ea: u32, v: u32) -> Result<(), Fault> {
        let pa = self.translate_data(bus, ea, true)?;
        bus.write32(pa, v);
        Ok(())
    }

    pub fn write64(&mut self, bus: &mut Bus, ea: u32, v: u64) -> Result<(), Fault> {
        let pa = self.translate_data(bus, ea, true)?;
        bus.write64(pa, v);
        Ok(())
    }

    // ---- execution ------------------------------------------------------------------------------

    /// Run until `cycles` reaches `until` or the CPU halts. One instruction costs one cycle for now
    /// (approximate; measured against test programs at M1).
    pub fn run(&mut self, bus: &mut Bus, until: u64) -> Result<(), Halt> {
        while self.cycles < until {
            self.step(bus)?;
        }
        Ok(())
    }

    /// Execute one instruction word as if it had been fetched at `pc` (tests and tools).
    pub fn execute_one(&mut self, bus: &mut Bus, op: u32) -> Result<(), Halt> {
        let pc = self.pc;
        self.pc = pc.wrapping_add(4);
        self.execute(bus, pc, op)
    }

    pub fn step(&mut self, bus: &mut Bus) -> Result<(), Halt> {
        self.tick_events();
        bus.now = self.cycles;
        bus.tick();
        self.external_pending = bus.interrupt_line();
        self.check_interrupts();
        let pc = self.pc;
        let (line, bits) = (pc & !31, self.msr & (msr::IR | msr::PR));
        let (pa, ctl) = if line == self.fetch_ea && bits == self.fetch_msr {
            (self.fetch_pa | (pc & 31), self.fetch_ctl)
        } else if line == self.fetch_prev.0 && bits == self.fetch_prev.2 {
            (self.fetch_prev.1 | (pc & 31), self.fetch_prev.3)
        } else {
            match self.fetch_line(bus, pc) {
                Ok(f) => f,
                Err(Fault) => {
                    self.cycles += 1;
                    return Ok(());
                }
            }
        };
        if !bus.is_memory(pa) {
            return Err(Halt::BadFetch { pc });
        }
        let op = bus.ifetch(pa, ctl);
        self.pc = pc.wrapping_add(4);
        self.cycles += 1;
        self.execute(bus, pc, op)
    }

    /// A fetch from neither cached line: `translate_fetch`, and the line is kept (the current one
    /// becoming the line before) when real mode or an IBAT translated it (a pure function of
    /// MSR[IR,PR] and the IBATs).
    #[inline(never)]
    fn fetch_line(&mut self, bus: &mut Bus, ea: u32) -> Result<(u32, u32), Fault> {
        let (pa, ctl) = self.translate_fetch_ctl(bus, ea)?;
        if self.msr & msr::IR == 0 || Self::bat_translate(&self.ibat, self.msr & msr::PR != 0, ea).is_some() {
            self.fetch_prev = (self.fetch_ea, self.fetch_pa, self.fetch_msr, self.fetch_ctl);
            (self.fetch_ea, self.fetch_pa, self.fetch_msr, self.fetch_ctl) = (ea & !31, pa & !31, self.msr & (msr::IR | msr::PR), ctl);
        }
        Ok((pa, ctl))
    }

    /// Empty the fetch-line cache (see `fetch_ea`).
    pub fn clear_fetch_line(&mut self) {
        self.fetch_ea = u32::MAX;
        self.fetch_prev.0 = u32::MAX;
    }

    #[cfg(test)]
    pub(crate) fn fetch_line_is_empty(&self) -> bool {
        self.fetch_ea == u32::MAX && self.fetch_prev.0 == u32::MAX
    }
}

crate::fields!(Cpu {
    pc, gpr, ps0, ps1, cr, xer, lr, ctr, msr, fpscr, srr0, srr1, dar, dsisr, sprg, sdr1, ear, sr, ibat, dbat, gqr,
    hid0, hid1, hid2, wpar, dmau, dmal, l2cr, mmcr, pmc, sia, iabr, dabr, thrm, ictc, reservation, cycles, tb_offset,
    dec_value, dec_cycle, dec_pending, exception_counts, dec_event, external_pending,
});
