//! The reference interpreter: one instruction, decoded from its fields each time (PEM chapter 8,
//! Gekko manual chapter 12).

use super::{Cpu, Fault, Halt, PVR, double_to_single, msr, program, single_to_double, vector};
use crate::bus::Bus;

#[inline]
fn rd(op: u32) -> usize {
    ((op >> 21) & 31) as usize
}
#[inline]
fn ra(op: u32) -> usize {
    ((op >> 16) & 31) as usize
}
#[inline]
fn rb(op: u32) -> usize {
    ((op >> 11) & 31) as usize
}
#[inline]
fn simm(op: u32) -> u32 {
    op as u16 as i16 as i32 as u32
}
#[inline]
fn uimm(op: u32) -> u32 {
    op & 0xFFFF
}
#[inline]
fn rc(op: u32) -> bool {
    op & 1 != 0
}

/// MASK(mb, me) for the rotate instructions (PEM 4.2.1.4), in IBM bit numbering.
#[inline]
pub fn rot_mask(mb: u32, me: u32) -> u32 {
    let a = u32::MAX >> mb;
    let b = u32::MAX << (31 - me);
    if mb <= me { a & b } else { a | b }
}

/// a + b + c with the carry out and the signed overflow of the 32-bit sum.
#[inline]
fn add3(a: u32, b: u32, c: u32) -> (u32, bool, bool) {
    let wide = a as u64 + b as u64 + c as u64;
    let r = wide as u32;
    let ov = ((a ^ r) & (b ^ r)) >> 31 != 0;
    (r, wide > u32::MAX as u64, ov)
}

/// The trap condition of tw/twi (PEM 4.2.4.6): TO bits LT, GT, EQ, LTU, GTU.
fn trap(to: u32, a: u32, b: u32) -> bool {
    let (sa, sb) = (a as i32, b as i32);
    (to & 0x10 != 0 && sa < sb)
        || (to & 0x08 != 0 && sa > sb)
        || (to & 0x04 != 0 && a == b)
        || (to & 0x02 != 0 && a < b)
        || (to & 0x01 != 0 && a > b)
}

impl Cpu {
    /// rA|0 + d.
    #[inline]
    fn ea_d(&self, op: u32) -> u32 {
        let base = if ra(op) == 0 { 0 } else { self.gpr[ra(op)] };
        base.wrapping_add(simm(op))
    }

    /// rA|0 + rB.
    #[inline]
    fn ea_x(&self, op: u32) -> u32 {
        let base = if ra(op) == 0 { 0 } else { self.gpr[ra(op)] };
        base.wrapping_add(self.gpr[rb(op)])
    }

    fn compare(&mut self, crf: u32, lt: bool, gt: bool) {
        let v = if lt {
            8
        } else if gt {
            4
        } else {
            2
        };
        self.set_cr_field(crf, v | self.xer_so() as u32);
    }

    fn program_exception(&mut self, pc: u32, bits: u32) {
        self.exception(vector::PROGRAM, pc, bits);
    }

    fn supervisor(&mut self, pc: u32) -> bool {
        if self.msr & msr::PR != 0 {
            self.program_exception(pc, program::PRIVILEGED);
            false
        } else {
            true
        }
    }

    fn fp_available(&mut self, pc: u32) -> bool {
        if self.msr & msr::FP == 0 {
            self.exception(vector::FP_UNAVAILABLE, pc, 0);
            false
        } else {
            true
        }
    }

    fn load_single(&mut self, frd: usize, w: u32) {
        let d = single_to_double(w);
        self.ps0[frd] = d;
        // In paired-single mode lfs replicates into ps1 (Gekko manual 12, lfs).
        if self.hid2 & HID2_PSE != 0 {
            self.ps1[frd] = d;
        }
    }

    /// Branch to `target` when `bo`/`bi` allow (PEM 4.2.4.1, bc).
    fn branch_cond(&mut self, op: u32) -> bool {
        let bo = (op >> 21) & 31;
        let bi = (op >> 16) & 31;
        if bo & 0x04 == 0 {
            self.ctr = self.ctr.wrapping_sub(1);
        }
        let ctr_ok = bo & 0x04 != 0 || ((self.ctr != 0) ^ (bo & 0x02 != 0));
        let cond_ok = bo & 0x10 != 0 || (self.cr_bit(bi) == (bo & 0x08 != 0));
        ctr_ok && cond_ok
    }

