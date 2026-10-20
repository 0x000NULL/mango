//! Instruction-level checks, each against the PEM's definition. Programs are hand-encoded and run
//! from 80003100h with the IPL's BATs.

use super::*;
use crate::boot::ipl_cpu_state;
use crate::cpu::interp::rot_mask;

const ORG: u32 = 0x8000_3100;

fn d_form(op: u32, rt: u32, ra: u32, imm: i32) -> u32 {
    (op << 26) | (rt << 21) | (ra << 16) | (imm as u32 & 0xFFFF)
}

fn x_form(rt: u32, ra: u32, rb: u32, xo: u32, rc: bool) -> u32 {
    (31 << 26) | (rt << 21) | (ra << 16) | (rb << 11) | (xo << 1) | rc as u32
}

fn xo_form(rt: u32, ra: u32, rb: u32, oe: bool, xo: u32, rc: bool) -> u32 {
    (31 << 26) | (rt << 21) | (ra << 16) | (rb << 11) | ((oe as u32) << 10) | (xo << 1) | rc as u32
}

fn addi(rt: u32, ra: u32, imm: i32) -> u32 {
    d_form(14, rt, ra, imm)
}

fn mtspr(spr: u32, rs: u32) -> u32 {
    (31 << 26) | (rs << 21) | ((spr & 0x1F) << 16) | ((spr >> 5) << 11) | (467 << 1)
}

fn mfspr(rt: u32, spr: u32) -> u32 {
    (31 << 26) | (rt << 21) | ((spr & 0x1F) << 16) | ((spr >> 5) << 11) | (339 << 1)
}

struct Machine {
    cpu: Cpu,
    bus: Bus,
}

fn machine(program: &[u32]) -> Machine {
    let mut cpu = Cpu::new();
    let mut bus = Bus::new();
    ipl_cpu_state(&mut cpu);
    for (i, w) in program.iter().enumerate() {
        bus.ram_write32((ORG & 0x01FF_FFFF) + 4 * i as u32, *w);
    }
    cpu.pc = ORG;
    Machine { cpu, bus }
}

impl Machine {
    fn steps(&mut self, n: usize) {
        for _ in 0..n {
            self.cpu.step(&mut self.bus).unwrap();
        }
    }
}

fn run(program: &[u32], setup: impl FnOnce(&mut Cpu)) -> Cpu {
    let mut m = machine(program);
    setup(&mut m.cpu);
    m.steps(program.len());
    m.cpu
}

#[test]
fn rotate_masks() {
    assert_eq!(rot_mask(0, 31), 0xFFFF_FFFF);
    assert_eq!(rot_mask(16, 31), 0x0000_FFFF);
    assert_eq!(rot_mask(0, 0), 0x8000_0000);
    assert_eq!(rot_mask(31, 0), 0x8000_0001);
    assert_eq!(rot_mask(28, 3), 0xF000_000F);
}

#[test]
fn addi_addis_and_r0() {
    let c = run(&[addi(3, 0, -1), d_form(15, 4, 0, 0x1234), addi(5, 3, 2)], |_| {});
    assert_eq!(c.gpr[3], 0xFFFF_FFFF);
    assert_eq!(c.gpr[4], 0x1234_0000);
    assert_eq!(c.gpr[5], 1);
}

#[test]
fn add_overflow_and_record() {
    // addo. r5,r3,r4 with 7FFFFFFF + 1: OV, SO, CR0 = LT|SO
    let c = run(&[xo_form(5, 3, 4, true, 266, true)], |c| {
        c.gpr[3] = 0x7FFF_FFFF;
        c.gpr[4] = 1;
    });
    assert_eq!(c.gpr[5], 0x8000_0000);
    assert_eq!(c.xer >> 30, 0b11);
    assert_eq!(c.cr_field(0), 0b1001);
}

#[test]
fn carries() {
    // addc r5,r3,r4 then adde r6,r7,r8: FFFFFFFF + 1 carries into the next add.
    let c = run(&[xo_form(5, 3, 4, false, 10, false), xo_form(6, 7, 8, false, 138, false)], |c| {
        c.gpr[3] = 0xFFFF_FFFF;
        c.gpr[4] = 1;
        c.gpr[7] = 10;
        c.gpr[8] = 20;
    });
    assert_eq!(c.gpr[5], 0);
    assert_eq!(c.gpr[6], 31);
    assert!(!c.xer_ca());
    // subfc r5,r3,r4 = r4 - r3: CA is "no borrow"
    let c = run(&[xo_form(5, 3, 4, false, 8, false)], |c| {
        c.gpr[3] = 5;
        c.gpr[4] = 3;
    });
    assert_eq!(c.gpr[5], (-2i32) as u32);
    assert!(!c.xer_ca());
    let c = run(&[xo_form(5, 3, 4, false, 8, false)], |c| {
        c.gpr[3] = 3;
        c.gpr[4] = 5;
    });
    assert_eq!(c.gpr[5], 2);
    assert!(c.xer_ca());
}

