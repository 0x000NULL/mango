//! Texture sampling: the texture registers (YAGCD 5.11.1, TX_SETMODE0/1, TX_SETIMAGE0-3,
//! TX_SETTLUT), the texel formats (YAGCD 17) laid out in 32-byte tiles (YAGCD 17.14), CMPR as the
//! S3TC/DXT1 block (Khronos EXT_texture_compression_s3tc) in YAGCD's big-endian order, and the
//! TLUTs loaded by TX_LOADTLUT0/1.
//!
//! Our choices (CLEAN-ROOM, COMPAT), checked against titles: tile sizes by YAGCD's 32-byte rule
//! (4-bit 8x8, 8-bit 8x4, 16-bit 4x4; RGBA8 a 4x4 tile in two 32-byte halves, AR then GB); 4-bit
//! texels high nibble first; IA4 alpha in the high nibble, IA8 alpha in the first byte; the
//! intensity formats' alpha equal to the intensity; RGB5A3 as YAGCD's RGB5A1 (bit 15 set) or
//! RGB4A3 (bit 15 clear); TLUT offsets in 512-byte units of a 512 KB TLUT memory, loads counted in
//! 32-byte lines; CMPR's 3-color mode index 3 as DXT1's transparent black.

use mango_core::gx::GxState;

pub const TLUT_BYTES: usize = 0x80000;

/// The BP register of texture map `n`'s TX_SETMODE0 + `k` (k: 0 SETMODE0, 4 SETMODE1, 8
/// SETIMAGE0, 0Ch SETIMAGE1, 10h SETIMAGE2, 14h SETIMAGE3, 18h SETTLUT).
fn tx(state: &GxState, n: usize, k: usize) -> u32 {
    let base = if n < 4 { 0x80 + n } else { 0xA0 + n - 4 };
    state.bp[base + k]
}

/// Tile geometry: (width, height, bytes).
fn tile(fmt: u32) -> (u32, u32, u32) {
    match fmt {
        0 | 8 | 14 => (8, 8, 32),
        1 | 2 | 9 => (8, 4, 32),
        6 => (4, 4, 64),
        _ => (4, 4, 32),
    }
}

/// The bytes of one mip level.
pub fn level_bytes(fmt: u32, w: u32, h: u32) -> u32 {
    let (tw, th, tb) = tile(fmt);
    w.div_ceil(tw) * h.div_ceil(th) * tb
}

fn be16(ram: &[u8], a: usize) -> u16 {
    match ram.get(a..a + 2) {
        Some(b) => u16::from_be_bytes([b[0], b[1]]),
        None => 0,
    }
}

fn byte(ram: &[u8], a: usize) -> u8 {
    ram.get(a).copied().unwrap_or(0)
}

fn x5(v: u16) -> u8 {
    ((v << 3) | (v >> 2)) as u8
}
fn x6(v: u16) -> u8 {
    ((v << 2) | (v >> 4)) as u8
}

pub fn rgb565(v: u16) -> [u8; 4] {
    [x5((v >> 11) & 31), x6((v >> 5) & 63), x5(v & 31), 255]
}

pub fn rgb5a3(v: u16) -> [u8; 4] {
    if v & 0x8000 != 0 {
        [x5((v >> 10) & 31), x5((v >> 5) & 31), x5(v & 31), 255]
    } else {
        let a = ((v >> 12) & 7) as u8;
        [((v >> 8) & 15) as u8 * 17, ((v >> 4) & 15) as u8 * 17, (v & 15) as u8 * 17, (a << 5) | (a << 2) | (a >> 1)]
    }
}

fn ia8(v: u16) -> [u8; 4] {
    let (a, i) = ((v >> 8) as u8, v as u8);
    [i, i, i, a]
}

/// A texture map's state for one primitive.
#[derive(Clone, Copy, Debug)]
pub struct TexMap {
    pub fmt: u32,
    pub width: u32,
    pub height: u32,
    pub base: usize,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub mag_linear: bool,
    pub min_filter: u32,
    pub lod_bias: f32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub tlut_fmt: u32,
    pub tlut_at: usize,
}

