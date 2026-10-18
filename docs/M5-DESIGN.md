# M5: audio

M5's exit: **a listening pass (Melee, Wind Waker, Pikmin) on FLACs.**
AX first, then the Zelda/JAudio family, plus AI streaming (DTK). Output at
48 kHz. On branch `m5-dsp`, beside M4 and M6
(2026-10-18). The memory card unlock stays with M4.

## Where the sound comes from

On the hardware the DSP mixes into a buffer in main RAM and the CPU's audio library plays that
buffer through the audio DMA (DSP 5030h-5036h) into the AI. Streamed disc audio (DTK) joins at
the AI, after its sample-rate converter. So the machine's output is always:

    out(48 kHz) = resample(audio DMA samples, at AICR bit 6's rate) + volume(AIVR) x DTK stream

That makes the design two independent halves:

1. **The output path** (no microcode involved): the audio DMA reads 16-bit big-endian stereo
   frames from RAM as it plays, resamples them to 48 kHz and hands them to the machine's sound
   buffer; the DTK stream does the same from the disc. Whatever writes the RAM (an HLE microcode,
   or a homebrew writing PCM itself, YAGCD 5.6.2.1) is heard.
2. **The microcode HLE**: each recognised microcode, when the CPU hands it work, writes the mixed
   PCM into RAM where its library expects it and answers with the mails it already answers with.

### The output path

- `dsp.rs` stays the DSP *interface*; the audio DMA there gains a read cursor. It reads its
  block from RAM at the DMA's own pace (not at the latch, since titles refill a buffer the DMA is
  still playing), on `tick` and when a field ends.
- Its rate is AICR bit 6, "DSP sample rate", 0 = 48 kHz, 1 = 32 kHz (YAGCD 5.10). Today's code
  assumes 32 kHz always; it will take the rate from the AI (a small `Bus` change: the AI's bit
  passed to `Dsp::tick`). AIDINT timing follows the same rate.
- A new `audio.rs` (core): a 48 kHz stereo `i16` sink with a resampler (32 to 48 kHz is an exact
  2:3, done with a fixed polyphase filter of our own design; 48 kHz passes through), the DTK
  input with AIVR applied, and saturation on the sum. `Gamecube::drain_audio(&mut Vec<[i16;2]>)`
  hands it out; `run_frame` never blocks on it.
- **The frontend**: `glue::make_sound` already emits silence of each field's emulated length at
  `config::AUDIO_RATE` (48 kHz) and paces by it. It switches to draining the core, padding with
  silence only if the core produced fewer frames than the emulated time (it should not). No
  basket change.
- Save states: the sink is not state (a load restarts the sound, as now); the DMA cursor and the
  HLE state are. `STATE_VERSION` goes up once, with M4's agreement on the number.

### The microcode HLE

