//! The substitute IPL font: what the IPL chip's mask ROM holds for a game that reads the system
//! font from it (F-Zero GX reads 3000h bytes at 1FCF00h and needs a Yay0 image). We have no IPL,
//! so the font is our own: public-domain glyphs (`font/ansi.bdf`) laid out as YAGCD 16.1.3
//! describes, compressed as Yay0 (YAGCD 16.1), built by `build.rs` (CLEAN-ROOM "The substitute
//! IPL font").
//! Everything else in the ROM reads as zeros.

#[allow(dead_code)]
pub mod glyphs;

/// The ANSI font's ROM image (Windows-1252 20h-FFh), at its ROM address (YAGCD 10.3).
static ANSI: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ansi.yay0"));
pub const ANSI_ADDRESS: u32 = 0x1F_CF00;

/// The mask ROM's byte at `address`.
pub fn rom_byte(address: u32) -> u8 {
    address.checked_sub(ANSI_ADDRESS).and_then(|i| ANSI.get(i as usize)).copied().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::glyphs::*;
    use super::*;

    fn decoded() -> Vec<u8> {
        let image: Vec<u8> = (0..0x3000).map(|i| rom_byte(ANSI_ADDRESS + i)).collect();
        yay0_decode(&image).expect("the ROM's ANSI font decodes")
    }

    fn r16(f: &[u8], a: usize) -> u16 {
        u16::from_be_bytes([f[a], f[a + 1]])
    }

    /// The ROM's font decodes back to YAGCD 16.1.3's header with our metrics.
    #[test]
    fn the_rom_font_decodes_to_its_header() {
        let f = decoded();
        assert_eq!(rom_byte(ANSI_ADDRESS - 1), 0);
        assert_eq!(&[rom_byte(ANSI_ADDRESS), rom_byte(ANSI_ADDRESS + 1)], b"Ya");
        assert_eq!((r16(&f, 2), r16(&f, 4), r16(&f, 6)), (0x20, 0xFF, b'?' as u16), "first, last, invalid");
        assert_eq!((r16(&f, 8), r16(&f, 0xA), r16(&f, 0xC)), (18, 6, 10), "ascent, descent, widest");
        assert_eq!((r16(&f, 0x10), r16(&f, 0x12)), (16, 24), "the cell");
        assert_eq!((r16(&f, 0x18), r16(&f, 0x1A), r16(&f, 0x1C), r16(&f, 0x1E), r16(&f, 0x20)), (0, 32, 7, 512, 256));
        assert_eq!(r16(&f, 0x22) as u32, ansi::WIDTHS);
        assert_eq!(u32::from_be_bytes(f[0x24..0x28].try_into().unwrap()), ansi::TILES);
        // F-Zero GX's buffer for it (bounded by variation: CLEAN-ROOM, "The substitute IPL font").
        assert_eq!(f.len(), 0x10120);
        assert!(f[0x2C..0x2C + 224].iter().all(|&w| w == 10), "every width 10");
    }

    /// Glyph metrics from the texture: 'A' (index 21h, column 1, row 1) is drawn within its
    /// 10-pixel advance and between the cap height and the baseline; the space is blank; 'g'
    /// descends below the baseline.
    #[test]
    fn the_glyphs_sit_in_their_cells() {
        let f = decoded();
        let tex = &f[ansi::TILES as usize..];
        let ink = |c: u8| -> Vec<(u32, u32)> {
            let i = (c - 0x20) as u32;
            let (cx, cy) = (i % 32 * 16, i / 32 * 24);
            let mut v = Vec::new();
            for y in 0..24 {
                for x in 0..16 {
                    if get_i4(tex, 512, cx + x, cy + y) != 0 {
                        v.push((x, y));
                    }
                }
            }
            v
        };
        assert!(ink(b' ').is_empty());
        let a = ink(b'A');
        assert!(!a.is_empty() && a.iter().all(|&(x, y)| x < 10 && (2..18).contains(&y)), "{a:?}");
        assert!(a.iter().any(|&(_, y)| y == 17), "'A' stands on the baseline");
        assert!(ink(b'g').iter().any(|&(_, y)| y >= 18), "'g' descends");
        assert!(!ink(0xE9).is_empty(), "e acute (Windows-1252)");
    }

    /// The encoder's output decodes to its input: runs longer than 273, matches at the window's
    /// edge, overlapping copies.
    #[test]
    fn yay0_round_trips() {
        let mut data = vec![0u8; 5000];
        data.extend((0..3000u32).map(|i| (i * 7 % 251) as u8));
        data.extend_from_slice(b"abcabcabcabcabcabc");
        data.extend((0..5000u32).map(|i| (i % 4096 % 13) as u8));
        let enc = yay0_encode(&data);
        assert!(enc.len() < data.len() / 2);
        assert_eq!(yay0_decode(&enc).unwrap(), data);
        assert_eq!(yay0_decode(&yay0_encode(&[])).unwrap(), Vec::<u8>::new());
        assert_eq!(yay0_decode(&yay0_encode(b"x")).unwrap(), b"x");
    }
}
