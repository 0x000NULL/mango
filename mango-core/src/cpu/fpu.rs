//! The floating-point unit's PowerPC semantics on top of `softfloat`: the NaN rules (PEM 3.3.1.7),
//! the FPSCR (PEM 2.1.4, 3.3.6), suppression of enabled invalid and zero-divide results, non-IEEE
//! mode (Gekko manual tables 2-21, 2-22), the paired singles and the quantized loads and stores
//! (Gekko manual 2.3.4.3.12 and chapter 12).
//!
//! Our choices where the manuals leave a value undefined (each in CLEAN-ROOM):
//! - fctiw/fctiwz and mffs put FFF80000h in the high word of frD;
//! - a single-precision or paired-single result with a NaN operand carries that NaN with its low
//!   29 fraction bits cleared (PEM 3.3.4: single results have them zero);
//! - in paired-single mode a double-precision instruction leaves ps1 alone; frsp copies ps0 to ps1
//!   like the single-precision instructions;
//! - fres/frsqrte/ps_res/ps_rsqrte: the correctly rounded value with its fraction truncated to 12
//!   bits (within the manuals' 1/4096), FR and FI cleared;
//! - a paired-single instruction whose either half raises an enabled invalid or zero-divide
//!   exception writes neither half.

use super::softfloat::{self as sf, Env, Flags, Fmt, Round};
use super::{Cpu, Fault, Halt, interp::HID2_PSE, msr, program, vector};
use crate::bus::Bus;

/// FPSCR bits (PEM table 2-4), LSB numbering.
pub mod fpscr {
    pub const FX: u32 = 1 << 31;
    pub const FEX: u32 = 1 << 30;
    pub const VX: u32 = 1 << 29;
    pub const OX: u32 = 1 << 28;
    pub const UX: u32 = 1 << 27;
    pub const ZX: u32 = 1 << 26;
    pub const XX: u32 = 1 << 25;
    pub const VX_ALL: u32 = 0x01F8_0700; // VXSNAN..VXVC, VXSOFT, VXSQRT, VXCVI
    pub const FR: u32 = 1 << 18;
    pub const FI: u32 = 1 << 17;
    pub const FPRF: u32 = 0x1F << 12;
    pub const FPCC: u32 = 0xF << 12;
    pub const VE: u32 = 1 << 7;
    pub const OE: u32 = 1 << 6;
    pub const UE: u32 = 1 << 5;
    pub const ZE: u32 = 1 << 4;
    pub const XE: u32 = 1 << 3;
    pub const NI: u32 = 1 << 2;
    /// The exception bits whose 0 -> 1 transition sets FX.
    pub const EXCEPTIONS: u32 = OX | UX | ZX | XX | VX_ALL;
}

use fpscr::*;

/// The high word our conversions put above an integer result (CLEAN-ROOM).
const INT_HIGH: u64 = 0xFFF8_0000 << 32;
const QUIET: u64 = 0x0008_0000_0000_0000;
const LOW29: u64 = (1 << 29) - 1;
const ONE: u64 = 0x3FF0_0000_0000_0000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ar {
    Add,
    Sub,
    Mul,
    Div,
    /// a * c + b, then the variants' negations: (negate product-sum, subtract b).
    Madd {
        neg: bool,
        sub: bool,
    },
}

/// One slot's result before it is committed.
#[derive(Clone, Copy)]
struct Slot {
    value: u64,
    flags: Flags,
}

/// FPRF for a result (PEM table 2-5), classed in its format.
fn fprf(d: u64, fmt: Fmt) -> u32 {
    let sign = d >> 63 != 0;
    let class = if sf::is_nan(d) {
        0b10001
    } else if sf::is_inf(d) {
        if sign { 0b01001 } else { 0b00101 }
    } else if sf::is_zero(d) {
        if sign { 0b10010 } else { 0b00010 }
    } else {
        let e = ((d >> 52) & 0x7FF) as i32 - 1023;
        let denormal = match fmt {
            Fmt::Double => e == -1023,
            Fmt::Single => e < -126,
        };
        match (denormal, sign) {
            (true, true) => 0b11000,
            (true, false) => 0b10100,
            (false, true) => 0b01000,
            (false, false) => 0b00100,
        }
    };
    class << 12
}

/// Non-IEEE mode's operand and result flush: a denormal of the format becomes a zero of its sign.
fn flush(d: u64, fmt: Fmt) -> u64 {
    if sf::is_zero(d) || sf::is_nan(d) || sf::is_inf(d) {
        return d;
    }
    let e = ((d >> 52) & 0x7FF) as i32 - 1023;
    let tiny = match fmt {
        Fmt::Double => e == -1023,
        Fmt::Single => e < -126,
    };
    if tiny { d & (1 << 63) } else { d }
}

fn quiet(d: u64, fmt: Fmt) -> u64 {
    let q = d | QUIET;
    if fmt == Fmt::Single { q & !LOW29 } else { q }
}

// ---- the host fast path (M6 step 5, docs/M6-DESIGN.md) ------------------------------------------
//
// In round-to-nearest with NI off, on finite operands away from the format's edges, the host's
// IEEE double arithmetic gives softfloat's result, and FI/FR follow from the exact error, which
// TwoSum (Knuth) and TwoProduct (Dekker's split) give in plain double arithmetic (no fused
// multiply-add: the hosts' libm fma is not trusted). Single-precision results round the double
// result to single: exact for single operands of +, -, *, / (double rounding is innocuous when
// 53 >= 2 * 24 + 2), and for a multiply-add whose product is exact, unless the double result sits
// exactly on a single midpoint after rounding (then softfloat). Anything else (a NaN, infinity,
// denormal or out-of-range operand, a result that overflows or underflows, a divisor of zero, an
// inexact product inside a multiply-add) returns None and takes `arith_full`. Fuzzed against it in
// fpu_tests.

