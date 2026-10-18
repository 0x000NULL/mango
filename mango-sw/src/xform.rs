//! The transform unit (XF, YAGCD 5.11.3-5.11.4): position and normal matrices, projection, the
//! viewport, the two color channels (material, ambient, lights) and texture coordinate
//! generation, producing clip-space vertices for the rasterizer.

use mango_core::gx::GxState;
use mango_core::gx::vertex::Vertex;

/// XF registers (offsets from 1000h).
mod reg {
    pub const NUMCOLORS: usize = 0x09;
    pub const AMBIENT0: usize = 0x0A;
    pub const MATERIAL0: usize = 0x0C;
    pub const COLOR0CNTRL: usize = 0x0E;
    pub const ALPHA0CNTRL: usize = 0x10;
    pub const DUALTEXTRANS: usize = 0x12;
    pub const VIEWPORT: usize = 0x1A;
    pub const PROJECTION: usize = 0x20;
    pub const NUMTEX: usize = 0x3F;
    pub const TEX0: usize = 0x40;
    pub const DUALTEX0: usize = 0x50;
}

/// A vertex after the transform: clip-space position, colors (0-255 per channel, as floats for
/// interpolation) and up to 8 texture coordinates (s, t, q).
#[derive(Clone, Copy, Debug, Default)]
pub struct XfVertex {
    pub clip: [f32; 4],
    pub color: [[f32; 4]; 2],
    pub tex: [[f32; 3]; 8],
}

fn row(state: &GxState, addr: usize) -> [f32; 4] {
    [state.xf_f32(addr), state.xf_f32(addr + 1), state.xf_f32(addr + 2), state.xf_f32(addr + 3)]
}

fn dot4(r: [f32; 4], v: [f32; 4]) -> f32 {
    r[0] * v[0] + r[1] * v[1] + r[2] * v[2] + r[3] * v[3]
}

fn rgba(v: u32) -> [f32; 4] {
    [(v >> 24) as f32, ((v >> 16) & 0xFF) as f32, ((v >> 8) & 0xFF) as f32, (v & 0xFF) as f32]
}

/// The projection (YAGCD 5.11.4: A-F at 1020h-1025h, orthographic when 1026h is set).
fn project(state: &GxState, eye: [f32; 3]) -> [f32; 4] {
    let p = |i| f32::from_bits(state.xf_reg(reg::PROJECTION + i));
    let ortho = state.xf_reg(0x26) != 0;
    let [x, y, z] = eye;
    if ortho {
        [p(0) * x + p(1), p(2) * y + p(3), p(4) * z + p(5), 1.0]
    } else {
        [p(0) * x + p(1) * z, p(2) * y + p(3) * z, p(4) * z + p(5), -z]
    }
}

/// Clip space to EFB coordinates: the viewport (YAGCD: scale wd/2, -ht/2, ZMAX*(far-near);
/// offset xOrig + wd/2 + 342, ..., ZMAX*far), less the 342 bias and the scissor offset (BP 59h,
/// in units of 2 pixels, biased by 342).
pub fn to_screen(state: &GxState, clip: [f32; 4]) -> [f32; 3] {
    let v = |i| f32::from_bits(state.xf_reg(reg::VIEWPORT + i));
    let inv_w = 1.0 / clip[3];
    let so = state.bp[0x59];
    let (ox, oy) = (((so & 0x3FF) * 2) as f32, (((so >> 10) & 0x3FF) * 2) as f32);
    [clip[0] * inv_w * v(0) + v(3) - ox, clip[1] * inv_w * v(1) + v(4) - oy, clip[2] * inv_w * v(2) + v(5)]
}

