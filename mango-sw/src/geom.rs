//! The geometry both renderers share: XF's transform (xform), near-plane clipping, the screen
//! mapping, culling (REJECT_EN 1 culls negative screen area with y down, 2 positive, 3 all) and
//! a consistent winding, for every primitive type, with lines and points as screen-aligned quads
//! (widths in sixths of a pixel). mango-sw rasterizes the result; mango-gpu uploads it.

use crate::xform::{self, XfVertex};
use mango_core::gx::GxState;
use mango_core::gx::Primitive;
use mango_core::gx::vertex::Vertex;

/// Interpolants per vertex: 1/w, two colors (RGBA), eight texture coordinates (s, t, q), all
/// divided by w.
pub const N_ATTR: usize = 1 + 8 + 24;

/// A vertex in EFB pixels: x, y, screen z (not divided), and the interpolants.
#[derive(Clone, Copy, Debug)]
pub struct ScreenVertex {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub attr: [f32; N_ATTR],
}

/// A triangle's plane equations (a x + b y + c, in EFB pixels) for screen z and every
/// interpolant: both renderers evaluate these, mango-gpu per pixel in its shader.
pub fn planes(v: &[ScreenVertex; 3]) -> ([f32; 3], [[f32; 3]; N_ATTR]) {
    let (x0, y0, x1, y1, x2, y2) = (v[0].x, v[0].y, v[1].x, v[1].y, v[2].x, v[2].y);
    let det = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
    let plane = |f0: f32, f1: f32, f2: f32| -> [f32; 3] {
        let a = ((f1 - f0) * (y2 - y0) - (f2 - f0) * (y1 - y0)) / det;
        let b = ((x1 - x0) * (f2 - f0) - (x2 - x0) * (f1 - f0)) / det;
        [a, b, f0 - a * x0 - b * y0]
    };
    let zp = plane(v[0].z, v[1].z, v[2].z);
    let ap = std::array::from_fn(|i| plane(v[0].attr[i], v[1].attr[i], v[2].attr[i]));
    (zp, ap)
}

/// Which edges are top or left (edge i is opposite vertex i, from v[i+1] to v[i+2]): a pixel
/// centre exactly on one of those is covered.
pub fn top_left(v: &[ScreenVertex; 3]) -> [bool; 3] {
    let tl = |a: &ScreenVertex, b: &ScreenVertex| {
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        (dy == 0.0 && dx > 0.0) || dy < 0.0
    };
    [tl(&v[1], &v[2]), tl(&v[2], &v[0]), tl(&v[0], &v[1])]
}

/// A plane equation at (x, y).
pub fn eval(p: &[f32; 3], x: f32, y: f32) -> f32 {
    p[0] * x + p[1] * y + p[2]
}

/// One primitive's triangles, culled and wound with positive area (y down).
pub fn triangles(state: &GxState, prim: Primitive, vertices: &[Vertex]) -> Vec<[ScreenVertex; 3]> {
    let mut out = Vec::with_capacity(vertices.len());
    triangles_into(state, prim, vertices, &mut out);
    out
}

/// `triangles` into `out` (cleared first), for a caller that keeps the buffer.
pub fn triangles_into(state: &GxState, prim: Primitive, vertices: &[Vertex], out: &mut Vec<[ScreenVertex; 3]>) {
    out.clear();
    // The transformed vertices and their screen mappings, kept between calls (draws are small
    // and many: Wind Waker makes about 10,000 a field).
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<XfVertex>, Vec<Option<ScreenVertex>>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
    }
    SCRATCH.with_borrow_mut(|(xv, sv)| {
        xv.clear();
        xv.extend(vertices.iter().map(|v| xform::transform(state, v)));
        if !matches!(prim, Primitive::Triangles | Primitive::Quads | Primitive::TriangleStrip | Primitive::TriangleFan) {
            points_and_lines(state, xv, prim, out);
        } else {
            // Each vertex's screen mapping, once (a strip's or a fan's triangles share them),
            // where the near plane leaves it whole; a triangle with a vertex beyond it is
            // clipped from xv.
            sv.clear();
            sv.extend(xv.iter().map(|v| inside(v).then(|| to_screen(state, v))));
            surfaces(state, prim, xv, sv, out);
        }
    })
}

fn surfaces(state: &GxState, prim: Primitive, xv: &[XfVertex], sv: &[Option<ScreenVertex>], out: &mut Vec<[ScreenVertex; 3]>) {
    let mut tri = |i: usize, j: usize, k: usize| match (&sv[i], &sv[j], &sv[k]) {
        (Some(a), Some(b), Some(c)) => emit(state, &[*a, *b, *c], true, out),
        _ => triangle(state, [&xv[i], &xv[j], &xv[k]], true, out),
    };
    let n = xv.len();
    match prim {
        Primitive::Triangles => {
            for i in (0..n / 3 * 3).step_by(3) {
                tri(i, i + 1, i + 2);
            }
        }
        Primitive::Quads => {
            for i in (0..n / 4 * 4).step_by(4) {
                tri(i, i + 1, i + 2);
                tri(i, i + 2, i + 3);
            }
        }
        Primitive::TriangleStrip => {
            for i in 2..n {
                if i % 2 == 0 { tri(i - 2, i - 1, i) } else { tri(i - 1, i - 2, i) }
            }
        }
        _ => {
            for i in 2..n {
                tri(0, i - 1, i);
            }
        }
    }
}

/// In front of the near plane (z >= -w), with a usable w.
fn inside(v: &XfVertex) -> bool {
    v.clip[2] + v.clip[3] >= 0.0 && v.clip[3] > 1e-7
}

