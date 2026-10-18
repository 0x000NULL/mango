//! The pixel type: `font5x5` is the bitmap font (Silkscreen-like caps on an 8 px line). The
//! pause panel sets the fruit's name and number in it ("OLIVE No.9", the only place the pixel
//! face appears), at whole-number scales so every dot stays square. It is never drawn over the
//! game picture.

pub mod font5x5;

use crate::ui::{Canvas, Rgb};

/// Draw `text` with every glyph dot a `scale` x `scale` block, top-left at (x, y). Returns the
/// width drawn.
pub fn pixel_text(cv: &mut Canvas, x: f32, y: f32, text: &str, scale: f32, c: Rgb) -> f32 {
    let (x, y) = (x.round(), y.round());
    let mut cx = x;
    for ch in text.chars() {
        let g = font5x5::glyph(ch);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..font5x5::GLYPH_W {
                if bits & (0b10000 >> col) != 0 {
                    cv.fill_rect(cx + col as f32 * scale, y + row as f32 * scale, scale, scale, c);
                }
            }
        }
        cx += font5x5::ADVANCE as f32 * scale;
    }
    pixel_width(text, scale)
}

/// Width of `text` in the pixel face at `scale` (no trailing gap).
pub fn pixel_width(text: &str, scale: f32) -> f32 {
    font5x5::width(text) as f32 * scale
}

/// Height of a line of pixel caps at `scale`.
pub fn pixel_height(scale: f32) -> f32 {
    font5x5::GLYPH_H as f32 * scale
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Fonts;

    #[test]
    fn pixel_text_draws_whole_blocks() {
        let mut cv = Canvas::new(80, 20, Fonts::new());
        cv.clear([0, 0, 0]);
        let w = pixel_text(&mut cv, 2.0, 2.0, "OL", 3.0, [255, 255, 255]);
        assert_eq!(w, (2 * 6 - 1) as f32 * 3.0);
        assert_eq!(pixel_height(3.0), 15.0);
        // 'O' row 0 is .###. : column 1 lit, as a 3x3 block
        assert_eq!(cv.pixel(2 + 3, 2), [255, 255, 255]);
        assert_eq!(cv.pixel(2 + 5, 4), [255, 255, 255]);
        assert_eq!(cv.pixel(2, 2), [0, 0, 0]);
    }
}
