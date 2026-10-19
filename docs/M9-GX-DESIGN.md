# M9 prep: the GX side's CPU cost (design, approved 2026-10-18)

M9 asks for 59.94 fields a second, 16.7 ms a field for everything. mango-jit's profile
(M6-DESIGN) found the GX side alone at about 8 ms a field on Wind Waker's title with no renderer,
before the CPU runs at all, and the Mac a further ~29 ms of CPU time under Metal that mango-gpu's
counters do not explain. This came to Mango as M9 prep, after M4's exit: measure
first, then a design, then code (2026-10-18). The direction below is approved, Stage 1 then Stage
2, with the conditions at the end.

## The measurement

Scratch rdtsc counters (a throwaway worktree, never committed) around the gather pipe
(`Bus::gather`), `Gx::run_fifo`, `Gx::execute`, `Gx::draw` (vertex decode and the renderer's
draw) and `Gx::bp_write` (copies and the renderer's BP hook). run_fast, release, the development PC under the
lock, the last 100 fields of each run, ms a field. The timers themselves add about 2-3 ms in all
(about 440 k reads), so the split is what counts.

Wind Waker's title, fields 1100-1200 (50.5 ms a field in all with no renderer):

| | none | mango-sw | mango-gpu |
|---|---|---|---|
| gather pipe in all | 9.77 | 143.35 | 33.73 |
| per-store bookkeeping (marking, `tell_written`, watermarks; with the GPU, its page reports) | 1.13 | 0.99 | 5.94 |
| framing (`run_fifo`'s copy of the chunk, `feed`'s extend and drain) | 2.04 | 1.78 | 1.68 |
| vertex decode (10,386 draws, 45,870 vertices: ~118 ns a vertex) | 5.43 | 4.96 | 7.77 |
| the renderer's draw | 0.07 | 124.53 | 8.48 |
| BP writes, copies included | 0.11 | 10.13 | 8.86 |

57,886 gather calls a field carry 173 KB, about 3 bytes each. Each runs the command processor,
and 42,698 of those runs (74%) find no whole command.

Melee in its match (the M4 script, fields 3800-3900), none / mango-gpu: the gather pipe 5.99 /
19.59 ms; bookkeeping 0.91 / 6.48, framing 1.57 / 1.64, decode 2.81 / 3.45, the renderer 0.01 /
3.30, BP 0.05 / 4.03. 52,591 calls; 39,340 (75%) find no whole command.

So on the emulation thread the GX costs about 10 ms a field on Wind Waker with no renderer and
20-34 ms with mango-gpu. A third of the no-renderer cost is work no whole command needs. Decode
is the largest single piece. With the GPU, its CPU side and copies (~17 ms) and the page reports
it is sent on every store (~5 ms) dominate.

## Stage 1: cheaper on the emulation thread (same semantics)

Single threaded; when each command executes does not change. Each step is exact: no golden, pin
or state byte moves.

1a. **Parse once.** The command processor keeps the length the command in progress still needs
    and does not run `execute` until the FIFO holds it. It decodes straight from the RAM ring
    (one copy only where a command wraps) instead of `to_vec` plus `extend`/`drain`. Removes the
    ~43 k empty runs a field and the framing: about 2-3 ms on Wind Waker.
1b. **Bookkeeping per range, not per byte.** Mark a store's written range once. Report written
    pages to the renderer only when the GP next runs a whole command, as the renderer's contract
    already says ("before the GP next runs"). About 1 ms with no renderer, about 5 with the GPU.
1c. **Vertex loading.** Cache the decoded VAT format per (vat, CP generation) until a CP register
    write, use a loader specialised per attribute layout, and drop the per-draw `Vec` (one
    reused buffer). Target: half the 118 ns a vertex, 2.5-3 ms on Wind Waker.

Expected: Wind Waker's GX with no renderer from about 10 to about 4 ms a field.

Not done: the gather pipe's 32-byte bursts. Closer to hardware, but it moves when commands
execute (interrupt timing, perhaps pins). A separate decision if ever wanted.

## Stage 2: the renderer's CPU side on its own thread

- Decode, BP state and the PE interrupts (token, finish) stay on the emulation thread, so
  everything the CPU can observe stays sequential.
- The renderer becomes the consumer of an ordered queue. A draw carries its vertices and the
  state snapshot its uniform builder already diffs. Textures and TLUTs are referenced by RAM
  range and the write generation of their pages; the worker reads RAM only through a copy of a
  page taken when the CPU writes a page that a queued draw still reads (copy on write per 4 KB
  page, usually none). Indexed vertex arrays and display lists are read during decode, which
  stays on the emulation thread.
- Every point where the CPU can see the renderer's output already goes through `land`, `frame`,
  `save_state` and EFB peeks, and each blocks until the worker reaches that point in the queue.
  The results cannot depend on thread timing.
- mango-gpu first; mango-sw optionally. Behind a setting, off by default until its exit below.

Expected: about 17 ms of Wind Waker's mango-gpu cost leaves the emulation thread, and the Mac's
~29 ms gap with it (re-measured there).

## Conditions (2026-10-18)

1. **One owner for the store path.** 1b touches the code of mango-jit's pending `store_flags`
   change (`written_page` to WRITTEN|CODE flags and the code-line bitmap). Agree with mango-jit
   before writing 1b: its change lands first and 1b builds on it, or the bulk marking is done
   together, so the per-store fast path is designed once. Marking a range once must still set
   the CODE-line checks the JIT relies on (gathered data can reach code pages by DMA).
2. **Measure every step** as above: alternated pairs, under the lock, Wind Waker 1100-1200 and
   the Melee match; before and after each step, with the exactness gate (the engines lockstep,
   every pin, and state equality against the build before the step at the pinned checkpoints).
   A step that does not pay is reverted, not kept.
3. **Stage 2's determinism by test, not only by construction.** A stress mode sleeps the worker
   a seeded random time before each command. The lockstep, the pins and state equality must hold
   under it. Stage 2 stays off by default until green on the development PC (RTX 5060 Ti) and the Mac (Metal),
   and the Mac's re-measurement is part of its exit.
4. **The renderer side's RAM writes.** List every one (EFB copies to RAM, the bounding box,
   EFB pokes and peeks) and show each blocks at its CPU-visible point. Save states drain the
   queue first; a test shows a state taken with a queue in flight equals one taken after a
   drain.

## Agreed with mango-jit (2026-10-18)

Its `store_flags` change (5f53258 on m6-jit) lands first and 1b builds on it. The contract:
`Bus::mark(a)` is the per-store fast path (one byte of `store_flags[page]` compared with
WRITTEN); `Bus::mark_range(pa, len)` is the bulk path, whose `mark_cold` sets WRITTEN, queues the
page in `written` and, on a CODE page, records the code lines the range touches. So 1b marks a
gathered run with `mark_range` (two calls where the FIFO wraps), and the JIT's code-line checks
come with it. Every RAM writer goes through `mark`/`mark_range` (or `code_written_range` for
writes the CPU cannot see, such as EFB copies). Handing `written` to the renderer may wait until
the GP runs; the CODE checks stay with the write (the JIT reads `code_written()` at every block
end).

## Order

M4's exit first (the card save across a restart). Then 1a, 1b (with mango-jit), 1c, each
measured and gated; then Stage 2 behind its setting, gated the same way and on both machines.