#[test]
fn shifts_and_srawi_carry() {
    // srawi r5,r3,4 on -17: -2 with CA (ones shifted out of a negative number)
    let srawi = |rs: u32, ra: u32, sh: u32| (31 << 26) | (rs << 21) | (ra << 16) | (sh << 11) | (824 << 1);
    let c = run(&[srawi(3, 5, 4)], |c| c.gpr[3] = (-17i32) as u32);
    assert_eq!(c.gpr[5], (-2i32) as u32);
    assert!(c.xer_ca());
    let c = run(&[srawi(3, 5, 4)], |c| c.gpr[3] = (-16i32) as u32);
    assert_eq!(c.gpr[5], (-1i32) as u32);
    assert!(!c.xer_ca());
    // slw by 32 or more is 0
    let c = run(&[x_form(3, 5, 4, 24, false)], |c| {
        c.gpr[3] = 1;
        c.gpr[4] = 32;
    });
    assert_eq!(c.gpr[5], 0);
}

#[test]
fn rlwinm_extracts() {
    // rlwinm r5,r3,8,24,31: the top byte
    let rlwinm = |rs: u32, ra: u32, sh: u32, mb: u32, me: u32| (21 << 26) | (rs << 21) | (ra << 16) | (sh << 11) | (mb << 6) | (me << 1);
    let c = run(&[rlwinm(3, 5, 8, 24, 31)], |c| c.gpr[3] = 0xAB12_3456);
    assert_eq!(c.gpr[5], 0xAB);
}

#[test]
fn mul_div() {
    let c = run(&[xo_form(5, 3, 4, false, 235, false), xo_form(6, 3, 4, false, 491, false), xo_form(7, 3, 4, false, 75, false)], |c| {
        c.gpr[3] = (-7i32) as u32;
        c.gpr[4] = 2;
    });
    assert_eq!(c.gpr[5], (-14i32) as u32);
    assert_eq!(c.gpr[6], (-3i32) as u32);
    assert_eq!(c.gpr[7], u32::MAX);
}

#[test]
fn divide_overflow_sets_ov_and_so() {
    // PEM 12, divw/divwu: the quotient is undefined for x/0 and 80000000h/-1 (ours: the sign fill
    // for divw, 0 for divwu; CLEAN-ROOM "Our choices"), but OE=1 must set OV and SO, a later
    // non-overflowing OE=1 op clears OV and leaves SO, and Rc=1 copies SO into CR0.
    let divwo_ = xo_form(5, 3, 4, true, 491, true);
    let divwuo_ = xo_form(6, 3, 4, true, 459, true);
    let divw = xo_form(7, 3, 4, false, 491, false);
    let addo = xo_form(8, 9, 9, true, 266, false);
    let mut m = machine(&[divw, divwo_, divwuo_, addo]);
    m.cpu.gpr[3] = (-9i32) as u32;
    m.cpu.gpr[4] = 0;
    m.cpu.gpr[9] = 1;
    m.steps(1);
    // OE=0: no OV, no SO.
    assert_eq!(m.cpu.gpr[7], u32::MAX);
    assert_eq!(m.cpu.xer & 0xC000_0000, 0);
    m.steps(1);
    assert_eq!(m.cpu.gpr[5], u32::MAX);
    assert_eq!(m.cpu.xer & 0xC000_0000, 0xC000_0000, "SO OV");
    assert_eq!(m.cpu.cr_field(0) & 1, 1, "CR0[SO]");
    m.steps(1);
    assert_eq!(m.cpu.gpr[6], 0);
    assert_eq!(m.cpu.xer & 0xC000_0000, 0xC000_0000);
    m.steps(1);
    assert_eq!(m.cpu.gpr[8], 2);
    assert_eq!(m.cpu.xer & 0xC000_0000, 0x8000_0000, "OV cleared, SO sticky");

    // 80000000h / -1 overflows divw only; divwu of the same bits is 0 rem 80000000h.
    let mut m = machine(&[divwo_, divwuo_]);
    m.cpu.gpr[3] = 0x8000_0000;
    m.cpu.gpr[4] = u32::MAX;
    m.steps(1);
    assert_eq!(m.cpu.gpr[5], u32::MAX);
    assert_eq!(m.cpu.xer & 0x4000_0000, 0x4000_0000);
    m.cpu.xer = 0;
    m.steps(1);
    assert_eq!(m.cpu.gpr[6], 0);
    assert_eq!(m.cpu.xer & 0xC000_0000, 0);
    assert_eq!(m.cpu.cr_field(0), 0b0010, "EQ, no SO");
}

#[test]
fn compare_and_branch() {
    // cmpwi cr0,r3,5 ; blt +8 ; li r4,1 ; li r5,2
    let blt = (16 << 26) | (12 << 21) | (0 << 16) | 8;
    let mut m = machine(&[d_form(11, 0, 3, 5), blt, addi(4, 0, 1), addi(5, 0, 2)]);
    m.cpu.gpr[3] = 3;
    m.steps(3);
    assert_eq!(m.cpu.gpr[4], 0);
    assert_eq!(m.cpu.gpr[5], 2);
}

#[test]
fn bdnz_counts_down() {
    // li r3,0 ; mtctr r4 ; loop: addi r3,r3,1 ; bdnz loop
    let bdnz = (16 << 26) | (16 << 21) | (0xFFFC & 0xFFFF);
    let mut m = machine(&[addi(3, 0, 0), mtspr(9, 4), addi(3, 3, 1), bdnz]);
    m.cpu.gpr[4] = 5;
    m.steps(2 + 2 * 5);
    assert_eq!(m.cpu.gpr[3], 5);
    assert_eq!(m.cpu.ctr, 0);
    assert_eq!(m.cpu.pc, ORG + 16);
}