impl TexMap {
    pub fn new(state: &GxState, n: usize) -> TexMap {
        let m0 = tx(state, n, 0);
        let m1 = tx(state, n, 4);
        let i0 = tx(state, n, 8);
        let i3 = tx(state, n, 0x14);
        let tl = tx(state, n, 0x18);
        let bias = (((m0 >> 9) & 0xFF) as u8 as i8) as f32 / 32.0;
        TexMap {
            fmt: (i0 >> 20) & 0xF,
            width: (i0 & 0x3FF) + 1,
            height: ((i0 >> 10) & 0x3FF) + 1,
            base: (((i3 & 0x00FF_FFFF) << 5) & 0x01FF_FFFF) as usize,
            wrap_s: m0 & 3,
            wrap_t: (m0 >> 2) & 3,
            mag_linear: m0 & 0x10 != 0,
            min_filter: (m0 >> 5) & 7,
            lod_bias: bias,
            min_lod: (m1 & 0xFF) as f32 / 16.0,
            max_lod: ((m1 >> 8) & 0xFF) as f32 / 16.0,
            tlut_fmt: (tl >> 10) & 3,
            tlut_at: ((tl & 0x3FF) as usize) << 9,
        }
    }

    fn palette(&self, tlut: &[u8], i: usize) -> [u8; 4] {
        let v = be16(tlut, (self.tlut_at + 2 * i) % TLUT_BYTES);
        match self.tlut_fmt {
            0 => ia8(v),
            1 => rgb565(v),
            _ => rgb5a3(v),
        }
    }

    /// The texel at (x, y) of a level whose data starts at `base`, `w` texels wide.
    fn texel(&self, ram: &[u8], tlut: &[u8], base: usize, w: u32, x: u32, y: u32) -> [u8; 4] {
        let (tw, th, tb) = tile(self.fmt);
        let t = (y / th) * w.div_ceil(tw) + x / tw;
        let (ix, iy) = (x % tw, y % th);
        let at = base + (t * tb) as usize;
        let n4 = |ram: &[u8]| {
            let b = byte(ram, at + ((iy * 8 + ix) / 2) as usize);
            if ix & 1 == 0 { b >> 4 } else { b & 15 }
        };
        let b8 = |ram: &[u8]| byte(ram, at + (iy * 8 + ix) as usize);
        let h16 = |ram: &[u8]| be16(ram, at + ((iy * 4 + ix) * 2) as usize);
        match self.fmt {
            0 => {
                let i = n4(ram) * 17;
                [i, i, i, i]
            }
            1 => {
                let i = b8(ram);
                [i, i, i, i]
            }
            2 => {
                let b = b8(ram);
                let (a, i) = ((b >> 4) * 17, (b & 15) * 17);
                [i, i, i, a]
            }
            3 => ia8(h16(ram)),
            4 => rgb565(h16(ram)),
            5 => rgb5a3(h16(ram)),
            6 => {
                let o = at + ((iy * 4 + ix) * 2) as usize;
                [byte(ram, o + 1), byte(ram, o + 32), byte(ram, o + 33), byte(ram, o)]
            }
            8 => self.palette(tlut, n4(ram) as usize),
            9 => self.palette(tlut, b8(ram) as usize),
            10 => self.palette(tlut, (h16(ram) & 0x3FFF) as usize),
            14 => {
                let blk = at + (((iy / 4) * 2 + ix / 4) * 8) as usize;
                let (c0, c1) = (be16(ram, blk), be16(ram, blk + 2));
                let bits = (byte(ram, blk + 4 + (iy % 4) as usize) >> (6 - 2 * (ix % 4))) & 3;
                cmpr(c0, c1, bits)
            }
            _ => [0, 0, 0, 255],
        }
    }

    /// The level-`l` texel at signed (x, y), wrapped.
    fn fetch(&self, ram: &[u8], tlut: &[u8], l: u32, x: i32, y: i32) -> [u8; 4] {
        let mut base = self.base;
        for k in 0..l {
            base += level_bytes(self.fmt, (self.width >> k).max(1), (self.height >> k).max(1)) as usize;
        }
        let (w, h) = ((self.width >> l).max(1), (self.height >> l).max(1));
        let x = wrap(x, w, self.wrap_s);
        let y = wrap(y, h, self.wrap_t);
        self.texel(ram, tlut, base, w, x, y)
    }

