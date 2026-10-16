//! The PowerPC-specific half of the FPU, which TestFloat does not see: the NaN rules, the FPSCR,
//! enabled exceptions, non-IEEE mode, and the Gekko's paired singles and quantized loads and
//! stores. Each expectation cites the manual it comes from.

use super::fpu::fpscr::*;
use super::interp::HID2_PSE;
use super::*;

const FADD: u32 = (63 << 26) | (21 << 1);
const FADDS: u32 = (59 << 26) | (21 << 1);
const FMADD: u32 = (63 << 26) | (29 << 1);
const FDIV: u32 = (63 << 26) | (18 << 1);

fn a_form(base: u32, d: u32, a: u32, b: u32, c: u32) -> u32 {
    base | (d << 21) | (a << 16) | (b << 11) | (c << 6)
}

fn rig() -> (Cpu, Bus) {
    let mut cpu = Cpu::new();
    cpu.msr = msr::FP | msr::ME;
    cpu.pc = 0x1000;
    (cpu, Bus::new())
}

fn run(cpu: &mut Cpu, bus: &mut Bus, op: u32) {
    cpu.pc = 0x1000;
    cpu.execute_one(bus, op).unwrap();
}

fn d(x: f64) -> u64 {
    x.to_bits()
}

const QNAN_A: u64 = 0x7FF8_0000_0000_1234;
const SNAN_B: u64 = 0x7FF0_0000_0000_5678;
const QNAN_C: u64 = 0xFFF8_0000_DEAD_0000;

#[test]
fn nan_priority_is_a_then_b_then_c() {
    // PEM 3.3.1.7: frA's NaN wins, then frB's, then frC's.
    let (mut c, mut b) = rig();
    c.ps0[1] = QNAN_A;
    c.ps0[2] = SNAN_B;
    c.ps0[3] = QNAN_C;
    run(&mut c, &mut b, a_form(FMADD, 4, 1, 2, 3));
    assert_eq!(c.ps0[4], QNAN_A);
    // frB's SNaN still signals.
    assert_ne!(c.fpscr & (1 << 24), 0, "VXSNAN");
    assert_ne!(c.fpscr & VX, 0);
    c.ps0[1] = d(1.0);
    c.fpscr = 0;
    run(&mut c, &mut b, a_form(FMADD, 4, 1, 2, 3));
    // An SNaN result is quieted.
    assert_eq!(c.ps0[4], SNAN_B | 0x0008_0000_0000_0000);
    c.ps0[2] = d(1.0);
    run(&mut c, &mut b, a_form(FMADD, 4, 1, 2, 3));
    assert_eq!(c.ps0[4], QNAN_C);
}

#[test]
fn single_results_drop_the_low_29_bits_of_a_nan() {
    // PEM 3.3.4: a single-precision result has its low 29 fraction bits zero.
    let (mut c, mut b) = rig();
    c.ps0[1] = 0x7FF8_0000_1FFF_FFFF;
    c.ps0[2] = d(1.0);
    run(&mut c, &mut b, a_form(FADDS, 4, 1, 2, 0));
    assert_eq!(c.ps0[4], 0x7FF8_0000_0000_0000);
}

#[test]
fn generated_nan_and_invalid_kinds() {
    // inf - inf: VXISI and the generated QNaN 7FF8000000000000 (PEM Figure 3-17).
    let (mut c, mut b) = rig();
    c.ps0[1] = d(f64::INFINITY);
    c.ps0[2] = d(f64::NEG_INFINITY);
    run(&mut c, &mut b, a_form(FADD, 4, 1, 2, 0));
    assert_eq!(c.ps0[4], 0x7FF8_0000_0000_0000);
    assert_ne!(c.fpscr & (1 << 23), 0, "VXISI");
    assert_eq!(c.fpscr & FPRF, 0b10001 << 12, "FPRF = QNaN");
    assert_ne!(c.fpscr & FX, 0);
    // 0/0 is VXZDZ; x/0 is ZX with a signed infinity.
    c.fpscr = 0;
    c.ps0[1] = d(-3.0);
    c.ps0[2] = d(0.0);
    run(&mut c, &mut b, a_form(FDIV, 4, 1, 2, 0));
    assert_eq!(c.ps0[4], d(f64::NEG_INFINITY));
    assert_ne!(c.fpscr & ZX, 0);
    assert_eq!(c.fpscr & FPRF, 0b01001 << 12, "FPRF = -infinity");
}

