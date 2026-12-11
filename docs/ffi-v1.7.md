# mango-ffi: CORE-ABI mapping and v1.7

**Status: DRAFT, revised 2026-10-21 after both apps' reviews (Android 2026-10-20, iOS 2026-10-21,
and the decisions on them); implemented in `mango-ffi` as drafted (2026-12-11).** The freeze
waits on the two device tests below: rule (j)'s suspend on a real iPhone, and the Android
device probe. Any change after it freezes is a new CORE-ABI revision.

Mango (GameCube, No. 6, `fb_mango_`) on fruit-basket-ios `docs/CORE-ABI.md` (v1.6). Part 1 is what
the existing calls (v1.0, v1.1 and the v1.3 pieces a disc machine needs) mean on the GameCube.
Part 2 is v1.7: the additive calls for what no earlier revision covers. Mango is the first core
whose picture comes from a **GPU renderer** with a CPU fallback and a **render scale**, the first
with **analog triggers** and a second stick used as itself, and the first allowed a **JIT on
mobile** (Android only, decided 2026-10-16). What the phone probe taught (backend
choice, a silent fallback, a cold shader compile, the cache) shaped part 2.

## 1. Mapping onto v1.0, v1.1 and v1.3

`abi_minor()` returns **7**. Mango implements all of v1.0 and v1.1, **none of v1.2** (one screen,
no touch, no lid), **none of v1.4** (a game is one image), **none of v1.5** (no C-button bits,
paks or expansion), **none of v1.6** (no memory stick), these v1.3 pieces:
- the `FbFile` type, `create_disc`, `set_disc` and `disc_id`, with **v1.3's disc rules** (the
  callbacks stay valid until `destroy` or a `set_disc` that replaces the disc returns: a 1.4 GB
  image is streamed, never loaded whole);
- `FB_DISPLAY_ASPECT_4_3`, `set_pad`, `set_axes`, `pad_analog`, `rumble`, and `card_*`;

and all of v1.7 (part 2).

