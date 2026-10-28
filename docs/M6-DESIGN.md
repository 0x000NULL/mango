# M6 design: speed engines

Draft for review (2026-10-18). M6's exit: `JIT_CHECK` clean
over every exit title's checkpoints, and speed numbers for all three engines in PROGRESS. The
kickoff adds: cputest and all goldens identical with the JIT on, JIT_CHECK clean on both pinned
titles, exception exactness at and inside block boundaries, and a design (not yet a test) for
macOS MAP_JIT and Android W^X. iOS keeps the interpreter.

## The profile first

Measured with `mango-test/perf/cpucost.rs` (new, an example like `gpucost`): no renderer, the
reference interpreter, a release build cross-compiled on the build host (`x86_64-pc-windows-gnu`)
and run on the development PC, which had about 6 GB free all afternoon (WSL holds 9 GB), so these are not lock
figures: the shares and the ceilings are what count, and every speed number that matters is
taken again under the lock, dist, best of two. uProf's CLI stops at "Press any key" from a script
shell, so the split is our own sampled instrumentation instead (`split` below).

The clock model fixes the work: one cycle an instruction, 486 MHz, so **every field is 8.11 M
guest instructions** whatever they are. Real time is 16.7 ms a field, about 2.06 ns an
instruction for everything, emulation and drawing together.

| Wind Waker, fields 1100-1200 (title, its sailing scene) | ms a field | ns an instruction |
|---|---|---|
| `time`: the interpreter as it is (`Gamecube::run_frame`) | 102.7 | 12.7 |
| `idle`: one spin loop skipped (inexact ceiling; the mode is retired, 2026-10-28) | 62.1 | |
| `lite 256`: the step's polling every 256th instruction only (inexact ceiling) | 66.9 | 8.2 |
| both ceilings at once | TBD | |

### 1. The idle loop is more than half the work

`hist` counts every PC. On both titles the hottest PCs are one short backward loop in the OS,
three PCs long, that spins until a word in RAM, which an interrupt handler writes, stops being
zero: Wind Waker's at 80307EF4h-80307EFCh, Melee's at 80349494h. Observed as runtime data only
(the PCs, their share of the instructions, the address the loop reads and its value); its
instructions are not decoded (CLEAN-ROOM Exposures, 2026-10-28).

| Checkpoint | Share of all instructions in the spin |
|---|---|
| Wind Waker 1100-1200 (title, 30 fps) | 56.3% (4.57 M a field) |
| Melee 1800-1900 (title) | 80.5% |
| Melee in play (its attract-mode demo, fields TBD) | TBD |

Titles overstate it: a 30 fps game spends half its fields waiting by design, and a title screen
does little. The in-play row is the one that sizes the rest of this design.

The loop only reads RAM. Nothing it does can change until an interrupt is taken or a device writes
that word, and both happen only at a device deadline, a line start, or the decrementer: all known
cycles. So it can be skipped **exactly**: jump the clock to the earliest of those, by whole
iterations, and land on the same instruction the interpreter would be on (one cycle each, so the
position in the loop is the cycle count mod 3). The word it reads stays zero on every pass
until the one that leaves. This is Starfruit's idle fast path (77% of SM64), done generically:
the engines find such loops by their shape when a block is built (step 2), never by a title's
address or code.

### 2. The per-instruction polling is a third of what is left

Before every instruction `Cpu::step` ticks the decrementer, the DSP, the DI and the AI, recomputes
the PI's nine interrupt sources, and translates the fetch through the four IBATs. `lite` runs
that only every Nth instruction (a translation cached per page in between): 102.7 to 66.9 ms.
Every device keeps time by deadline (`ai.next_match`, the DSP's block end, `di.pending`, the
decrementer's `dec_event`), so a `Bus::next_event()` lets an engine run straight to the next
deadline and poll once there. The interrupt line otherwise changes only on a hardware register
access, a line start, or an MSR[EE] change, each of which ends a run of instructions anyway.

### 3. What the remaining instructions cost

`split` samples about one step in 64 (a random gap, so loops do not alias) and times its parts
with RDTSC, the timer's own cost taken off. The sampling inflates every figure (a sampled step
reads ~29 ns against 12.7 on average), so the ns are relative. Wind Waker, with the idle loop
skipped:

