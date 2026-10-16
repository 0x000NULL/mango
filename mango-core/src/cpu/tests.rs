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
    assert_eq!(m.cpu.dar, 0x4000_0000);
    assert_eq!(m.cpu.gpr[4], 0);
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
