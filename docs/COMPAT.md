# Compatibility

Every test program and title, with its result. Hashed goldens come from mango-sw at 1x and are
pinned only after a contact sheet is reviewed.

## Our own test programs (`tests/roms`, MIT)

| Program | Boots from | Result | Gate |
|---|---|---|---|
| hello | hello.iso (HLE boot + our apploader), hello.dol | Reaches its main loop; the heartbeat counts one per field; the same picture both ways | `mango-test/tests/boot.rs` (M0) |

| cputest | cputest.iso, cputest.dol | PASS: integer (libgcc 64-bit division, carries, strings, reservations, XER), FP (rounding modes, fused multiply-add, FPSCR, NaN priority, conversions, fres), paired singles and GQR quantization (clamping), exceptions (sc, trap, FP enabled, alignment, decrementer through its own handlers), the MMU (its own hashed page table, R/C, DSI on a miss and on PP = 11) | `mango-test/tests/cputest.rs` (M1) |

| gxtest | gxtest.iso, gxtest.dol | PASS: drives the GP from YAGCD's registers (the FIFO through the gather pipe, CP/XF/BP state) and draws six cells: a Gouraud triangle, an RGB565 checker modulated by vertex color, three quads through the z test, alpha blending over ink, the alpha compare over a C8 texture through a TLUT, a CMPR texture and a konst color, then lines and points; one display copy to the XFB | `mango-test/tests/gxtest.rs` (M2): one pixel per feature, and the golden `bcb3f13e590fba3f` after 30 fields (approved 2026-10-16) |
| gxtest2 | gxtest2.iso, gxtest2.dol | PASS: a lit dome (register material and ambient, one clamped diffuse light), RGBA8 and I4 textures, IA8 blended over RGB5A3, an EFB-to-RGB565-texture copy with the 2:1 box filter drawn back with linear filtering, linear fog over six depths, a checker warped by an indirect IA8 map | `mango-test/tests/gxtest2.rs` (M2): hand-derived pixels, and the golden `dc9b75207061b34c` after 30 fields (approved 2026-10-17) |
| gxtest3 | gxtest3.iso, gxtest3.dol | PASS: logic ops (XOR, OR, AND, NOT d; clear, copy, no-op), a source-alpha blend into RGBA6 and RGB565 (quantized after it), constant alpha (PE_CMODE1) under a source-alpha blend shown through a destination-alpha blend, early z writing z under a failing alpha compare, the subtract blend | `mango-test/tests/gxtest3.rs` (M3): hand-derived pixels, and the golden `f600839b196f2b92` after 30 fields (approved 2026-10-17); in the GPU gate |
| gxtest4 | gxtest4.iso, gxtest4.dol | PASS: EFB-to-texture copies the CPU sees: one read straight back (its checksum printed), one overwritten in part by the CPU before it is drawn, two RGBA8 copies that overlap (the newer wins) | `mango-test/tests/gxtest4.rs` (M3): hand-checked pixels, and the golden `2e1c2c9ffa57961e` after 30 fields (approved 2026-10-17); in the GPU gate, and with mango-gpu alone its text and RAM must be mango-sw's |
| gxtest6 | gxtest6.iso, gxtest6.dol | PASS: fog modes 4-7 over depth 0-1, and a perspective floor whose trilinear LOD runs through all seven levels | `mango-test/tests/gxtest6.rs` (M3): hand-checked pixels, and the golden `7168ef7f0fab8b0d` after 30 fields (approved 2026-10-18); in the GPU gate; for the operations mango-gpu still approximates |
| audiotest | audiotest.iso, audiotest.dol | PASS: AISCNT counts at 48 kHz against the time base at AICR 00h/40h/02h/42h; a 500 Hz tone by audio DMA at 32 kHz (31 blocks a second) then 750 Hz at 48 kHz (46) | `mango-test/tests/audio.rs` (M5): the tones checked by measurement, and the 48 kHz PCM golden `e73553332b3c5429` over 200 fields, listened to and approved 2026-10-18 at b0b30c1 |
| icache | icache.iso, icache.dol | PASS on interp, fast and jit, and under JIT_CHECK: (1) a loop overwriting its own line keeps the old instruction, (2) icbi refetches it, (3) a line never fetched runs new code, (4) icbi invalidates the whole set, (5) ARAM DMA over a cached line leaves the old code, (6) ICFI invalidates everything, (7) eviction by 16 lines of the set refetches, (8) ICE off fetches from memory, (9) a locked cache serves hits and fills nothing, (10) a cache-inhibited IBAT fetches from memory | `mango-test/tests/icache.rs` (M6); the engines lockstep (`tests/engines.rs`) |
| gxtest5 | gxtest5.iso, gxtest5.dol | PASS: a texture the CPU rewrites between two draws with no EFB copy between (red, then green) | `mango-test/tests/gxtest5.rs` (M3): hand-checked pixels, and the golden `75ae8d44c67cf3bf` after 30 fields (approved 2026-10-18); in the GPU gate, and with mango-gpu alone the second quad must be green and the frame mango-sw's (`tests/gpu.rs`) |

