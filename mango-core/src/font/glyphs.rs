//! The substitute IPL font's generator, shared by `build.rs` (which writes the ROM image at build
//! time) and the crate's tests (std only: mango-core has no dependencies).
//!
//! The glyphs are a public-domain bitmap font (`font/ansi.bdf`, from X11 misc-fixed 10x20 by
//! `scripts/extract-font.py`; CLEAN-ROOM "The substitute IPL font"). The font file's header and
//! the Yay0 compression follow YAGCD 16.1 ("Yay0": the header, the decoder; 16.1.3 the font data)
//! and 10.3 (the ROM offsets; 10.3.6.2 the ANSI font: an I4 texture). The values YAGCD leaves
//! open, and the cells (see `ansi`), are ours.

/// One glyph of a BDF font: its code, advance, bounding box (width, height, x and y offsets) and
/// rows (the leftmost pixel in the top bit of the row's bytes, BDF's hex).
pub struct Glyph {
    pub code: u32,
    pub advance: u32,
    pub bbx: (u32, u32, i32, i32),
    pub rows: Vec<Vec<u8>>,
}

/// The glyphs of a BDF font (only what the font needs: ENCODING, DWIDTH, BBX, BITMAP).
pub fn parse_bdf(text: &str) -> Vec<Glyph> {
    let mut glyphs = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if !line.starts_with("STARTCHAR") {
            continue;
        }
        let mut g = Glyph { code: 0, advance: 0, bbx: (0, 0, 0, 0), rows: Vec::new() };
        for line in lines.by_ref() {
            let mut f = line.split_whitespace();
            match f.next() {
                Some("ENCODING") => g.code = f.next().unwrap().parse().unwrap(),
                Some("DWIDTH") => g.advance = f.next().unwrap().parse().unwrap(),
                Some("BBX") => {
                    let v: Vec<i32> = f.map(|n| n.parse().unwrap()).collect();
                    g.bbx = (v[0] as u32, v[1] as u32, v[2], v[3]);
                }
                Some("BITMAP") => {
                    for row in lines.by_ref() {
                        if row == "ENDCHAR" {
                            break;
                        }
                        let bytes = (0..row.len() / 2).map(|i| u8::from_str_radix(&row[2 * i..2 * i + 2], 16).unwrap());
                        g.rows.push(bytes.collect());
                    }
                    break;
                }
                _ => {}
            }
        }
        glyphs.push(g);
    }
    glyphs
}

/// The ANSI font's layout. F-Zero GX gives the decoded font 10120h bytes (bounded by variation,
/// CLEAN-ROOM "The substitute IPL font"), so the texture is 10000h bytes after a 120h-byte head:
/// one 512x256 I4 sheet. YAGCD 10.3.6.2's 512x512 sheet of 21 x 11 cells of 24x24 would not fit,
/// so the cells are ours: 16x24, 32 a row, 7 rows. Also ours: font type 0, characters 20h-FFh, '?' for an invalid one, the baseline 18
/// pixels down the cell (ascent 18, descent 6), no leading, the widths table right after the
/// 2Ch-byte header and the tiles at 120h.
pub mod ansi {
    pub const FIRST: u16 = 0x20;
    pub const LAST: u16 = 0xFF;
    pub const INVALID: u16 = b'?' as u16;
    pub const CELL_W: u32 = 16;
    pub const CELL_H: u32 = 24;
    pub const ASCENT: u32 = 18;
    pub const DESCENT: u32 = 6;
    pub const COLUMNS: u32 = 32;
    pub const ROWS: u32 = 7;
    pub const SHEET_W: u32 = 512;
    pub const SHEET_H: u32 = 256;
    /// I4 (GX texture format 0): 4 bits a texel.
    pub const FORMAT: u16 = 0;
    pub const SHEET_BYTES: u32 = SHEET_W * SHEET_H / 2;
    pub const WIDTHS: u32 = 0x2C;
    pub const TILES: u32 = 0x120;
}

