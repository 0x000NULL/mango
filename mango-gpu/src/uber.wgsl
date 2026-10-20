// mango-gpu's ubershader: one fragment shader that interprets the TEV state of each draw, so no
// draw waits for a pipeline. The TEV runs in integer arithmetic with mango-sw's formulas
// (mango-sw/src/tev.rs: the operator, the swap tables, konst, the compare modes), then fog
// (mango-sw's Fog), the alpha compare, and the EFB format's quantization. Each triangle is drawn
// as its pixel bounding box, and the shader decides coverage with mango-sw's edge functions and
// top-left rule; every value a pixel uses comes from the triangle's plane equations (computed on
// the CPU by mango-sw's geom::planes) evaluated at the pixel centre as mango-sw evaluates them.
// So the rasterizer's own precision never decides a pixel, and a texture coordinate on a texel
// edge rounds the same way in both renderers.

struct Draw {
    // Per stage: color env, alpha env, tref (map | coord << 3 | enable << 6 | ras << 7), ksel
    // (kc | ka << 5).
    stage: array<vec4<u32>, 16>,
    // Swap table t: the source channel of R, G, B, A.
    swap: array<vec4<u32>, 4>,
    // TEV registers PREV, C0, C1, C2 (s2.8) and the konst colors.
    regs: array<vec4<i32>, 4>,
    konst: array<vec4<i32>, 4>,
    // x: stages, y: TEV_ALPHAFUNC, z: EFB pixel format, w: PE_CMODE1's constant alpha (bit 8 on,
    // bits 0-7 the value).
    misc: vec4<u32>,
    // Fog. x: function, y: orthographic, z: b_shf, w: range adjustment on.
    fog_mode: vec4<u32>,
    // x: a, y: b_mag, z: c, w: the range centre.
    fog_k: vec4<f32>,
    // The fog color (0-255).
    fog_color: vec4<f32>,
    // The ten range samples (and two unused).
    fog_range: array<vec4<f32>, 3>,
    // x, y: the EFB size in pixels (at 1x); z: the render scale; w: zero (`rnd`).
    screen: vec4<f32>,
    // Per texture map, two vectors: (wrap s, wrap t, mag linear, min filter) and (width,
    // height, the deepest level uploaded, texels per texel: the render scale for an EFB copy
    // made on the GPU, else 1).
    maps: array<vec4<u32>, 16>,
    // Per map: LOD bias, min LOD, max LOD.
    map_lod: array<vec4<f32>, 8>,
    // Per texture coordinate: the s and t scales (TX_SETSCALE: size + 1).
    tex_scale: array<vec4<f32>, 8>,
    // Indirect textures (mango-sw's ind::Indirect): IND_CMD per TEV stage, four to a vector.
    ind_cmd: array<vec4<u32>, 4>,
    // The three matrices: (ma, mb, mc, md) and (me, mf, the scale, unused) each.
    ind_mtx: array<vec4<f32>, 6>,
    // Per indirect stage: (texture map, coordinate, unused, unused); the first's z is the number of
    // indirect stages.
    ind_stage: array<vec4<u32>, 4>,
    // Per indirect stage: the coordinate's s and t scales (1 / 2^SS, 1 / 2^TS).
    ind_k: array<vec4<f32>, 4>,
    // x: bit 0 skips the alpha compare (early z's depth pass), bit 1 blends here (the
    // programmable path, reading `dst`); y: PE_CMODE0; z: PE_CMODE1.
    pe: vec4<u32>,
};

@group(0) @binding(0) var<uniform> d: Draw;
// Per triangle, 34 planes (a, b, c, unused): screen z, then mango-sw's 33 interpolants (1/w, two
// colors, eight s/t/q, all divided by w); then the vertices (x0, y0, x1, y1) and (x2, y2, the
// top-left mask, unused).
@group(0) @binding(1) var<storage, read> planes: array<vec4<f32>>;
const PLANES: u32 = 36u;