fn to_screen(state: &GxState, v: &XfVertex) -> ScreenVertex {
    let s = xform::to_screen(state, v.clip);
    let inv_w = 1.0 / v.clip[3];
    let mut attr = [0.0; N_ATTR];
    attr[0] = inv_w;
    for c in 0..2 {
        for i in 0..4 {
            attr[1 + 4 * c + i] = v.color[c][i] * inv_w;
        }
    }
    for t in 0..8 {
        for i in 0..3 {
            attr[9 + 3 * t + i] = v.tex[t][i] * inv_w;
        }
    }
    ScreenVertex { x: s[0], y: s[1], z: s[2], attr }
}

/// Clip a triangle against the near plane (z >= -w) and emit what is left.
fn triangle(state: &GxState, tri: [&XfVertex; 3], cull: bool, out: &mut Vec<[ScreenVertex; 3]>) {
    if tri.iter().all(|v| inside(v)) {
        emit(state, &tri.map(|v| to_screen(state, v)), cull, out);
        return;
    }
    // One plane cuts a triangle into at most four vertices.
    let mut clipped = [*tri[0]; 4];
    let mut n = 0;
    for i in 0..3 {
        let (a, b) = (tri[i], tri[(i + 1) % 3]);
        let (da, db) = (a.clip[2] + a.clip[3], b.clip[2] + b.clip[3]);
        if da >= 0.0 && a.clip[3] > 1e-7 {
            clipped[n] = *a;
            n += 1;
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = da / (da - db);
            let v = lerp_vertex(a, b, t);
            if v.clip[3] > 1e-7 {
                clipped[n] = v;
                n += 1;
            }
        }
    }
    if n < 3 {
        return;
    }
    let mut sv = [ScreenVertex { x: 0.0, y: 0.0, z: 0.0, attr: [0.0; N_ATTR] }; 4];
    for i in 0..n {
        sv[i] = to_screen(state, &clipped[i]);
    }
    emit(state, &sv[..n], cull, out);
}

/// A convex polygon's fan of triangles, culled and wound with positive area.
fn emit(state: &GxState, sv: &[ScreenVertex], cull: bool, out: &mut Vec<[ScreenVertex; 3]>) {
    for i in 1..sv.len() - 1 {
        let mut v = [sv[0], sv[i], sv[i + 1]];
        let area = (v[1].x - v[0].x) * (v[2].y - v[0].y) - (v[2].x - v[0].x) * (v[1].y - v[0].y);
        if area == 0.0 || !area.is_finite() {
            continue;
        }
        if cull {
            match (state.bp[0x00] >> 14) & 3 {
                1 if area < 0.0 => continue,
                2 if area > 0.0 => continue,
                3 => continue,
                _ => {}
            }
        }
        if area < 0.0 {
            v.swap(1, 2);
        }
        out.push(v);
    }
}

fn points_and_lines(state: &GxState, xv: &[XfVertex], prim: Primitive, out: &mut Vec<[ScreenVertex; 3]>) {
    let lp = state.bp[0x22];
    let line_w = ((lp & 0xFF) as f32 / 6.0).max(1.0);
    let point_w = (((lp >> 8) & 0xFF) as f32 / 6.0).max(1.0);
    let mut quad = |a: &XfVertex, b: &XfVertex, width: f32, point: bool| {
        let (sa, sb) = (xform::to_screen(state, a.clip), xform::to_screen(state, b.clip));
        let h = width / 2.0;
        // Offsets in screen pixels, turned back into clip space at each vertex's w.
        let (ox, oy) = if point {
            (h, h)
        } else if (sb[0] - sa[0]).abs() >= (sb[1] - sa[1]).abs() {
            (0.0, h)
        } else {
            (h, 0.0)
        };
        let vx = f32::from_bits(state.xf_reg(0x1A));
        let vy = f32::from_bits(state.xf_reg(0x1B));
        let shift = |v: &XfVertex, dx: f32, dy: f32| {
            let mut o = *v;
            if vx != 0.0 {
                o.clip[0] += dx / vx * v.clip[3];
            }
            if vy != 0.0 {
                o.clip[1] += dy / vy * v.clip[3];
            }
            o
        };
        let (p0, p1, p2, p3) = if point {
            (shift(a, -ox, -oy), shift(a, ox, -oy), shift(a, ox, oy), shift(a, -ox, oy))
        } else {
            (shift(a, -ox, -oy), shift(b, -ox, -oy), shift(b, ox, oy), shift(a, ox, oy))
        };
        triangle(state, [&p0, &p1, &p2], false, out);
        triangle(state, [&p0, &p2, &p3], false, out);
    };
    match prim {
        Primitive::Lines => {
            for p in xv.chunks_exact(2) {
                quad(&p[0], &p[1], line_w, false);
            }
        }
        Primitive::LineStrip => {
            for p in xv.windows(2) {
                quad(&p[0], &p[1], line_w, false);
            }
        }
        _ => {
            for p in xv {
                quad(p, p, point_w, true);
            }
        }
    }
}

fn lerp_vertex(a: &XfVertex, b: &XfVertex, t: f32) -> XfVertex {
    let mut o = *a;
    for i in 0..4 {
        o.clip[i] = a.clip[i] + (b.clip[i] - a.clip[i]) * t;
    }
    for c in 0..2 {
        for i in 0..4 {
            o.color[c][i] = a.color[c][i] + (b.color[c][i] - a.color[c][i]) * t;
        }
    }
    for k in 0..8 {
        for i in 0..3 {
            o.tex[k][i] = a.tex[k][i] + (b.tex[k][i] - a.tex[k][i]) * t;
        }
    }
    o
}
