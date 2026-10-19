//! Mango's reference renderer (M2): Flipper's graphics pipeline on the CPU at 1x, exact and
//! deterministic, the source of every hashed golden.
//!
//! `SwRenderer` implements mango-core's `gx::Renderer`: the transform (xform), triangle setup and
//! rasterization into the embedded framebuffer (640x528, US6937245B1), the TEV (tev,
//! US7034828B1), textures (tex), the pixel engine (z, alpha compare, blend, logic op) and the EFB
//! copies to the XFB and to textures in RAM (US6937245B1, US7184059B1). The VI scans the XFB out
//! as before, so the frame the harness shows is still `Gamecube::frame`.
//!
//! Our choices (CLEAN-ROOM, COMPAT), each to be checked against titles: pixel centres at +0.5
//! with a top-left fill rule; near-plane clipping only (the guard band is the EFB); REJECT_EN 1
//! culls negative screen area (y down), 2 positive; lines and points as screen-aligned quads,
//! widths in sixths of a pixel; the blend factors in the public Direct3D order (zero, one, the
//! other side's color, its inverse, source alpha, its inverse, destination alpha, its inverse),
//! BLENDOP as destination minus source; an RGB8 EFB reads alpha 255; no dithering; Z stored at
//! 24 bits in every format; the copy filter's seven coefficients as 6-bit fields (BP 53h bits
//! 0/6/12/18, BP 54h bits 0/6/12), applied as line above (W0+W1), line (W2-W4), line below
//! (W5+W6) over 64.

pub mod geom;
pub mod ind;
pub mod tev;
pub mod tex;
pub mod xform;

use geom::ScreenVertex;
use mango_core::Gamecube;
use mango_core::gx::vertex::Vertex;
use mango_core::gx::{GxState, Primitive, Renderer};
use tev::Tev;
use tex::{TLUT_BYTES, TexMap};

pub const EFB_WIDTH: usize = 640;
pub const EFB_HEIGHT: usize = 528;

/// The frame the reference path shows: (width, height, RGBA).
pub fn frame(gc: &Gamecube) -> (u32, u32, Vec<u8>) {
    gc.frame()
}

/// Put the reference renderer behind `gc`'s graphics processor.
pub fn install(gc: &mut Gamecube) {
    gc.bus.gx.renderer = Box::new(SwRenderer::new());
}

/// The state BP writes leave outside GxState's register file: the TLUT (TMEM's palette half,
/// loaded by BP 65h) and the TEV's color registers and konst colors (BP E0h-E7h, each write
/// setting two components of a register or a konst color). Both renderers keep one.
#[derive(Clone)]
pub struct Shadow {
    pub tlut: Vec<u8>,
    pub tev_regs: [[i32; 4]; 4],
    pub konst: [[i32; 4]; 4],
}

impl Default for Shadow {
    fn default() -> Self {
        Shadow { tlut: vec![0; TLUT_BYTES], tev_regs: [[0; 4]; 4], konst: [[0; 4]; 4] }
    }
}

impl Shadow {
    pub fn bp_written(&mut self, state: &GxState, ram: &[u8], reg: u8) {
        match reg {
            0x65 => tex::load_tlut(state, ram, &mut self.tlut),
            0xE0..=0xE7 => {
                // TEV_REGISTERL/H n: type bit 23 picks the konst color (1) or the register (0).
                let v = state.bp[reg as usize];
                let n = ((reg - 0xE0) / 2) as usize;
                let lo = (v & 0x7FF) as i32;
                let hi = ((v >> 12) & 0x7FF) as i32;
                let s11 = |x: i32| (x << 21) >> 21;
                let target = if v & (1 << 23) != 0 { &mut self.konst[n] } else { &mut self.tev_regs[n] };
                let (a, b) = if reg & 1 == 0 { (0, 3) } else { (2, 1) };
                if v & (1 << 23) != 0 {
                    target[a] = lo & 0xFF;
                    target[b] = hi & 0xFF;
                } else {
                    target[a] = s11(lo);
                    target[b] = s11(hi);
                }
            }
            _ => {}
        }
    }
}

pub struct SwRenderer {
    /// RGBA8 per pixel, already reduced to the EFB format's precision.
    color: Vec<[u8; 4]>,
    depth: Vec<u32>,
    shadow: Shadow,
    /// Diagnostics.
    pub triangles: u64,
    pub pixels: u64,
    pub copies: u64,
}

impl Default for SwRenderer {
    fn default() -> Self {
        Self::new()
    }
}