| Call | Mango |
|---|---|
| `create` | a **DOL** in memory (homebrew), booted by HLE with the drive empty. `bios` is ignored: no IPL ever; pass NULL/0. Anything else is `FB_ERR_ROM`. Discs use `create_disc` |
| `create_disc` | `files[0]` is a **GCM/ISO** or a **CISO**, told by content, never by name; `count` above 1 ignores the rest. Zip and `.rvz` are not read (unzipping is the app's job; `.rvz` is deferred). NULL and `FB_ERR_ROM` for anything without a GameCube disc header or apploader; NULL and **`FB_ERR_IO`** (7, v1.8's code, adopted here; each app's header takes it from whichever core it pins first) for an image that is truncated or cannot be read (a `read` callback's error, or a file shorter than its header says). The disc's apploader boots it (HLE). A read error during play is a disc error to the game, never a crash (v1.3) |
| `set_disc` | the second disc of a two-disc game: v1.3's swap (the lid held open 60 fields, then closed on the new disc). `count` 0 opens the lid. A disc of another game or region is `FB_ERR_ROM` and changes nothing |
| `disc_id` | the header's six-byte game code, the disc number and the version, **lower case**, ASCII `[a-z0-9-]`, at most 16 bytes: `gzle01-0-00`. "" for a DOL. Apps keep states per `disc_id` (v1.3) |
| `FbInfo` | **640 × 480** (PAL 640 × 576), the field rate as `fps_num`/`fps_den` from the VI's timing (NTSC ≈ 59.94, PAL 50; the exact pairs are pinned at implementation), 48000 Hz, **4 ports** |
| `FbDisplay` | base 640 × 480 (PAL 640 × 576), max **640·4 × 576·4**, `tv_par` 1/1, flags `FB_DISPLAY_VARIABLE_SIZE \| FB_DISPLAY_ASPECT_4_3`: every frame fills 4:3 at any size or scale |
| `frame_size` | the VI's picture as the game programs it (up to 640 × 576 at 1x), **times the render scale** in effect (part 2, item 1) |
| `framebuffer` | RGBA8888 of `frame_size`, A = 255. On a GPU renderer it is the **previous** field's picture (one field of latency, the async readback); on mango-sw the field just run. Valid until the next call that runs or loads; **the pointer may change only when the render scale changes** (v1.7 rule (a), a named exception to v1.1). **Before the first readback after `state_load`, `reset` or `set_renderer`** it is never the stale picture: after `state_load`, the state's own pending XFB picture (rule (i) keeps it), resampled to the scale in effect; after `reset`, black; after `set_renderer`, the picture the machine was showing, carried across. It is read from CPU memory only (rule (j)) |
| input mask | ports 0-3, **by position** (Nintendo's layout): B (south, bit 1) = **A**; Y (west, 11) = **B**; A (east, 0) = **X**; X (north, 10) = **Y**; Start (3); the D-pad (4-7); **R (bit 8) = Z**; **L2 (bit 12) = L's click**; **R2 (bit 13) = R's click**. Select, L (bit 9) and bits 14-20 are ignored. The bits are the ones the apps already use for these controls (bumpers 9/8 for every fruit, triggers 12/13 as for the PS1), so the right bumper is Z and the triggers are L and R, as on the pad. Rule (d) has the table |
| `set_axes` | **six axes**: LX, LY = the **main stick**; RX, RY = the **C-stick**; then **L, R = the analog triggers** (part 2, item 2). Sticks: -32768..32767, Y positive down, mapped to the pad's 0..255 with 128 at rest; no dead zone (the app's). `count` below 6: the missing axes are at rest (sticks centred, triggers released) |
| `set_pad` | `FB_PAD_NONE` unplugs; any other kind plugs in a standard controller. Default: port 0 in, 1-3 out |
| `pad_analog` | true for a plugged-in controller |
| `rumble` | `out[0]` (small) 255 while that port's motor runs (the game's rumble command), else 0; `out[1]` always 0 |
| `card_*` | slot 0 = **memory card A**, slot 1 = **B**: a Memory Card 2043 image, exactly **16 MiB** (16777216) each (another length: `FB_ERR_ARG`, rule (h)). Slot 0 is **not** `sram_*` (Starfruit's precedent, not Fig's). Default: A in (formatted blank, 0xFF, as a new card), B out. **One card per region** is the apps' rule: they key it on `fb_mango_region` (part 2, item 6), as consoles and the desktop do (`<region>-A.raw`) |
| `sram_*` | the **console's SRAM**: exactly 64 bytes (language, sound mode, the clock's bias, the slots' flash IDs). **One per console, not per game**: the apps keep a single Mango SRAM file (the desktop's `sram.bin`) and restore it before every first frame. `sram_write` takes exactly 64 bytes (another length: `FB_ERR_ARG`) before the first frame (64 bytes after it: `FB_ERR_SAVE`; rule (h)); `sram_dirty` after a game changes a setting or formats a card |
| `audio_read` | 48 kHz stereo: the DSP's output and the DVD audio stream, mixed and resampled, paced by emulated time |
| `state_*` | Mango's own format (`MNGOCORE`, its version, the disc's identity, the machine, the renderer's part). About 45 MB uncompressed at 1x (24 MB RAM, 16 MB ARAM, the rest); **the apps compress it** (each app's own StateStore). The scale and states: rule (i). **No disc, no cards, no SRAM**: a load keeps the live ones and never rolls a save back. Another identity or version, or garbage, is `FB_ERR_STATE` and changes nothing. A state loads into **either renderer** (saved on the GPU, loaded on mango-sw, and back). Across renderers, a save right after a load gives back the machine byte for byte; the renderer's part keeps the EFB and drops the XFB pictures mango-sw has no use for. **New for `state_save`:** on a GPU renderer the EFB lives on the GPU, so a save needs it read back. After `fb_mango_suspend` (rule (j)) the save uses the copy suspend took and makes **no GPU call**; without it, the save reads the GPU itself. If that read fails, `state_save` returns `FB_ERR_STATE` and writes nothing (the desktop's "Couldn't save state"), and **it is never a device loss** |
| `reset` | a power-on with the same disc; the cards, the SRAM, the renderer choice, the scale, the JIT setting and the host inputs stay |

## 2. v1.7

### Additions

