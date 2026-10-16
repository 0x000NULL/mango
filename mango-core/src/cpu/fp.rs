//! The single <-> double conversions of the floating-point loads and stores, bit for bit as the
//! PEM's Appendix D.6 and D.7 models them (never through the host's float conversion, which may
//! quiet signalling NaNs or flush denormals).

/// D.6: a single-precision word as the double an FPR holds.
pub fn single_to_double(w: u32) -> u64 {
    let w = w as u64;
    let exp = (w >> 23) & 0xFF;
    let frac = w & 0x7F_FFFF;
    if exp == 0 && frac != 0 {
        // Denormalized: normalize into the double's wider exponent range.
        let sign = w >> 31;
        let mut e: i64 = -126;
        let mut f = frac << 29; // the 23 fraction bits at the top of a 52-bit fraction
        while f & (1 << 52) == 0 {
            f <<= 1;
            e -= 1;
        }
        (sign << 63) | (((e + 1023) as u64) << 52) | (f & 0x000F_FFFF_FFFF_FFFF)
    } else {
        // Normalized, and also Infinity, NaN and zero: bits 0-1 kept, bit 1 (or its complement
        // for normalized operands) replicated three times, the rest shifted in.
        let top = (w >> 30) & 3;
        let b1 = (w >> 30) & 1;
        let rep = if exp != 0 && exp != 255 { b1 ^ 1 } else { b1 };
        (top << 62) | (rep * 0b111) << 59 | ((w & 0x3FFF_FFFF) << 29)
    }
}

/// D.7: the single-precision word a double stores as.
pub fn double_to_single(d: u64) -> u32 {
    let exp = (d >> 52) & 0x7FF;
    if (874..=896).contains(&exp) && d & 0x7FFF_FFFF_FFFF_FFFF != 0 {
        // Denormalization required.
        let sign = (d >> 63) as u32;
        let mut e = exp as i64 - 1023;
        let mut frac = (1u64 << 52) | (d & 0x000F_FFFF_FFFF_FFFF);
        while e < -126 {
            frac >>= 1;
            e += 1;
        }
        (sign << 31) | ((frac >> 29) as u32 & 0x7F_FFFF)
    } else {
        // No denormalization required (and, below 874, the PEM leaves the word undefined: we use
        // the same bit selection; CLEAN-ROOM).
        ((d >> 32) as u32 & 0xC000_0000) | ((d >> 29) as u32 & 0x3FFF_FFFF)
    }
}