`dsp.rs` grows into `dsp/`: `mod.rs` (today's interface, mailboxes, ARAM, boot-task mails),
`ucode.rs` (the trait: `mail`, `step`, `save/load`; picked by the FNV-1a 64 of the IRAM image),
`ax.rs`, `zelda.rs` (the Zelda/JAudio family), `adpcm.rs`, `mix.rs` (voices, sample-rate
conversion, volume ramps, the AUX buses), and `silent.rs`, the unknown microcode: it logs its
hash once, greets as today, acknowledges what it can and writes nothing (silence, never a crash).
The present AX and Zelda acknowledgement code moves into those files unchanged first, so the
existing tests carry over before any mixing lands.

- **AX** (Melee's 22f550c4a656ede8, then whichever of Pikmin, F-Zero GX and Metroid Prime run AX
  hashes; the step-1 probe below decides). The command list (BABE0180h + address, observed) is
  read from RAM; each list is one AX frame of output samples. The voices' parameter blocks are
  read from RAM, their samples from ARAM (ADPCM, PCM8, PCM16), pitch-converted, ramped, mixed to
  main L/R/surround and the AUX A/B buses. The AUX buses go out to RAM and come back from it as
  the library's callbacks expect (the CPU runs the effects). The mixed frame is written to the
  output address the list gives, then DCD10001h + DSPINT as today.
- **Zelda/JAudio** (Wind Waker's 1997ee43d0e09515, then Luigi's Mansion and Pikmin if theirs is
  of that family). The command protocol is already known (count, words, id ring; DCD10004h then
  F355h + id). What each command id asks is learned the same way from the library side, then
  the same `mix.rs` and `adpcm.rs` render it.
- **The ADPCM format** used by the voices is the one YAGCD 15 documents for THP audio (8-byte
  frames of 14 samples, a header byte of predictor index and scale, two-tap prediction with
  5.11 coefficients); the coefficients come from each voice's own block in RAM. Our decoder is
  written from that text and unit-tested against hand-worked frames.
- **Timing**: a list or command is rendered when its last mail arrives and answered at once, as
  the acknowledgements are today: deterministic, and it keeps every pinned frame golden as it
  is (the CPU sees the same mails at the same instants). If a title needs the DSP's real latency
  later, that becomes a per-title COMPAT note with its evidence.
- **Sample-rate conversion, interpolation, ramps and rounding are ours.** Without a readable
  microcode the exact DSP arithmetic is unknown, so the output will not be bit-exact to the
  hardware, only right to the ear. Each such choice is listed in CLEAN-ROOM as ours.

## How the layouts are learned

The command list format, the parameter block layout and field meanings, the output buffer's
place and format, and the AUX hand-off are determined by black-box testing and by inspection of
how the titles' own audio code drives the DSP (CLEAN-ROOM "The DSP").
No code or tables are copied from a disc; nothing read is
transcribed.

- **The microcode itself is not read.** CLEAN-ROOM requires an approved DSP instruction-set
  reference first, and the one public description I know of (duddie's DSP document) is hosted in
  Dolphin's tree, so it is out. The plan does not depend on one (question 1).

## The order (each step: tests, a commit, CI, a report)

1. **Probe** (the development PC, under the lock, one title at a time): boot each exit title and Luigi's Mansion,
   F-Zero GX and Metroid Prime for ~1500 fields and record the microcode hashes, the mail
   streams, the audio DMA addresses and lengths, AICR bit 6, and any DI E1h-E4h (DTK) commands.
   Recorded in COMPAT/CLEAN-ROOM. Decides which titles are AX, which Zelda/JAudio, and whether
   any exit title uses DTK.
2. **The output path**: the DMA cursor, AICR bit 6, `audio.rs`, `drain_audio`, the frontend
   switch. Test: `audiotest`, a new MIT homebrew in `tests/roms` that writes a known tone to RAM
   and plays it by audio DMA at both rates; the gate is an xxh3 of the mixed PCM over 120
   fields (pinned in CI after the tone FLAC is heard). Unit tests for the resampler (a 1 kHz
   sine through 2:3 stays within a stated error; DC passes exactly).
3. **ADPCM and the mixer** from our notes: unit tests (hand-worked ADPCM frames, loop points,
   pitch ratios, ramps, saturation).
4. **AX** for Melee: the list, the voices, the AUX buses. Listening FLAC of the title screen
   music (from the opening movie through ~field 2000) to `fruit-basket\_listen\mango\`. Then
   the other AX titles.
5. **Zelda/JAudio** for Wind Waker, then Pikmin/Luigi's Mansion as the probe sorts them. FLACs.
6. **DTK** only if step 1 finds an exit title using it (question 2).
6a. **The memory card unlock's DSP task** (2026-10-18, for M4's exit): Melee's
   card library adds a 352-byte task while AX runs. First the DSP task switch (a task added
   while another runs: the task manager's yield/resume handshake), then that
   task HLE'd by hash from its interface only (FF000000h, its parameter block, one word
   written to the output pointer, then done). After AX works for Melee. M4 owns the card
   side.
7. **Goldens**: after the listening pass, each exit title's PCM hash over its title-screen
   fields is pinned in `titles.rs` (local, MANGO_ROMS), beside the frame goldens.

FLACs: the core's sink written to WAV by `mango-test --wav`, encoded with the ffmpeg on the development PC
(`-c:a flac`), 48 kHz stereo 16-bit, named `<title>-title-<commit>.flac`. Never committed.

## Shared files touched (minimal, reported)

`lib.rs` (`drain_audio`, the sink in `Gamecube`), `bus.rs` (AICR's rate to the DSP tick; DI's
stream position to the AI if DTK is needed), `di.rs` (E1h-E4h only if DTK), `state.rs`
(the version), `mango-frontend/src/glue.rs` (`make_sound`), `mango-test` (`--wav`).
CLEAN-ROOM, COMPAT, PROGRESS entries under M5.

## Open questions

1. **DSP ISA reference.** I don't know of one that would pass: duddie's document lives in
   Dolphin's repository, and everything else I know of is emulator-hosted or SDK-derived. I plan
   to go without reading the microcode at all, so the mixing arithmetic is ours and not bit-exact.
   Agreed? (If you know of a clean candidate, I'll send its provenance report first.)
2. **DTK.** YAGCD names the stream commands (DI E1h-E4h) and the AI side but not the sample
   format on the disc. If the probe finds an exit title that streams, I'll need a licence-clean
   description of the format; until then I'd implement only the plumbing (the counter already
   runs) and stream silence. OK to defer the decoder until a title needs it?
3. **Tools**: our own, in `mango-test/examples` (MIT), fine?
4. **The audio golden** for our programs in CI: an xxh3 of the PCM over 120 fields, pinned once
   the `audiotest` FLAC has been heard. And for titles, the same hash over the listening
   fields, local only. Right shape?
5. **STATE_VERSION**: M5 changes the DSP's state. I'll take the next number at the time I land
   and coordinate it with M4.