| Kind | Share of step time | ns each (inflated) |
|---|---|---|
| **steps that fed the GX FIFO** (1.5% of steps) | **12.5%** | **235** |
| exceptions (system call 90 a field, external 4.5, decrementer 0.5) | 0.0% | 44 |
| every other step | ~87% | |

The table first split the other steps by the kind of instruction; that split was withdrawn on
2026-10-28 (CLEAN-ROOM Exposures: it decoded title instructions). An instruction mix, where M6
needs one, comes from our own test programs.

Three conclusions:
- **FP math goes through softfloat** (exact, in integers). Once the integer work is compiled it
  would dominate FP-heavy code, so a host-FP fast path that is bit-exact against softfloat,
  FPSCR included (Starfruit's `Fpu::arith_fast`, fuzzed against the full path), is part of M6,
  and it speeds the interpreter and iOS too. Its cost is measured on our own programs.
- **The GX FIFO is ~8 ms a field on the CPU thread with no renderer** (~54 k FIFO stores a field,
  each running the command processor, which copies its chunk into a new Vec: `run_fifo`). That
  is not a CPU-engine cost and no engine removes it. With mango-gpu's ~15 ms of draw setup on the
  same thread (M3), **the GX side alone is over the 16.7 ms budget**. M9's 59.94 fps needs the
  command processor and the renderer's CPU side off the emulation thread, or much cheaper.
  Outside M6's scope (gx is M3/M4's): flagged, not designed here.
- Every load and store searches four BATs for its translation: the fast-memory table's job
  (below).

### The ceilings, and whether the bar is reachable

TBD after the combined and in-play runs: per checkpoint, interp / + idle / + events /
estimated JIT / GX floor, against 16.7 ms.

## Ground rules this design keeps