/// An operand the fast path takes: zero, or normal with an exponent within +-450 (so Dekker's
/// split and product, low part included, can neither overflow nor underflow); for a single-precision operation, also exactly
/// a single in its normal range.
fn fast_operand(d: u64, fmt: Fmt) -> bool {
    if d & !(1 << 63) == 0 {
        return true;
    }
    let e = ((d >> 52) & 0x7FF) as i32 - 1023;
    if !(-450..=450).contains(&e) {
        return false;
    }
    match fmt {
        Fmt::Double => true,
        Fmt::Single => {
            let x = f64::from_bits(d);
            (-126..=127).contains(&e) && (x as f32) as f64 == x
        }
    }
}

/// a + b = s + e exactly (Knuth's TwoSum).
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let bv = s - a;
    let av = s - bv;
    (s, (a - av) + (b - bv))
}

/// a * b = p + e exactly (Dekker's TwoProduct), for operands within fast_operand's range.
fn two_prod(a: f64, b: f64) -> (f64, f64) {
    fn split(x: f64) -> (f64, f64) {
        let t = 134_217_729.0 * x; // 2^27 + 1
        let hi = t - (t - x);
        (hi, x - hi)
    }
    let p = a * b;
    let ((ah, al), (bh, bl)) = (split(a), split(b));
    (p, ((ah * bh - p) + ah * bl + al * bh) + al * bl)
}

/// The fast path: Some((result bits, FI, FR)), or None for `arith_full`.
fn arith_fast(op: Ar, a: u64, b: u64, c: u64, fmt: Fmt) -> Option<(u64, bool, bool)> {
    let used = match op {
        Ar::Add | Ar::Sub | Ar::Div => [a, b, 0],
        Ar::Mul => [a, c, 0],
        Ar::Madd { .. } => [a, b, c],
    };
    if !used.iter().all(|&d| fast_operand(d, fmt)) {
        return None;
    }
    let (x, y, z) = (f64::from_bits(a), f64::from_bits(b), f64::from_bits(c));
    // r is the result rounded to double; e is the exact error's sign and whether it is zero (its
    // magnitude is below half an ulp of r, or a stand-in that is).
    let (r, e) = match op {
        Ar::Add => two_sum(x, y),
        Ar::Sub => two_sum(x, -y),
        Ar::Mul => two_prod(x, z),
        Ar::Div => {
            if y == 0.0 {
                return None;
            }
            let q = x / y;
            // a - q * b exactly: q * b = ph + pl, and a - ph is exact (Sterbenz).
            let (ph, pl) = two_prod(q, y);
            let rem = (x - ph) - pl;
            // The exact quotient is q + rem / b.
            let e = if rem == 0.0 { 0.0 } else { f64::MIN_POSITIVE.copysign(rem * y) };
            (q, e)
        }
        Ar::Madd { neg, sub } => {
            let (p, pl) = two_prod(x, z);
            if pl != 0.0 {
                return None;
            }
            let (s, e) = two_sum(p, if sub { -y } else { y });
            // The negative forms negate the rounded result (a NaN is impossible here).
            if neg { (-s, -e) } else { (s, e) }
        }
    };
    let exp = ((r.to_bits() >> 52) & 0x7FF) as i32 - 1023;
    match fmt {
        Fmt::Double => {
            // A binade of margin above the smallest normal: tininess is detected before rounding,
            // so an exact result just below it that rounds up to it still underflows.
            if r != 0.0 && !(-1021..=1023).contains(&exp) {
                return None;
            }
            if r == 0.0 && e != 0.0 {
                return None;
            }
            let inexact = e != 0.0;
            // Rounding incremented the magnitude when the error points back towards zero.
            let incremented = inexact && (e < 0.0) != (r < 0.0);
            Some((r.to_bits(), inexact, incremented))
        }
        Fmt::Single => {
            if r == 0.0 {
                return if e == 0.0 { Some((r.to_bits(), false, false)) } else { None };
            }
            // r must round to a normal single with a binade of margin at each end (tininess is
            // detected before rounding, and the rounding must stay clear of overflow), and an
            // inexact r on a single midpoint could round twice.
            if !(-125..=126).contains(&exp) || (e != 0.0 && r.to_bits() & 0x1FFF_FFFF == 0x1000_0000) {
                return None;
            }
            let f = (r as f32) as f64;
            let d = f - r; // exact: f and r are within an ulp of single of each other
            let inexact = e != 0.0 || d != 0.0;
            // f - exact = d - e, and |e| < |d| whenever d is not zero.
            let towards = if d != 0.0 { d } else { -e };
            let incremented = inexact && (towards < 0.0) == (f < 0.0);
            Some((f.to_bits(), inexact, incremented))
        }
    }
}

impl Cpu {
    fn env(&self) -> Env {
        Env { round: Round::from_rn(self.fpscr), oe: self.fpscr & OE != 0, ue: self.fpscr & UE != 0 }
    }

    /// Recompute the summaries VX and FEX (PEM table 2-4).
    fn fpscr_summaries(&mut self) {
        let f = self.fpscr;
        let vx = if f & VX_ALL != 0 { VX } else { 0 };
        let f = (f & !(VX | FEX)) | vx;
        let fex = (f & VX != 0 && f & VE != 0)
            || (f & OX != 0 && f & OE != 0)
            || (f & UX != 0 && f & UE != 0)
            || (f & ZX != 0 && f & ZE != 0)
            || (f & XX != 0 && f & XE != 0);
        self.fpscr = f | if fex { FEX } else { 0 };
    }

    /// Set exception bits (sticky), and FX for any that went from 0 to 1.
    fn fpscr_raise(&mut self, bits: u32) {
        let new = bits & !self.fpscr & EXCEPTIONS;
        self.fpscr |= bits;
        if new != 0 {
            self.fpscr |= FX;
        }
    }

    fn flags_bits(flags: &Flags) -> u32 {
        let mut b = flags.invalid;
        if flags.overflow {
            b |= OX;
        }
        if flags.underflow {
            b |= UX;
        }
        if flags.zero_divide {
            b |= ZX;
        }
        if flags.inexact {
            b |= XX;
        }
        b
    }

    /// Whether these flags call for the result to be suppressed (enabled invalid or zero divide).
    fn suppressed(&self, flags: &Flags) -> bool {
        (flags.invalid != 0 && self.fpscr & VE != 0) || (flags.zero_divide && self.fpscr & ZE != 0)
    }