/// What one primitive draws with.
struct DrawState {
    tev: Tev,
    maps: [TexMap; 8],
    tex_scale: [[f32; 2]; 8],
    scissor: [i32; 4],
    zmode: u32,
    cmode0: u32,
    cmode1: u32,
    z_early: bool,
    fmt: u32,
    fog: Fog,
    ind: ind::Indirect,
}

impl SwRenderer {
    pub fn new() -> Self {
        Self::with_shadow(Shadow::default())
    }

    /// A fresh EFB with BP side state already loaded (mango-gpu's fallback takes over its own).
    pub fn with_shadow(shadow: Shadow) -> Self {
        SwRenderer {
            color: vec![[0, 0, 0, 0]; EFB_WIDTH * EFB_HEIGHT],
            depth: vec![0x00FF_FFFF; EFB_WIDTH * EFB_HEIGHT],
            shadow,
            triangles: 0,
            pixels: 0,
            copies: 0,
        }
    }

    /// The EFB's color at (x, y) as RGBA8 (tests, diagnostics).
    pub fn efb_pixel(&self, x: usize, y: usize) -> [u8; 4] {
        self.color[y * EFB_WIDTH + x]
    }

    pub fn efb_depth(&self, x: usize, y: usize) -> u32 {
        self.depth[y * EFB_WIDTH + x]
    }

    fn draw_state(&self, state: &GxState) -> DrawState {
        let maps = std::array::from_fn(|n| TexMap::new(state, n));
        let tex_scale =
            std::array::from_fn(|t| [((state.bp[0x30 + 2 * t] & 0xFFFF) + 1) as f32, ((state.bp[0x31 + 2 * t] & 0xFFFF) + 1) as f32]);
        let (s0, s1) = (state.bp[0x20], state.bp[0x21]);
        let scissor =
            [((s0 >> 12) & 0x7FF) as i32 - 342, (s0 & 0x7FF) as i32 - 342, ((s1 >> 12) & 0x7FF) as i32 - 342, (s1 & 0x7FF) as i32 - 342];
        DrawState {
            tev: Tev::new(state, self.shadow.tev_regs, self.shadow.konst),
            maps,
            tex_scale,
            scissor,
            zmode: state.bp[0x40],
            cmode0: state.bp[0x41],
            cmode1: state.bp[0x42],
            z_early: state.bp[0x43] & 0x40 != 0,
            fmt: state.bp[0x43] & 7,
            fog: Fog::new(state),
            ind: ind::Indirect::new(state),
        }
    }

    /// One triangle from `geom` (culled, positive area).
    fn raster(&mut self, ram: &[u8], ds: &DrawState, v: [ScreenVertex; 3]) {
        self.triangles += 1;
        let [sx0, sy0, sx1, sy1] = ds.scissor;
        let minx = v.iter().map(|p| p.x).fold(f32::MAX, f32::min).floor().max(sx0.max(0) as f32) as i32;
        let maxx = v.iter().map(|p| p.x).fold(f32::MIN, f32::max).ceil().min((sx1 + 1).min(EFB_WIDTH as i32) as f32) as i32;
        let miny = v.iter().map(|p| p.y).fold(f32::MAX, f32::min).floor().max(sy0.max(0) as f32) as i32;
        let maxy = v.iter().map(|p| p.y).fold(f32::MIN, f32::max).ceil().min((sy1 + 1).min(EFB_HEIGHT as i32) as f32) as i32;
        if minx >= maxx || miny >= maxy {
            return;
        }

        // Edge i is opposite vertex i: from v[i+1] to v[i+2].
        let edge = |a: &ScreenVertex, b: &ScreenVertex, px: f32, py: f32| (b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x);
        let tl = geom::top_left(&v);

        let (zp, ap) = geom::planes(&v);
        let eval = geom::eval;

        for py in miny..maxy {
            for px in minx..maxx {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                let w = [edge(&v[1], &v[2], fx, fy), edge(&v[2], &v[0], fx, fy), edge(&v[0], &v[1], fx, fy)];
                if (0..3).any(|i| w[i] < 0.0 || (w[i] == 0.0 && !tl[i])) {
                    continue;
                }
                let z = eval(&zp, fx, fy).clamp(0.0, 16_777_215.0) as u32;
                self.pixel(ram, ds, px as usize, py as usize, z, |i, dx, dy| eval(&ap[i], fx + dx, fy + dy));
            }
        }
    }

