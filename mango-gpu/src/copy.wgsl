// EFB to XFB (BP 52h with bit 14), mango-sw's display copy on the GPU: the vertical filter's three
// line weights, the Y scale, gamma (a table computed on the CPU exactly as mango-sw computes it),
// then YCbYCr pairs (YAGCD 17.1), decoded back as the VI does (mango-core's vi::ycbcr_to_rgb), so
// the pool holds what the VI would show from RAM.

struct Copy {
    // sx, sy, the copy's width (even) and its output height.
    rect: vec4<u32>,
    // x: clamp top, y: clamp bottom, z: z source, w: the source height.
    flags: vec4<u32>,
    // The three line weights (out of 64), and w: gamma on.
    weights: vec4<u32>,
    // x: source lines per output line (the Y scale); y: the render scale; zw unused.
    yscale: vec4<f32>,
    // Gamma: 256 entries, four to a vector.
    gamma: array<vec4<u32>, 64>,
};

@group(0) @binding(0) var<uniform> k: Copy;
@group(0) @binding(1) var efb: texture_2d<f32>;
@group(0) @binding(2) var efb_depth: texture_depth_2d;
@group(0) @binding(3) var xfb: texture_storage_2d<rgba8unorm, write>;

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
        let z = u32(round(textureLoad(efb_depth, at, 0) * 16777216.0));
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
    let v = (vec4<f32>(a) * (1.0 - f) + vec4<f32>(b) * f) / 64.0;
    var o = vec4<u32>(clamp(v + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));
    if (k.weights.w != 0u) {
        o = vec4<u32>(gamma(o.x), gamma(o.y), gamma(o.z), o.w);
    }
    return o;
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
    let y = f32(k.rect.y * s) + f32(oy) * k.yscale.x;
    let x = i32(k.rect.x * s + ox);
    let p1 = filtered(x, y);
    let p2 = filtered(x + 1, y);
    // mango-sw's ycbycr: one chroma pair from the two pixels' mean.
    let r = (i32(p1.x) + i32(p2.x)) / 2;
    let g = (i32(p1.y) + i32(p2.y)) / 2;
    let b = (i32(p1.z) + i32(p2.z)) / 2;
    let cb = u32(clamp(((-44 * r - 87 * g + 131 * b) >> 8u) + 128, 0, 255));
    let cr = u32(clamp(((131 * r - 110 * g - 21 * b) >> 8u) + 128, 0, 255));
    let q1 = ycbcr_to_rgb(luma(p1), cb, cr);
    let q2 = ycbcr_to_rgb(luma(p2), cb, cr);
    textureStore(xfb, vec2<u32>(ox, oy), vec4<f32>(vec3<f32>(q1) / 255.0, 1.0));
    textureStore(xfb, vec2<u32>(ox + 1u, oy), vec4<f32>(vec3<f32>(q2) / 255.0, 1.0));
}
