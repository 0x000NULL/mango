// EFB to texture (BP 52h without bit 14), mango-sw's texture copy on the GPU. Two entry points
// share the per-texel source:
// - `stage`: at 1x, each texel as it enters the copy format (mango-sw's `filtered`, the 2:1 box,
//   luma), into a buffer. The CPU writes RAM from it with mango-sw's own TexCopy::store, so RAM
//   gets mango-sw's bytes.
// - `expand`: at the render scale, the same texel through the format and back out as the
//   texture format a draw reads it with (mango-sw's tex decode of those bytes): the texture draws
//   sample, at scale.
// At 1x an EFB pixel is the rounded mean of its s x s samples (z: the top-left one), as
// `read_efb` takes it; at scale everything is in output pixels and the filter's taps are s lines
// apart, as in copy.wgsl.

struct Copy {
    // sx, sy, and the source's width and height (1x).
    rect: vec4<u32>,
    // x: clamp top, y: clamp bottom, z: z source, w: gamma on.
    flags: vec4<u32>,
    // The three line weights (out of 64); w: the render scale.
    weights: vec4<u32>,
    // x: the copy format (US6937245B1's code), y: the 2:1 box, z: to luma; w: the output width
    // in texels (1x).
    format: vec4<u32>,
    // Gamma: 256 entries, four to a vector.
    gamma: array<vec4<u32>, 64>,
};

@group(0) @binding(0) var<uniform> k: Copy;
@group(0) @binding(1) var efb: texture_2d<f32>;
@group(0) @binding(2) var efb_depth: texture_2d<f32>; // Depth32Float as unfilterable float: GLSL has no texelFetch on a depth sampler
@group(0) @binding(3) var<storage, read_write> staged: array<u32>;
@group(0) @binding(4) var expanded: texture_storage_2d<rgba8unorm, write>;

fn scale() -> i32 {
    return i32(k.weights.w);
}

// One source pixel at unit `u` (1: 1x, as the mean of its samples; s: one output pixel).
fn src_pixel(x: i32, y: i32, u: i32) -> vec4<u32> {
    let s = scale();
    let n = s / u;
    let w = 640 * u;
    let h = 528 * u;
    let at = vec2<i32>(min(x, w - 1), min(y, h - 1)) * n;
    if (k.flags.z != 0u) {
        let z = u32(round(textureLoad(efb_depth, at, 0).x * 16777216.0));
        return vec4<u32>((z >> 16u) & 0xFFu, (z >> 8u) & 0xFFu, z & 0xFFu, 255u);
    }
    var acc = vec4<u32>(0u);
    for (var dy = 0; dy < n; dy = dy + 1) {
        for (var dx = 0; dx < n; dx = dx + 1) {
            acc = acc + vec4<u32>(round(textureLoad(efb, at + vec2<i32>(dx, dy), 0) * 255.0));
        }
    }
    let nn = u32(n * n);
    return (acc + nn / 2u) / nn;
}

fn line(yy: i32, u: i32) -> i32 {
    let sy = i32(k.rect.y) * u;
    let h = i32(k.rect.w) * u;
    var lo = 0;
    if (k.flags.x != 0u) { lo = sy; }
    var hi = 528 * u - 1;
    if (k.flags.y != 0u) { hi = sy + h - 1; }
    return clamp(yy, lo, max(hi, lo));
}

// mango-sw's `filtered` at a whole line (a texture copy has no Y scale): the three taps, then
// (a + 32) / 64, which is its (a / 64 + 0.5) floored, exactly.
fn filtered(x: i32, y: i32, u: i32) -> vec4<u32> {
    if (k.flags.z != 0u) {
        return src_pixel(x, y, u);
    }
    var acc = vec4<u32>(0u);
    for (var i = 0; i < 3; i = i + 1) {
        acc = acc + src_pixel(x, line(y + (i - 1) * u, u), u) * k.weights[i];
    }
    var o = min((acc + 32u) / 64u, vec4<u32>(255u));
    if (k.flags.w != 0u) {
        o = vec4<u32>(k.gamma[o.x / 4u][o.x % 4u], k.gamma[o.y / 4u][o.y % 4u], k.gamma[o.z / 4u][o.z % 4u], o.w);
    }
    return o;
}

