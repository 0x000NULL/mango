//! Gekko instructions to Cranelift IR (M6 step 4c). Each instruction here mirrors its case in
//! mango-core's interpreter (`cpu/interp.rs`) exactly; anything not here is a call of `step_one`
//! (the interpreter). JIT_CHECK compares every native block against the interpreter.
//!
//! The block keeps GPRs, CR, XER, LR and CTR in Cranelift variables, loaded from the CPU on first
//! use and stored back before every call that can see them and at the block's end. PC, the cycle
//! count and `Bus::now` are written exactly as the interpreter leaves them.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{AbiParam, Block, InstBuilder, MemFlagsData, SigRef, Signature, Type, Value, types};
use cranelift_frontend::{FunctionBuilder, Variable};
use mango_core::bus::Bus;
use mango_core::cpu::Cpu;
use std::mem::offset_of;

const I32: Type = types::I32;
const I64: Type = types::I64;

/// The registers the block keeps: GPRs 0-31, then these.
const CR: usize = 32;
const XER: usize = 33;
const LR: usize = 34;
const CTR: usize = 35;
const NREGS: usize = 36;

fn reg_offset(r: usize) -> i32 {
    (match r {
        0..=31 => offset_of!(Cpu, gpr) + 4 * r,
        CR => offset_of!(Cpu, cr),
        XER => offset_of!(Cpu, xer),
        LR => offset_of!(Cpu, lr),
        _ => offset_of!(Cpu, ctr),
    }) as i32
}

#[derive(Clone, Copy, PartialEq)]
enum St {
    Unloaded,
    Clean,
    Dirty,
}

/// Whether `op` is an integer load or store of the D form (lwz, lbz, lhz, lha, stw, stb, sth
/// and their update forms), which `Emit::memory` compiles.
pub fn memory(op: u32) -> bool {
    (32..=45).contains(&(op >> 26))
}

/// Whether the native set covers `op` (else the block calls the interpreter for it).
pub fn native(op: u32) -> bool {
    if memory(op) {
        return true;
    }
    match op >> 26 {
        7 | 8 | 10..=16 | 18 | 20 | 21 | 23..=29 => true,
        19 => matches!((op >> 1) & 0x3FF, 0 | 16 | 33 | 129 | 150 | 193 | 225 | 257 | 289 | 417 | 449 | 528),
        31 => {
            let xo = (op >> 1) & 0x3FF;
            match xo & 0x1FF {
                8 | 10 | 11 | 40 | 75 | 104 | 136 | 138 | 200 | 202 | 232 | 234 | 235 | 266 => return true,
                _ => {}
            }
            match xo {
                0 | 19 | 24 | 26 | 28 | 32 | 60 | 124 | 144 | 284 | 316 | 412 | 444 | 476 | 536 | 792 | 824 | 922 | 954 => true,
                // mfspr / mtspr of XER, LR, CTR
                339 | 467 => matches!(((op >> 16) & 0x1F) | ((op >> 6) & 0x3E0), 1 | 8 | 9),
                _ => false,
            }
        }
        _ => false,
    }
}

pub struct Emit<'a, 'b> {
    pub b: &'a mut FunctionBuilder<'b>,
    ptr: Type,
    ctx: Value,
    cpu: Value,
    bus: Value,
    vars: [Variable; NREGS],
    st: [St; NREGS],
    /// The cycle count at the block's start (I64).
    c0: Value,
    /// `log_store`'s signature, once imported.
    log_sig: Option<SigRef>,
}

impl<'a, 'b> Emit<'a, 'b> {
    pub fn new(b: &'a mut FunctionBuilder<'b>, ptr: Type, ctx: Value) -> Self {
        let vars = std::array::from_fn(|_| b.declare_var(I32));
        let cpu = b.ins().load(ptr, MemFlagsData::trusted(), ctx, offset_of!(crate::jit::Ctx, cpu) as i32);
        let bus = b.ins().load(ptr, MemFlagsData::trusted(), ctx, offset_of!(crate::jit::Ctx, bus) as i32);
        let c0 = b.ins().load(I64, MemFlagsData::trusted(), cpu, offset_of!(Cpu, cycles) as i32);
        Emit { b, ptr, ctx, cpu, bus, vars, st: [St::Unloaded; NREGS], c0, log_sig: None }
    }

