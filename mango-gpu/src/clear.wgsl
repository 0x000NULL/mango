// EFB clears (a copy's clear bit): the color (0-255) and z of BP 4Fh-51h, quantized on the CPU.
struct Clear {
    color: vec4<f32>,
    depth: vec4<f32>,
};

@group(0) @binding(0) var<uniform> clear_k: Clear;

@vertex
fn vs_clear(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    // One triangle over the whole target; the scissor picks the copy's rectangle.
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.5, 1.0);
}

struct ClearOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_clear() -> ClearOut {
    var o: ClearOut;
    o.color = clear_k.color / 255.0;
    o.depth = clear_k.depth.x;
    return o;
}
