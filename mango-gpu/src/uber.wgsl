// mango-gpu's ubershader: one fragment shader that interprets the TEV state of each draw, so no
// draw waits for a pipeline. The TEV runs in integer arithmetic with mango-sw's formulas
// (mango-sw/src/tev.rs: the operator, the swap tables, konst, the compare modes), then fog
// (mango-sw's Fog), the alpha compare, and the EFB format's quantization. Vertices arrive in EFB
// pixels from mango-sw's geom; interpolants are already divided by w and interpolated linearly in
// screen space, then divided by the interpolated 1/w, as mango-sw does.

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
    // x, y: the EFB size in pixels (at 1x); z: the render scale.
    screen: vec4<f32>,
};

@group(0) @binding(0) var<uniform> d: Draw;

struct In {
    // x, y in EFB pixels, screen z, 1/w.
    @location(0) pos: vec4<f32>,
    @location(1) c0: vec4<f32>,
    @location(2) c1: vec4<f32>,
    @location(3) t0: vec4<f32>,
    @location(4) t1: vec4<f32>,
    @location(5) t2: vec4<f32>,
    @location(6) t3: vec4<f32>,
    @location(7) t4: vec4<f32>,
    @location(8) t5: vec4<f32>,
    @location(9) t6: vec4<f32>,
    @location(10) t7: vec4<f32>,
};

struct Varyings {
    @builtin(position) clip: vec4<f32>,
    // Screen z and 1/w.
    @location(0) @interpolate(linear) zw: vec2<f32>,
    @location(1) @interpolate(linear) c0: vec4<f32>,
    @location(2) @interpolate(linear) c1: vec4<f32>,
    @location(3) @interpolate(linear) t0: vec3<f32>,
    @location(4) @interpolate(linear) t1: vec3<f32>,
    @location(5) @interpolate(linear) t2: vec3<f32>,
    @location(6) @interpolate(linear) t3: vec3<f32>,
    @location(7) @interpolate(linear) t4: vec3<f32>,
    @location(8) @interpolate(linear) t5: vec3<f32>,
    @location(9) @interpolate(linear) t6: vec3<f32>,
    @location(10) @interpolate(linear) t7: vec3<f32>,
};

@vertex
fn vs(v: In) -> Varyings {
    var o: Varyings;
    // EFB pixels to clip space with w = 1: the rasterizer then interpolates linearly in screen
    // space, and the fragment shader does the perspective division itself.
    let x = v.pos.x / d.screen.x * 2.0 - 1.0;
    let y = 1.0 - v.pos.y / d.screen.y * 2.0;
    o.clip = vec4<f32>(x, y, 0.5, 1.0);
    o.zw = vec2<f32>(v.pos.z, v.pos.w);
    o.c0 = v.c0;
    o.c1 = v.c1;
    o.t0 = v.t0.xyz;
    o.t1 = v.t1.xyz;
    o.t2 = v.t2.xyz;
    o.t3 = v.t3.xyz;
    o.t4 = v.t4.xyz;
    o.t5 = v.t5.xyz;
    o.t6 = v.t6.xyz;
    o.t7 = v.t7.xyz;
    return o;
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
    return k0 + (k1 - k0) * t;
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
        if (den == 0.0) { ze = 3.4028235e38; } else { ze = d.fog_k.x / den; }
    }
    let zn = clamp(ze * range_adjust(x) - d.fog_k.z, 0.0, 1.0);
    var f: f32;
    switch sel {
        case 4u: { f = 1.0 - exp2(-8.0 * zn); }
        case 5u: { f = 1.0 - exp2(-8.0 * zn * zn); }
        case 6u: { f = exp2(-8.0 * zn); }
        case 7u: { f = exp2(-8.0 * zn * zn); }
        default: { f = zn; }
    }
    let rgb = clamp(vec3<f32>(c.xyz) * (1.0 - f) + d.fog_color.xyz * f + 0.5, vec3<f32>(0.0), vec3<f32>(255.0));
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

struct Out {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs(v: Varyings) -> Out {
    let inv_w = v.zw.y;
    var w = 0.0;
    if (inv_w != 0.0) { w = 1.0 / inv_w; }
    let ras0 = vec4<i32>(clamp(v.c0 * w + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));
    let ras1 = vec4<i32>(clamp(v.c1 * w + 0.5, vec4<f32>(0.0), vec4<f32>(255.0)));

    var r = d.regs;
    var last = vec4<i32>(0);
    for (var s = 0u; s < d.misc.x; s = s + 1u) {
        let st = d.stage[s];
        let cenv = st.x;
        let aenv = st.y;
        let tref = st.z;
        let tsw = d.swap[(aenv >> 2u) & 3u];
        let rsw = d.swap[aenv & 3u];
        // Textures arrive with step 3; until then every map reads white, as a disabled one does.
        let t = swizzle(vec4<i32>(255), tsw);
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

    let z = u32(clamp(v.zw.x, 0.0, 16777215.0));
    let x = u32(v.clip.x / d.screen.z);
    color = fog(color, z, x);
    if (!alpha_pass(color.w)) {
        discard;
    }
    var out: Out;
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