/// One color channel (YAGCD 5.11.4 COLORnCNTRL/ALPHAnCNTRL): material and ambient from the
/// register or the vertex; with lighting off the output is the material. Lighting itself (the
/// lights' contributions) is applied by `light`.
fn channel(state: &GxState, v: &Vertex, n: usize, pos: [f32; 3], nrm: [f32; 3]) -> [f32; 4] {
    let ctrl_c = state.xf_reg(reg::COLOR0CNTRL + n);
    let ctrl_a = state.xf_reg(reg::ALPHA0CNTRL + n);
    let vtx = [v.color[n][0] as f32, v.color[n][1] as f32, v.color[n][2] as f32, v.color[n][3] as f32];
    let mat_reg = rgba(state.xf_reg(reg::MATERIAL0 + n));
    let amb_reg = rgba(state.xf_reg(reg::AMBIENT0 + n));
    let pick = |ctrl: u32, bit: u32, reg: [f32; 4], i: usize| if ctrl & bit != 0 { vtx[i] } else { reg[i] };
    let mut out = [0.0; 4];
    for (i, o) in out.iter_mut().enumerate() {
        let ctrl = if i < 3 { ctrl_c } else { ctrl_a };
        let mat = pick(ctrl, 1, mat_reg, i);
        if ctrl & 2 == 0 {
            *o = mat;
        } else {
            let amb = pick(ctrl, 1 << 6, amb_reg, i);
            let lit = (amb / 255.0 + light(state, ctrl, pos, nrm, i)).clamp(0.0, 1.0);
            *o = mat * lit;
        }
    }
    out
}

/// The lights' sum for one component (0-1 scale before clamping): for each enabled light,
/// color * diffuse * attenuation. YAGCD names the fields (DIFFUSEATTEN: 1, N.L signed, N.L
/// clamped; ATTENENABLE / ATTENSELECT: spot or specular); the attenuation's form is the usual
/// (a0 + a1 x + a2 x^2) / (k0 + k1 d + k2 d^2) over the A0-A2 and K0-K2 light words (YAGCD 5.11.3).
fn light(state: &GxState, ctrl: u32, pos: [f32; 3], nrm: [f32; 3], comp: usize) -> f32 {
    let mut sum = 0.0;
    for l in 0..8 {
        let bit = if l < 4 { 1 << (2 + l) } else { 1 << (11 + l - 4) };
        if ctrl & bit == 0 {
            continue;
        }
        let base = 0x600 + 0x10 * l;
        let color = rgba(state.xf[0x603 + 0x10 * l])[comp] / 255.0;
        let f = |i: usize| state.xf_f32(base + i);
        let lpos = [f(0xA), f(0xB), f(0xC)];
        let ldir = [f(0xD), f(0xE), f(0xF)];
        let (a, k) = ([f(4), f(5), f(6)], [f(7), f(8), f(9)]);
        let to = [lpos[0] - pos[0], lpos[1] - pos[1], lpos[2] - pos[2]];
        let dist = (to[0] * to[0] + to[1] * to[1] + to[2] * to[2]).sqrt().max(1e-20);
        let l_unit = [to[0] / dist, to[1] / dist, to[2] / dist];
        let n_dot_l = nrm[0] * l_unit[0] + nrm[1] * l_unit[1] + nrm[2] * l_unit[2];
        let diffuse = match (ctrl >> 7) & 3 {
            0 => 1.0,
            1 => n_dot_l,
            _ => n_dot_l.max(0.0),
        };
        let atten = if ctrl & (1 << 9) == 0 {
            1.0
        } else if ctrl & (1 << 10) != 0 {
            // Spot: x = L . Ldir, d = distance.
            let cos = -(l_unit[0] * ldir[0] + l_unit[1] * ldir[1] + l_unit[2] * ldir[2]);
            let num = (a[0] + a[1] * cos + a[2] * cos * cos).max(0.0);
            let den = k[0] + k[1] * dist + k[2] * dist * dist;
            if den == 0.0 { 0.0 } else { num / den }
        } else {
            // Specular: x = N . H (the half-angle in the direction words), d = N . H too.
            let n_dot_h = (nrm[0] * ldir[0] + nrm[1] * ldir[1] + nrm[2] * ldir[2]).max(0.0);
            let num = (a[0] + a[1] * n_dot_h + a[2] * n_dot_h * n_dot_h).max(0.0);
            let den = k[0] + k[1] * n_dot_h + k[2] * n_dot_h * n_dot_h;
            if n_dot_l <= 0.0 || den == 0.0 { 0.0 } else { num / den }
        };
        sum += color * diffuse * atten;
    }
    sum
}

