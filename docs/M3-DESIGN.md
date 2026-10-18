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
  destination address, so games that copy and then sample never wait for the GPU. RAM still gets
  every copy's bytes, exactly when anything could see them: "GPU-resident EFB-to-texture copies"
  below. (Until those land, copies go through RAM: read back, then mango-sw's copy.)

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

## Start-up and pipelines (measured 2026-10-17, the development PC, RTX 5060 Ti, Vulkan)

`cargo run --release -p mango-test --example startup -- <image>` (two runs: cold, then warm):

| | gxtest3 cold | gxtest3 warm | gxtest2 warm |
|---|---|---|---|
| open the device | 1865 ms | 984 ms | 981 ms |
| the rest of `new` | 72 ms | 19 ms | 18 ms |
| draw pipelines | 7 in 2910 ms | 7 in 9 ms | 2 in 3 ms |
| first frame (field 1) | 5048 ms | 1200 ms | 1193 ms |

- **Each draw pipeline is a full compile of the ubershader**, 250 to 400 ms cold. The warm runs
  are fast only because NVIDIA's own driver cache kept the compiles. So a cold cache stalls the
  game about 300 ms on every new blend and depth combination, mid-play. That is the stutter to
  fix, and a phone's first launch is always cold.
- **Opening the device** is 0.5 to 1 s, nearly all in the Vulkan loader and driver: instance
  creation alone measured 240 to 725 ms (`cargo run -p mango-gpu --example opentime`). It is the
  same with implicit layers disabled and with wgpu's instance flags cleared, so it is not ours.
  The frontend can open the device on a thread while the disc boots.

The plan, in M3:
1. **No stalls in play.** Draw pipelines compile on a worker thread. Until a draw's fixed-function
   pipeline is ready, the draw takes the programmable path, which blends in the shader. It is
   exact against mango-sw's blend and needs only one pipeline per depth state (compare 0-7 x
   write, 16). Those 16 are built at start-up, in parallel, before the first draw.
2. **Warm starts everywhere wgpu allows.** A `wgpu::PipelineCache` (Vulkan: desktop and Android)
   is saved to the frontend's cache directory, keyed by the wgpu version, the adapter (vendor,
   device, driver) and a hash of uber.wgsl, and loaded at start. Metal has no wgpu pipeline cache.
   The Mac's numbers say whether Apple's system shader cache is enough. Deleting the cache only
   changes timing.
3. **The exit reading:** time to first frame, cold and warm, on the development PC and the Mac.

## GPU-resident EFB-to-texture copies (approved 2026-10-17)

Measured on Wind Waker: these copies cost 19.4 ms a field, all waiting for the GPU (flush and
readback) plus mango-sw's copy on the CPU. They are also why copies are 1x at scale > 1.