/// The decoded ANSI font file (YAGCD 16.1.3): the header, a width a character, then the I4
/// texture of the cells in GX's tiled order (8x8-texel blocks of 32 bytes, left to right, then
/// down; two texels a byte, the left one in the high nibble). A set pixel is intensity 15.
pub fn ansi_font(glyphs: &[Glyph]) -> Vec<u8> {
    use ansi::*;
    let count = (LAST - FIRST + 1) as u32;
    let mut f = vec![0u8; (TILES + SHEET_BYTES) as usize];
    let widest = glyphs.iter().map(|g| g.advance).max().unwrap_or(0);
    let header: [u16; 17] = [
        0,
        FIRST,
        LAST,
        INVALID,
        ASCENT as u16,
        DESCENT as u16,
        widest as u16,
        0,
        CELL_W as u16,
        CELL_H as u16,
        (SHEET_BYTES >> 16) as u16,
        SHEET_BYTES as u16,
        FORMAT,
        COLUMNS as u16,
        ROWS as u16,
        SHEET_W as u16,
        SHEET_H as u16,
    ];
    for (i, v) in header.iter().enumerate() {
        f[2 * i..2 * i + 2].copy_from_slice(&v.to_be_bytes());
    }
    f[0x22..0x24].copy_from_slice(&(WIDTHS as u16).to_be_bytes());
    f[0x24..0x28].copy_from_slice(&TILES.to_be_bytes());
    f[0x28..0x2C].copy_from_slice(&SHEET_BYTES.to_be_bytes());
    // Every character has the font's advance (a fixed-width font), drawn or blank.
    for i in 0..count {
        f[(WIDTHS + i) as usize] = widest as u8;
    }
    for g in glyphs {
        let Some(index) = g.code.checked_sub(FIRST as u32).filter(|&i| i < count) else { continue };
        let (cx, cy) = (index % COLUMNS * CELL_W, index / COLUMNS * CELL_H);
        let (w, h, xoff, yoff) = g.bbx;
        // The glyph's top row sits (yoff + h) above the baseline.
        let top = ASCENT as i32 - (yoff + h as i32);
        for (r, row) in g.rows.iter().enumerate() {
            for c in 0..w {
                if row[(c / 8) as usize] & (0x80 >> (c % 8)) == 0 {
                    continue;
                }
                let x = cx as i32 + xoff + c as i32;
                let y = cy as i32 + top + r as i32;
                if !(0..CELL_W as i32).contains(&(x - cx as i32)) || !(0..CELL_H as i32).contains(&(y - cy as i32)) {
                    continue;
                }
                set_i4(&mut f[TILES as usize..], SHEET_W, x as u32, y as u32, 15);
            }
        }
    }
    f
}

/// One texel of an I4 texture `width` texels wide, in GX's tiled order.
pub fn set_i4(tex: &mut [u8], width: u32, x: u32, y: u32, v: u8) {
    let block = (y / 8 * (width / 8) + x / 8) * 32;
    let at = (block + y % 8 * 4 + x % 8 / 2) as usize;
    tex[at] = if x % 2 == 0 { (tex[at] & 0x0F) | v << 4 } else { (tex[at] & 0xF0) | v };
}

/// One texel of an I4 texture (the inverse of `set_i4`).
pub fn get_i4(tex: &[u8], width: u32, x: u32, y: u32) -> u8 {
    let block = (y / 8 * (width / 8) + x / 8) * 32;
    let b = tex[(block + y % 8 * 4 + x % 8 / 2) as usize];
    if x % 2 == 0 { b >> 4 } else { b & 0xF }
}