```c
// ---- 1. The renderer and its scale --------------------------------------------------------

typedef enum FbMangoRenderer {
    FB_MANGO_RENDERER_AUTO     = 0,  // asked only: the GPU in Mango's order, else software
    FB_MANGO_RENDERER_SOFTWARE = 1,  // mango-sw: the CPU reference, 1x, exact
    FB_MANGO_RENDERER_VULKAN   = 2,
    FB_MANGO_RENDERER_METAL    = 3,
    FB_MANGO_RENDERER_GL       = 4,  // GLES 3.1+ (compute shaders)
} FbMangoRenderer;

// What draws. Applies at the next run_frame, the machine carried over exactly (the desktop's
// renderer switch). Default AUTO. Unknown values: FB_ERR_ARG, nothing changes. NULL core:
// FB_ERR_ARG. A GPU kind this build or device lacks is not an error here: it shows in status
// (rule (b)).
FbStatus fb_mango_set_renderer(FbCore* core, uint32_t renderer);

// The render scale: 1-4 asked. Applies at the next run_frame; the scale in effect is
// min(asked, the device's max_scale), and 1 on mango-sw (the asked value is kept for when a GPU
// draws again). frame_size and the framebuffer pointer change with it (rule (a)). 0 or above 4:
// FB_ERR_ARG. Default 1.
FbStatus fb_mango_set_render_scale(FbCore* core, uint32_t scale);

typedef struct FbMangoRendererStatus {
    uint32_t asked;       // FbMangoRenderer as set
    uint32_t active;      // FbMangoRenderer drawing now: SOFTWARE after a fallback; AUTO never
    uint32_t fell_back;   // 1 whenever mango-sw draws but SOFTWARE was not asked (AUTO with no
                          // hardware adapter included); the note says why
    uint32_t scale;       // the render scale in effect
    uint32_t asked_scale; // as set
    uint32_t max_scale;   // the largest this device allows (texture size): 1-4; 1 on mango-sw
} FbMangoRendererStatus;  // 24 bytes

// As of the last run_frame (before the first: as of create, active SOFTWARE until a GPU opens).
// NULL core or out: FB_ERR_ARG.
FbStatus fb_mango_renderer_status(const FbCore* core, FbMangoRendererStatus* out);

// One line for Settings and bug reports: the adapter in use ("Vulkan IntegratedGpu \"PowerVR
// D-Series DXT-48-1536\" ..."), or after a fallback, why ("GPU backend not available: ...",
// "a GPU error: Validation Error ..."). snprintf style, as Durian's game_id.
size_t   fb_mango_renderer_note(const FbCore* core, char* out, size_t cap);

// Where the driver's pipeline cache lives (rule (c)): a directory the app owns. NULL or "" = no
// cache (the default). Applies when a GPU next opens. A directory that does not exist:
// FB_ERR_ARG, nothing changes.
FbStatus fb_mango_set_cache_dir(FbCore* core, const char* dir_utf8);

// Before the app leaves the foreground (iOS: .inactive, before .background; Android: onPause),
// rule (j): finish the GPU's work and copy to CPU memory everything state_save and framebuffer
// need (the EFB at 1x, the pending XFB pictures, the last frame). Until the next run_frame no
// call touches the GPU, so it is safe in the background. Idempotent; on mango-sw it does
// nothing. FB_OK; FB_ERR_STATE if the GPU could not be read (then state_save would fail too;
// never a device loss); NULL core: FB_ERR_ARG. The next run_frame resumes on the GPU.
FbStatus fb_mango_suspend(FbCore* core);

// ---- 2. Analog triggers (no new call) -------------------------------------------------------
// set_axes' axes 4 and 5 are L and R: 0 released .. 32767 fully down (negative counts as 0).
// Rule (d) says how they combine with mask bits 12 and 13 (L2, R2: the triggers' clicks).

// ---- 3. The C-stick (no new call) -----------------------------------------------------------
// set_axes' RX, RY are the C-stick itself (not C buttons, unlike Starfruit).

// ---- 4. The JIT ------------------------------------------------------------------------------

// Whether the CPU runs on the Cranelift JIT (rule (e)). Applies at the next run_frame; the
// machine is the same on every engine. Default on where the build has a JIT (desktop, Android),
// and there is none on iOS: set_jit(true) there is FB_ERR_ARG and changes nothing.
FbStatus fb_mango_set_jit(FbCore* core, bool on);
bool     fb_mango_jit(const FbCore* core);         // in effect now; false on iOS, NULL core

// ---- 5. Identity ----------------------------------------------------------------------------

// snprintf style, as Durian's (full length returned, out may be NULL when cap is 0).
size_t   fb_mango_game_id(const FbCore* core, char* out, size_t cap); // rule (f)
size_t   fb_mango_title(const FbCore* core, char* out, size_t cap);   // the header's game name, UTF-8

// ---- 6. Region ------------------------------------------------------------------------------

typedef enum FbMangoRegion { FB_MANGO_REGION_USA = 0, FB_MANGO_REGION_EUR = 1, FB_MANGO_REGION_JPN = 2 } FbMangoRegion;
uint32_t fb_mango_region(const FbCore* core);      // rule (k): from the game code's fourth letter

// ---- 7. Core-less probe for the library -----------------------------------------------------

// Reads only the image's header (CISO's block map, then the header): game_id, title and region
// as above. FB_OK; FB_ERR_ROM for anything create_disc would refuse; FB_ERR_ARG for a NULL file.
// id and title may be NULL when their cap is 0; region may be NULL. Every read happens inside the
// call and nothing is retained (v1.4's stricter FbFile rule).
FbStatus fb_mango_probe(const FbFile* file, char* id, size_t id_cap,
                        char* title, size_t title_cap, uint32_t* region);
```