**On the GPU.** A copy records a compute pass (`copy_tex.wgsl`) in the same command stream as the
draws, with no flush and no wait. It reads the EFB, color or depth, at scale. It applies
mango-sw's box filter and vertical filter, then the copy format's quantization (US6937245B1's 13
formats, as mango-sw's `efb_copy` writes them), then the texture format's decode. It writes two
things:
- an RGBA8 texture at the render scale, which draws sample directly;
- the encoded texel bytes at 1x, in RAM's tiled layout, into a staging buffer.

Encode then decode is a fixed per-texel function, so the 1x texture equals what decoding
mango-sw's bytes would give. The gate checks it two ways: gpu_alone_with_deferred_frames, and a
new test that compares the staging bytes with mango-sw's RAM bytes for every copy in gxtest2 and
gxtest3. Byte-identical is required.

**When RAM is written.** Every copy's bytes reach RAM. The only question is when, and the rule
is: before anything can observe RAM there.
- A copy is **pending** from its record until its staging buffer lands. Its RAM range is marked in
  a **page bitmap** in mango-core's Bus: 4 KB pages, one byte each, 6144 entries, plus a count of
  pending pages.
- **Unforced landing.** At each field's end the renderer polls without waiting. Each copy whose
  `map_async` is done writes its bytes into RAM and clears its pages.
- **Forced landing.** Any access to a pending page first lands the copies covering it, waiting
  for the GPU if needed, then proceeds. That covers:
  - the CPU: `Bus::read8..read64` and `write8..write64`, dcbz and the locked-cache DMA. The fast
    path's own bound is `Bus::ram_fast`: all of RAM, or 0 while anything is pending. So while
    nothing is pending an access costs what it always did, and while something is, every access
    takes the out-of-line path, which checks the page and lands (measured: PROGRESS). The JIT (M6) must emit the same check in its RAM fast path; that goes in PROGRESS
    as an M6 requirement.
  - DMA engines: DI (disc to RAM), EXI (memory card both ways), the DSP's ARAM DMA (both ways),
    audio DMA, the CP's FIFO and display-list reads, and VI scan-out of RAM.
  - the renderer itself: a TLUT load from the range, or a draw that reads the range with a
    different format, size or mip count than the copy made.
  - save states (M4): all pending copies land before RAM is serialized.

  Writes are included. A CPU or DMA write to a pending page lands the copy first, then writes, so
  a late landing can never overwrite newer bytes. RAM therefore holds exactly what mango-sw's
  synchronous copy would have written, at every point anything can look. The emulation stays
  deterministic, because landing time changes only how long the host waits, never the contents.
- **mango-core stays GPU-free.** The `gx::Renderer` trait gains:
  - `fn pending(&self) -> &[(u32, u32)]`: the ranges after a copy, which Gx marks;
  - `fn land(&mut self, ram: &mut [u8], range: (u32, u32))`.

  Both default to nothing, so mango-sw is unchanged and its goldens stay byte-identical.

**The texture cache.**
- A pending copy is found by (destination, format, width, height) before any RAM hashing.
- Once it lands, its entry stays as a normal cache entry, at scale, keyed by the hash of the
  bytes it wrote.
- From then on the usual check applies: the RAM hash at bind time must still match. If the CPU
  has written there since, the entry gives way to a 1x decode of RAM, as today.

**ARAM.** A RAM-to-ARAM DMA from a pending range lands it first, so ARAM gets the right bytes.
An ARAM-to-RAM DMA into a pending range is a write, so it also lands it first.

**In the tee** (`writes_ram` false, mango-sw owns RAM): mango-sw's bytes are already in RAM when
mango-gpu records its copy. So the GPU entry is keyed by their hash, nothing is pending, and the
PSNR gate measures the GPU-resident path.

**Conditions (2026-10-17):**
- **Ordering.** Pending copies land in recording order, forced or not. A forced landing for a
  range lands every pending copy recorded up to the newest one that covers it, oldest first. So
  an older copy can never land over a newer one, even where their ranges overlap. Unit test: two
  overlapping copies, then a forced read of the overlap, must give the newer bytes.
- **Device loss with copies pending.** Their staging bytes may never come, and the EFB is gone.
  On loss, each pending copy is settled explicitly:
  - one whose bytes already arrived lands;
  - every other one is dropped, its range logged ("mango-gpu: device lost, copy to 80xxxxxx
    (n bytes) dropped") and its pages cleared, so nothing waits on it.

  RAM keeps what it held before the dropped copy, and mango-sw takes over. COMPAT records
  "device loss can drop in-flight copy bytes". Forced-loss test: a copy pending at the loss, then
  a forced read of its range. It must neither hang nor panic, and the drop must be logged.
- **The renderer's own reads** go through the same landing. A TLUT load, and the RAM hash at bind
  when no pending copy matches the key, first land whatever is pending in that range. The hash
  is taken in one function that lands first, so no caller can skip it.
- **The GPU-alone test** covers what the tee cannot: pending and forced landing. A homebrew
  scene (gxtest4, MIT) does three things:
  - copies, then reads the copy back on the CPU, checksums it and prints the sum;
  - copies, overwrites part of the destination on the CPU before the copy could land, then
    samples it;
  - copies twice, overlapping.

  Run with mango-gpu alone, its RAM must match mango-sw's byte for byte at the end of each field
  (and its picture must meet the gate).

**Cost while nothing is pending:** one branch per CPU RAM access. It is measured on the
interpreter before and after (hello and Wind Waker, fields a second, best of two). It must be
under 1% (the bar), measured in release on the interpreter, Wind Waker fields
1100-1200 and hello, best of two, under the lock. Otherwise the check moves to the slow path.

**The pipeline cache file** (start-up step 2; its conditions):
- It lives in the per-user cache directory, never beside discs or the executable.
- It is named by its key: the wgpu version, the adapter and driver, the uber.wgsl hash.
- A corrupt or mismatched file is ignored and rewritten, never fatal.
- At most four keys are kept; the oldest go first.
- A test runs with a garbage file in place: same frames, and the file is rewritten.

## Order of work

1. wgpu and pollster recorded in CLEAN-ROOM. `device.rs` and `available()`. The adapter-listing
   CI job on Windows (one dispatch of `ci.yml`).
2. EFB targets, the vertex path from `xform`, the ubershader with TEV (no textures), XFB copies,
   frames and readback. Then `--psnr-against-sw` on hello.
3. Textures, the cache, shader-side sampling: gxtest.
4. Indirect, fog, the programmable blend path, EFB-to-texture copies: gxtest2, then WW and Melee.
5. Scale 2x/3x, then the review frames.
6. The fallback and device-lost paths, tested by forcing them (done, 66fd1a2).
7. Measure before speed work (done, 130d429): `mango-test/perf/gpucost.rs` (Wind Waker, fields 1100-1200).
   mango-gpu's cost is all on the CPU side. Two exact fixes took it from 67 to 38 ms a field:
   snapshot runs, and copy readback limited to the lines reached.
8. GPU-resident EFB-to-texture copies (the proposal above, once approved).
9. Start-up: pipelines on a worker thread with the programmable path as the stand-in, and the
   Vulkan pipeline cache on disk (done; cold and warm readings taken on the development PC).
10. The draw setup's CPU cost.

Specialised pipelines (`spec.rs`) move to M9's speed work, on one condition
(2026-10-17): if the Mac's reading shows GPU time dominating, they come back into M3.

Each step lands green with its tests. The PSNR numbers go to PROGRESS as they are measured.

## M3's exit (2026-10-17)

- Every pinned checkpoint meets the PSNR thresholds against mango-sw at 1x, on the development PC and on the
  Mac (homebrew ≥ 40 dB whole frame and ≥ 30 dB worst 32x32 tile; titles ≥ 35 / 25).
- An upscaled 2x/3x frame reviewed (done: Wind Waker and Melee sheets approved at 03784ad).
- The fallback and device-lost paths, forced in the gate (done).
- GPU-resident EFB-to-texture copies, which also remove COMPAT's upscale limit.
- The ubershader's GPU time on the Mac's Apple GPU, Wind Waker fields 1100-1200, when the Mac is
  back. If GPU time dominates there, specialised pipelines are M3 work after all.
- Start-up explained and handled: time to first frame, cold and warm, on the development PC and the Mac, with
  no pipeline compile stalling play (step 9; the development PC done, the Mac owed).
- The float paths that move with the shader's text found, and moved to fixed point where cheap
  (2026-10-17), with a report either way (done: fused products and division;
  exact f32 instead of fixed point).
- The texture hash memo made safe against CPU writes: per-page write stamps in Bus, under the 1%
  bar, with a homebrew cell that fails without them (done: per-page write marks, gxtest5).

## Open questions

1. The PSNR thresholds above: set them, or say what you would rather use.
2. The `gx::Renderer::frame` trait method: fine as a mango-core change, or should frames stay
   outside the trait?
3. One `workflow_dispatch` of `ci.yml` on the Windows runner for the adapter probe: OK to
   dispatch it when ready? (It is not `release.yml`, but it uses the shared Windows runners.)