    /// The per-pixel pipeline. `attr(i, dx, dy)` evaluates interpolant `i` (divided by w) at an
    /// offset from the pixel centre.
    fn pixel(&mut self, ram: &[u8], ds: &DrawState, x: usize, y: usize, z: u32, attr: impl Fn(usize, f32, f32) -> f32) {
        let at = y * EFB_WIDTH + x;
        let ztest = ds.zmode & 1 != 0;
        let zupdate = ds.zmode & 0x10 != 0;
        let zpass = !ztest || compare((ds.zmode >> 1) & 7, z, self.depth[at]);
        if ds.z_early {
            if !zpass {
                return;
            }
            if ztest && zupdate {
                self.depth[at] = z;
            }
        }

        let inv_w = attr(0, 0.0, 0.0);
        let w = if inv_w != 0.0 { 1.0 / inv_w } else { 0.0 };
        let mut ras = [[0u8; 4]; 2];
        for (c, out) in ras.iter_mut().enumerate() {
            for i in 0..4 {
                out[i] = (attr(1 + 4 * c + i, 0.0, 0.0) * w + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
        let uv = |t: usize, dx: f32, dy: f32| -> (f32, f32) {
            let iw = attr(0, dx, dy);
            let ww = if iw != 0.0 { 1.0 / iw } else { 0.0 };
            let s = attr(9 + 3 * t, dx, dy) * ww;
            let tt = attr(10 + 3 * t, dx, dy) * ww;
            let q = attr(11 + 3 * t, dx, dy) * ww;
            let q = if q != 0.0 { q } else { 1.0 };
            (s / q * ds.tex_scale[t][0], tt / q * ds.tex_scale[t][1])
        };
        let maps = &ds.maps;
        let tlut = &self.shadow.tlut;
        let mut prev = (0.0, 0.0);
        let color = ds.tev.shade(&ras, |s, st| {
            let m = &maps[st.tex_map.unwrap_or(0)];
            let t = st.tex_coord;
            let (u0, v0) = uv(t, 0.0, 0.0);
            let (u, v) = if ds.ind.active(s) {
                let (map, tc, ks, kt) = ds.ind.ind[ds.ind.source(s)];
                let (iu, iv) = uv(tc, 0.0, 0.0);
                let texel = maps[map].sample(ram, tlut, iu * ks, iv * kt, -16.0);
                ds.ind.coord(s, (u0, v0), texel, &mut prev)
            } else {
                (u0, v0)
            };
            let (dx, dy) = (u - u0, v - v0);
            let (ux, vx) = uv(t, 1.0, 0.0);
            let (uy, vy) = uv(t, 0.0, 1.0);
            let (ux, vx, uy, vy) = (ux + dx, vx + dy, uy + dx, vy + dy);
            let rho = ((ux - u).powi(2) + (vx - v).powi(2)).max((uy - u).powi(2) + (vy - v).powi(2)).sqrt();
            let lod = if rho > 0.0 { rho.log2() } else { -16.0 };
            m.sample(ram, tlut, u, v, lod)
        });
        let color = ds.fog.apply(color, z, x);

        if !ds.tev.alpha_pass(color[3]) {
            return;
        }
        if !ds.z_early {
            if !zpass {
                return;
            }
            if ztest && zupdate {
                self.depth[at] = z;
            }
        }
        self.pixels += 1;

        let dst = self.color[at];
        let mut out = blend(ds.cmode0, color, dst);
        if ds.cmode0 & 0x08 == 0 {
            out[0] = dst[0];
            out[1] = dst[1];
            out[2] = dst[2];
        }
        if ds.cmode0 & 0x10 == 0 {
            out[3] = dst[3];
        }
        if ds.cmode1 & 0x100 != 0 {
            out[3] = ds.cmode1 as u8;
        }
        self.color[at] = quantize(ds.fmt, out);
    }

    /// BP 52h.
    fn copy(&mut self, state: &GxState, ram: &mut [u8]) {
        self.copies += 1;
        efb_copy(state, ram, &mut self.color, &mut self.depth);
    }
}

/// An EFB copy (BP 52h) from these EFB buffers (640x528 RGBA8 at the format's precision, and
/// 24-bit z): to the XFB or to a texture in RAM, then the clear if asked. mango-gpu runs it on
/// its EFB read back, for copies whose result must be in RAM.
pub fn efb_copy(state: &GxState, ram: &mut [u8], color: &mut [[u8; 4]], depth: &mut [u32]) {
    let cmd = state.bp[0x52];
    let (sx, sy) = ((state.bp[0x49] & 0x3FF) as usize, ((state.bp[0x49] >> 10) & 0x3FF) as usize);
    let (w, h) = (((state.bp[0x4A] & 0x3FF) + 1) as usize, (((state.bp[0x4A] >> 10) & 0x3FF) + 1) as usize);
    let dest = (((state.bp[0x4B] & 0x00FF_FFFF) << 5) & 0x01FF_FFFF) as usize;
    let stride = ((state.bp[0x4D] & 0x3FF) as usize) * 32;
    let gamma = (cmd >> 7) & 3;
    let clamp_top = cmd & 1 != 0;
    let clamp_bottom = cmd & 2 != 0;
    let z_source = state.bp[0x43] & 7 == 3;

    // The vertical filter's line weights.
    let (f0, f1) = (state.bp[0x53], state.bp[0x54]);
    let c = |v: u32, k: u32| (v >> (6 * k)) & 0x3F;
    let weights = [c(f0, 0) + c(f0, 1), c(f0, 2) + c(f0, 3) + c(f1, 0), c(f1, 1) + c(f1, 2)];

    let line = |yy: i64| -> usize {
        let lo = if clamp_top { sy as i64 } else { 0 };
        let hi = if clamp_bottom { (sy + h) as i64 - 1 } else { EFB_HEIGHT as i64 - 1 };
        yy.clamp(lo, hi.max(lo)) as usize
    };
    let src_pixel = |x: usize, y: usize| -> [u8; 4] {
        let at = y.min(EFB_HEIGHT - 1) * EFB_WIDTH + x.min(EFB_WIDTH - 1);
        if z_source {
            let z = depth[at];
            [(z >> 16) as u8, (z >> 8) as u8, z as u8, 255]
        } else {
            color[at]
        }
    };
    let filtered = |x: usize, y: f32| -> [u8; 4] {
        // Y scale: lerp between the two source lines around `y` (US7184059B1).
        let y0 = y.floor();
        let f = y - y0;
        let sample = |yy: i64| -> [u32; 4] {
            let mut acc = [0u32; 4];
            for (k, wgt) in weights.iter().enumerate() {
                let p = src_pixel(x, line(yy - 1 + k as i64));
                for i in 0..4 {
                    acc[i] += p[i] as u32 * wgt;
                }
            }
            acc
        };
        let a = sample(y0 as i64);
        let b = if f > 0.0 { sample(y0 as i64 + 1) } else { a };
        let mut o = [0u8; 4];
        for i in 0..4 {
            let v = (a[i] as f32 * (1.0 - f) + b[i] as f32 * f) / 64.0;
            o[i] = (v + 0.5).clamp(0.0, 255.0) as u8;
        }
        if z_source {
            return src_pixel(x, y0 as usize);
        }
        if gamma != 0 {
            let g = if gamma == 1 { 1.7f32 } else { 2.2 };
            for ch in o.iter_mut().take(3) {
                *ch = (255.0 * (*ch as f32 / 255.0).powf(1.0 / g) + 0.5) as u8;
            }
        }
        o
    };

    if cmd & (1 << 14) != 0 {
        // Display copy to the XFB: YCbYCr pairs (YAGCD 17.1).
        let scale = if cmd & (1 << 10) != 0 { (state.bp[0x4E] & 0x1FF).max(1) as f32 } else { 256.0 };
        let out_h = ((h as f32) * 256.0 / scale) as usize;
        for oy in 0..out_h {
            let y = sy as f32 + oy as f32 * scale / 256.0;
            for ox in (0..w & !1).step_by(2) {
                let p1 = filtered(sx + ox, y);
                let p2 = filtered(sx + ox + 1, y);
                let word = ycbycr(p1, p2);
                let a = dest + oy * stride + ox * 2;
                if a + 4 <= ram.len() {
                    ram[a..a + 4].copy_from_slice(&word.to_be_bytes());
                }
            }
        }
    } else {
        let c = TexCopy::new(state);
        let mut texels = Vec::with_capacity((c.width * c.height) as usize);
        for ty in 0..c.height as usize {
            for tx in 0..c.width as usize {
                let p = if c.mip {
                    let mut acc = [0u32; 4];
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let q = filtered(sx + 2 * tx + dx, (sy + 2 * ty + dy) as f32);
                        for i in 0..4 {
                            acc[i] += q[i] as u32;
                        }
                    }
                    acc.map(|v| ((v + 2) / 4) as u8)
                } else {
                    filtered(sx + tx, (sy + ty) as f32)
                };
                texels.push(if c.to_y {
                    let yv = luma(p);
                    [yv, yv, yv, p[3]]
                } else {
                    p
                });
            }
        }
        c.store(ram, &texels);
    }

    if cmd & (1 << 11) != 0 {
        let (ar, gb, zc) = (state.bp[0x4F], state.bp[0x50], state.bp[0x51] & 0x00FF_FFFF);
        let clear = [ar as u8, (gb >> 8) as u8, gb as u8, (ar >> 8) as u8];
        let fmt = state.bp[0x43] & 7;
        for y in sy..(sy + h).min(EFB_HEIGHT) {
            for x in sx..(sx + w).min(EFB_WIDTH) {
                color[y * EFB_WIDTH + x] = quantize(fmt, clear);
                depth[y * EFB_WIDTH + x] = zc;
            }
        }
    }
}

/// Pixels between range-adjustment samples: ten of them span a 640-wide screen's half.
pub const RANGE_STEP: f32 = 32.0;

/// Fog (US6580430B1, YAGCD TEV_FOG_PARAM_0-3 and TEV_FOG_COLOR): screen z to eye z, times the
/// range adjustment, less c, clamped to 0-1, through one of the five density functions, then the
/// fog color blended over the last stage's color by that fraction. a and c are s11e8 (our
/// reading: a float's sign, exponent and top 11 mantissa bits). The range registers are BP E8h
/// (centre in bits 0-9, biased by 342 like screen x; enable bit 10) and E9h-EDh (two 12-bit
/// samples each, low first): Wind Waker's values, observed.
#[derive(Clone, Copy, Debug)]
pub struct Fog {
    pub sel: u32,
    pub ortho: bool,
    pub a: f32,
    pub b_mag: f32,
    pub b_shf: u32,
    pub c: f32,
    pub color: [f32; 3],
    /// Range adjustment (US6580430B1): the screen x centre and the ten u4.8 samples, or None.
    pub range: Option<(f32, [f32; 10])>,
}

fn s11e8(v: u32) -> f32 {
    let (mant, exp, sign) = (v & 0x7FF, (v >> 11) & 0xFF, (v >> 19) & 1);
    f32::from_bits(sign << 31 | exp << 23 | mant << 12)
}

impl Fog {
    pub fn new(state: &GxState) -> Fog {
        let p3 = state.bp[0xF1];
        let col = state.bp[0xF2];
        Fog {
            sel: (p3 >> 21) & 7,
            ortho: p3 & (1 << 20) != 0,
            a: s11e8(state.bp[0xEE]),
            b_mag: (state.bp[0xEF] & 0x00FF_FFFF) as f32 / 16_777_216.0,
            b_shf: state.bp[0xF0] & 31,
            c: s11e8(p3),
            color: [((col >> 16) & 0xFF) as f32, ((col >> 8) & 0xFF) as f32, (col & 0xFF) as f32],
            range: (state.bp[0xE8] & (1 << 10) != 0).then(|| {
                let k = std::array::from_fn(|i| ((state.bp[0xE9 + i / 2] >> (12 * (i & 1))) & 0xFFF) as f32 / 256.0);
                ((state.bp[0xE8] & 0x3FF) as f32 - 342.0, k)
            }),
        }
    }

    /// The range adjustment at screen x: the quad's distance from the centre, between samples
    /// RANGE_STEP pixels apart, held past the last (our choices, CLEAN-ROOM).
    fn range_adjust(&self, x: usize) -> f32 {
        let Some((center, k)) = self.range else { return 1.0 };
        let d = (((x & !1) + 1) as f32 - center).abs() / RANGE_STEP;
        let i = (d as usize).min(9);
        let t = (d - i as f32).min(1.0);
        if i == 9 { k[9] } else { k[i] + (k[i + 1] - k[i]) * t }
    }

    fn apply(&self, c: [u8; 4], z: u32, x: usize) -> [u8; 4] {
        if self.sel == 0 {
            return c;
        }
        let zs = z as f32 / 16_777_216.0;
        let ze = if self.ortho {
            self.a * zs
        } else {
            let d = self.b_mag - zs / (1u32 << self.b_shf) as f32;
            if d == 0.0 { f32::MAX } else { self.a / d }
        };
        let zn = (ze * self.range_adjust(x) - self.c).clamp(0.0, 1.0);
        let f = match self.sel {
            4 => 1.0 - (-8.0 * zn).exp2(),
            5 => 1.0 - (-8.0 * zn * zn).exp2(),
            6 => (-8.0 * zn).exp2(),
            7 => (-8.0 * zn * zn).exp2(),
            _ => zn,
        };
        let mix = |i: usize| (c[i] as f32 * (1.0 - f) + self.color[i] * f + 0.5).clamp(0.0, 255.0) as u8;
        [mix(0), mix(1), mix(2), c[3]]
    }
}

fn compare(func: u32, a: u32, b: u32) -> bool {
    match func {
        0 => false,
        1 => a < b,
        2 => a == b,
        3 => a <= b,
        4 => a > b,
        5 => a != b,
        6 => a >= b,
        _ => true,
    }
}

/// Blend or logic op (PE_CMODE0).
fn blend(cmode: u32, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    if cmode & 1 != 0 {
        if cmode & (1 << 11) != 0 {
            return std::array::from_fn(|i| dst[i].saturating_sub(src[i]));
        }
        let factor = |f: u32, other: [u8; 4], i: usize| -> u32 {
            match f {
                0 => 0,
                1 => 255,
                2 => other[i] as u32,
                3 => 255 - other[i] as u32,
                4 => src[3] as u32,
                5 => 255 - src[3] as u32,
                6 => dst[3] as u32,
                _ => 255 - dst[3] as u32,
            }
        };
        let (sf, df) = ((cmode >> 8) & 7, (cmode >> 5) & 7);
        return std::array::from_fn(|i| {
            let v = src[i] as u32 * factor(sf, dst, i) + dst[i] as u32 * factor(df, src, i);
            ((v + 127) / 255).min(255) as u8
        });
    }
    if cmode & 2 != 0 {
        let op = (cmode >> 12) & 15;
        return std::array::from_fn(|i| {
            let (s, d) = (src[i], dst[i]);
            match op {
                0 => 0,
                1 => s & d,
                2 => s & !d,
                3 => s,
                4 => !s & d,
                5 => d,
                6 => s ^ d,
                7 => s | d,
                8 => !(s | d),
                9 => !(s ^ d),
                10 => !d,
                11 => s | !d,
                12 => !s,
                13 => !s | d,
                14 => !(s & d),
                _ => 0xFF,
            }
        });
    }
    src
}

/// Reduce a color to the EFB format's precision (and back to 8 bits by bit replication).
pub fn quantize(fmt: u32, c: [u8; 4]) -> [u8; 4] {
    let q = |v: u8, bits: u32| {
        let k = v >> (8 - bits);
        (((k as u32) << (8 - bits)) | ((k as u32) >> (2 * bits - 8).min(bits))) as u8
    };
    match fmt {
        1 => [q(c[0], 6), q(c[1], 6), q(c[2], 6), q(c[3], 6)],
        2 => [q(c[0], 5), q(c[1], 6), q(c[2], 5), 255],
        _ => [c[0], c[1], c[2], 255],
    }
}

/// Luminance by YAGCD 17.1's forward matrix.
fn luma(p: [u8; 4]) -> u8 {
    ((77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32) >> 8).min(255) as u8
}

/// Two pixels as one XFB word (YAGCD 17.1): Y1 Cb Y2 Cr.
fn ycbycr(p1: [u8; 4], p2: [u8; 4]) -> u32 {
    let (r, g, b) = ((p1[0] as i32 + p2[0] as i32) / 2, (p1[1] as i32 + p2[1] as i32) / 2, (p1[2] as i32 + p2[2] as i32) / 2);
    let cb = ((-44 * r - 87 * g + 131 * b) >> 8) + 128;
    let cr = ((131 * r - 110 * g - 21 * b) >> 8) + 128;
    (luma(p1) as u32) << 24 | (cb.clamp(0, 255) as u32) << 16 | (luma(p2) as u32) << 8 | cr.clamp(0, 255) as u32
}

/// An EFB-to-texture copy's destination (BP 49h-4Dh, 52h): what it writes where. mango-sw and
/// mango-gpu share it, so RAM gets the same bytes from either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TexCopy {
    pub dest: u32,
    /// Bytes between rows of tiles.
    pub stride: u32,
    /// US6937245B1's tex_format code (see `store_texel`).
    pub fmt: u32,
    /// The 2:1 box filter.
    pub mip: bool,
    /// Color to intensity (luma) before the format.
    pub to_y: bool,
    /// The texels written: the source size, halved by the box filter.
    pub width: u32,
    pub height: u32,
}

impl TexCopy {
    pub fn new(state: &GxState) -> TexCopy {
        let cmd = state.bp[0x52];
        let (w, h) = ((state.bp[0x4A] & 0x3FF) + 1, ((state.bp[0x4A] >> 10) & 0x3FF) + 1);
        // US6937245B1's tex_format code, as bits 4-6 with bit 3 its top bit (determined by
        // testing: copies 01023Bh and 010263h with strides of 2560 and 5120 bytes per tile row
        // only fit RG8 and RGBA8 at 320 texels that way; CLEAN-ROOM).
        let fmt = ((cmd >> 4) & 7) | ((cmd >> 3) & 1) << 3;
        let mip = cmd & (1 << 9) != 0;
        let z_source = state.bp[0x43] & 7 == 3;
        let to_y = match (cmd >> 15) & 3 {
            0 | 1 => fmt <= 3 && !z_source,
            2 => false,
            _ => true,
        };
        let (width, height) = if mip { (w / 2, h / 2) } else { (w, h) };
        TexCopy {
            dest: ((state.bp[0x4B] & 0x00FF_FFFF) << 5) & 0x01FF_FFFF,
            stride: (state.bp[0x4D] & 0x3FF) * 32,
            fmt,
            mip,
            to_y,
            width,
            height,
        }
    }

