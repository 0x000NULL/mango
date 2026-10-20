// EFB to XFB (BP 52h with bit 14), mango-sw's display copy on the GPU: the vertical filter's three
// line weights, the Y scale, gamma (a table computed on the CPU exactly as mango-sw computes it),
// then YCbYCr pairs (YAGCD 17.1), decoded back as the VI does (mango-core's vi::ycbcr_to_rgb), so
// the pool holds what the VI would show from RAM. `stage_xfb` makes the same copy at 1x as
// mango-sw does (from the EFB averaged to 1x, as texture copies read it) and keeps the YCbYCr
// words, which reach RAM as a pending copy.

struct Copy {
    // sx, sy, the copy's width (even) and its output height.
    rect: vec4<u32>,
    // x: clamp top, y: clamp bottom, z: z source, w: the source height.
    flags: vec4<u32>,
    // The three line weights (out of 64), and w: gamma on.
    weights: vec4<u32>,
    // x: source lines per output line (the Y scale); y: the render scale; z unused; w: zero
    // (`rnd4`).
    yscale: vec4<f32>,
    // Gamma: 256 entries, four to a vector.
    gamma: array<vec4<u32>, 64>,
};

@group(0) @binding(0) var<uniform> k: Copy;
@group(0) @binding(1) var efb: texture_2d<f32>;
@group(0) @binding(2) var efb_depth: texture_2d<f32>; // Depth32Float as unfilterable float: GLSL has no texelFetch on a depth sampler
@group(0) @binding(3) var xfb: texture_storage_2d<rgba8unorm, write>;
// `stage_xfb`'s YCbYCr words at 1x, a row of pairs per output line.
@group(0) @binding(4) var<storage, read_write> staged: array<u32>;

// A product rounded on its own (uber.wgsl's `rnd`): k.yscale.w is zero, which the driver cannot
// know, so it cannot fuse the product into the add after it.
fn rnd(x: f32) -> f32 {
    return bitcast<f32>(bitcast<u32>(x) ^ bitcast<u32>(k.yscale.w));
}
fn rnd4(x: vec4<f32>) -> vec4<f32> {
    return bitcast<vec4<f32>>(bitcast<vec4<u32>>(x) ^ vec4<u32>(bitcast<u32>(k.yscale.w)));
}

// At a render scale everything is in output pixels: the EFB is 640 s x 528 s, the copy's
// rectangle and clamps are s times mango-sw's, and the filter's three taps are s lines apart, so
// it covers the same screen distance as at 1x.
fn sc() -> i32 {
    return i32(k.yscale.y);
}

fn line(yy: i32) -> i32 {
    let s = sc();
    let sy = i32(k.rect.y) * s;
    let h = i32(k.flags.w) * s;
    var lo = 0;
    if (k.flags.x != 0u) { lo = sy; }
    var hi = 528 * s - 1;
    if (k.flags.y != 0u) { hi = sy + h - 1; }
    return clamp(yy, lo, max(hi, lo));
}

fn src_pixel(x: i32, y: i32) -> vec4<u32> {
    let at = vec2<i32>(min(x, 640 * sc() - 1), min(y, 528 * sc() - 1));
    if (k.flags.z != 0u) {
        let z = u32(round(textureLoad(efb_depth, at, 0).x * 16777216.0));
        return vec4<u32>((z >> 16u) & 0xFFu, (z >> 8u) & 0xFFu, z & 0xFFu, 255u);
    }
    return vec4<u32>(round(textureLoad(efb, at, 0) * 255.0));
}

fn sample(x: i32, yy: i32) -> vec4<u32> {
    var acc = vec4<u32>(0u);
    for (var i = 0; i < 3; i = i + 1) {
        acc = acc + src_pixel(x, line(yy + (i - 1) * sc())) * k.weights[i];
    }
    return acc;
}

fn gamma(v: u32) -> u32 {
    return k.gamma[v / 4u][v % 4u];
}

fn filtered(x: i32, y: f32) -> vec4<u32> {
    let y0 = floor(y);
    let f = y - y0;
    if (k.flags.z != 0u) {
        return src_pixel(x, i32(y0));
    }
    let a = sample(x, i32(y0));
    var b = a;
    if (f > 0.0) { b = sample(x, i32(y0) + 1); }
    let v = (rnd4(vec4<f32>(a) * (1.0 - f)) + rnd4(vec4<f32>(b) * f)) / 64.0;
    var o = vec4<u32>(clamp(v + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));
    if (k.weights.w != 0u) {
        o = vec4<u32>(gamma(o.x), gamma(o.y), gamma(o.z), o.w);
    }
    return o;
}

// The EFB pixel at 1x as mango-sw holds it: the rounded mean of its scale x scale samples (z:
// the top-left one), mango-gpu's read_efb.
fn src_1x(x: i32, y: i32) -> vec4<u32> {
    let s = sc();
    let at = vec2<i32>(min(x, 639), min(y, 527)) * s;
    if (k.flags.z != 0u) {
        let z = u32(round(textureLoad(efb_depth, at, 0).x * 16777216.0));
        return vec4<u32>((z >> 16u) & 0xFFu, (z >> 8u) & 0xFFu, z & 0xFFu, 255u);
    }
    var acc = vec4<u32>(0u);
    for (var dy = 0; dy < s; dy = dy + 1) {
        for (var dx = 0; dx < s; dx = dx + 1) {
            acc = acc + vec4<u32>(round(textureLoad(efb, at + vec2<i32>(dx, dy), 0) * 255.0));
        }
    }
    let n = u32(s * s);
    return (acc + vec4<u32>(n / 2u)) / n;
}

