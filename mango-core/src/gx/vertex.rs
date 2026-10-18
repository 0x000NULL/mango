//! The vertex loader (YAGCD 5.11.2, 5.11.5.2): turns a draw command's vertex data, direct or
//! indexed into the vertex arrays in RAM, into `Vertex` values as the VCD and VAT describe them.

use super::CpState;

/// One decoded vertex. Absent attributes keep their defaults (and `has` says what was sent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex {
    pub pos_mtx: u8,
    pub tex_mtx: [u8; 8],
    pub pos: [f32; 3],
    /// Normal, binormal, tangent (the last two only for NBT).
    pub nrm: [[f32; 3]; 3],
    pub color: [[u8; 4]; 2],
    pub tex: [[f32; 2]; 8],
    pub has: Has,
}

/// Which attributes the vertex carried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Has {
    pub pos_mtx: bool,
    pub tex_mtx: [bool; 8],
    pub nrm: bool,
    pub nbt: bool,
    pub color: [bool; 2],
    pub tex: [bool; 8],
}

impl Default for Vertex {
    fn default() -> Self {
        Vertex {
            pos_mtx: 0,
            tex_mtx: [0; 8],
            pos: [0.0; 3],
            nrm: [[0.0; 3]; 3],
            color: [[0; 4]; 2],
            tex: [[0.0; 2]; 8],
            has: Has::default(),
        }
    }
}

/// An attribute's source: VCD values (YAGCD 5.11.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    None,
    Direct,
    Index8,
    Index16,
}

fn source(v: u32) -> Source {
    match v & 3 {
        0 => Source::None,
        1 => Source::Direct,
        2 => Source::Index8,
        _ => Source::Index16,
    }
}

/// Array numbers for the indexed attributes (ARRAY_BASE A0h + n).
const ARRAY_POS: usize = 0;
const ARRAY_NRM: usize = 1;
const ARRAY_COL0: usize = 2;
const ARRAY_TEX0: usize = 4;

/// The per-format layout one VAT entry gives (YAGCD 5.11.2, CP_VAT_REG_A-C).
#[derive(Clone, Copy, Debug)]
pub struct Format {
    pub pos_cnt: u32,
    pub pos_fmt: u32,
    pub pos_shift: u32,
    pub nrm_cnt: u32,
    pub nrm_fmt: u32,
    pub col_cnt: [u32; 2],
    pub col_fmt: [u32; 2],
    pub tex_cnt: [u32; 8],
    pub tex_fmt: [u32; 8],
    pub tex_shift: [u32; 8],
    pub byte_dequant: bool,
    pub nrm_index3: bool,
}

impl Format {
    pub fn decode(a: u32, b: u32, c: u32) -> Format {
        let f = |v: u32, at: u32, n: u32| (v >> at) & ((1 << n) - 1);
        Format {
            pos_cnt: f(a, 0, 1),
            pos_fmt: f(a, 1, 3),
            pos_shift: f(a, 4, 5),
            nrm_cnt: f(a, 9, 1),
            nrm_fmt: f(a, 10, 3),
            col_cnt: [f(a, 13, 1), f(a, 17, 1)],
            col_fmt: [f(a, 14, 3), f(a, 18, 3)],
            tex_cnt: [f(a, 21, 1), f(b, 0, 1), f(b, 9, 1), f(b, 18, 1), f(b, 27, 1), f(c, 5, 1), f(c, 14, 1), f(c, 23, 1)],
            tex_fmt: [f(a, 22, 3), f(b, 1, 3), f(b, 10, 3), f(b, 19, 3), f(b, 28, 3), f(c, 6, 3), f(c, 15, 3), f(c, 24, 3)],
            tex_shift: [f(a, 25, 5), f(b, 4, 5), f(b, 13, 5), f(b, 22, 5), f(c, 0, 5), f(c, 9, 5), f(c, 18, 5), f(c, 27, 5)],
            byte_dequant: a & (1 << 30) != 0,
            nrm_index3: a & (1 << 31) != 0,
        }
    }
}