    /// Commit an arithmetic instruction's status: exceptions, FR/FI, FPRF (unless suppressed).
    fn fp_commit(&mut self, flags: Flags, fprf_of: Option<u32>) {
        self.fpscr_raise(Self::flags_bits(&flags));
        self.fpscr &= !(FR | FI);
        if flags.inexact {
            self.fpscr |= FI;
        }
        if flags.incremented {
            self.fpscr |= FR;
        }
        if let Some(c) = fprf_of {
            self.fpscr = (self.fpscr & !FPRF) | c;
        }
        self.fpscr_summaries();
    }

    /// After any instruction that changes the FPSCR: an enabled exception summary with MSR[FE0] or
    /// MSR[FE1] set takes a floating-point enabled program exception at this instruction (every
    /// non-ignore mode treated as precise).
    fn fp_check_enabled(&mut self, pc: u32) {
        if self.fpscr & FEX != 0 && self.msr & (msr::FE0 | msr::FE1) != 0 {
            self.exception(vector::PROGRAM, pc, program::FP);
        }
    }

    fn fp_record(&mut self, op: u32) {
        if op & 1 != 0 {
            let v = self.fpscr >> 28;
            self.set_cr_field(1, v);
        }
    }

    /// One arithmetic operation on doubles: the host's fast path where it is exact (`arith_fast`),
    /// else `arith_full`.
    fn arith(&self, op: Ar, a: u64, b: u64, c: u64, fmt: Fmt) -> Slot {
        if self.fpscr & (NI | 3) == 0 {
            if let Some((value, inexact, incremented)) = arith_fast(op, a, b, c, fmt) {
                return Slot { value, flags: Flags { inexact, incremented, ..Flags::default() } };
            }
        }
        self.arith_full(op, a, b, c, fmt)
    }

    /// One arithmetic operation on doubles, PowerPC NaN rules first.
    fn arith_full(&self, op: Ar, a: u64, b: u64, c: u64, fmt: Fmt) -> Slot {
        let ni = self.fpscr & NI != 0;
        let (a, b, c) = if ni { (flush(a, fmt), flush(b, fmt), flush(c, fmt)) } else { (a, b, c) };
        let mut flags = Flags::default();
        // The operands this operation reads, in priority order: frA, frB, frC.
        let (ua, ub, uc) = match op {
            Ar::Add | Ar::Sub | Ar::Div => (true, true, false),
            Ar::Mul => (true, false, true),
            Ar::Madd { .. } => (true, true, true),
        };
        let ops = [(ua, a), (ub, b), (uc, c)];
        if ops.iter().any(|&(u, x)| u && sf::is_snan(x)) {
            flags.invalid |= sf::vx::SNAN;
        }
        if let Some(&(_, nan)) = ops.iter().find(|&&(u, x)| u && sf::is_nan(x)) {
            if let Ar::Madd { .. } = op {
                // inf * 0 is invalid even when frB is a NaN.
                if !sf::is_nan(a) && !sf::is_nan(c) && ((sf::is_inf(a) && sf::is_zero(c)) || (sf::is_zero(a) && sf::is_inf(c))) {
                    flags.invalid |= sf::vx::IMZ;
                }
            }
            return Slot { value: quiet(nan, fmt), flags };
        }
        let env = self.env();
        let (mut v, f) = match op {
            Ar::Add => sf::add(a, b, false, fmt, env),
            Ar::Sub => sf::add(a, b, true, fmt, env),
            Ar::Mul => sf::mul(a, c, fmt, env),
            Ar::Div => sf::div(a, b, fmt, env),
            Ar::Madd { neg, sub } => {
                let b = if sub { b ^ (1 << 63) } else { b };
                let (v, f) = sf::mul_add(a, c, b, fmt, env);
                // The negative forms negate the rounded result; a generated QNaN keeps sign 0.
                (if neg && !sf::is_nan(v) { v ^ (1 << 63) } else { v }, f)
            }
        };
        flags.invalid |= f.invalid;
        flags = Flags { invalid: flags.invalid, ..f };
        if ni {
            v = flush(v, fmt);
        }
        Slot { value: v, flags }
    }

    fn frd(op: u32) -> usize {
        ((op >> 21) & 31) as usize
    }
    fn fra(op: u32) -> usize {
        ((op >> 16) & 31) as usize
    }
    fn frb(op: u32) -> usize {
        ((op >> 11) & 31) as usize
    }
    fn frc(op: u32) -> usize {
        ((op >> 6) & 31) as usize
    }

    fn pse(&self) -> bool {
        self.hid2 & HID2_PSE != 0
    }

    /// A scalar arithmetic instruction (opcode 59 or 63) and its commit.
    fn scalar_arith(&mut self, pc: u32, op: u32, ar: Ar, fmt: Fmt) {
        let (a, b, c) = (self.ps0[Self::fra(op)], self.ps0[Self::frb(op)], self.ps0[Self::frc(op)]);
        let s = self.arith(ar, a, b, c, fmt);
        if self.suppressed(&s.flags) {
            self.fp_commit(Flags { inexact: false, incremented: false, ..s.flags }, None);
        } else {
            let d = Self::frd(op);
            self.ps0[d] = s.value;
            if fmt == Fmt::Single && self.pse() {
                self.ps1[d] = s.value;
            }
            self.fp_commit(s.flags, Some(fprf(s.value, fmt)));
        }
        self.fp_record(op);
        self.fp_check_enabled(pc);
    }