// mango-sw's arithmetic, exactly. The CPU rounds every product and quotient to f32; a GPU
// driver may fuse a product into the add after it (an FMA, one rounding), and whether it does
// moves with the shader's text, so the picture moved with unrelated edits (PROGRESS, the float
// paths). `rnd` rounds a product on its own: d.screen.w is always zero, but the driver cannot
// know it, so it cannot fuse across the XOR. A fast-math compiler (Metal's, always on under
// wgpu) may also reorder a sum of three terms, so the first two go through `rnd` as well.
// `dv` is a / b correctly rounded (a GPU's division is not): the quotient, then one residual
// step, the quotient behind `rnd` so that the residual cannot be folded to zero.
fn rnd(x: f32) -> f32 { return bitcast<f32>(bitcast<u32>(x) ^ bitcast<u32>(d.screen.w)); }
fn rnd2(x: vec2<f32>) -> vec2<f32> { return bitcast<vec2<f32>>(bitcast<vec2<u32>>(x) ^ vec2<u32>(bitcast<u32>(d.screen.w))); }
fn rnd3(x: vec3<f32>) -> vec3<f32> { return bitcast<vec3<f32>>(bitcast<vec3<u32>>(x) ^ vec3<u32>(bitcast<u32>(d.screen.w))); }
fn rnd4(x: vec4<f32>) -> vec4<f32> { return bitcast<vec4<f32>>(bitcast<vec4<u32>>(x) ^ vec4<u32>(bitcast<u32>(d.screen.w))); }

fn dv(a: f32, b: f32) -> f32 {
    let q = rnd(a / b);
    let e = fma(-q, b, a);
    return fma(e, 1.0 / b, q);
}

// mango-sw's edge function: from a to b, at (px, py).
fn edge(a: vec2<f32>, b: vec2<f32>, px: f32, py: f32) -> f32 {
    return rnd((b.x - a.x) * (py - a.y)) - rnd((b.y - a.y) * (px - a.x));
}

// mango-sw's coverage test at (fx, fy): every edge positive, or zero on a top-left edge.
fn covered(base: u32, fx: f32, fy: f32) -> bool {
    let e0 = planes[base + 34u];
    let e1 = planes[base + 35u];
    let v0 = e0.xy;
    let v1 = e0.zw;
    let v2 = e1.xy;
    let tl = u32(e1.z);
    let w0 = edge(v1, v2, fx, fy);
    let w1 = edge(v2, v0, fx, fy);
    let w2 = edge(v0, v1, fx, fy);
    if (w0 < 0.0 || (w0 == 0.0 && (tl & 1u) == 0u)) { return false; }
    if (w1 < 0.0 || (w1 == 0.0 && (tl & 2u) == 0u)) { return false; }
    if (w2 < 0.0 || (w2 == 0.0 && (tl & 4u) == 0u)) { return false; }
    return true;
}
// The eight texture maps, decoded to RGBA8 with their levels (mango-sw's texel decoding).
@group(1) @binding(0) var tex0: texture_2d<f32>;
@group(1) @binding(1) var tex1: texture_2d<f32>;
@group(1) @binding(2) var tex2: texture_2d<f32>;
@group(1) @binding(3) var tex3: texture_2d<f32>;
@group(1) @binding(4) var tex4: texture_2d<f32>;
@group(1) @binding(5) var tex5: texture_2d<f32>;
@group(1) @binding(6) var tex6: texture_2d<f32>;
@group(1) @binding(7) var tex7: texture_2d<f32>;
// The programmable path's destination: the EFB as it was before this triangle.
@group(1) @binding(8) var dst_tex: texture_2d<f32>;

struct In {
    // x, y in EFB pixels; the triangle's index in `planes`.
    @location(0) pos: vec2<f32>,
    @location(1) tri: u32,
};

struct Varyings {
    // Invariant: the depth-equal color pass (after an early-z depth pass) must rasterize exactly
    // the depth pass's fragments, which a tiler may not promise otherwise (wgpu warns).
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) @interpolate(flat) tri: u32,
};

// The fragment stage's view of Varyings, without @invariant: GLSL allows `invariant` only on
// outputs, and naga would write it on gl_FragCoord too (glslang refuses that).
struct FragIn {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) tri: u32,
};

@vertex
fn vs(v: In) -> Varyings {
    var o: Varyings;
    let x = v.pos.x / d.screen.x * 2.0 - 1.0;
    let y = 1.0 - v.pos.y / d.screen.y * 2.0;
    o.clip = vec4<f32>(x, y, 0.5, 1.0);
    o.tri = v.tri;
    return o;
}

// Plane `i` of triangle `base` at (x, y): geom::eval.
fn ev(base: u32, i: u32, x: f32, y: f32) -> f32 {
    let p = planes[base + i];
    return rnd(rnd(p.x * x) + rnd(p.y * y)) + p.z;
}

// The konst fractions 1, 7/8 ... 1/8 on the 8-bit scale (mango-sw's KONST_FRACTIONS).
fn konst_fraction(sel: u32) -> i32 {
    var k = array<i32, 8>(255, 223, 191, 159, 128, 96, 64, 32);
    return k[sel];
}

