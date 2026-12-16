# Contributing to Mango

Mango is a from-scratch GameCube emulator in Rust, Fruit Basket No. 6. I used its siblings Starfruit
and Kumquat as the templates. That covers the workspace, the test harness, CI, the docs, the FFI, the
frontend and the bench. No sibling has a PowerPC, so the Gekko was written fresh. `docs/COMPAT.md` lists
every test program and title with its result. `docs/SOURCES.md` records the sources, crates, tools
and exposures. `docs/M3-DESIGN.md` to `docs/M9-GX-DESIGN.md` are the design notes.

The direction (2026-10-16) is straight to v1.0 with no public v0.x. Rendering is on the GPU through
wgpu. That covers Windows, macOS, Linux, Android and iOS. A CPU reference renderer handles goldens,
CI and the fallback. There's a Cranelift JIT on desktop and Android. iOS forbids a JIT, so the iPhone
runs the interpreter with GPU rendering. It's documented as "runs slow". The default is native 1x
plus an upscale setting (desktop 2x/3x/4x, phones 2x). Goldens and tests are at 1x.

## Ground rules

- Allowed sources:
  - IBM's PowerPC 750CL/Gekko and PowerPC programming manuals.
  - Public hardware docs (YAGCD). Record each section used.
  - US patents assigned to Nintendo/ArtX/ATI on the Flipper hardware. Body text and figures only,
    with no SDK-derived appendices.
  - The public S3TC/DXT1 specs.
  - Debian's gcc-powerpc-linux-gnu (pinned image) for my MIT homebrew.
  - Licence-clean test suites (TestFloat/SoftFloat 3e, glslang as a tool).
  - Starfruit/Kumquat/Fig code.
  - Crates with recorded licences (wgpu, naga, cranelift-*).
- libogc is never linked or read (the RTEMS provenance statement of 2025-05-06). devkitPPC's
  compiler is only an approved fallback.
- These are off-limits, with no source, no diffs and no docs:
  - Dolphin: source, wiki, blog internals and anything derived.
  - Every other GameCube/Wii emulator. Cemu too, out of caution.
  - Nintendo's SDK, microcode source, the IPL and the DSP ROM.
  - RE notes derived from those.

  I can't accept a contribution that's derived from one of them.
- Tracing what a title does is allowed: registers polled, values awaited, PCs as locations, memory
  values. Each case is recorded in `docs/SOURCES.md`. A title's executed code is never decoded. I
  worked out the DSP's protocols and data layouts by black-box testing. I also inspected how the
  titles' own code drives the DSP, including ARAM and the memory card unlock's DSP task. The DSP
  microcode itself is never read. Learn the DVD audio stream's sample format only from its stream
  bytes, as data, on your own disc images. Never copy code or tables from a disc. The HLE is
  written from my own notes. Outside the DSP, linked SDK libraries (OS, DVD, GX) are not a spec.
