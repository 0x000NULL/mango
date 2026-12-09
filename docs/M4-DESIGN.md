# M4: the frontend, input, memory cards and save states

M4's exit: **Melee is playable in the window on the GPU with a pad, a memory card save
survives a restart, and a save state round-trips.** Save states use slot magic `MNGO`, slot 9
is the resume state, and the thumbnail is the frame. M3 stays open until the Mac's readings are
in; M4 starts beside it (2026-10-18).

The templates are Starfruit's and Kumquat's frontends on basket v0.6.0 (`basket-app`,
`basket-ui`, `basket-build`), never edited from here.

## The order

1. **Save states in the core.** `Gamecube::save_state() -> Vec<u8>` and `load_state(&[u8])`.
   - Versioned, little-endian, one section per device with its length, so a state from another
     version is refused cleanly, never half-loaded.
   - Contents: the CPU (registers, SPRs, BATs, time base, decrementer, the reservation), RAM
     (24 MB), ARAM (16 MB), the locked cache, every device's registers and timers (VI, PI, SI,
     EXI with the SRAM and RTC, DSP and its HLE state, DI with the disc position, AI), GX (BP,
     CP and XF state, the FIFO pointers, the vertex arrays' state), and the boot state.
   - **Pending GPU copies land before a state is taken** (`land_all`), so RAM in the state is
     complete. Loading clears the pending map.
   - Size: about 42 MB raw, mostly RAM and ARAM. Compressed with a recorded-licence crate (an
     LZ4 or zstd binding: question 4), as RAM is mostly zeros and repeats.
   - Test: run a title to field N, save, run M fields to frame A, load, run M again: the same
     frame and RAM hash. Under mango-sw in CI (our programs), and the titles locally.
2. **The renderer's part of a state.** The EFB (color and depth) and the shadow state (TLUT,
   TEV registers, konst colors) live in the renderer, and mango-gpu also holds the XFB pool.
   - New Renderer methods: `save_state(&mut self) -> Vec<u8>` and `load_state(&mut self, &[u8])`,
     in one renderer-neutral layout (the EFB as 640x528 RGBA8 plus 24-bit depth, the shadow, and
     the XFB images the VI is showing), so a state taken under one renderer loads under the
     other.
   - mango-gpu reads its EFB back (as it does for copies) and uploads it on load.
   - Test: save under mango-gpu, load under mango-sw (and back), then run to a golden.
3. **Memory cards (EXI channel 0 and 1, device 0).** YAGCD 10.7's commands: ID, status, clear
   status, read, erase sector, erase card, write. Card 2043 (16 MB, 2048 blocks, ID 0x80 per
   YAGCD 10.2), one `.raw` image per slot and region, created blank (erased flash, all FFh) on
   first use, in `<data_dir>/mango/cards/<region>-<A|B>.raw`, never beside the disc.
   - Writes are kept in memory and flushed through `basket_app::saves` (`write_atomic`) a second
     after the last write, on quit and on reset, as Starfruit flushes its saves.
   - Loading a state never rolls a card back, as in Starfruit.
   - **The unlock (question 1)** is the open part: YAGCD says Nintendo's cards must be
     "unlocked" before access, by a small DSP program, and marks the details "to do".
   - Test: a homebrew (gxtest-style, MIT) writes a block, the harness restarts the machine, the
     block reads back; then Melee's own save after a restart (locally).
4. **The pads.** SI already answers as a standard controller on port 1 with sticks, C-stick and
   analog triggers.
   - Add: ports 2-4 filled per connected pad; the poll command's analog mode byte (the reply
     format it selects, YAGCD 9.2) where titles use other than the full format; the motor bits
     from the poll command out to the frontend (`rumble()` per port).
   - **Triggers (question 2):** basket v0.6.0's `Gamepads::axes` gives the two sticks only. The
     left stick is the stick, the right stick the C-stick. Analog L/R come from a second gilrs
     handle read directly, as Starfruit's `PadWatch` already reads gilrs beside basket. The
     digital L/R bits are set when a trigger passes its click point.
   - Keyboard mapping in Starfruit's style. Rumble through `set_rumble_dual`.