#[test]
fn bl_and_blr() {
    // bl +8 ; (skipped) ; blr target: li r3,7 ; blr
    let bl = (18 << 26) | 12 | 1;
    let blr = (19 << 26) | (20 << 21) | (16 << 1);
    let mut m = machine(&[bl, addi(4, 0, 1), addi(5, 0, 1), addi(3, 0, 7), blr]);
    m.steps(3);
    assert_eq!(m.cpu.gpr[3], 7);
    assert_eq!(m.cpu.pc, ORG + 4);
}

#[test]
fn loads_stores_and_update() {
    // stwu r3,-8(r1) ; lwz r4,0(r1) ; lhz r5,2(r1) ; lha r6,0(r1) ; lbz r7,1(r1)
    let c = run(&[d_form(37, 3, 1, -8), d_form(32, 4, 1, 0), d_form(40, 5, 1, 2), d_form(42, 6, 1, 0), d_form(34, 7, 1, 1)], |c| {
        c.gpr[1] = 0x8010_0000;
        c.gpr[3] = 0x8765_4321;
    });
    assert_eq!(c.gpr[1], 0x800F_FFF8);
    assert_eq!(c.gpr[4], 0x8765_4321);
    assert_eq!(c.gpr[5], 0x4321);
    assert_eq!(c.gpr[6], 0xFFFF_8765);
    assert_eq!(c.gpr[7], 0x65);
}

#[test]
fn byte_reversed_and_multiple() {
    // stmw r29,0(r3) ; lwbrx r4,0,r3
    let c = run(&[d_form(47, 29, 3, 0), x_form(4, 0, 3, 534, false)], |c| {
        c.gpr[3] = 0x8020_0000;
        c.gpr[29] = 0x1122_3344;
    });
    assert_eq!(c.gpr[4], 0x4433_2211);
}

#[test]
fn single_double_conversions() {
    assert_eq!(single_to_double(1.5f32.to_bits()), 1.5f64.to_bits());
    assert_eq!(single_to_double((-0.0f32).to_bits()), (-0.0f64).to_bits());
    assert_eq!(single_to_double(f32::INFINITY.to_bits()), f64::INFINITY.to_bits());
    // The smallest denormal single is 2^-149.
    assert_eq!(single_to_double(1), (2f64).powi(-149).to_bits());
    // A signalling NaN keeps its payload (no host quieting).
    assert_eq!(single_to_double(0x7F80_0001), 0x7FF0_0000_2000_0000);
    for v in [1.0f32, -3.25, 1e-40, f32::MAX, f32::MIN_POSITIVE] {
        assert_eq!(double_to_single(single_to_double(v.to_bits())), v.to_bits(), "{v}");
    }
    assert_eq!(double_to_single(1e-40f64.to_bits()), 0x0001_16C2);
}

#[test]
fn fp_unavailable_exception() {
    // lfs f1,0(r3) with MSR[FP] = 0 goes to 800h with SRR0 at the instruction.
    let mut m = machine(&[d_form(48, 1, 3, 0)]);
    m.cpu.msr &= !msr::FP;
    m.cpu.gpr[3] = 0x8000_4000;
    m.steps(1);
    assert_eq!(m.cpu.pc, vector::FP_UNAVAILABLE);
    assert_eq!(m.cpu.srr0, ORG);
}

#[test]
fn system_call_and_rfi() {
    // sc goes to C00h with SRR0 = next instruction; rfi returns and restores the MSR.
    let rfi = (19 << 26) | (50 << 1);
    let mut m = machine(&[(17 << 26) | 2, addi(3, 0, 9)]);
    m.bus.ram_write32(0xC00, rfi);
    let msr_before = m.cpu.msr;
    m.steps(1);
    assert_eq!(m.cpu.pc, 0xC00);
    assert_eq!(m.cpu.srr0, ORG + 4);
    assert_eq!(m.cpu.msr & (msr::IR | msr::DR), 0);
    m.steps(2);
    assert_eq!(m.cpu.msr, msr_before);
    assert_eq!(m.cpu.gpr[3], 9);
}

#[test]
fn unmapped_data_access_is_a_dsi() {
    let mut m = machine(&[d_form(32, 4, 3, 0)]);
    m.cpu.gpr[3] = 0x4000_0000;
    m.steps(1);
    assert_eq!(m.cpu.pc, vector::DSI);
    assert_eq!(m.cpu.srr0, ORG, "SRR0 = the faulting instruction");
    assert_eq!(m.cpu.dar, 0x4000_0000);
    assert_eq!(m.cpu.gpr[4], 0);
}

/// A 64 KB hashed page table at physical 00100000h (SDR1 HTABMASK 0, PEM Table 7-21), with
/// segment 0 = VSID 123h. PTEs are placed by the PEM's own hash (7.6.1.3, 7.6.1.4).
const HTAB: u32 = 0x0010_0000;
const VSID: u32 = 0x123;

fn pteg(hash: u32) -> u32 {
    HTAB | ((hash & 0x3FF) << 6)
}

