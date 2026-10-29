# The instruction cache: a design note (M6)

## What F-Zero GX does

F-Zero GX stops at field 231 without an instruction cache. A program it runs clears memory a
32-byte line at a time, including the line its own clear loop is fetched from. On the hardware
the loop runs to the end: the instruction cache is not snooped, and neither stores nor DMA update
it (3.3, 3.5.4), so lines filled once keep their old contents until they are invalidated or
evicted. Fetching from RAM on every instruction executes the zeros just written.

## What the manuals say (Gekko user's manual, IBM, v1.2: 3.1, 3.3, 3.4.1.4, 3.4.2.6, 3.5)

- 32 KB, 128 sets of 8 ways, 32-byte blocks; the set is chosen by EA bits A20-A26 and the tags
  are physical (PA0-19); pseudo-LRU replacement per set (3.5.1, the same tree as the data cache);
  one valid bit per block.
- **Not snooped.** "The instruction cache is not snooped, so if a processor modifies a memory
  location that may be contained in the instruction cache, software must ensure that such memory
  updates are visible": `dcbst; sync; icbi; sync; isync` (3.3). DMA masters are bus snoops too,
  and there is "no snooping of the instruction cache" (3.5.4), so DMA does not invalidate it
  either. YAGCD's apploader description shows software doing its own cache maintenance after DVD
  reads (`DCInvalidateRange`, chap. 18), which fits.
- `icbi` is an **index-only** lookup: "all ways of the selected instruction cache set are
  invalidated", whether or not the cache is enabled or locked; it is not broadcast (3.4.2.6).
- `HID0[ICFI]` flash-invalidates the whole cache (3.4.1.4); `HID0[ICE]` off fetches from memory;
  `HID0[ILOCK]` stops fills and replacement (hits still served). Power-on: all invalid.
- Not modelled by either option below: the six-entry instruction queue (`isync` discards it) and
  speculative fetch down a predicted path, which can fill or evict lines that never execute.

## Where we are

Every engine fetches coherently from RAM. The JIT goes further the same way: `store_flags`
records writes to the 32-byte lines its blocks came from, and the blocks are dropped. The
hardware does the opposite: a cached line keeps its old instructions until `icbi`, `ICFI` or
eviction.

The `store_flags` machinery stays useful under either option below. It is how a write into a
line we care about is seen without cost on every other store. What changes is what happens then:
the old contents are kept (a *shadow*) instead of a block being dropped.

## Two options