fn konst_color(sel: u32) -> vec3<i32> {
    if (sel <= 7u) {
        return vec3<i32>(konst_fraction(sel));
    }
    if (sel >= 12u && sel <= 15u) {
        return d.konst[sel - 12u].xyz;
    }
    if (sel >= 16u) {
        return vec3<i32>(d.konst[sel & 3u][(sel - 16u) / 4u]);
    }
    return vec3<i32>(0);
}

fn konst_alpha(sel: u32) -> i32 {
    if (sel <= 7u) {
        return konst_fraction(sel);
    }
    if (sel >= 16u) {
        return d.konst[sel & 3u][(sel - 16u) / 4u];
    }
    return 0;
}

// The TEV operator (mango-sw's tev::op) for one channel; `pa`/`pb` are the packed compare inputs
// (the color operator's R8/GR16/BGR24 compares), `has_packed` false for alpha.
fn op(env: u32, a: i32, b: i32, c: i32, dd: i32, pa: vec3<i32>, pb: vec3<i32>, has_packed: bool) -> i32 {
    let a8 = a & 0xFF;
    let b8 = b & 0xFF;
    let c8 = c & 0xFF;
    let bias = (env >> 16u) & 3u;
    let sub = (env & (1u << 18u)) != 0u;
    let clamp_on = (env & (1u << 19u)) != 0u;
    let shift = (env >> 20u) & 3u;
    var v: i32;
    if (bias == 3u) {
        var pass_: bool;
        if (shift == 3u || !has_packed) {
            if (sub) { pass_ = a8 == b8; } else { pass_ = a8 > b8; }
        } else {
            var x = 0u;
            var y = 0u;
            for (var i = 0u; i <= shift; i = i + 1u) {
                x = x | (u32(pa[i] & 0xFF) << (8u * i));
                y = y | (u32(pb[i] & 0xFF) << (8u * i));
            }
            if (sub) { pass_ = x == y; } else { pass_ = x > y; }
        }
        v = dd;
        if (pass_) { v = dd + c8; }
    } else {
        let cw = c8 + (c8 >> 7u);
        let lerp = ((256 - cw) * a8 + cw * b8 + 128) >> 8u;
        if (sub) { v = dd - lerp; } else { v = dd + lerp; }
        if (bias == 1u) { v = v + 128; }
        if (bias == 2u) { v = v - 128; }
        if (shift == 1u) { v = v << 1u; }
        if (shift == 2u) { v = v << 2u; }
        if (shift == 3u) { v = v >> 1u; }
    }
    if (clamp_on) { return clamp(v, 0, 255); }
    return clamp(v, -1024, 1023);
}

fn swizzle(x: vec4<i32>, s: vec4<u32>) -> vec4<i32> {
    return vec4<i32>(x[s.x], x[s.y], x[s.z], x[s.w]);
}

fn color_in(sel: u32, r: array<vec4<i32>, 4>, t: vec4<i32>, rc: vec4<i32>, kc: vec3<i32>) -> vec3<i32> {
    switch sel {
        case 0u, 2u, 4u, 6u: { return r[sel / 2u].xyz; }
        case 1u, 3u, 5u, 7u: { return vec3<i32>(r[sel / 2u].w); }
        case 8u: { return t.xyz; }
        case 9u: { return vec3<i32>(t.w); }
        case 10u: { return rc.xyz; }
        case 11u: { return vec3<i32>(rc.w); }
        case 12u: { return vec3<i32>(255); }
        case 13u: { return vec3<i32>(128); }
        case 14u: { return kc; }
        default: { return vec3<i32>(0); }
    }
}

fn alpha_in(sel: u32, r: array<vec4<i32>, 4>, t: vec4<i32>, rc: vec4<i32>, ka: i32) -> i32 {
    switch sel {
        case 0u, 1u, 2u, 3u: { return r[sel].w; }
        case 4u: { return t.w; }
        case 5u: { return rc.w; }
        case 6u: { return ka; }
        default: { return 0; }
    }
}

fn compare(op_: u32, a: u32, r: u32) -> bool {
    switch op_ & 7u {
        case 0u: { return false; }
        case 1u: { return a < r; }
        case 2u: { return a == r; }
        case 3u: { return a <= r; }
        case 4u: { return a > r; }
        case 5u: { return a != r; }
        case 6u: { return a >= r; }
        default: { return true; }
    }
}

fn alpha_pass(a: u32) -> bool {
    let f = d.misc.y;
    let p0 = compare(f >> 16u, a, f & 0xFFu);
    let p1 = compare(f >> 19u, a, (f >> 8u) & 0xFFu);
    switch (f >> 22u) & 3u {
        case 0u: { return p0 && p1; }
        case 1u: { return p0 || p1; }
        case 2u: { return p0 != p1; }
        default: { return p0 == p1; }
    }
}