    fn get(&mut self, r: usize) -> Value {
        if self.st[r] == St::Unloaded {
            let v = self.b.ins().load(I32, MemFlagsData::trusted(), self.cpu, reg_offset(r));
            self.b.def_var(self.vars[r], v);
            self.st[r] = St::Clean;
        }
        self.b.use_var(self.vars[r])
    }

    fn set(&mut self, r: usize, v: Value) {
        self.b.def_var(self.vars[r], v);
        self.st[r] = St::Dirty;
    }

    /// Store every register changed, so a call (or the block's end) sees the CPU whole.
    pub fn flush(&mut self) {
        for r in 0..NREGS {
            if self.st[r] == St::Dirty {
                let v = self.b.use_var(self.vars[r]);
                self.b.ins().store(MemFlagsData::trusted(), v, self.cpu, reg_offset(r));
                self.st[r] = St::Clean;
            }
        }
    }

    /// After a call that may have changed any register: read them again from the CPU.
    pub fn forget(&mut self) {
        self.st = [St::Unloaded; NREGS];
    }

    fn k(&mut self, v: u32) -> Value {
        self.b.ins().iconst(I32, v as i64)
    }

    /// The CPU's PC and cycle count as the interpreter leaves them after `i` instructions of the
    /// block, the next one at `pc`; and `Bus::now` as it was set for the last of them.
    pub fn store_pc_cycles(&mut self, pc: Value, i: u32) {
        self.b.ins().store(MemFlagsData::trusted(), pc, self.cpu, offset_of!(Cpu, pc) as i32);
        let c = self.b.ins().iadd_imm_s(self.c0, i as i64);
        self.b.ins().store(MemFlagsData::trusted(), c, self.cpu, offset_of!(Cpu, cycles) as i32);
        if i > 0 {
            let now = self.b.ins().iadd_imm_s(self.c0, i as i64 - 1);
            self.b.ins().store(MemFlagsData::trusted(), now, self.bus, offset_of!(Bus, now) as i32);
        }
    }

    pub fn store_pc_cycles_static(&mut self, pc: u32, i: u32) {
        let pc = self.k(pc);
        self.store_pc_cycles(pc, i);
    }

    /// A call of a helper `fn(ctx, I64)` with the cycle count of instruction `i` (Fast::check).
    pub fn call_with_cycles(&mut self, sig: SigRef, f: usize, i: u32) {
        let f = self.b.ins().iconst(self.ptr, f as i64);
        let c = self.b.ins().iadd_imm_s(self.c0, i as i64);
        let ctx = self.ctx;
        self.b.ins().call_indirect(sig, f, &[ctx, c]);
    }

    fn ctx_field(&mut self, offset: usize) -> Value {
        let ctx = self.ctx;
        self.b.ins().load(self.ptr, MemFlagsData::trusted(), ctx, offset as i32)
    }

    // ---- loads and stores --------------------------------------------------------------------