    /// The tile geometry the copy writes: (width, height, bytes).
    pub fn tile(&self) -> (u32, u32, u32) {
        match self.fmt {
            0 => (8, 8, 32),
            1 | 2 | 7..=10 => (8, 4, 32),
            6 => (4, 4, 64),
            _ => (4, 4, 32),
        }
    }

    /// The RAM bytes it can write: from `dest` through its last row of tiles.
    pub fn span(&self) -> (u32, u32) {
        let (tw, th, tb) = self.tile();
        let rows = self.height.div_ceil(th);
        let len = if rows == 0 { 0 } else { (rows - 1) * self.stride + self.width.div_ceil(tw) * tb };
        (self.dest, len)
    }

    /// Write the texels (row-major, `width` x `height`, each as it enters the format) into RAM in
    /// the tiled layout, as the copy does. Bytes outside the texels (a partial tile's rest, the
    /// other nibble of a 4-bit texel's byte) keep what RAM held.
    pub fn store(&self, ram: &mut [u8], texels: &[[u8; 4]]) {
        for ty in 0..self.height {
            for tx in 0..self.width {
                let p = texels[(ty * self.width + tx) as usize];
                store_texel(ram, self.dest as usize, self.stride as usize, self.fmt, tx, ty, p);
            }
        }
    }
}

/// Write one texel of an EFB-to-texture copy in the tiled layout `tex` reads (US6937245B1's
/// tex_format codes: 0 R4, 1 R8, 2 RA4, 3 RA8, 4 RGB565, 5 RGB5A3, 6 RGBA8, 7 A8, 8 R8, 9 G8,
/// 10 B8, 11 RG8, 12 GB8). `stride` is the bytes between rows of tiles.
fn store_texel(ram: &mut [u8], dest: usize, stride: usize, fmt: u32, x: u32, y: u32, p: [u8; 4]) {
    let (tw, th, tb) = match fmt {
        0 => (8, 8, 32),
        1 | 2 | 7..=10 => (8, 4, 32),
        6 => (4, 4, 64),
        _ => (4, 4, 32),
    };
    let tile = dest + (y / th) as usize * stride + ((x / tw) * tb) as usize;
    let (ix, iy) = (x % tw, y % th);
    let i4_at = (iy * 8 + ix) as usize / 2;
    let old4 = ram.get(tile + i4_at).copied().unwrap_or(0);
    let mut put = |off: usize, v: u8| {
        if let Some(b) = ram.get_mut(tile + off) {
            *b = v;
        }
    };
    let i8_at = (iy * 8 + ix) as usize;
    let i16_at = ((iy * 4 + ix) * 2) as usize;
    let rgb565 = |p: [u8; 4]| ((p[0] as u16 >> 3) << 11) | ((p[1] as u16 >> 2) << 5) | (p[2] as u16 >> 3);
    let rgb5a3 = |p: [u8; 4]| {
        if p[3] >= 0xE0 {
            0x8000 | ((p[0] as u16 >> 3) << 10) | ((p[1] as u16 >> 3) << 5) | (p[2] as u16 >> 3)
        } else {
            ((p[3] as u16 >> 5) << 12) | ((p[0] as u16 >> 4) << 8) | ((p[1] as u16 >> 4) << 4) | (p[2] as u16 >> 4)
        }
    };
    match fmt {
        0 => {
            let n = p[0] >> 4;
            let v = if ix & 1 == 0 { (old4 & 0x0F) | (n << 4) } else { (old4 & 0xF0) | n };
            put(i4_at, v);
        }
        1 | 8 => put(i8_at, p[0]),
        9 => put(i8_at, p[1]),
        10 => put(i8_at, p[2]),
        7 => put(i8_at, p[3]),
        2 => put(i8_at, (p[3] & 0xF0) | (p[0] >> 4)),
        3 => {
            put(i16_at, p[3]);
            put(i16_at + 1, p[0]);
        }
        11 => {
            put(i16_at, p[1]);
            put(i16_at + 1, p[0]);
        }
        12 => {
            put(i16_at, p[2]);
            put(i16_at + 1, p[1]);
        }
        4 => {
            let v = rgb565(p).to_be_bytes();
            put(i16_at, v[0]);
            put(i16_at + 1, v[1]);
        }
        5 => {
            let v = rgb5a3(p).to_be_bytes();
            put(i16_at, v[0]);
            put(i16_at + 1, v[1]);
        }
        _ => {
            put(i16_at, p[3]);
            put(i16_at + 1, p[0]);
            put(i16_at + 32, p[1]);
            put(i16_at + 33, p[2]);
        }
    }
}

impl Renderer for SwRenderer {
    fn draw(&mut self, state: &GxState, ram: &mut [u8], prim: Primitive, vertices: &[Vertex]) {
        let ds = self.draw_state(state);
        for t in geom::triangles(state, prim, vertices) {
            self.raster(ram, &ds, t);
        }
    }