    /// fres / frsqrte / ps_res / ps_rsqrte: the estimate (CLEAN-ROOM) with its special cases
    /// (Gekko manual 12, fres and frsqrte).
    fn estimate(&self, x: u64, rsqrt: bool, fmt: Fmt) -> Slot {
        let mut flags = Flags::default();
        let x = if self.fpscr & NI != 0 { flush(x, fmt) } else { x };
        let sign = x >> 63 != 0;
        if sf::is_nan(x) {
            if sf::is_snan(x) {
                flags.invalid = sf::vx::SNAN;
            }
            return Slot { value: quiet(x, fmt), flags };
        }
        if sf::is_zero(x) {
            flags.zero_divide = true;
            return Slot { value: (x & (1 << 63)) | 0x7FF0_0000_0000_0000, flags };
        }
        if rsqrt && sign {
            flags.invalid = sf::vx::SQRT;
            return Slot { value: sf::DEFAULT_NAN, flags };
        }
        if sf::is_inf(x) {
            return Slot { value: x & (1 << 63), flags };
        }
        let exact = if rsqrt { (1.0 / f64::from_bits(x).sqrt()).to_bits() } else { sf::div(ONE, x, Fmt::Double, Env::nearest()).0 };
        // Round into the format (overflow and underflow as an arithmetic result would), then
        // keep 12 fraction bits.
        let (r, f) = sf::round_value(exact, fmt, self.env());
        flags.overflow = f.overflow;
        flags.underflow = f.underflow;
        let v = if sf::is_inf(r) || sf::is_zero(r) { r } else { r & !((1u64 << 40) - 1) };
        Slot { value: v, flags }
    }

    /// FPSCR[FPCC] and a CR field from a compare (PEM 4.2.2.3, fcmpu/fcmpo; Gekko ps_cmp*).
    fn fp_compare(&mut self, a: u64, b: u64, ordered: bool, crf: u32) {
        let ni = self.fpscr & NI != 0;
        let (a, b) = if ni { (flush(a, Fmt::Double), flush(b, Fmt::Double)) } else { (a, b) };
        let c = if sf::is_nan(a) || sf::is_nan(b) {
            0b0001
        } else {
            match sf::compare(a, b) {
                core::cmp::Ordering::Less => 0b1000,
                core::cmp::Ordering::Greater => 0b0100,
                core::cmp::Ordering::Equal => 0b0010,
            }
        };
        self.fpscr = (self.fpscr & !FPCC) | (c << 12);
        self.set_cr_field(crf, c);
        let snan = sf::is_snan(a) || sf::is_snan(b);
        let mut bits = 0;
        if snan {
            bits |= sf::vx::SNAN;
            if ordered && self.fpscr & VE == 0 {
                bits |= sf::vx::VC;
            }
        } else if ordered && (sf::is_nan(a) || sf::is_nan(b)) {
            bits |= sf::vx::VC;
        }
        self.fpscr_raise(bits);
        self.fpscr_summaries();
    }

    /// fctiw / fctiwz.
    fn convert_to_int(&mut self, pc: u32, op: u32, round: Round) {
        let x = self.ps0[Self::frb(op)];
        let x = if self.fpscr & NI != 0 { flush(x, Fmt::Double) } else { x };
        let (v, flags) = if sf::is_nan(x) {
            let mut f = Flags { invalid: sf::vx::CVI, ..Flags::default() };
            if sf::is_snan(x) {
                f.invalid |= sf::vx::SNAN;
            }
            (i32::MIN, f)
        } else {
            sf::to_i32(x, round)
        };
        if self.suppressed(&flags) {
            self.fp_commit(Flags { inexact: false, incremented: false, ..flags }, None);
        } else {
            self.ps0[Self::frd(op)] = INT_HIGH | v as u32 as u64;
            // FPRF is undefined after a conversion: left as it was.
            self.fp_commit(flags, None);
        }
        self.fp_record(op);
        self.fp_check_enabled(pc);
    }