**Shared types.** None new for other cores: `FbMangoRenderer`, `FbMangoRendererStatus` and
`FbMangoRegion` are Mango's own (`gen-header.sh` emits them with `fb_mango_*`), and fbcore checks
`FbMangoRendererStatus` at 24 bytes. v1.7 uses v1.3's `FbFile` and `FbPadKind`.

### Rules

- **(a) The picture at a scale.** `FbDisplay` is constant: base 640 × 480 (PAL 576) and max 4×.
  The app always draws into the 4:3 rectangle of the base size (v1.3's rule), whatever
  `frame_size` says, so a 2x frame is the same picture with more pixels. **The named exception
  to v1.1:** the framebuffer is allocated at the scale in effect, not at max (4x is 24 MB of
  RGBA, held for a scale few phones use), so the pointer changes when the scale does. The app re-reads `framebuffer` and
  `frame_size` after every `run_frame` (it already re-reads `frame_size`). The scale never changes
  emulation: states, saves and audio are the same at every scale. The defaults (2026-10-16):
  1x by default; desktop offers 2x-4x, **phones 2x**. The apps offer only scales up to
  `max_scale`.
- **(b) The renderer and its fallback.**
  - AUTO opens the first GPU backend in Mango's order that has a usable **hardware** adapter
    (Metal on iOS; Vulkan, then GL, on Android), else mango-sw. A software adapter (SwiftShader,
    llvmpipe, an emulator's GLES translator: the AVD offers these) never counts, for AUTO or for a
    specific kind: the ubershader on a CPU rasterizer is slower than mango-sw and no more exact,
    so the note says "no hardware adapter" and mango-sw draws (review). A specific kind opens
    only that backend.
  - **The GPU opens at the first `run_frame`** (or the first after a `set_renderer`), not at
    `create`, so the cache directory (rule (c)) is known before anything is built.
  - **A fallback is never silent.** When the asked GPU cannot open, or is lost while drawing (a
    device loss, or a driver refusing a shader, as PowerVR's GLES did), mango-sw takes over at
    once with the machine exact, `fell_back` becomes 1 and `renderer_note` says why. **The note
    carries the driver's own words** when it gave any: wgpu's error alone is "Compile failed" on
    PowerVR's GLES, and the reason is only in the driver's info log, which wgpu logs; mango-ffi
    keeps the last error lines it logs (bounded: 2 KiB) and appends them (review). The game
    goes on.
  - **A slow GPU is not a lost one.** Every readback waits for its map callback, bounded by wall
    time (2 s), never by a poll's result: PowerVR's poll returns Timeout at once on a healthy
    device (review).
  - **What a device loss is** (iOS review): **only** wgpu's device-lost report (any reason but
    Mango's own `destroy`), or an error wgpu raises (validation, out of memory, internal), while
    the app is in the foreground. **Never a loss:** a readback that fails or does not map within
    its bound (the call that needed it fails: `state_save` with `FB_ERR_STATE`, a frame keeps its
    last picture), a submission the OS refuses, and anything at all between `fb_mango_suspend`
    and the next `run_frame`, when no call touches the GPU. So backgrounding never falls back to
    mango-sw, and the next foreground `run_frame` carries on on the GPU. The app shows it in Settings (and may tell the player once); it never retries on its
    own. A `set_renderer` call is the only way back to a GPU.
  - mango-sw's pictures are the reference: a GPU's are checked against them by PSNR, never by hash.
  - **Threads.** A GPU renderer owns worker threads (pipeline builds) and its driver's. They never
    call into the app and never touch the core's state; the core stays single-threaded as v1.0
    says. On GL there are no build workers (one GLES context per adapter). **The core may move
    between threads between calls** (created on one, run on the emulation thread, as the apps
    do), never used from two at once; on GL too, which the apps' device tests check (review).
  - **How the picture reaches the app** (iOS review): as every core's, an **RGBA readback** into
    the core's own buffer (`framebuffer`), never a GPU texture handed across. A GPU renderer
    reads each field back asynchronously and the buffer holds the previous field's picture (one
    field of latency); the app copies it after `run_frame` into its frame queue exactly as for
    any other core. A zero-copy path (a Metal texture or an `AHardwareBuffer`) is "Not in v1.7".
  - **The device and its threads.** The wgpu device is created inside the first `run_frame` on
    the calling thread and is driven only from inside `fb_mango_` calls, on whatever thread
    makes them (one at a time). Its own worker threads build pipelines; **on Apple platforms they
    run at QoS user-interactive** (as Pear's), on Android at the default priority.
- **(c) The pipeline cache.** A cold first draw compiles the ubershader (745 ms on the Pixel 10
  Pro's PowerVR). Measured there (Vulkan, PIPELINE_CACHE present; 2026-10-20): the first scene
  692 ms cold, **20 ms warm** from the cache, and **28 ms cold when the GPU opens 1.5 s before
  the first draw** (as during a disc boot: the builds finish meanwhile, 0.01 ms waited). Mango builds pipelines in the background from the moment the GPU opens (the
  first `run_frame`, rule (b)), with an exact stand-in path while they build, and keeps the driver's cache (Vulkan) in `set_cache_dir`'s
  directory. The apps pass **iOS `Library/Caches/Mango`** (Metal has no wgpu cache; the call is
  harmless) and **Android `cacheDir/mango`**. The directory is an optimisation only: deleting it
  changes timing, never pictures. Files are named by their key (wgpu version, adapter, driver,
  shader hash), at most four are kept, and a corrupt, partial or missing one is the cold path,
  never an error: it is ignored and rewritten. Call it
  **before the first `run_frame`**: the GPU opens there. The system may clear it (Android's
  low-storage purge, "Clear cache"; iOS's Caches), so the cold path happens in the field, not
  only at install: it is the case the stand-ins exist for.
- **(d) Triggers, Z, and which control feeds which.** The GameCube's L and R are analog with a
  click at the end of travel; Z is a button above R. The core takes **analog = max(axis, full if
  the click bit is set)** and **click = the bit**. Mango's mask uses the bits the apps already
  give each physical control (v1.0's L/R for the bumpers, v1.3's L2/R2 for the triggers). On
  Android the triggers set L2/R2 only for the PS1 today, so Mango takes the PS1's branch (without
  L3/R3), a few lines at the pin; the trigger axes are new (review):

  | Physical control | Bit or axis the apps send | Mango reads it as |
  |---|---|---|
  | right bumper (R1) | bit 8 (R) | **Z** |
  | left bumper (L1) | bit 9 (L) | nothing |
  | left trigger, analog | axis 4, and bit 12 (L2) at **29491 or more** (0.9 of travel, Peach's threshold) | **L**: the axis is its travel, the bit its click |
  | right trigger, analog | axis 5, and bit 13 (R2) likewise | **R** |
  | a trigger with no analog | bit 12 / 13 alone | L / R at full travel with the click |
  | on-screen L, R, Z | bits 12, 13, 8 | L, R (full, with the click), Z |

  Releasing a trigger's axis and bit is 0 and no click. Android's `set_axes` sends four axes
  today; Mango needs six (a JNI and Kotlin change at the pin, review).
- **(e) The JIT** (2026-10-16: Cranelift on desktop and Android; iOS runs the interpreter
  with GPU rendering and is documented "runs slow").
  - **A named exception to v1.5/v1.6 rule (e)** ("no JIT on mobile"), for Mango on Android only.
    The JIT writes code into anonymous executable memory, which Android allows (W^X forbids
    executing writable files in app storage, which the JIT never does).
  - iOS builds compile no JIT at all (`mango-jit` is not linked): no runtime-generated code, the
    App Store rule. **iOS can never enable it:** there is no JIT in the binary, `set_jit(true)` is
    `FB_ERR_ARG`, and no executable or `MAP_JIT` mapping is ever made (iOS review).
  - Every engine gives the same machine; `set_jit` is for comparison and a way out if a device
    misbehaves. Android's Settings may show it under Advanced.
  - **Checked on a device before the freeze**, not only argued: the apps' device
    test below, on the Pixel 10 Pro (Android 17, the `untrusted_app` SELinux domain).
- **(f) `game_id`** is ASCII `[a-z0-9_-]`, at most 32 bytes, stable across runs and devices:
  - a disc: the six-byte game code, lower case: The Wind Waker (USA) → "gzle01". **One id for both
    discs and every version** of a game, so its saves and settings follow it; states are refused
    across versions by their identity and kept per `disc_id`.
  - a DOL: `gc-<FNV-1a 64 of the DOL, 16 hex>` (19 bytes).
- **(g) Host inputs** (the masks, the axes, pad kinds, card insertion, the renderer, the scale, the
  cache directory, the JIT setting) survive `reset` and `state_load`, as v1.2 rule (d).
- **(h) Cards and SRAM; sizes** (one rule for v1.7 and v1.8, Pear's precedent): **a wrong length
  is `FB_ERR_ARG`; the right length at the wrong time is `FB_ERR_SAVE`.** Cards take exactly
  16 MiB at any time (before the first frame, the boot restore; after it, a swap, which the game
  sees as a card pulled and inserted). The SRAM takes exactly 64 bytes, before the first frame.
  The apps keep a backup of the card and SRAM files before each overwrite (iOS: a `.bak`).
- **(i) States at a scale and on any renderer.** The machine part of a state (CPU, RAM, ARAM,
  every device) never depends on the scale or the renderer: Metal, Vulkan, GL or mango-sw, a
  fallback included (iOS review). The renderer's part holds the EFB **reduced to 1x** and
  the pending XFB pictures **at the scale they were drawn**, with that scale recorded. So:
  a state saved at any scale loads at any scale and on mango-sw (an XFB picture of another scale
  is resampled once, for the field it shows); two states of the same moment taken at different
  scales differ only in the renderer's part; and a state taken at 4x is larger (each pending XFB
  picture is 16 times the pixels: about 20 MB more for one, before compression). Nothing the game
  computes after a load depends on the scale or the renderer it was saved on; a state saved on a
  GPU loads on mango-sw and back.
- **(j) The background** (iOS review, the blocker; decided 2026-10-21).
  - Metal refuses command buffers once an iOS app is in the background
    (`kIOGPUCommandBufferCallbackErrorBackgroundExecutionNotPermitted`), and iOS writes
    `auto.state` from a background task. A GPU renderer's EFB (color and depth) lives only on the
    GPU, so a state cannot be serialised without reading it back.
  - **A CPU mirror kept every field is ruled out**: it would read back the whole EFB every field
    (at 1x, color and depth are 2.7 MB a field, about 160 MB/s; more at scale unless reduced on
    the GPU first), to make an occasional save cheaper.
  - Instead the app calls **`fb_mango_suspend` when it stops being active**, while the GPU still
    runs: one read-back, kept in CPU memory. From then until the next `run_frame`, `state_save`,
    `framebuffer`, `frame_size`, the status and note, `audio_read`, `sram_*`, `card_*` and every
    other call **make no GPU call**. iOS calls it at `.inactive` (scenePhase) or
    `willResignActive`, then writes `auto.state` in `.background` as now; Android calls it in
    `onPause`. That is the app change iOS anticipated, kept to one call.
  - **Calls that change the machine while suspended are CPU-only too** (iOS review): `state_load`,
    `reset`, `set_disc`, `set_renderer` and `set_render_scale` take effect in CPU memory, and any
    GPU work they imply (uploading a loaded EFB, opening a new device, a target at a new scale) is
    deferred to the next `run_frame`. A `state_save` after one of them saves **the machine as it
    now is** (the newly loaded state, the reset machine) from CPU memory, never the pre-suspend
    copy: load a slot from the Pause sheet, background before resuming, and `auto.state` is that
    slot.
  - A save without suspend still works in the foreground (it reads the GPU then). In the
    background without suspend it fails with `FB_ERR_STATE` and is never a loss (rule (b)).
  - **The apps' device test, before the freeze** (a real iPhone, on Metal; the Simulator proves
    little): run, suspend, background the app, save a state from a background task; the save
    succeeds, `fell_back` stays 0, the state loads on mango-sw and on the GPU to the same machine,
    and the next foreground `run_frame` draws on the GPU. And again with a `state_load` between
    suspend and the save: the save is the loaded slot's machine.
- **(k) The region** keys the card file (`<region>-A.raw`) and must never change for a disc. The
  game code's fourth letter (YAGCD 18.3.1): **E** is USA, **J** is JPN, **P** and **U** are EUR
  (U: a European release, 18.3.1's example). **Any other letter** (K included) is **USA**, as is a
  DOL. Basis: our sources name only those four letters. The disc's other country field (bi2.bin
  at 18h, YAGCD 13.2) has no documented values (every disc we hold says 1, all of them E), so it
  cannot be the basis; USA is the desktop's rule today, so no card file moves. A letter we later
  document gets its region in a new revision, with the apps told which files to rename.
- **(l) The iOS build** (iOS review): mango-ffi on Apple links **Metal, QuartzCore, CoreGraphics,
  Foundation and CoreFoundation**, and libobjc (wgpu 30's Metal backend through the objc2
  crates). No IOSurface. **Offscreen only**: Mango never creates a surface or a `CAMetalLayer`
  (QuartzCore is linked for wgpu's types, not used). No `-sys` crate and no build script or `cc`
  step anywhere in mango-gpu's iOS tree (`cargo tree --target aarch64-apple-ios -e build` is
  empty), so nothing in `libfbcore.a` is duplicated (v1.6's note on `chd` is the model).
- **App notes, no ABI change:** rewind is off for Mango on both apps (a 45 MB state is over the
  32 MB ring); iOS keeps the cards in `Documents/Mango/<region>-A.raw` and the SRAM in
  `Documents/Mango/sram.bin`, each with a `.bak`; iOS is interpreter-only and documented "runs
  slow" (2026-10-16).
- **Not in v1.7:** a zero-copy picture path (review: at 2x a field is 4.9 MB, read back from
  the GPU, copied into the app's buffer and uploaded again, about 300 MB/s at 60 fields; fine
  for v1.7, worth a look later); the Game Boy Advance link cable, the microphone, the broadband adapter, the
  bongos and other accessories, Wii discs, `.rvz`, a native rewind.

### Tests

`mango-ffi/tests/abi.rs` on Windows and Linux (CI, no GPU): the v1.0 list on `hello.dol` and
`hello.iso` (Mango's MIT `tests/roms/bin`), on **mango-sw**, plus:
- `create_disc` through a read callback on `hello.iso` and the CISO build of it: the same frame;
- `renderer_status` with no GPU: AUTO falls back, `fell_back` 1, the note names why, the frames
  are mango-sw's (the fallback is never silent);
- a forced device loss mid-run on a GPU (where one exists: the development PC, the Linux box):
  `fell_back` 1 and every later frame and the RAM equal to a mango-sw run's. **Twice:** once
  between fields, and once with an EFB copy still in flight (recorded, its readback not yet
  landed: the one-field lag), where the copy must still reach RAM as mango-sw writes it;
- `set_render_scale` 2: `frame_size` doubles on a GPU, stays 1x on mango-sw; the pointer is
  re-read; states saved at 2x load at 1x and on mango-sw, and their machine part equals a 1x
  state's of the same field (rule (i));
- `set_jit` off and on: the RAM after 600 fields is identical (`JIT_CHECK`'s equality), and
  `set_jit(true)` is `FB_ERR_ARG` in an iOS-target build;
- the triggers: an axis alone, the bit alone and both, read back through SI as the game sees them;
- `card_*` and `sram_*` sizes, refusals and dirty flags; a state never carrying either;
- `game_id`, `title`, `region` and `probe` on our discs.

The golden: **`hello.iso` through `create_disc`, after 60 frames with no input, on mango-sw:
640 × 480, FNV-1a 64 `59a8bafed9e8db25`** (the CISO build of it gives the same), `game_id`
`mnge01` and `disc_id` `mnge01-0-00` pinned with it (`hello_golden_on_mango_sw`). GPU
pictures are never hashed (two-renderer rule); the apps' device tests check `renderedOnGpu` and
`fell_back` as the phone probe does. When Mango is pinned, fbcore adds the golden in
`rust/fbcore/tests/golden.rs`, mirrored in `CoreTests.swift`.

**The apps' device tests** (Android first; iOS when the Mac is back):
- **The JIT's memory, before the freeze:** on the Pixel 10 Pro (Android 17, `untrusted_app`), an
  anonymous mapping written then made executable (W→X: `mmap` RW, write a `ret`, `mprotect` RX,
  call it) and, separately, an RWX mapping: which succeed. Mango's JIT needs only W→X. If neither
  works, rule (e) changes before the freeze, not after.
- `set_jit(true)` on Android: `fb_mango_jit` true and the golden's RAM equal to the interpreter's.
- The renderer status, the note and the cache directory, as the probe reports them.
- **Suspend and the background (rule (j)), before the freeze:** on Metal (the Mac or an iPhone)
  as rule (j) describes; on Android, the same through `onPause`.
- **Created on one thread, run on another**, on Vulkan and on GL (the apps' EmulationLoop): the
  golden's frames and `fell_back` 0.
- AUTO on the AVD (software adapters only): mango-sw draws, `fell_back` 1, the note says "no
  hardware adapter".

### Open questions for the review

Positions (2026-10-20); the apps may argue:
1. **Z is the right bumper, bit 8; L's and R's clicks are the triggers, bits 12/13; their
   travel is axes 4/5** (rule (d)). Settled by Android's review: the physical result on a pad is
   what counts, and these are the bits the apps already send for those controls.
2. **The core allows up to `max_scale`; the apps' menus cap phones at 2x.**
3. **`sram_*` stays the console's 64 bytes, one file per console:** it carries more than a
   `set_console` call would (the clock's bias, the slots' flash IDs). The apps say if the special
   case costs them more than that.
4. **`set_disc` takes only a disc of the same `game_id`** (another is `FB_ERR_ROM`, as the
   mapping says). Android: agreed; its disc menu lists only those.

Android's answers (review, 2026-10-20): 2 agreed (min(2, `max_scale`) on every device), 3 agreed
(one special path in GameStore), 4 agreed. Rewind: Android rewinds only the NES, so Mango has none
there (a 45 MB state would not fit the 32 MB ring anyway). The JIT memory test (wgpu-probe
149c4ab: W→X, re-patch, RWX and a dual memfd mapping, with the SELinux domain): **the AVD passes
all four** (CI run 39483255734; x86_64, API 35, `untrusted_app`), which does not settle rule (e)
for the Pixel's arm64 on Android 17. **The Pixel 10 Pro passes all four too** (
2026-10-20; arm64, Android 17, `untrusted_app_34`, 0.5 ms): rule (e) holds as drafted. Only iOS's
review remains before the freeze.
