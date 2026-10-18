// A save state's EFB back onto the GPU: its 1x color and 24-bit depth, each EFB pixel filling
// its scale x scale samples. Depth cannot be copied into a depth texture, so this pass writes it.

@group(0) @binding(0) var color_1x: texture_2d<f32>;
@group(0) @binding(1) var depth_1x: texture_2d<u32>;
// x: the render scale.
@group(0) @binding(2) var<uniform> restore_k: vec4<u32>;

@vertex
fn vs_restore(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.5, 1.0);
}

struct RestoreOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_restore(@builtin(position) pos: vec4<f32>) -> RestoreOut {
    let at = vec2<i32>(vec2<u32>(pos.xy) / max(restore_k.x, 1u));
    var o: RestoreOut;
    o.color = textureLoad(color_1x, at, 0);
    o.depth = f32(textureLoad(depth_1x, at, 0).x) / 16777216.0;
    return o;
}