#[test]
fn enabled_invalid_leaves_the_target_alone() {
    // PEM table 3-12: with VE set, frD is unchanged, FR/FI cleared, FEX set.
    let (mut c, mut b) = rig();
    c.fpscr = VE | FI | FR;
    c.ps0[1] = d(f64::INFINITY);
    c.ps0[2] = d(f64::NEG_INFINITY);
    c.ps0[4] = d(42.0);
    run(&mut c, &mut b, a_form(FADD, 4, 1, 2, 0));
    assert_eq!(c.ps0[4], d(42.0));
    assert_eq!(c.fpscr & (FI | FR), 0);
    assert_ne!(c.fpscr & FEX, 0);
    // MSR[FE0/FE1] = 00: no exception (ignore mode).
    assert_eq!(c.pc, 0x1004);
}

#[test]
fn enabled_exception_with_fe_bits_is_a_program_exception() {
    // PEM 3.3.6 / 6.4.7: FEX with MSR[FE0|FE1] invokes the program handler, SRR1 bit 11.
    let (mut c, mut b) = rig();
    c.msr |= msr::FE0 | msr::FE1;
    c.fpscr = ZE;
    c.ps0[1] = d(1.0);
    c.ps0[2] = d(0.0);
    run(&mut c, &mut b, a_form(FDIV, 4, 1, 2, 0));
    assert_eq!(c.pc, vector::PROGRAM);
    assert_eq!(c.srr0, 0x1000);
    assert_ne!(c.srr1 & program::FP, 0);
}

#[test]
fn record_form_copies_fpscr_into_cr1() {
    let (mut c, mut b) = rig();
    c.ps0[1] = d(1.0);
    c.ps0[2] = d(3.0);
    run(&mut c, &mut b, a_form(FDIV, 4, 1, 2, 0) | 1);
    // 1/3 is inexact: FX set (XX went 0 -> 1); CR1 = FX FEX VX OX = 1000.
    assert_eq!(c.cr_field(1), 0b1000);
    assert_eq!(c.fpscr & FPRF, 0b00100 << 12, "+normal");
    assert_ne!(c.fpscr & FI, 0);
}

#[test]
fn fsel_and_moves() {
    let (mut c, mut b) = rig();
    let fsel = (63 << 26) | (23 << 1);
    c.ps0[2] = d(2.0);
    c.ps0[3] = d(3.0);
    for (a, want) in [(d(-0.0), 3.0), (d(1.0), 3.0), (d(-1.0), 2.0), (QNAN_A, 2.0)] {
        c.ps0[1] = a;
        run(&mut c, &mut b, a_form(fsel, 4, 1, 2, 3));
        assert_eq!(c.ps0[4], d(want));
    }
    // fneg / fabs / fnabs / fmr flip bits, NaNs included.
    let x = |xo: u32| (63 << 26) | (4 << 21) | (2 << 11) | (xo << 1);
    c.ps0[2] = QNAN_C;
    run(&mut c, &mut b, x(264));
    assert_eq!(c.ps0[4], QNAN_C & !(1 << 63));
    run(&mut c, &mut b, x(40));
    assert_eq!(c.ps0[4], QNAN_C ^ (1 << 63));
}