fn map_page(bus: &mut Bus, ea: u32, pa: u32, pp: u32, secondary: bool, slot: u32) -> u32 {
    let hash1 = (VSID & 0x7_FFFF) ^ ((ea >> 12) & 0xFFFF);
    let hash = if secondary { !hash1 & 0x7_FFFF } else { hash1 };
    let at = pteg(hash) + 8 * slot;
    let w0 = 0x8000_0000 | (VSID << 7) | ((secondary as u32) << 6) | ((ea >> 22) & 0x3F);
    bus.ram_write32(at, w0);
    bus.ram_write32(at + 4, (pa & 0xFFFF_F000) | pp);
    at
}

fn paged(program: &[u32], sr0: u32) -> Machine {
    let mut m = machine(program);
    m.cpu.sdr1 = HTAB;
    m.cpu.sr[0] = sr0;
    m
}

#[test]
fn page_table_translation_and_history_bits() {
    // lwz r5,4(r3) ; stw r6,8(r3)
    let mut m = paged(&[d_form(32, 5, 3, 4), d_form(36, 6, 3, 8)], VSID);
    let pte = map_page(&mut m.bus, 0x0000_5000, 0x0020_0000, 2, false, 3);
    m.bus.ram_write32(0x0020_0004, 0xCAFE_BABE);
    m.cpu.gpr[3] = 0x0000_5000;
    m.cpu.gpr[6] = 0x1234_5678;
    m.steps(1);
    assert_eq!(m.cpu.gpr[5], 0xCAFE_BABE);
    // A load sets R only (PEM 7.5.3, Gekko manual 5.4.1).
    assert_eq!(m.bus.ram_read32(pte + 4) & 0x180, 0x100);
    m.steps(1);
    assert_eq!(m.bus.ram_read32(0x0020_0008), 0x1234_5678);
    assert_eq!(m.bus.ram_read32(pte + 4) & 0x180, 0x180, "R and C");
    assert_eq!(m.cpu.pc, ORG + 8);
}

#[test]
fn secondary_pteg_is_searched() {
    let mut m = paged(&[d_form(32, 5, 3, 0)], VSID);
    // An entry in the primary PTEG with H=1 must not match; the real one is in the secondary.
    let decoy = map_page(&mut m.bus, 0x0ABC_D000, 0x0030_0000, 2, false, 0);
    m.bus.ram_write32(decoy, m.bus.ram_read32(decoy) | 0x40);
    map_page(&mut m.bus, 0x0ABC_D000, 0x0040_0000, 2, true, 7);
    m.bus.ram_write32(0x0040_0010, 77);
    m.cpu.gpr[3] = 0x0ABC_D010;
    m.steps(1);
    assert_eq!(m.cpu.gpr[5], 77);
}

#[test]
fn page_fault_and_protection_dsi() {
    // No PTE: DSI with DSISR[1] (and DSISR[6] for a store).
    let mut m = paged(&[d_form(36, 5, 3, 0)], VSID);
    m.cpu.gpr[3] = 0x0000_9000;
    m.steps(1);
    assert_eq!((m.cpu.pc, m.cpu.srr0), (vector::DSI, ORG));
    assert_eq!((m.cpu.dar, m.cpu.dsisr), (0x0000_9000, 0x4200_0000));

    // Key 1 (user state, Kp = 1) with PP = 01: loads allowed, stores a protection DSI
    // (PEM Table 7-18), DSISR[4] | DSISR[6]; C stays clear.
    let lwz_stw = [d_form(32, 5, 3, 0), d_form(36, 5, 3, 0)];
    let mut m = paged(&lwz_stw, VSID | (1 << 29));
    let pte = map_page(&mut m.bus, 0x0000_9000, 0x0020_0000, 1, false, 0);
    m.bus.ram_write32(0x0020_0000, 5);
    m.cpu.msr |= msr::PR;
    // User state still fetches through IBAT0's Vp bit.
    m.cpu.ibat[0] |= 1;
    m.cpu.gpr[3] = 0x0000_9000;
    m.steps(1);
    assert_eq!(m.cpu.gpr[5], 5);
    m.steps(1);
    assert_eq!((m.cpu.pc, m.cpu.srr0), (vector::DSI, ORG + 4));
    assert_eq!(m.cpu.dsisr, 0x0A00_0000);
    assert_eq!(m.bus.ram_read32(pte + 4) & 0x180, 0x100, "R set, C clear");

    // Key 1, PP = 00: even a load is refused.
    let mut m = paged(&lwz_stw, VSID | (1 << 30));
    map_page(&mut m.bus, 0x0000_9000, 0x0020_0000, 0, false, 0);
    m.cpu.gpr[3] = 0x0000_9000;
    m.steps(1);
    assert_eq!((m.cpu.pc, m.cpu.dsisr), (vector::DSI, 0x0800_0000));
}

#[test]
fn direct_store_segment_is_a_dsi() {
    // Gekko manual 8.1.3: no direct-store segments; DSISR[5].
    let mut m = paged(&[d_form(32, 5, 3, 0)], 0x8000_0000 | VSID);
    m.cpu.gpr[3] = 0x0000_9000;
    m.steps(1);
    assert_eq!((m.cpu.pc, m.cpu.dsisr), (vector::DSI, 0x0400_0000));
}