/// Transform one vertex.
pub fn transform(state: &GxState, v: &Vertex) -> XfVertex {
    let pm = (v.pos_mtx as usize) * 4;
    let p4 = [v.pos[0], v.pos[1], v.pos[2], 1.0];
    let eye = [dot4(row(state, pm), p4), dot4(row(state, pm + 4), p4), dot4(row(state, pm + 8), p4)];
    // Normal matrices: 32 rows of 3 words at 400h; the position matrix's row index picks the
    // row (our choice, CLEAN-ROOM: YAGCD gives the memory, not the indexing).
    let nrow = |r: usize| {
        let at = 0x400 + ((v.pos_mtx as usize + r) % 32) * 3;
        [state.xf_f32(at), state.xf_f32(at + 1), state.xf_f32(at + 2)]
    };
    let ncolors = state.xf_reg(reg::NUMCOLORS).min(2) as usize;
    // Only lighting reads the transformed normal (texgen takes the vertex's own).
    let lit = (0..ncolors.max(1)).any(|n| (state.xf_reg(reg::COLOR0CNTRL + n) | state.xf_reg(reg::ALPHA0CNTRL + n)) & 2 != 0);
    let mut nrm = [0.0f32; 3];
    if lit {
        let n_in = v.nrm[0];
        for (r, out) in nrm.iter_mut().enumerate() {
            let m = nrow(r);
            *out = m[0] * n_in[0] + m[1] * n_in[1] + m[2] * n_in[2];
        }
        let len = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
        if len > 0.0 {
            for c in &mut nrm {
                *c /= len;
            }
        }
    }
    let mut out = XfVertex { clip: project(state, eye), ..Default::default() };
    for n in 0..ncolors.max(1) {
        out.color[n] = channel(state, v, n, eye, nrm);
    }
    texgen(state, v, eye, nrm, &out.color, &mut out.tex);
    out
}

/// Texture coordinate generation (YAGCD 5.11.4, TEXn at 1040h; dual transform at 1050h).
fn texgen(state: &GxState, v: &Vertex, eye: [f32; 3], nrm: [f32; 3], colors: &[[f32; 4]; 2], tex: &mut [[f32; 3]; 8]) {
    let n = state.xf_reg(reg::NUMTEX).min(8) as usize;
    let dual = state.xf_reg(reg::DUALTEXTRANS) & 1 != 0;
    for t in 0..n {
        let ctl = state.xf_reg(reg::TEX0 + t);
        let kind = (ctl >> 4) & 7;
        let src_row = (ctl >> 7) & 0x1F;
        let abc1 = ctl & 4 != 0;
        let stq = ctl & 2 != 0;
        let input = match src_row {
            0 => [v.pos[0], v.pos[1], v.pos[2]],
            1 => v.nrm[0],
            2 => [colors[0][0] / 255.0, colors[0][1] / 255.0, colors[0][2] / 255.0],
            3 => v.nrm[1],
            4 => v.nrm[2],
            r @ 5..=12 => {
                let s = v.tex[(r - 5) as usize];
                [s[0], s[1], 1.0]
            }
            _ => [0.0, 0.0, 1.0],
        };
        let mut coord = match kind {
            // Regular: (A, B, 1, 1) or (A, B, C, 1) through the 2x4 or 3x4 texture matrix.
            0 => {
                let src = if abc1 { [input[0], input[1], input[2], 1.0] } else { [input[0], input[1], 1.0, 1.0] };
                let m = (v.tex_mtx[t] as usize) * 4;
                let s = dot4(row(state, m), src);
                let tt = dot4(row(state, m + 4), src);
                let q = if stq { dot4(row(state, m + 8), src) } else { 1.0 };
                [s, tt, q]
            }
            // Color texgen: (s, t) = (r, g) of color 0 or 1 (YAGCD).
            2 | 3 => {
                let c = colors[(kind - 2) as usize];
                [c[0] / 255.0, c[1] / 255.0, 1.0]
            }
            // Emboss: the source coordinate, shifted later by the light (approximated: the source).
            _ => {
                let src = ((ctl >> 12) & 7) as usize;
                tex[src.min(7)]
            }
        };
        if dual && kind == 0 {
            let d = state.xf_reg(reg::DUALTEX0 + t);
            let mut c = coord;
            if d & (1 << 8) != 0 {
                let l = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
                if l > 0.0 {
                    c = [c[0] / l, c[1] / l, c[2] / l];
                }
            }
            let m = 0x500 + ((d & 0x3F) as usize) * 4;
            let src = [c[0], c[1], c[2], 1.0];
            coord = [dot4(row(state, m), src), dot4(row(state, m + 4), src), dot4(row(state, m + 8), src)];
        }
        let _ = (eye, nrm);
        tex[t] = coord;
    }
}