    /// The palette formats (C4, C8, C14X2): how many TLUT entries they index, else 0.
    pub fn palette_entries(&self) -> usize {
        match self.fmt {
            8 => 16,
            9 => 256,
            10 => 0x4000,
            _ => 0,
        }
    }

    /// The deepest level sampling can reach: 0 unless the min filter uses mipmaps, else the
    /// last level, limited by MAX_LOD (as `sample`).
    pub fn top_level(&self) -> u32 {
        if matches!(self.min_filter & 3, 1 | 2) { self.levels().min(self.max_lod.ceil() as u32) } else { 0 }
    }

    /// RAM bytes of levels 0..=`top`, from `base`.
    pub fn bytes(&self, top: u32) -> usize {
        (0..=top).map(|k| level_bytes(self.fmt, (self.width >> k).max(1), (self.height >> k).max(1)) as usize).sum()
    }

    /// Level `l` decoded to RGBA8, row by row.
    pub fn decode_level(&self, ram: &[u8], tlut: &[u8], l: u32) -> Vec<u8> {
        let (w, h) = ((self.width >> l).max(1), (self.height >> l).max(1));
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                out.extend_from_slice(&self.fetch(ram, tlut, l, x, y));
            }
        }
        out
    }

    pub fn levels(&self) -> u32 {
        let mut n = 0;
        while (self.width >> n) > 1 || (self.height >> n) > 1 {
            n += 1;
        }
        n
    }

    fn sample_level(&self, ram: &[u8], tlut: &[u8], l: u32, u: f32, v: f32, linear: bool) -> [f32; 4] {
        let (u, v) = (u / (1u32 << l) as f32, v / (1u32 << l) as f32);
        if !linear {
            let c = self.fetch(ram, tlut, l, u.floor() as i32, v.floor() as i32);
            return c.map(|x| x as f32);
        }
        let (u, v) = (u - 0.5, v - 0.5);
        let (x0, y0) = (u.floor(), v.floor());
        let (fx, fy) = (u - x0, v - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let t00 = self.fetch(ram, tlut, l, x0, y0);
        let t10 = self.fetch(ram, tlut, l, x0 + 1, y0);
        let t01 = self.fetch(ram, tlut, l, x0, y0 + 1);
        let t11 = self.fetch(ram, tlut, l, x0 + 1, y0 + 1);
        let mut out = [0.0; 4];
        for (i, o) in out.iter_mut().enumerate() {
            let top = t00[i] as f32 * (1.0 - fx) + t10[i] as f32 * fx;
            let bot = t01[i] as f32 * (1.0 - fx) + t11[i] as f32 * fx;
            *o = top * (1.0 - fy) + bot * fy;
        }
        out
    }

    /// Sample at texel coordinates (u, v) with level of detail `lod` (log2 of the texel
    /// footprint, before the bias).
    pub fn sample(&self, ram: &[u8], tlut: &[u8], u: f32, v: f32, lod: f32) -> [u8; 4] {
        let lod = (lod + self.lod_bias).clamp(self.min_lod, self.max_lod);
        let c = if lod <= 0.0 {
            self.sample_level(ram, tlut, 0, u, v, self.mag_linear)
        } else {
            let linear = self.min_filter >= 4;
            let top = self.levels().min(self.max_lod.ceil() as u32);
            match self.min_filter & 3 {
                1 => self.sample_level(ram, tlut, (lod.round() as u32).min(top), u, v, linear),
                2 => {
                    let l0 = (lod.floor() as u32).min(top);
                    let l1 = (l0 + 1).min(top);
                    let f = lod - lod.floor();
                    let a = self.sample_level(ram, tlut, l0, u, v, linear);
                    let b = self.sample_level(ram, tlut, l1, u, v, linear);
                    let mut o = [0.0; 4];
                    for i in 0..4 {
                        o[i] = a[i] * (1.0 - f) + b[i] * f;
                    }
                    o
                }
                _ => self.sample_level(ram, tlut, 0, u, v, linear),
            }
        };
        c.map(|x| (x + 0.5).clamp(0.0, 255.0) as u8)
    }
}

