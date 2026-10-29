//! The block engine (`mango_core::cpu::Compiled`): finds blocks, compiles them with Cranelift,
//! runs them inside `run_fast`'s unpolled runs, and drops them when RAM under them is written.
//!
//! Instructions in `emit::native` compile to native code (step 4c); every other one is a call of
//! `step_one`, which runs it exactly as the unpolled loop does. Integer loads and stores (step
//! 4d) are native on RAM that a DBAT (or real mode) maps (`DMap`), and call `step_one` for
//! everything else. With `JIT_CHECK=1` blocks are native only, a load or store that would need
//! the interpreter ends the block before it, and every run is checked against the interpreter
//! (`verify`), its stores undone first.

use crate::emit::{Emit, native};
use crate::exec::CodeArena;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, Signature, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use mango_core::bus::{Bus, IcacheSet, RAM_SIZE};
use mango_core::cpu::{Compiled, Cpu, Halt, Ran, msr};
use mango_core::state::{Field, Writer};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem::offset_of;
use std::sync::Arc;

/// The block maps' hasher: a multiply-rotate over the key's words. The keys are addresses, not
/// anyone's input, and the default SipHash was a fifth of a JIT run's host instructions
/// (callgrind, gxtest.iso).
#[derive(Default)]
struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(b as u32);
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.0 = (self.0.rotate_left(5) ^ n as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type Map<K, V> = HashMap<K, V, BuildHasherDefault<AddrHasher>>;

/// The most instructions in a block.
const BLOCK_MAX: u32 = 32;
/// A block is compiled the second time execution reaches it (most code that runs once is boot
/// and loader code, not worth compiling).
const HOT: u32 = 2;
/// The arena's size; when it is full every block is dropped and compiling starts over.
const ARENA: usize = 32 << 20;

/// What a block function receives (`extern "C" fn(*mut Ctx) -> u32`).
#[repr(C)]
pub struct Ctx {
    pub(crate) cpu: *mut Cpu,
    pub(crate) bus: *mut Bus,
    /// The unpolled run's MSR: a change ends the block (a poll is due).
    msr: u32,
    /// `Fast::check`: the sources to hold, or None.
    check: Option<u32>,
    halt: Option<Halt>,
    /// The data translation for loads and stores (`DMap::table`).
    pub(crate) dmap: *const u32,
    /// `Bus::jit_view`.
    pub(crate) ram: *mut u8,
    pub(crate) ram_fast: *const usize,
    pub(crate) store_flags: *const u8,
    pub(crate) icache_last: *const u32,
    /// JIT_CHECK: the bytes each store replaced (physical address, size, old big-endian value).
    pub(crate) undo: *mut Vec<(u32, u32, u64)>,
    /// The running block: its physical address and instructions (`icache_line` compares them
    /// with what the instruction cache gives), and how its fetches use the cache.
    block_pa: u32,
    block_ops: *const u32,
    block_len: u32,
    ctl: u32,
    /// The last instruction index `icache_line` ran for (JIT_CHECK replays its cache accesses).
    last_line: u32,
}

/// `DMap::table` entries: the page's physical address, and whether compiled code may read or
/// write it directly (0: always the interpreter).
pub(crate) const MAP_READ: u32 = 1;
pub(crate) const MAP_WRITE: u32 = 2;

/// Compiled loads and stores translate through a table of 2^20 entries, one per 4 KB of
/// effective address, built from the MSR's DR and PR and the DBATs exactly as
/// `Cpu::translate_data` would translate (real mode, or a BAT hit with its PP bits). Only pages
/// wholly in RAM are mapped; the page table's pages are always the interpreter's (it searches
/// the table afresh on every access). A block run picks the table for the CPU's state then; a
/// block ends after `mtspr` to a DBAT, so no block runs on with a stale one.
struct DMap {
    key: (u32, [u32; 8]),
    table: Vec<u32>,
}

impl DMap {
    fn key(cpu: &Cpu) -> (u32, [u32; 8]) {
        (cpu.msr & (msr::DR | msr::PR), cpu.dbat)
    }

    fn build(key: (u32, [u32; 8])) -> DMap {
        let mut table = vec![0u32; 1 << 20];
        let (bits, dbat) = key;
        if bits & msr::DR == 0 {
            for p in 0..RAM_SIZE >> 12 {
                table[p] = (p << 12) as u32 | MAP_READ | MAP_WRITE;
            }
        } else {
            let problem = bits & msr::PR != 0;
            for i in 0..4 {
                // Every page a BAT can cover; `bat_translate` decides (the first valid match).
                let bl = (dbat[2 * i] >> 2) & 0x7FF;
                let start = (dbat[2 * i] & !(bl << 17) & 0xFFFE_0000) as u64;
                for ea in (start..start + (((bl as u64) + 1) << 17)).step_by(0x1000) {
                    let ea = ea as u32;
                    if let Some((pa, attrs)) = Cpu::bat_translate(&dbat, problem, ea) {
                        // Table 7-10: 00 no access, x1 read only, 10 read/write.
                        let pp = attrs & 3;
                        if pp != 0 && pa as usize + 0x1000 <= RAM_SIZE {
                            table[(ea >> 12) as usize] = pa | MAP_READ | if pp == 2 { MAP_WRITE } else { 0 };
                        }
                    }
                }
            }
        }
        DMap { key, table }
    }
}

/// JIT_CHECK: record the bytes a compiled store is about to replace.
extern "C" fn log_store(ctx: *mut Ctx, pa: u32, size: u32) {
    // SAFETY: as in `step_one`; `ram` covers RAM_SIZE bytes and the store is within it.
    let ctx = unsafe { &mut *ctx };
    let mut old = 0u64;
    for k in 0..size {
        old = old << 8 | unsafe { *ctx.ram.add((pa + k) as usize) } as u64;
    }
    unsafe { (*ctx.undo).push((pa, size, old)) };
}

/// Block exits (the function's return value).
const DONE: u32 = 0;
/// The PC left the straight line (a branch taken, an exception) or compiled code was written.
const LEFT: u32 = 1;
const POLL: u32 = 2;
const HALT: u32 = 3;
/// JIT_CHECK: a load or store needs the interpreter; the block stopped before it.
pub(crate) const BAIL: u32 = 4;

impl Ctx {
    /// After a helper made a `&mut Bus`: the RAM and flag pointers derived before it are stale
    /// (`Bus::jit_view`'s SAFETY), so the block gets fresh ones from that reference.
    fn renew_view(&mut self, bus: &mut Bus) {
        let v = bus.jit_view();
        (self.ram, self.ram_fast, self.store_flags, self.icache_last) = (v.ram, v.ram_fast, v.store_flags, v.icache_last);
    }
}

/// One instruction as the unpolled loop runs it, then whether the block may go on.
extern "C" fn step_one(ctx: *mut Ctx, op: u32) -> u32 {
    // SAFETY: `run` builds the context from raw pointers for the duration of the call, and
    // nothing else touches the CPU or the bus meanwhile.
    let ctx = unsafe { &mut *ctx };
    let (cpu, bus) = unsafe { (&mut *ctx.cpu, &mut *ctx.bus) };
    if let Some(sources) = ctx.check {
        cpu.check_unpolled(bus, sources);
    }
    let next = cpu.pc.wrapping_add(4);
    let r = cpu.step_unpolled(bus, op, ctx.msr);
    ctx.renew_view(bus);
    match r {
        Ok(true) => POLL,
        Ok(false) if cpu.pc != next || bus.code_written() => LEFT,
        Ok(false) => DONE,
        Err(h) => {
            ctx.halt = Some(h);
            HALT
        }
    }
}

/// At the block's first instruction, and at each one that starts a 32-byte line, when the line
/// is not the instruction cache's last one: the fetch of that line through the cache, as the
/// interpreter's would be (`Bus::ifetch`: a hit updates the PLRU bits, a miss fills). A block's
/// words are always what a fetch would read (it was built from that, and a write to an uncached
/// line it came from, or such a line leaving the cache with other bytes than RAM's, drops it), so
/// the fetch only keeps the cache in step; JIT_CHECK asserts that it reads the block's words.
extern "C" fn icache_line(ctx: *mut Ctx, i: u32) -> u32 {
    // SAFETY: as in `step_one`; `block_ops` points at `block_len` words of the running block.
    let ctx = unsafe { &mut *ctx };
    let bus = unsafe { &mut *ctx.bus };
    ctx.last_line = i;
    let pa = ctx.block_pa + 4 * i;
    let w = bus.ifetch(pa, ctx.ctl);
    if !ctx.undo.is_null() {
        let n = (ctx.block_len - i).min((32 - (pa & 31)) / 4);
        for k in 0..n {
            let w = if k == 0 { w } else { bus.ifetch(pa + 4 * k, ctx.ctl) };
            assert_eq!(w, unsafe { *ctx.block_ops.add((i + k) as usize) }, "JIT_CHECK: a block's word at {:08x} is not what a fetch reads", pa + 4 * k);
        }
    }
    ctx.renew_view(bus);
    DONE
}

/// `Fast::check` before a native instruction: the cycle count it starts on, then the test.
extern "C" fn check_one(ctx: *mut Ctx, cycles: u64) {
    // SAFETY: as in `step_one`.
    let ctx = unsafe { &mut *ctx };
    let (cpu, bus) = unsafe { (&mut *ctx.cpu, &mut *ctx.bus) };
    cpu.cycles = cycles;
    if let Some(sources) = ctx.check {
        cpu.check_unpolled(bus, sources);
    }
    ctx.renew_view(bus);
}

type BlockFn = extern "C" fn(*mut Ctx) -> u32;

enum Entry {
    /// Seen this many times, not compiled yet.
    Cold(u32),
    /// Not compilable here (a `needs_step` instruction first, or an idle loop the fast loop
    /// skips).
    Never,
    Code {
        f: BlockFn,
        /// The block's instructions (JIT_CHECK runs them on the interpreter).
        ops: Vec<u32>,
        /// Whether the next block may run straight after this one (`run`'s chaining): not after
        /// `mtspr` to a DBAT, whose next access needs the data map chosen afresh.
        chain: bool,
    },
}

/// The JIT.
pub struct Jit {
    isa: Arc<dyn cranelift_codegen::isa::TargetIsa>,
    arena: CodeArena,
    /// By (effective address, physical address).
    blocks: Map<(u32, u32), Entry>,
    /// The blocks built from each 32-byte line of RAM (by physical address >> 5).
    by_line: Map<u32, Vec<(u32, u32)>>,
    ctx: cranelift_codegen::Context,
    fctx: FunctionBuilderContext,
    /// The data translation tables last used, most recent first.
    dmaps: Vec<DMap>,
    undo: Vec<(u32, u32, u64)>,
    /// JIT_CHECK=1: native-only blocks, each run checked against the interpreter.
    pub verify: bool,
    /// Diagnostics.
    pub verified: u64,
    pub compiled: u64,
    pub runs: u64,
    /// Block runs reached by chaining (part of `runs`).
    pub chained: u64,
    pub dropped: u64,
    pub flushes: u64,
}

// SAFETY: the raw code pointers in `blocks` point into `arena`, which the Jit owns and moves
// with it; nothing is shared across threads.
unsafe impl Send for Jit {}

impl Jit {
    pub fn new() -> Result<Jit, String> {
        Ok(Jit {
            isa: crate::host_isa()?,
            arena: CodeArena::new(ARENA).map_err(|e| e.to_string())?,
            blocks: Map::default(),
            by_line: Map::default(),
            ctx: cranelift_codegen::Context::new(),
            fctx: FunctionBuilderContext::new(),
            dmaps: Vec::new(),
            undo: Vec::new(),
            verify: std::env::var("JIT_CHECK").is_ok_and(|v| v == "1"),
            verified: 0,
            compiled: 0,
            runs: 0,
            chained: 0,
            dropped: 0,
            flushes: 0,
        })
    }

    /// Drop the blocks built from code lines written since the last look.
    fn invalidate(&mut self, bus: &mut Bus) {
        for line in bus.take_code_writes() {
            if let Some(keys) = self.by_line.remove(&line) {
                for k in keys {
                    if self.blocks.remove(&k).is_some() {
                        self.dropped += 1;
                    }
                }
            }
        }
    }

    /// The data translation table for the CPU as it is (kept for up to four states: real mode
    /// in exception handlers and translated code alternate).
    fn dmap(&mut self, cpu: &Cpu) -> *const u32 {
        let key = DMap::key(cpu);
        if let Some(i) = self.dmaps.iter().position(|m| m.key == key) {
            if i != 0 {
                let m = self.dmaps.remove(i);
                self.dmaps.insert(0, m);
            }
        } else {
            self.dmaps.insert(0, DMap::build(key));
            self.dmaps.truncate(4);
        }
        self.dmaps[0].table.as_ptr()
    }

    fn flush_all(&mut self, bus: &mut Bus) {
        self.blocks.clear();
        self.by_line.clear();
        self.arena.reset();
        bus.clear_code();
        self.flushes += 1;
    }

    /// The instructions of the block at physical `pa`: up to BLOCK_MAX, not past the page, ending
    /// at a branch or a system call, stopping before an instruction that must be stepped.
    /// Read as the interpreter's fetch would read them (`Bus::ifetch_peek`: the instruction
    /// cache's copy of a line it holds, else RAM, a pending GPU copy landed first), without
    /// touching the cache.
    fn discover(bus: &mut Bus, pa: u32, ctl: u32) -> Vec<u32> {
        let mut ops = Vec::new();
        let room = (0x1000 - (pa & 0xFFF)) / 4;
        for i in 0..BLOCK_MAX.min(room) {
            let op = bus.ifetch_peek(pa + 4 * i, ctl);
            if Cpu::needs_step(op) {
                break;
            }
            ops.push(op);
            if ends_block(op) {
                break;
            }
        }
        ops
    }

    /// One block's code: native instructions inline, the rest as `step_one` calls. `ea` is the
    /// first instruction's address; `check` puts Fast::check's test before each native one.
    fn compile(&mut self, ea: u32, pa: u32, ops: &[u32], check: bool) -> Result<BlockFn, String> {
        let ptr = self.isa.pointer_type();
        let call_conv = self.isa.default_call_conv();
        self.ctx.clear();
        self.ctx.func.signature.call_conv = call_conv;
        self.ctx.func.signature.params.push(AbiParam::new(ptr));
        self.ctx.func.signature.returns.push(AbiParam::new(types::I32));
        let mut helper = Signature::new(call_conv);
        helper.params.push(AbiParam::new(ptr));
        helper.params.push(AbiParam::new(types::I32));
        helper.returns.push(AbiParam::new(types::I32));
        let mut checker = Signature::new(call_conv);
        checker.params.push(AbiParam::new(ptr));
        checker.params.push(AbiParam::new(types::I64));
        let mut b = FunctionBuilder::new(&mut self.ctx.func, &mut self.fctx);
        let sig = b.import_signature(helper);
        let check_sig = b.import_signature(checker);
        let entry = b.create_block();
        let exit = b.create_block();
        b.append_block_param(exit, types::I32);
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let ctx = b.block_params(entry)[0];
        {
            let mut e = Emit::new(&mut b, ptr, ctx);
            let verify = self.verify;
            let mut branch_pc = None;
            for (i, &op) in ops.iter().enumerate() {
                let (i, pc) = (i as u32, ea.wrapping_add(4 * i as u32));
                if i == 0 || pc & 31 == 0 {
                    // The instruction cache, as the interpreter's fetch of this line: nothing to
                    // do when it is the cache's last line, else `icache_line`.
                    let line = (pa + 4 * i) >> 5;
                    let last = e.b.ins().load(ptr, MemFlagsData::trusted(), ctx, offset_of!(Ctx, icache_last) as i32);
                    let last = e.b.ins().load(types::I32, MemFlagsData::trusted(), last, 0);
                    let same = e.b.ins().icmp_imm_u(IntCC::Equal, last, line as i64);
                    let (fetch, go) = (e.b.create_block(), e.b.create_block());
                    e.b.set_cold_block(fetch);
                    e.b.ins().brif(same, go, &[], fetch, &[]);
                    e.b.seal_block(fetch);
                    e.b.switch_to_block(fetch);
                    let f = e.b.ins().iconst(ptr, icache_line as *const () as usize as i64);
                    let iv = e.b.ins().iconst(types::I32, i as i64);
                    e.b.ins().call_indirect(sig, f, &[ctx, iv]);
                    e.b.ins().jump(go, &[]);
                    e.b.seal_block(go);
                    e.b.switch_to_block(go);
                }
                if native(op) {
                    if check {
                        e.call_with_cycles(check_sig, check_one as *const () as usize, i);
                    }
                    if crate::emit::memory(op) {
                        e.memory(pc, op, i, sig, step_one as *const () as usize, exit, verify.then_some(log_store as *const () as usize));
                    } else if let Some(next) = e.insn(pc, op) {
                        branch_pc = Some(next);
                    }
                } else {
                    // The interpreter sees the CPU whole, at this instruction.
                    e.flush();
                    e.store_pc_cycles_static(pc, i);
                    let f = e.b.ins().iconst(ptr, step_one as *const () as usize as i64);
                    let opv = e.b.ins().iconst(types::I32, op as i64);
                    let call = e.b.ins().call_indirect(sig, f, &[ctx, opv]);
                    let r = e.b.inst_results(call)[0];
                    e.forget();
                    let go = e.b.create_block();
                    e.b.ins().brif(r, exit, &[r.into()], go, &[]);
                    e.b.seal_block(go);
                    e.b.switch_to_block(go);
                }
            }
            e.flush();
            let n = ops.len() as u32;
            let end_pc = match branch_pc {
                Some(v) => v,
                None => e.b.ins().iconst(types::I32, ea.wrapping_add(4 * n) as i64),
            };
            e.store_pc_cycles(end_pc, n);
            let done = e.b.ins().iconst(types::I32, DONE as i64);
            e.b.ins().jump(exit, &[done.into()]);
        }
        b.seal_block(entry);
        b.seal_block(exit);
        b.switch_to_block(exit);
        let r = b.block_params(exit)[0];
        b.ins().return_(&[r]);
        b.finalize(self.isa.frontend_config());
        let code = self.ctx.compile(&*self.isa, &mut ControlPlane::default()).map_err(|e| format!("{:?}", e.inner))?;
        if !code.buffer.relocs().is_empty() {
            return Err("a block needs a relocation".into());
        }
        let bytes = code.code_buffer().to_vec();
        let p = self.arena.emit(&bytes).map_err(|e| e.to_string())?.ok_or("arena full")?;
        // SAFETY: the bytes are a complete function of this signature for this host.
        Ok(unsafe { std::mem::transmute::<*const u8, BlockFn>(p) })
    }
}

/// Whether `op` is `mtspr` to a DBAT (DBAT0U..DBAT3L).
fn writes_dbat(op: u32) -> bool {
    op >> 26 == 31 && (op >> 1) & 0x3FF == 467 && (536..=543).contains(&(((op >> 16) & 0x1F) | ((op >> 6) & 0x3E0)))
}

/// Whether `op` ends a block: a branch (b, bc, bclr, bcctr) or a system call.
fn ends_block(op: u32) -> bool {
    match op >> 26 {
        16..=18 => true,
        19 => matches!((op >> 1) & 0x3FF, 16 | 528),
        // mtspr DBAT0U..DBAT3L: the next access translates through the new BATs (`DMap`).
        31 => writes_dbat(op),
        _ => false,
    }
}

/// The CPU as a save state writes it: everything architectural, for JIT_CHECK's comparison.
fn cpu_bytes(cpu: &Cpu) -> Vec<u8> {
    let mut w = Writer::new();
    cpu.put(&mut w);
    w.buf
}

fn ram_be(bus: &Bus, pa: u32, size: u32) -> u64 {
    (0..size).fold(0, |v, k| v << 8 | bus.ram[(pa + k) as usize] as u64)
}

/// JIT_CHECK: the block just ran from `before` (one cycle an instruction, so `cycles` says how
/// many ran: a block can stop before a load or store, BAIL). Undo its stores, run the same
/// instructions on the interpreter from there, and require the same CPU, `Bus::now` and stored
/// bytes. The interpreter's result stands.
/// JIT_CHECK: a checked block's instruction fetches: where it ran, how it used the instruction
/// cache, the last line `icache_line` fetched, and the cache sets as they were before the run.
struct Fetch {
    pa: u32,
    ctl: u32,
    last_line: u32,
    journal: Vec<IcacheSet>,
}

#[allow(clippy::too_many_arguments)]
fn verify(cpu: &mut Cpu, bus: &mut Bus, before: Cpu, now_before: u64, undo: &[(u32, u32, u64)], ops: &[u32], msr: u32, fetch: Fetch) {
    let (jit, jit_now) = (cpu.clone(), bus.now);
    // The instruction cache as the block left it, in the sets it touched; then as it was.
    let touched: Vec<usize> = fetch.journal.iter().map(|s| s.0).collect();
    let jit_sets = bus.icache_sets(&touched);
    bus.icache_restore(&fetch.journal);
    bus.icache_journal_start();
    let wrote: Vec<(u32, u32, u64)> = undo.iter().map(|&(pa, size, _)| (pa, size, ram_be(bus, pa, size))).collect();
    for &(pa, size, old) in undo.iter().rev() {
        for k in 0..size {
            bus.ram[(pa + k) as usize] = (old >> (8 * (size - 1 - k))) as u8;
        }
    }
    let block_pc = before.pc;
    let n = (jit.cycles - before.cycles) as usize;
    *cpu = before;
    bus.now = now_before;
    for (k, &op) in ops[..n].iter().enumerate() {
        // The interpreter's fetch of each instruction through the cache (`Cpu::step`).
        bus.ifetch(fetch.pa + 4 * k as u32, fetch.ctl);
        cpu.step_unpolled(bus, op, msr).expect("the interpreter halted where the JIT did not");
    }
    // The block stopped at a line it had fetched (`icache_line`): the interpreter fetches it next.
    if fetch.last_line == n as u32 && n < ops.len() {
        bus.ifetch(fetch.pa + 4 * n as u32, fetch.ctl);
    }
    let interp_journal = bus.icache_journal_take();
    let mut sets: Vec<usize> = touched.iter().copied().chain(interp_journal.iter().map(|s| s.0)).collect();
    sets.sort_unstable();
    sets.dedup();
    let jit_cache: Vec<IcacheSet> =
        sets.iter().map(|&s| *jit_sets.iter().chain(&interp_journal).find(|e| e.0 == s).expect("a touched set")).collect();
    let cache_differs = jit_cache != bus.icache_sets(&sets);
    let stores_differ = wrote.iter().any(|&(pa, size, v)| ram_be(bus, pa, size) != v);
    if cpu_bytes(&jit) != cpu_bytes(cpu) || jit_now != bus.now || stores_differ || cache_differs {
        let mut diff = String::new();
        if cache_differs {
            diff += " instruction cache";
        }
        for &(pa, size, v) in &wrote {
            let i = ram_be(bus, pa, size);
            if i != v {
                diff += &format!(" [{pa:08x}:{size}] {v:x}/{i:x}");
            }
        }
        for r in 0..32 {
            if jit.gpr[r] != cpu.gpr[r] {
                diff += &format!(" r{r} {:08x}/{:08x}", jit.gpr[r], cpu.gpr[r]);
            }
        }
        for (name, j, i) in
            [("cr", jit.cr, cpu.cr), ("xer", jit.xer, cpu.xer), ("lr", jit.lr, cpu.lr), ("ctr", jit.ctr, cpu.ctr), ("pc", jit.pc, cpu.pc)]
        {
            if j != i {
                diff += &format!(" {name} {j:08x}/{i:08x}");
            }
        }
        if jit.cycles != cpu.cycles || jit_now != bus.now {
            diff += &format!(" cycles {}/{} now {}/{}", jit.cycles, cpu.cycles, jit_now, bus.now);
        }
        // The block's PC, its length and the differences only: never its instructions, which on a
        // title would be a disassembly (CLEAN-ROOM, 2026-10-21).
        panic!(
            "JIT_CHECK: the block at {block_pc:08x} ({} instructions, {n} run) differs from the interpreter (jit/interp):{diff}",
            ops.len()
        );
    }
}

impl Compiled for Jit {
    fn run(&mut self, cpu: &mut Cpu, bus: &mut Bus, pa: u32, horizon: u64, check: Option<u32>) -> Result<Ran, Halt> {
        if bus.code_written() {
            self.invalidate(bus);
        }
        let key = (cpu.pc, pa);
        let entry = self.blocks.entry(key).or_insert(Entry::Cold(0));
        let (f, len) = match entry {
            Entry::Code { f, ops, .. } => (*f, ops.len() as u32),
            Entry::Never => return Ok(Ran::Nothing),
            Entry::Cold(n) => {
                *n += 1;
                if *n < HOT {
                    return Ok(Ran::Nothing);
                }
                let mut ops = Self::discover(bus, pa, cpu.fetch_ctl_quiet(cpu.pc));
                if self.verify {
                    // Native instructions only: nothing in a checked block touches memory.
                    let k = ops.iter().take_while(|&&op| native(op)).count();
                    ops.truncate(k);
                }
                let tail = cpu.pc.wrapping_add(4 * ops.len().saturating_sub(1) as u32);
                let idle = ops.last().is_some_and(|&op| ends_block(op)) && cpu.idle_shaped(bus, cpu.pc, tail);
                if ops.is_empty() || idle {
                    self.blocks.insert(key, Entry::Never);
                    // The whole loop stays the fast loop's: a block from inside it would run the
                    // rest of each iteration, and the skip only sees iterations it steps itself.
                    if idle {
                        for k in 1..ops.len() as u32 {
                            self.blocks.insert((cpu.pc.wrapping_add(4 * k), pa + 4 * k), Entry::Never);
                        }
                    }
                    return Ok(Ran::Nothing);
                }
                let f = match self.compile(cpu.pc, pa, &ops, check.is_some()) {
                    Ok(f) => f,
                    Err(e) if e == "arena full" => {
                        self.flush_all(bus);
                        return Ok(Ran::Nothing);
                    }
                    Err(e) => panic!("mango-jit: compiling the block at {:08x}: {e}", cpu.pc),
                };
                let len = ops.len() as u32;
                bus.set_code(pa, 4 * len);
                for line in pa >> 5..=(pa + 4 * len - 1) >> 5 {
                    self.by_line.entry(line).or_default().push(key);
                }
                let chain = !ops.last().is_some_and(|&op| writes_dbat(op));
                self.blocks.insert(key, Entry::Code { f, ops, chain });
                self.compiled += 1;
                (f, len)
            }
        };
        // Never past the horizon: the instructions there run one at a time, polled in time.
        if cpu.cycles + len as u64 > horizon {
            return Ok(Ran::Nothing);
        }
        let (msr, cycles) = (cpu.msr, cpu.cycles);
        let ctl = cpu.fetch_ctl_quiet(cpu.pc);
        let before = self.verify.then(|| (cpu.clone(), bus.now));
        if before.is_some() {
            bus.icache_journal_start();
        }
        let Some(Entry::Code { ops, .. }) = self.blocks.get(&key) else { unreachable!() };
        let (block_ops, block_len) = (ops.as_ptr(), ops.len() as u32);
        let dmap = self.dmap(cpu);
        self.undo.clear();
        let undo = if self.verify { &mut self.undo as *mut _ } else { std::ptr::null_mut() };
        // The block sees the CPU and the bus only through these raw pointers, and the view is
        // derived from the bus pointer; `cpu` and `bus` are not used again until it returns.
        let (cpu_p, bus_p) = (cpu as *mut Cpu, bus as *mut Bus);
        // SAFETY: `bus_p` comes from a live `&mut Bus`.
        let view = unsafe { (*bus_p).jit_view() };
        let mut ctx = Ctx {
            cpu: cpu_p,
            bus: bus_p,
            msr,
            check,
            halt: None,
            dmap,
            ram: view.ram,
            ram_fast: view.ram_fast,
            store_flags: view.store_flags,
            icache_last: view.icache_last,
            undo,
            block_pa: pa,
            block_ops,
            block_len,
            ctl,
            last_line: u32::MAX,
        };
        self.runs += 1;
        let mut r = f(&mut ctx);
        // Chaining: while a block ends plainly (no poll, no exception, no code written, no
        // DBAT write) and the next one is compiled, in the same 4 KB page (the same fetch
        // translation: MSR and IBATs are unchanged inside an unpolled run) and within the
        // horizon, run it straight away with the same context, rather than going back to the
        // run loop for it. The CPU and bus are read through the block's pointers meanwhile.
        // Not under JIT_CHECK, which checks each block run alone. Under Fast::check the chained
        // blocks carry their own checks (compiled with them).
        if before.is_none() {
            let (page_ea, page_pa) = (key.0 & !0xFFF, pa & !0xFFF);
            let mut chain = matches!(self.blocks.get(&key), Some(Entry::Code { chain: true, .. }));
            while r == DONE && chain {
                // SAFETY: as for the block: the raw pointers are the only access meanwhile.
                let (pc, now_cycles, written) = unsafe { ((*cpu_p).pc, (*cpu_p).cycles, (*bus_p).code_written()) };
                if pc & !0xFFF != page_ea || written {
                    break;
                }
                let next = (pc, page_pa | (pc & 0xFFF));
                let Some(Entry::Code { f: g, ops, chain: c }) = self.blocks.get(&next) else { break };
                if now_cycles + ops.len() as u64 > horizon {
                    break;
                }
                chain = *c;
                (ctx.block_pa, ctx.block_ops, ctx.block_len) = (next.1, ops.as_ptr(), ops.len() as u32);
                self.runs += 1;
                self.chained += 1;
                r = g(&mut ctx);
            }
        }
        let journal = if before.is_some() { bus.icache_journal_take() } else { Vec::new() };
        if r == BAIL && cpu.cycles == cycles {
            // JIT_CHECK: the first instruction needs the interpreter; the block ran nothing. Only
            // Fast::check's helper before it touched anything (Bus::now), and `icache_line` the
            // fetch the interpreter repeats, so put `now` back and let the interpreter run the
            // instruction (`Ran` would bring the loop straight back to this block, forever).
            if let Some((_, now)) = before {
                bus.now = now;
            }
            return Ok(Ran::Nothing);
        }
        if let Some((before, now)) = before {
            let Some(Entry::Code { ops, .. }) = self.blocks.get(&key) else { unreachable!() };
            let fetch = Fetch { pa, ctl, last_line: ctx.last_line, journal };
            verify(cpu, bus, before, now, &self.undo, ops, msr, fetch);
            self.verified += 1;
        }
        match r {
            POLL => Ok(Ran::Poll),
            HALT => Err(ctx.halt.take().expect("a halt")),
            _ => Ok(Ran::Ran),
        }
    }

    fn flush(&mut self, bus: &mut Bus) {
        self.flush_all(bus);
    }

    fn counts(&self) -> (u64, u64) {
        (self.compiled, self.runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data map is chosen by the CPU's state at every block run: remap a DBAT (or leave
    /// translation) between two runs of the same compiled load, and the very next run reads the
    /// new physical page.
    #[test]
    fn a_remapped_dbat_is_seen_by_the_next_block() {
        let mut jit = Jit::new().unwrap();
        let (mut cpu, mut bus) = (Cpu::new(), Bus::new());
        // 3000h: lwz r5,0(r4); b 3000h (fetched in real mode: MSR[IR] off).
        bus.ram_write32(0x3000, (32 << 26) | (5 << 21) | (4 << 16));
        bus.ram_write32(0x3004, (18 << 26) | (-4i32 as u32 & 0x03FF_FFFC));
        bus.ram_write32(0x10_0000, 0x1111_1111);
        bus.ram_write32(0x20_0000, 0x2222_2222);
        // DBAT0: EA 90000000h, 128 KB, supervisor-valid, read/write, onto `pa`.
        let map = |cpu: &mut Cpu, pa: u32| {
            cpu.dbat[0] = 0x9000_0000 | 2;
            cpu.dbat[1] = pa | 2;
        };
        cpu.msr = msr::DR;
        cpu.gpr[4] = 0x9000_0000;
        map(&mut cpu, 0x10_0000);
        let run = |jit: &mut Jit, cpu: &mut Cpu, bus: &mut Bus| {
            cpu.pc = 0x3000;
            cpu.gpr[5] = 0;
            // One block run: the block branches to itself, and chaining would follow it to
            // the horizon.
            jit.run(cpu, bus, 0x3000, cpu.cycles + 2, None).unwrap()
        };
        // The first visit only counts (HOT); the second compiles and runs.
        assert!(matches!(run(&mut jit, &mut cpu, &mut bus), Ran::Nothing));
        assert!(matches!(run(&mut jit, &mut cpu, &mut bus), Ran::Ran));
        assert_eq!(cpu.gpr[5], 0x1111_1111);
        map(&mut cpu, 0x20_0000);
        run(&mut jit, &mut cpu, &mut bus);
        assert_eq!(cpu.gpr[5], 0x2222_2222, "the next block after a DBAT write");
        // Real mode: EA is the physical address.
        cpu.msr = 0;
        cpu.gpr[4] = 0x10_0000;
        run(&mut jit, &mut cpu, &mut bus);
        assert_eq!(cpu.gpr[5], 0x1111_1111, "the next block after MSR[DR] went off");
        // And back, with the BAT as it now is.
        cpu.msr = msr::DR;
        cpu.gpr[4] = 0x9000_0000;
        run(&mut jit, &mut cpu, &mut bus);
        assert_eq!(cpu.gpr[5], 0x2222_2222, "the next block after MSR[DR] came back");
        assert_eq!(jit.compiled, 1, "one block, run under four translations");
    }

    /// An idle loop is left to the fast loop's exact skip, the whole of it: a block compiled from
    /// inside the loop would run each iteration's rest and hide it (the titles' lockstep found
    /// no loop skipped under the JIT). The same machine as `run_fast`, cycle for cycle.
    #[test]
    fn an_idle_loop_is_left_to_the_fast_loop() {
        use mango_core::cpu::Fast;
        let d = |op: u32, t: u32, a: u32, imm: i32| (op << 26) | (t << 21) | (a << 16) | (imm as u32 & 0xFFFF);
        let mtdec = (31 << 26) | (3 << 21) | (22 << 16) | (467 << 1);
        let program = [
            mtdec,                                        // mtdec r3
            d(32, 0, 4, 0),                               // head: lwz r0,0(r4)
            d(10, 0, 0, 0),                               // cmplwi r0,0
            (16 << 26) | (12 << 21) | (2 << 16) | 0xFFF8, // beq head
            d(14, 5, 5, 1),                               // addi r5,r5,1 (released)
            18 << 26,                                     // b .
        ];
        // The decrementer's handler: li r6,1; stw r6,0(r7); rfi.
        let handler = [d(14, 6, 0, 1), d(36, 6, 7, 0), (19 << 26) | (50 << 1)];
        let run = |jit: Option<&mut Jit>| {
            let (mut cpu, mut bus) = (Cpu::new(), Bus::new());
            mango_core::boot::ipl_cpu_state(&mut cpu);
            for (i, w) in program.iter().enumerate() {
                bus.ram_write32(0x3100 + 4 * i as u32, *w);
            }
            for (i, w) in handler.iter().enumerate() {
                bus.ram_write32(0x900 + 4 * i as u32, *w);
            }
            cpu.pc = 0x8000_3100;
            cpu.msr |= msr::EE;
            (cpu.gpr[3], cpu.gpr[4], cpu.gpr[7]) = (1000, 0x8020_0000, 0x0020_0000);
            let mut fast = Fast::default();
            match jit {
                Some(j) => cpu.run_compiled(&mut bus, 30_000, &mut fast, Some(j)).unwrap(),
                None => cpu.run_fast(&mut bus, 30_000, &mut fast).unwrap(),
            }
            (cpu.pc, cpu.cycles, cpu.gpr, cpu.msr, bus.now, fast.skipped)
        };
        let mut jit = Jit::new().unwrap();
        let (with_jit, alone) = (run(Some(&mut jit)), run(None));
        assert_eq!(with_jit.2[5], 1, "the loop ended");
        assert!(with_jit.5 > 0, "the loop was skipped");
        assert_eq!(with_jit, alone);
    }
}
