//! Exact IEEE 754 binary64/binary32 arithmetic on integers: every result is the infinitely precise
//! value rounded once to the target format, in any of the four PowerPC rounding modes, with
//! tininess detected before rounding and the enabled-overflow/underflow exponent adjustment (PEM
//! 3.3.5, 3.3.6, Figure 3-24, Tables 3-14 and 3-16). Written for Mango from the PEM; checked
//! against Berkeley TestFloat's vectors (mango-test/tests/testfloat.rs).
//!
//! The functions take and return doubles as bits. NaN operands are the caller's business (the
//! PowerPC NaN rules live in `fpu`); everything else, infinities and zeros included, is handled
//! here. A Single-format result is returned as the double holding the same value.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    Nearest,
    Zero,
    Up,
    Down,
}

impl Round {
    /// FPSCR[RN] (PEM table 2-4).
    pub fn from_rn(rn: u32) -> Round {
        match rn & 3 {
            0 => Round::Nearest,
            1 => Round::Zero,
            2 => Round::Up,
            _ => Round::Down,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fmt {
    Double,
    Single,
}

impl Fmt {
    fn prec(self) -> u32 {
        match self {
            Fmt::Double => 53,
            Fmt::Single => 24,
        }
    }
    fn emin(self) -> i32 {
        match self {
            Fmt::Double => -1022,
            Fmt::Single => -126,
        }
    }
    fn emax(self) -> i32 {
        match self {
            Fmt::Double => 1023,
            Fmt::Single => 127,
        }
    }
    /// The exponent adjustment for enabled overflow and underflow (PEM tables 3-14, 3-16).
    fn adjust(self) -> i32 {
        match self {
            Fmt::Double => 1536,
            Fmt::Single => 192,
        }
    }
}

/// The invalid-operation kinds (FPSCR bit masks, PEM table 2-4).
pub mod vx {
    pub const SNAN: u32 = 1 << 24;
    pub const ISI: u32 = 1 << 23;
    pub const IDI: u32 = 1 << 22;
    pub const ZDZ: u32 = 1 << 21;
    pub const IMZ: u32 = 1 << 20;
    pub const VC: u32 = 1 << 19;
    pub const SOFT: u32 = 1 << 10;
    pub const SQRT: u32 = 1 << 9;
    pub const CVI: u32 = 1 << 8;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// FI: the rounded result differs from the exact one (or a disabled overflow).
    pub inexact: bool,
    /// FR: rounding incremented the fraction.
    pub incremented: bool,
    pub overflow: bool,
    pub underflow: bool,
    pub zero_divide: bool,
    /// Invalid-operation kinds (`vx::*`), 0 for none.
    pub invalid: u32,
}

/// The rounding environment: the mode, and whether overflow and underflow are enabled
/// (FPSCR[OE], FPSCR[UE]), which changes the delivered result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Env {
    pub round: Round,
    pub oe: bool,
    pub ue: bool,
}

impl Env {
    pub fn nearest() -> Env {
        Env { round: Round::Nearest, oe: false, ue: false }
    }
}

/// The PowerPC's generated QNaN (PEM Figure 3-17).
pub const DEFAULT_NAN: u64 = 0x7FF8_0000_0000_0000;
const SIGN: u64 = 1 << 63;

pub fn is_nan(d: u64) -> bool {
    d & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000 && d & 0x000F_FFFF_FFFF_FFFF != 0
}

pub fn is_snan(d: u64) -> bool {
    is_nan(d) && d & 0x0008_0000_0000_0000 == 0
}

pub fn is_inf(d: u64) -> bool {
    d & !SIGN == 0x7FF0_0000_0000_0000
}

pub fn is_zero(d: u64) -> bool {
    d & !SIGN == 0
}

fn sign_of(d: u64) -> bool {
    d & SIGN != 0
}

fn inf(sign: bool) -> u64 {
    ((sign as u64) << 63) | 0x7FF0_0000_0000_0000
}

fn zero(sign: bool) -> u64 {
    (sign as u64) << 63
}

/// A finite nonzero double as (exponent, significand with its leading 1 at bit 63): the value is
/// sig / 2^63 * 2^exp. Denormals are normalized.
fn unpack(d: u64) -> (i32, u64) {
    let e = ((d >> 52) & 0x7FF) as i32;
    let f = d & 0x000F_FFFF_FFFF_FFFF;
    if e == 0 {
        let lz = f.leading_zeros();
        // f's leading 1 at bit (63 - lz); move it to 63.
        (-1022 - (lz as i32 - 11), f << lz)
    } else {
        (e - 1023, (1 << 63) | (f << 11))
    }
}

fn shr_jam(x: u128, n: u32) -> u128 {
    if n == 0 {
        x
    } else if n >= 128 {
        (x != 0) as u128
    } else {
        (x >> n) | ((x & ((1u128 << n) - 1)) != 0) as u128
    }
}

/// A double from an integer significand and the weight of its lowest bit: `m * 2^lsb_exp`, where
/// `m` (at most 53 bits) is exactly representable as a double at that weight.
fn make_double(sign: bool, m: u64, lsb_exp: i32) -> u64 {
    if m == 0 {
        return zero(sign);
    }
    let top = 63 - m.leading_zeros() as i32; // the leading bit's position in m
    let e = lsb_exp + top; // the unbiased exponent of the value
    let s = (sign as u64) << 63;
    if e >= -1022 {
        // normal: shift m so its leading bit sits at bit 52
        let frac = if top <= 52 { m << (52 - top) } else { m >> (top - 52) };
        s | (((e + 1023) as u64) << 52) | (frac & 0x000F_FFFF_FFFF_FFFF)
    } else {
        // double denormal: the lsb of the fraction weighs 2^-1074
        let shift = lsb_exp + 1074;
        s | (m << shift)
    }
}

/// Round the exact value sig / 2^127 * 2^exp (sig nonzero; any normalization) to `fmt`.
pub fn round_pack(sign: bool, exp: i32, sig: u128, fmt: Fmt, env: Env) -> (u64, Flags) {
    let mut flags = Flags::default();
    debug_assert!(sig != 0);
    let lz = sig.leading_zeros();
    let mut s = sig << lz;
    let mut e = exp - lz as i32;
    let p = fmt.prec();
    let tiny = e < fmt.emin();
    let mut adjusted = 0;
    if tiny {
        if env.ue {
            // Enabled underflow: deliver the rounded result with the exponent adjusted (PEM
            // table 3-16); UX is set whether or not the result is exact.
            e += fmt.adjust();
            adjusted = fmt.adjust();
            flags.underflow = true;
        } else {
            // Disabled: denormalize, then round at the format's minimum exponent.
            let shift = (fmt.emin() - e) as u32;
            s = shr_jam(s, shift);
            e = fmt.emin();
        }
    }
    // Keep p bits: the lsb of the kept part is bit (128 - p).
    let lsb = 128 - p;
    let rem = s & ((1u128 << lsb) - 1);
    let mut m = (s >> lsb) as u64;
    let half = 1u128 << (lsb - 1);
    let inexact = rem != 0;
    let up = match env.round {
        Round::Nearest => rem > half || (rem == half && m & 1 == 1),
        Round::Zero => false,
        Round::Up => inexact && !sign,
        Round::Down => inexact && sign,
    };
    if up {
        m += 1;
        if m == 1 << p {
            m >>= 1;
            e += 1;
        }
    }
    flags.inexact = inexact;
    flags.incremented = up;
    if tiny && !env.ue && inexact {
        flags.underflow = true;
    }
    if e > fmt.emax() {
        flags.overflow = true;
        if env.oe {
            e -= fmt.adjust();
        } else {
            // The default overflow result (PEM table 3-15): infinity, or the largest finite
            // number when the rounding mode points away from it. FR is undefined; we report
            // whether the magnitude went up to infinity.
            flags.inexact = true;
            let to_inf = match env.round {
                Round::Nearest => true,
                Round::Zero => false,
                Round::Up => !sign,
                Round::Down => sign,
            };
            flags.incremented = to_inf;
            let v = if to_inf { inf(sign) } else { make_double(sign, (1u64 << p) - 1, fmt.emax() - (p as i32 - 1)) };
            return (v, flags);
        }
    }
    let _ = adjusted;
    // m is the significand with its lsb weighing 2^(e - (p - 1)).
    (make_double(sign, m, e - (p as i32 - 1)), flags)
}

/// The value of an exactly-zero result of a sum: +0, or -0 when rounding toward -infinity
/// (PEM 3.3.2).
fn exact_zero_sum(env: Env) -> u64 {
    zero(env.round == Round::Down)
}

/// a + b (sub: a - b).
pub fn add(a: u64, b: u64, sub: bool, fmt: Fmt, env: Env) -> (u64, Flags) {
    let b = if sub { b ^ SIGN } else { b };
    let (sa, sb) = (sign_of(a), sign_of(b));
    let mut flags = Flags::default();
    if is_inf(a) || is_inf(b) {
        if is_inf(a) && is_inf(b) && sa != sb {
            flags.invalid = vx::ISI;
            return (DEFAULT_NAN, flags);
        }
        return (if is_inf(a) { a } else { b }, flags);
    }
    match (is_zero(a), is_zero(b)) {
        (true, true) => return (if sa == sb { a } else { exact_zero_sum(env) }, flags),
        (true, false) => return round_value(b, fmt, env),
        (false, true) => return round_value(a, fmt, env),
        _ => {}
    }
    let (ea, ma) = unpack(a);
    let (eb, mb) = unpack(b);
    // Leading bits at 125 (two bits of headroom for the carry); the smaller exponent's operand
    // shifted right with a sticky bit.
    let (mut xa, mut xb) = ((ma as u128) << 62, (mb as u128) << 62);
    let e = ea.max(eb);
    xa = shr_jam(xa, (e - ea) as u32);
    xb = shr_jam(xb, (e - eb) as u32);
    let (sign, r) = if sa == sb {
        (sa, xa + xb)
    } else if xa >= xb {
        (sa, xa - xb)
    } else {
        (sb, xb - xa)
    };
    if r == 0 {
        return (exact_zero_sum(env), flags);
    }
    round_pack(sign, e + 2, r, fmt, env)
}

/// A finite double rounded to `fmt` (the identity for Double).
pub fn round_value(d: u64, fmt: Fmt, env: Env) -> (u64, Flags) {
    if is_zero(d) || is_inf(d) || is_nan(d) {
        return (d, Flags::default());
    }
    let (e, m) = unpack(d);
    round_pack(sign_of(d), e, (m as u128) << 64, fmt, env)
}

pub fn mul(a: u64, b: u64, fmt: Fmt, env: Env) -> (u64, Flags) {
    let sign = sign_of(a) ^ sign_of(b);
    let mut flags = Flags::default();
    if (is_inf(a) && is_zero(b)) || (is_zero(a) && is_inf(b)) {
        flags.invalid = vx::IMZ;
        return (DEFAULT_NAN, flags);
    }
    if is_inf(a) || is_inf(b) {
        return (inf(sign), flags);
    }
    if is_zero(a) || is_zero(b) {
        return (zero(sign), flags);
    }
    let (ea, ma) = unpack(a);
    let (eb, mb) = unpack(b);
    let p = ma as u128 * mb as u128; // value p / 2^126 * 2^(ea + eb)
    round_pack(sign, ea + eb + 1, p, fmt, env)
}

pub fn div(a: u64, b: u64, fmt: Fmt, env: Env) -> (u64, Flags) {
    let sign = sign_of(a) ^ sign_of(b);
    let mut flags = Flags::default();
    if is_inf(a) && is_inf(b) {
        flags.invalid = vx::IDI;
        return (DEFAULT_NAN, flags);
    }
    if is_zero(a) && is_zero(b) {
        flags.invalid = vx::ZDZ;
        return (DEFAULT_NAN, flags);
    }
    if is_inf(a) {
        return (inf(sign), flags);
    }
    if is_zero(b) {
        flags.zero_divide = true;
        return (inf(sign), flags);
    }
    if is_zero(a) || is_inf(b) {
        return (zero(sign), flags);
    }
    let (ea, ma) = unpack(a);
    let (eb, mb) = unpack(b);
    let n = (ma as u128) << 64;
    let q = n / mb as u128;
    let sticky = (n % mb as u128 != 0) as u128;
    // value = q / 2^64 * 2^(ea - eb); with the sticky bit below: (2q | s) / 2^65.
    round_pack(sign, ea - eb + 62, (q << 1) | sticky, fmt, env)
}

/// A 256-bit unsigned integer as (high, low) for the fused multiply-add.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct U256(u128, u128);

impl U256 {
    fn shl(self, n: u32) -> U256 {
        match n {
            0 => self,
            1..=127 => U256((self.0 << n) | (self.1 >> (128 - n)), self.1 << n),
            128..=255 => U256(self.1 << (n - 128), 0),
            _ => U256(0, 0),
        }
    }
    fn shr_jam(self, n: u32) -> U256 {
        match n {
            0 => self,
            1..=127 => {
                let lost = self.1 & ((1u128 << n) - 1) != 0;
                U256(self.0 >> n, (self.1 >> n) | (self.0 << (128 - n)) | lost as u128)
            }
            128..=255 => {
                let lost = self.1 != 0 || self.0 & ((1u128 << (n - 128)) - 1) != 0;
                U256(0, (self.0 >> (n - 128)) | lost as u128)
            }
            _ => U256(0, (self.0 != 0 || self.1 != 0) as u128),
        }
    }
    fn add(self, o: U256) -> U256 {
        let (lo, c) = self.1.overflowing_add(o.1);
        U256(self.0 + o.0 + c as u128, lo)
    }
    fn sub(self, o: U256) -> U256 {
        let (lo, b) = self.1.overflowing_sub(o.1);
        U256(self.0 - o.0 - b as u128, lo)
    }
    fn is_zero(self) -> bool {
        self.0 == 0 && self.1 == 0
    }
    fn leading_zeros(self) -> u32 {
        if self.0 != 0 { self.0.leading_zeros() } else { 128 + self.1.leading_zeros() }
    }
}

/// a * c + b, fused (one rounding). The PowerPC operand order (frA, frC, frB).
pub fn mul_add(a: u64, c: u64, b: u64, fmt: Fmt, env: Env) -> (u64, Flags) {
    let mut flags = Flags::default();
    let ps = sign_of(a) ^ sign_of(c);
    if (is_inf(a) && is_zero(c)) || (is_zero(a) && is_inf(c)) {
        flags.invalid = vx::IMZ;
        return (DEFAULT_NAN, flags);
    }
    if is_inf(a) || is_inf(c) {
        if is_inf(b) && sign_of(b) != ps {
            flags.invalid = vx::ISI;
            return (DEFAULT_NAN, flags);
        }
        return (inf(ps), flags);
    }
    if is_inf(b) {
        return (b, flags);
    }
    if is_zero(a) || is_zero(c) {
        // An exact zero product: the sum's sign rules (PEM 3.3.2).
        if is_zero(b) {
            return (if ps == sign_of(b) { b } else { exact_zero_sum(env) }, flags);
        }
        return round_value(b, fmt, env);
    }
    let (ea, ma) = unpack(a);
    let (ec, mc) = unpack(c);
    let p = ma as u128 * mc as u128; // p / 2^126 * 2^(ea + ec)
    // X = p << 125: value = X * 2^scale.
    let mut scale = ea + ec - 251;
    let mut x = U256(0, p).shl(125);
    if is_zero(b) {
        return pack256(ps, x, scale, fmt, env);
    }
    let (eb, mb) = unpack(b);
    let bs = sign_of(b);
    // B in the same scale: mb * 2^(eb - 63) = (mb << shift) * 2^scale.
    let shift = eb - 63 - scale;
    let y = if shift > 189 {
        // b dwarfs the product: move the product down instead (no cancellation is possible).
        x = x.shr_jam((shift - 189) as u32);
        scale += shift - 189;
        U256(0, mb as u128).shl(189)
    } else if shift >= 0 {
        U256(0, mb as u128).shl(shift as u32)
    } else {
        U256(0, mb as u128).shr_jam((-shift) as u32)
    };
    let (sign, r) = if ps == bs {
        (ps, x.add(y))
    } else if x >= y {
        (ps, x.sub(y))
    } else {
        (bs, y.sub(x))
    };
    if r.is_zero() {
        return (exact_zero_sum(env), flags);
    }
    pack256(sign, r, scale, fmt, env)
}

/// Round r * 2^scale (r nonzero).
fn pack256(sign: bool, r: U256, scale: i32, fmt: Fmt, env: Env) -> (u64, Flags) {
    let lz = r.leading_zeros();
    let n = r.shl(lz);
    let sig = n.0 | (n.1 != 0) as u128;
    // value = (n >> 128) * 2^(scale - lz + 128) = sig / 2^127 * 2^(scale - lz + 255)
    round_pack(sign, scale - lz as i32 + 255, sig, fmt, env)
}

/// fctiw/fctiwz's conversion: a non-NaN double to a signed 32-bit integer in `round`. Out of
/// range (and infinities) is invalid (VXCVI) with the saturated value (PEM table 3-12).
pub fn to_i32(d: u64, round: Round) -> (i32, Flags) {
    let mut flags = Flags::default();
    let sign = sign_of(d);
    if is_inf(d) {
        flags.invalid = vx::CVI;
        return (if sign { i32::MIN } else { i32::MAX }, flags);
    }
    if is_zero(d) {
        return (0, flags);
    }
    let (e, m) = unpack(d);
    // |d| = m / 2^63 * 2^e. Integer part and the dropped fraction.
    let (int, frac_nonzero, half_cmp) = if e >= 63 {
        flags.invalid = vx::CVI;
        return (if sign { i32::MIN } else { i32::MAX }, flags);
    } else if e < -1 {
        (0u64, true, core::cmp::Ordering::Less)
    } else {
        let shift = 63 - e; // 1..=64
        let int = if shift >= 64 { 0 } else { m >> shift };
        let rem = if shift >= 64 { m } else { m & ((1u64 << shift) - 1) };
        let half = 1u128 << (shift - 1);
        (int, rem != 0, (rem as u128).cmp(&half))
    };
    let up = match round {
        Round::Nearest => half_cmp == core::cmp::Ordering::Greater || (half_cmp == core::cmp::Ordering::Equal && int & 1 == 1),
        Round::Zero => false,
        Round::Up => frac_nonzero && !sign,
        Round::Down => frac_nonzero && sign,
    };
    let mag = int as u128 + up as u128;
    let limit = if sign { 1u128 << 31 } else { (1u128 << 31) - 1 };
    if mag > limit {
        flags.invalid = vx::CVI;
        return (if sign { i32::MIN } else { i32::MAX }, flags);
    }
    flags.inexact = frac_nonzero;
    flags.incremented = up;
    let v = if sign { (mag as i64).wrapping_neg() as i32 } else { mag as i32 };
    (v, flags)
}

/// Compare two doubles (non-NaN): Less / Equal / Greater, with +0 = -0.
pub fn compare(a: u64, b: u64) -> core::cmp::Ordering {
    use core::cmp::Ordering::*;
    if is_zero(a) && is_zero(b) {
        return Equal;
    }
    let key = |d: u64| -> i128 {
        let mag = (d & !SIGN) as i128;
        if sign_of(d) { -mag } else { mag }
    };
    let (ka, kb) = (key(a), key(b));
    if ka < kb {
        Less
    } else if ka > kb {
        Greater
    } else {
        Equal
    }
}