fn wrap(x: i32, size: u32, mode: u32) -> u32 {
    let s = size as i32;
    match mode {
        1 => (x & (s - 1).max(0)) as u32 % size,
        2 => {
            let p = x.rem_euclid(2 * s);
            (if p >= s { 2 * s - 1 - p } else { p }) as u32
        }
        _ => x.clamp(0, s - 1) as u32,
    }
}

/// A CMPR (DXT1) texel from the block's two colors and its 2-bit index.
pub fn cmpr(c0: u16, c1: u16, i: u8) -> [u8; 4] {
    let (a, b) = (rgb565(c0), rgb565(c1));
    let mix = |wa: u32, wb: u32, d: u32| -> [u8; 4] {
        let f = |k: usize| ((a[k] as u32 * wa + b[k] as u32 * wb) / d) as u8;
        [f(0), f(1), f(2), 255]
    };
    match (i, c0 > c1) {
        (0, _) => a,
        (1, _) => b,
        (2, true) => mix(2, 1, 3),
        (3, true) => mix(1, 2, 3),
        (2, false) => mix(1, 1, 2),
        _ => [0, 0, 0, 0],
    }
}

/// TX_LOADTLUT1 (BP 65h): copy `count` 32-byte lines from RAM at TX_LOADTLUT0's base into the
/// TLUT memory at the offset.
pub fn load_tlut(state: &GxState, ram: &[u8], tlut: &mut [u8]) {
    let src = (((state.bp[0x64] & 0x1F_FFFF) << 5) & 0x01FF_FFFF) as usize;
    let v = state.bp[0x65];
    let dst = ((v & 0x3FF) as usize) << 9;
    let n = (((v >> 10) & 0x7FF) as usize) * 32;
    for i in 0..n {
        tlut[(dst + i) % TLUT_BYTES] = byte(ram, src + i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_formats_expand() {
        assert_eq!(rgb565(0xF800), [255, 0, 0, 255]);
        assert_eq!(rgb565(0x07E0), [0, 255, 0, 255]);
        assert_eq!(rgb5a3(0xFFFF), [255, 255, 255, 255]);
        assert_eq!(rgb5a3(0x7F00), [255, 0, 0, 255]);
        assert_eq!(rgb5a3(0x000F), [0, 0, 255, 0]);
    }

    #[test]
    fn cmpr_modes() {
        // Four colors: index 2 is 2/3 of the way from c1 to c0.
        assert_eq!(cmpr(0xFFFF, 0x0000, 2), [170, 170, 170, 255]);
        // Three colors: the midpoint and transparent black.
        assert_eq!(cmpr(0x0000, 0xFFFF, 2), [127, 127, 127, 255]);
        assert_eq!(cmpr(0x0000, 0xFFFF, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn tiles_and_wrap() {
        let mut st = GxState::default();
        // Map 0: 8x8 RGB565 at 1000h, nearest, repeat.
        st.bp[0x80] = 0x5;
        st.bp[0x88] = (4 << 20) | (7 << 10) | 7;
        st.bp[0x94] = 0x1000 >> 5;
        let mut ram = vec![0u8; 0x2000];
        // Texel (5, 1) is in tile 1 (x 4-7), row 1, column 1: byte 1000h + 32 + (4 + 1) * 2.
        ram[0x1000 + 32 + 10] = 0xF8;
        let m = TexMap::new(&st, 0);
        let tl = vec![0u8; TLUT_BYTES];
        assert_eq!(m.sample(&ram, &tl, 5.5, 1.5, -1.0), [255, 0, 0, 255]);
        assert_eq!(m.sample(&ram, &tl, 13.5, 9.5, -1.0), [255, 0, 0, 255]);
        assert_eq!(wrap(-1, 8, 2), 0);
        assert_eq!(wrap(8, 8, 2), 7);
        assert_eq!(wrap(9, 8, 0), 7);
    }
}
