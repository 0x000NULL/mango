# M3 design: mango-gpu

Draft for review (2026-10-17). M3's exit: every pinned
checkpoint meets the PSNR threshold against mango-sw on the development PC and the Mac, and an upscaled 2x/3x
frame is reviewed.

## Ground rules this design keeps

- **mango-sw stays the oracle.** It is the only hashed renderer. mango-gpu is never hashed, and
  is compared to mango-sw by PSNR only.
- **Same inputs, same order.** mango-gpu implements the same `gx::Renderer` trait (`draw`,
  `efb_copy`, `bp_written`), so mango-core does not change, apart from one new trait method for
  frame delivery (see "Frames").
- **Fallback.** No adapter, or only a software one (WARP, llvmpipe, SwiftShader), means
  mango-sw, and the frontend says so. A software adapter is used only when asked
  (`MANGO_GPU_ALLOW_SOFTWARE=1`, for CI experiments).
- **Clean-room.** No new sources: the same patents and YAGCD as mango-sw, plus wgpu's own
  documentation. The GPU-specific choices go in CLEAN-ROOM's choices section, as mango-sw's did.

## Crate and dependencies

- `wgpu = "30.0.1"` (MIT OR Apache-2.0, MSRV 1.87, under our 1.89) and `pollster = "0.4"`
  (Apache-2.0/MIT/Zlib) to block on device creation. naga comes with wgpu. Each is recorded in
  CLEAN-ROOM's crate table before the first commit that adds it.
- Backends: Vulkan first on Windows, Linux and Android, then DX12 on Windows and GLES on Android.
  Metal on macOS and iOS.
- `mango-gpu` depends on `mango-sw` and reuses its CPU-side stages: `xform` (the transform,
  lighting, texgen), `tex` (texture decoding to RGBA8 and the TLUT), `ind`'s register reading,
  and the TEV and fog register decoding. Sharing that code means a mismatch can only come from
  rasterization, the TEV arithmetic or the pixel engine, which keeps PSNR misses easy to place.
  Moving the transform into a vertex shader is a speed question for M9, and is measured first.

```
mango-gpu/src/
  lib.rs        GpuRenderer (gx::Renderer), available(), Options { scale, backend, shader_cache }
  device.rs     adapter choice (backend order, reject software adapters), limits, the device-lost path
  efb.rs        the EFB at scale: RGBA8 color + Depth32Float, the pixel format's quantization
  draw.rs       per-draw batching: the vertex ring, the per-draw uniform ring, one render pass per EFB pass
  uber.wgsl     the ubershader: TEV, indirect, fog, alpha compare, quantization, all from uniforms
  spec.rs       specialised WGSL generated from a TEV config, compiled in the background, cached
  blend.rs      BP 41h/42h to wgpu blend and write-mask state; the programmable path for the rest
  texcache.rs   textures keyed by (address, format, size, TLUT hash, content hash); EFB copies as GPU textures
  copy.rs       EFB copies: to XFB (YCbCr, filter, gamma) and to texture (formats), at scale; optional copy to RAM
  readback.rs   the one-frame-deferred async readback of the XFB the VI shows
  copy.wgsl, present.wgsl
```

## The pipeline

**Vertices.** `draw` runs mango-sw's `xform` on the CPU and uploads screen-space vertices to a
ring buffer: x, y, z, 1/w, two colors and eight (s, t, q). The near-plane clip stays on the CPU
too. Points and lines become quads exactly as mango-sw builds them. Primitives batch until a
state change that needs a new pipeline, a copy, or the end of the field.

**Rasterization.** Pixel centres at +0.5 and a top-left fill rule are what wgpu's rasterizer
already does. That matches mango-sw's choice, but GPUs differ in subpixel precision, which is one
reason we compare by PSNR. Culling (REJECT_EN) is done on the CPU, as mango-sw does, so the
winding convention cannot differ. The viewport is the EFB at scale, and the scissor is BP 49h/4Ah
less its offset, times the scale.

**The ubershader.** One fragment shader reads a per-draw uniform block:
- up to 16 TEV stages (the color and alpha ops, swap tables, konst selections, registers);
- the texture-map bindings and their sampler state;
- the indirect stages and matrices;
- fog (including range adjustment), and alpha compare.