// mango-sw's line clamp, filter and Y scale at 1x.
fn line_1x(yy: i32) -> i32 {
    var lo = 0;
    if (k.flags.x != 0u) { lo = i32(k.rect.y); }
    var hi = 527;
    if (k.flags.y != 0u) { hi = i32(k.rect.y + k.flags.w) - 1; }
    return clamp(yy, lo, max(hi, lo));
}

fn sample_1x(x: i32, yy: i32) -> vec4<u32> {
    var acc = vec4<u32>(0u);
    for (var i = 0; i < 3; i = i + 1) {
        acc = acc + src_1x(x, line_1x(yy + i - 1)) * k.weights[i];
    }
    return acc;
}

fn filtered_1x(x: i32, y: f32) -> vec4<u32> {
    let y0 = floor(y);
    let f = y - y0;
    if (k.flags.z != 0u) {
        return src_1x(x, i32(y0));
    }
    let a = sample_1x(x, i32(y0));
    var b = a;
    if (f > 0.0) { b = sample_1x(x, i32(y0) + 1); }
    let v = (rnd4(vec4<f32>(a) * (1.0 - f)) + rnd4(vec4<f32>(b) * f)) / 64.0;
    var o = vec4<u32>(clamp(v + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));
    if (k.weights.w != 0u) {
        o = vec4<u32>(gamma(o.x), gamma(o.y), gamma(o.z), o.w);
    }
    return o;
}

// mango-sw's ycbycr: the pair's lumas, and one chroma pair from the two pixels' mean.
fn ycbycr(p1: vec4<u32>, p2: vec4<u32>) -> vec4<u32> {
    let r = (i32(p1.x) + i32(p2.x)) / 2;
    let g = (i32(p1.y) + i32(p2.y)) / 2;
    let b = (i32(p1.z) + i32(p2.z)) / 2;
    let cb = u32(clamp(((-44 * r - 87 * g + 131 * b) >> 8u) + 128, 0, 255));
    let cr = u32(clamp(((131 * r - 110 * g - 21 * b) >> 8u) + 128, 0, 255));
    return vec4<u32>(luma(p1), cb, luma(p2), cr);
}

@compute @workgroup_size(8, 8)
fn stage_xfb(@builtin(global_invocation_id) id: vec3<u32>) {
    let pairs = k.rect.z / 2u;
    if (id.x >= pairs || id.y >= k.rect.w) {
        return;
    }
    let y = f32(k.rect.y) + rnd(f32(id.y) * k.yscale.x);
    let x = i32(k.rect.x + id.x * 2u);
    let w = ycbycr(filtered_1x(x, y), filtered_1x(x + 1, y));
    // Little-endian: the bytes Y1 Cb Y2 Cr, as RAM holds them.
    staged[id.y * pairs + id.x] = w.x | (w.y << 8u) | (w.z << 16u) | (w.w << 24u);
}

fn luma(p: vec4<u32>) -> u32 {
    return min((77u * p.x + 150u * p.y + 29u * p.z) >> 8u, 255u);
}

// vi::ycbcr_to_rgb, in 16.16 fixed point.
fn ycbcr_to_rgb(y: u32, cb: u32, cr: u32) -> vec3<u32> {
    let yy = i32(y) << 16u;
    let b_ = i32(cb) - 128;
    let r_ = i32(cr) - 128;
    let r = yy - 161 * b_ + 89495 * r_;
    let g = yy - 21860 * b_ - 45863 * r_;
    let b = yy + 113498 * b_ - 400 * r_;
    return vec3<u32>(clamp((vec3<i32>(r, g, b) + 0x8000) >> vec3<u32>(16u), vec3<i32>(0), vec3<i32>(255)));
}

@compute @workgroup_size(8, 8)
fn cs(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = u32(sc());
    let ox = id.x * 2u;
    let oy = id.y;
    // rect.z is the width rounded down to a pair, as mango-sw's loop; both scale by s.
    if (ox >= k.rect.z * s || oy >= k.rect.w * s) {
        return;
    }
    let y = f32(k.rect.y * s) + rnd(f32(oy) * k.yscale.x);
    let x = i32(k.rect.x * s + ox);
    let w = ycbycr(filtered(x, y), filtered(x + 1, y));
    let q1 = ycbcr_to_rgb(w.x, w.y, w.w);
    let q2 = ycbcr_to_rgb(w.z, w.y, w.w);
    textureStore(xfb, vec2<u32>(ox, oy), vec4<f32>(vec3<f32>(q1) / 255.0, 1.0));
    textureStore(xfb, vec2<u32>(ox + 1u, oy), vec4<f32>(vec3<f32>(q2) / 255.0, 1.0));
}