// mango-sw's Fog::range_adjust.
fn range_adjust(x: u32) -> f32 {
    if (d.fog_mode.w == 0u) {
        return 1.0;
    }
    let dist = abs(f32((x & ~1u) + 1u) - d.fog_k.w) / 32.0;
    let i = min(u32(dist), 9u);
    let t = min(dist - f32(i), 1.0);
    let k0 = d.fog_range[i / 4u][i % 4u];
    if (i == 9u) {
        return k0;
    }
    let k1 = d.fog_range[(i + 1u) / 4u][(i + 1u) % 4u];
    return k0 + rnd((k1 - k0) * t);
}

// mango-sw's Fog::apply.
fn fog(c: vec4<u32>, z: u32, x: u32) -> vec4<u32> {
    let sel = d.fog_mode.x;
    if (sel == 0u) {
        return c;
    }
    let zs = f32(z) / 16777216.0;
    var ze: f32;
    if (d.fog_mode.y != 0u) {
        ze = d.fog_k.x * zs;
    } else {
        let den = d.fog_k.y - zs / f32(1u << d.fog_mode.z);
        if (den == 0.0) { ze = 3.4028235e38; } else { ze = dv(d.fog_k.x, den); }
    }
    let zn = clamp(rnd(ze * range_adjust(x)) - d.fog_k.z, 0.0, 1.0);
    var f: f32;
    switch sel {
        case 4u: { f = 1.0 - exp2(-8.0 * zn); }
        case 5u: { f = 1.0 - exp2(-8.0 * zn * zn); }
        case 6u: { f = exp2(-8.0 * zn); }
        case 7u: { f = exp2(-8.0 * zn * zn); }
        default: { f = zn; }
    }
    let rgb = clamp(rnd3(rnd3(vec3<f32>(c.xyz) * (1.0 - f)) + rnd3(d.fog_color.xyz * f)) + 0.5, vec3<f32>(0.0), vec3<f32>(255.0));
    return vec4<u32>(vec3<u32>(rgb), c.w);
}

// mango-sw's quantize: the EFB format's precision, back to 8 bits by bit replication.
fn q(v: u32, bits: u32) -> u32 {
    let k = v >> (8u - bits);
    return (k << (8u - bits)) | (k >> min(2u * bits - 8u, bits));
}

fn quantize(fmt: u32, c: vec4<u32>) -> vec4<u32> {
    if (fmt == 1u) {
        return vec4<u32>(q(c.x, 6u), q(c.y, 6u), q(c.z, 6u), q(c.w, 6u));
    }
    if (fmt == 2u) {
        return vec4<u32>(q(c.x, 5u), q(c.y, 6u), q(c.z, 5u), 255u);
    }
    return vec4<u32>(c.xyz, 255u);
}

// mango-sw's tex::wrap: 0 clamp, 1 repeat, 2 mirror.
fn wrap(x: i32, size: u32, mode: u32) -> u32 {
    let s = i32(size);
    if (mode == 1u) {
        return u32(x & max(s - 1, 0)) % size;
    }
    if (mode == 2u) {
        var p = x % (2 * s);
        if (p < 0) { p = p + 2 * s; }
        if (p >= s) { return u32(2 * s - 1 - p); }
        return u32(p);
    }
    return u32(clamp(x, 0, s - 1));
}

fn load(m: u32, at: vec2<u32>, l: u32) -> vec4<f32> {
    let p = vec2<i32>(at);
    let li = i32(l);
    switch m {
        case 0u: { return textureLoad(tex0, p, li); }
        case 1u: { return textureLoad(tex1, p, li); }
        case 2u: { return textureLoad(tex2, p, li); }
        case 3u: { return textureLoad(tex3, p, li); }
        case 4u: { return textureLoad(tex4, p, li); }
        case 5u: { return textureLoad(tex5, p, li); }
        case 6u: { return textureLoad(tex6, p, li); }
        default: { return textureLoad(tex7, p, li); }
    }
}

// `wrap` for a texture with k texels per texel: the texel's wrap, then the position inside it
// (reversed where mirror repeat reverses the texel).
fn wrap_scaled(x: i32, size: u32, mode: u32, k: i32) -> u32 {
    if (mode == 0u) {
        return u32(clamp(x, 0, i32(size) * k - 1));
    }
    let t = i32(floor(f32(x) / f32(k)));
    var sub = x - t * k;
    let s = i32(size);
    if (mode == 2u) {
        var p = t % (2 * s);
        if (p < 0) { p = p + 2 * s; }
        if (p >= s) { sub = k - 1 - sub; }
    }
    return wrap(t, size, mode) * u32(k) + u32(sub);
}