- **The interpreter stays the reference.** `Cpu::step` is not changed for speed: it is iOS's
  engine of last resort, the oracle for JIT_CHECK, and what every engine is checked against.
  Everything below is a new path selected at run time (`MANGO_ENGINE=interp|cached|jit`, and
  the frontend's JIT setting).
- **Exact, not approximate.** Every engine produces the same architectural state at every
  instruction boundary where anything outside the CPU could look: the same instruction
  boundary for every interrupt, the same SRR0/SRR1/DAR/DSISR for every exception, the same
  cycle count, RAM byte for byte, and therefore the same frames. Gates: cputest, every golden
  and both pinned titles identical under each engine; JIT_CHECK clean.
- **Save states carry nothing the interpreter lacks** (2026-10-18). Blocks, the
  fast-memory table and the store flags' code bits are caches, rebuilt from RAM and the
  registers after a load (`Bus::after_load` already marks every page written). A state saved
  with the JIT on loads and runs identically with it off, and the reverse; a test does both on
  Wind Waker. If the layout must change after all, the next free `state::VERSION` is taken at
  fast-forward time and announced (main is 3, m5-dsp takes 4).
- **Measure each step against its ceiling** (Starfruit's lesson: three attempts died at ~3%).
  Every step below has its ceiling above, and a bar: a step that does not reach its bar is
  written up in PROGRESS and dropped.
- **Where I work:** `mango-core/src/cpu/`, the new `mango-jit` crate, and Bus's fast paths
  (`next_event`, the store flags below). Every Bus change is reported.

## The engines

### Step 1: events and the run loop (all engines, exact)

`Bus::next_event() -> u64`: the earliest device deadline (DI completion, the DSP's AI block end,
the AI's sample match; whatever M5's DSP adds is one more term).
`Cpu::next_event()` is the decrementer. An engine runs instructions without polling while
`cycles < min(until, bus.next_event(), cpu.next_event())`, and polls exactly as `step` does at
that cycle. A run ends early, and the line is sampled again, after:
- any access that is not RAM (a hardware register, the gather pipe, the locked cache: its slow
  path sets `bus.events_changed`);
- `mtmsr`, `rfi`, `sc` and every exception (MSR[EE] or the PC's mapping may change);
- `mtspr` to DEC, TBL/TBU, the BATs, SDR1, HID0/HID2, the DMA registers; `mtsr`/`mtsrin`;
  `isync`, `sync`, `icbi`; anything that is not compiled (it runs on `execute`).

Ceiling: `lite`, 35%. Bar: 20% on Wind Waker.

### Step 2: the idle fast path (all engines, exact)

A block (step 3) is an idle loop when it is a backward branch to itself of at most 8 instructions
that loads from RAM (no hardware register), compares, and branches, and writes nothing but GPRs,
CR and CTR-free state whose values repeat each iteration (checked when the block is built: the
loaded word is the only input). At its head, if the word still makes it spin, the clock jumps by
whole iterations to the run's horizon, PC on the right instruction of the loop, its registers as
one iteration leaves them. Only RAM the CPU does not write in the loop can end it, and only a
device (at a deadline) or an interrupt handler (after an interrupt) can write it. Detected on
any title, never by address. The interpreter can use it too (`MANGO_ENGINE=interp` stays plain:
the reference; run_fast and the JIT use it).

Ceiling: `idle`, 40% (Wind Waker's title). Bar: 30% on Wind Waker 1100-1200.

### Step 3: superseded by run_fast (2026-10-18)

A cached interpreter removes fetch, decode and polling per instruction. After steps 1-2,
`run_fast` already fetches once per page and polls once per run, so only decode dispatch would
be left, and Starfruit measured exactly that (threaded, pre-decoded blocks) as 3-5% slower. The
measured result of steps 1-2 alone (ms a field, no renderer, best of two, each pair from one
pass): Wind Waker's title 131.1 to 41.5 (3.2x), Melee's title 109.5 to 17.0 (6.4x), a Melee match
130.0 to 49.0 (2.65x), against a bar of 2x for steps 1-3 together. So **the engines are interp (the
reference) / run_fast (iOS's engine) / the JIT**, and what step 3 would have built that the JIT
needs (block discovery, lookup, code invalidation) is built once, in step 4. A pre-decoded
interpreter comes back only if a ceiling measured on the JIT's blocks shows it worth it.

Shared with step 4:
- **Block lookup:** by effective address and a translation epoch (bumped by IBAT, SR, SDR1 and
  MSR[IR]/MSR[PR] changes), a direct-mapped table in front of a hash map.
- **Invalidation, exactly as the interpreter sees RAM.** The interpreter fetches from RAM each
  time, so any write to a line holding compiled code must drop that code, whether or not the game
  issues `icbi`. Bus's per-page write mark becomes a byte, `store_flags`: bit 0 "marked written"
  (today's `written_page`) and bit 1 "holds code". The sized writes' fast path is
  `if store_flags[p] != WRITTEN { cold(p) }`, the same one load and one branch as today's mark.
  The cold path marks the page and, on a code page, checks a 32-byte-line code bitmap and records
  the lines written (`Bus::take_code_writes`), so data written beside code in one page costs a
  bitmap test, not a recompile. DMA (DI, EXI, DSP), dcbz, the gather pipe and `ram_slice_mut` go
  through `mark_range`, which does the same. `icbi` drops its line. A block that writes a code
  line leaves after that store.
- **Precise exceptions:** a block keeps `pc` and `cycles` current at each instruction that can
  fault or read the time base; `execute` stays the fallback for anything uncommon.

### Step 4: the JIT (desktop and Android)

Cranelift compiles the same blocks (step 3's discovery, lookup and invalidation are shared).

- **Crates:** `cranelift-codegen`, `cranelift-frontend`, `cranelift-native` 0.136.2
  (Apache-2.0 WITH LLVM-exception, published 2026-10-02, MSRV 1.96). mango-jit's own
  `rust-version` becomes 1.96; the rest of the workspace stays 1.89, and mango-ffi depends on
  mango-jit only off iOS. Recorded in CLEAN-ROOM's crate table before the commit that adds them.
  **Not `cranelift-jit` / `cranelift-module`:** blocks call helpers through function pointers
  loaded from a context the block receives, so the machine code needs no relocations and we own
  the executable memory (and its W^X story, below) outright. One fewer dependency tree.
- **Calling convention:** `extern "C" fn(ctx: *mut JitCtx) -> u32` (the exit reason). `JitCtx`
  holds `*mut Cpu`, `*mut Bus`, the fast-memory table, the horizon cycle and the helper table.
- **Registers:** GPRs, CR fields, XER's CA/SO, LR and CTR are Cranelift variables loaded on
  first use and stored back at every exit and before every helper call that can see them.
  FPRs likewise.
- **Memory:** a fast-memory table per data-translation mode (MSR[DR], MSR[PR]): one entry per
  4 KB of effective address, giving the RAM offset or "slow". Filled from the DBATs only (the
  page table is searched afresh on every access, so its pages always take the slow path;
  Metroid Prime is the title to measure that on). Rebuilt when a DBAT or MSR[DR]/[PR] changes.
  Every compiled access: index, bounds-free load from the table, `ram_fast` compare (the pending
  GPU copies, PROGRESS's M6 requirement), then the RAM access; the slow path is a helper doing
  exactly what `Cpu::read*`/`write*` do. Stores also check `store_flags` (the write marks,
  PROGRESS's other M6 requirement, and code invalidation). Unaligned accesses take the slow path
  wherever the interpreter could raise an alignment exception.
- **Exceptions:** an access helper that faults has already raised the exception exactly as the
  interpreter does (SRR0 the faulting instruction); the block stores its registers and leaves.
  FP-unavailable, program and system-call exceptions are compiled as exits at their
  instruction.
- **Cycles and the horizon:** a block of n instructions enters only if `cycles + n <= horizon`;
  otherwise its instructions run one at a time on the interpreter up to the horizon, so every
  interrupt lands on the same boundary as the reference. `cycles` is materialised before
  `mftb`/`mfspr DEC` and every helper.
- **Linking:** a direct branch to a compiled block jumps to it after the horizon check (patched
  in place once the target exists); `blr`/`bctr` go through the lookup table. Block-local
  register values do not cross links at first.
- **Coverage:** an instruction the JIT does not compile calls `execute` for that one
  instruction (state stored first, reloaded after). So coverage is complete from the first
  commit and grows by the histogram: the integer, branch, load/store set first, FP through the
  fast path of step 5 via helpers, paired singles last.

**JIT_CHECK=1.** Every block runs on both engines and the architectural state is compared:
1. Snapshot the CPU; run the JIT block with an undo log (each store records the bytes it
   replaced). In check mode a block leaves *before* any non-RAM access, so the interpreter
   performs those itself and nothing irreversible happens inside a checked block.
2. Keep the JIT's CPU state and its stores; undo its stores; restore the snapshot.
3. Run the interpreter for the same instructions, logging its stores.
4. Compare every register (FPRs and FPSCR bit for bit, CR, XER, LR, CTR, MSR, SRRs, DAR, DSISR,
   cycles, reservation) and the two store logs; on a difference, panic with the block's address,
   its PPC words, the JIT's IR, and both states. The interpreter's run is the one that stands.

CI runs cputest and every program under `JIT_CHECK=1` on x86-64; the titles locally (MANGO_ROMS).

**macOS (MAP_JIT) and Android (W^X), designed now, tested when the Mac is back.** Executable
memory is one module, `mango-jit/src/exec.rs`, with three backends:
- x86-64 Windows/Linux: one RWX-free arena, pages flipped RW while emitting and RX after
  (`VirtualProtect`/`mprotect`), in batches so a burst of new blocks costs one flip.
- macOS arm64: `mmap(MAP_JIT)` once; `pthread_jit_write_protect_np(0)` around emitting, then
  `sys_icache_invalidate`. The emulation thread is the only writer, so the per-thread toggle is
  enough. The signed app needs `com.apple.security.cs.allow-jit` (M7's release notes).
- Android arm64: a dual mapping of one `memfd`, an RW view for emitting and an RX view for
  running, at different addresses, so no page is ever writable and executable (policies that
  refuse `mprotect` to X on anonymous memory are satisfied); `__builtin___clear_cache` on the
  RX range after each emit. Falls back to run_fast, with a note, if either mapping
  is refused.
- iOS: `mango-jit` is not built (`supported()` false); run_fast runs.

### Step 5: the FP fast path (all engines)

`Fpu::arith_fast`: the host's IEEE double arithmetic gives the same result as softfloat in
round-to-nearest for finite, normal operands and results; the FPSCR bits are then computed from
the host result (FPRF directly; FR/FI/XX/OX/UX from an exactness check). Anything else (a NaN,
infinity, a denormal operand or result, another rounding mode, NI, an enabled exception, a
single-precision result that rounds twice) takes softfloat. Fuzzed against the full path with
the TestFloat vectors and random operands, in CI. Paired singles reuse it per slot.

Bar: 2x on the FP instructions' own cost, measured on our own programs (`split`'s timing by
kind of instruction on title code was withdrawn on 2026-10-28), and visible on Wind Waker.

## Order, gates and the speed table

1. cpucost (this profile) and this design: reviewed before the big code.
2. Step 1 + step 2 on a new `Cpu::run_fast`. Gates as above. (Done: accepted 2026-10-18.)
3. Step 3: superseded by run_fast (above).
4. Step 4, the JIT: integer/branch/load/store, then JIT_CHECK, then coverage.
5. Step 5, the FP fast path: done whether or not the JIT lands first (iOS lives on run_fast + host FP; 2026-10-18; the share of FP and PS instructions in a Melee match given then was withdrawn on 2026-10-28).
6. The speed table in PROGRESS: interp / run_fast / JIT, ms a field, Wind Waker 1100-1200, Melee
   1800-1900 and in play, hello and cputest; dist, best of two, under the lock on the development PC.

Each step: rebase on origin/main, gates green (`cargo test --workspace` on the build host, titles on
the development PC under the lock, one at a time), commit, report with the commit and CI
run, fast-forward main only after acceptance.

## Decisions (2026-10-18: the design is approved)

1. The GX/CP cost is an M9-prep item after M4 exits (decode and the
   renderer's CPU side on their own thread with a deterministic hand-off at the FIFO, or made
   cheaper). M6 keeps reporting GX cost in its speed tables and does not design it.
2. mango-jit alone moves to rust-version 1.96, with a CI job that builds it at 1.96. The rest of
   the workspace stays at 1.89.
3. Only cranelift-codegen, -frontend and -native; no cranelift-jit or -module. Recorded in
   CLEAN-ROOM before use. The W^X, MAP_JIT and memfd paths come with tests where the host allows.
4. The idle skip is detected by shape, with no COMPAT entry per title, on two conditions: an
   equality test (the same program stepped and skipped gives identical states, DEC/TB and
   interrupt timing included) on our programs and both titles, and a log line for each idle loop
   detected (`MANGO_IDLE_LOG=1`).
5. `Bus::next_event` must cover every deadline that can raise an interrupt or change what a spin
   loop reads, with an assertion, on in the equality test, that no event fires inside a skipped
   span. Audited for steps 1-2: the only state that changes with time alone is the
   decrementer (the CPU's own horizon term), `Bus::tick`'s three devices (DSP audio block end,
   DI completion, AI sample match: all in `next_event`), and the VI's display interrupts and SI's
   vblank, which come at the line and field boundaries `run_frame` stops at. EXI (cards, RTC),
   SI transfers, PE/CP and ARAM DMA complete inside the register access that starts them, and the
   VI's beam registers are computed from `Bus::now` when read; any such access ends the unpolled
   run. The assertion (`Fast::check`) runs the real `Bus::tick` before every unpolled
   instruction and panics if the decrementer or a deadline has passed, a tick acted, or any
   interrupt source changed. M5 adds any future DSP deadline to `Dsp::next_event` in
   the same commit.

## Open questions (answered above)

1. The GX side (~8 ms a field with no renderer, ~23 ms with mango-gpu) is over M9's budget by
   itself. Who owns moving it off the emulation thread (or making it cheaper), and when?
2. mango-jit's `rust-version` 1.96 (Cranelift 0.136's MSRV) while the workspace stays 1.89: OK?
3. The idle fast path is detected generically (shape, not address). OK as an exact engine
   feature without a COMPAT entry per title?
4. The development PC has had ~6 GB free; title measurements under the lock need ~10 GB. Is WSL's 9 GB
   expected to stay?