/// Bytes of one component of a coordinate format (u8, s8, u16, s16, f32).
fn comp_size(fmt: u32) -> usize {
    match fmt {
        0 | 1 => 1,
        2 | 3 => 2,
        _ => 4,
    }
}

/// Bytes of a color format (rgb565, rgb888, rgb888x, rgba4444, rgba6666, rgba8888).
fn color_size(fmt: u32) -> usize {
    match fmt {
        0 | 3 => 2,
        1 | 4 => 3,
        _ => 4,
    }
}

/// A reader over the bytes a vertex's direct data comes from.
pub struct Cursor<'a> {
    pub data: &'a [u8],
    pub at: usize,
}

impl Cursor<'_> {
    fn take(&mut self, n: usize) -> &[u8] {
        let s = self.at.min(self.data.len());
        let e = (self.at + n).min(self.data.len());
        self.at += n;
        &self.data[s..e]
    }

    fn u8(&mut self) -> u8 {
        self.take(1).first().copied().unwrap_or(0)
    }

    fn u16(&mut self) -> u16 {
        let b = self.take(2);
        if b.len() < 2 { 0 } else { u16::from_be_bytes([b[0], b[1]]) }
    }
}

/// One coordinate component from big-endian bytes, dequantized: ints are divided by 2^shift (the
/// 8-bit ones only with BYTEDEQUANT), f32 as is.
fn component(b: &[u8], fmt: u32, shift: u32, byte_dequant: bool) -> f32 {
    let scale = |v: f32, applies: bool| if applies { v / (1u32 << shift.min(31)) as f32 } else { v };
    match (fmt, b) {
        (0, [x, ..]) => scale(*x as f32, byte_dequant),
        (1, [x, ..]) => scale(*x as i8 as f32, byte_dequant),
        (2, [x, y, ..]) => scale(u16::from_be_bytes([*x, *y]) as f32, true),
        (3, [x, y, ..]) => scale(i16::from_be_bytes([*x, *y]) as f32, true),
        (4, [x, y, z, w, ..]) => f32::from_be_bytes([*x, *y, *z, *w]),
        _ => 0.0,
    }
}

/// Expand an n-bit channel to 8 bits by replicating its top bits (our choice: CLEAN-ROOM).
pub fn expand(v: u32, bits: u32) -> u8 {
    let v = v & ((1 << bits) - 1);
    ((v << (8 - bits)) | (v >> (2 * bits).saturating_sub(8).min(bits))) as u8
}

fn color(b: &[u8], fmt: u32) -> [u8; 4] {
    let get = |i: usize| b.get(i).copied().unwrap_or(0) as u32;
    match fmt {
        0 => {
            let v = (get(0) << 8) | get(1);
            [expand(v >> 11, 5), expand(v >> 5, 6), expand(v, 5), 0xFF]
        }
        1 | 2 => [get(0) as u8, get(1) as u8, get(2) as u8, 0xFF],
        3 => {
            let v = (get(0) << 8) | get(1);
            [expand(v >> 12, 4), expand(v >> 8, 4), expand(v >> 4, 4), expand(v, 4)]
        }
        4 => {
            let v = (get(0) << 16) | (get(1) << 8) | get(2);
            [expand(v >> 18, 6), expand(v >> 12, 6), expand(v >> 6, 6), expand(v, 6)]
        }
        _ => [get(0) as u8, get(1) as u8, get(2) as u8, get(3) as u8],
    }
}

/// The size in bytes of one vertex's direct data (to step over the command stream).
pub fn vertex_size(cp: &CpState, vat: usize) -> usize {
    let (lo, hi) = (cp.vcd_lo, cp.vcd_hi);
    let f = cp.format(vat);
    let mut n = 0;
    n += (lo & 1) as usize; // PMIDX
    for t in 0..8 {
        n += ((lo >> (1 + t)) & 1) as usize;
    }
    let idx = |s: Source| match s {
        Source::Index8 => 1,
        Source::Index16 => 2,
        _ => 0,
    };
    let pos = source(lo >> 9);
    n += match pos {
        Source::Direct => (2 + f.pos_cnt as usize) * comp_size(f.pos_fmt),
        s => idx(s),
    };
    let nrm = source(lo >> 11);
    let nrm_count = if f.nrm_cnt == 1 { 9 } else { 3 };
    n += match nrm {
        Source::Direct => nrm_count * comp_size(f.nrm_fmt),
        s if f.nrm_cnt == 1 && f.nrm_index3 => 3 * idx(s),
        s => idx(s),
    };
    for c in 0..2 {
        n += match source(lo >> (13 + 2 * c)) {
            Source::Direct => color_size(f.col_fmt[c]),
            s => idx(s),
        };
    }
    for t in 0..8 {
        n += match source(hi >> (2 * t)) {
            Source::Direct => (1 + f.tex_cnt[t] as usize) * comp_size(f.tex_fmt[t]),
            s => idx(s),
        };
    }
    n
}

