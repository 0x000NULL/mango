//! Pictures for the generic drawing code.
//!
//! * The game: the core's frame in 0RGB (15- or 24-bit colour already expanded to 8 bits),
//!   scaled straight into the window's canvas at 4:3 (`screens::game::blit_fit_rgb`), so no
//!   precision is lost on the way.
//! * Slot pictures and library art: the 4:3 256x192 picture in BGR555 (the slot file's format,
//!   see `glue`), drawn through the 32768-entry [`color_lut`] (`Canvas::blit_indexed`), 5 bits to
//!   8 by replication (`v << 3 | v >> 2`).
//! * The brand marks: their own small table (`mark_lut`).

use crate::ui::mark::{Px, SPRITE, Sprite};
use crate::ui::tokens::{Rgb, pixel as tok};
use std::sync::OnceLock;

pub fn pack(c: Rgb) -> u32 {
    (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32
}

pub fn unpack(c: u32) -> Rgb {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

/// One 5-bit channel to 8 bits by replicating the top bits.
#[inline]
pub fn expand5(v: u16) -> u8 {
    let v = (v & 0x1F) as u8;
    v << 3 | v >> 2
}

/// BGR555 (red in the low bits) to RGB888.
#[inline]
pub fn bgr555_rgb(c: u16) -> Rgb {
    [expand5(c), expand5(c >> 5), expand5(c >> 10)]
}

/// RGB888 to BGR555 (the top five bits of each channel).
pub fn rgb_bgr555(c: Rgb) -> u16 {
    (c[0] as u16 >> 3) | (c[1] as u16 >> 3) << 5 | (c[2] as u16 >> 3) << 10
}

/// BGR555 -> 0RGB8888 for every colour (32768 entries).
pub fn color_lut() -> &'static [u32] {
    static LUT: OnceLock<Vec<u32>> = OnceLock::new();
    LUT.get_or_init(|| (0..0x8000u16).map(|c| pack(bgr555_rgb(c))).collect())
}

/// A BGR555 picture (a slot frame) as packed RGB8.
pub fn bgr555_frame_rgb(fb: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(fb.len() * 3);
    for &p in fb {
        out.extend_from_slice(&bgr555_rgb(p));
    }
    out
}

/// A BGR555 picture as 0RGB (a slot picture shown where the game would be).
pub fn bgr555_frame_0rgb(fb: &[u16]) -> Vec<u32> {
    let lut = color_lut();
    fb.iter().map(|&p| lut[(p & 0x7FFF) as usize]).collect()
}

/// Rec. 601 luma of a BGR555 colour, as a BGR555 grey (a save state that cannot be loaded).
pub fn grey555(c: u16) -> u16 {
    let [r, g, b] = bgr555_rgb(c);
    let y = ((r as u32 * 299 + g as u32 * 587 + b as u32 * 114 + 500) / 1000) as u8;
    rgb_bgr555([y, y, y])
}

// --- the brand marks --------------------------------------------------------------------------

/// Texels of the mark table (`mark_lut`); bit 15 is transparent.
pub const CREAM: u16 = 0;
pub const SHADE: u16 = 1;
pub const INK: u16 = 2;
pub const RED: u16 = 3;
pub const DIM: u16 = 4;

/// The Pixel palette of the marks and the empty library's screen.
pub fn mark_lut() -> &'static [u32] {
    static LUT: OnceLock<[u32; 6]> = OnceLock::new();
    LUT.get_or_init(|| [tok::CREAM, tok::SHADE, tok::INK, tok::RED, tok::DIM, tok::EMPTY].map(pack))
}

/// RGB of a mark texel.
pub fn mark_rgb(t: u16) -> Rgb {
    unpack(mark_lut()[(t & 7) as usize])
}

/// The mark on paper: ink, cream, shade and red, the rest transparent.
pub fn mark_paper(s: &Sprite) -> [u16; SPRITE * SPRITE] {
    s.bgr555(|p| match p {
        Px::Ink => Some(INK),
        Px::Cream => Some(CREAM),
        Px::Red => Some(RED),
        Px::Shade => Some(SHADE),
        Px::None => None,
    })
}

/// The mark on an ink screen: the outline in cream, the seeds in red, the rest transparent.
pub fn mark_night(s: &Sprite) -> [u16; SPRITE * SPRITE] {
    s.bgr555(|p| match p {
        Px::Ink => Some(CREAM),
        Px::Red => Some(RED),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgr555_expands_by_replication() {
        let l = color_lut();
        assert_eq!(l.len(), 32768);
        assert_eq!(l[0], 0);
        assert_eq!(l[0x7FFF], 0xFFFFFF);
        assert_eq!(l[0x001F], 0xFF0000, "red is the low five bits");
        assert_eq!(l[0x03E0], 0x00FF00);
        assert_eq!(l[0x7C00], 0x0000FF);
        for v in 0..32u16 {
            let e = ((v << 3) | (v >> 2)) as u32;
            assert_eq!(l[v as usize], e << 16);
            assert_eq!(l[(v << 5) as usize], e << 8);
            assert_eq!(l[(v << 10) as usize], e);
        }
        for c in [0u16, 0x1F, 0x3E0, 0x7C00, 0x7FFF, 0x1234] {
            assert_eq!(rgb_bgr555(bgr555_rgb(c)), c, "round trip {c:04X}");
            assert_eq!(crate::glue::bgr555(l[c as usize]), c, "and through 0RGB");
        }
        assert_eq!(bgr555_frame_0rgb(&[0x001F, 0x7C00]), vec![0xFF0000, 0x0000FF]);
        let g = bgr555_rgb(grey555(0x001F));
        assert!(g[0] == g[1] && g[1] == g[2]);
    }

    #[test]
    fn mark_table() {
        assert_eq!(mark_rgb(CREAM), tok::CREAM);
        assert_eq!(mark_rgb(SHADE), tok::SHADE);
        assert_eq!(mark_rgb(INK), tok::INK);
        assert_eq!(mark_rgb(RED), tok::RED);
        assert_eq!(mark_rgb(DIM), tok::DIM);
        assert_eq!(mark_rgb(5), tok::EMPTY);
    }
}