#[test]
fn fpscr_moves() {
    let (mut c, mut b) = rig();
    let x = |xo: u32| (63 << 26) | (xo << 1);
    // mtfsfi 7,3 (RN = round toward -inf), then mtfsb1 31 (XE)... read back with mffs.
    run(&mut c, &mut b, x(134) | (7 << 23) | (3 << 12));
    assert_eq!(c.fpscr & 3, 3);
    run(&mut c, &mut b, x(38) | (28 << 21));
    assert_ne!(c.fpscr & XE, 0);
    run(&mut c, &mut b, x(583) | (5 << 21));
    assert_eq!(c.ps0[5] as u32, c.fpscr);
    // mtfsf 0xFF from f6: FEX and VX are not set explicitly.
    c.ps0[6] = (FEX | VX | OX | OE) as u64;
    run(&mut c, &mut b, x(711) | (0xFF << 17) | (6 << 11));
    assert_eq!(c.fpscr & (FEX | VX | OX | OE), FEX | OX | OE, "FEX follows OX & OE");
    // mcrfs cr2, field 0: copies FX FEX VX OX (FX came from the source, clear) and clears the
    // exception bits FX and OX, which drops FEX with it.
    run(&mut c, &mut b, x(64) | (2 << 23) | (0 << 18));
    assert_eq!(c.cr_field(2), 0b0101);
    assert_eq!(c.fpscr & (FX | OX | FEX), 0);
}

#[test]
fn convert_to_integer() {
    let (mut c, mut b) = rig();
    let fctiw = (63 << 26) | (4 << 21) | (2 << 11) | (14 << 1);
    let fctiwz = (63 << 26) | (4 << 21) | (2 << 11) | (15 << 1);
    c.ps0[2] = d(-2.5);
    run(&mut c, &mut b, fctiw);
    assert_eq!(c.ps0[4] as u32 as i32, -2); // round to nearest even
    run(&mut c, &mut b, fctiwz);
    assert_eq!(c.ps0[4] as u32 as i32, -2);
    c.ps0[2] = d(3e10);
    run(&mut c, &mut b, fctiw);
    assert_eq!(c.ps0[4] as u32, 0x7FFF_FFFF); // PEM table 3-12
    assert_ne!(c.fpscr & (1 << 8), 0, "VXCVI");
    c.ps0[2] = QNAN_A;
    run(&mut c, &mut b, fctiw);
    assert_eq!(c.ps0[4] as u32, 0x8000_0000);
}

#[test]
fn compare_ordered_sets_vxvc() {
    let (mut c, mut b) = rig();
    let fcmpo = (63 << 26) | (3 << 23) | (1 << 16) | (2 << 11) | (32 << 1);
    c.ps0[1] = QNAN_A;
    c.ps0[2] = d(1.0);
    run(&mut c, &mut b, fcmpo);
    assert_eq!(c.cr_field(3), 0b0001);
    assert_ne!(c.fpscr & (1 << 19), 0, "VXVC");
    assert_eq!(c.fpscr & FPCC, 0b0001 << 12);
}

#[test]
fn non_ieee_mode_flushes_denormals() {
    // Gekko manual tables 2-21/2-22: NI zeroes denormal operands and results.
    let (mut c, mut b) = rig();
    c.fpscr = NI;
    c.ps0[1] = 1; // the smallest double denormal
    c.ps0[2] = d(0.0);
    run(&mut c, &mut b, a_form(FADD, 4, 1, 2, 0));
    assert_eq!(c.ps0[4], 0);
    c.fpscr = 0;
    run(&mut c, &mut b, a_form(FADD, 4, 1, 2, 0));
    assert_eq!(c.ps0[4], 1);
}

#[test]
fn single_ops_replicate_into_ps1_in_paired_single_mode() {
    // Gekko manual 2.2: with HID2[PSE], ps1 is duplicated from the ps0 result.
    let (mut c, mut b) = rig();
    c.hid2 = HID2_PSE;
    c.ps0[1] = d(1.5);
    c.ps0[2] = d(2.25);
    run(&mut c, &mut b, a_form(FADDS, 4, 1, 2, 0));
    assert_eq!((c.ps0[4], c.ps1[4]), (d(3.75), d(3.75)));
    // A double instruction leaves ps1 alone (our choice).
    c.ps1[4] = d(9.0);
    run(&mut c, &mut b, a_form(FADD, 4, 1, 2, 0));
    assert_eq!(c.ps1[4], d(9.0));
}