    /// The integer load or store `op` at `pc`, instruction `i` of the block (`memory(op)`).
    ///
    /// Directly on RAM when the data map gives the page (`MAP_READ`/`MAP_WRITE`), the access
    /// stays within it, no GPU copy is pending (`ram_fast`) and, for a store, the page's
    /// `store_flags` byte is exactly WRITTEN (`Bus::mark` would do nothing: no compiled code
    /// there, the page already reported). That is `Cpu::read*`/`write*` and the Bus fast paths,
    /// with nothing to record. Otherwise `step_one` runs the instruction as the interpreter does
    /// (the page table, hardware registers, faults, marking); with `log` (JIT_CHECK) the block
    /// leaves before it instead (BAIL), and each direct store records what it replaces.
    #[allow(clippy::too_many_arguments)]
    pub fn memory(&mut self, pc: u32, op: u32, i: u32, sig: SigRef, step: usize, exit: Block, log: Option<usize>) {
        let primary = op >> 26;
        let (d, a) = (((op >> 21) & 31) as usize, ((op >> 16) & 31) as usize);
        let simm = op as u16 as i16 as i64;
        let update = primary & 1 == 1 && a != 0;
        let store = matches!(primary, 36..=39 | 44 | 45);
        let size: u32 = match primary {
            32 | 33 | 36 | 37 => 4,
            34 | 35 | 38 | 39 => 1,
            _ => 2,
        };
        // Everything the instruction reads, before the paths part (both see it defined).
        let base = self.base(a);
        let ea = self.b.ins().iadd_imm_s(base, simm);
        let src = store.then(|| self.get(d));
        // The interpreter's path sees the CPU whole; on the direct path this costs the stores of
        // the registers changed since the last flush.
        self.flush();

        let dmap = self.ctx_field(offset_of!(crate::jit::Ctx, dmap));
        let page = self.b.ins().ushr_imm_u(ea, 12);
        let page = self.b.ins().uextend(self.ptr, page);
        let at = self.b.ins().ishl_imm_u(page, 2);
        let at = self.b.ins().iadd(dmap, at);
        let entry = self.b.ins().load(I32, MemFlagsData::trusted(), at, 0);
        let need = if store { crate::jit::MAP_WRITE } else { crate::jit::MAP_READ };
        let mapped = self.b.ins().band_imm_u(entry, need as i64);
        let mapped = self.b.ins().icmp_imm_u(IntCC::NotEqual, mapped, 0);
        let low = self.b.ins().band_imm_u(ea, 0xFFF);
        let fits = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThanOrEqual, low, (0x1000 - size) as i64);
        let rfp = self.ctx_field(offset_of!(crate::jit::Ctx, ram_fast));
        let rf = self.b.ins().load(self.ptr, MemFlagsData::trusted(), rfp, 0);
        let quiet = self.b.ins().icmp_imm_u(IntCC::NotEqual, rf, 0);
        let pa_page = self.b.ins().band_imm_u(entry, !0xFFFi64 & 0xFFFF_FFFF);
        let pa = self.b.ins().bor(pa_page, low);
        let ok = self.b.ins().band(mapped, fits);
        let mut ok = self.b.ins().band(ok, quiet);
        if store {
            let flags = self.ctx_field(offset_of!(crate::jit::Ctx, store_flags));
            let fpage = self.b.ins().ushr_imm_u(pa, 12);
            let fpage = self.b.ins().uextend(self.ptr, fpage);
            let fat = self.b.ins().iadd(flags, fpage);
            let f = self.b.ins().uload8(I32, MemFlagsData::trusted(), fat, 0);
            let plain = self.b.ins().icmp_imm_u(IntCC::Equal, f, mango_core::bus::WRITTEN as i64);
            ok = self.b.ins().band(ok, plain);
        }
        let (direct, slow, merge) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.ins().brif(ok, direct, &[], slow, &[]);
        self.b.seal_block(direct);
        self.b.seal_block(slow);

        // Directly on RAM.
        self.b.switch_to_block(direct);
        let ram = self.ctx_field(offset_of!(crate::jit::Ctx, ram));
        let off = self.b.ins().uextend(self.ptr, pa);
        let addr = self.b.ins().iadd(ram, off);
        let flags = MemFlagsData::trusted();
        if let Some(src) = src {
            if let Some(log) = log {
                let sig = match self.log_sig {
                    Some(s) => s,
                    None => {
                        let mut s = Signature::new(self.b.func.signature.call_conv);
                        s.params.extend([AbiParam::new(self.ptr), AbiParam::new(I32), AbiParam::new(I32)]);
                        let s = self.b.import_signature(s);
                        self.log_sig = Some(s);
                        s
                    }
                };
                let (f, n, ctx) = (self.b.ins().iconst(self.ptr, log as i64), self.k(size), self.ctx);
                self.b.ins().call_indirect(sig, f, &[ctx, pa, n]);
            }
            match size {
                4 => {
                    let v = self.b.ins().bswap(src);
                    self.b.ins().store(flags, v, addr, 0);
                }
                2 => {
                    let h = self.b.ins().ireduce(types::I16, src);
                    let v = self.b.ins().bswap(h);
                    self.b.ins().store(flags, v, addr, 0);
                }
                _ => {
                    self.b.ins().istore8(flags, src, addr, 0);
                }
            }
        } else {
            let v = match size {
                4 => {
                    let w = self.b.ins().load(I32, flags, addr, 0);
                    self.b.ins().bswap(w)
                }
                2 => {
                    let h = self.b.ins().load(types::I16, flags, addr, 0);
                    let h = self.b.ins().bswap(h);
                    if matches!(primary, 42 | 43) { self.b.ins().sextend(I32, h) } else { self.b.ins().uextend(I32, h) }
                }
                _ => self.b.ins().uload8(I32, flags, addr, 0),
            };
            self.b.def_var(self.vars[d], v);
        }
        if update {
            self.b.def_var(self.vars[a], ea);
        }
        self.b.ins().jump(merge, &[]);