fn luma(p: vec4<u32>) -> u32 {
    return min((77u * p.x + 150u * p.y + 29u * p.z) >> 8u, 255u);
}

// The texel (tx, ty) of the copy, at unit u, as it enters the format.
fn texel(tx: i32, ty: i32, u: i32) -> vec4<u32> {
    let sx = i32(k.rect.x) * u;
    let sy = i32(k.rect.y) * u;
    var p: vec4<u32>;
    if (k.format.y != 0u) {
        var acc = vec4<u32>(0u);
        acc = acc + filtered(sx + 2 * tx, sy + 2 * ty, u);
        acc = acc + filtered(sx + 2 * tx + 1, sy + 2 * ty, u);
        acc = acc + filtered(sx + 2 * tx, sy + 2 * ty + 1, u);
        acc = acc + filtered(sx + 2 * tx + 1, sy + 2 * ty + 1, u);
        p = (acc + 2u) / 4u;
    } else {
        p = filtered(sx + tx, sy + ty, u);
    }
    if (k.format.z != 0u) {
        let yv = luma(p);
        p = vec4<u32>(yv, yv, yv, p.w);
    }
    return p;
}

fn x5(v: u32) -> u32 {
    return ((v << 3u) | (v >> 2u)) & 0xFFu;
}

fn x6(v: u32) -> u32 {
    return ((v << 2u) | (v >> 4u)) & 0xFFu;
}

// store_texel's bytes for `p`, read back by tex's decode of the texture format they make
// (copy format -> texture format: 0 -> I4, 1/7-10 -> I8, 2 -> IA4, 3/11/12 -> IA8, 4 -> RGB565,
// 5 -> RGB5A3, 6 -> RGBA8).
fn expand_texel(p: vec4<u32>) -> vec4<u32> {
    switch k.format.x {
        case 0u: { let i = (p.x >> 4u) * 17u; return vec4<u32>(i, i, i, i); }
        case 1u, 8u: { return vec4<u32>(p.x); }
        case 9u: { return vec4<u32>(p.y); }
        case 10u: { return vec4<u32>(p.z); }
        case 7u: { return vec4<u32>(p.w); }
        case 2u: { let i = (p.x >> 4u) * 17u; return vec4<u32>(i, i, i, (p.w >> 4u) * 17u); }
        case 3u: { return vec4<u32>(p.x, p.x, p.x, p.w); }
        case 11u: { return vec4<u32>(p.x, p.x, p.x, p.y); }
        case 12u: { return vec4<u32>(p.y, p.y, p.y, p.z); }
        case 4u: { return vec4<u32>(x5(p.x >> 3u), x6(p.y >> 2u), x5(p.z >> 3u), 255u); }
        case 5u: {
            if (p.w >= 0xE0u) {
                return vec4<u32>(x5(p.x >> 3u), x5(p.y >> 3u), x5(p.z >> 3u), 255u);
            }
            let a = p.w >> 5u;
            return vec4<u32>((p.x >> 4u) * 17u, (p.y >> 4u) * 17u, (p.z >> 4u) * 17u, (a << 5u) | (a << 2u) | (a >> 1u));
        }
        default: { return p; }
    }
}

@compute @workgroup_size(8, 8)
fn stage(@builtin(global_invocation_id) id: vec3<u32>) {
    let w = k.format.w;
    let h = arrayLength(&staged) / max(w, 1u);
    if (id.x >= w || id.y >= h) {
        return;
    }
    let p = texel(i32(id.x), i32(id.y), 1);
    staged[id.y * w + id.x] = p.x | (p.y << 8u) | (p.z << 16u) | (p.w << 24u);
}

@compute @workgroup_size(8, 8)
fn expand(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(expanded);
    if (id.x >= size.x || id.y >= size.y) {
        return;
    }
    let p = texel(i32(id.x), i32(id.y), scale());
    textureStore(expanded, id.xy, vec4<f32>(expand_texel(p)) / 255.0);
}