#[test]
fn paired_single_arithmetic() {
    let (mut c, mut b) = rig();
    c.hid2 = HID2_PSE;
    let ps = |xo: u32| (4 << 26) | (xo << 1);
    let (fa, fb, fc) = (1, 2, 3);
    c.ps0[fa] = d(2.0);
    c.ps1[fa] = d(3.0);
    c.ps0[fb] = d(10.0);
    c.ps1[fb] = d(20.0);
    c.ps0[fc] = d(5.0);
    c.ps1[fc] = d(7.0);
    let check = |c: &mut Cpu, b: &mut Bus, xo: u32, want: (f64, f64)| {
        run(c, b, a_form(ps(xo), 4, 1, 2, 3));
        assert_eq!((f64::from_bits(c.ps0[4]), f64::from_bits(c.ps1[4])), want, "xo {xo}");
    };
    check(&mut c, &mut b, 21, (12.0, 23.0)); // ps_add
    check(&mut c, &mut b, 25, (10.0, 21.0)); // ps_mul: A*C
    check(&mut c, &mut b, 12, (10.0, 15.0)); // ps_muls0: A0*C0, A1*C0
    check(&mut c, &mut b, 13, (14.0, 21.0)); // ps_muls1: A0*C1, A1*C1
    check(&mut c, &mut b, 29, (20.0, 41.0)); // ps_madd: A*C+B
    check(&mut c, &mut b, 14, (20.0, 35.0)); // ps_madds0: A0*C0+B0, A1*C0+B1
    check(&mut c, &mut b, 15, (24.0, 41.0)); // ps_madds1: A0*C1+B0, A1*C1+B1
    check(&mut c, &mut b, 10, (22.0, 7.0)); // ps_sum0: A0+B1, C1
    check(&mut c, &mut b, 11, (5.0, 22.0)); // ps_sum1: C0, A0+B1
    check(&mut c, &mut b, 31, (-20.0, -41.0)); // ps_nmadd
    // The merges move halves as they are.
    let merge = |xo: u32| (4 << 26) | (4 << 21) | (1 << 16) | (2 << 11) | (xo << 1);
    for (xo, want) in [(528, (2.0, 10.0)), (560, (2.0, 20.0)), (592, (3.0, 10.0)), (624, (3.0, 20.0))] {
        run(&mut c, &mut b, merge(xo));
        assert_eq!((f64::from_bits(c.ps0[4]), f64::from_bits(c.ps1[4])), want, "merge {xo}");
    }
}

#[test]
fn paired_singles_need_pse() {
    let (mut c, mut b) = rig();
    run(&mut c, &mut b, a_form((4 << 26) | (21 << 1), 4, 1, 2, 0));
    assert_eq!(c.pc, vector::PROGRAM);
    assert_ne!(c.srr1 & program::ILLEGAL, 0);
}

#[test]
fn quantized_loads_and_stores() {
    // Gekko manual 2.3.4.3.12: F = I * 2^-S on load; I = trunc(F * 2^S), clamped, on store.
    let (mut c, mut b) = rig();
    super::super::boot::ipl_cpu_state(&mut c);
    c.hid2 = HID2_PSE | 0x8000_0000; // PSE, LSQE
    // GQR1: load type s16 scale 4, store type u8 scale 2.
    c.gqr[1] = (4 << 24) | (7 << 16) | (2 << 8) | 4;
    let addr = 0x8010_0000u32;
    b.ram_write32(addr & 0x01FF_FFFF, 0xFFF0_0040); // -16, 64
    c.gpr[3] = addr;
    // psq_l f5, 0(r3), W=0, I=1
    let psq_l = (56 << 26) | (5 << 21) | (3 << 16) | (1 << 12);
    run(&mut c, &mut b, psq_l);
    assert_eq!((f64::from_bits(c.ps0[5]), f64::from_bits(c.ps1[5])), (-1.0, 4.0));
    // W=1: ps1 = 1.0
    run(&mut c, &mut b, psq_l | (1 << 15));
    assert_eq!(f64::from_bits(c.ps1[5]), 1.0);
    // psq_st: (-1.0 * 4 -> clamps to 0 for u8), (70.9 * 4 = 283.6 -> 255)
    c.ps0[6] = d(-1.0);
    c.ps1[6] = d(70.9);
    let psq_st = (60 << 26) | (6 << 21) | (3 << 16) | (1 << 12) | 0x10;
    run(&mut c, &mut b, psq_st);
    let pa = (addr + 0x10) & 0x01FF_FFFF;
    assert_eq!((b.ram[pa as usize], b.ram[pa as usize + 1]), (0, 255));
    // NaN stores as the positive limit; -inf as the negative.
    c.gqr[2] = 7; // store s16, scale 0
    c.ps0[6] = QNAN_A;
    c.ps1[6] = d(f64::NEG_INFINITY);
    run(&mut c, &mut b, (60 << 26) | (6 << 21) | (3 << 16) | (2 << 12) | 0x20);
    let pa = (addr + 0x20) & 0x01FF_FFFF;
    assert_eq!(b.ram_read32(pa), 0x7FFF_8000);
}