The instruction cache's state only matters for lines whose RAM changed while they were cached.
So both options keep the line *contents* sparse: a shadow (the line's 32 bytes as fetched) is
taken when a write lands on a cached line, and dropped when the line leaves the cache. A fetch
from a shadowed line reads the shadow. Everything else reads RAM, as now.

**(a) The real cache: tags, valid bits and PLRU, per the manual.**
- At every fetch from a new line: look the line up in its set. A hit updates PLRU. A miss fills
  a way (PLRU victim, unless locked). Evicting a shadowed line drops its shadow.
- Exact for fetches in program order, eviction included. Off only where speculative fetch would
  have filled or evicted a line on the hardware.
- State: 128 x 8 tags and valid bits plus 128 PLRU bytes (about 4.3 KB), and the shadows
  (normally none). That is a version bump.

**(b) Resident since the last invalidate, no eviction.**
- A line becomes resident when an instruction in it is fetched. It stops being resident when
  `icbi` hits its set or ICFI runs (an epoch per set makes `icbi` O(1)).
- Never evicts. So a line executed once and later overwritten without `icbi` stays stale until
  an invalidate, where the hardware would have refetched it after ~8 other fills in its set.
  That is the case to fear: code loaded over code without `icbi`, which works on the hardware
  only by eviction. SDK-style loaders are expected to invalidate (YAGCD chap. 18 shows the
  apploader's cache maintenance), but we can't prove every title does.
- State: a resident bit per line of RAM (96 KB, compressible) and the shadows. Also a version
  bump.

## Cost, against the 1% bar on the reference interpreter

Today `translate_fetch` is 11.6% of the interpreter (callgrind, gxtest.iso: about 36 host
instructions per guest instruction, out of about 310). Both options only do work when the fetch
moves to a new line, so both bring a **fetch-line cache**:
- remember the last fetched line's EA and PA;
- while the PC stays in it, skip the BAT translation.

That is exact for BAT and real-mode fetches, which are a pure function of MSR[IR,PR] and the
IBATs. Every write to those already goes through `needs_step` or an exception, which clears the
cache. Page-table fetches keep translating every time, as now, since the table can change under
us.

Lines change about every 4-5 instructions, so this should remove most of the 36. The cache
bookkeeping goes in the same slow path:
- (a): a tag compare over 8 ways and a PLRU update, ~10-15 host instructions per new line;
- (b): an epoch load and store, ~4.

My estimate is a net speedup for the interpreter under either option. I'd measure it with
callgrind first, then alternated wall-clock pairs on the development PC, before anything lands.

`run_fast` fetches through the same path, so the same applies.

**What resets the fetch-line cache.** It holds one line's EA and PA (and whether the line is
shadowed). It is cleared by anything that can change either:
- IBAT writes: `mtspr` IBAT0U-IBAT3L (already `needs_step`).
- SR writes: `mtsr`, `mtsrin`. Only page-table translations read the SRs, and those bypass the
  cache, but a clear costs nothing here.
- MSR[IR] or MSR[PR] changing: `mtmsr`, `rfi`, every exception.
- HID0 writes: ICE (fetch from memory), ICFI (flash invalidate) and ILOCK.
- `icbi`, and the cache model evicting or invalidating the line.
- A shadow being taken for the cached line, by a CPU store or a DMA into a line being executed.
  This is the F-Zero case: the next fetch must read the shadow.
- A save state loading.

Page-table fetches never enter the line cache: they translate on every fetch, as now.

Instruction words are still read per instruction (`Bus::read32`, or the shadow), so a pending
GPU copy still lands before the fetch, as today. Each event gets a unit test: execute in a line,
apply the event, and require the next fetch to translate (and read) afresh.

**The JIT** compiles a block from the line contents a fetch would see (shadow or RAM). It must
do the bookkeeping at the same points as the interpreter: on block entry and at each line
crossing inside a block, as inline code. The hit path for (a) is a way lookup and a PLRU update,
roughly 8 instructions; a miss calls a helper. For (b) it is a store. A block is dropped when a
shadowed line it came from leaves the cache (`icbi`, ICFI, an (a) eviction), or when a line that
is *not* cached is written; writes to cached lines keep the block. My rough guess for (a) is a
few percent of JIT time, against tens of percent saved elsewhere.

## Save states

Either option is state; a state loaded mid-loop must resume identically. So the next version
(8) carries the option's cache state and the shadows. The JIT still adds nothing (its blocks are
rebuilt).

## The test

A homebrew program, `tests/roms/icache` (MIT, our toolchain, self-checking through the TTY
mailbox like cputest):
1. **The F-Zero shape.** A loop overwrites a later instruction in its own line (`stw` plus
   `dcbst; sync`, no `icbi`). It must keep executing the old instruction on every iteration.
2. Then `icbi` the line, `sync; isync`: the new instruction runs.
3. **Never fetched.** Write a line that has not been executed, and branch to it without `icbi`:
   the new code runs (no stale copy can exist).
4. **Index-only icbi.** `icbi` on a different line of the same set (4 KB apart) also refetches
   the overwritten line.
5. **DMA.** ARAM-DMA new code over a cached line with no `icbi`: the old code runs. With `icbi`:
   the new.
6. **HID0[ICFI]** invalidates everything.
7. **Eviction** ((a) only): execute 16 other lines in the line's set, then the overwritten line.
   That is twice the ways, so eviction is certain whatever the replacement order. The new code
   runs. (b) fails this case by design.
8. ICE off: the new code runs at once.

The same program runs under all three engines and under JIT_CHECK, plus a lockstep over it.
F-Zero GX field 231 becomes a regression check.