#[test]
fn bat_protection() {
    // DBAT0 PP = 01 (read only, PEM Table 7-10): a store is a DSI with DSISR[4] | DSISR[6].
    let mut m = machine(&[d_form(32, 5, 3, 0), d_form(36, 5, 3, 0)]);
    m.cpu.dbat[1] = 1;
    m.cpu.gpr[3] = 0x8010_0000;
    m.steps(2);
    assert_eq!((m.cpu.pc, m.cpu.dsisr, m.cpu.dar), (vector::DSI, 0x0A00_0000, 0x8010_0000));
    assert_eq!(m.cpu.srr0, ORG + 4);
}

#[test]
fn instruction_fetch_through_the_page_table() {
    // Branch to EA 00006000h, mapped to the physical page at 00200000h holding `li r7,9`. Then
    // the same with the segment's N bit: ISI with SRR1[3]; and an unmapped page: SRR1[1].
    let b_abs = |target: u32| (18 << 26) | (target & 0x03FF_FFFC) | 2;
    let mut m = paged(&[b_abs(0x6000)], VSID);
    map_page(&mut m.bus, 0x0000_6000, 0x0020_0000, 2, false, 1);
    m.bus.ram_write32(0x0020_0000, addi(7, 0, 9));
    m.steps(2);
    assert_eq!((m.cpu.gpr[7], m.cpu.pc), (9, 0x6004));

    let mut m = paged(&[b_abs(0x6000)], VSID | (1 << 28));
    map_page(&mut m.bus, 0x0000_6000, 0x0020_0000, 2, false, 1);
    m.steps(2);
    assert_eq!(m.cpu.pc, vector::ISI);
    assert_eq!((m.cpu.srr0, m.cpu.srr1 & 0x7800_0000), (0x6000, 0x1000_0000));

    let mut m = paged(&[b_abs(0x7000)], VSID);
    m.steps(2);
    assert_eq!((m.cpu.pc, m.cpu.srr1 & 0x7800_0000), (vector::ISI, 0x4000_0000));
}

#[test]
fn locked_cache_dma() {
    // Gekko manual 9.3.1: mtspr DMAU, DMAL (T = 1) moves cache lines between memory and the
    // locked cache; LD = 1 loads. Two lines in (len 2), then the same two lines out elsewhere.
    use crate::bus::LOCKED_BASE;
    use crate::cpu::interp::{HID2_DCMERR, HID2_LCE};
    let prog = [mtspr(922, 3), mtspr(923, 4), mtspr(922, 5), mtspr(923, 6), mtspr(923, 7)];
    let mut m = machine(&prog);
    m.cpu.hid2 = HID2_LCE;
    for i in 0..64u32 {
        m.bus.ram[0x1000 + i as usize] = i as u8 ^ 0x5A;
    }
    m.cpu.gpr[3] = 0x0000_1000;
    m.cpu.gpr[4] = (LOCKED_BASE + 0x40) | (1 << 4) | (2 << 2) | 2;
    m.cpu.gpr[5] = 0x0000_2000;
    m.cpu.gpr[6] = (LOCKED_BASE + 0x40) | (2 << 2) | 2;
    // A store from outside the locked cache: a look-up miss, nothing moves.
    m.cpu.gpr[7] = 0x8000_0000 | (1 << 2) | 2;
    m.steps(2);
    assert_eq!(&m.bus.locked[0x40..0x80], &m.bus.ram[0x1000..0x1040]);
    assert_eq!(m.cpu.dmal & 2, 0, "T clears once the command is taken");
    m.steps(2);
    assert_eq!(&m.bus.ram[0x2000..0x2040], &m.bus.ram[0x1000..0x1040]);
    assert_eq!(m.cpu.hid2 & HID2_DCMERR, 0);
    m.steps(1);
    assert_ne!(m.cpu.hid2 & HID2_DCMERR, 0);

    // HID2[LCE] = 0: the command is ignored and T forced to 0 (Gekko manual 2.1.2.8).
    let mut m = machine(&prog[..2]);
    m.bus.ram[0x1000] = 0xAA;
    m.cpu.gpr[3] = 0x1000;
    m.cpu.gpr[4] = LOCKED_BASE | (1 << 4) | (1 << 2) | 2;
    m.steps(2);
    assert_eq!((m.bus.locked[0], m.cpu.dmal & 3), (0, 0));

    // A length of 0 is 128 lines: 4 KB.
    let mut m = machine(&prog[..2]);
    m.cpu.hid2 = HID2_LCE;
    m.bus.ram[0x10000..0x11000].fill(0xC3);
    m.cpu.gpr[3] = 0x10000;
    m.cpu.gpr[4] = LOCKED_BASE | (1 << 4) | 2;
    m.steps(2);
    assert!(m.bus.locked[..0x1000].iter().all(|&b| b == 0xC3));
    assert_eq!(m.bus.locked[0x1000], 0);
}