#[test]
fn reciprocal_estimate_specials() {
    // Gekko manual 12, fres: +-0 -> +-inf with ZX; +-inf -> +-0; within 1/4096 otherwise.
    let (mut c, mut b) = rig();
    let fres = (59 << 26) | (4 << 21) | (2 << 11) | (24 << 1);
    c.ps0[2] = d(-0.0);
    run(&mut c, &mut b, fres);
    assert_eq!(c.ps0[4], d(f64::NEG_INFINITY));
    assert_ne!(c.fpscr & ZX, 0);
    c.ps0[2] = d(f64::INFINITY);
    run(&mut c, &mut b, fres);
    assert_eq!(c.ps0[4], 0);
    for x in [3.0f64, 0.7, 1234.5, -9.25] {
        c.ps0[2] = d(x);
        run(&mut c, &mut b, fres);
        let e = f64::from_bits(c.ps0[4]);
        assert!(((e - 1.0 / x) / (1.0 / x)).abs() < 1.0 / 4096.0, "{x}: {e}");
    }
    let frsqrte = (63 << 26) | (4 << 21) | (2 << 11) | (26 << 1);
    c.ps0[2] = d(-4.0);
    c.fpscr = 0;
    run(&mut c, &mut b, frsqrte);
    assert_eq!(c.ps0[4], 0x7FF8_0000_0000_0000);
    assert_ne!(c.fpscr & (1 << 9), 0, "VXSQRT");
}

#[test]
fn fsqrt_is_illegal_on_the_gekko() {
    // Gekko manual 2.3.1.2: fsqrt and fsqrts are not supported.
    for primary in [63, 59] {
        let (mut c, mut b) = rig();
        run(&mut c, &mut b, (primary << 26) | (4 << 21) | (2 << 11) | (22 << 1));
        assert_eq!(c.pc, vector::PROGRAM);
        assert_ne!(c.srr1 & program::ILLEGAL, 0);
    }
}

#[test]
fn psq_alignment_depends_on_the_gqr_type() {
    // Gekko manual 4.5.6, note: a misaligned psq access is an alignment exception for type 0
    // (float) and not for the integer types 4-7.
    let (mut c, mut b) = rig();
    c.hid2 = HID2_PSE | 0x8000_0000;
    c.gqr[1] = 7 << 16; // load s16
    c.gpr[3] = 0x2002;
    let psq_l = |i: u32| (56 << 26) | (5 << 21) | (3 << 16) | (i << 12);
    run(&mut c, &mut b, psq_l(1));
    assert_eq!(c.pc, 0x1004);
    run(&mut c, &mut b, psq_l(0)); // GQR0 = 0: float
    assert_eq!((c.pc, c.dar), (vector::ALIGNMENT, 0x2002));
    // D form 56 = 111000: bit 5 = 0, bits 1-4 = 1100; frD 5, rA 3.
    assert_eq!(c.dsisr, (0b00_0_1100 << 10) | (5 << 5) | 3);
}
