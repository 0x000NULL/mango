//! The block engine (`mango_core::cpu::Compiled`): finds blocks, compiles them with Cranelift,
//! runs them inside `run_fast`'s unpolled runs, and drops them when RAM under them is written.
//!
//! Instructions in `emit::native` compile to native code (step 4c); every other one is a call of
//! `step_one`, which runs it exactly as the unpolled loop does. With `JIT_CHECK=1` blocks are
//! native only, and every run of one is checked against the interpreter (`verify`).

use crate::emit::{Emit, native};
use crate::exec::CodeArena;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{AbiParam, InstBuilder, Signature, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use mango_core::bus::Bus;
use mango_core::cpu::{Compiled, Cpu, Halt, Ran};
use mango_core::state::{Field, Writer};
use std::collections::HashMap;
use std::sync::Arc;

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
}

/// Block exits (the function's return value).
const DONE: u32 = 0;
/// The PC left the straight line (a branch taken, an exception) or compiled code was written.
const LEFT: u32 = 1;
const POLL: u32 = 2;
const HALT: u32 = 3;

/// One instruction as the unpolled loop runs it, then whether the block may go on.
extern "C" fn step_one(ctx: *mut Ctx, op: u32) -> u32 {
    // SAFETY: `run` builds the context from live references for the duration of the call, and
    // nothing else touches the CPU or the bus meanwhile.
    let ctx = unsafe { &mut *ctx };
    let (cpu, bus) = unsafe { (&mut *ctx.cpu, &mut *ctx.bus) };
    if let Some(sources) = ctx.check {
        cpu.check_unpolled(bus, sources);
    }
    let next = cpu.pc.wrapping_add(4);
    match cpu.step_unpolled(bus, op, ctx.msr) {
        Ok(true) => POLL,
        Ok(false) if cpu.pc != next || bus.code_written() => LEFT,
        Ok(false) => DONE,
        Err(h) => {
            ctx.halt = Some(h);
            HALT
        }
    }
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
    },
}

/// The JIT.
pub struct Jit {
    isa: Arc<dyn cranelift_codegen::isa::TargetIsa>,
    arena: CodeArena,
    /// By (effective address, physical address).
    blocks: HashMap<(u32, u32), Entry>,
    /// The blocks built from each 32-byte line of RAM (by physical address >> 5).
    by_line: HashMap<u32, Vec<(u32, u32)>>,
    ctx: cranelift_codegen::Context,
    fctx: FunctionBuilderContext,
    /// JIT_CHECK=1: native-only blocks, each run checked against the interpreter.
    pub verify: bool,
    /// Diagnostics.
    pub verified: u64,
    pub compiled: u64,
    pub runs: u64,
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
            blocks: HashMap::new(),
            by_line: HashMap::new(),
            ctx: cranelift_codegen::Context::new(),
            fctx: FunctionBuilderContext::new(),
            verify: std::env::var("JIT_CHECK").is_ok_and(|v| v == "1"),
            verified: 0,
            compiled: 0,
            runs: 0,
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

    fn flush_all(&mut self, bus: &mut Bus) {
        self.blocks.clear();
        self.by_line.clear();
        self.arena.reset();
        bus.clear_code();
        self.flushes += 1;
    }

    /// The instructions of the block at physical `pa`: up to BLOCK_MAX, not past the page, ending
    /// at a branch or a system call, stopping before an instruction that must be stepped.
    /// Fetched as the interpreter fetches (`Bus::read32`, which lands a pending GPU copy first).
    fn discover(bus: &mut Bus, pa: u32) -> Vec<u32> {
        let mut ops = Vec::new();
        let room = (0x1000 - (pa & 0xFFF)) / 4;
        for i in 0..BLOCK_MAX.min(room) {
            let op = bus.read32(pa + 4 * i);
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
    fn compile(&mut self, ea: u32, ops: &[u32], check: bool) -> Result<BlockFn, String> {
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
            let mut branch_pc = None;
            for (i, &op) in ops.iter().enumerate() {
                let (i, pc) = (i as u32, ea.wrapping_add(4 * i as u32));
                if native(op) {
                    if check {
                        e.call_with_cycles(check_sig, check_one as *const () as usize, i);
                    }
                    if let Some(next) = e.insn(pc, op) {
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

/// Whether `op` ends a block: a branch (b, bc, bclr, bcctr) or a system call.
fn ends_block(op: u32) -> bool {
    match op >> 26 {
        16..=18 => true,
        19 => matches!((op >> 1) & 0x3FF, 16 | 528),
        _ => false,
    }
}

/// The CPU as a save state writes it: everything architectural, for JIT_CHECK's comparison.
fn cpu_bytes(cpu: &Cpu) -> Vec<u8> {
    let mut w = Writer::new();
    cpu.put(&mut w);
    w.buf
}

/// JIT_CHECK: the block just ran from `before`; run the same instructions on the interpreter from
/// there and require the same CPU and `Bus::now`. The interpreter's result stands.
fn verify(cpu: &mut Cpu, bus: &mut Bus, before: Cpu, now_before: u64, ops: &[u32], msr: u32) {
    let (jit, jit_now) = (cpu.clone(), bus.now);
    let block_pc = before.pc;
    *cpu = before;
    bus.now = now_before;
    for &op in ops {
        let next = cpu.pc.wrapping_add(4);
        let poll = cpu.step_unpolled(bus, op, msr).expect("the interpreter halted where the JIT did not");
        if poll || cpu.pc != next {
            break;
        }
    }
    if cpu_bytes(&jit) != cpu_bytes(cpu) || jit_now != bus.now {
        let mut diff = String::new();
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
        let words: Vec<String> = ops.iter().map(|o| format!("{o:08x}")).collect();
        panic!("JIT_CHECK: the block at {block_pc:08x} [{}] differs from the interpreter (jit/interp):{diff}", words.join(" "));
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
            Entry::Code { f, ops } => (*f, ops.len() as u32),
            Entry::Never => return Ok(Ran::Nothing),
            Entry::Cold(n) => {
                *n += 1;
                if *n < HOT {
                    return Ok(Ran::Nothing);
                }
                let mut ops = Self::discover(bus, pa);
                if self.verify {
                    // Native instructions only: nothing in a checked block touches memory.
                    let k = ops.iter().take_while(|&&op| native(op)).count();
                    ops.truncate(k);
                }
                let tail = cpu.pc.wrapping_add(4 * ops.len().saturating_sub(1) as u32);
                let idle = ops.last().is_some_and(|&op| ends_block(op)) && cpu.idle_shaped(bus, cpu.pc, tail);
                if ops.is_empty() || idle {
                    self.blocks.insert(key, Entry::Never);
                    return Ok(Ran::Nothing);
                }
                let f = match self.compile(cpu.pc, &ops, check.is_some()) {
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
                self.blocks.insert(key, Entry::Code { f, ops });
                self.compiled += 1;
                (f, len)
            }
        };
        // Never past the horizon: the instructions there run one at a time, polled in time.
        if cpu.cycles + len as u64 > horizon {
            return Ok(Ran::Nothing);
        }
        let msr = cpu.msr;
        let before = self.verify.then(|| (cpu.clone(), bus.now));
        let mut ctx = Ctx { cpu: cpu as *mut Cpu, bus: bus as *mut Bus, msr, check, halt: None };
        self.runs += 1;
        let r = f(&mut ctx);
        if let Some((before, now)) = before {
            let Some(Entry::Code { ops, .. }) = self.blocks.get(&key) else { unreachable!() };
            verify(cpu, bus, before, now, ops, msr);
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