The hello picture (paper, seven visible bars, since bar 1 is paper on paper; an ink rule; a seed-red
square walking across) is pinned: `084b6ac0f305d218` after 30 fields (`tests/boot.rs`, approved
from the M2 contact sheet 2026-10-16). Its FNV-1a 64 app golden comes with M7.

## The FPU against TestFloat 3e (`mango-test/tests/testfloat.rs`)

4,856,992 cases, 0 mismatches (2026-10-16), in all four FPSCR rounding modes, tininess before
rounding: f64/f32 add, sub, mul, div and mulAdd (fadd(s), fsub(s), fmul(s), fdiv(s), fmadd(s);
mulAdd sampled every 15th case), f64_to_f32 (frsp), f64_to_i32 (fctiw; fctiwz in minMag),
f64_eq and f64_lt_quiet (fcmpu).

Exclusions, each a place where the Gekko differs from IEEE/TestFloat by its manuals:
- **NaN results are compared as "a NaN"**, not bit for bit: TestFloat's default NaN is x86's;
  the PowerPC propagates frA, then frB, then frC, quieted (PEM 3.3.1.7), and generates
  7FF80000_00000000 (PEM 3.3.1.7, Figure 3-17). Those rules are in `cpu/fpu_tests.rs`.
- **Invalid integer conversions are compared on their flags only**: the PowerPC's saturated
  values (7FFFFFFFh / 80000000h, NaN to 80000000h) are PEM table 3-12's, not TestFloat's.
- **fres, frsqrte, ps_res, ps_rsqrte** are estimates (Gekko manual 12: within 1/4096) and not in
  TestFloat; `cpu/fpu_tests.rs` checks the bound and the special cases.
- **Non-IEEE mode** (FPSCR[NI], Gekko manual tables 2-21/2-22) and **paired singles / psq_***
  (Gekko manual 2.2, 2.3.4.3.12, chapter 12) are Gekko-only; `cpu/fpu_tests.rs`.
- **Single-precision operations take single operands**: TestFloat's f32 cases are run with the
  operands loaded as singles, as a program would; the PEM leaves double-range operands to the
  single instructions undefined.
- **sqrt** is not tested: the Gekko has no fsqrt or fsqrts (Gekko manual 2.3.1.2); they raise an illegal-instruction program exception.

## Exit titles (`MANGO_ROMS`)

Known limit (2026-10-19): **titles that stream music from the drive play it silent.** DVD audio
streaming (DI E1h-E4h) is modelled up to the format, which is in no source of ours, so a disc's
stream ends as it starts (logged; CLEAN-ROOM "DVD audio streaming"). None of the exit titles
streams: F-Zero GX's only E1h (field 199) queues nothing (E1010000h, position 0, length 0), and the
others' music is CPU- or DSP-decoded (.afc, .hps, .dsp, .adx/.ahx in their file tables).