#[test]
fn alignment_exceptions() {
    // Gekko manual 4.5.6 lists the cases; PEM Table 6-12 the DAR/DSISR, checked against
    // Table 6-13's codes (lwzu 00 1 0000, lwzux 11 1 0000, stwx 11 0 0010).
    let check = |op: u32, ea: u32, dsisr: u32| {
        let mut m = machine(&[op]);
        m.cpu.gpr[3] = ea;
        m.cpu.gpr[4] = 0;
        m.cpu.gpr[7] = 0x1111_1111;
        m.steps(1);
        assert_eq!(m.cpu.pc, vector::ALIGNMENT, "{op:08x}");
        assert_eq!((m.cpu.srr0, m.cpu.dar, m.cpu.dsisr), (ORG, ea, dsisr), "{op:08x}");
        assert_eq!(m.cpu.gpr[3], ea, "no update");
        assert_eq!(m.cpu.gpr[7], 0x1111_1111, "no load");
        m
    };
    let rd_ra = |rd: u32, ra: u32| (rd << 5) | ra;
    // lfd f7,0(r3) (D form 50 = 110010: bit 5 = 0, bits 1-4 = 1001)
    check(d_form(50, 7, 3, 0), 0x8010_0002, (0b00_0_1001 << 10) | rd_ra(7, 3));
    // lwzu-style update FP: lfsu f7,0(r3) (49 = 110001: bit 5 = 1, bits 1-4 = 1000)
    check(d_form(49, 7, 3, 0), 0x8010_0001, (0b00_1_1000 << 10) | rd_ra(7, 3));
    // lmw r7,0(r3) (46 = 101110)
    check(d_form(46, 7, 3, 0), 0x8010_0002, (0b00_0_0111 << 10) | rd_ra(7, 3));
    // stmw (47)
    check(d_form(47, 7, 3, 0), 0x8010_0002, (0b00_1_0111 << 10) | rd_ra(7, 3));
    // lwarx r7,r3,r4 (xo 20): 00 0 0000
    check(x_form(7, 3, 4, 20, false), 0x8010_0001, rd_ra(7, 3));
    // stwcx. (xo 150 = 0010010110) -> 10 0 0010
    check(x_form(7, 3, 4, 150, true), 0x8010_0003, (0b10_0_0010 << 10) | rd_ra(7, 3));
    // stfdx f7,r3,r4 (xo 727 = 1011010111) -> 11 0 1011
    check(x_form(7, 3, 4, 727, false), 0x8010_0006, (0b11_0_1011 << 10) | rd_ra(7, 3));

    // Integer accesses may be misaligned (Gekko manual 2.3.4.3.7): no exception.
    let mut m = machine(&[d_form(32, 7, 3, 0)]);
    m.bus.ram_write32(0x0010_0000, 0x0011_2233);
    m.bus.ram_write32(0x0010_0004, 0x4455_6677);
    m.cpu.gpr[3] = 0x8010_0001;
    m.steps(1);
    assert_eq!(m.cpu.gpr[7], 0x1122_3344);
    // An aligned word FP load is fine.
    let mut m = machine(&[d_form(48, 7, 3, 0)]);
    m.cpu.gpr[3] = 0x8010_0004;
    m.steps(1);
    assert_eq!(m.cpu.pc, ORG + 4);
}

#[test]
fn dcbz_needs_a_cached_page() {
    // dcbz in cached memory zeroes the block; with HID0[DCE] off, or in the uncached
    // C0000000h block (WIMG I = 1), it is an alignment exception (Gekko manual 4.5.6).
    let dcbz = x_form(0, 0, 3, 1014, false);
    let mut m = machine(&[dcbz]);
    m.bus.ram[0x0010_0000..0x0010_0040].fill(0xEE);
    m.cpu.gpr[3] = 0x8010_0024;
    m.steps(1);
    assert!(m.bus.ram[0x0010_0020..0x0010_0040].iter().all(|&b| b == 0));
    assert_eq!(m.bus.ram[0x0010_001F], 0xEE);

    let mut m = machine(&[dcbz]);
    m.cpu.gpr[3] = 0xC010_0024;
    m.steps(1);
    assert_eq!((m.cpu.pc, m.cpu.dar), (vector::ALIGNMENT, 0xC010_0024));
    // X form xo 1014 = 1111110110: 10 1 1111, and rA = 0.
    assert_eq!(m.cpu.dsisr, 0b10_1_1111 << 10);

    let mut m = machine(&[dcbz]);
    m.cpu.hid0 = 0;
    m.cpu.gpr[3] = 0x8010_0000;
    m.steps(1);
    assert_eq!(m.cpu.pc, vector::ALIGNMENT);
}

#[test]
fn decrementer_interrupt() {
    // mtdec r3 ; then spin. With EE on, the exception arrives once DEC passes zero.
    let spin = 18 << 26; // b .
    let mut m = machine(&[mtspr(22, 3), spin]);
    m.bus.ram_write32(0x900, spin);
    m.cpu.msr |= msr::EE;
    m.cpu.gpr[3] = 10;
    m.steps(1);
    assert_eq!(m.cpu.decrementer(), 10);
    m.steps((11 * TB_DIVIDER) as usize + 1);
    assert_eq!(m.cpu.pc, vector::DECREMENTER);
    assert_eq!(m.cpu.srr0, ORG + 4);
}