/// Decode one vertex at the cursor (direct data from the command stream, indexed data from RAM).
pub fn load_vertex(cp: &CpState, vat: usize, cur: &mut Cursor, ram: &[u8]) -> Vertex {
    load_vertex_with::<false>(cp, vat, cur, ram, None)
}

/// `load_vertex`, recording each RAM read (address, length) in `reads`: Gx checks them against
/// copies still pending on a GPU.
pub fn load_vertex_traced(cp: &CpState, vat: usize, cur: &mut Cursor, ram: &[u8], reads: &std::cell::RefCell<Vec<(u32, u32)>>) -> Vertex {
    load_vertex_with::<true>(cp, vat, cur, ram, Some(reads))
}

fn load_vertex_with<const TRACE: bool>(
    cp: &CpState,
    vat: usize,
    cur: &mut Cursor,
    ram: &[u8],
    reads: Option<&std::cell::RefCell<Vec<(u32, u32)>>>,
) -> Vertex {
    let (lo, hi) = (cp.vcd_lo, cp.vcd_hi);
    let f = cp.format(vat);
    let mut v = Vertex::default();
    // Matrix indices: always direct, 8 bits; otherwise the MATINDEX registers' values.
    v.pos_mtx = (cp.matidx_a & 0x3F) as u8;
    for t in 0..8 {
        v.tex_mtx[t] = if t < 4 { (cp.matidx_a >> (6 + 6 * t)) & 0x3F } else { (cp.matidx_b >> (6 * (t - 4))) & 0x3F } as u8;
    }
    if lo & 1 != 0 {
        v.pos_mtx = cur.u8();
        v.has.pos_mtx = true;
    }
    for t in 0..8 {
        if (lo >> (1 + t)) & 1 != 0 {
            v.tex_mtx[t] = cur.u8();
            v.has.tex_mtx[t] = true;
        }
    }
    // Indexed data: the element at base + index * stride.
    let element = |cur: &mut Cursor, s: Source, array: usize| -> Option<usize> {
        let i = match s {
            Source::Index8 => cur.u8() as usize,
            Source::Index16 => cur.u16() as usize,
            _ => return None,
        };
        Some((cp.array_base[array] & 0x03FF_FFFF) as usize + i * cp.array_stride[array] as usize)
    };
    let read = |src: &[u8], at: usize, n: usize| -> Vec<u8> {
        if TRACE && let Some(r) = reads {
            r.borrow_mut().push((at as u32, n as u32));
        }
        (0..n).map(|k| src.get(at + k).copied().unwrap_or(0)).collect()
    };
    let fetch = |cur: &mut Cursor, s: Source, array: usize, n: usize| -> Vec<u8> {
        match s {
            Source::None => Vec::new(),
            Source::Direct => cur.take(n).to_vec(),
            _ => {
                let at = element(cur, s, array).unwrap_or(0);
                read(ram, at, n)
            }
        }
    };
    // Position.
    let ps = source(lo >> 9);
    if ps != Source::None {
        let k = comp_size(f.pos_fmt);
        let count = 2 + f.pos_cnt as usize;
        let b = fetch(cur, ps, ARRAY_POS, count * k);
        for i in 0..count {
            v.pos[i] = component(&b[(i * k).min(b.len())..], f.pos_fmt, f.pos_shift, f.byte_dequant);
        }
    }
    // Normal (or normal, binormal, tangent). Fixed shifts: 6 for s8, 14 for s16.
    let ns = source(lo >> 11);
    if ns != Source::None {
        let k = comp_size(f.nrm_fmt);
        let shift = if k == 1 { 6 } else { 14 };
        let vectors = if f.nrm_cnt == 1 { 3 } else { 1 };
        v.has.nrm = true;
        v.has.nbt = vectors == 3;
        if vectors == 3 && f.nrm_index3 && matches!(ns, Source::Index8 | Source::Index16) {
            // Three indices, one per vector (YAGCD: the n-th biased by n components).
            for n in 0..3 {
                let at = element(cur, ns, ARRAY_NRM).unwrap_or(0) + n * 3 * k;
                let b = read(ram, at, 3 * k);
                for i in 0..3 {
                    v.nrm[n][i] = component(&b[i * k..], f.nrm_fmt, shift, true);
                }
            }
        } else {
            let b = fetch(cur, ns, ARRAY_NRM, vectors * 3 * k);
            for n in 0..vectors {
                for i in 0..3 {
                    let at = (n * 3 + i) * k;
                    v.nrm[n][i] = component(&b[at.min(b.len())..], f.nrm_fmt, shift, true);
                }
            }
        }
    }
    // Colors.
    for c in 0..2 {
        let cs = source(lo >> (13 + 2 * c));
        if cs != Source::None {
            let b = fetch(cur, cs, ARRAY_COL0 + c, color_size(f.col_fmt[c]));
            v.color[c] = color(&b, f.col_fmt[c]);
            v.has.color[c] = true;
        }
    }
    // Texture coordinates.
    for t in 0..8 {
        let ts = source(hi >> (2 * t));
        if ts != Source::None {
            let k = comp_size(f.tex_fmt[t]);
            let count = 1 + f.tex_cnt[t] as usize;
            let b = fetch(cur, ts, ARRAY_TEX0 + t, count * k);
            for i in 0..count {
                v.tex[t][i] = component(&b[(i * k).min(b.len())..], f.tex_fmt[t], f.tex_shift[t], f.byte_dequant);
            }
            v.has.tex[t] = true;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_replicates_bits() {
        assert_eq!(expand(0x1F, 5), 0xFF);
        assert_eq!(expand(0, 5), 0);
        assert_eq!(expand(0x10, 5), 0x84);
        assert_eq!(expand(0xF, 4), 0xFF);
        assert_eq!(expand(0x8, 4), 0x88);
        assert_eq!(expand(0x3F, 6), 0xFF);
        assert_eq!(expand(0x20, 6), 0x82);
    }

    #[test]
    fn direct_and_indexed_vertices() {
        let mut cp = CpState::default();
        // POS direct, COL0 index8, TEX0 direct.
        cp.vcd_lo = (1 << 9) | (2 << 13);
        cp.vcd_hi = 1;
        // POS xyz s16 shift 4; COL0 rgba8888; TEX0 st u8 shift 2 with BYTEDEQUANT.
        cp.vat_a[0] = 1 | (3 << 1) | (4 << 4) | (1 << 13) | (5 << 14) | (1 << 21) | (0 << 22) | (2 << 25) | (1 << 30);
        cp.array_base[ARRAY_COL0] = 0x100;
        cp.array_stride[ARRAY_COL0] = 4;
        let mut ram = vec![0u8; 0x200];
        ram[0x108..0x10C].copy_from_slice(&[1, 2, 3, 4]);
        let data = [0x00, 0x10, 0xFF, 0xE0, 0x00, 0x08, 2, 8, 12];
        assert_eq!(vertex_size(&cp, 0), 9);
        let mut cur = Cursor { data: &data, at: 0 };
        let v = load_vertex(&cp, 0, &mut cur, &ram);
        assert_eq!(cur.at, 9);
        assert_eq!(v.pos, [1.0, -2.0, 0.5]);
        assert_eq!(v.color[0], [1, 2, 3, 4]);
        assert_eq!(v.tex[0], [2.0, 3.0]);
        assert!(v.has.color[0] && v.has.tex[0] && !v.has.nrm);
    }
}