Known limit (2026-10-29): **the instruction cache is modelled without speculative fetch** (M6-ICACHE
step 2). The model leaves out speculative fetch down a predicted path, which can fill or evict lines
that never execute on the hardware, and the six-entry instruction queue that `isync` discards. A
title that depended on either would differ from the hardware, not between our engines.

**Save states from earlier builds don't load** after state version 10 (2026-10-29, the
instruction cache). They are refused with the machine left as it was.

Known limit (2026-10-19): the IPL mask ROM holds only our substitute ANSI font (CLEAN-ROOM "The
substitute IPL font"). Its SJIS font reads as zeros, so a Japanese disc that draws the system
font from the ROM gets none (to do when a title needs it, from X.Org's public-domain k14).

| Title | ID | Status |
|---|---|---|
| Super Smash Bros. Melee (v1.00) | GALE01 | **Plays into a match** (M4, pinned 2026-10-18): the scripted run through 1-P Mode, Regular Match, Classic and Kirby (picked with the stick) reaches Great Bay against Link, the clock running; field 3900, 0f2d06e38e201096 (`melee_reaches_a_match`, MANGO_ROMS; the interpreter and run_fast agree byte for byte there). **Memory card (M4, 2026-10-19):** Melee unlocks, formats a blank card in slot A, creates its game data, and after a restart (the card and the console's SRAM kept) mounts it with its save, whether the card is in from the start or put in later (`melee_card_save_survives_a_restart`). Known limits: **all cards share one ID** (zero), so a game that tells cards apart by their Flash ID won't; and the unlock challenge's bit 31 is never sent to the card and is taken as 0, so a mount whose challenge has it set would read the card as another (not seen yet). Without a card it plays as before. M2 in progress: renders through mango-sw. It shows the no-memory-card prompt and "Continue without saving?". Port 1's A (`--press 400:A --press 700:A`) answers it. With the ARAM probe answered as a 16 MB part (CLEAN-ROOM), it plays its opening movie and, after Start at field 1300, renders its title screen, audio silent. Pinned at field 1900, 0a1e3736f7c51258 (`--press 400:A --press 700:A --press 1300:START`; `mango-test/tests/titles.rs`, MANGO_ROMS): a regression anchor, not a correctness claim. To verify at M8: the letters' environment map and the emblem's translucency. **Audio (M5, AX HLE):** fields 0-2400 with `--press 400:A --press 700:A --press 1300:START` and no card (the prompts' sounds, the opening movie's music, the title screen) listened to and approved 2026-10-18 at b0b30c1; PCM golden `dcf5c4bb9daebc10` in `titles.rs` (local). The title mix runs hot around 36 s (29 clipped samples): the game's own mix volumes (its centre pan sits at about 5A82h, -3 dB from 8000h = 1.0), not our scaling. **Card unlock (M5, the DSP side):** with a blank card in slot A (`mango-test --card`) the task manager switches from AX to the unlock task at field 85 and back the same field; Melee then reports the blank card as corrupted and offers to format it (field 600), as a console does with a blank card |
| The Legend of Zelda: The Wind Waker | GZLE01 | M2: reaches and renders its title screen (logo, island, PRESS START) through mango-sw by field 1200. M5 (2026-10-19): its Zelda microcode's HLE plays the title music from about field 600 (fields 0-2400 with no input, listened to and **approved 2026-10-19**: pcm golden 72689d50c200dac8 with the frame ca6efb6e2f1cf36a at field 2400, `wind_waker_title_sound` in `titles.rs`, local; effect sends not mixed). Pinned at field 1200, 2a97ac2d4269dd82 (`mango-test/tests/titles.rs`, MANGO_ROMS): a regression anchor, not a correctness claim. To verify at M8: the sea (one flat blue) and the sky (no gradient). Probed (field 1200): both are untextured quads as the game sets them up (sky 51/79/FF, sea 08/61/E3, one TEV stage, no texgens). The only textured layer over them is a full-screen composite of two 320x240 EFB copies (IA8 and RGBA8, 3 stages) behind an alpha > 0 test, which fails over the sea because the copied alpha is 0 there. Check the copies' alpha source and the EFB alpha the sea leaves |
| Metroid Prime (v1.00) | GM8E01 | M5 probe (2026-10-18): boots and runs 1200 fields, but never boots a DSP task or starts the audio DMA in that time (parked for M8) and again at 1800 (2026-10-19): it never reaches its audio set-up. Stuck: it sets CP control bits 02h and 20h (the write at 803767FCh) and waits for the CP interrupt, which our CP never raised (status bit 10h never set), so no frame is shown (green). Not audio: GX's **Audio (M5, 2026-10-19):** with the CP breakpoint it reaches its title screen and plays through Melee's AX microcode, driven by a newer library with studio submixes (06h/09h/01h/0Dh, CLEAN-ROOM "AX"); fields 0-2400 with no input listened to and **approved 2026-10-19** (batch 3): pcm golden 6b8e5ab967de6121 with frame 72468cc5d5de5f6c (`metroid_prime_opening_sound`, local) |
| Pikmin | GPIE01 | Boots since b637dc3 (its apploader stores through an r13 it never sets: CLEAN-ROOM). M5 probe (2026-10-18): sets AICR 46h and one audio DMA block, then in 1500 fields never boots a DSP task or sends a mail: stuck before its audio starts. Fixed by the reset greeting 8071FEEDh; with its microcode's HLE (2026-10-19, CLEAN-ROOM "Pikmin") its audio plays: by field 2400 its attract play in the field (frame a1f6dd5614b55af7, pcm 1772837fce47f3f9 over fields 0-2400 with no input, **approved 2026-10-19** and pinned: `pikmin_attract_sound`; 2-bit ADPCM our reading) |
| Luigi's Mansion | GLME01 | Boots since b637dc3 (the same apploader as Pikmin). M5 probe (2026-10-18): like Pikmin, AICR 46h and one audio DMA block, then no DSP task or mail in 1500 fields. Its audio library is Pikmin's relocated; on the same HLE (2026-10-19) its audio plays: by field 2400 the opening's forest scene (frame af1f8c9786f9e9c0, pcm 218a4097603a8b37 over fields 0-2400 with no input, **approved 2026-10-19** and pinned: `luigis_mansion_opening_sound`) |
| F-Zero GX | GFZE01 | M5 probe (2026-10-18): boots and runs 1200 fields, but never boots a DSP task or starts the audio DMA in that time (parked for M8) and again at 1800 (2026-10-19): it never reaches its audio set-up. It reads the IPL ROM's font area over EXI (from 8000CEBCh) and gets no Yay0 font, then takes a DSI at 8000D324h with DAR near 0; its DSI handler returns at once (SRR0 unchanged), so the PCs repeat that cycle forever (observed; reworded 2026-10-21, CLEAN-ROOM Exposures). Not audio: wants the clean-room substitute font |

## mango-gpu against mango-sw (M3's gate, `mango-test/tests/gpu.rs`)

**Backends (2026-10-18):** Vulkan, DX12, Metal, and GL only as GLES 3.1 or later
(mango-gpu's copies are compute shaders and its ubershader reads a storage buffer). A GLES
3.0-only device draws with mango-sw and says why in the status line (to do before M7, with a
GL-backend test).

At 1x, at every pinned checkpoint, by PSNR over RGB (thresholds set
2026-10-17): our programs at least **40 dB** over the whole frame and **30 dB** in the worst
32x32 tile, the titles **35 dB** and **25 dB**. Per checkpoint, per machine. A miss is
investigated, never answered by lowering a threshold. Upscaled frames (2-4x) have no gate: they
go on a contact sheet beside mango-sw's 1x frame. The test needs MANGO_GPU=1 (the titles also
MANGO_ROMS); `mango-test --psnr-against-sw` measures one run.

| Checkpoint | Development PC, RTX 5060 Ti, Vulkan (616.92) | Mac, Apple A18 Pro, Metal (macOS 26.7.2; at 99d14be) |
|---|---|---|
| hello, 30 fields | identical | identical |
| gxtest, 30 fields | identical (94.35 dB before the exact arithmetic below) | identical (87.48 / 68.86 dB at 31d29a8, before the fast-math barriers) |
| gxtest2, 30 fields | identical | identical |
| gxtest3, 30 fields | identical | identical |
| Wind Waker title, 1200 fields | identical (82.78 / 67.69 dB before the exact arithmetic, 88.48 with the shader text before that; 49.67 / 43.25 before the programmable path) | 60.91 / 41.14 dB at 31d29a8 (not re-run since the barriers) |
| Melee title, 1900 fields | identical (79.76 / 68.38 dB before the exact arithmetic; 88.53 / 70.45 with the earlier shader text) | 80.03 / 68.69 dB at 31d29a8 |
| gxtest4, 30 fields | in the tee gate (golden 2e1c2c9ffa57961e); mango-gpu alone identical (78.79 dB before the exact arithmetic), RAM and text byte-identical | identical |
| gxtest6, 30 fields | in the tee gate (golden 7168ef7f0fab8b0d); identical (fog exp2, LOD log2/sqrt) | identical (81.61 / 63.46 dB at 31d29a8) |
| gxtest5, 30 fields | in the tee gate (golden 75ae8d44c67cf3bf); mango-gpu alone identical (before Bus told it which pages were written, its second quad was red) | identical |

**Exact on the development PC since the exact arithmetic (2026-10-18).** The numbers used to move with the
shader's text: adding the scaled-copy sampler moved Melee from 88.53 to 79.76 dB though that code
never runs there. Two things made the GPU differ from mango-sw's f32 arithmetic.
- **The driver fusing products into adds** (FMAs), which it does or not depending on the text
  around them. This was the text-sensitive part. With every product rounded on its own (uber.wgsl
  `rnd`), both shader texts gave the same frame, and Wind Waker differed in 5 pixels, not 79.
- **Division**, which a GPU does not round correctly. With `dv` (one residual step), the last 5
  pixels went.
Every checkpoint above is now identical to mango-sw on the development PC, and there the gate asserts it
(byte-identical frames, every checkpoint; the adapter and driver are printed). The PSNR
thresholds stay the gate on other machines (the Mac's Metal, phones). Still the GPU's own
approximations, where a driver could move a pixel; gxtest6 exercises all of them:
- `log2` and `sqrt` in the LOD (the trilinear fraction, the level chosen). The LOD is log2 of
  the larger axis's footprint: the longer of the texel steps one pixel across and one pixel
  down, as mango-sw computes it, so a foreshortened floor reaches the next level early;
- `exp2` in fog modes 4-7.

How it gets there (docs/M3-DESIGN.md): mango-gpu shares mango-sw's geometry (geom), and the GPU
rasterizer only proposes pixels. Each triangle is drawn as its bounding box, and the shader
decides coverage with mango-sw's edge functions and top-left rule. It evaluates mango-sw's plane
equations at the pixel centre and runs the TEV in integer arithmetic, with mango-sw's sampling
on textures that mango-sw's code decoded. The remaining differences are float evaluation order
on the GPU (fused multiply-adds) and the fixed-function blend's rounding.

The pixel engine's corners that wgpu's blending cannot express take the programmable path: logic
ops other than clear, copy and no-op; RGBA6/RGB565 quantization after a blend; a blend by source
alpha while PE_CMODE1's constant alpha is on. The shader reads a snapshot of the destination,
taken before each triangle so overlapping triangles see each other as in mango-sw, and runs
mango-sw's blend, masks and quantization. Early z that writes z under an alpha compare that can
fail takes a depth pass (no alpha compare) and then a color pass that tests z for equality.
gxtest3 covers all of them.
EFB-to-texture copies are GPU-resident (M3-DESIGN, approved). copy_tex.wgsl computes each copy's
1x texels and its texture at the render scale in the command stream, without waiting. Draws
sample the texture at once. The texels reach RAM through mango-sw's own TexCopy::store, at the
field's end or before anything else can see that RAM: the CPU, a DMA, the command processor, or
the renderer's own reads, all through mango-core's pending-page map.
- They are byte-identical to mango-sw's copy of the same EFB, for every copy gxtest2 makes and for
  all 806 that Wind Waker makes by field 1200. Each copy's texture at 1x also equals mango-sw's
  decode of those bytes.
- gxtest4 has the CPU read a copy back, overwrite one before drawing with it, and make two that
  overlap. Its text and RAM match mango-sw's byte for byte.
- mango-gpu memoises texture hashes within a flush. Bus tells it which RAM pages the CPU or a
  DMA wrote before the GP next runs, and it drops the hashes over them (gxtest5).
- **A device lost with copies in flight can drop their bytes.** The drop is logged, and RAM keeps
  what it held before them.
- **XFB copies write RAM too (2026-10-18).** Besides its picture for the pool, each XFB copy
  stages its YCbYCr words at 1x on the GPU, exactly as mango-sw writes them (from the EFB
  averaged to 1x, as texture copies read it), and they land in RAM like a texture copy. So the
  CPU, the VI's RAM scan-out and a save state all see mango-sw's bytes. With mango-gpu alone,
  every byte of RAM is mango-sw's after 30 fields of each program (`gpu_alone_leaves_mango_sws_ram`),
  and save states cross renderers either way with identical frames.
- **On an adapter that is not exact, copies can carry the GPU's own pixels into RAM**
  (2026-10-18, from the Mac's first readings: gxtest's RAM differed at 0001d3cdh,
  inside its XFB). "RAM equals mango-sw's" holds only where the frames are byte-identical (the development PC).
  Elsewhere an EFB copy's bytes in RAM, texture or XFB, may differ slightly from mango-sw's, as
  its picture does within the PSNR gate, and a game that reads a copy back with the CPU can see
  those bytes. The test therefore asserts byte equality on the exact adapter, and on every other
  adapter that each differing byte lies inside a copy's destination (`CopyLog`), printing the
  count: a difference anywhere else means the emulation itself diverged (the CPU acted on a
  copy), which fails. No count bound: the copies' pixels are already bounded by the frame gate,
  and a count would only restate it less precisely. Taking CPU-read copies from mango-sw instead
  would mean running mango-sw's whole rasterizer beside the GPU (an EFB copy needs every draw
  before it), which is the cost the GPU exists to avoid, so it is not done.

Render scale 2x-4x (upscale contact sheets for Wind Waker and Melee approved
2026-10-17, at 0f25c84). EFB-to-texture copies are made at the render scale (GPU-resident
copies), so copy-sourced effects such as Wind Waker's composite are as sharp as the rest; the 3x
sheet against the old 1x copies was approved on 2026-10-17. Texture-sourced detail (glyphs, art)
stays at the texture's own resolution, as it should.

**The fallback** (`tests/gpu.rs`, forced): with no hardware adapter the frontend draws with
mango-sw. A lost device, or a GPU error, hands the rest of the session to mango-sw, carrying over
the BP side state. The EFB's contents at that moment are lost, so a program that never redraws
(gxtest) keeps a blank picture. One that redraws every field is exact again a field later: hello
lost at field 15 and Wind Waker lost at 1100 both reach their goldens.

## Our choices to check against titles (mango-sw)

Each is listed in CLEAN-ROOM with its reasoning; a title that disagrees overturns it.
- Blend factor order (Direct3D's), BLENDOP = destination minus source.
- REJECT_EN 1 culls negative screen area (y down), 2 positive.
- Texel layouts beyond YAGCD: RGBA8's AR/GB halves; IA4/IA8 alpha first; 4-bit high nibble
  first; TLUT offsets in 512-byte units.
- The TEV's c + (c >> 7) weight and rounded lerp; disabled textures read white.
- The copy filter's 6-bit coefficient fields; the stride register in 32-byte units.
- Lighting's attenuation form; the normal matrix row = the position matrix row.
- Fog's s11e8 reading; range-adjustment samples 32 pixels apart, interpolated, from the quad's
  centre. To do: bump alpha, z textures, TMEM preloads, AA, interlaced copies.

## Per-game hacks

None.