    fn efb_copy(&mut self, state: &GxState, ram: &mut [u8]) {
        self.copy(state, ram);
    }

    fn bp_written(&mut self, state: &GxState, ram: &mut [u8], reg: u8) {
        self.shadow.bp_written(state, ram, reg);
    }

    fn save_state(&mut self) -> Result<Vec<u8>, String> {
        Ok(mango_core::gx::rstate::RendererState {
            width: EFB_WIDTH as u32,
            height: EFB_HEIGHT as u32,
            color: self.color.clone(),
            depth: self.depth.clone(),
            tlut: self.shadow.tlut.clone(),
            tev_regs: self.shadow.tev_regs,
            konst: self.shadow.konst,
            // The XFB is in RAM.
            xfb: Vec::new(),
        }
        .to_bytes())
    }

    fn load_state(&mut self, data: &[u8], _ram: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            *self = SwRenderer::new();
            return Ok(());
        }
        let s = mango_core::gx::rstate::RendererState::from_bytes(data, EFB_WIDTH as u32, EFB_HEIGHT as u32).map_err(|e| e.to_string())?;
        if s.tlut.len() != TLUT_BYTES {
            return Err("the TLUT is the wrong size".into());
        }
        self.color = s.color;
        self.depth = s.depth;
        self.shadow = Shadow { tlut: s.tlut, tev_regs: s.tev_regs, konst: s.konst };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fog_linear_orthographic() {
        let mut st = GxState::default();
        // a = 1.0 (s11e8: exponent 127), c = 0, linear, orthographic, fog color white.
        st.bp[0xEE] = 127 << 11;
        st.bp[0xF1] = (2 << 21) | (1 << 20);
        st.bp[0xF2] = 0xFFFFFF;
        let f = Fog::new(&st);
        assert_eq!(f.apply([0, 0, 0, 9], 0, 0), [0, 0, 0, 9]);
        assert_eq!(f.apply([0, 0, 0, 9], 1 << 23, 0), [128, 128, 128, 9]);
        // Exponential: 1 - 2^-8 at the far plane.
        st.bp[0xF1] = (4 << 21) | (1 << 20);
        let f = Fog::new(&st);
        assert_eq!(f.apply([0, 0, 0, 0], 0xFF_FFFF, 0)[0], 254);
    }