// TexMap::fetch: the level-l texel at signed (x, y), wrapped, as 0-255.
fn fetch(m: u32, l: u32, x: i32, y: i32) -> vec4<f32> {
    let mode = d.maps[2u * m];
    let size = d.maps[2u * m + 1u];
    let w = max(size.x >> l, 1u);
    let h = max(size.y >> l, 1u);
    return round(load(m, vec2<u32>(wrap(x, w, mode.x), wrap(y, h, mode.y)), l) * 255.0);
}

// `fetch` for a texture at scale (an EFB copy made on the GPU: one level, k texels per texel).
fn fetch_scaled(m: u32, x: i32, y: i32) -> vec4<f32> {
    let mode = d.maps[2u * m];
    let size = d.maps[2u * m + 1u];
    let k = i32(size.w);
    return round(load(m, vec2<u32>(wrap_scaled(x, size.x, mode.x, k), wrap_scaled(y, size.y, mode.y, k)), 0u) * 255.0);
}

// `sample_level` at level 0 for a texture at scale: the same filter on its own, finer texels.
fn sample_scaled(m: u32, u_in: f32, v_in: f32, linear: bool) -> vec4<f32> {
    let k = f32(d.maps[2u * m + 1u].w);
    var u = u_in * k;
    var v = v_in * k;
    if (!linear) {
        return fetch_scaled(m, i32(floor(u)), i32(floor(v)));
    }
    u = u - 0.5;
    v = v - 0.5;
    let x0 = floor(u);
    let y0 = floor(v);
    let fx = u - x0;
    let fy = v - y0;
    let xi = i32(x0);
    let yi = i32(y0);
    let t00 = fetch_scaled(m, xi, yi);
    let t10 = fetch_scaled(m, xi + 1, yi);
    let t01 = fetch_scaled(m, xi, yi + 1);
    let t11 = fetch_scaled(m, xi + 1, yi + 1);
    let top = rnd4(t00 * (1.0 - fx)) + rnd4(t10 * fx);
    let bot = rnd4(t01 * (1.0 - fx)) + rnd4(t11 * fx);
    return rnd4(top * (1.0 - fy)) + rnd4(bot * fy);
}

// TexMap::sample_level.
fn sample_level(m: u32, l: u32, u_in: f32, v_in: f32, linear: bool) -> vec4<f32> {
    let k = f32(1u << l);
    var u = u_in / k;
    var v = v_in / k;
    if (!linear) {
        return fetch(m, l, i32(floor(u)), i32(floor(v)));
    }
    u = u - 0.5;
    v = v - 0.5;
    let x0 = floor(u);
    let y0 = floor(v);
    let fx = u - x0;
    let fy = v - y0;
    let xi = i32(x0);
    let yi = i32(y0);
    let t00 = fetch(m, l, xi, yi);
    let t10 = fetch(m, l, xi + 1, yi);
    let t01 = fetch(m, l, xi, yi + 1);
    let t11 = fetch(m, l, xi + 1, yi + 1);
    let top = rnd4(t00 * (1.0 - fx)) + rnd4(t10 * fx);
    let bot = rnd4(t01 * (1.0 - fx)) + rnd4(t11 * fx);
    return rnd4(top * (1.0 - fy)) + rnd4(bot * fy);
}

// TexMap::sample: texel coordinates and the LOD before the bias.
fn sample(m: u32, u: f32, v: f32, lod_in: f32) -> vec4<i32> {
    let mode = d.maps[2u * m];
    let top = d.maps[2u * m + 1u].z;
    let lk = d.map_lod[m];
    let lod = clamp(lod_in + lk.x, lk.y, lk.z);
    var c: vec4<f32>;
    if (d.maps[2u * m + 1u].w > 1u) {
        // An EFB copy at scale has one level: magnification's filter, or the min filter's.
        var linear = mode.z != 0u;
        if (lod > 0.0) { linear = mode.w >= 4u; }
        c = sample_scaled(m, u, v, linear);
    } else if (lod <= 0.0) {
        c = sample_level(m, 0u, u, v, mode.z != 0u);
    } else {
        let linear = mode.w >= 4u;
        switch mode.w & 3u {
            case 1u: { c = sample_level(m, min(u32(round(lod)), top), u, v, linear); }
            case 2u: {
                let l0 = min(u32(floor(lod)), top);
                let l1 = min(l0 + 1u, top);
                let f = lod - floor(lod);
                c = rnd4(sample_level(m, l0, u, v, linear) * (1.0 - f)) + rnd4(sample_level(m, l1, u, v, linear) * f);
            }
            default: { c = sample_level(m, 0u, u, v, linear); }
        }
    }
    return vec4<i32>(clamp(c + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));
}