        // The interpreter.
        self.b.switch_to_block(slow);
        self.store_pc_cycles_static(pc, i);
        if log.is_some() {
            let r = self.k(crate::jit::BAIL);
            self.b.ins().jump(exit, &[r.into()]);
        } else {
            let (f, opv, ctx) = (self.b.ins().iconst(self.ptr, step as i64), self.k(op), self.ctx);
            let call = self.b.ins().call_indirect(sig, f, &[ctx, opv]);
            let r = self.b.inst_results(call)[0];
            let go = self.b.create_block();
            self.b.ins().brif(r, exit, &[r.into()], go, &[]);
            self.b.seal_block(go);
            self.b.switch_to_block(go);
            // A load or store changes only rD and rA (with update); the rest is as flushed.
            if !store {
                let v = self.b.ins().load(I32, MemFlagsData::trusted(), self.cpu, reg_offset(d));
                self.b.def_var(self.vars[d], v);
            }
            if update {
                let v = self.b.ins().load(I32, MemFlagsData::trusted(), self.cpu, reg_offset(a));
                self.b.def_var(self.vars[a], v);
            }
            self.b.ins().jump(merge, &[]);
        }
        self.b.seal_block(merge);
        self.b.switch_to_block(merge);
        if !store {
            self.st[d] = St::Dirty;
        }
        if update {
            self.st[a] = St::Dirty;
        }
    }

    // ---- CR and XER --------------------------------------------------------------------------

    fn so(&mut self) -> Value {
        let x = self.get(XER);
        self.b.ins().ushr_imm_u(x, 31)
    }

    /// CR field `n` from LT/GT (I8 booleans): 8, 4 or 2, with SO.
    fn compare(&mut self, n: u32, lt: Value, gt: Value) {
        let (eight, four, two) = (self.k(8), self.k(4), self.k(2));
        let g = self.b.ins().select(gt, four, two);
        let bits = self.b.ins().select(lt, eight, g);
        let so = self.so();
        let bits = self.b.ins().bor(bits, so);
        self.set_cr_field(n, bits);
    }

    fn set_cr_field(&mut self, n: u32, bits: Value) {
        let shift = 28 - 4 * n;
        let cr = self.get(CR);
        let keep = self.b.ins().band_imm_u(cr, !(0xFi64 << shift) & 0xFFFF_FFFF);
        let bits = self.b.ins().ishl_imm_u(bits, shift as i64);
        let v = self.b.ins().bor(keep, bits);
        self.set(CR, v);
    }

    fn update_cr0(&mut self, r: Value) {
        let lt = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let gt = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, r, 0);
        self.compare(0, lt, gt);
    }

    fn set_ca(&mut self, ca: Value) {
        let x = self.get(XER);
        let x = self.b.ins().band_imm_u(x, !0x2000_0000i64 & 0xFFFF_FFFF);
        let ca = self.b.ins().uextend(I32, ca);
        let ca = self.b.ins().ishl_imm_u(ca, 29);
        let v = self.b.ins().bor(x, ca);
        self.set(XER, v);
    }

    /// OV, and SO with it (sticky): `set_xer_ov`.
    fn set_ov(&mut self, ov: Value) {
        let x = self.get(XER);
        let x = self.b.ins().band_imm_u(x, !0x4000_0000i64 & 0xFFFF_FFFF);
        let (on, off) = (self.k(0xC000_0000), self.k(0));
        let bits = self.b.ins().select(ov, on, off);
        let v = self.b.ins().bor(x, bits);
        self.set(XER, v);
    }

    fn cr_bit(&mut self, bit: u32) -> Value {
        let cr = self.get(CR);
        let v = self.b.ins().ushr_imm_u(cr, (31 - bit) as i64);
        self.b.ins().band_imm_u(v, 1)
    }

    /// a + b + c (c 0 or 1, I32) with the carry out and the signed overflow (`add3`).
    fn add3(&mut self, a: Value, b: Value, c: Value) -> (Value, Value, Value) {
        let (wa, wb, wc) = (self.b.ins().uextend(I64, a), self.b.ins().uextend(I64, b), self.b.ins().uextend(I64, c));
        let w = self.b.ins().iadd(wa, wb);
        let w = self.b.ins().iadd(w, wc);
        let r = self.b.ins().ireduce(I32, w);
        let ca = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, w, 0xFFFF_FFFF);
        let x = self.b.ins().bxor(a, r);
        let y = self.b.ins().bxor(b, r);
        let o = self.b.ins().band(x, y);
        let ov = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, o, 0);
        (r, ca, ov)
    }

    fn ca_value(&mut self) -> Value {
        let x = self.get(XER);
        let v = self.b.ins().ushr_imm_u(x, 29);
        self.b.ins().band_imm_u(v, 1)
    }

    /// rA|0
    fn base(&mut self, a: usize) -> Value {
        if a == 0 { self.k(0) } else { self.get(a) }
    }

    // ---- instructions ------------------------------------------------------------------------

    /// One native instruction at `pc` (`native(op)` holds). For a branch, the PC that follows
    /// (the next instruction or the target); None for anything else.
    pub fn insn(&mut self, pc: u32, op: u32) -> Option<Value> {
        let (d, a, b) = (((op >> 21) & 31) as usize, ((op >> 16) & 31) as usize, ((op >> 11) & 31) as usize);
        let simm = op as u16 as i16 as i32 as u32;
        let uimm = op & 0xFFFF;
        let rc = op & 1 != 0;
        match op >> 26 {
            7 => {
                let x = self.get(a);
                let v = self.b.ins().imul_imm_s(x, simm as i32 as i64);
                self.set(d, v);
            }
            8 => {
                let x = self.get(a);
                let nx = self.b.ins().bnot(x);
                let (k, one) = (self.k(simm), self.k(1));
                let (r, ca, _) = self.add3(nx, k, one);
                self.set(d, r);
                self.set_ca(ca);
            }
            10 => {
                let x = self.get(a);
                let lt = self.b.ins().icmp_imm_u(IntCC::UnsignedLessThan, x, uimm as i64);
                let gt = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, x, uimm as i64);
                self.compare(d as u32 >> 2, lt, gt);
            }
            11 => {
                let x = self.get(a);
                let lt = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, simm as i32 as i64);
                let gt = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, x, simm as i32 as i64);
                self.compare(d as u32 >> 2, lt, gt);
            }
            12 | 13 => {
                let x = self.get(a);
                let (k, zero) = (self.k(simm), self.k(0));
                let (r, ca, _) = self.add3(x, k, zero);
                self.set(d, r);
                self.set_ca(ca);
                if op >> 26 == 13 {
                    self.update_cr0(r);
                }
            }
            14 | 15 => {
                let x = self.base(a);
                let imm = if op >> 26 == 14 { simm } else { op << 16 };
                let v = self.b.ins().iadd_imm_s(x, imm as i32 as i64);
                self.set(d, v);
            }
            16 => {
                if op & 1 != 0 {
                    let next = self.k(pc.wrapping_add(4));
                    self.set(LR, next);
                }
                let ok = self.branch_cond(op, true);
                let bd = (op & 0xFFFC) as u16 as i16 as i32 as u32;
                let target = if op & 2 != 0 { bd } else { pc.wrapping_add(bd) };
                let (t, n) = (self.k(target), self.k(pc.wrapping_add(4)));
                return Some(self.b.ins().select(ok, t, n));
            }
            18 => {
                let li = ((op & 0x03FF_FFFC) << 6) as i32 >> 6;
                if op & 1 != 0 {
                    let next = self.k(pc.wrapping_add(4));
                    self.set(LR, next);
                }
                let target = if op & 2 != 0 { li as u32 } else { pc.wrapping_add(li as u32) };
                return Some(self.k(target));
            }
            19 => return self.op19(pc, op),
            20 | 21 | 23 => {
                let s = self.get(d);
                let r = if op >> 26 == 23 {
                    let n = self.get(b);
                    let n = self.b.ins().band_imm_u(n, 31);
                    self.b.ins().rotl(s, n)
                } else {
                    self.b.ins().rotl_imm_u(s, ((op >> 11) & 31) as i64)
                };
                let m = mango_core::cpu::rot_mask((op >> 6) & 31, (op >> 1) & 31);
                let v = self.b.ins().band_imm_u(r, m as i64);
                let v = if op >> 26 == 20 {
                    let old = self.get(a);
                    let keep = self.b.ins().band_imm_u(old, !m as i64);
                    self.b.ins().bor(v, keep)
                } else {
                    v
                };
                self.set(a, v);
                if rc {
                    self.update_cr0(v);
                }
            }
            24..=29 => {
                let s = self.get(d);
                let k = if matches!(op >> 26, 25 | 27 | 29) { uimm << 16 } else { uimm };
                let v = match op >> 26 {
                    24 | 25 => self.b.ins().bor_imm_u(s, k as i64),
                    26 | 27 => self.b.ins().bxor_imm_u(s, k as i64),
                    _ => self.b.ins().band_imm_u(s, k as i64),
                };
                self.set(a, v);
                if op >> 26 >= 28 {
                    self.update_cr0(v);
                }
            }
            31 => self.op31(op, d, a, b, rc),
            _ => unreachable!("not native: {op:08x}"),
        }
        None
    }

    /// The BO/BI test (`branch_cond`), decrementing CTR when BO[2] is clear and `ctr_ok` allows.
    fn branch_cond(&mut self, op: u32, decrement: bool) -> Value {
        let (bo, bi) = ((op >> 21) & 31, (op >> 16) & 31);
        let ctr_ok = if bo & 0x04 != 0 || !decrement {
            None
        } else {
            let c = self.get(CTR);
            let c = self.b.ins().iadd_imm_s(c, -1);
            self.set(CTR, c);
            Some(if bo & 0x02 != 0 { self.b.ins().icmp_imm_u(IntCC::Equal, c, 0) } else { self.b.ins().icmp_imm_u(IntCC::NotEqual, c, 0) })
        };
        let cond_ok = if bo & 0x10 != 0 {
            None
        } else {
            let bit = self.cr_bit(bi);
            Some(self.b.ins().icmp_imm_u(IntCC::Equal, bit, (bo & 0x08 != 0) as i64))
        };
        match (ctr_ok, cond_ok) {
            (Some(x), Some(y)) => self.b.ins().band(x, y),
            (Some(x), None) | (None, Some(x)) => x,
            (None, None) => self.b.ins().iconst(types::I8, 1),
        }
    }

    fn op19(&mut self, pc: u32, op: u32) -> Option<Value> {
        let xo = (op >> 1) & 0x3FF;
        let (bt, ba, bb) = ((op >> 21) & 31, (op >> 16) & 31, (op >> 11) & 31);
        match xo {
            0 => {
                let cr = self.get(CR);
                let f = self.b.ins().ushr_imm_u(cr, (28 - 4 * (ba >> 2)) as i64);
                let f = self.b.ins().band_imm_u(f, 0xF);
                self.set_cr_field(bt >> 2, f);
                None
            }
            150 => None, // isync
            16 | 528 => {
                // bclr: the target is LR before LK writes it. bcctr: no CTR decrement.
                let src = if xo == 16 { LR } else { CTR };
                let t = self.get(src);
                let target = self.b.ins().band_imm_u(t, !3i64 & 0xFFFF_FFFF);
                if op & 1 != 0 {
                    let next = self.k(pc.wrapping_add(4));
                    self.set(LR, next);
                }
                let ok = self.branch_cond(op, xo == 16);
                let n = self.k(pc.wrapping_add(4));
                Some(self.b.ins().select(ok, target, n))
            }
            _ => {
                let (x, y) = (self.cr_bit(ba), self.cr_bit(bb));
                let v = match xo {
                    33 => {
                        let o = self.b.ins().bor(x, y);
                        self.b.ins().bxor_imm_u(o, 1)
                    }
                    129 => {
                        let ny = self.b.ins().bxor_imm_u(y, 1);
                        self.b.ins().band(x, ny)
                    }
                    193 => self.b.ins().bxor(x, y),
                    225 => {
                        let o = self.b.ins().band(x, y);
                        self.b.ins().bxor_imm_u(o, 1)
                    }
                    257 => self.b.ins().band(x, y),
                    289 => {
                        let o = self.b.ins().bxor(x, y);
                        self.b.ins().bxor_imm_u(o, 1)
                    }
                    417 => {
                        let ny = self.b.ins().bxor_imm_u(y, 1);
                        self.b.ins().bor(x, ny)
                    }
                    _ => self.b.ins().bor(x, y),
                };
                let m = 0x8000_0000u32 >> bt;
                let cr = self.get(CR);
                let keep = self.b.ins().band_imm_u(cr, !m as i64);
                let v = self.b.ins().ishl_imm_u(v, (31 - bt) as i64);
                let v = self.b.ins().bor(keep, v);
                self.set(CR, v);
                None
            }
        }
    }

    fn op31(&mut self, op: u32, d: usize, a: usize, b: usize, rc: bool) {
        let xo = (op >> 1) & 0x3FF;
        let oe = op & 0x400 != 0;
        // XO-form arithmetic (`arith` in the interpreter).
        let arith9 = matches!(xo & 0x1FF, 8 | 10 | 11 | 40 | 75 | 104 | 136 | 138 | 200 | 202 | 232 | 234 | 235 | 266);
        if arith9 {
            let (x, y) = (self.get(a), self.get(b));
            let (zero, one, ones) = (self.k(0), self.k(1), self.k(u32::MAX));
            let nx = self.b.ins().bnot(x);
            let with_ca = |(r, ca, ov): (Value, Value, Value)| (r, Some(ca), ov);
            let (r, ca, ov) = match xo & 0x1FF {
                8 => with_ca(self.add3(nx, y, one)),
                10 => with_ca(self.add3(x, y, zero)),
                40 | 266 => {
                    let (r, _, ov) = if xo & 0x1FF == 40 { self.add3(nx, y, one) } else { self.add3(x, y, zero) };
                    (r, None, ov)
                }
                11 | 75 => {
                    let r = if xo & 0x1FF == 11 { self.b.ins().umulhi(x, y) } else { self.b.ins().smulhi(x, y) };
                    let f = self.b.ins().iconst(types::I8, 0);
                    (r, None, f)
                }
                104 => {
                    let r = self.b.ins().ineg(x);
                    let ov = self.b.ins().icmp_imm_u(IntCC::Equal, x, 0x8000_0000);
                    (r, None, ov)
                }
                235 => {
                    let (wx, wy) = (self.b.ins().sextend(I64, x), self.b.ins().sextend(I64, y));
                    let w = self.b.ins().imul(wx, wy);
                    let r = self.b.ins().ireduce(I32, w);
                    let back = self.b.ins().sextend(I64, r);
                    let ov = self.b.ins().icmp(IntCC::NotEqual, w, back);
                    (r, None, ov)
                }
                xo9 => {
                    let c = self.ca_value();
                    with_ca(match xo9 {
                        136 => self.add3(nx, y, c),
                        138 => self.add3(x, y, c),
                        200 => self.add3(nx, zero, c),
                        202 => self.add3(x, zero, c),
                        232 => self.add3(nx, ones, c),
                        _ => self.add3(x, ones, c),
                    })
                }
            };
            self.set(d, r);
            if let Some(ca) = ca {
                self.set_ca(ca);
            }
            if oe {
                self.set_ov(ov);
            }
            if rc {
                self.update_cr0(r);
            }
            return;
        }
        let s = self.get(d);
        let logic = |e: &mut Self, v: Value| {
            e.set(a, v);
            if rc {
                e.update_cr0(v);
            }
        };
        match xo {
            0 | 32 => {
                let (x, y) = (self.get(a), self.get(b));
                let (lc, gc) = if xo == 0 {
                    (IntCC::SignedLessThan, IntCC::SignedGreaterThan)
                } else {
                    (IntCC::UnsignedLessThan, IntCC::UnsignedGreaterThan)
                };
                let lt = self.b.ins().icmp(lc, x, y);
                let gt = self.b.ins().icmp(gc, x, y);
                self.compare(d as u32 >> 2, lt, gt);
            }
            19 => {
                let cr = self.get(CR);
                self.set(d, cr);
            }
            24 | 536 => {
                // slw / srw: a shift of 32-63 gives 0.
                let n = self.get(b);
                let n = self.b.ins().band_imm_u(n, 0x3F);
                let wide = self.b.ins().uextend(I64, s);
                let n64 = self.b.ins().uextend(I64, n);
                let v = if xo == 24 { self.b.ins().ishl(wide, n64) } else { self.b.ins().ushr(wide, n64) };
                let v = self.b.ins().ireduce(I32, v);
                let big = self.b.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, n, 31);
                let zero = self.k(0);
                let v = self.b.ins().select(big, zero, v);
                logic(self, v);
            }
            26 => {
                let v = self.b.ins().clz(s);
                logic(self, v);
            }
            28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 => {
                let y = self.get(b);
                let v = match xo {
                    28 => self.b.ins().band(s, y),
                    60 => self.b.ins().band_not(s, y),
                    124 => {
                        let o = self.b.ins().bor(s, y);
                        self.b.ins().bnot(o)
                    }
                    284 => {
                        let o = self.b.ins().bxor(s, y);
                        self.b.ins().bnot(o)
                    }
                    316 => self.b.ins().bxor(s, y),
                    412 => self.b.ins().bor_not(s, y),
                    444 => self.b.ins().bor(s, y),
                    _ => {
                        let o = self.b.ins().band(s, y);
                        self.b.ins().bnot(o)
                    }
                };
                logic(self, v);
            }
            144 => {
                let crm = (op >> 12) & 0xFF;
                let mut mask = 0u32;
                for i in 0..8 {
                    if crm & (0x80 >> i) != 0 {
                        mask |= 0xF000_0000 >> (4 * i);
                    }
                }
                let cr = self.get(CR);
                let keep = self.b.ins().band_imm_u(cr, !mask as i64);
                let new = self.b.ins().band_imm_u(s, mask as i64);
                let v = self.b.ins().bor(keep, new);
                self.set(CR, v);
            }
            792 | 824 => {
                // sraw / srawi: CA when negative and any 1 bit shifted out.
                let n = if xo == 824 {
                    self.k((op >> 11) & 31)
                } else {
                    let n = self.get(b);
                    self.b.ins().band_imm_u(n, 0x3F)
                };
                let w = self.b.ins().sextend(I64, s);
                let n64 = self.b.ins().uextend(I64, n);
                let k63 = self.b.ins().iconst(I64, 63);
                let n_clamped = self.b.ins().umin(n64, k63);
                let v = self.b.ins().sshr(w, n_clamped);
                let v = self.b.ins().ireduce(I32, v);
                // The bits shifted out: s & ((1 << n) - 1), all of them for n > 31.
                let one = self.b.ins().iconst(I64, 1);
                let m = self.b.ins().ishl(one, n_clamped);
                let m = self.b.ins().iadd_imm_s(m, -1);
                let s64 = self.b.ins().uextend(I64, s);
                let out = self.b.ins().band(s64, m);
                let any = self.b.ins().icmp_imm_u(IntCC::NotEqual, out, 0);
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, s, 0);
                let ca = self.b.ins().band(any, neg);
                self.set_ca(ca);
                logic(self, v);
            }
            922 | 954 => {
                let t = if xo == 922 { types::I16 } else { types::I8 };
                let n = self.b.ins().ireduce(t, s);
                let v = self.b.ins().sextend(I32, n);
                logic(self, v);
            }
            339 | 467 => {
                let spr = ((op >> 16) & 0x1F) | ((op >> 6) & 0x3E0);
                let r = match spr {
                    1 => XER,
                    8 => LR,
                    _ => CTR,
                };
                if xo == 339 {
                    let v = self.get(r);
                    self.set(d, v);
                } else {
                    // mtspr XER keeps only its defined bits.
                    let v = if r == XER { self.b.ins().band_imm_u(s, 0xE000_007F) } else { s };
                    self.set(r, v);
                }
            }
            _ => unreachable!("not native: {op:08x}"),
        }
    }
}