- Disc images only. There's no IPL and no DSP ROM, and there won't be. The formats are `.iso`
  `.gcm` `.ciso` (also in `.zip`). They're streamed and never loaded whole. The HLE boot runs the
  disc's apploader. There's a substitute font for games that ask the IPL for one. The DSP HLE
  covers AX, the Zelda/JAudio family and Pikmin's microcode. Each is identified by hash. Unknown
  microcodes log and go silent. `.rvz` is deferred (Dolphin's format).
- There are two renderers. `mango-sw` (CPU, 1x, exact) is the CI renderer, and every hashed
  golden comes from it. `mango-gpu` (wgpu) is checked against it by PSNR on real GPUs. It's never
  hashed. Frames reach the frontend and the ffi as RGBA. They arrive through a one-frame-deferred
  async readback.
- There are three CPU engines. The interpreter is the reference. `Cpu::run_fast`
  (`MANGO_ENGINE=fast`) polls only at deadlines and skips idle loops exactly. It's iOS's engine.
  The Cranelift JIT runs on desktop and Android. `JIT_CHECK=1` compares every block against the
  interpreter. Measure a ceiling before building speed work.
- No per-game hacks without a documented justification in `docs/COMPAT.md`.
- A milestone is done only when its gate passes headless via `cargo test`. Don't weaken, skip or
  special-case a test. A change that causes a regression doesn't go in.
- Review a contact sheet of the PNGs before you pin a golden. PNGs from commercial discs are
  never committed.
- Discs are never committed. `MANGO_TESTS_DIR` holds the test data (`scripts/fetch-tests.sh`).
  `MANGO_ROMS` points at your own copies of the titles in `docs/COMPAT.md`. Their sha1s go in a
  `MANIFEST` beside them. Mango only reads them and never writes next to them. Tests that need them
  are skipped when the variable isn't set.
- Read `docs/branding/README.txt` before touching any UI, README, icon, window title or about
  screen. The fruit was renamed from Mangosteen to Mango (2026-10-16). The Mango set lives in
  `docs/branding/`. The names and marks are not MIT-licensed (see `NOTICE`).
- Commits are signed.

## Layout

```
mango-core/        no dependencies, no GPU
  cpu/             the Gekko: mod.rs (registers, exceptions, BATs + hashed page table (no TLB
                   model), time base/decrementer, memory access, step/run, execute_one),
                   interp.rs (the reference interpreter), fp.rs (PEM D.6/D.7 single<->double),
                   softfloat.rs (exact IEEE rounding in integers, every RN mode), fpu.rs (PowerPC
                   FP semantics: NaN rules, FPSCR, suppression, NI, paired singles, psq_*,
                   dcbz_l), tests.rs + fpu_tests.rs
  bus.rs           physical map: 24 MB RAM, hardware registers at 0C000000h (unmodelled blocks are
                   a plain register file), the GX FIFO write address, the 16 KB locked cache at
                   E0000000h
  vi.rs, pi.rs     VI registers/beam/DI0-3/XFB scan-out (YCbYCr -> RGBA); PI INTSR/INTMR
  disc/            DiscSource (streamed), ReaderSource, MemSource, CisoSource, the header and
                   apploader; build.rs builds small GCM/CISO images (our programs, tests)
  dol.rs           the DOL header
  boot.rs          the boot HLE: IPL state, lowmem, bi2, the apploader's Init/Main/Close (calls
                   return to 81300000h; its report callback is 81300010h), DOL boot
  dsp/             the DSP interface and its HLE: mod.rs (mailboxes, ARAM, boot-task mails, the
                   task manager), ax.rs, zelda.rs, adpcm.rs
  audio.rs         the 48 kHz sink and the 32 to 48 kHz upsampler; stream.rs DVD audio streaming
  ai.rs, di.rs     the audio interface; the disc interface and its drive commands
  exi.rs, card.rs  EXI (the IPL chip's RTC, SRAM and mask ROM) and the memory cards
  si.rs            the serial interface and the standard controller
  gx/              the command processor, the GX FIFO and the gather pipe, vertex loading
  font/            the substitute IPL font (built by build.rs from font/ansi.bdf)
  state.rs         save states (versioned, one section per device)
  tty.rs           our programs' mailbox at 1800h (magic MTTY, text, heartbeat, status)
  lib.rs           Gamecube { cpu, bus, disc, boot }: with_disc / with_dol, run_frame (one field,
                   a line at a time), frame, tty
mango-sw/          the reference renderer
mango-gpu/         the wgpu renderer
mango-jit/         the Cranelift JIT (desktop and Android)
mango-test/        lib (open_image incl. .zip, boot, run, frame, frame_hash xxh3, write_png; mkdisc:
                   ELF -> DOL / flat) + CLI `mango-test` (--frames --png --expect --tty --boot
                   --trace; exit 0/1/2) + `mango-mkdisc`; tests: boot.rs (own_programs_are_current),
                   images.rs (ciso/zip/header/FST), testfloat.rs (the FPU against TestFloat 3e
                   vectors in MANGO_TESTS_DIR/testfloat), cputest.rs, gxtest*.rs, gpu.rs (the PSNR
                   gate, MANGO_GPU=1), engines.rs, states.rs, audio.rs, titles.rs (MANGO_ROMS);
                   perf/ (measurement examples)
mango-frontend/    bin `mango`: Starfruit's frontend on basket v0.6.0 (library, game window, states,
                   settings, frame queue); glue.rs (Console over Gamecube: renderer, card A per
                   region, lz4 slot bodies), input.rs (GC pad, triggers from PadWatch's gilrs);
                   --headless/--bench [--renderer sw|gpu] [--scale 1-4] [--press F:B[:L]]
mango-ffi/         rlib for the iOS and Android apps (CORE-ABI, docs/ffi-v1.7.md)
tests/roms/        our MIT programs: common/ (crt0.S, gc.ld, mrt.c/.h), apploader/, hello/,
                   cputest/ (self-checking: integer, FP, paired singles, exceptions, MMU), gxtest*,
                   audiotest; built outputs + MANIFEST committed in tests/roms/bin (CI does not
                   build them)
scripts/           build-test-roms.sh (Docker, pin in rom-toolchain-pin.txt) + rom-compile.sh;
                   fetch-tests.sh (TestFloat 3e and glslang, pinned in tests-pin.txt; host gcc)
                   and fetch-tests-docker.sh (the same in the pinned Debian image, for Windows);
                   extract-font.py (the substitute font's glyphs)
```
Workspace: edition 2024, rust-version 1.89 (mango-jit 1.96), release = thin LTO, `dist` profile =
fat LTO.

## Commands

```sh
cargo test --workspace
cargo run --release -p mango-test -- tests/roms/bin/hello.iso --frames 60 --boot --tty --png out.png
cargo run --release -p mango-frontend -- --headless --frames 60 --dump out.png <disc>
cargo run --release -p mango-frontend -- <disc>            # the window (GPU; --renderer sw)
cargo test -p mango-frontend -- render  # review PNGs in target/ui-renders (MANGO_ROM=<disc> for a title)
bash scripts/build-test-roms.sh     # after editing tests/roms (Docker); commit tests/roms/bin
bash scripts/fetch-tests-docker.sh  # TestFloat vectors and glslang into tools/tests (Windows)
MANGO_TESTS_DIR=$PWD/tools/tests cargo test --release -p mango-test --test testfloat
```

On Linux, `sh scripts/fetch-tests.sh tools/tests` fetches the test data natively.
`MANGO_TESTS_REQUIRED=1` turns the "MANGO_TESTS_DIR unset" skip into a failure (CI sets it).
Linux builds need the ALSA and udev headers (`libasound2-dev libudev-dev`). Reference manuals and
YAGCD go in `tools/ref` (gitignored).

## Shared docs

The fruit-basket repository's `docs/` cover re-pins, releases and launcher flags. Those are
ECOSYSTEM, LAUNCHER-CONTRACT, RELEASING and DEPS. The basket-* crates are used at tag v0.6.0 and
never edited from here. CORE-ABI is defined in the fruit-basket-ios repository's
`docs/CORE-ABI.md`. Mango's v1.7 mapping is `docs/ffi-v1.7.md`. Any ABI change is a new revision.

## CI

`.github/workflows/ci.yml` runs on GitHub-hosted runners on every push and pull request. It:

- fetches the test data (cached between runs)
- runs `cargo test --workspace` in debug and release with `MANGO_TESTS_REQUIRED=1`
- runs mango-test's goldens and gates again on the fast run loop and on the JIT
- builds mango-ffi for aarch64-apple-ios(-sim)
- checks mango-ffi, mango-jit and mango-core's tests for aarch64-linux-android
- tests mango-jit at its rust-version floor (1.96)

It does not build tests/roms. The programs are committed, and `own_programs_are_current` checks
bin/MANIFEST. There is no GPU there. The PSNR gate (`tests/gpu.rs`, `MANGO_GPU=1`) runs on a
machine with one.