// mango-sw's blend factor: `other` is the other side's color.
fn factor(f: u32, other: vec4<u32>, i: u32, src: vec4<u32>, dst: vec4<u32>) -> u32 {
    switch f {
        case 0u: { return 0u; }
        case 1u: { return 255u; }
        case 2u: { return other[i]; }
        case 3u: { return 255u - other[i]; }
        case 4u: { return src.w; }
        case 5u: { return 255u - src.w; }
        case 6u: { return dst.w; }
        default: { return 255u - dst.w; }
    }
}

fn logic(op: u32, s: u32, d: u32) -> u32 {
    switch op {
        case 0u: { return 0u; }
        case 1u: { return s & d; }
        case 2u: { return s & ~d; }
        case 3u: { return s; }
        case 4u: { return ~s & d; }
        case 5u: { return d; }
        case 6u: { return s ^ d; }
        case 7u: { return s | d; }
        case 8u: { return ~(s | d); }
        case 9u: { return ~(s ^ d); }
        case 10u: { return ~d; }
        case 11u: { return s | ~d; }
        case 12u: { return ~s; }
        case 13u: { return ~s | d; }
        case 14u: { return ~(s & d); }
        default: { return 0xFFu; }
    }
}

// mango-sw's blend (PE_CMODE0): the blend, the subtract mode, or a logic op, in integers.
fn blend_sw(cm: u32, src: vec4<u32>, dst: vec4<u32>) -> vec4<u32> {
    var o = src;
    if ((cm & 1u) != 0u) {
        if ((cm & (1u << 11u)) != 0u) {
            return vec4<u32>(max(vec4<i32>(dst) - vec4<i32>(src), vec4<i32>(0)));
        }
        let sf = (cm >> 8u) & 7u;
        let df = (cm >> 5u) & 7u;
        for (var i = 0u; i < 4u; i = i + 1u) {
            let v = src[i] * factor(sf, dst, i, src, dst) + dst[i] * factor(df, src, i, src, dst);
            o[i] = min((v + 127u) / 255u, 255u);
        }
        return o;
    }
    if ((cm & 2u) != 0u) {
        let op = (cm >> 12u) & 15u;
        for (var i = 0u; i < 4u; i = i + 1u) {
            o[i] = logic(op, src[i], dst[i]) & 0xFFu;
        }
    }
    return o;
}