#[test]
fn time_base_and_pvr() {
    let mftb = |rt: u32, tbr: u32| (31 << 26) | (rt << 21) | ((tbr & 0x1F) << 16) | ((tbr >> 5) << 11) | (371 << 1);
    let mut m = machine(&[mtspr(284, 3), mtspr(285, 4), mftb(5, 268), mftb(6, 269), mfspr(7, 287)]);
    m.cpu.gpr[3] = 0xFFFF_FFF0;
    m.cpu.gpr[4] = 7;
    m.steps(5);
    assert_eq!(m.cpu.gpr[6], 7);
    assert!(m.cpu.gpr[5] >= 0xFFFF_FFF0);
    assert_eq!(m.cpu.gpr[7], PVR);
}

#[test]
fn reservations() {
    // lwarx r4,0,r3 ; stwcx. r5,0,r3 (succeeds) ; stwcx. r5,0,r3 (fails: reservation gone)
    let c = run(&[x_form(4, 0, 3, 20, false), x_form(5, 0, 3, 150, true)], |c| {
        c.gpr[3] = 0x8030_0000;
        c.gpr[5] = 42;
    });
    assert_eq!(c.cr_field(0) & 2, 2);
    let c2 = run(&[x_form(5, 0, 3, 150, true)], |c| c.gpr[3] = 0x8030_0000);
    assert_eq!(c2.cr_field(0) & 2, 0);
}

/// M6's idle fast path (fast.rs): a loop spinning on a RAM flag, released by a decrementer
/// handler that sets it. `run_fast` skips the spin and still takes the interrupt on the same
/// cycle and instruction as `run`, leaving the same machine.
#[test]
fn run_fast_skips_an_idle_loop_exactly() {
    let program = [
        mtspr(22, 3),                                 // mtdec r3
        d_form(32, 0, 4, 0),                          // head: lwz r0,0(r4)
        d_form(10, 0, 0, 0),                          // cmplwi r0,0
        (16 << 26) | (12 << 21) | (2 << 16) | 0xFFF8, // beq head
        addi(5, 5, 1),                                // released
        18 << 26,                                     // b .
    ];
    let handler = [addi(6, 0, 1), d_form(36, 6, 7, 0), (19 << 26) | (50 << 1)]; // li r6,1; stw r6,0(r7); rfi
    // Bus::now too: it is state, and the devices read it.
    let key = |m: &Machine| {
        let c = &m.cpu;
        (c.pc, c.cycles, c.gpr, c.cr, c.msr, c.srr0, c.srr1, c.decrementer(), c.exception_log.clone(), m.bus.now)
    };
    // From power-on to a stop inside the skipped stretch at each phase of the loop (so one of
    // them ends a skip exactly on the stop), then to after the loop ends.
    for until in [5_000, 5_001, 5_002, 30_000] {
        let runs = [false, true].map(|fast| {
            let mut m = machine(&program);
            for (i, w) in handler.iter().enumerate() {
                m.bus.ram_write32(0x900 + 4 * i as u32, *w);
            }
            m.cpu.msr |= msr::EE;
            m.cpu.gpr[3] = 1000;
            m.cpu.gpr[4] = 0x8020_0000;
            m.cpu.gpr[7] = 0x0020_0000;
            m.cpu.exception_log = Some(Box::default());
            let mut f = Fast::default();
            f.check = true;
            if fast {
                m.cpu.run_fast(&mut m.bus, until, &mut f).unwrap();
            } else {
                m.cpu.run(&mut m.bus, until).unwrap();
            }
            (m, f)
        });
        let [(a, _), (b, f)] = &runs;
        assert_eq!(key(a), key(b), "stopped at {until}");
        if until == 30_000 {
            assert_eq!(a.cpu.gpr[5], 1, "the loop ended");
            assert_eq!(f.idle_seen, vec![ORG + 4]);
            assert!(f.skipped > 10_000, "skipped {}", f.skipped);
        }
    }
}

/// A loop that chases a pointer (its load's base is what it loads) is not idle-shaped: each
/// iteration differs, so it is never skipped.
#[test]
fn run_fast_does_not_skip_a_loop_that_changes() {
    let program = [
        d_form(32, 4, 4, 0),                         // head: lwz r4,0(r4)
        d_form(11, 0, 4, 0),                         // cmpwi r4,0
        (16 << 26) | (4 << 21) | (2 << 16) | 0xFFF8, // bne head
        18 << 26,
    ];
    let mut m = machine(&program);
    // A ring of two words pointing at each other: it never ends.
    m.bus.ram_write32(0x0020_0000, 0x8020_0004);
    m.bus.ram_write32(0x0020_0004, 0x8020_0000);
    m.cpu.gpr[4] = 0x8020_0000;
    let mut f = Fast::default();
    m.cpu.run_fast(&mut m.bus, 5_000, &mut f).unwrap();
    assert!(f.idle_seen.is_empty());
    assert_eq!(m.cpu.cycles, 5_000);
}

// ---- the fetch-line cache (docs/M6-ICACHE.md): every event that must empty or bypass it ------

fn mtmsr(rs: u32) -> u32 {
    x_form(rs, 0, 0, 146, false)
}

const RFI: u32 = (19 << 26) | (50 << 1);