    /// Opcode 63: double-precision arithmetic, moves, compares, conversions and the FPSCR.
    pub(super) fn op63(&mut self, pc: u32, op: u32) -> Result<(), Halt> {
        if self.msr & msr::FP == 0 {
            self.exception(vector::FP_UNAVAILABLE, pc, 0);
            return Ok(());
        }
        let a_form = (op >> 1) & 0x1F;
        match a_form {
            22 => {
                // fsqrt: optional, not on the Gekko (Gekko manual 2.3.1.2)
                self.exception(vector::PROGRAM, pc, program::ILLEGAL);
                return Ok(());
            }
            18 => return Ok(self.scalar_arith(pc, op, Ar::Div, Fmt::Double)),
            20 => return Ok(self.scalar_arith(pc, op, Ar::Sub, Fmt::Double)),
            21 => return Ok(self.scalar_arith(pc, op, Ar::Add, Fmt::Double)),
            25 => return Ok(self.scalar_arith(pc, op, Ar::Mul, Fmt::Double)),
            28 => return Ok(self.scalar_arith(pc, op, Ar::Madd { neg: false, sub: true }, Fmt::Double)),
            29 => return Ok(self.scalar_arith(pc, op, Ar::Madd { neg: false, sub: false }, Fmt::Double)),
            30 => return Ok(self.scalar_arith(pc, op, Ar::Madd { neg: true, sub: true }, Fmt::Double)),
            31 => return Ok(self.scalar_arith(pc, op, Ar::Madd { neg: true, sub: false }, Fmt::Double)),
            23 => {
                // fsel: frA >= 0 (not NaN; -0 = +0) picks frC, else frB. No status.
                let a = self.ps0[Self::fra(op)];
                let pick = !sf::is_nan(a) && (sf::is_zero(a) || a >> 63 == 0);
                self.ps0[Self::frd(op)] = if pick { self.ps0[Self::frc(op)] } else { self.ps0[Self::frb(op)] };
                self.fp_record(op);
                return Ok(());
            }
            26 => {
                // frsqrte
                let s = self.estimate(self.ps0[Self::frb(op)], true, Fmt::Double);
                self.commit_estimate(pc, op, s, Fmt::Double, false);
                return Ok(());
            }
            _ => {}
        }
        let xo = (op >> 1) & 0x3FF;
        let (d, b) = (Self::frd(op), self.ps0[Self::frb(op)]);
        match xo {
            0 => self.fp_compare(self.ps0[Self::fra(op)], b, false, (op >> 23) & 7),
            32 => self.fp_compare(self.ps0[Self::fra(op)], b, true, (op >> 23) & 7),
            12 => {
                // frsp: frB NaN keeps its high bits (PEM 3.3.1.7: frB[0-34] || 29 zeros)
                let (v, flags) = if sf::is_nan(b) {
                    let f = Flags { invalid: if sf::is_snan(b) { sf::vx::SNAN } else { 0 }, ..Flags::default() };
                    (quiet(b, Fmt::Single), f)
                } else {
                    let b = if self.fpscr & NI != 0 { flush(b, Fmt::Double) } else { b };
                    let (v, f) = sf::round_value(b, Fmt::Single, self.env());
                    (if self.fpscr & NI != 0 { flush(v, Fmt::Single) } else { v }, f)
                };
                if self.suppressed(&flags) {
                    self.fp_commit(Flags::default(), None);
                    self.fpscr_raise(flags.invalid);
                    self.fpscr_summaries();
                } else {
                    self.ps0[d] = v;
                    if self.pse() {
                        self.ps1[d] = v;
                    }
                    self.fp_commit(flags, Some(fprf(v, Fmt::Single)));
                }
                self.fp_record(op);
                self.fp_check_enabled(pc);
            }
            14 => self.convert_to_int(pc, op, Round::from_rn(self.fpscr)),
            15 => self.convert_to_int(pc, op, Round::Zero),
            40 => {
                self.ps0[d] = b ^ (1 << 63);
                self.fp_record(op);
            }
            72 => {
                self.ps0[d] = b;
                self.fp_record(op);
            }
            136 => {
                self.ps0[d] = b | (1 << 63);
                self.fp_record(op);
            }
            264 => {
                self.ps0[d] = b & !(1 << 63);
                self.fp_record(op);
            }
            583 => {
                // mffs
                self.ps0[d] = INT_HIGH | self.fpscr as u64;
                self.fp_record(op);
            }
            64 => {
                // mcrfs: copy a field to the CR, clearing its exception bits
                let src = (op >> 18) & 7;
                let shift = 28 - 4 * src;
                let v = (self.fpscr >> shift) & 0xF;
                self.set_cr_field((op >> 23) & 7, v);
                let clear = (0xF << shift) & (FX | OX | UX | ZX | XX | VX_ALL);
                self.fpscr &= !clear;
                self.fpscr_summaries();
            }
            38 | 70 => {
                // mtfsb1 / mtfsb0 (bits 1 and 2, FEX and VX, follow the summaries)
                let bit = 0x8000_0000 >> ((op >> 21) & 31);
                if xo == 38 {
                    if bit & !(FEX | VX) != 0 {
                        self.fpscr_raise(bit);
                    }
                } else {
                    self.fpscr &= !(bit & !(FEX | VX));
                }
                self.fpscr_summaries();
                self.fp_record(op);
                self.fp_check_enabled(pc);
            }
            134 => {
                // mtfsfi
                let field = (op >> 23) & 7;
                let imm = (op >> 12) & 0xF;
                let shift = 28 - 4 * field;
                let mut mask = 0xF << shift;
                if field == 0 {
                    mask &= !(FEX | VX);
                }
                self.fpscr = (self.fpscr & !mask) | ((imm << shift) & mask);
                self.fpscr_summaries();
                self.fp_record(op);
                self.fp_check_enabled(pc);
            }
            711 => {
                // mtfsf
                let fm = (op >> 17) & 0xFF;
                let mut mask = 0u32;
                for i in 0..8 {
                    if fm & (0x80 >> i) != 0 {
                        mask |= 0xF000_0000 >> (4 * i);
                    }
                }
                mask &= !(FEX | VX);
                self.fpscr = (self.fpscr & !mask) | (b as u32 & mask);
                self.fpscr_summaries();
                self.fp_record(op);
                self.fp_check_enabled(pc);
            }
            _ => return Err(Halt::Unimplemented { pc, op }),
        }
        Ok(())
    }

    fn commit_estimate(&mut self, pc: u32, op: u32, s: Slot, fmt: Fmt, both: bool) {
        // FR and FI are undefined after an estimate: cleared.
        let flags = Flags { inexact: false, incremented: false, ..s.flags };
        if self.suppressed(&flags) {
            self.fp_commit(flags, None);
        } else {
            let d = Self::frd(op);
            self.ps0[d] = s.value;
            if both || (fmt == Fmt::Single && self.pse()) {
                self.ps1[d] = s.value;
            }
            self.fp_commit(flags, Some(fprf(s.value, fmt)));
        }
        self.fp_record(op);
        self.fp_check_enabled(pc);
    }

    /// Opcode 59: single-precision arithmetic.
    pub(super) fn op59(&mut self, pc: u32, op: u32) -> Result<(), Halt> {
        if self.msr & msr::FP == 0 {
            self.exception(vector::FP_UNAVAILABLE, pc, 0);
            return Ok(());
        }
        let ar = match (op >> 1) & 0x1F {
            18 => Ar::Div,
            20 => Ar::Sub,
            21 => Ar::Add,
            25 => Ar::Mul,
            28 => Ar::Madd { neg: false, sub: true },
            29 => Ar::Madd { neg: false, sub: false },
            30 => Ar::Madd { neg: true, sub: true },
            31 => Ar::Madd { neg: true, sub: false },
            22 => {
                // fsqrts: optional, not on the Gekko (Gekko manual 2.3.1.2)
                self.exception(vector::PROGRAM, pc, program::ILLEGAL);
                return Ok(());
            }
            24 => {
                let s = self.estimate(self.ps0[Self::frb(op)], false, Fmt::Single);
                self.commit_estimate(pc, op, s, Fmt::Single, false);
                return Ok(());
            }
            _ => return Err(Halt::Unimplemented { pc, op }),
        };
        self.scalar_arith(pc, op, ar, Fmt::Single);
        Ok(())
    }