    pub(super) fn execute(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Result<(), Halt> {
        let unimpl = Err(Halt::Unimplemented { pc, op });
        match op >> 26 {
            3 => {
                // twi
                if trap((op >> 21) & 31, self.gpr[ra(op)], simm(op)) {
                    self.program_exception(pc, program::TRAP);
                }
            }
            7 => self.gpr[rd(op)] = (self.gpr[ra(op)] as i32).wrapping_mul(simm(op) as i32) as u32,
            8 => {
                // subfic
                let (r, ca, _) = add3(!self.gpr[ra(op)], simm(op), 1);
                self.gpr[rd(op)] = r;
                self.set_xer_ca(ca);
            }
            10 => {
                // cmpli
                let a = self.gpr[ra(op)];
                let b = uimm(op);
                self.compare(rd(op) as u32 >> 2, a < b, a > b);
            }
            11 => {
                // cmpi
                let a = self.gpr[ra(op)] as i32;
                let b = simm(op) as i32;
                self.compare(rd(op) as u32 >> 2, a < b, a > b);
            }
            12 | 13 => {
                // addic, addic.
                let (r, ca, _) = add3(self.gpr[ra(op)], simm(op), 0);
                self.gpr[rd(op)] = r;
                self.set_xer_ca(ca);
                if op >> 26 == 13 {
                    self.update_cr0(r);
                }
            }
            14 => self.gpr[rd(op)] = self.ea_d(op),
            15 => {
                let base = if ra(op) == 0 { 0 } else { self.gpr[ra(op)] };
                self.gpr[rd(op)] = base.wrapping_add(op << 16);
            }
            16 => {
                // bc
                if op & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
                if self.branch_cond(op) {
                    let bd = (op & 0xFFFC) as u16 as i16 as i32 as u32;
                    self.pc = if op & 2 != 0 { bd } else { pc.wrapping_add(bd) };
                }
            }
            17 => {
                // sc: SRR0 is the next instruction (PEM 6.4.10)
                let next = pc.wrapping_add(4);
                self.exception(vector::SYSTEM_CALL, next, 0);
            }
            18 => {
                // b
                let li = ((op & 0x03FF_FFFC) << 6) as i32 >> 6;
                if op & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
                self.pc = if op & 2 != 0 { li as u32 } else { pc.wrapping_add(li as u32) };
            }
            19 => return self.op19(pc, op),
            20 => {
                // rlwimi
                let n = (op >> 11) & 31;
                let m = rot_mask((op >> 6) & 31, (op >> 1) & 31);
                let r = self.gpr[rd(op)].rotate_left(n);
                let v = (r & m) | (self.gpr[ra(op)] & !m);
                self.gpr[ra(op)] = v;
                if rc(op) {
                    self.update_cr0(v);
                }
            }
            21 => {
                // rlwinm
                let n = (op >> 11) & 31;
                let m = rot_mask((op >> 6) & 31, (op >> 1) & 31);
                let v = self.gpr[rd(op)].rotate_left(n) & m;
                self.gpr[ra(op)] = v;
                if rc(op) {
                    self.update_cr0(v);
                }
            }
            23 => {
                // rlwnm
                let n = self.gpr[rb(op)] & 31;
                let m = rot_mask((op >> 6) & 31, (op >> 1) & 31);
                let v = self.gpr[rd(op)].rotate_left(n) & m;
                self.gpr[ra(op)] = v;
                if rc(op) {
                    self.update_cr0(v);
                }
            }
            24 => self.gpr[ra(op)] = self.gpr[rd(op)] | uimm(op),
            25 => self.gpr[ra(op)] = self.gpr[rd(op)] | (uimm(op) << 16),
            26 => self.gpr[ra(op)] = self.gpr[rd(op)] ^ uimm(op),
            27 => self.gpr[ra(op)] = self.gpr[rd(op)] ^ (uimm(op) << 16),
            28 => {
                let v = self.gpr[rd(op)] & uimm(op);
                self.gpr[ra(op)] = v;
                self.update_cr0(v);
            }
            29 => {
                let v = self.gpr[rd(op)] & (uimm(op) << 16);
                self.gpr[ra(op)] = v;
                self.update_cr0(v);
            }
            31 => return self.op31(bus, pc, op),
            4 => return self.op4(bus, pc, op),
            59 => return self.op59(pc, op),
            63 => return self.op63(pc, op),
            56 | 57 => self.psq_d(bus, pc, op, true, op >> 26 == 57),
            60 | 61 => self.psq_d(bus, pc, op, false, op >> 26 == 61),
            32..=55 => {
                let _ = self.load_store_d(bus, pc, op);
            }
            _ => return unimpl,
        }
        Ok(())
    }

    /// The D-form loads and stores (opcodes 32-55). A fault leaves rD and rA untouched.
    fn load_store_d(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Result<(), Fault> {
        let primary = op >> 26;
        let update = matches!(primary, 33 | 35 | 37 | 39 | 41 | 43 | 45 | 49 | 51 | 53 | 55);
        let ea = self.ea_d(op);
        let (d, a) = (rd(op), ra(op));
        if (48..=55).contains(&primary) && !self.fp_available(pc) {
            return Err(Fault);
        }
        // Gekko manual 4.5.6: FP operands, lmw and stmw must be word-aligned; lmw and stmw in
        // little-endian mode always take the exception.
        if (46..=55).contains(&primary) && (ea & 3 != 0 || (primary < 48 && self.msr & msr::LE != 0)) {
            return Err(self.alignment(pc, op, ea));
        }
        match primary {
            32 | 33 => self.gpr[d] = self.read32(bus, ea)?,
            34 | 35 => self.gpr[d] = self.read8(bus, ea)? as u32,
            36 | 37 => self.write32(bus, ea, self.gpr[d])?,
            38 | 39 => self.write8(bus, ea, self.gpr[d] as u8)?,
            40 | 41 => self.gpr[d] = self.read16(bus, ea)? as u32,
            42 | 43 => self.gpr[d] = self.read16(bus, ea)? as i16 as i32 as u32,
            44 | 45 => self.write16(bus, ea, self.gpr[d] as u16)?,
            46 => {
                // lmw
                let mut addr = ea;
                let mut vals = [0u32; 32];
                for r in d..32 {
                    vals[r] = self.read32(bus, addr)?;
                    addr = addr.wrapping_add(4);
                }
                // rA in the range is an invalid form (PEM, lmw); every register is loaded.
                self.gpr[d..32].copy_from_slice(&vals[d..32]);
            }
            47 => {
                // stmw
                let mut addr = ea;
                for r in d..32 {
                    self.write32(bus, addr, self.gpr[r])?;
                    addr = addr.wrapping_add(4);
                }
            }
            48 | 49 => {
                let w = self.read32(bus, ea)?;
                self.load_single(d, w);
            }
            50 | 51 => self.ps0[d] = self.read64(bus, ea)?,
            52 | 53 => self.write32(bus, ea, double_to_single(self.ps0[d]))?,
            54 | 55 => self.write64(bus, ea, self.ps0[d])?,
            _ => unreachable!(),
        }
        if update && a != 0 {
            self.gpr[a] = ea;
        }
        Ok(())
    }

    fn op19(&mut self, pc: u32, op: u32) -> Result<(), Halt> {
        let xo = (op >> 1) & 0x3FF;
        let (bt, ba, bb) = ((op >> 21) & 31, (op >> 16) & 31, (op >> 11) & 31);
        match xo {
            0 => {
                // mcrf
                let v = self.cr_field(ba >> 2);
                self.set_cr_field(bt >> 2, v);
            }
            16 => {
                // bclr
                let target = self.lr & !3;
                if op & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
                if self.branch_cond(op) {
                    self.pc = target;
                }
            }
            50 => {
                // rfi
                if self.supervisor(pc) {
                    self.rfi();
                }
            }
            150 => {} // isync
            528 => {
                // bcctr (BO[2] = 0, decrementing CTR, is an invalid form; the CTR test is skipped)
                let bo = (op >> 21) & 31;
                let bi = (op >> 16) & 31;
                let cond_ok = bo & 0x10 != 0 || (self.cr_bit(bi) == (bo & 0x08 != 0));
                let target = self.ctr & !3;
                if op & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
                if cond_ok {
                    self.pc = target;
                }
            }
            33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => {
                let (a, b) = (self.cr_bit(ba), self.cr_bit(bb));
                let v = match xo {
                    33 => !(a | b),  // crnor
                    129 => a & !b,   // crandc
                    193 => a ^ b,    // crxor
                    225 => !(a & b), // crnand
                    257 => a & b,    // crand
                    289 => a == b,   // creqv
                    417 => a | !b,   // crorc
                    _ => a | b,      // cror
                };
                self.set_cr_bit(bt, v);
            }
            _ => return Err(Halt::Unimplemented { pc, op }),
        }
        Ok(())
    }

    fn op31(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Result<(), Halt> {
        let xo = (op >> 1) & 0x3FF;
        let (d, a, b) = (rd(op), ra(op), rb(op));
        // XO-form arithmetic: bit 21 (OE) is not part of the extended opcode.
        let xo9 = xo & 0x1FF;
        let oe = op & 0x400 != 0;
        let arith = |cpu: &mut Cpu, r: u32, ca: Option<bool>, ov: bool| {
            cpu.gpr[d] = r;
            if let Some(ca) = ca {
                cpu.set_xer_ca(ca);
            }
            if oe {
                cpu.set_xer_ov(ov);
            }
            if rc(op) {
                cpu.update_cr0(r);
            }
        };
        match xo9 {
            8 => {
                let (r, ca, ov) = add3(!self.gpr[a], self.gpr[b], 1);
                arith(self, r, Some(ca), ov);
                return Ok(());
            }
            10 => {
                let (r, ca, ov) = add3(self.gpr[a], self.gpr[b], 0);
                arith(self, r, Some(ca), ov);
                return Ok(());
            }
            11 => {
                let r = ((self.gpr[a] as u64 * self.gpr[b] as u64) >> 32) as u32;
                arith(self, r, None, false);
                return Ok(());
            }
            40 => {
                let (r, _, ov) = add3(!self.gpr[a], self.gpr[b], 1);
                arith(self, r, None, ov);
                return Ok(());
            }
            75 => {
                let r = ((self.gpr[a] as i32 as i64 * self.gpr[b] as i32 as i64) >> 32) as u32;
                arith(self, r, None, false);
                return Ok(());
            }
            104 => {
                let v = self.gpr[a];
                arith(self, v.wrapping_neg(), None, v == 0x8000_0000);
                return Ok(());
            }
            136 => {
                let ca = self.xer_ca() as u32;
                let (r, c, ov) = add3(!self.gpr[a], self.gpr[b], ca);
                arith(self, r, Some(c), ov);
                return Ok(());
            }
            138 => {
                let ca = self.xer_ca() as u32;
                let (r, c, ov) = add3(self.gpr[a], self.gpr[b], ca);
                arith(self, r, Some(c), ov);
                return Ok(());
            }
            200 => {
                let ca = self.xer_ca() as u32;
                let (r, c, ov) = add3(!self.gpr[a], 0, ca);
                arith(self, r, Some(c), ov);
                return Ok(());
            }
            202 => {
                let ca = self.xer_ca() as u32;
                let (r, c, ov) = add3(self.gpr[a], 0, ca);
                arith(self, r, Some(c), ov);
                return Ok(());
            }
            232 => {
                let ca = self.xer_ca() as u32;
                let (r, c, ov) = add3(!self.gpr[a], u32::MAX, ca);
                arith(self, r, Some(c), ov);
                return Ok(());
            }
            234 => {
                let ca = self.xer_ca() as u32;
                let (r, c, ov) = add3(self.gpr[a], u32::MAX, ca);
                arith(self, r, Some(c), ov);
                return Ok(());
            }
            235 => {
                let w = self.gpr[a] as i32 as i64 * self.gpr[b] as i32 as i64;
                arith(self, w as u32, None, w != w as i32 as i64);
                return Ok(());
            }
            266 => {
                let (r, _, ov) = add3(self.gpr[a], self.gpr[b], 0);
                arith(self, r, None, ov);
                return Ok(());
            }
            459 => {
                // divwu: by zero the result is undefined (PEM); we give 0 (CLEAN-ROOM, M1 tests)
                let (x, y) = (self.gpr[a], self.gpr[b]);
                let (r, ov) = if y == 0 { (0, true) } else { (x / y, false) };
                arith(self, r, None, ov);
                return Ok(());
            }
            491 => {
                // divw: overflow cases undefined (PEM); we give the sign fill (CLEAN-ROOM, M1 tests)
                let (x, y) = (self.gpr[a] as i32, self.gpr[b] as i32);
                let (r, ov) =
                    if y == 0 || (x == i32::MIN && y == -1) { (if x < 0 { u32::MAX } else { 0 }, true) } else { ((x / y) as u32, false) };
                arith(self, r, None, ov);
                return Ok(());
            }
            _ => {}
        }
        // X-form logical results go to rA (the `s` field is rD's position).
        let logic = |cpu: &mut Cpu, v: u32| {
            cpu.gpr[a] = v;
            if rc(op) {
                cpu.update_cr0(v);
            }
        };
        let s = self.gpr[d];
        match xo {
            0 => {
                // cmp
                let (x, y) = (self.gpr[a] as i32, self.gpr[b] as i32);
                self.compare(d as u32 >> 2, x < y, x > y);
            }
            4 => {
                if trap(d as u32, self.gpr[a], self.gpr[b]) {
                    self.program_exception(pc, program::TRAP);
                }
            }
            19 => self.gpr[d] = self.cr,
            24 => {
                let n = self.gpr[b] & 0x3F;
                logic(self, if n > 31 { 0 } else { s << n });
            }
            26 => logic(self, s.leading_zeros()),
            28 => logic(self, s & self.gpr[b]),
            32 => {
                let (x, y) = (self.gpr[a], self.gpr[b]);
                self.compare(d as u32 >> 2, x < y, x > y);
            }
            60 => logic(self, s & !self.gpr[b]),
            83 => {
                if self.supervisor(pc) {
                    self.gpr[d] = self.msr;
                }
            }
            124 => logic(self, !(s | self.gpr[b])),
            144 => {
                // mtcrf
                let crm = (op >> 12) & 0xFF;
                let mut mask = 0u32;
                for i in 0..8 {
                    if crm & (0x80 >> i) != 0 {
                        mask |= 0xF000_0000 >> (4 * i);
                    }
                }
                self.cr = (self.cr & !mask) | (s & mask);
            }
            146 => {
                if self.supervisor(pc) {
                    self.msr = s;
                }
            }
            210 => {
                if self.supervisor(pc) {
                    self.sr[(op >> 16) as usize & 15] = s;
                    self.clear_fetch_line();
                }
            }
            242 => {
                if self.supervisor(pc) {
                    self.sr[(self.gpr[b] >> 28) as usize] = s;
                    self.clear_fetch_line();
                }
            }
            284 => logic(self, !(s ^ self.gpr[b])),
            316 => logic(self, s ^ self.gpr[b]),
            339 => return self.mfspr(pc, op),
            371 => {
                // mftb
                let tbr = ((op >> 16) & 0x1F) | ((op >> 6) & 0x3E0);
                let tb = self.time_base();
                match tbr {
                    268 => self.gpr[d] = tb as u32,
                    269 => self.gpr[d] = (tb >> 32) as u32,
                    _ => self.program_exception(pc, program::ILLEGAL),
                }
            }
            412 => logic(self, s | !self.gpr[b]),
            444 => logic(self, s | self.gpr[b]),
            467 => return self.mtspr(bus, pc, op),
            476 => logic(self, !(s & self.gpr[b])),
            512 => {
                // mcrxr
                self.set_cr_field(d as u32 >> 2, self.xer >> 28);
                self.xer &= 0x0FFF_FFFF;
            }
            536 => {
                let n = self.gpr[b] & 0x3F;
                logic(self, if n > 31 { 0 } else { s >> n });
            }
            595 => {
                if self.supervisor(pc) {
                    self.gpr[d] = self.sr[(op >> 16) as usize & 15];
                }
            }
            659 => {
                if self.supervisor(pc) {
                    self.gpr[d] = self.sr[(self.gpr[b] >> 28) as usize];
                }
            }
            792 => {
                // sraw
                let n = self.gpr[b] & 0x3F;
                let (v, ca) = if n > 31 {
                    let v = ((s as i32) >> 31) as u32;
                    (v, s & 0x8000_0000 != 0)
                } else {
                    let v = ((s as i32) >> n) as u32;
                    (v, (s as i32) < 0 && (s & ((1u64 << n) - 1) as u32) != 0)
                };
                self.set_xer_ca(ca);
                logic(self, v);
            }
            824 => {
                // srawi
                let n = (op >> 11) & 31;
                let v = ((s as i32) >> n) as u32;
                let ca = (s as i32) < 0 && (s & ((1u64 << n) - 1) as u32) != 0;
                self.set_xer_ca(ca);
                logic(self, v);
            }
            922 => logic(self, s as i16 as i32 as u32),
            954 => logic(self, s as i8 as i32 as u32),
            // Cache and ordering instructions: the data cache is not modelled (M1 models its
            // locked half; dcbz and dcbi act on memory). The instruction cache is (`icache`).
            54 | 86 | 246 | 278 | 598 | 854 => {}
            // icbi: every way of the set EA bits 20-26 select (Gekko manual 3.4.2.6; the bits are
            // the same in the physical address, pages being 4 KB), whatever HID0 says.
            982 => {
                bus.icbi(self.ea_x(op) & 0x0FFF);
                self.clear_fetch_line();
            }
            470 => {
                // dcbi: supervisor only; invalidating an uncached model is a no-op
                self.supervisor(pc);
            }
            306 | 566 => {
                // tlbie, tlbsync: no TLB is modelled (every access searches the page table)
                self.supervisor(pc);
            }
            1014 => {
                // dcbz: zero the 32-byte block. With the data cache off (HID0[DCE] = 0), or on a
                // write-through or cache-inhibited page, it is an alignment exception (Gekko
                // manual 4.5.6).
                let ea = self.ea_x(op);
                if let Ok((pa, wimg)) = self.translate_data_wimg(bus, ea & !31, true) {
                    if self.hid0 & HID0_DCE == 0 || wimg & 0xC != 0 {
                        self.alignment(pc, op, ea);
                    } else {
                        for i in 0..4 {
                            bus.write64((pa & !31) + i * 8, 0);
                        }
                    }
                }
            }
            _ => {
                if let Some(r) = self.load_store_x(bus, pc, op) {
                    return r;
                }
                return Err(Halt::Unimplemented { pc, op });
            }
        }
        Ok(())
    }

    /// The X-form loads and stores. `None` when `op` is not one of them.
    fn load_store_x(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Option<Result<(), Halt>> {
        let xo = (op >> 1) & 0x3FF;
        let (d, a) = (rd(op), ra(op));
        let ea = self.ea_x(op);
        let fp = matches!(xo, 535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983);
        if fp && !self.fp_available(pc) {
            return Some(Ok(()));
        }
        let update = matches!(xo, 55 | 119 | 183 | 247 | 311 | 375 | 439 | 567 | 631 | 695 | 759);
        // Gekko manual 4.5.6: FP operands, lwarx and stwcx. must be word-aligned (eciwx/ecowx are
        // not implemented); strings in little-endian mode always take the exception.
        let word = fp || xo == 20 || xo == 150;
        let string = matches!(xo, 533 | 597 | 661 | 725);
        if (word && ea & 3 != 0) || (string && self.msr & msr::LE != 0) {
            self.alignment(pc, op, ea);
            return Some(Ok(()));
        }
        let r: Result<(), Fault> = (|| {
            match xo {
                23 | 55 => self.gpr[d] = self.read32(bus, ea)?,
                87 | 119 => self.gpr[d] = self.read8(bus, ea)? as u32,
                151 | 183 => self.write32(bus, ea, self.gpr[d])?,
                215 | 247 => self.write8(bus, ea, self.gpr[d] as u8)?,
                279 | 311 => self.gpr[d] = self.read16(bus, ea)? as u32,
                343 | 375 => self.gpr[d] = self.read16(bus, ea)? as i16 as i32 as u32,
                407 | 439 => self.write16(bus, ea, self.gpr[d] as u16)?,
                534 => self.gpr[d] = self.read32(bus, ea)?.swap_bytes(),
                662 => self.write32(bus, ea, self.gpr[d].swap_bytes())?,
                790 => self.gpr[d] = self.read16(bus, ea)?.swap_bytes() as u32,
                918 => self.write16(bus, ea, (self.gpr[d] as u16).swap_bytes())?,
                20 => {
                    // lwarx
                    let pa = self.translate_data(bus, ea, false)?;
                    self.gpr[d] = bus.read32(pa);
                    self.reservation = Some(pa);
                }
                150 => {
                    // stwcx.
                    let pa = self.translate_data(bus, ea, true)?;
                    let ok = self.reservation == Some(pa);
                    if ok {
                        bus.write32(pa, self.gpr[d]);
                    }
                    self.reservation = None;
                    self.set_cr_field(0, if ok { 2 } else { 0 } | self.xer_so() as u32);
                }
                535 | 567 => {
                    let w = self.read32(bus, ea)?;
                    self.load_single(d, w);
                }
                599 | 631 => self.ps0[d] = self.read64(bus, ea)?,
                663 | 695 => self.write32(bus, ea, double_to_single(self.ps0[d]))?,
                727 | 759 => self.write64(bus, ea, self.ps0[d])?,
                983 => self.write32(bus, ea, self.ps0[d] as u32)?,
                597 | 725 => {
                    // lswi, stswi: NB bytes (0 means 32) from rA|0
                    let nb = match (op >> 11) & 31 {
                        0 => 32,
                        n => n,
                    };
                    let base = if a == 0 { 0 } else { self.gpr[a] };
                    self.string(bus, xo == 597, d, base, nb)?;
                }
                533 | 661 => {
                    // lswx, stswx: XER[25-31] bytes from rA|0 + rB
                    let nb = self.xer & 0x7F;
                    self.string(bus, xo == 533, d, ea, nb)?;
                }
                _ => return Err(Fault),
            }
            Ok(())
        })();
        match r {
            Ok(()) => {
                if update && a != 0 {
                    self.gpr[a] = ea;
                }
                Some(Ok(()))
            }
            Err(Fault) => {
                if self.known_x_load_store(xo) {
                    // A real fault: the exception has been taken.
                    Some(Ok(()))
                } else {
                    None
                }
            }
        }
    }

    fn known_x_load_store(&self, xo: u32) -> bool {
        matches!(
            xo,
            23 | 55
                | 87
                | 119
                | 151
                | 183
                | 215
                | 247
                | 279
                | 311
                | 343
                | 375
                | 407
                | 439
                | 534
                | 662
                | 790
                | 918
                | 20
                | 150
                | 535
                | 567
                | 599
                | 631
                | 663
                | 695
                | 727
                | 759
                | 983
                | 597
                | 725
                | 533
                | 661
        )
    }

    /// The string loads and stores: `nb` bytes into (or from) rD, rD+1, ... wrapping at r31.
    fn string(&mut self, bus: &mut Bus, load: bool, d: usize, mut ea: u32, nb: u32) -> Result<(), Fault> {
        let mut r = d;
        let mut shift = 24;
        if load && nb > 0 {
            self.gpr[r] = 0;
        }
        for _ in 0..nb {
            if load {
                let v = self.read8(bus, ea)? as u32;
                self.gpr[r] |= v << shift;
            } else {
                self.write8(bus, ea, (self.gpr[r] >> shift) as u8)?;
            }
            ea = ea.wrapping_add(1);
            if shift == 0 {
                shift = 24;
                r = (r + 1) % 32;
                if load {
                    self.gpr[r] = 0;
                }
            } else {
                shift -= 8;
            }
        }
        Ok(())
    }

    fn spr_number(op: u32) -> u32 {
        ((op >> 16) & 0x1F) | ((op >> 6) & 0x3E0)
    }

    fn mfspr(&mut self, pc: u32, op: u32) -> Result<(), Halt> {
        let spr = Self::spr_number(op);
        // SPRs with bit 4 of the number set are supervisor-only (PEM 8, mfspr), except the time
        // base reads, which use mftb.
        if spr & 0x10 != 0 && !self.supervisor(pc) {
            return Ok(());
        }
        let v = match spr {
            1 => self.xer,
            8 => self.lr,
            9 => self.ctr,
            18 => self.dsisr,
            19 => self.dar,
            22 => self.decrementer(),
            25 => self.sdr1,
            26 => self.srr0,
            27 => self.srr1,
            272..=275 => self.sprg[spr as usize - 272],
            282 => self.ear,
            284 => self.time_base() as u32,
            285 => (self.time_base() >> 32) as u32,
            287 => PVR,
            528..=535 => self.ibat[spr as usize - 528],
            536..=543 => self.dbat[spr as usize - 536],
            912..=919 => self.gqr[spr as usize - 912],
            920 => self.hid2,
            921 => self.wpar,
            922 => self.dmau,
            923 => self.dmal,
            936 | 952 => self.mmcr[0],
            940 | 956 => self.mmcr[1],
            937 | 953 => self.pmc[0],
            938 | 954 => self.pmc[1],
            941 | 957 => self.pmc[2],
            942 | 958 => self.pmc[3],
            939 | 955 => self.sia,
            1008 => self.hid0,
            1009 => self.hid1,
            1010 => self.iabr,
            1013 => self.dabr,
            1017 => self.l2cr,
            1019 => self.ictc,
            1020..=1022 => self.thrm[spr as usize - 1020],
            _ => return Err(Halt::Unimplemented { pc, op }),
        };
        self.gpr[rd(op)] = v;
        Ok(())
    }

    /// A write to DMAL (Gekko manual 2.1.2.8, 9.3): with HID2[LCE], T enqueues a transfer of
    /// DMA_LEN cache lines (0 = 128) between external memory at DMAU[MEM_ADDR] and the locked
    /// cache at DMAL[LC_ADDR], and F flushes the queue. Our engine completes a command at once,
    /// so the queue never holds one and F has nothing to discard (CLEAN-ROOM). A line outside
    /// the locked cache is a look-up miss: no data, HID2[DCMERR] set (9.3.2.3; the machine check
    /// its enable bit asks for is not raised yet).
    fn dma_command(&mut self, bus: &mut Bus) {
        if self.hid2 & HID2_LCE == 0 || self.dmal & DMAL_F != 0 {
            self.dmal &= !(DMAL_T | DMAL_F);
            return;
        }
        if self.dmal & DMAL_T == 0 {
            return;
        }
        self.dmal &= !DMAL_T;
        let mem = self.dmau & !31;
        let lc = self.dmal & !31;
        let lines = match ((self.dmau & 31) << 2) | ((self.dmal >> 2) & 3) {
            0 => 128,
            n => n,
        };
        let load = self.dmal & DMAL_LD != 0;
        for i in 0..lines {
            if !bus.locked_dma_line(mem.wrapping_add(32 * i), lc.wrapping_add(32 * i), load) {
                self.hid2 |= HID2_DCMERR;
            }
        }
    }

    fn mtspr(&mut self, bus: &mut Bus, pc: u32, op: u32) -> Result<(), Halt> {
        let spr = Self::spr_number(op);
        if spr & 0x10 != 0 && !self.supervisor(pc) {
            return Ok(());
        }
        let v = self.gpr[rd(op)];
        match spr {
            1 => self.xer = v & 0xE000_007F,
            8 => self.lr = v,
            9 => self.ctr = v,
            18 => self.dsisr = v,
            19 => self.dar = v,
            22 => self.set_decrementer(v),
            25 => self.sdr1 = v,
            26 => self.srr0 = v,
            27 => self.srr1 = v,
            272..=275 => self.sprg[spr as usize - 272] = v,
            282 => self.ear = v,
            284 => {
                let tb = self.time_base();
                self.set_time_base((tb & !0xFFFF_FFFF) | v as u64);
            }
            285 => {
                let tb = self.time_base();
                self.set_time_base((tb & 0xFFFF_FFFF) | (v as u64) << 32);
            }
            528..=535 => {
                self.ibat[spr as usize - 528] = v;
                self.clear_fetch_line();
            }
            536..=543 => self.dbat[spr as usize - 536] = v,
            912..=919 => self.gqr[spr as usize - 912] = v,
            // DMAQL (bits 4-7) is read only, and our queue is always empty.
            920 => self.hid2 = v & !HID2_DMAQL,
            921 => self.wpar = v,
            922 => self.dmau = v,
            923 => {
                self.dmal = v;
                self.dma_command(bus);
            }
            952 => self.mmcr[0] = v,
            956 => self.mmcr[1] = v,
            953 => self.pmc[0] = v,
            954 => self.pmc[1] = v,
            957 => self.pmc[2] = v,
            958 => self.pmc[3] = v,
            955 => self.sia = v,
            1008 => {
                // ICFI acts and clears itself only while ICE is set (3.4.1.4).
                bus.hid0_written(v);
                self.hid0 = if v & HID0_ICE != 0 { v & !crate::icache::HID0_ICFI } else { v };
                self.clear_fetch_line();
            }
            1009 => {} // HID1 is read-only (PLL configuration)
            1010 => self.iabr = v,
            1013 => self.dabr = v,
            1017 => self.l2cr = v,
            1019 => self.ictc = v,
            1020..=1022 => self.thrm[spr as usize - 1020] = v,
            _ => return Err(Halt::Unimplemented { pc, op }),
        }
        Ok(())
    }
}

/// HID2[PSE], paired-single enable (Gekko manual table 2-6: bit 2 in IBM numbering).
pub const HID2_PSE: u32 = 0x2000_0000;
pub const HID2_LCE: u32 = 0x1000_0000;
/// HID0's instruction and data cache enables (Gekko manual table 2-4, bits 16 and 17).
pub const HID0_ICE: u32 = 0x0000_8000;
pub const HID0_DCE: u32 = 0x0000_4000;
const HID2_DMAQL: u32 = 0x0F00_0000;
/// DMA cache miss error, sticky (Gekko manual table 2-6, bit 10).
pub const HID2_DCMERR: u32 = 0x0020_0000;
const DMAL_LD: u32 = 1 << 4;
const DMAL_T: u32 = 1 << 1;
const DMAL_F: u32 = 1 << 0;