struct Out {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

// Indirect::active: whether stage s does anything indirect.
fn ind_active(s: u32) -> bool {
    let c = d.ind_cmd[s / 4u][s % 4u];
    return d.ind_stage[0].z > 0u && (((c >> 9u) & 15u) != 0u || ((c >> 13u) & 0x3Fu) != 0u || (c & (1u << 20u)) != 0u);
}

// The direct coordinate's wrap (Indirect::coord's `wrap`): 1-5 wrap at 256 >> (w - 1), 6 is
// zero. As Rust's rem_euclid for floats.
fn ind_wrap(x: f32, w: u32) -> f32 {
    if (w >= 1u && w <= 5u) {
        let m = f32(256u >> (w - 1u));
        var r = x % m;
        if (r < 0.0) { r = r + m; }
        return r;
    }
    if (w == 6u) { return 0.0; }
    return x;
}

// Indirect::coord: stage s's coordinate (texels) from its direct one and the indirect texel,
// with the previous stage's offset (updated to this stage's).
fn ind_coord(s: u32, direct: vec2<f32>, texel: vec4<i32>, prev: ptr<function, vec2<f32>>) -> vec2<f32> {
    let c = d.ind_cmd[s / 4u][s % 4u];
    let fmt = (c >> 2u) & 3u;
    let bias = (c >> 4u) & 7u;
    let m = (c >> 9u) & 15u;
    var bits = 8u;
    var b = -128.0;
    if (fmt == 1u) { bits = 5u; b = 1.0; }
    if (fmt == 2u) { bits = 4u; b = 1.0; }
    if (fmt == 3u) { bits = 3u; b = 1.0; }
    let mask = (1u << bits) - 1u;
    var v = vec3<f32>(f32(u32(texel.w) & mask), f32(u32(texel.z) & mask), f32(u32(texel.y) & mask));
    if ((bias & 1u) != 0u) { v.x = v.x + b; }
    if ((bias & 2u) != 0u) { v.y = v.y + b; }
    if ((bias & 4u) != 0u) { v.z = v.z + b; }
    var off = vec2<f32>(0.0);
    if (m >= 1u && m <= 3u) {
        let k0 = d.ind_mtx[2u * (m - 1u)];
        let k1 = d.ind_mtx[2u * (m - 1u) + 1u];
        off = vec2<f32>((rnd(rnd(k0.x * v.x) + rnd(k0.z * v.y)) + rnd(k1.x * v.z)) * k1.z, (rnd(rnd(k0.y * v.x) + rnd(k0.w * v.y)) + rnd(k1.y * v.z)) * k1.z);
    } else if (m >= 5u && m <= 7u) {
        let e = d.ind_mtx[2u * (m - 5u) + 1u].z;
        off = vec2<f32>((direct.x / 256.0 * v.x) * e, (direct.y / 256.0 * v.x) * e);
    } else if (m >= 9u && m <= 11u) {
        let e = d.ind_mtx[2u * (m - 9u) + 1u].z;
        off = vec2<f32>((direct.x / 256.0 * v.y) * e, (direct.y / 256.0 * v.y) * e);
    }
    let base = vec2<f32>(ind_wrap(direct.x, (c >> 13u) & 7u), ind_wrap(direct.y, (c >> 16u) & 7u));
    var total = off;
    if ((c & (1u << 20u)) != 0u) { total = off + *prev; }
    *prev = total;
    return base + total;
}

// Texture coordinate c in texels at an offset (in EFB pixels) from the pixel centre (fx, fy):
// mango-sw's uv(t, dx, dy).
fn uv(base: u32, c: u32, fx: f32, fy: f32) -> vec2<f32> {
    let iw = ev(base, 1u, fx, fy);
    var ww = 0.0;
    if (iw != 0.0) { ww = dv(1.0, iw); }
    let s = ev(base, 10u + 3u * c, fx, fy) * ww;
    let t = ev(base, 11u + 3u * c, fx, fy) * ww;
    var q = ev(base, 12u + 3u * c, fx, fy) * ww;
    if (q == 0.0) { q = 1.0; }
    return vec2<f32>(dv(s, q) * d.tex_scale[c].x, dv(t, q) * d.tex_scale[c].y);
}

@fragment
fn fs(v: FragIn) -> Out {
    let base = v.tri * PLANES;
    // The pixel centre in EFB pixels (at 1x, px + 0.5 exactly).
    let sc = d.screen.z;
    let fx = v.clip.x / sc;
    let fy = v.clip.y / sc;
    if (!covered(base, fx, fy)) {
        discard;
    }
    let inv_w = ev(base, 1u, fx, fy);
    var w = 0.0;
    if (inv_w != 0.0) { w = dv(1.0, inv_w); }
    var c0 = vec4<f32>(ev(base, 2u, fx, fy), ev(base, 3u, fx, fy), ev(base, 4u, fx, fy), ev(base, 5u, fx, fy));
    var c1 = vec4<f32>(ev(base, 6u, fx, fy), ev(base, 7u, fx, fy), ev(base, 8u, fx, fy), ev(base, 9u, fx, fy));
    let ras0 = vec4<i32>(clamp(rnd4(c0 * w) + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));
    let ras1 = vec4<i32>(clamp(rnd4(c1 * w) + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));

    var r = d.regs;
    var last = vec4<i32>(0);
    var prev = vec2<f32>(0.0);
    for (var s = 0u; s < d.misc.x; s = s + 1u) {
        let st = d.stage[s];
        let cenv = st.x;
        let aenv = st.y;
        let tref = st.z;
        let tsw = d.swap[(aenv >> 2u) & 3u];
        let rsw = d.swap[aenv & 3u];
        var t_raw = vec4<i32>(255);
        if ((tref & 0x40u) != 0u) {
            let m = tref & 7u;
            let c = (tref >> 3u) & 7u;
            let p0 = uv(base, c, fx, fy);
            var p = p0;
            if (ind_active(s)) {
                let src = d.ind_cmd[s / 4u][s % 4u] & 3u;
                let ist = d.ind_stage[src];
                let ik = d.ind_k[src];
                let ip = uv(base, ist.y, fx, fy);
                let texel = sample(ist.x, ip.x * ik.x, ip.y * ik.y, -16.0);
                p = ind_coord(s, p0, texel, &prev);
            }
            // The LOD from the direct coordinate's neighbours, shifted by the indirect offset
            // (mango-sw's pixel). The neighbour is one output pixel away: 1 / scale EFB pixels,
            // so at a render scale the footprint (and the level) is the output pixel's.
            let off = p - p0;
            let step = 1.0 / sc;
            let px = rnd2(uv(base, c, fx + step, fy) + off);
            let py = rnd2(uv(base, c, fx, fy + step) + off);
            let ex = px - p;
            let ey = py - p;
            let rho = sqrt(max(rnd(ex.x * ex.x) + rnd(ex.y * ex.y), rnd(ey.x * ey.x) + rnd(ey.y * ey.y)));
            var lod = -16.0;
            if (rho > 0.0) { lod = log2(rho); }
            t_raw = sample(m, p.x, p.y, lod);
        }
        let t = swizzle(t_raw, tsw);
        var rc_raw = vec4<i32>(0);
        let ras = (tref >> 7u) & 7u;
        if (ras == 0u || ras == 2u || ras == 4u) { rc_raw = ras0; }
        if (ras == 1u || ras == 3u || ras == 5u) { rc_raw = ras1; }
        let rc = swizzle(rc_raw, rsw);
        let kc = konst_color(st.w & 31u);
        let ka = konst_alpha((st.w >> 5u) & 31u);

        let ca = color_in((cenv >> 12u) & 15u, r, t, rc, kc);
        let cb = color_in((cenv >> 8u) & 15u, r, t, rc, kc);
        let cc = color_in((cenv >> 4u) & 15u, r, t, rc, kc);
        let cd = color_in(cenv & 15u, r, t, rc, kc);
        var o = vec4<i32>(0);
        o.x = op(cenv, ca.x, cb.x, cc.x, cd.x, ca, cb, true);
        o.y = op(cenv, ca.y, cb.y, cc.y, cd.y, ca, cb, true);
        o.z = op(cenv, ca.z, cb.z, cc.z, cd.z, ca, cb, true);
        let aa = alpha_in((aenv >> 13u) & 7u, r, t, rc, ka);
        let ab = alpha_in((aenv >> 10u) & 7u, r, t, rc, ka);
        let ac = alpha_in((aenv >> 7u) & 7u, r, t, rc, ka);
        let ad = alpha_in((aenv >> 4u) & 7u, r, t, rc, ka);
        o.w = op(aenv, aa, ab, ac, ad, vec3<i32>(0), vec3<i32>(0), false);

        let cdst = (cenv >> 22u) & 3u;
        let adst = (aenv >> 22u) & 3u;
        r[cdst] = vec4<i32>(o.xyz, r[cdst].w);
        r[adst].w = o.w;
        last = o;
    }
    var color = vec4<u32>(clamp(last, vec4<i32>(0), vec4<i32>(255)));

    let z = u32(clamp(ev(base, 0u, fx, fy), 0.0, 16777215.0));
    let x = u32(fx);
    color = fog(color, z, x);
    if ((d.pe.x & 1u) == 0u && !alpha_pass(color.w)) {
        discard;
    }
    var out: Out;
    if ((d.pe.x & 2u) != 0u) {
        // The programmable path: mango-sw's pixel engine after the tests, exactly (the
        // pipeline writes everything, unblended).
        let dst = vec4<u32>(round(textureLoad(dst_tex, vec2<i32>(v.clip.xy), 0) * 255.0));
        var o = blend_sw(d.pe.y, color, dst);
        if ((d.pe.y & 0x08u) == 0u) { o = vec4<u32>(dst.xyz, o.w); }
        if ((d.pe.y & 0x10u) == 0u) { o.w = dst.w; }
        if ((d.pe.z & 0x100u) != 0u) { o.w = d.pe.z & 0xFFu; }
        out.color = vec4<f32>(quantize(d.misc.z, o)) / 255.0;
        out.depth = f32(z) / 16777216.0;
        return out;
    }
    // The fixed-function path. PE_CMODE1's constant alpha is what the pixel's alpha becomes; a
    // blend by source alpha with it on takes the programmable path above, so here it can be
    // the output alpha.
    if ((d.misc.w & 0x100u) != 0u) {
        color.w = d.misc.w & 0xFFu;
    }
    // mango-sw blends, then quantizes. Here the blend comes after the shader, so the alpha it
    // reads must be the TEV's: only RGBA6 keeps alpha (the other formats never write it, by the
    // write mask), and quantizing it there first is exact whenever the draw does not blend.
    var qc = quantize(d.misc.z, color);
    if (d.misc.z != 1u) {
        qc.w = color.w;
    }
    out.color = vec4<f32>(qc) / 255.0;
    out.depth = f32(z) / 16777216.0;
    return out;
}
