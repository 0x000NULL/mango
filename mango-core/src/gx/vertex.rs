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

/// One VAT format with the VCD, decoded once (M9 1c): what a vertex carries, in what format, and
/// its size in the command stream. Gx keeps one per VAT and rebuilds it when its registers change.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// VCD_LO, VCD_HI and the VAT's three registers, as decoded.
    key: [u32; 5],
    /// Bytes of one vertex's direct data.
    pub size: usize,
    pmidx: bool,
    tmidx: [bool; 8],
    pos: Source,
    pos_fmt: u32,
    pos_k: usize,
    pos_count: usize,
    pos_shift: u32,
    nrm: Source,
    nrm_fmt: u32,
    nrm_k: usize,
    nrm_vectors: usize,
    /// NBT with three indices, one per vector.
    nrm_split: bool,
    col: [Source; 2],
    col_fmt: [u32; 2],
    tex: [Source; 8],
    tex_fmt: [u32; 8],
    tex_k: [usize; 8],
    tex_count: [usize; 8],
    tex_shift: [u32; 8],
    byte_dequant: bool,
}

impl Layout {
    fn key(cp: &CpState, vat: usize) -> [u32; 5] {
        [cp.vcd_lo, cp.vcd_hi, cp.vat_a[vat], cp.vat_b[vat], cp.vat_c[vat]]
    }

    /// Whether this is still VAT `vat`'s layout under `cp`.
    pub fn matches(&self, cp: &CpState, vat: usize) -> bool {
        self.key == Self::key(cp, vat)
    }

    pub fn new(cp: &CpState, vat: usize) -> Layout {
        let (lo, hi) = (cp.vcd_lo, cp.vcd_hi);
        let f = cp.format(vat);
        let idx = |s: Source| match s {
            Source::Index8 => 1,
            Source::Index16 => 2,
            _ => 0,
        };
        let mut n = 0;
        let pmidx = lo & 1 != 0;
        n += pmidx as usize;
        let tmidx: [bool; 8] = std::array::from_fn(|t| (lo >> (1 + t)) & 1 != 0);
        n += tmidx.iter().filter(|&&t| t).count();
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
        let col = [source(lo >> 13), source(lo >> 15)];
        for c in 0..2 {
            n += match col[c] {
                Source::Direct => color_size(f.col_fmt[c]),
                s => idx(s),
            };
        }
        let tex: [Source; 8] = std::array::from_fn(|t| source(hi >> (2 * t)));
        for t in 0..8 {
            n += match tex[t] {
                Source::Direct => (1 + f.tex_cnt[t] as usize) * comp_size(f.tex_fmt[t]),
                s => idx(s),
            };
        }
        let nrm_vectors = if f.nrm_cnt == 1 { 3 } else { 1 };
        Layout {
            key: Self::key(cp, vat),
            size: n,
            pmidx,
            tmidx,
            pos,
            pos_fmt: f.pos_fmt,
            pos_k: comp_size(f.pos_fmt),
            pos_count: 2 + f.pos_cnt as usize,
            pos_shift: f.pos_shift,
            nrm,
            nrm_fmt: f.nrm_fmt,
            nrm_k: comp_size(f.nrm_fmt),
            nrm_vectors,
            nrm_split: nrm_vectors == 3 && f.nrm_index3 && matches!(nrm, Source::Index8 | Source::Index16),
            col,
            col_fmt: f.col_fmt,
            tex,
            tex_fmt: f.tex_fmt,
            tex_k: std::array::from_fn(|t| comp_size(f.tex_fmt[t])),
            tex_count: std::array::from_fn(|t| 1 + f.tex_cnt[t] as usize),
            tex_shift: f.tex_shift,
            byte_dequant: f.byte_dequant,
        }
    }
}

/// The size in bytes of one vertex's direct data (to step over the command stream).
pub fn vertex_size(cp: &CpState, vat: usize) -> usize {
    Layout::new(cp, vat).size
}

/// Decode one vertex at the cursor (direct data from the command stream, indexed data from RAM).
pub fn load_vertex(cp: &CpState, vat: usize, cur: &mut Cursor, ram: &[u8]) -> Vertex {
    let l = Layout::new(cp, vat);
    load_with::<false>(&l, cp, &template(cp), cur, ram, None)
}

/// `n` vertices of a draw from `data` into `out` (cleared first), with `l` (the draw's VAT
/// layout). With `reads`, each RAM read (address, length) is recorded there: Gx checks them
/// against copies still pending on a GPU.
pub fn load_vertices(l: &Layout, cp: &CpState, data: &[u8], n: usize, ram: &[u8], out: &mut Vec<Vertex>, reads: Option<&mut Vec<(u32, u32)>>) {
    out.clear();
    let t = template(cp);
    let mut cur = Cursor { data, at: 0 };
    match reads {
        None => out.extend((0..n).map(|_| load_with::<false>(l, cp, &t, &mut cur, ram, None))),
        Some(r) => {
            for _ in 0..n {
                let v = load_with::<true>(l, cp, &t, &mut cur, ram, Some(&mut *r));
                out.push(v);
            }
        }
    }
}