The TEV runs in **integer arithmetic** (`u32`/`i32` in WGSL), with mango-sw's exact formulas:
`c + (c >> 7)` weights, the rounded lerp, the bias/scale/clamp. Colors are 8-bit as in the EFB
format, so the GPU's TEV result matches mango-sw's bit for bit whenever the interpolated inputs
agree. Up to eight textures are bound as a `texture_2d_array` per format class, or as eight
bindings (wgpu's default limits allow 16 sampled textures per stage). One bind-group layout
serves every draw, so the ubershader never needs a new pipeline layout.

**Specialised pipelines** (after the ubershader works): `spec.rs` hashes the TEV, indirect and
fog configuration (not the colors) into a key and generates straight-line WGSL with the stages
unrolled. It compiles on a worker thread, and draws keep using the ubershader until the pipeline
is ready, so nothing stutters. A disk cache under the frontend's cache directory stores the
generated WGSL and (on Vulkan) a `wgpu::PipelineCache` blob, keyed by config hash plus the wgpu
version and adapter. The cache is an optimisation only: deleting it changes nothing visible.

**Depth.** Depth32Float, written from the shader as `z / 2^24` with z quantized to 24 bits as
mango-sw does. The compare is the matching `CompareFunction`; update is the depth write flag.
Early versus late z (BP 43h's z-comp location) maps to whether the shader may `discard` before
the depth test. wgpu cannot force early z when a shader discards, so when z is early **and**
alpha compare can fail, the draw takes the programmable path (below). That case is rare.

**Blend and logic ops.** Fixed-function wgpu blending covers BP 41h's factors, the subtract mode
(`ReverseSubtract`: destination minus source, our reading) and the color/alpha write masks. Two
cases are not fixed-function:
1. logic ops, which wgpu does not expose;
2. EFB formats whose precision mango-sw quantizes after blending (RGBA6, RGB565).
These take a **programmable path**: the EFB is copied to a texture, and the draw reads it, blends
or applies the logic op in the shader, quantizes, and writes. That costs a copy per such draw, so
it is batched by region and switched on only when the state needs it. For RGB8 and opaque draws,
quantizing the shader output is exact without it. Dithering stays off, as in mango-sw.

## Textures

- **Decoding** reuses `mango_sw::tex` (every format, including CMPR and the TLUT formats) on the
  CPU, giving RGBA8 uploads. Decoding on the GPU (compute) is a later speed step, and only if
  measured.
- **The cache key** is (address, format, width, height, mip count, TLUT format, a hash of the
  TLUT bytes used), plus an xxh3 of the texture's bytes, checked when the texture is bound in a
  new field or after any CPU write overlaps it. mango-core already sees CPU writes, so a dirty-page
  bitmap for main RAM is cheap to add. TMEM preloads stay a to-do, as in mango-sw.
- **Sampling.** Our own sampler math in the shader (wrap, clamp, mirror, LOD from the same
  derivatives mango-sw uses, its bias and clamps, bilinear and the mip filters), using `textureLoad`
  on unfiltered textures. Hardware samplers round differently between vendors; doing it in the
  shader keeps the development PC's and the Mac's PSNR close. Hardware filtering can be an option once the
  PSNR numbers say it is harmless.
- **EFB-to-texture copies** become GPU textures at scale, entered in the cache under their
  destination address, so games that copy and then sample never touch RAM. **Copy to RAM** (an
  option; on by default where mango-sw-exact reads are needed) also reads the copy back and writes
  it in the destination format, for titles that read copies on the CPU. Which titles need it is
  recorded in COMPAT as it is found.

## Copies to the XFB and frames

- An EFB-to-XFB copy runs `copy.wgsl` on the GPU at scale: the box filter and the 7-tap vertical
  filter folded into three line weights, the Y scale, gamma, and YCbCr. The result is kept as an
  RGBA texture in an **XFB pool** keyed by destination address and stride, with the YCbCr
  rounding applied so colors match mango-sw's round trip through YCbYCr.
- **Frames.** A new `gx::Renderer` method, `fn frame(&mut self, vi: &Vi) -> Option<Frame>`
  (default `None`), lets the GPU renderer answer for the XFB the VI scans out. The trait change is
  in mango-core; the default keeps mango-sw unchanged. mango-gpu looks the TFBL/BFBL addresses up
  in the XFB pool and interleaves the fields as the VI does. It then starts an async `map_async`
  readback into a staging buffer and returns the **previous** field's RGBA (one field of latency,
  which the frontend's frame queue absorbs). With no matching XFB entry (a game drawing the XFB on
  the CPU), the renderer copies the XFB from RAM and scans it out the reference way.
- **Scale.** `Options::scale` (1-4) multiplies the EFB, copies and the XFB pool. Frames come out
  at 640·s x 480·s. Copies to RAM are always at 1x: they are box-downsampled before writing, so
  RAM looks the same at every scale. Goldens and PSNR run at 1x.

## Threads and the device

wgpu calls happen on the emulation thread inside `draw` and `efb_copy`. They are cheap: a ring
write and a recorded command. Submission happens at copies and at the end of each field. The
device-lost path drops the renderer and switches to mango-sw for the rest of the session, with a
UI message. A worker thread compiles specialised pipelines. On iOS and Android the ffi creates the
device (CORE-ABI v1.7 draft, M7) through the same `device.rs`.

## The PSNR harness

`mango-test --psnr-against-sw` (and a library function `psnr_against_sw`) runs **one** emulation
with a tee renderer. Every `draw`, `efb_copy` and `bp_written` goes to mango-sw first, which is
authoritative for RAM (copies to RAM come from mango-sw only, so emulation is identical with or
without the GPU), then to mango-gpu. At each checkpoint field it compares mango-sw's frame with
mango-gpu's (the GPU frame read back synchronously for the test) and reports:
- PSNR over RGB (all pixels), and the worst 32x32 tile's PSNR;
- the count of pixels that differ by more than 16 in any channel;
- with `--psnr-diff out.png`, a heat map.

**Proposed thresholds** (to be set at review): whole frame **≥ 40 dB** and worst tile
**≥ 30 dB** for our homebrew scenes (hello, gxtest, gxtest2); whole frame **≥ 35 dB** and worst
tile **≥ 25 dB** for the two titles. They are per checkpoint and per machine, with no averaging
across checkpoints. Integer TEV and shader-side sampling should put the homebrew scenes far above
these. The numbers are taken on the development PC (RTX 5060 Ti, Vulkan and DX12) and the Mac (Metal).

**Where it runs.**
- CI's Linux runner has no GPU. There, `cargo test` builds mango-gpu and runs its unit tests
  (WGSL validation through naga, the uniform layout, the cache keys) with no adapter.
- The GPU tier is `tests/gpu.rs`, gated on `MANGO_GPU=1`, plus MANGO_ROMS for the titles.
- First M3 step: a workflow_dispatch job on the self-hosted Windows runner (`ci.yml`, not
  `release.yml`) that only lists adapters, to learn whether the runner service (session 0) can
  open a hardware adapter. If it can, the GPU tier becomes a CI job on Windows (and the Mac when
  it is back). If it cannot, the GPU tier is a scripted local gate under the heavy-build lock
  (`scripts/gpu-gate.sh`), reported with numbers.
- An upscaled 2x and 3x frame of each title goes to review, as PNGs
  (never committed).

## Order of work

1. wgpu and pollster recorded in CLEAN-ROOM. `device.rs` and `available()`. The adapter-listing
   CI job on Windows (one dispatch of `ci.yml`).
2. EFB targets, the vertex path from `xform`, the ubershader with TEV (no textures), XFB copies,
   frames and readback. Then `--psnr-against-sw` on hello.
3. Textures, the cache, shader-side sampling: gxtest.
4. Indirect, fog, the programmable blend path, EFB-to-texture copies: gxtest2, then WW and Melee.
5. Scale 2x/3x, then the review frames.
6. Specialised pipelines and the disk cache; the fallback and device-lost paths, tested by
   forcing them.

Each step lands green with its tests. The PSNR numbers go to PROGRESS as they are measured.

## Open questions

1. The PSNR thresholds above: set them, or say what you would rather use.
2. The `gx::Renderer::frame` trait method: fine as a mango-core change, or should frames stay
   outside the trait?
3. One `workflow_dispatch` of `ci.yml` on the Windows runner for the adapter probe: OK to
   dispatch it when ready? (It is not `release.yml`, but it uses the shared Windows runners.)