    #[test]
    fn fog_range_adjustment_grows_away_from_the_centre() {
        let mut st = GxState::default();
        st.bp[0xEE] = 127 << 11;
        st.bp[0xF1] = (2 << 21) | (1 << 20);
        st.bp[0xF2] = 0xFFFFFF;
        // Centre 320 (biased by 342), enabled; samples 1.0, 1.25, 1.5, ... (u4.8).
        st.bp[0xE8] = (1 << 10) | (320 + 342);
        for r in 0..5u32 {
            st.bp[0xE9 + r as usize] = (0x100 + 0x40 * 2 * r) | (0x100 + 0x40 * (2 * r + 1)) << 12;
        }
        let f = Fog::new(&st);
        // At the centre quad (x 320, centre 321): 1.0 + 1/32 of a step.
        assert!((f.range_adjust(320) - (1.0 + 0.25 / 32.0)).abs() < 1e-6);
        // 49 pixels out (x 368 -> 369): 17/32 of the way from 1.25 to 1.5.
        assert!((f.range_adjust(368) - (1.25 + 0.25 * 17.0 / 32.0)).abs() < 1e-6);
        // Past the last sample: held at 3.25.
        assert_eq!(f.range_adjust(0), 3.25);
        // Depth 0.4 at x 0: 0.4 x 3.25 clamps to 1.
        assert_eq!(f.apply([0, 0, 0, 9], 0x66_6666, 0)[0], 255);
        st.bp[0xE8] = 320 + 342;
        assert_eq!(Fog::new(&st).range_adjust(0), 1.0);
    }
}