5. **The window.** Starfruit's structure: `app`, `runner` (an emulation thread up to two fields
   ahead), `window` (minifb), `input`, `glue` (the core as `basket_app::slots::Snapshot` and
   `SaveRam`), `config`, `settings`, `screens/{game,library,settings,states}`.
   - Frames: mango-gpu's deferred RGBA readback (or mango-sw's scan-out) into the
     `basket_ui::Canvas`, at the render scale. The picture is 4:3.
   - Pacing at the VI's field rate (59.94 Hz NTSC) by the clock until M5 brings audio, then by
     the audio buffer as Starfruit does.
   - No adapter: mango-sw, and the UI says so (the fallback already exists).
6. **Settings.** Renderer (GPU or software), the internal scale (1-4), JIT on/off (a no-op
   until M6, shown as such), the shader cache (its folder, a "clear" action), plus Starfruit's
   own (picture size, volume, keys, pads, resume mode, the frame queue).
7. **The library and the launcher contract.** `basket_app::library` with a Mango `Platform`
   (the disc header's game ID and name, the banner as art where the disc has one). The flags
   `--slot N`, `--no-resume`, `--fullscreen`, `--exit-on-quit`, plus our own (`--renderer`,
   `--scale`, `--headless ...`). States beside the disc, as the contract requires:
   `<stem>.s<N>.state` and `.png`. **The extension (question 3)** is open.
8. **The exit.**
   - A save state round-trips: the test in step 1, plus the slot file through `SlotFormat`
     (magic `MNGO`, a 256x192 thumbnail of the frame as in every fruit, slot 9 as resume; the
     256x192 approved over the 320x240 first planned, 2026-10-18).
   - A memory card save survives a restart: the homebrew test, then Melee's own save file
     created, the machine restarted, and Melee finding it (locally, headless with presses).
   - Melee playable: a scripted headless run with presses through the menus into a match.
     The hand-play moves to after M6's JIT (the interpreter runs the window at about a
     sixth of full speed; 2026-10-18).

## Answers (2026-10-18)

The order is approved.

1. **The memory card unlock** needs its own decision: the DSP sources cover audio (and
   ARAM), so it does not stretch to the card library. Interim: the cards answer as already
   unlocked. Observe whether Melee (then Wind Waker, Pikmin, F-Zero GX) accept that, and record
   it in COMPAT and CLEAN-ROOM. If an exit title rejects it, stop and record the
   evidence (where it fails, what it expects). **The card library's unlock code and
   its DSP program are not read until that is decided.**
   *Since:* Melee rejected it; the unlock was then determined from how the game drives the card (CLEAN-ROOM).
   The card now starts locked and accepts any answer (6aadb82); the DSP task that computes the
   answer is HLE'd from its interface in M5, its program never read (2026-10-18).
2. **Analog triggers:** approved, from a second gilrs handle in mango-frontend as Starfruit's
   PadWatch reads gilrs; basket v0.6.0 untouched. The triggers come only from that handle (no
   double counting with basket's digital bits), and hot-plug must work.
3. **The extension:** Mango lists `.iso .gcm .ciso .zip`. In its own games folder that works.
   For shared folders the launcher needs a disc-magic probe (C2339F3Dh at 1Ch for GameCube,
   PS1/PS2 by their own markers) before it routes `.iso`/`.zip`: launcher work, and a **release
   blocker for Mango**, scheduled with the launcher work.
4. **State compression:** lz4_flex (MIT, pure Rust; it cross-compiles for iOS and Android),
   recorded in DEPS and CLEAN-ROOM. The slot body's header names the compression, so a later
   change stays readable. mango-core stays without dependencies: it gives the raw state, and
   the frontend's slot glue compresses it.
