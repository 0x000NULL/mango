# Sources

Mango is written from public documentation and its own tests. This file records every source
used, every third-party crate and tool with its licence, and every exposure. Kept from day 1.

Most of the code is written by an AI coding agent. The lists below are the rules it worked
under: what it could open and what it could not. They cover what was read while the code was
written. What a model saw in training can't be checked the same way.

## Off-limits (never read: no source, no diffs, no docs)

- Dolphin: its source, wiki, blog posts about internals, and anything derived from them. That
  includes dolphin-emu/hwtests and "DolphinPPCTests".
- Every other GameCube or Wii emulator and its GPU plugins. **Cemu** (Wii U, whose Espresso is a
  750 derivative with paired singles) is excluded too, out of caution (2026-10-16).
- Nintendo's SDK and its documentation, microcode source, the IPL, the DSP IROM/DROM.
- RE notes that say they come from any of the above.
- **libogc**: never linked, never read (see "Toolchain").

## Sources

| Source | Used for |
|---|---|
| IBM Gekko RISC Microprocessor User's Manual, v1.2, 2000-05-25 | The CPU: registers, HID2 (table 2-6: PSE = bit 2, LSQE, LCE), the PVR note (2.1: version 0008h on early hardware, revisions from 0100h), the time base rate (2.1.2.4), the GQR SPR numbers and fields, paired singles (2.2, chapter 12), non-IEEE mode (tables 2-21, 2-22), quantization (2.3.4.3.12), the locked cache window and dcbz_l, the estimate instructions' 1/4096 bound; the instruction cache (3.1, 3.3, 3.4.1.4, 3.4.2.6, 3.5: `docs/M6-ICACHE.md`) |
| PowerPC PEM (below), chapter 3 | The FPU: FPSCR (2.1.4, table 2-4), NaN rules (3.3.1.7), rounding (3.3.5, Figure 3-24), exceptions and suppression (3.3.6, tables 3-12 to 3-16), FPRF (table 3-6) |
| PowerPC Microprocessor Family: The Programming Environments for 32-Bit Microprocessors (MPCFPE32B, Jan 1997) | The ISA: instruction semantics (ch. 8), exceptions and SRR0/SRR1/MSR handling (ch. 6), BAT translation (7.4), the single <-> double load/store models (appendix D.6, D.7), the MMU (ch. 7: BAT protection Table 7-10, segment registers Table 7-13, PTEs Table 7-14, key/PP Tables 7-17/7-18, the hash and PTEG address 7.6.1.3-7.6.1.4) |
| YAGCD (Yet Another GameCube Documentation) | Sections listed below |
| WIT (Wiimm's ISO Tools) `src/lib-ciso.h`, v3.01a, GPL-2 | The CISO container layout only (the header and block map comments). No code read or copied beyond the struct comments; WIT is a disc tool, not an emulator |

The manuals, YAGCD and the patent notes are kept in `tools/ref` (gitignored).

### Approved for M2 (2026-10-16)

- **US patents assigned to Nintendo, ArtX or ATI on the Flipper / GameCube graphics system**:
  their body text, figures, equations and register/bit tables only. Appendices or listings that
  reproduce GX/SDK API material (function names, headers, example code) are SDK-derived: skipped,
  never read for semantics, nothing copied. Found through USPTO / Google Patents full text only,
  never via emulator sites, wikis, forums or any third-party commentary. Each patent used is
  recorded below (number, title, assignee, the sections and figures per feature). Where a patent
  and YAGCD disagree, the disagreement is recorded here: the patent for semantics, YAGCD for the
  register layout, unless a commercial title proves otherwise.
- **The public S3TC / DXT1 specifications** (Khronos EXT_texture_compression_s3tc; Microsoft's
  Direct3D DXT documentation) for CMPR textures.
- **The public OpenGL / Direct3D specifications** for the generic meaning of blend factors and
  the 16 logic ops only; GameCube-specific behaviour comes from a patent or YAGCD.
- What neither covers is marked "our choice" here and listed in COMPAT, to be checked against
  title screens.

### Patents and specifications used (mango-sw)

Every patent was read on patents.google.com: its description body, figures and register tables.
Appendices and the GX/SDK API listings that some of them reproduce were skipped. No API name,
code or enum order was taken from them; one search hit whose blend table was written in API names
was not used.

| Patent | Title | Assignee | Used for |
|---|---|---|---|
| US7034828B1 | Recirculating shade tree blender for a graphics system | Nintendo Co., Ltd. | The TEV (FIGS. 10-11 and the description's register tables): the stage operator (lerp, negate, add, bias, scale, clamp), the precisions (a/b/c unsigned 8-bit, d and results s2.8), the compare mode, the input selections, the konst fractions, swap tables, the alpha compare's two functions and their logic |
| US6937245B1 | Graphics system with embedded frame buffer having reconfigurable pixel formats | Nintendo Co., Ltd. | The EFB formats (RGB8/Z24, RGBA6/Z24, RGB565 AA/Z16); the control register (FIG. 15: pixtype, zcmode, ztop); the texture copy register (FIG. 16: src_clamp, color conversion, tex_format 6:3 and its table of formats per source, gamma, the 2:1 mip box filter, clear, interlace, ccv_mode); the display copy register (FIG. 17) |
| US6580430B1 | Method and apparatus for providing improved fog effects in a graphics system | Nintendo Co., Ltd. | Fog: screen z to eye z (a / (b_mag - (Zs >> b_shf)), orthographic a Zs), less c, clamped; the five density functions; the fog color blended over the last stage. Range adjustment: eye z times a factor from ten u4.8 samples, by the quad's distance from a programmable screen-x centre, interpolated linearly |
| US7307638B2 | Method and apparatus for interleaved processing of direct and indirect texture coordinates in a graphics system | Nintendo Co., Ltd. | Indirect textures: the 8/5/4/3-bit triplet, the bias (-128 / +1), the 3x2 offset matrix in -1..+1 with a 2^-32..2^31 scale, the dynamic S/T matrices (s/256, t/256), the direct coordinate's wrap (256..16, 0) and the add with the previous stage. The description body only; its API listing was skipped |
| US7184059B1 | Graphics system with copy out conversions between embedded frame buffer and main memory | Nintendo Co., Ltd. | The copy pipeline: the 7-tap vertical filter, gamma 1.0/1.7/2.2, the Y-scale line lerp, the intensity formats from Y, A8, the 4:2:2 chroma filter |

- **S3TC/DXT1** (Khronos EXT_texture_compression_s3tc): the CMPR block's colors and its
  3-color mode. YAGCD 17.14.1 gives the tile order, the big-endian words and index order (pixel
  0 in the top bits). It disagrees with DXT1 on index 3 in 3-color mode: YAGCD gives (2 c1 + c0)/3
  with alpha 0, and DXT1 gives transparent black. We follow DXT1. The alpha is 0 either way.
- **Direct3D's blend factors** (their generic meaning, and their order as our choice: see below).

**Patent vs YAGCD.** For the TEV color inputs Ch-Eh, YAGCD's table reads ONE, HALF, KONST. The
patent's revB table reads konst, 0.5, 0.25. These are register encodings, so we follow YAGCD
until a title shows otherwise.

### The DSP (2026-10-17)

The DSP's mail and command protocols and the data layouts its microcodes use (AX, the
Zelda/JAudio family, Pikmin's, the task manager, the ARAM size probe and the memory card unlock's
task) were determined by black-box testing and by inspection of how the titles' own code drives
the DSP. No code or tables are copied from a disc; the HLE is written from our own notes, and the
facts it relies on are recorded below. Outside the DSP, the OS, DVD and GX libraries are not a
spec.

**The microcode is never read (2026-10-18, M5-DESIGN question 1).** No DSP instruction-set
reference has passed (the one public description known, duddie's, is hosted in Dolphin's tree),
so M5's audio is built from the protocol and layouts plus mixing arithmetic of our own: right to
the ear, not bit-exact to the hardware. If a title turns out to depend on the exact DSP output
(reading mixed samples back and branching on them), that is reported, not guessed.

### Observing titles (2026-10-16)

Tracing what a title does is allowed, kept to the minimum needed to unblock it: the registers it
polls, the values it waits for, and how it classifies a timing. We never decompile or transcribe
a title's library routines into our code, and we never use them as the spec for a whole
subsystem. In particular, the AX/Zelda microcode side and the GX library's command-building code
are never read to derive DSP HLE or TEV semantics: those come from YAGCD, the patents and our own
reasoning. Nothing is copied from a disc, code or tables. Behaviour determined this way:

- *The memory card, black box (Melee, 2026-10-18):* with a blank card in slot A it reads the EXI
  ID (`00 00`) from field 18. At field 84 it clears the card's status (`89`), reads it (`83 00`),
  and, with the status reading 01h (locked), starts the unlock with a `52` command and four dummy
  bytes and reads 27 bytes: not a block read (YAGCD's addressing has no such offset). With the
  status reading 41h (unlocked) it skips that read, polls the ID every field, and reports the
  card as damaged. So answering "already unlocked" is not enough.
- *The memory card unlock (2026-10-18/19; see "The DSP"):*
  - A `52` command is the command byte and four more, then a number of dummy bytes (4 at first),
    then a read of n bytes. In the plain form the four bytes are YAGCD's block address; in the
    unlock form the first two are the top half of a 32-bit value and the last two are zero.
  - While the status lacks 40h the library sends a challenge read in the plain form, at an
    address taken from the time base (4 KB aligned, near the top of the address space), of a
    random 4-32 bytes; then a read in the unlock form of 20 more than another random count; then
    the two halves of an answer in two unlock-form commands. It then reads the status and fails
    unless bit 40h is set. It never compares what the card returns with anything.
  - The challenge read's four address bytes are bits 29-30, 21-28, 19-20 and 12-18 of the
    challenge (bits 0-11 zero; bit 31 is not sent). The library runs a 32-bit shift register from
    the challenge, 8n + 1 steps to the right for the n bytes the challenge read asked for (the
    feedback is the complement of bits 0, 7, 15 and 23 XORed, entering at bit 30), ORs the next
    feedback bit into bit 31 and reverses the bits. That is the key for the reply's first word;
    each next word's key is 32 steps to the left from the last (the complement of bits 31, 24, 16
    and 8 XORed, entering at bit 1), with the next feedback bit ORed into bit 0. The reply's words
    XORed with these keys: words 0-2 are the 12 bytes it keeps as the card's ID, words 3-4 go to a
    DSP task. What it keeps reaches SRAM's Flash ID for the slot and the header a format writes,
    so a card that answers differently on a later unlock reads as corrupted (the same formatted
    card mounts after a restart only while its locked reply gives the same ID).
  - The DSP task: a 352-byte IRAM image (160h bytes, DSP address 0, init vector 10h) added while
    AX runs. Its init mails FF000000h, then a parameter block (+0 the input, +4 its length 8,
    +8 0, +Ch the output); when it is done the library reads one word from the output, sends its
    two halves to the card, and reads the status. So only the card judges the answer, and the
    DSP's output goes nowhere else.
  - **Hence the DSP program is never read.** Our card accepts any answer, so the task needs no
    arithmetic of the hardware's. It is HLE'd from the interface above only (the two mails, one
    word written to the output pointer, then done), identified by its hash, with the task switch
    it needs (a task added while AX runs). The card's side is in mango-core `card` (6aadb82).
  - *Our card's side (our choices):* it answers the challenge read with zeros and the reply read
    with its ID XORed with the keys it derives from the challenge it received, taking bit 31 as
    0 (it is never sent; a challenge with bit 31 set would give the library a different ID: not
    seen yet, revisit if a late mount fails). The ID is zero for every card. Not from the image:
    a format rewrites the header, and the ID must not change with it.
- *The format (Melee, 2026-10-18, black box):* it sends `81 01` (not in YAGCD), erases a sector,
  and then waits for the channel's EXI interrupt rather than polling the status; without one it
  reports the card could not be formatted. Our card: `81 xx` bit 0 enables an interrupt raised
  when an erase or write completes (862619f). The format then writes SRAM's slot A Flash ID
  (14h-1Fh) and the byte at 3Ah; SRAM is battery backed (YAGCD 10.5), so the frontend keeps one
  console-wide `sram.bin` (2026-10-19).
- The AI sample counter runs at 48 kHz whatever AFR says (an interval of one 32 kHz sample fails a
  title's calibration); the DSP greets a boot task with DCD10000h and raises DSPINT (a title's
  DSP interrupt handler waits for that mail).
- TFBL/BFBL are written without bit 28 at addresses that are 32-byte but not 512-byte aligned
  (004EEA80h, 00584A80h). YAGCD says bits 9-23 there; we read bits 5-23.
- The GX FIFO's end registers (PI 0C003010h, CP 24h/26h) hold the buffer's last word (base +
  size - 4). The buffer runs to the end of that 32-byte line.
- The audio DMA is started by a read-modify-write of DSP 5036h (length, then the play bit), so
  5030h/5032h/5036h read back as written.
- Wind Waker's microcode (FNV-1a 64 1997EE43D0E09515h): after its task greeting, its init
  callback polls the CPU mailbox for one more mail and does not check it. Its mail callback
  expects the high half F355h and treats (low & FF00h) = FF00h as a non-reply. Our HLE posts
  F355FF00h after the greeting for that microcode.
- The ARAM size: a title's allocator asserts when the ARAM driver records 8 MB of ARAM in lowmem
  0D0h. The boot runs a size probe (AR_SIZE 43h, 64h, 61h, then 49h, with 32-byte DMAs at 0,
  2 MB, 200h, 16 MB and 4 MB); with nothing past 16 MB the probe reports 32 MB instead. See
  "The ARAM size probe" below.
- The texture copy's tex_format code sits in BP 52h bits 4-6, with bit 3 as its top bit: copies
  01023Bh and 010263h (2:1, 320 texels) carry strides of 2560 and 5120 bytes per tile row, which
  only fit RG8 and RGBA8 that way. US6937245B1 gives the field as 6:3 without the bit order; its
  value table is unchanged.
- Fog range adjustment is in BP E8h and E9h-EDh. E8h is 000696h when enabled and 000156h
  otherwise, so the centre (bits 0-9) is 320 biased by 342 like screen x, and bit 10 is the
  enable. E9h-EDh hold two 12-bit samples each, low first (104h, 104h, 10Eh, ... 154h), which
  makes US6580430B1's ten u4.8 samples. YAGCD lists ECh/EDh only as guesses.
- *The CP breakpoint (2026-10-19; a title's CP register accesses, PCs and values, logged by a
  probe):* YAGCD 5.1 gives SR bit 4 "BP interrupt", CR bit 5 "bp enable", CR bit 1 "cp irq enable
  (?)" and the bp pointer at 3Ch/3Eh. Metroid Prime writes bp to its write pointer rounded down
  to 32 bytes, sets CR 37h (read, bit 1, overflow irq, link, bp), and reads SR. With SR bit 4
  never set it waits forever; with bit 4 set and the CP interrupt raised once the read pointer
  reaches bp, it reads SR, writes CR 17h (bp enable cleared) and goes on. Our model (gx): with
  bit 5 set the GP stops reading at bp and sets SR bit 4; the CP interrupt is SR bit 4 with CR
  bit 1; clearing bit 5 or bit 1 clears SR bit 4. Our gather pipe writes each store at once
  rather than in 32-byte bursts, so a read pointer inside the burst at bp counts as there.
- *An apploader that stores through r13 (Pikmin's and Luigi's Mansion's, "2001/08/09"):* its Init
  takes a DSI on a store (SRR0 81200874h, DAR = r13 - 7FF4h, DSISR a store) with r13 as the boot
  left it, so on hardware it relies on the IPL's small-data base still being in r13. That value is
  not public. Our choice: the boot calls the apploader with r13 = 81400000h, memory nothing uses
  during boot (the DOL loads low, the FST high, our boot stack and traps sit below 81300100h).
  `images.rs`'s `an_apploader_may_store_through_r13` covers it.
- *The instruction cache (M6, F-Zero GX at field 231):* a program the title runs clears memory a
  32-byte line at a time, including the line its own clear loop is fetched from. On the hardware
  the loop runs to the end; why comes from the Gekko manual alone (3.3, 3.4.1.4, 3.4.2.6, 3.5.4).
  Design: `docs/M6-ICACHE.md`.

### Decoding title instructions (2026-10-21)

Decoding a title's executed opcodes, even from a runtime trace, counts as reading its code: game
code and linked SDK code cannot be told apart. Runtime observation stays allowed: PCs as
locations (where execution is or returns to, loops, counts, a label on a data access), memory
values, bus and FIFO traffic, and a register snapshot at one point. **Narrowed 2026-10-28:**
recording registers per executed instruction on title code, or naming the instruction or our
handler at a title PC, rebuilds what the instructions do and is not allowed; our own test
programs are exempt. For the CPU engines this means:
- **JIT_CHECK.** Comparing our interpreter and the JIT on a title is our code executing it, not
  reading it. A mismatch report gives the block's PC, its length and the register and memory
  differences, never the block's instructions.
- **The narrow exception, for fixing our codegen.** We may single-step the block in both engines
  and report the first guest PC where they diverge plus the name of our handler that ran there.
  - That is used only to fix our handler, and never written down as a description of the
    title's logic.
  - **Its output stays in local logs.** The divergent PC and the handler name are for fixing our
    JIT only. They never go into committed docs, notes or commit messages; a fix is described by
    our handler and our own test.
  - The mismatch log is not committed.
  - Opcode words may be shown only behind an opt-in that refuses everything but our own
    programs. mango-jit has no such opt-in: it never prints them.
- **Profiles.** `cpucost hist` counts PCs and finds loops by the PC's backward jumps, reading
  no words; `split` times the tick, the fetch translation, the GX FIFO and exceptions only, with
  no split by kind of instruction; `IDLE` is retired (Exposures, 2026-10-28). An instruction
  mix, where M6 needs one, comes from our own test programs.

### AX

What each command and field makes the DSP do is our own choice, listed under "Our own choices".

- *The frame:* one command list per 5 ms (160 samples at 32 kHz, AICR 46h). The list mailed
  (BABE0180h, then its address) is one of two 300h-byte lists, built the frame before. The output
  goes to two 280h-byte audio DMA buffers, played in turn.
- *The list:* big-endian 16-bit command ids, each followed by 16-bit halves of 32-bit addresses:
  00h + a 36h-byte block; 07h (output mode 0) or 11h (modes 1 and 4) + a 280h-byte buffer the CPU
  only zeroes at init; 02h + the first parameter block; 03h; 04h + two AUX A buffers if an AUX A
  callback is set; 05h (10h in mode 4) + two AUX B buffers; 0Eh + that buffer + the output DMA
  buffer; 0Fh, the end.
- *Parameter blocks:* 64 of C0h bytes, linked by PB+00h (0 ends the chain), PB+04h their own
  address. The CPU keeps a shadow of each and copies changed fields to RAM before each list, by a
  dirty mask. It reads back from RAM, after the DSP: PB+0Eh, PB+64h, PB+7Ah (unless it is writing
  them), and PB+52h..62h when a voice stops.
- *Fields:* 0Ch mixer flags (bit 0 if PB+1Ah/1Eh, bit 1 if 22h/26h, bit 2 if 2Ah/2Eh/32h, bit 3
  if any odd halfword of 12h..35h); 0Eh state (1 started, 0 finished); 12h..35h nine (volume,
  delta) pairs, the game filling main L/R, AUX A L/R, AUX B L/R; 36h..42h an ITD block with a
  40h-byte area, values 0..31; 52h..62h nine signed values summed into the click-removal block;
  64h volume and 66h its delta, the game passing (target - current) / 160 clamped; 6Eh loop flag;
  70h format (0, 0Ah, 19h; for the last two the coefficients are zeroed and 9Eh set to 0800h or
  0100h); 72h loop, 76h end, 7Ah current address (32-bit); 7Eh..9Dh 16 coefficients, 9Eh gain,
  A0h predictor/scale, A2h/A4h history; A6h a 16.16 ratio (float x 65536, at most 40000h);
  AAh..B2h zeroed by the CPU; B4h..B8h loop predictor/scale and history.
- *Addresses* of ADPCM samples are in nibbles: every bank start is 16n+2 (an 8-byte frame is 16
  nibbles, the first two its header byte), and streaming builds (byte base << 1) + 2.
- *Click removal:* the 00h block is nine (32-bit value, 16-bit delta) entries, fed from PB+52h,
  58h, 5Eh, 54h, 5Ah, 60h, 56h, 5Ch, 62h in that order; each frame an entry gets {A, -n} with
  n = A / 160 (toward zero, at most 20) and A drops by 160 n.
- *AUX:* A and B each three rotating buffers of 780h bytes (three channels of 280h). The list
  names the buffer the DSP fills (the send) and, two frames later, the same buffer after the
  CPU's callback has processed it in place (the return).
- *F-Zero GX's revision* (microcode 78b0d72937588197, 1F20h bytes, never read): the same task
  manager, lists (BABE0180h and an address; two 300h lists, ending at 0Fh), five ms frames into
  two 280h output buffers, AUX buffers of 780h, and PB fields 08h-B8h as above. Different: PBs of
  ECh bytes, still linked by +0; mixer flags a bit a channel (main L/R/S 1/2/4, AUX A
  10h/20h/80h, AUX B 200h/400h/1000h, and 4000h); command 12h each frame (8000h, 000Ah, a table's
  address; inference: a limiter); 13h with six AUX addresses in a mode it does not use here; a
  setter for PB+08h/0Ah (inference: 2 = no resampling). Without our answer it stalled: its audio
  shutdown waits for the yield that our HLE never sent an unknown microcode.
- *Metroid Prime* (Melee's microcode, 22f550c4a656ede8, never read): a newer library with
  submixes ("studios", 188-byte structs). Its lists add commands Melee's never use: 06h and an
  address (the studio's main mix out to a 780h buffer, three channels of 280h, which the CPU only
  clears and flushes; read back by the DSP: inference), 09h and an address (such a buffer added
  to the final mix), 01h with an address and three volumes (v << 8 | v << 1 from a byte: one
  studio fed into another a frame late, inference), and 0Dh with an address and a length (the
  list goes on in another 180h chunk). A live list: 00h, 10h, 06h, 11h, 09h, 0Eh, 0Fh.

### The DSP task manager

- *Its DSP interrupt handler* (the current task's state at +0, its callbacks at +28h init, +2Ch
  resume, +30h done, +34h request, the next task at +38h): from the DSP, DCD10000h runs the init
  callback and DCD10001h the resume callback (state 1); DCD10002h is a yield and DCD10003h a
  finish (it runs the done callback first; a task flagged 2 at +8 has its yields taken as
  finishes); DCD10004h runs the request callback. To a yield or a finish it answers CDD10003h
  (carry on: the same task again, the resume callback), CDD10001h (switch) or CDD10002h (nothing
  left: state 3).
- *A switch* (after CDD10001h): ten mails: the outgoing task's three save-area words (+18h, +1Ch,
  +20h; zeros when it finished), the incoming task's IRAM main-memory address, length and DSP
  address (+0Ch, +10h, +14h), then, for a task never run, its init vector (+24h) and three zeros,
  else its resume vector (+26h) and its save area.
- *Adding a task* queues it; a running task gives the manager its turn only by a yield or a
  finish.
- *The memory card unlock task* (Melee): IRAM 160h bytes, DSP address 0, init vector 10h; its init
  mails FF000000h, then a parameter block (+0 the input, +4 its length 8, +8 0, +Ch the output);
  done reads one word at the output; no resume callback. With a blank card the switch to it comes
  at field 85; the FNV-1a 64 of its IRAM image is then 58820DFB800FFF2Ah (only its first bytes are
  zero: checked by counting nonzero bytes, never decoded). The HLE knows the task by that hash
  together with its shape (2026-10-18): IRAM length 160h, DSP address 0, init vector 10h; it
  answers only FF000000h followed by a parameter block. Anything else is an unknown task: logged,
  silent.

### Zelda

The microcode (Wind Waker's, 1D20h bytes) is never read. Inferences are marked.

- *Commands* (the word count, PIINT, then at least one word even for a count of 0): 81h (once: 64
  voices of 180h bytes, two static addresses, four effect blocks); 8Dh (once: a 2400h-byte area
  the CPU never reads; meaning not known); 82h (each frame: sub-frame count 7, a 4.12 gain set
  from a float, two 16-bit planes 460h apart in one of three mix buffers); 00h-03h (each
  sub-frame: group k and a mask, bit 15-j for voice 16k+j active).
- *The frame cycle:* a request F355FFxxh from the DSP posts a message; the seventh of a frame
  starts the next frame, the others a sub-frame update (which invalidates the voice array, so
  the DSP writes it back). So 560 samples a frame (17.5 ms at 32 kHz) in seven sub-frames of 80.
  The CPU interleaves the two planes (the one at +460h first in each pair) into the 8C0h audio DMA
  buffer itself; the DSP never writes the DMA buffer. An underrun holds the last sample.
- *Voice blocks* (180h each): +0 active; +2 set by the DSP at a voice's end (inference: the CPU
  only clears it and then runs the end callback); +4 a 4.12 pitch (inference); +10h six sends of
  8 bytes (bus, target, current volume, a byte); +50h..+58h a direct volume path; +64h, +100h per
  format; +102h loop flag; +104h/+106h history at the loop; +110h loop start, +114h loop end,
  +118h address, +11Ch length; +120h eight and +148h four coefficients (identity by default). Bus
  ids map to 0D00h, 0D60h, 0DC0h, 0E20h, 0E80h, 0EE0h, 0CA0h, 0F40h, 0FA0h, 0B00h, 09A0h
  (inference: the DSP's own bus addresses).
- *Effect blocks* (20h each): enable, a length N, a main-RAM buffer of N x A0h bytes (80 samples a
  unit), two (bus, gain) pairs, eight coefficients (inference: delay lines).
- *At field 1500* (the title): two voices play, a stereo pair, one sent to bus 0D00h and one to
  0D60h at 5676 (the targets of sends 0 and 1), pitch 160Ch, their samples in main RAM.

### Pikmin

The microcode it uploads (1A00h bytes) is never read. Inferences are marked.

- *Boot:* it waits for 8071FEEDh, then sends the five boot pairs, then reads one mail and ignores
  its value. The first command is 80000000h.
- *Commands* (no count, so the opcode gives the length; nothing is sent while either mailbox is
  full; the reply is the first mail that is not 88881357h, which it reports as "DSP now in
  framework"): 81000040h and four words (64 voices of 180h, a 400h-byte table, a 40h-byte table of
  16 pairs, four 20h effect blocks: the same order as Wind Waker's); 82h with the sub-frame count
  7, a 4.12 gain and two planes 460h apart; 8B000008h and a parameter block (the memory card
  unlock; its callback reads the output word); 8C000008h (built, never queued).
- *The frame cycle* (driven by the CPU): a frame starts with 82h, then a plain 0 mail (after a
  voice update that invalidates the voice array); each DSPINT (its handler reads no mail) posts a
  message, and the audio thread sends the next 0 until seven, then starts the next frame if one
  of its three buffers is free. A DSPINT with no frame under way ends the audio thread. The
  planes are interleaved by the CPU, the one at +460h first in each pair.
- *Voice blocks*: Wind Waker's layout (+0 active, +2 the DSP's end flag, +4 pitch, +10h six sends,
  +100h format, +102h loop, +110h/+114h/+118h). Formats: 09h, 05h (inference: 2-bit ADPCM, 5-byte
  frames), 08h, 10h, and 21h for its stream.
- *Luigi's Mansion* (its microcode 17E0h bytes, never read): the same library relocated, the
  same command lengths, 82h values, voice blocks (64 x 180h) and format and bus tables; no 8Ch.
  Its DSPINT handler is installed only after the 80h and 81h replies while the DSP interrupt is
  already unmasked, and an unhandled one stays asserted: so a greeting with DSPINT stalls it (as
  Pikmin would).

### Levels (Wind Waker, Pikmin and Luigi's Mansion, 2026-10-19)

- The 82h gain is a float times 4096. Wind Waker passes 5.999 (its setter asserts 0 to 8.0);
  Pikmin and Luigi's Mansion pass 2.0.
- A send's volume is a float level clamped to [0, 1] times a send scale of a float times 16384
  (Wind Waker 16383.5): 1.0, 1.1 and 0.9. Pikmin's stream gets 7FFFh. No division by the voice
  count and no CPU-side master.
- The planes reach the DMA buffer unchanged; the post-effect hooks are null in these runs.
- Our reading (Our choices: "Zelda's levels"): 7FFFh = 1.0 per send, 4096 = 1.0 for the gain,
  one clamp at the 16-bit planes.

### The ARAM size probe

With AR_SIZE's low bits at 4 the ARAM driver writes one pattern at 0, 2 MB, 200h, 16 MB and 4 MB,
then a second pattern at 0, and reads back 0 (which must match), then 2 MB, 16 MB, 200h and 4 MB.
The first of those to match gives 2, 4, 8 or 16 MB of internal ARAM; none gives 32 MB. The code
(0-4) goes into AR_SIZE's low bits. The same test then runs above that size for an expansion; no
match at its base means none. The size goes to lowmem 0D0h. So a retail 16 MB part, in code 4,
aliases 4 MB onto 0 but keeps 2 MB, 16 MB and 200h apart. Our choice, the simplest decoding
consistent with the probe: code 4 decodes a 32 MB space without address bit 22 (bits 23-24 reach
the part's top two lines), and the other codes address the 16 MB directly, with nothing above it
(reads 0, writes dropped). `dsp`'s `melees_aram_probe_finds_16_mb` replays the probe.

### YAGCD sections used

- **4.1** the memory map (RAM, the hardware register blocks).
- **4.2.1** the low-memory globals the boot sets (disc ID, boot magic 0D15EA5Eh, version, memory
  size, console type, TV mode, simulated memory size, bi2 address, the bus and CPU clocks).
- **4.2.2** the exception vectors and the 1800h-2FFFh range (unused by the OS: our mailbox).
- **4.2.4.1** 80003100h as the usual start of a program; 81200000h the apploader's load address.
- **5.3** the VI registers: VTR, DCR, HTR0/1, VTO/VTE, BBEI/BBOI, TFBL/BFBL (incl. bit 28), DPV/DPH,
  DI0-DI3, HSW, HSR, FCT0-6, VICLK, and the NTSC defaults hello writes.
- **5.4** the PI's INTSR/INTMR bits.
- **5.6** the DSP interface: the mailboxes, AI DSP CSR, the AR_DMA and audio DMA registers, the
  reset and boot-task operations.
- **5.7** the DI registers, the drive commands and the error codes.
- **5.1** the CP registers; **5.2** the PE registers (interrupt status, token); **5.4.1.1** the
  write-gather pipe and the FIFO; **5.10** the AI registers; **5.11.1-5.11.2** the BP register
  map (draw done, tokens, copy, SS_MASK) and the CP-internal registers (VCD, VAT, arrays);
  **5.11.5** the GP packet formats (opcodes, draw commands, display lists, BP/CP/XF loads,
  indexed XF loads).
- **5.8** the SI registers; **9.1-9.2** the Joy-bus IDs and the standard controller's
  commands and poll format.
- **5.9** the EXI registers and operations; **10.1-10.5** the EXI device list, the device ID
  command, the mask ROM, RTC and SRAM (layout and checksums).
- **13.1-13.4** the disc header, bi2.bin, the apploader header, the FST. 13.1's DVD magic word,
  C2339F3Dh at 1Ch, is how Mango tells a GameCube image (`disc::DVD_MAGIC`), and the
  library probe's signature (ffi-v1.7.md, part 2 item 7; the fruit-basket repository's
  DISC-PROBE.md): in a CISO it is at 1Ch of the first stored block, at 8000h after the header
  (WIT's layout, above).
- **14.2** the DOL header.
- **5.7.1, 5.7.3.10** (2026-10-19) the audio stream commands: E1h (position >> 2, length), E2h
  (a status read back), E4h (00h disable, 01h enable); **5.10** the AI: PSTAT, AFR (the stream's
  32 or 48 kHz, converted to 48 kHz), AIVR (left in bits 0-7, right in 8-15, FFh full);
  **18** (glossary) that the AI plays "DVD ADPCM streaming sound".
- **10.3** (2026-10-19) the mask ROM's maps: the fonts' offsets and room (SJIS 1AFF00h, 4D000h;
  ANSI 1FCF00h, 3000h); **10.3.6.2** the ANSI font's texture format (I4) and its character order
  (its sheet size and grid did not fit the buffer titles give the font: see the substitute IPL
  font); **16.1** Yay0 (the header, the decoder's code: the mask words, the link table's 12-bit
  distance and 4-bit length with the 18 + byte escape, the byte stream); **16.1.3** the font
  data's header fields.
- **17.1** YCbYCr in the XFB (the RGB -> YCbCr matrix; the VI uses its exact inverse, the
  display copy the matrix itself).
- **5.11.1** (M2) the BP registers mango-sw draws with: GEN_MODE, the scissor and its offset,
  SU_LPSIZE, RAS1_TREF, SU_SSIZE/TSIZE, PE_ZMODE, PE_CMODE0/1, PE_CONTROL, the copy registers
  49h-52h, TX_LOADTLUT0/1, TX_SETMODE0/1, TX_SETIMAGE0-3, TX_SETTLUT, TEV_COLOR_ENV/ALPHA_ENV,
  TEV_REGISTER, TEV_ALPHAFUNC, TEV_KSEL; **5.11.3-5.11.4** XF memory (matrices, normal matrices,
  dual-texture matrices, lights) and registers (colors, channel controls, matrix indices,
  viewport, projection, texgen, dual texgen).
- **17.2-17.14** the texel formats (RGB565, RGB5A1, RGB4A3, RGBA8), the 32-byte tile rule and
  CMPR's tile and block order.
- **18.2.3** the apploader's interface (entry -> Init/Main/Close; Main's read requests; Close
  returns the entry point). YAGCD's text there is a reconstruction of a retail apploader; we used
  only the calling convention, and our own apploader is our own code.

## Our own choices and inferences (each revisited if a title disagrees)

- **PVR** = 00080100h (the manual's early-hardware version, its first revision level).
- **IPL state**: IBAT0/DBAT0 map 80000000h cached and DBAT1 C0000000h uncached onto the first
  256 MB (PEM 7.4 encodings); MSR = FP|ME|IR|DR|RI at the apploader and at the game's entry.
- **Trampolines**: guest calls into the apploader return to 81300000h; its report callback is
  81300010h; bi2.bin is placed at 81300100h (YAGCD only says "the address in 800000F4h").
- **HID0 at boot**: ICE | DCE, both L1 caches on (the IPL's own value is not public; a game
  expects working caches, and dcbz faults without DCE).
- **Alignment exceptions** are the Gekko manual 4.5.6 list: FP and psq type-0 operands not
  word-aligned, lmw/stmw/lwarx/stwcx. not word-aligned, dcbz/dcbz_l with DCE off or on a W or I
  page, multiple/string in little-endian mode. The note on psq ("an alignment exception when
  GQR[LD_TYPE] or [ST_TYPE] are 0 and not when 4-7") is read as applying to misaligned accesses;
  reserved types 1-3 are treated as 0. DSISR per PEM Table 6-12 (checked against Table 6-13's
  codes). Not modelled yet: a misaligned string crossing a 4 KB boundary (Gekko manual
  2.3.4.3.8), eciwx/ecowx (not implemented at all).
- **The system call vector at boot** (80000C00h), our own code, is `isync; rfi`: it returns at
  once. A retail apploader takes a System Call exception at boot (observed: the PC reaches C00h,
  SRR0 just past the call), so it expects a handler there. The IPL's handler is not public. The
  game's OS installs its own vectors later.
- **EXI** (`exi.rs`): transfers complete at once, inside the write that starts them. The IPL chip
  (channel 0, device 1) maps the RTC at 800000h, SRAM at 800004h and the UART at 800400h in its
  command's byte address (YAGCD 10.1-10.5); the mask ROM reads as zeros (no IPL) but for the
  substitute font. The RTC starts at 2026-10-16 00:00 (845510400 s since 2000) and advances with
  emulated time, for deterministic runs. SRAM powers on zeroed except flags = 2Ch (YAGCD's bits
  3 and 5, stereo), English, with valid checksums. UART writes are kept as a log. Serial port 1
  and AD16 are absent (absent devices read zeros).
- **DSP interface** (`dsp/mod.rs`): a reset completes at once and keeps HALT as written; once the
  DSP runs (out of reset, HALT clear) the HLE sends one mail, 8071FEEDh (Pikmin's and Luigi's
  Mansion's DSP boot compares the first mail with it and gives up otherwise; Melee only waits for
  a mail; until 2026-10-18 ours was 80000000h, and those two titles never booted their audio
  task). Mail delivery raises no interrupt. ARAM DMA completes at once and raises ARINT. Audio
  DMA blocks last as long as they play at the AICR rate, 4 bytes a sample, then raise AIDINT and
  restart from the latched address. Boot-task mails (YAGCD 5.6.2.4) are recorded and the IRAM
  image hashed (FNV-1a 64); a started task sends DCD10000h with DSPINT, the value a title's DSP
  interrupt handler compares against before calling the task's init callback.
- **AR_MODE** (CC005016h) reads with bit 0 set ("ARAM ready"): Wind Waker's ARAM init waits
  for that bit; YAGCD names the register but gives no bits.
- **DI** (`di.rs`): a command completes after 50 us plus its length at 3 MB/s (deterministic; a
  load takes about as long as on the drive). Inquiry replies with 20h zero bytes; DICFG reads 0;
  the cover is always closed. Error codes are YAGCD 5.7.3.5.1's (invalid command 052000h, out of
  range 052100h, no disc 03023A00h).
- **SI** (`si.rs`): COM transfers complete at once; polling happens once at the start of every
  field for each enabled channel (SIPOLL's X/Y spacing is not modelled). Port 1 holds a
  standard controller (ID 0900h, status 0; origins: sticks at 80h, triggers and buttons 0);
  ports 2-4 are empty (no-response error, ERRSTAT/ERRLATCH in the input buffer). SISR's RDST is
  read as 1 = new data (YAGCD's two descriptions of it disagree; the RDSTINT text fixes it).
- **AI** (`ai.rs`): the sample counter counts output stereo samples, always at 48 kHz (AFR sets
  only the streaming input's rate; YAGCD 5.10 says the SRC converts it to 48 kHz), while PSTAT
  is set, and raises AIINT on reaching AIIT. A title's AI calibration rejects a 32 kHz count (it
  retries forever), which supports this reading.
- **The GX front end** (`gx/`): the CP executes commands at once, so it reads as idle and the
  read pointer catches the write pointer after every gather-pipe write. The PI and CP FIFO ends
  are exclusive (both sides wrap there). One vertex descriptor (YAGCD lists VCD_LO/HI at
  50h-57h/60h-67h; we read those as aliases). 4-, 5- and 6-bit color channels expand to 8 bits
  by replicating their top bits. Unknown opcodes are skipped a byte at a time and recorded.
- **The GX FIFO's gather pipe** takes writes to 0C008000h-0C008007h (a 64-bit store's second
  word lands at 0C008004h).
- **Console type** 3 ("the latest production board", YAGCD 4.2.1.1.2).
- **divw/divwu overflow results** (x/0, and 80000000h/-1 for divw; undefined in the PEM): divwu
  gives 0; divw gives the sign fill (FFFFFFFFh for a negative dividend, else 0). CR0's LT/GT/EQ
  then follow that value. The defined part, OE=1 setting OV and SO and Rc=1 copying SO into CR0,
  is tested (`cpu/tests.rs`, `divide_overflow_sets_ov_and_so`). Chosen by us, not inferred from
  any emulator.
- **The FPU's undefined values** (`cpu/fpu.rs`):
  - fctiw/fctiwz and mffs put FFF80000h in frD's high word (PEM: "undefined").
  - A single-precision or paired-single result that carries a NaN operand clears that NaN's low
    29 fraction bits (PEM 3.3.4: single results have them zero).
  - In paired-single mode (HID2[PSE]) a double-precision instruction leaves ps1 alone; frsp and
    the single-precision instructions copy ps0 into ps1 (Gekko manual 2.2 for the latter).
  - fres/frsqrte/ps_res/ps_rsqrte return the correctly rounded value with the fraction truncated
    to 12 bits (inside the manuals' 1/4096 bound), FR and FI cleared. The hardware's own table is
    not public; a title that depends on the exact bits is a COMPAT entry.
  - A paired-single instruction where either half raises an enabled invalid or zero-divide
    exception writes neither half.
  - psq_st: NaN and +infinity quantize to the positive limit, -infinity to the negative; values
    round toward zero and clamp (Gekko manual 2.3.4.3.12 gives the clamp, not the NaN case).
- **No TLB model**: every access no BAT maps searches the hashed page table, so tlbie/tlbsync
  are no-ops and a PTE change is visible at once. R is set on every PTE hit, even one refused by
  protection (the Gekko manual 5.4.1.1 allows it); C only on a permitted store (5.4.1.2).
- **The locked cache** is a 16 KB window at physical E0000000h, every line present (no tags).
  dcbz_l outside it zeroes the RAM line. Its DMA (Gekko manual 9.3) completes a command at once,
  inside the mtspr DMAL: the queue (HID2[DMAQL]) is always empty, and a flush has nothing to
  discard. A line outside the window is a look-up miss (HID2[DCMERR]); the machine check its
  enable bit asks for is not raised yet. DMA timing waits for a title that needs it.
- **stfs below the single range** (exponent < 874, "undefined" in the PEM): the same bit selection
  as the no-denormalization case.
- **VI scan-out**: HSW (0x48) read as the picture width in 16-pixel units (bits 8-14) and the field
  line stride in 32-byte units (bits 0-7), inferred from YAGCD's default value 2850h (640 pixels;
  2560 bytes = two interleaved lines). YAGCD's prose for this register does not fit its own
  default value.
- **VI timing**: a line is 2 x HTR0.HLW pixel clocks at 13.5 MHz (36 CPU cycles each: NTSC 30888
  cycles); 525 lines a frame (625 PAL); DPV frame-based from 1.
- **The mailbox** at 1800h (`mango-core/src/tty.rs`) is our convention, not hardware.
- **mango-sw (M2)**, each to be checked against titles and listed in COMPAT:
  - **Transform:** the normal matrix row = the position matrix row, mod 32. Lighting is
    color x diffuse x attenuation per light: the (a0 + a1 x + a2 x^2) / (k0 + k1 d + k2 d^2)
    form over YAGCD's A0-A2/K0-K2 words, with x = -L.Ldir and d = distance for spot lights, and
    x = d = N.H for specular. The emboss texgen passes its source coordinate through.
  - **Rasterizer:** pixel centres at +0.5 with a top-left rule. Clipping is near-plane only.
    REJECT_EN 1 culls negative screen area (y down), 2 positive. Lines and points are
    screen-aligned quads, their widths in sixths of a pixel. Texture coordinates are scaled by
    SU_SSIZE/TSIZE + 1. The LOD is log2 of the larger texel step across x or y. Mip levels follow
    the base, each rounded up to whole tiles.
  - **TEV:** c weights as c + (c >> 7) out of 256, and the lerp is rounded. a, b and c take a
    register's low 8 bits. The konst fractions are 255, 223, 191, 159, 128, 96, 64, 32. A
    disabled texture reads as white. The pixel is the last stage's output. The ras channel IDs
    0/2/4 are color 0, 1/3/5 are color 1, and 6/7 are zero. Swap table n is TEV_KSEL 2n (R, G)
    and 2n+1 (B, A). TEV_REGISTER n is register n (0 = PREV), and its type bit 23 = konst.
    Packed compares (R8/GR16/BGR24) take R in the low byte. In compare mode the alpha compares
    alpha. Fog's a and c (s11e8) are read as a float's sign, 8-bit exponent and top 11
    mantissa bits; the blend is (1 - f) c + f fog. Indirect textures: see `mango-sw/src/ind.rs`
    for the choices: (s, t, u) = the texel's (A, B, G), the low bits for narrow formats,
    elements s0.10, the scale exponent less 32, the row order, and 2^-SS coordinate scaling.
    Fog range adjustment: the patent gives no sample spacing, so samples are 32 pixels apart
    (ten span half a 640-wide screen). The distance is from the quad's centre (x | 1), we
    interpolate between samples and hold the last one past the end, and the factor multiplies
    eye z before c is subtracted. Not modelled yet: bump alpha, z textures.
  - **Textures:** tiles by YAGCD's 32-byte rule (4-bit 8x8, 8-bit 8x4, 16-bit 4x4), with RGBA8
    as two 32-byte halves, AR then GB. 4-bit texels are high nibble first. IA4 is alpha high;
    IA8 and the 16-bit copy formats put alpha first. The intensity formats' alpha is the
    intensity. RGB5A3 = YAGCD's RGB5A1 (bit 15 set) or RGB4A3 (clear). TLUT offsets (load and
    use) are in 512-byte units of a 512 KB TLUT memory, and loads are counted in 32-byte lines.
    Preloaded (TMEM) textures are not modelled: maps read RAM at their base.
  - **Pixel engine:** the blend factors are in Direct3D's order: zero, one, the other side's
    color, its inverse, source alpha, its inverse, destination alpha, its inverse. BLENDOP
    gives destination minus source. Blending takes precedence over the logic op, which follows
    YAGCD's list. An RGB8 EFB reads alpha 255. There is no dithering; Z is kept at 24 bits in
    every format; the AA format is one sample per pixel.
  - **Harness input:** `--press FIELD:BUTTONS[:LEN]` holds port 1's buttons (YAGCD 9.2.2's
    bits) for whole fields. It is a test convenience, not hardware.
  - **The host's controllers (mango-frontend `input`):** a stick's full reach is +-96 about
    128, YAGCD 9.2.2's ~32..~224; y grows upward (YAGCD names no direction: our choice, to
    revisit if a title's menus disagree). A trigger reads 0 released and 224 fully down (YAGCD's
    ~224); a digital L or R reads its trigger fully down, as a real one does at its click. The
    host's click point is gilrs's press threshold for LT2/RT2.
  - **Memory card files:** one card per region, named by the game code's region letter (YAGCD
    18.3.1): `USA-A.raw` for E and anything unknown, `EUR-A.raw` for P, `JPN-A.raw` for J, a raw
    16 MB image. Slot B is empty.
  - **Copies:** BP 4Ah holds width-1 and height-1. BP 4Dh is the destination stride in 32-byte
    units. The copy filter is seven 6-bit coefficients (BP 53h bits 0/6/12/18, BP 54h bits
    0/6/12), applied as the line above (W0+W1), the line (W2-W4) and the line below (W5+W6), over
    64. Y scale: out lines = h x 256 / BP 4Eh. Gamma is out = in^(1/g). The XFB is written with
    YAGCD 17.1's forward matrix. ccv auto converts RGB to Y for tex_format 0-3. The clear writes
    color and Z regardless of the update masks. Interlaced copies are written as progressive.

- **Audio (M5)** (`audio.rs`, `dsp/adpcm.rs`):
  - **ADPCM** is YAGCD 15.34.7's formula (8-byte frames, 14 samples, header bits 4-6 the
    coefficient pair, bits 0-3 the exponent) in integers: 5.11 products summed with the sample
    shifted by the exponent and by 11, rounded half up, clamped to 16 bits. Within a byte the high
    nibble comes first. YAGCD gives the formula in floating point and says neither.
  - **32 to 48 kHz** is a Catmull-Rom cubic over the four nearest inputs at the exact 2:3
    phases (weights over 27: 0/27/0/0, -2/21/9/-1, -1/9/21/-2), rounded to nearest, clamped:
    integer arithmetic, so the output is the same on every host and DC passes exactly.

  - **AX HLE** (`dsp/ax.rs`): a list runs when its address arrives and is answered at once.
    Command 00h adds each entry's ramp (value + delta x i) to its bus; 07h/11h are ignored (our
    mix is internal); 02h names the first PB and 03h mixes the chain; 04h/05h/10h write the AUX
    bus (three channels of 160 32-bit samples) to the send buffer and add the return buffer into
    main; 0Eh writes main L/R (surround folded in at half), clamped, as 16-bit stereo into the
    output buffer; 0Fh ends; anything else stops the list and is logged once. Buses are main,
    AUX A, AUX B by left, right, surround, at 16-bit scale. Per voice and sample: the source is
    resampled by the 16.16 ratio (Catmull-Rom over the last four samples; the fraction and those
    samples are kept in PB+AAh..B2h), times the volume (8000h = 1.0) and each bus's volume
    (8000h = 1.0), each ramped by its delta per sample. ADPCM reads the frame header at nibbles 0
    and 1 of each frame; the end address is the last sample played; a loop reloads B4h..B8h for
    ADPCM. Formats 0Ah and 19h are read as 16-bit and 8-bit PCM addressed in samples, gain unused.
    Written back: state (0 at the end), volume, mix volumes, current address, predictor/scale,
    history, and PB+52h.. as the last value each bus got. The ITD block is not modelled.

  - **Task switching** (`dsp/mod.rs`): an AX list ends at a yield (DCD10002h), the only way the
    task manager gets a turn (the hardware's AX yield points are not known: the microcode is not
    read). After a switch's ten mails, a task whose save area is all zeros is new and greets
    (DCD10000h); any other resumes (DCD10001h). Only a mail the manager owes (after our yield or
    finish) is read as its answer.
  - **The card unlock task** (known by its hash and shape): FF000000h, then the parameter
    block; the HLE writes 0 to the output word (our card accepts any answer) and finishes
    (DCD10003h). With it Melee unlocks a blank card and offers to format it.

  - **Zelda's frame cycle** (`dsp/zelda.rs`): the four group words render a sub-frame when
    group 3 arrives (80 samples into each plane at its place in the frame); 80 samples later at
    the audio DMA's rate the DSP asks for the next (DCD10004h, F355FF00h), in emulated time, the
    deadline in Dsp::next_event (2026-10-18). Every command is answered as before.
  - **Pikmin's protocol** (`dsp/mod.rs`, `Zelda::subframe`): the greeting is DCD10000h without
    DSPINT; a command is answered with F355h and its id (any mail but 88881357h would do) without
    DSPINT; each plain 0 renders a sub-frame of every active voice and raises DSPINT alone 20
    samples later at the audio DMA's rate (our figure: the CPU paces frames by its free buffers).
    8Bh writes 0 to the card unlock's output, as the card task does. 2-bit ADPCM (05h) decodes
    each sample as a nibble's top two bits with 09h's header and predictor: unverified, to be
    checked by listening.
  - **AX studios** (Metroid Prime): 06h stores main and then clears all nine buses (inference: the
    next studio mixes afresh); 01h's volumes read as 8000h = 1.0 (a guess, unexercised: its studio
    has no inputs); a 0Dh chunk is at most 800h bytes.
  - **AX revisions** (2026-10-19): an AX microcode is known by its hash (Melee's, F-Zero GX's)
    only for what differs (`ax::Rev`); an unknown microcode whose first mail is AX's (BABExxxxh)
    runs as F-Zero GX's revision, the latest we know, and logs "unknown AX revision". F-Zero GX's
    12h is skipped, not modelled; PB+08h is not read.
  - **Zelda's levels**: voices sum on a bus in 32 bits unclamped, the gain is applied, and the
    result is clamped once into the 16-bit plane, the one clamp the levels above force. Measured
    (audioprobe, 2400 fields): the clipping in Luigi's Mansion (198 full-scale samples of 2.56 M)
    and Wind Waker (8) is all this clamp; the 48 kHz upsampler adds none. Whether the DSP keeps
    more headroom (Pikmin's stream is nominally 2x full scale and never clips) is not settled.

## Toolchain (test programs)

Mango's own test programs (`tests/roms`, MIT) are built with **Debian bookworm's stock cross
toolchain**, in Docker, pinned (`scripts/rom-toolchain-pin.txt`):

- image `debian@sha256:7c7b2c966bc9ee8cedfeef67e0e279108992c77681fa595db4a9d65c06ccc587`
  (debian:bookworm-slim), packages from snapshot.debian.org at `20261015T000000Z`;
- `gcc-powerpc-linux-gnu` (GCC 12.2.0, GPL-3.0-or-later; libgcc under the **GCC Runtime Library
  Exception 3.1**, so our linked output stays MIT) and `binutils-powerpc-linux-gnu`
  (GPL-3.0-or-later). `as -m750cl` assembles the whole Gekko extension (verified 2026-10-16).
- Freestanding: our own crt0, linker scripts, runtime (`tests/roms/common`), apploader, DOL packer
  and disc builder (`mango-test/src/mkdisc.rs`, `mango-core/src/disc/build.rs`), all MIT, written
  from YAGCD and the IBM manuals. No newlib, no libogc, no SDK.
- **Why not devkitPPC/libogc:** the RTEMS project's statement of 2025-05-06
  (https://www.rtems.org/news/2025-05-06-rtems-devkit-libogc-response/) found "a systematic effort
  to copy source code from RTEMS" into libogc with attribution removed. libogc is never linked or
  read. devkitPPC's compiler alone is the fallback, and only if approved first.
- Reproducible: rebuilding from the same sources and pin gives byte-identical outputs (checked
  2026-10-16: MANIFEST identical across two builds).

## Test suites

Each approved before use (2026-10-16 unless noted):

| Suite | Licence | Status |
|---|---|---|
| Mango's own programs (`tests/roms`) | MIT | in use |
| Berkeley TestFloat 3e + SoftFloat 3e (John R. Hauser) | BSD-3-Clause | in use (M1): `scripts/tests-pin.txt` pins both zips by sha256 (jhauser.us); `scripts/fetch-tests.sh` builds `testfloat_gen` with the host gcc (CI natively; on Windows `fetch-tests-docker.sh` in the pinned Debian image) and writes the vectors to `MANGO_TESTS_DIR/testfloat`; `mango-test/tests/testfloat.rs` runs them. Only `testfloat_gen`'s output is used: no SoftFloat code is linked into Mango or was copied into `softfloat.rs` |
| Khronos glslang 16.6.0 (KhronosGroup/glslang): the release's source tarball (Linux) and prebuilt Windows binary | glslang proper BSD-3-Clause; its preprocessor and other parts under their own permissive terms (BSD, MIT, Apache-2.0); a GPL-3.0-with-Bison-exception section covers generated parser sources (LICENSE.txt; SPDX NOASSERTION) | in use (approved 2026-10-20): `scripts/tests-pin.txt` pins the 16.6.0 source tarball and the Windows x86_64 release zip by sha256, fetched from GitHub by `scripts/fetch-tests.sh` into `MANGO_TESTS_DIR/glslang`; on Linux the standalone compiler is built from the source with the host C++ compiler and Kitware's prebuilt CMake 3.31.8 (BSD-3-Clause; pinned the same way, a build tool only) (2026-10-21: the prebuilt Linux binary needs GLIBC 2.34 and glslang's build CMake 3.22, which the CI container lacks); mango-gpu's `shaders_write_valid_glsl_es` runs `glslang` over naga's GLSL ES for every shader entry point. Run only: never linked into or shipped with Mango |

Considered and not used: dolphin-emu/hwtests and DolphinPPCTests (Dolphin), Cemu's PPC tests
(caution), devkitPro's gamecube-examples (libogc), QEMU's tests/tcg/ppc and Xenia's PPC tests
(Linux-ABI or 64-bit Xenon; little value). No public licence-clean Gekko-specific suite was
found.

## Crates

| Crate | Licence | Used by |
|---|---|---|
| anyhow | MIT OR Apache-2.0 | mango-test, mango-frontend |
| clap | MIT OR Apache-2.0 | mango-test, mango-frontend |
| zip 2 (deflate) | MIT | mango-test (`.zip` images) |
| png | MIT OR Apache-2.0 | mango-test |
| xxhash-rust (xxh3) | BSL-1.0 | mango-test (frame hashes) |
| wgpu 30.0.1 (with naga, wgpu-core, wgpu-hal, wgpu-types 30.0.1) | MIT OR Apache-2.0 | mango-gpu (published 2026-08-22, MSRV 1.87) |
| pollster 0.4.0 | Apache-2.0/MIT | mango-gpu (blocks on adapter/device creation; published 2024-10-28) |
| cranelift-codegen, cranelift-frontend, cranelift-native 0.136.2 (and their cranelift-* subcrates, all pinned at 0.136.2) | Apache-2.0 WITH LLVM-exception | mango-jit, never on iOS (M6; published 2026-10-02, MSRV 1.96; approved 2026-10-18 without cranelift-jit/-module) |
| regalloc2 0.15.2, target-lexicon 0.13.5, wasmtime-internal-core 49.0.2 | Apache-2.0 WITH LLVM-exception | mango-jit (through Cranelift) |
| gimli 0.33.0, arbitrary 1.5.0, hashbrown 0.16/0.17, indexmap 2.14, smallvec 1.16, bumpalo 3.20, rustc-hash 2.1, log 0.4, equivalent, allocator-api2, fnv | MIT OR Apache-2.0 | mango-jit (through Cranelift) |
| foldhash 0.2.0 | Zlib | mango-jit (through Cranelift's hashbrown) |
| libm 0.2.16 | MIT | mango-jit (through Cranelift) |
| libc 0.2.191 (unix), windows-sys 0.61.2 (Windows) | MIT OR Apache-2.0 | mango-jit `exec` (executable memory: mmap/mprotect/MAP_JIT/memfd, VirtualAlloc/VirtualProtect) |

mango-jit's tree (`cargo tree -p mango-jit --target all`, 2026-10-18) has no copyleft licence.
Cranelift is used as a library only (its IR builder and code generator); no emulator code is in
it, and the PowerPC semantics the JIT emits come from our interpreter and the IBM manuals.

wgpu's dependency tree on Windows (2026-10-17, 117 crates): every licence is permissive
(MIT, Apache-2.0, Zlib, BSD-2-Clause, ISC, Unlicense, Unicode-3.0, alone or as alternatives).
None is copyleft. wgpu is a graphics API binding, not an emulator: no GameCube knowledge comes
from it.

mango-frontend (M4) adds:

| Crate | Licence | Used by |
|---|---|---|
| basket-app, basket-ui, basket-build (fruit-basket, tag v0.6.0) | MIT | mango-frontend (the Fruit Basket house crates, used as they are) |
| lz4_flex 0.11.6 (block format only) | MIT | mango-frontend (save-state compression; M4-DESIGN answer 4, 2026-10-18) |
| minifb 0.29, gilrs 0.11, tiny-skia 0.12, toml 1, serde 1, dirs 7, chrono 0.4 (cpal 0.18 through basket-app) | MIT and/or Apache-2.0 (tiny-skia BSD-3-Clause) | mango-frontend |

The frontend's whole tree on Windows (2026-10-18, 193 crates) is permissive (MIT, Apache-2.0,
Zlib, BSD-2/3-Clause, ISC, BSL-1.0, Unlicense, 0BSD, Unicode-3.0, alone or as alternatives), but
for option-ext 0.2.0 (dirs' dependency, MPL-2.0: file-level copyleft, used unmodified, as in every
fruit). None of these crates knows anything about the GameCube.

## DVD audio streaming (mango-core/src/stream.rs, 2026-10-19)

- **Sources**: YAGCD 5.7.1, 5.7.3.10, 5.10 and 18 (listed under YAGCD sections used). The
  stream's sample format is in none of them (YAGCD 15.1/15.2 are empty headings), and the CPU
  never decodes it, so no title's code shows it either.
- **Patent search** (Nintendo/ArtX/ATI-assigned only, CONTRIBUTING.md): US 7,003,588 B1
  (Nintendo, "Peripheral devices for a video game system") says the audio interface has an input
  for streaming audio from the disc drive and mixes it, but not its format; nothing else found.
  A Matsushita (drive) patent would be outside the rule as written: none read.
- **Ours, marked hypotheses until a title shows otherwise**: the format is not modelled
  (`Decoder::Unknown`: a stretch ends as it starts, logged once, so E2h reads 0 as before); E1h's
  sub-command 00h plays at once, 01h queues the next stretch; a length of 0 stops; E2h reads 1
  while a stretch plays; streaming starts enabled. AIVR scales a channel by v / FFh. The stream
  is mixed into the output by its output frame's index, after the DSP's, saturating.
- **Tests**: our own synthetic 16-bit PCM stream (`Decoder::Pcm16`, tests only).
- **Not started**: inferring the format from the stream bytes of our own disc images, as data
  (CONTRIBUTING.md).

## The substitute IPL font (mango-core/src/font, 2026-10-19)

F-Zero GX reads the system font from the IPL's mask ROM: 3000h bytes from 1FCF00h by EXI, in 30h
DMAs of 100h into 81547EE0h at field 3. Without a Yay0 image there (YAGCD 10.3's format) it never
shows a picture; with ours it reaches its logos (COMPAT). We ship no IPL, so the ROM holds our own
font there:

- **Glyphs**: X.Org font-misc-misc `10x20.bdf` (Misc Fixed 10x20, ISO10646-1), commit
  c4e2af05583764fae3d0b2aa20d5c93b031cbcbf of gitlab.freedesktop.org/xorg/font/misc-misc, SHA-256
  3480bcb4a20b67fe7fb88e01f179caf781954e642c3a7a77f325de1a435c1208. Licence: public domain
  ("Public domain font.  Share and enjoy.", the file's COPYRIGHT and the repo's COPYING; Fig's
  k14 came from the same repo). `scripts/extract-font.py` takes the glyphs of Windows-1252
  20h-FFh into `mango-core/font/ansi.bdf` (committed, text). No Nintendo font and no emulator's
  substitute font was seen or used.
- **Format**: YAGCD 10.3 and 16.1 (listed under YAGCD sections used). The Yay0 encoder is ours
  (greedy hash-chain matching), checked against YAGCD's decoder written as ours.
- **The decoded font gets 10120h bytes**, so our texture is one 512x256 I4 sheet (10000h bytes
  after a 120h-byte head); YAGCD 10.3.6.2's 512x512 sheet of 21 x 11 cells of 24x24 does not fit.
  Bounded by variation (`mango-test/perf/fontsize.rs`, 2026-10-21): ROM fonts of ours decoding to
  sizes from 8000h to 20120h (cut short, or padded with 5Ah), RAM read as data. The decoded font
  lies at 8154AEE0h, right after the 3000h read (81547EE0h). At field 4 a 20120h-byte font is
  there in full (its padding reaches 8156B000h); by field 10 the title has loaded its own data
  from 8155B000h = 8154AEE0h + 10120h on, the same bytes in every run (10120h, 10121h, 10140h,
  10200h, 20120h), so a font's bytes past 10120h are lost from the first one (10121h). Nothing
  stops and the frames to field 220 match the 10120h run's for every size tried there
  (8000h-20120h). (This number first came from an earlier decoding: Exposures, 2026-10-21; the
  recheck agrees.)
- **Ours, where YAGCD is silent**: cells of 16x24, 32 a row, 7 rows; font type 0, characters
  20h-FFh, '?' for an invalid one, ascent 18 and descent 6 (the baseline 18 pixels down the
  cell), no leading, every width the glyphs' 10, the widths table at 2Ch, the tiles at 120h, a
  set pixel at intensity 15.
- **Built** by mango-core's build.rs (std only) into the ROM image at build time, 3921 bytes.
- **Not yet**: the SJIS font at 1AFF00h (YAGCD gives no layout for it; it reads as zeros).

## Art (docs/branding)

The Mango set (approved 2026-10-16) was drawn for Mango: the mark is hand-authored geometry, the
wordmark and lockups are outlined text. Typefaces, all under the SIL Open Font License 1.1:
**Archivo** (the wordmark), **Source Serif 4** and **IBM Plex Mono** (the board's captions). No
other artwork was used.

## House code

- `mango-test/tests/boot.rs`: `own_programs_are_current` and its SHA-1 helper are copied from
  Starfruit's `starfruit-test/tests/boot.rs` (house code, already clean), adapted to sha1sum's
  binary-mode lines.
- The harness's shape (exit codes 0/1/2, the env variables, `frame_hash` as xxh3 of width, height
  and RGBA, the MANIFEST convention, the CI layout) follows Starfruit and Kumquat.
- mango-frontend (M4) is Starfruit's frontend ported: app, runner, window, screens, settings,
  debug_ui, pixels, affinity, overlay and their tests, with `glue`, `input`, `config` and `main`
  rewritten for the GameCube. The Library's television and the Save states pencil ring are Fig's
  drawings by way of Starfruit. The 16 px pixel mark (`assets/mango-sprite-16.svg`, drawn by hand
  from the approved `mango-mark-16.svg`) and the controller drawing
  (`assets/drawings/controller-controls.svg`, a GameCube controller from above, drawn for Mango
  with no logos or marks) are new.

## Exposures

- **Earlier decodings of title code (before the rule of 2026-10-21; audited and reworded that
  day).** The rule: a title's executed code is never decoded, not even from a trace, since game
  code and linked libraries cannot be told apart; runtime observation (PCs, register and memory
  values, bus and FIFO traffic, value variation) stays allowed. Each entry below is now worded to
  runtime evidence only, and nothing Mango does depends on the decoded instructions.
  - 2026-10-16: a retail apploader's instructions at boot were decoded to choose the system call
    vector. Now the observed System Call exception; the vector is our own `isync; rfi`.
  - 2026-10-18: a retail apploader's store through r13 was decoded to choose r13 at boot. Now the
    DSI's SRR0, DAR and DSISR. `images.rs`'s test apploader carried a copy of that instruction's
    word until 2026-10-21; it now assembles its own store through the unset r13 from the PEM's
    encoding, with another register and displacement, so no word of the disc's remains.
  - 2026-10-19: through `perf/lastpc.rs`, which then printed opcode words, F-Zero GX's font load
    and exception vectors were described from decoded instructions, for COMPAT. Now its EXI reads,
    the DSI and the handler's immediate return (SRR0).
  - 2026-10-19: a description of Metroid Prime's CP interrupt handler, read from a RAM dump
    outside the DSP, reached the M4 work. Mango's CP breakpoint rests on YAGCD 5.1, the probe's
    log of the title's CP register accesses (PCs, SR, CR and bp values, the read and write
    pointers) and value variation; the description is not used, and the entry above no longer
    carries it.
  - 2026-10-19: F-Zero GX's font path (outside the DSP) was decoded, and the result used for the
    substitute font, its 10120h-byte buffer included. The font section and `mango-core/src/font`
    now give only the EXI traffic, YAGCD 10.3 with the with/without result, and the buffer bounded
    by variation (it agrees: 10120h).
  - 2026-10-19: the opcode words `perf/lastpc.rs` then printed for F-Zero GX's last instructions
    before its stop at field 231 were decoded, and the loop described in messages (nothing
    committed). The runtime evidence: the title runs a second program at 81300000h; its last PCs
    cycle through one short loop; RAM at the stop is zero over a range that includes the loop's
    own 32-byte line (a RAM dump read as data); and the CPU stops fetching a zero word. That
    instruction fetch need not see data writes until the cache is invalidated is from the IBM
    manuals (the Gekko user's manual, the PEM), not from the title. `lastpc.rs` prints no opcode
    words now.
  - 2026-10-19: `docs/M6-ICACHE.md` first gave the instructions of three F-Zero GX routines near
    field 231 by mnemonic and operand. It was rewritten as observed events, and the icache design
    and its acceptance case depend only on those events and the Gekko manual. A first rewrite
    (never on main) still named our handler per PC and values stepped from per-instruction state
    on title code, which the 2026-10-28 narrowing rules out; they were removed, and nothing
    depends on them.
- 2026-10-19: sizing F-Zero GX's command-12h table, a script scanned a range of a RAM dump for the
  table's last non-zero halfword; that range overlapped the microcode image F-Zero uploads. It
  printed one offset; no bytes of the image were shown or interpreted, and nothing from it is
  used. The table's end is left unknown.
- 2026-10-28 (audit). Runtime observation was narrowed that day: a PC as a location is allowed
  (where execution is or returns to, loops, counts, a label on a data access); recording
  registers per executed instruction of a title's code, to reconstruct what its instructions do,
  is not. Our own programs and the engines' lockstep checks (JIT_CHECK, `tests/engines.rs`) are
  exempt. The 10-21 audit missed one tool, found now; it was built and used in good faith, for
  profiling:
  - *`perf/cpucost.rs` (759df0b, M6 step 1, 2026-10-18):* its `hist` mode fetched the word at
    every counted PC of a title and printed the words of the hottest PCs and of short loop
    bodies; `split` grouped sampled steps by opcode class; and its `IDLE` skip decoded the load
    at a spin loop's head for the address. From it, `docs/M6-DESIGN.md` showed Wind Waker's OS
    idle loop as decoded instructions, and an instruction-kind table with title instruction
    mnemonics. Now: `hist` counts PCs and finds loops by the PC's backward jumps only, reading no
    words; `split` times the tick, the fetch translation, the GX FIFO and exceptions only; `IDLE`
    is retired; the design gives the PCs, their share of the instructions and the loop's wait on
    a RAM word as data. **Nothing reached mango-core:** run_fast's and the JIT's idle-loop
    detection is generic (a block's shape when it is built) and holds no title address or word.
    The engines' own tests (`run_fast_skips_an_idle_loop_exactly`, mango-jit's
    `an_idle_loop_is_left_to_the_fast_loop`) assemble a spin of the same shape (load, compare with
    zero, branch back) from the PEM's encodings, through their own registers and a zero
    displacement; no title operand is in them.
  - Not in git: local scratch in `mango-test/examples/` (never committed), among it a probe that
    could disassemble title RAM. Moved out of the tree on 2026-10-28 and never to be run with
    those options.
- **The tools (2026-10-21, 65146fb):** `mango-test --trace` prints opcode words only for our own
  programs (an image MANIFEST lists), PCs and lr for anything else; `perf/lastpc.rs` prints PCs,
  lr and registers, never opcode words. A disassembler example used for the DSP work is not part
  of the published repository.