    /// Commit a paired-single arithmetic instruction: either half's exceptions, FR/FI from either,
    /// FPRF from ps0 (Gekko manual 2.1.1, ps_add).
    fn ps_commit(&mut self, pc: u32, op: u32, s0: Slot, s1: Slot) {
        let both = Flags {
            inexact: s0.flags.inexact || s1.flags.inexact,
            incremented: s0.flags.incremented || s1.flags.incremented,
            overflow: s0.flags.overflow || s1.flags.overflow,
            underflow: s0.flags.underflow || s1.flags.underflow,
            zero_divide: s0.flags.zero_divide || s1.flags.zero_divide,
            invalid: s0.flags.invalid | s1.flags.invalid,
        };
        if self.suppressed(&s0.flags) || self.suppressed(&s1.flags) {
            self.fp_commit(Flags { inexact: false, incremented: false, ..both }, None);
        } else {
            let d = Self::frd(op);
            self.ps0[d] = s0.value;
            self.ps1[d] = s1.value;
            self.fp_commit(both, Some(fprf(s0.value, Fmt::Single)));
        }
        self.fp_record(op);
        self.fp_check_enabled(pc);
    }

    /// Opcode 4: the paired singles, psq_lx/psq_stx and dcbz_l (Gekko manual chapter 12).
    pub(super) fn op4(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Result<(), Halt> {
        let xo10 = (op >> 1) & 0x3FF;
        if xo10 == 1014 {
            return self.dcbz_l(bus, pc, op);
        }
        if !self.pse() {
            self.exception(vector::PROGRAM, pc, program::ILLEGAL);
            return Ok(());
        }
        if self.msr & msr::FP == 0 {
            self.exception(vector::FP_UNAVAILABLE, pc, 0);
            return Ok(());
        }
        // psq_lx / psq_stx / psq_lux / psq_stux: 6-bit extended opcodes.
        match (op >> 1) & 0x3F {
            6 | 7 | 38 | 39 => {
                let xo = (op >> 1) & 0x3F;
                let (a, b) = (((op >> 16) & 31) as usize, ((op >> 11) & 31) as usize);
                let update = xo >= 38;
                if update && a == 0 {
                    self.exception(vector::PROGRAM, pc, program::ILLEGAL);
                    return Ok(());
                }
                let base = if a == 0 { 0 } else { self.gpr[a] };
                let ea = base.wrapping_add(self.gpr[b]);
                let r = if xo & 1 == 0 { self.psq_load(bus, pc, op, ea) } else { self.psq_store(bus, pc, op, ea) };
                if r.is_ok() && update {
                    self.gpr[a] = ea;
                }
                return Ok(());
            }
            _ => {}
        }
        let (a, b, c) = (Self::fra(op), Self::frb(op), Self::frc(op));
        let (a0, a1, b0, b1, c0, c1) = (self.ps0[a], self.ps1[a], self.ps0[b], self.ps1[b], self.ps0[c], self.ps1[c]);
        let s = Fmt::Single;
        let pair = |cpu: &mut Cpu, ar: Ar, x0: (u64, u64, u64), x1: (u64, u64, u64)| {
            let s0 = cpu.arith(ar, x0.0, x0.1, x0.2, s);
            let s1 = cpu.arith(ar, x1.0, x1.1, x1.2, s);
            cpu.ps_commit(pc, op, s0, s1);
        };
        match (op >> 1) & 0x1F {
            10 | 11 => {
                // ps_sum0 / ps_sum1: one add, the other half moved
                let sum = self.arith(Ar::Add, a0, b1, 0, s);
                let moved = Slot { value: if (op >> 1) & 1 == 0 { c1 } else { c0 }, flags: Flags::default() };
                if (op >> 1) & 0x1F == 10 {
                    self.ps_commit(pc, op, sum, moved);
                } else {
                    // ps_sum1: FPRF still comes from ps0 (the moved frC(ps0))
                    self.ps_commit(pc, op, moved, sum);
                }
                return Ok(());
            }
            12 => pair(self, Ar::Mul, (a0, 0, c0), (a1, 0, c0)),
            13 => pair(self, Ar::Mul, (a0, 0, c1), (a1, 0, c1)),
            14 => pair(self, Ar::Madd { neg: false, sub: false }, (a0, b0, c0), (a1, b1, c0)),
            15 => pair(self, Ar::Madd { neg: false, sub: false }, (a0, b0, c1), (a1, b1, c1)),
            18 => pair(self, Ar::Div, (a0, b0, 0), (a1, b1, 0)),
            20 => pair(self, Ar::Sub, (a0, b0, 0), (a1, b1, 0)),
            21 => pair(self, Ar::Add, (a0, b0, 0), (a1, b1, 0)),
            25 => pair(self, Ar::Mul, (a0, 0, c0), (a1, 0, c1)),
            28 => pair(self, Ar::Madd { neg: false, sub: true }, (a0, b0, c0), (a1, b1, c1)),
            29 => pair(self, Ar::Madd { neg: false, sub: false }, (a0, b0, c0), (a1, b1, c1)),
            30 => pair(self, Ar::Madd { neg: true, sub: true }, (a0, b0, c0), (a1, b1, c1)),
            31 => pair(self, Ar::Madd { neg: true, sub: false }, (a0, b0, c0), (a1, b1, c1)),
            23 => {
                // ps_sel
                let sel = |x: u64, yc: u64, yb: u64| if !sf::is_nan(x) && (sf::is_zero(x) || x >> 63 == 0) { yc } else { yb };
                let d = Self::frd(op);
                self.ps0[d] = sel(a0, c0, b0);
                self.ps1[d] = sel(a1, c1, b1);
                self.fp_record(op);
            }
            24 | 26 => {
                let rs = (op >> 1) & 0x1F == 26;
                let s0 = self.estimate(b0, rs, s);
                let s1 = self.estimate(b1, rs, s);
                let clean = |x: Slot| Slot { flags: Flags { inexact: false, incremented: false, ..x.flags }, ..x };
                self.ps_commit(pc, op, clean(s0), clean(s1));
            }
            _ => return self.op4_x(pc, op),
        }
        Ok(())
    }

    /// Opcode 4's X-form moves and compares.
    fn op4_x(&mut self, pc: u32, op: u32) -> Result<(), Halt> {
        let (d, a, b) = (Self::frd(op), Self::fra(op), Self::frb(op));
        let crf = (op >> 23) & 7;
        match (op >> 1) & 0x3FF {
            0 => self.fp_compare(self.ps0[a], self.ps0[b], false, crf),
            32 => self.fp_compare(self.ps0[a], self.ps0[b], true, crf),
            64 => self.fp_compare(self.ps1[a], self.ps1[b], false, crf),
            96 => self.fp_compare(self.ps1[a], self.ps1[b], true, crf),
            40 => self.ps_move(op, d, self.ps0[b] ^ (1 << 63), self.ps1[b] ^ (1 << 63)),
            72 => self.ps_move(op, d, self.ps0[b], self.ps1[b]),
            136 => self.ps_move(op, d, self.ps0[b] | (1 << 63), self.ps1[b] | (1 << 63)),
            264 => self.ps_move(op, d, self.ps0[b] & !(1 << 63), self.ps1[b] & !(1 << 63)),
            528 => self.ps_move(op, d, self.ps0[a], self.ps0[b]),
            560 => self.ps_move(op, d, self.ps0[a], self.ps1[b]),
            592 => self.ps_move(op, d, self.ps1[a], self.ps0[b]),
            624 => self.ps_move(op, d, self.ps1[a], self.ps1[b]),
            _ => return Err(Halt::Unimplemented { pc, op }),
        }
        Ok(())
    }

    fn ps_move(&mut self, op: u32, d: usize, v0: u64, v1: u64) {
        self.ps0[d] = v0;
        self.ps1[d] = v1;
        self.fp_record(op);
    }

    /// psq_l / psq_lu (opcodes 56, 57).
    pub(super) fn psq_d(&mut self, bus: &mut Bus, pc: u32, op: u32, load: bool, update: bool) {
        let lsqe = self.hid2 & 0x8000_0000 != 0;
        if !self.pse() || !lsqe {
            self.exception(vector::PROGRAM, pc, program::ILLEGAL);
            return;
        }
        if self.msr & msr::FP == 0 {
            self.exception(vector::FP_UNAVAILABLE, pc, 0);
            return;
        }
        let a = ((op >> 16) & 31) as usize;
        if update && a == 0 {
            self.exception(vector::PROGRAM, pc, program::ILLEGAL);
            return;
        }
        let d12 = ((op & 0xFFF) << 20) as i32 >> 20;
        let base = if a == 0 { 0 } else { self.gpr[a] };
        let ea = base.wrapping_add(d12 as u32);
        let r = if load { self.psq_load(bus, pc, op, ea) } else { self.psq_store(bus, pc, op, ea) };
        if r.is_ok() && update {
            self.gpr[a] = ea;
        }
    }

    /// The GQR's load or store type and scale (Gekko manual table 2-16).
    fn gqr_field(&self, i: usize, load: bool) -> (u32, i32) {
        let g = self.gqr[i];
        let (ty, scale) = if load { ((g >> 16) & 7, (g >> 24) & 0x3F) } else { (g & 7, (g >> 8) & 0x3F) };
        (ty, ((scale << 26) as i32) >> 26)
    }

    fn psq_load(&mut self, bus: &mut Bus, pc: u32, op: u32, ea: u32) -> Result<(), Fault> {
        let (d, w, i) = psq_fields(op);
        let (ty, scale) = self.gqr_field(i, true);
        if ty < 4 && ea & 3 != 0 {
            return Err(self.alignment(pc, op, ea));
        }
        let size = match ty {
            4 | 6 => 1,
            5 | 7 => 2,
            _ => 4,
        };
        let mut read = |cpu: &mut Cpu, addr: u32| -> Result<u64, Fault> {
            Ok(match ty {
                4 => dequantize(cpu.read8(bus, addr)? as i64, scale),
                6 => dequantize(cpu.read8(bus, addr)? as i8 as i64, scale),
                5 => dequantize(cpu.read16(bus, addr)? as i64, scale),
                7 => dequantize(cpu.read16(bus, addr)? as i16 as i64, scale),
                // Type 0 (and the reserved 1-3): the single passes unchanged (Gekko manual
                // 2.3.4.3.12).
                _ => sf_single(cpu.read32(bus, addr)?),
            })
        };
        let v0 = read(self, ea)?;
        let v1 = if w { ONE } else { read(self, ea.wrapping_add(size))? };
        self.ps0[d] = v0;
        self.ps1[d] = v1;
        Ok(())
    }

    fn psq_store(&mut self, bus: &mut Bus, pc: u32, op: u32, ea: u32) -> Result<(), Fault> {
        let (s, w, i) = psq_fields(op);
        let (ty, scale) = self.gqr_field(i, false);
        if ty < 4 && ea & 3 != 0 {
            return Err(self.alignment(pc, op, ea));
        }
        let (v0, v1) = (self.ps0[s], self.ps1[s]);
        let size = match ty {
            4 | 6 => 1,
            5 | 7 => 2,
            _ => 4,
        };
        let mut write = |cpu: &mut Cpu, addr: u32, v: u64| -> Result<(), Fault> {
            match ty {
                4 => cpu.write8(bus, addr, quantize(v, scale, 0, 255) as u8),
                6 => cpu.write8(bus, addr, quantize(v, scale, -128, 127) as u8),
                5 => cpu.write16(bus, addr, quantize(v, scale, 0, 65535) as u16),
                7 => cpu.write16(bus, addr, quantize(v, scale, -32768, 32767) as u16),
                _ => cpu.write32(bus, addr, super::double_to_single(v)),
            }
        };
        write(self, ea, v0)?;
        if !w {
            write(self, ea.wrapping_add(size), v1)?;
        }
        Ok(())
    }

    /// dcbz_l: allocate a zeroed line in the locked cache (Gekko manual 12, dcbz_l); illegal unless
    /// HID2[LCE].
    fn dcbz_l(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Result<(), Halt> {
        if self.hid2 & super::interp::HID2_LCE == 0 {
            self.exception(vector::PROGRAM, pc, program::ILLEGAL);
            return Ok(());
        }
        let (a, b) = (((op >> 16) & 31) as usize, ((op >> 11) & 31) as usize);
        let base = if a == 0 { 0 } else { self.gpr[a] };
        let ea = base.wrapping_add(self.gpr[b]);
        if let Ok((pa, wimg)) = self.translate_data_wimg(bus, ea & !31, true) {
            // As dcbz (Gekko manual 4.5.6).
            if self.hid0 & super::interp::HID0_DCE == 0 || wimg & 0xC != 0 {
                self.alignment(pc, op, ea);
            } else {
                bus.locked_cache_zero(pa);
            }
        }
        Ok(())
    }
}

/// psq_*'s frD/frS, W and I fields: bits 16 and 17-19 in the D form, 21 and 22-24 in the X form
/// (Gekko manual 12).
fn psq_fields(op: u32) -> (usize, bool, usize) {
    let d = ((op >> 21) & 31) as usize;
    if op >> 26 == 4 { (d, (op >> 10) & 1 != 0, ((op >> 7) & 7) as usize) } else { (d, (op >> 15) & 1 != 0, ((op >> 12) & 7) as usize) }
}

/// A loaded single word in the FPR's double form.
fn sf_single(w: u32) -> u64 {
    super::single_to_double(w)
}

/// I * 2^-S as a double (exact: at most 16 significant bits scaled by a power of two).
fn dequantize(i: i64, scale: i32) -> u64 {
    (i as f64 * f64::powi(2.0, -scale)).to_bits()
}

/// ROUND(F * 2^S) toward zero, clamped; NaN and +inf give the positive limit, -inf the negative
/// (Gekko manual 2.3.4.3.12).
fn quantize(v: u64, scale: i32, lo: i64, hi: i64) -> i64 {
    if sf::is_nan(v) {
        return hi;
    }
    let f = f64::from_bits(v) * f64::powi(2.0, scale);
    if f.is_infinite() {
        return if f > 0.0 { hi } else { lo };
    }
    let t = f.trunc();
    if t > hi as f64 {
        hi
    } else if t < lo as f64 {
        lo
    } else {
        t as i64
    }
}

#[cfg(test)]
mod fast_tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// Operands that exercise the fast path's edges: random doubles and singles over a wide
    /// range, few-bit significands (exact results and ties), near-equal pairs (cancellation),
    /// the range limits, signed zeros, and specials the fast path must refuse.
    fn operand(r: &mut Rng, single: bool) -> u64 {
        let v = r.next();
        let sign = v & (1 << 63);
        let exp = |r: &mut Rng, lim: i64| ((r.next() % (2 * lim as u64 + 1)) as i64 - lim) as u64;
        match v % 13 {
            0 => v,                                                     // any bits
            1 => sign | ((exp(r, 30) + 1023) << 52) | (r.next() >> 12), // a double near 1
            2 | 3 => {
                let m = (r.next() >> 41) << 29; // a single's 23 bits
                sign | ((exp(r, 40) + 1023) << 52) | m
            }
            4 => {
                let m = (r.next() & 0x7) << 49; // three bits: exact products and ties
                sign | ((exp(r, 10) + 1023) << 52) | m
            }
            5 => sign | ((exp(r, 2) + 1023) << 52) | ((r.next() & 1) << 29) | (0x7FFFFu64 << 33), // all ones near a single's last bit
            6 => sign,                                                                            // a zero
            7 => sign | ((if single { 1023 - 126 } else { 1023 - 450 }) << 52) | ((r.next() >> 41) << 29), // the low edge
            8 => sign | ((if single { 1023 + 126 } else { 1023 + 450 }) << 52) | ((r.next() >> 41) << 29), // the high edge
            9 => {
                [0x7FF0_0000_0000_0000, 0x7FF8_0000_0000_0001, 0x0000_0000_0000_0001, 0x7FF0_0000_0000_0001][(r.next() % 4) as usize] | sign
            }
            // The smallest normal single and its neighbours: with a tiny product or summand, the
            // exact result lands just below or above it (tininess is detected before rounding).
            10 => sign | ((1023 - 126) << 52) | ((r.next() % 3) << 29),
            _ => sign | ((exp(r, 60) + 1023) << 52) | ((r.next() >> 41) << 29),
        }
    }

    /// Every case the fast path takes gives `arith_full`'s value and flags, bit for bit.
    #[test]
    fn the_fast_path_matches_softfloat() {
        let cpu = Cpu::new();
        let ops = [
            Ar::Add,
            Ar::Sub,
            Ar::Mul,
            Ar::Div,
            Ar::Madd { neg: false, sub: false },
            Ar::Madd { neg: false, sub: true },
            Ar::Madd { neg: true, sub: false },
            Ar::Madd { neg: true, sub: true },
        ];
        let mut r = Rng(0x2545_F491_4F6C_DD1D);
        let mut taken = [0u64; 2];
        let n = if cfg!(debug_assertions) { 300_000 } else { 3_000_000 };
        for i in 0..n {
            let fmt = if i % 2 == 0 { Fmt::Double } else { Fmt::Single };
            let single = fmt == Fmt::Single;
            let (a, mut b, c) = (operand(&mut r, single), operand(&mut r, single), operand(&mut r, single));
            if r.next() % 8 == 0 {
                // b close to a (or to -a): cancellation in sums.
                b = (a ^ ((r.next() & 1) << 63)).wrapping_add(r.next() % 4 << if single { 29 } else { 0 });
            }
            let op = ops[(r.next() % ops.len() as u64) as usize];
            if let Some((v, inexact, incremented)) = arith_fast(op, a, b, c, fmt) {
                taken[single as usize] += 1;
                let full = cpu.arith_full(op, a, b, c, fmt);
                let fast = Flags { inexact, incremented, ..Flags::default() };
                assert!(
                    v == full.value && fast == full.flags,
                    "{:?} {fmt:?} a={a:016x} b={b:016x} c={c:016x}: fast {v:016x} {fast:?}, full {:016x} {:?}",
                    match op {
                        Ar::Add => "add",
                        Ar::Sub => "sub",
                        Ar::Mul => "mul",
                        Ar::Div => "div",
                        Ar::Madd { .. } => "madd",
                    },
                    full.value,
                    full.flags
                );
            }
        }
        // The fast path must actually be taken for most ordinary operands.
        assert!(taken[0] > n as u64 / 10 && taken[1] > n as u64 / 10, "taken {taken:?} of {n}");
    }
}