## Decision (2026-10-19): (a), in the order below

Conditions:
1. The fetch-line cache lands alone, with a unit test per reset event above, on callgrind plus
   alternated wall-clock pairs.
2. PLRU state and shadows evolve identically in all three engines. The engines lockstep compares
   the cache state (tags, valid bits, PLRU) with the registers at its checkpoints, and JIT_CHECK
   verifies it for each block.
3. The unmodelled speculative fetch and the six-entry instruction queue are recorded in COMPAT.
4. M6 step 4d first. State version 8 is taken when the cache lands.
5. Acceptance: `tests/roms/icache` cases 1-8 green under every engine, F-Zero GX past field 231,
   and every title pin unchanged.

## Recommendation

**(a).**
- It is the only option exact against the manual for fetches in program order, eviction
  included. (b)'s one divergence, eviction, is exactly the case a title would hit by accident
  and we couldn't diagnose.
- Its interpreter cost is paid for by the fetch-line cache.
- Its JIT cost is a few instructions per line crossing.
- Its state is smaller than (b)'s.

Order:
1. The fetch-line cache alone, measured, since it is the bar's insurance.
2. Then (a) in the interpreter and run_fast with the test program.
3. Then the JIT.
4. State version 8 lands with step 2.

The JIT's write-drop rule changes only in step 3; until then the JIT stays as it is.
The F-Zero GX trace is the acceptance case.

Boot side (mango): the HLE boot starts the apploader and the DOL with an all-invalid cache, as
the hardware does after power-on or ICFI, so the boot needs no change. That holds unless boot
HLE code executes guest code and then rewrites it in place, which it does not today.

## As built: step 2, the cache (2026-10-29; design change approved that day)

**The cache holds its lines' bytes** (`mango-core/src/icache.rs`), as the hardware does, instead
of the shadows-on-write the options above describe.
- Each valid way keeps the 32 bytes it read from RAM when it was filled. A fill lands any pending
  GPU copy over the line first, as a fetch from RAM always has.
- A fetch that hits reads those bytes. A miss fills the lowest invalid way, else the PLRU victim
  (3.5.1, Tables 3-2 and 3-3), and counts as an access.
- HID0[ICE] off, a miss with HID0[ILOCK] set, and a cache-inhibited fetch (WIMG I; real mode is
  0001, cacheable) read RAM. A locked cache still serves its hits (3.4.1.6).
- `icbi` invalidates every way of the set EA bits 20-26 select, whatever HID0 says (3.4.2.6).
  HID0[ICFI] with ICE invalidates everything and points PLRU at L0. ICFI with ICE off stays set and
  acts once ICE is set (3.4.1.4).
- So a store or a DMA into a cached line changes RAM and never the cache, and stale code follows
  from fills and evictions alone. No write path needs a hook.

Why not shadows on write: DI DMA, the DSP's HLE and the renderer's EFB copies write RAM first and
are marked afterwards. A "before write" hook would have to be added to every path, and a path
missed would be stale in every engine alike, so the lockstep could not catch it.

**Cost.** The bookkeeping runs only when the fetch moves to another line (`ICache::last_line`):
a repeated access sets the same PLRU bits (Table 3-2), so skipping it is exact.

**Save states (version 10).** The section `ICAC` follows `CPU `:
- a tag word per set and way (PA bits 0-19 in bits 31-12, bit 0 valid; 0 for an invalid way);
- the PLRU bits per set;
- then the shadows: a count and (line physical address, 32 bytes) each, in ascending address order.

Valid lines are rebuilt from RAM plus shadows on load, and shadows are the lines differing at
save time.

The section is canonical: the same machine always saves the same bytes, so the lockstep compares
the whole cache at every field checkpoint. States of version 9 and earlier are refused (CORE-ABI
v1.7: another version is `FB_ERR_STATE`).