/// mtspr IBAT inside the line being executed: the next instruction of the same line is fetched
/// through the new BAT.
#[test]
fn the_fetch_line_follows_an_ibat_write() {
    let mut m = machine(&[mtspr(528, 5), mtspr(529, 4), addi(3, 0, 1)]);
    m.bus.ram_write32(0x10_3108, addi(3, 0, 2));
    // IBAT0 shrinks to 128 KB (the same mapping for this line), then moves to 100000h.
    m.cpu.gpr[5] = 0x8000_0002;
    m.cpu.gpr[4] = 0x0010_0002;
    m.steps(3);
    assert_eq!(m.cpu.gpr[3], 2);
}

/// mtmsr turning translation on inside a real-mode line: the cache is keyed by MSR[IR].
#[test]
fn the_fetch_line_follows_mtmsr() {
    let mut m = machine(&[mtmsr(6), addi(3, 0, 1)]);
    m.bus.ram_write32(0x10_3104, addi(3, 0, 2));
    // IBAT1: EA 0-1FFFFh onto 100000h.
    m.cpu.ibat[2] = 0x0000_0002;
    m.cpu.ibat[3] = 0x0010_0002;
    m.cpu.msr &= !msr::IR;
    m.cpu.pc = 0x3100;
    m.cpu.gpr[6] = m.cpu.msr | msr::IR;
    m.steps(2);
    assert_eq!(m.cpu.gpr[3], 2);
}

/// rfi into user mode within the same line: the cache is keyed by MSR[PR] (IBAT0 is valid for
/// the supervisor only, IBAT1 for the user, onto another page).
#[test]
fn the_fetch_line_follows_rfi() {
    let mut m = machine(&[RFI, 0x6000_0000, addi(3, 0, 1)]);
    m.bus.ram_write32(0x10_3108, addi(3, 0, 2));
    m.cpu.ibat[0] = 0x8000_1FFE;
    m.cpu.ibat[2] = 0x8000_0001;
    m.cpu.ibat[3] = 0x0010_0002;
    m.cpu.srr0 = ORG + 8;
    m.cpu.srr1 = m.cpu.msr | msr::PR;
    m.steps(2);
    assert_eq!(m.cpu.gpr[3], 2);
}

/// An exception whose vector is the line being executed under translation: the handler is
/// fetched in real mode.
#[test]
fn the_fetch_line_follows_an_exception() {
    let mut m = machine(&[]);
    // IBAT1: EA 0-1FFFFh onto 100000h; `sc` there, the handler at C00h in real mode.
    m.cpu.ibat[2] = 0x0000_0002;
    m.cpu.ibat[3] = 0x0010_0002;
    m.bus.ram_write32(0x10_0C00, (17 << 26) | 2);
    m.bus.ram_write32(0xC00, addi(3, 0, 7));
    m.cpu.msr &= !msr::IP;
    m.cpu.pc = 0xC00;
    m.steps(2);
    assert_eq!(m.cpu.gpr[3], 7);
}

/// SR and HID0 writes and icbi do not change a BAT or real-mode translation, but each empties the
/// cache (the instruction cache model will need it).
#[test]
fn the_fetch_line_is_emptied_by_sr_hid0_and_icbi() {
    let mtsr = (31 << 26) | (5 << 21) | (3 << 16) | (210 << 1);
    let icbi = x_form(0, 0, 4, 982, false);
    for event in [mtsr, mtspr(1008, 6), icbi] {
        let mut m = machine(&[addi(3, 0, 1), event, addi(3, 0, 2)]);
        m.cpu.gpr[4] = ORG;
        m.cpu.gpr[5] = m.cpu.sr[3];
        m.cpu.gpr[6] = m.cpu.hid0;
        m.steps(1);
        assert!(!m.cpu.fetch_line_is_empty(), "{event:08x}: the line is cached");
        m.steps(1);
        assert!(m.cpu.fetch_line_is_empty(), "{event:08x} empties it");
        m.steps(1);
        assert_eq!(m.cpu.gpr[3], 2);
    }
}

/// A page-table fetch never enters the cache.
#[test]
fn a_page_table_fetch_is_not_cached() {
    let mut m = machine(&[addi(3, 0, 1)]);
    m.cpu.ibat = [0; 8];
    m.steps(1);
    assert!(m.cpu.fetch_line_is_empty());
}

/// The line before is remembered too: an IBAT write must forget it as well. Start in line A,
/// branch back into line B (A becomes the line before), and let B's last instruction remap the
/// IBAT so execution falls through into A, which must be fetched through the new mapping.
#[test]
fn the_line_before_follows_an_ibat_write() {
    let nop = 0x6000_0000;
    let b_back = (18 << 26) | (-8i32 as u32 & 0x03FF_FFFC);
    let mut m = machine(&[nop, nop, nop, nop, nop, nop, nop, mtspr(529, 4), b_back]);
    m.bus.ram_write32(0x10_3120, addi(3, 0, 2));
    // IBAT0 as a 128 KB block onto 0, so one IBAT0L write moves it to 100000h.
    m.cpu.ibat[0] = 0x8000_0002;
    m.cpu.ibat[1] = 0x0000_0002;
    m.cpu.gpr[4] = 0x0010_0002;
    m.cpu.pc = ORG + 0x20;
    m.steps(4);
    assert_eq!(m.cpu.gpr[3], 2);
}