/// A vertex before its data: the matrix indices from the MATINDEX registers.
fn template(cp: &CpState) -> Vertex {
    let mut v = Vertex::default();
    v.pos_mtx = (cp.matidx_a & 0x3F) as u8;
    for t in 0..8 {
        v.tex_mtx[t] = if t < 4 { (cp.matidx_a >> (6 + 6 * t)) & 0x3F } else { (cp.matidx_b >> (6 * (t - 4))) & 0x3F } as u8;
    }
    v
}

/// The most bytes one attribute fetches (NBT: nine f32).
const MAX_ATTR: usize = 36;

/// `n` bytes of RAM at `at` into `buf` (zeros past its end), recorded in `reads` when tracing.
fn read<const TRACE: bool>(ram: &[u8], buf: &mut [u8; MAX_ATTR], at: usize, n: usize, reads: &mut Option<&mut Vec<(u32, u32)>>) {
    if TRACE && let Some(r) = reads.as_deref_mut() {
        r.push((at as u32, n as u32));
    }
    match ram.get(at..at + n) {
        Some(src) => buf[..n].copy_from_slice(src),
        None => {
            for k in 0..n {
                buf[k] = ram.get(at + k).copied().unwrap_or(0);
            }
        }
    }
}

fn load_with<const TRACE: bool>(
    l: &Layout,
    cp: &CpState,
    template: &Vertex,
    cur: &mut Cursor,
    ram: &[u8],
    mut reads: Option<&mut Vec<(u32, u32)>>,
) -> Vertex {
    let mut v = *template;
    // Matrix indices: always direct, 8 bits; otherwise the MATINDEX registers' values.
    if l.pmidx {
        v.pos_mtx = cur.u8();
        v.has.pos_mtx = true;
    }
    for t in 0..8 {
        if l.tmidx[t] {
            v.tex_mtx[t] = cur.u8();
            v.has.tex_mtx[t] = true;
        }
    }
    // Indexed data: the element at base + index * stride.
    let element = |cur: &mut Cursor, s: Source, array: usize| -> usize {
        let i = match s {
            Source::Index8 => cur.u8() as usize,
            Source::Index16 => cur.u16() as usize,
            _ => return 0,
        };
        (cp.array_base[array] & 0x03FF_FFFF) as usize + i * cp.array_stride[array] as usize
    };
    // An attribute's bytes into `buf`: direct from the stream, or indexed from RAM. Returns how
    // many there are (direct data may end short).
    let fetch = |cur: &mut Cursor, buf: &mut [u8; MAX_ATTR], s: Source, array: usize, n: usize, reads: &mut Option<&mut Vec<(u32, u32)>>| -> usize {
        match s {
            Source::Direct => {
                let b = cur.take(n);
                buf[..b.len()].copy_from_slice(b);
                b.len()
            }
            _ => {
                let at = element(cur, s, array);
                read::<TRACE>(ram, buf, at, n, reads);
                n
            }
        }
    };
    let mut buf = [0u8; MAX_ATTR];
    // Position.
    if l.pos != Source::None {
        let k = l.pos_k;
        let len = fetch(cur, &mut buf, l.pos, ARRAY_POS, l.pos_count * k, &mut reads);
        let b = &buf[..len];
        for i in 0..l.pos_count {
            v.pos[i] = component(&b[(i * k).min(len)..], l.pos_fmt, l.pos_shift, l.byte_dequant);
        }
    }
    // Normal (or normal, binormal, tangent). Fixed shifts: 6 for s8, 14 for s16.
    if l.nrm != Source::None {
        let k = l.nrm_k;
        let shift = if k == 1 { 6 } else { 14 };
        v.has.nrm = true;
        v.has.nbt = l.nrm_vectors == 3;
        if l.nrm_split {
            // Three indices, one per vector (YAGCD: the n-th biased by n components).
            for n in 0..3 {
                let at = element(cur, l.nrm, ARRAY_NRM) + n * 3 * k;
                read::<TRACE>(ram, &mut buf, at, 3 * k, &mut reads);
                for i in 0..3 {
                    v.nrm[n][i] = component(&buf[i * k..3 * k], l.nrm_fmt, shift, true);
                }
            }
        } else {
            let len = fetch(cur, &mut buf, l.nrm, ARRAY_NRM, l.nrm_vectors * 3 * k, &mut reads);
            let b = &buf[..len];
            for n in 0..l.nrm_vectors {
                for i in 0..3 {
                    let at = (n * 3 + i) * k;
                    v.nrm[n][i] = component(&b[at.min(len)..], l.nrm_fmt, shift, true);
                }
            }
        }
    }
    // Colors.
    for c in 0..2 {
        if l.col[c] != Source::None {
            let len = fetch(cur, &mut buf, l.col[c], ARRAY_COL0 + c, color_size(l.col_fmt[c]), &mut reads);
            v.color[c] = color(&buf[..len], l.col_fmt[c]);
            v.has.color[c] = true;
        }
    }
    // Texture coordinates.
    for t in 0..8 {
        if l.tex[t] != Source::None {
            let k = l.tex_k[t];
            let len = fetch(cur, &mut buf, l.tex[t], ARRAY_TEX0 + t, l.tex_count[t] * k, &mut reads);
            let b = &buf[..len];
            for i in 0..l.tex_count[t] {
                v.tex[t][i] = component(&b[(i * k).min(len)..], l.tex_fmt[t], l.tex_shift[t], l.byte_dequant);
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