**Paths that write RAM, and their checks.** Found by searching mango-core for every write into
`Bus::ram`: `&mut self.ram`, functions taking `ram: &mut [u8]`, `ram_write*`, `ram_slice_mut`,
`bus.ram[..]`, and the sized `write*` and `mark*` paths. None of them touches the cache. Each has
a test that a write by it under a cached line leaves the fetched code old until `icbi`:
- CPU stores of every size (`Bus::write8/16/32/64`, and `stw` through the interpreter):
  `icache_tests::cpu_stores_of_every_size_leave_the_cached_line`.
- `dcbz`, and the locked cache's DMA to memory (`Bus::locked_dma_line`):
  `icache_tests::dcbz_and_the_locked_cache_dma_leave_the_cached_line`.
- The loader and harness: `ram_write32`, `ram_slice_mut`, and `Bus::ram` written directly (the boot's
  DOL sections and apploader): `icache_tests::the_loaders_writes_leave_the_cached_line`.
- ARAM DMA (`Dsp::aram_dma`): `icache_tests::aram_dma_leaves_the_cached_line`, and
  `tests/roms/icache` case 5.
- EXI DMA (`Exi::transfer`): `icache_tests::exi_dma_leaves_the_cached_line`.
- DI DMA (`Di::tick`, completed by `Bus::di_complete`): `icache_tests::di_dma_leaves_the_cached_line`.
- The renderer's EFB copies to RAM, landed by `Gx::land`/`land_all`/`end_field`/`frame`:
  `icache_tests::an_efb_copy_landing_leaves_the_cached_line`. A fill lands such a copy first:
  `icache_tests::a_fill_lands_a_pending_copy_first`.
- The DSP's HLE:
  - AX's parameter-block write-back: `dsp::ax::tests::the_pb_write_back_leaves_a_cached_line`;
  - Zelda's output planes: `dsp::zelda::tests::the_output_planes_leave_a_cached_line`;
  - the card unlock's answer: `dsp::tests::the_card_unlock_answer_leaves_a_cached_line`.
- A state load (RAM replaced): `icache_tests::a_state_keeps_stale_lines` (save with a stale line,
  load, the fetch gives the stale code, a re-save is byte for byte the same).

**The engines.**
- `Cpu::step` fetches through `Bus::ifetch`. Its fetch-line cache also keeps how the line uses the
  cache (`translate_fetch_ctl`), and HID0 writes empty it.
- `run_fast`'s unpolled loop does the same, with its page's control.
- The idle-loop analysis reads what a fetch would see, without touching the cache.
- `icbi` and `mtspr HID0` always run on `step` (`needs_step`).
- The JIT compiles blocks from what a fetch would see (`Bus::ifetch_peek`). A line leaving the
  cache whose bytes differ from RAM drops the blocks built from it, as a write does.
- So a live block's words are always what a fetch would read:
  - it was built from them;
  - a write to an uncached line it came from drops it;
  - a fill reads RAM, which is what the block was built from;
  - a line that leaves with bytes other than RAM's drops it;
  - a store into code ends the block.
- At a block's first instruction and at each line it enters, the block only keeps the cache in
  step (phase 3, inline). If the line is the cache's last one, nothing changes, so it does nothing
  (one load and a compare). Otherwise it calls `icache_line`, the interpreter's fetch of that line.
  Under JIT_CHECK that call also asserts the block's words are what the fetch reads.
- Phase 2 called `icache_line` every time and compared the words, stopping the block on a
  mismatch. That never happens, by the above.
- JIT_CHECK journals each cache set a block changes, undoes them, replays the block's fetches on
  the interpreter and compares those sets. The lockstep's save states compare the whole cache at
  every field.

**Tests.**
- `tests/roms/icache` cases 1-10 on every engine. Cases 9 (ILOCK) and 10 (a cache-inhibited IBAT)
  were added with the model; at f62ad64 they failed first, like 1, 4, 5, 6 and 7.
- `icache::tests` (Tables 3-2 and 3-3, icbi, ICFI).
- `icache_tests` (the paths above; ILOCK, ICE, the I bit; the state tests; versions 9 and 8
  refused, and a real version 9 state from f62ad64 when `MANGO_V9_STATE` names one).