/// Yay0, as YAGCD 16.1 decodes it: "Yay0", the decoded size, the offsets of the link table and of
/// the byte stream, then 32-bit mask words from 10h (bit 31 first: 1 copies the next byte of the
/// byte stream, 0 takes the next 16-bit link: its low 12 bits are the distance back less one,
/// its top four the length less two, or 0 for a length of the next stream byte plus 18).
pub fn yay0_decode(src: &[u8]) -> Option<Vec<u8>> {
    let r32 = |a: usize| src.get(a..a + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if src.get(..4)? != b"Yay0" {
        return None;
    }
    let size = r32(4)? as usize;
    let (mut link, mut chunk) = (r32(8)? as usize, r32(12)? as usize);
    let mut out = Vec::with_capacity(size);
    let (mut mask_at, mut mask, mut bits) = (16usize, 0u32, 0);
    while out.len() < size {
        if bits == 0 {
            mask = r32(mask_at)?;
            mask_at += 4;
            bits = 32;
        }
        if mask & 0x8000_0000 != 0 {
            out.push(*src.get(chunk)?);
            chunk += 1;
        } else {
            let l = u16::from_be_bytes([*src.get(link)?, *src.get(link + 1)?]);
            link += 2;
            let back = (l & 0xFFF) as usize + 1;
            let len = match l >> 12 {
                0 => {
                    chunk += 1;
                    *src.get(chunk - 1)? as usize + 18
                }
                n => n as usize + 2,
            };
            let from = out.len().checked_sub(back)?;
            for i in 0..len {
                out.push(out[from + i]);
            }
        }
        mask <<= 1;
        bits -= 1;
    }
    out.truncate(size);
    Some(out)
}

/// Our Yay0 encoder: greedy longest matches (3 to 273 bytes, up to 4096 back) found through hash
/// chains of three-byte prefixes, with one step of lazy matching. Deterministic.
pub fn yay0_encode(data: &[u8]) -> Vec<u8> {
    const WINDOW: usize = 4096;
    const MAX: usize = 273;
    const DEPTH: usize = 1024;
    let mut head = vec![usize::MAX; 1 << 16];
    let mut prev = vec![usize::MAX; data.len()];
    let key = |i: usize| ((data[i] as usize) << 8 ^ (data[i + 1] as usize) << 4 ^ data[i + 2] as usize) & 0xFFFF;
    let mut inserted = 0usize;
    let mut insert_to = |i: usize, head: &mut Vec<usize>, prev: &mut Vec<usize>| {
        while inserted < i && inserted + 2 < data.len() {
            let k = key(inserted);
            prev[inserted] = head[k];
            head[k] = inserted;
            inserted += 1;
        }
    };
    let best = |i: usize, head: &Vec<usize>, prev: &Vec<usize>| -> (usize, usize) {
        if i + 2 >= data.len() {
            return (0, 0);
        }
        let (mut len, mut dist) = (0, 0);
        let mut j = head[key(i)];
        let mut depth = 0;
        while j != usize::MAX && i - j <= WINDOW && depth < DEPTH {
            let n = data[j..].iter().zip(&data[i..]).take(MAX).take_while(|(a, b)| a == b).count();
            if n > len {
                (len, dist) = (n, i - j);
                if n == MAX {
                    break;
                }
            }
            j = prev[j];
            depth += 1;
        }
        if len >= 3 { (len, dist) } else { (0, 0) }
    };
    let (mut masks, mut links, mut chunks) = (Vec::new(), Vec::new(), Vec::new());
    let (mut mask, mut bits) = (0u32, 0);
    let mut push_bit = |bit: bool, masks: &mut Vec<u32>| {
        mask = mask << 1 | bit as u32;
        bits += 1;
        if bits == 32 {
            masks.push(mask);
            (mask, bits) = (0, 0);
        }
    };
    let mut i = 0;
    while i < data.len() {
        insert_to(i, &mut head, &mut prev);
        let (len, dist) = best(i, &head, &prev);
        if len > 0 {
            insert_to(i + 1, &mut head, &mut prev);
            let (next, _) = best(i + 1, &head, &prev);
            if next > len {
                push_bit(true, &mut masks);
                chunks.push(data[i]);
                i += 1;
                continue;
            }
            push_bit(false, &mut masks);
            if len <= 17 {
                links.push(((len as u16 - 2) << 12) | (dist as u16 - 1));
            } else {
                links.push(dist as u16 - 1);
                chunks.push((len - 18) as u8);
            }
            i += len;
        } else {
            push_bit(true, &mut masks);
            chunks.push(data[i]);
            i += 1;
        }
    }
    if bits > 0 {
        masks.push(mask << (32 - bits));
    }
    let link_at = 16 + 4 * masks.len();
    let chunk_at = link_at + 2 * links.len();
    let mut out = Vec::with_capacity(chunk_at + chunks.len());
    out.extend_from_slice(b"Yay0");
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&(link_at as u32).to_be_bytes());
    out.extend_from_slice(&(chunk_at as u32).to_be_bytes());
    for m in masks {
        out.extend_from_slice(&m.to_be_bytes());
    }
    for l in links {
        out.extend_from_slice(&l.to_be_bytes());
    }
    out.extend_from_slice(&chunks);
    out
}
