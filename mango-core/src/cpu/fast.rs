//! The fast run loop (M6 steps 1 and 2, docs/M6-DESIGN.md): the same machine as `Cpu::step`,
//! instruction for instruction, without its per-instruction polling, and with idle loops skipped.
//!
//! **Polling.** Before every instruction `step` ticks the decrementer and the devices, samples
//! the PI's interrupt line and checks for interrupts. All of that is a no-op until the next
//! deadline (`Bus::next_event`, the decrementer, the end of the line `run_frame` stops at)
//! unless the CPU itself changes something: a hardware register access (`Bus::events_dirty`), or
//! an MSR change (MSR[EE] can let a pending interrupt in; MSR[IR]/[PR] change the fetch). So
//! `run_fast` polls with a real `step`, then runs unpolled up to the horizon, and goes back to
//! `step` after any of those, or for any instruction that changes the horizon or the fetch
//! mapping (`mtmsr`, `rfi`, `mtspr` DEC and IBATs).
//!
//! **Idle loops.** A short loop that only loads, compares and branches back, at a fixed point
//! (an iteration leaves every register it writes as it found it), repeats identically until RAM
//! it reads changes, and before the horizon nothing can change RAM: no device acts, no
//! interrupt is taken, the loop stores nothing. So the clock jumps by whole iterations to the
//! horizon, landing on the instruction the interpreter would be on. Detected by shape, on any
//! program; `MANGO_IDLE_LOG=1` prints each loop the first time it is skipped.
//!
//! Nothing here is machine state: `Fast` lives beside the CPU (on `Gamecube`), none of it is in
//! save states, and a state saved under either loop runs identically under the other.

use super::{Cpu, Halt};
use crate::bus::Bus;

/// The fast loop's caches and switches (none of it is machine state).
#[derive(Clone, Debug, Default)]
pub struct Fast {
    /// Idle-loop candidates, direct-mapped by the loop's head address.
    idle: Vec<Idle>,
    /// Unpolled runs started (a snapshot only compares within one run).
    run: u64,
    /// Print each idle loop the first time it is skipped (`MANGO_IDLE_LOG=1`).
    pub idle_log: bool,
    /// The heads of the idle loops skipped so far, in order (diagnostics and tests).
    pub idle_seen: Vec<u32>,
    /// Instructions skipped in idle loops (diagnostics).
    pub skipped: u64,
    /// Check every unpolled instruction against what `step` would do there: the devices' tick
    /// must change nothing and the interrupt sources must hold (the equality test turns it on).
    pub check: bool,
}

const IDLE_SLOTS: usize = 64;
/// The longest loop body considered, in instructions.
const IDLE_MAX: usize = 16;
/// The most registers its body may write.
const IDLE_REGS: usize = 8;

#[derive(Clone, Debug, Default)]
struct Idle {
    head: u32,
    tail: u32,
    /// The body's words when it was looked at (checked again before each skip).
    words: Vec<u32>,
    /// None: not an idle shape. Some: the registers its body writes.
    regs: Option<Vec<u8>>,
    /// The state at the last arrival at the head: (run, cycles, the written registers, CR).
    last: Option<(u64, u64, [u32; IDLE_REGS], u32)>,
}

/// What a compiled-code engine did at an instruction boundary (`Compiled::run`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ran {
    /// Nothing compiled here (or it would pass the horizon): interpret one instruction.
    Nothing,
    /// Ran compiled code; the loop goes on from the new PC.
    Ran,
    /// Ran compiled code that ended where a poll is due (a hardware access, an MSR change).
    Poll,
}

/// A compiled-code engine plugged into `run_fast`'s unpolled runs (mango-jit). It must run the
/// same machine as `execute`, never pass `horizon`, never run an instruction `needs_step` names,
/// and stop as soon as a poll is due (`Cpu::step_unpolled` says when).
pub trait Compiled: Send {
    /// At `cpu.pc`, fetched from physical `pa` (through the BATs or real mode): run compiled
    /// code if there is some. `check` is the interrupt sources at the run's start when
    /// `Fast::check` is on (`Cpu::check_unpolled` before each instruction).
    fn run(&mut self, cpu: &mut Cpu, bus: &mut Bus, pa: u32, horizon: u64, check: Option<u32>) -> Result<Ran, Halt>;
    /// Drop everything compiled (a save state loaded).
    fn flush(&mut self, bus: &mut Bus);
    /// Blocks compiled and blocks run so far (diagnostics and tests).
    fn counts(&self) -> (u64, u64) {
        (0, 0)
    }
}

impl Fast {
    /// Forget every cached analysis (after a save state loads; all of it would be rechecked
    /// anyway).
    pub fn clear(&mut self) {
        self.idle.clear();
    }
}

/// Instructions that change the horizon or the fetch mapping, or let an interrupt in: they run
/// on `step`, polled before and after.
fn needs_step(op: u32) -> bool {
    match op >> 26 {
        19 => (op >> 1) & 0x3FF == 50, // rfi
        31 => match (op >> 1) & 0x3FF {
            146 => true, // mtmsr
            467 => {
                // mtspr DEC, IBAT0U..IBAT3L, HID0 (the instruction cache's ICE, ILOCK, ICFI)
                let spr = ((op >> 16) & 0x1F) | ((op >> 6) & 0x3E0);
                spr == 22 || (528..=535).contains(&spr) || spr == 1008
            }
            982 => true, // icbi: the instruction cache changes under the fetch
            _ => false,
        },
        _ => false,
    }
}

/// The registers an idle-shaped instruction reads and writes (GPR numbers; CR is compared
/// whole), or None if it is not one: loads without update, compares, and the logical and rotate
/// operations that touch nothing else (no XER, no memory, no SPR).
fn idle_op(op: u32) -> Option<(Vec<u8>, Option<u8>)> {
    let (d, a, b) = (((op >> 21) & 31) as u8, ((op >> 16) & 31) as u8, ((op >> 11) & 31) as u8);
    let base = |r: u8| if r == 0 { vec![] } else { vec![r] };
    Some(match op >> 26 {
        32 | 34 | 40 | 42 => (base(a), Some(d)), // lwz lbz lhz lha
        14 => (base(a), Some(d)),                // addi
        10 | 11 => (vec![a], None),              // cmpli cmpi
        21 => (vec![d], Some(a)),                // rlwinm(.)
        24 | 28 => (vec![d], Some(a)),           // ori andi.
        31 => match (op >> 1) & 0x3FF {
            23 | 87 | 279 => ([base(a), vec![b]].concat(), Some(d)), // lwzx lbzx lhzx
            0 | 32 => (vec![a, b], None),                            // cmp cmpl
            28 | 444 => (vec![d, b], Some(a)),                       // and(.) or(.)
            _ => return None,
        },
        _ => return None,
    })
}

impl Cpu {
    /// `run` without the per-instruction polling, and with idle loops skipped (module docs).
    /// The same instructions, interrupts and cycles as `run`.
    pub fn run_fast(&mut self, bus: &mut Bus, until: u64, fast: &mut Fast) -> Result<(), Halt> {
        self.run_compiled(bus, until, fast, None)
    }

    /// `run_fast` with compiled code (`Compiled`) run wherever it has some.
    pub fn run_compiled(
        &mut self,
        bus: &mut Bus,
        until: u64,
        fast: &mut Fast,
        mut jit: Option<&mut (dyn Compiled + 'static)>,
    ) -> Result<(), Halt> {
        while self.cycles < until {
            bus.events_dirty = false;
            let msr = self.msr;
            self.step(bus)?;
            if bus.events_dirty || self.msr != msr {
                continue;
            }
            self.unpolled(bus, until, fast, jit.as_deref_mut())?;
        }
        Ok(())
    }

    /// One instruction as an unpolled run executes it: `op`, fetched at `self.pc`. Returns
    /// whether a poll is now due (a hardware access, or the MSR is no longer `msr`).
    #[inline(always)]
    pub fn step_unpolled(&mut self, bus: &mut Bus, op: u32, msr: u32) -> Result<bool, Halt> {
        let pc = self.pc;
        bus.now = self.cycles;
        self.pc = pc.wrapping_add(4);
        self.cycles += 1;
        self.execute(bus, pc, op)?;
        Ok(bus.events_dirty || self.msr != msr)
    }

    /// Whether `op` must run on `step` rather than inside an unpolled run (`needs_step`).
    pub fn needs_step(op: u32) -> bool {
        needs_step(op)
    }

    /// The fetch translation an unpolled run uses: real mode or an IBAT, without side effects
    /// (None where `step` must translate: the page table, a protection fault, not RAM).
    pub fn fetch_quiet(&self, bus: &Bus, ea: u32) -> Option<u32> {
        let pa = if self.msr & super::msr::IR == 0 {
            ea
        } else {
            Self::bat_translate(&self.ibat, self.msr & super::msr::PR != 0, ea).filter(|&(_, attrs)| attrs & 3 != 0)?.0
        };
        (bus.is_memory(pa & !0xFFF) && bus.is_memory(pa | 0xFFF)).then_some(pa)
    }

    /// Whether `head..=tail` (closed by a branch back at `tail`) has the idle shape the fast
    /// loop skips: compiled code leaves such loops to it.
    pub fn idle_shaped(&mut self, bus: &mut Bus, head: u32, tail: u32) -> bool {
        tail >= head && tail - head < 4 * IDLE_MAX as u32 && self.idle_analyse(bus, head, tail).regs.is_some()
    }

    /// `Fast::check`'s test before an unpolled instruction (for compiled code).
    pub fn check_unpolled(&mut self, bus: &mut Bus, sources: u32) {
        self.check_quiet(bus, sources);
    }

    /// Instructions up to the horizon with nothing polled. Returns to `run_fast` (which steps,
    /// so polls) at the horizon or as soon as anything could make a poll do something.
    fn unpolled(&mut self, bus: &mut Bus, until: u64, fast: &mut Fast, mut jit: Option<&mut (dyn Compiled + 'static)>) -> Result<(), Halt> {
        let horizon = until.min(bus.next_event()).min(self.dec_event);
        fast.run += 1;
        let msr = self.msr;
        let problem = msr & super::msr::PR != 0;
        let sources = if fast.check { bus.sources() } else { 0 };
        // The fetch translation of the current 4 KB page (BATs or real mode only: a page-table
        // search can set R, so it is left to `step`).
        // With it, how fetches there use the instruction cache (`Cpu::translate_fetch_ctl`).
        let mut page = (1u32, 0u32, 0u32);
        let hid0 = self.hid0 & (super::HID0_ICE | crate::icache::HID0_ILOCK);
        while self.cycles < horizon {
            let pc = self.pc;
            if pc & !0xFFF != page.0 {
                let pa = if msr & super::msr::IR == 0 {
                    Some((pc, hid0))
                } else {
                    Self::bat_translate(&self.ibat, problem, pc)
                        .filter(|&(_, attrs)| attrs & 3 != 0)
                        .map(|(pa, attrs)| (pa, if attrs & 0x20 != 0 { 0 } else { hid0 }))
                };
                match pa {
                    Some((pa, ctl)) if bus.is_memory(pa & !0xFFF) && bus.is_memory(pa | 0xFFF) => page = (pc & !0xFFF, pa & !0xFFF, ctl),
                    _ => return Ok(()),
                }
            }
            if let Some(j) = jit.as_deref_mut() {
                match j.run(self, bus, page.1 | (pc & 0xFFF), horizon, fast.check.then_some(sources))? {
                    Ran::Nothing => {}
                    Ran::Ran => continue,
                    Ran::Poll => return Ok(()),
                }
            }
            let op = bus.ifetch(page.1 | (pc & 0xFFF), page.2);
            if needs_step(op) {
                return Ok(());
            }
            if fast.check {
                self.check_quiet(bus, sources);
            }
            bus.now = self.cycles;
            self.pc = pc.wrapping_add(4);
            self.cycles += 1;
            self.execute(bus, pc, op)?;
            if bus.events_dirty || self.msr != msr {
                return Ok(());
            }
            // A taken relative branch backwards (b, bc without LK or AA): an idle candidate.
            if self.pc < pc && pc - self.pc <= 4 * IDLE_MAX as u32 && matches!(op >> 26, 16 | 18) && op & 3 == 0 {
                self.idle_arrive(bus, pc, horizon, fast);
            }
        }
        Ok(())
    }

    /// What `step` would do before this instruction must be nothing: the decrementer has not
    /// passed, the devices' tick changes no interrupt source, and none of them was due.
    #[cold]
    fn check_quiet(&mut self, bus: &mut Bus, sources: u32) {
        assert!(self.cycles < self.dec_event, "run_fast: the decrementer passed inside an unpolled run at {:08x}", self.pc);
        let next = bus.next_event();
        assert!(self.cycles < next, "run_fast: a device deadline ({next}) passed inside an unpolled run at cycle {}", self.cycles);
        bus.now = self.cycles;
        bus.tick();
        assert_eq!(
            bus.sources(),
            sources,
            "run_fast: an interrupt source changed inside an unpolled run at cycle {} (pc {:08x}): a deadline missing from Bus::next_event",
            self.cycles,
            self.pc
        );
        assert_eq!(bus.next_event(), next, "run_fast: a device's tick acted inside an unpolled run at cycle {}", self.cycles);
    }

    /// At the head of a loop just closed by the branch at `tail`: skip to the horizon if it is
    /// an idle loop at a fixed point.
    fn idle_arrive(&mut self, bus: &mut Bus, tail: u32, horizon: u64, fast: &mut Fast) {
        let head = self.pc;
        if fast.idle.is_empty() {
            fast.idle = vec![Idle::default(); IDLE_SLOTS];
        }
        let slot = (head as usize >> 2) % IDLE_SLOTS;
        if fast.idle[slot].head != head || fast.idle[slot].tail != tail || fast.idle[slot].words.is_empty() {
            let analysed = self.idle_analyse(bus, head, tail);
            fast.idle[slot] = analysed;
        }
        let run = fast.run;
        let e = &fast.idle[slot];
        let Some(regs) = &e.regs else { return };
        let mut vals = [0u32; IDLE_REGS];
        for (v, &r) in vals.iter_mut().zip(regs) {
            *v = self.gpr[r as usize];
        }
        let len = e.words.len() as u64;
        let now = (run, self.cycles, vals, self.cr);
        let fixed = matches!(e.last, Some((r, c, v, cr)) if r == run && self.cycles - c == len && v == vals && cr == self.cr);
        fast.idle[slot].last = Some(now);
        if !fixed || bus.copies_pending() {
            return;
        }
        // The body must still be what was analysed.
        let e = &fast.idle[slot];
        let same = e.words.iter().enumerate().all(|(i, &w)| self.peek_fetch(bus, head.wrapping_add(4 * i as u32)) == Some(w));
        if !same {
            fast.idle[slot].words.clear();
            return;
        }
        let n = horizon.saturating_sub(self.cycles) / len * len;
        if n == 0 {
            return;
        }
        self.cycles += n;
        fast.skipped += n;
        // As `step` leaves it: the cycle the last skipped instruction started on.
        bus.now = self.cycles - 1;
        if !fast.idle_seen.contains(&head) {
            fast.idle_seen.push(head);
            if fast.idle_log {
                eprintln!("mango: idle loop at {head:08x}..{tail:08x} ({len} instructions), skipped from cycle {}", self.cycles - n);
            }
        }
    }

    /// The idle shape (module docs): `head..=tail` straight-line, every instruction but the last
    /// an `idle_op`, the last a `bc` back to `head` that leaves CTR and LR alone, at most
    /// IDLE_REGS registers written, and no register read before this iteration writes it if the
    /// body writes it at all (so one iteration's result depends only on what it loads).
    fn idle_analyse(&mut self, bus: &mut Bus, head: u32, tail: u32) -> Idle {
        let mut e = Idle { head, tail, ..Idle::default() };
        let n = ((tail - head) / 4 + 1) as usize;
        let mut words = Vec::with_capacity(n);
        for i in 0..n {
            match self.peek_fetch(bus, head + 4 * i as u32) {
                Some(w) => words.push(w),
                None => return e,
            }
        }
        e.words = words;
        let last = e.words[n - 1];
        // bc, BO[2] set (CTR untouched), no LK/AA, back to the head.
        if last >> 26 != 16 || (last >> 21) & 4 == 0 || tail.wrapping_add((last & 0xFFFC) as u16 as i16 as i32 as u32) != head {
            return e;
        }
        let mut ops = Vec::new();
        for &w in &e.words[..n - 1] {
            match idle_op(w) {
                Some(o) => ops.push(o),
                None => return e,
            }
        }
        let written: Vec<u8> = {
            let mut v: Vec<u8> = ops.iter().filter_map(|o| o.1).collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        if written.len() > IDLE_REGS {
            return e;
        }
        let mut done: Vec<u8> = Vec::new();
        for (reads, w) in &ops {
            if reads.iter().any(|r| written.contains(r) && !done.contains(r)) {
                return e;
            }
            if let Some(w) = w {
                done.push(*w);
            }
        }
        e.regs = Some(written);
        e
    }

    /// The instruction word at `ea` through the BATs or real mode, as a fetch would read it (the
    /// instruction cache's copy where it holds the line), without side effects (None if that does
    /// not reach RAM).
    fn peek_fetch(&self, bus: &Bus, ea: u32) -> Option<u32> {
        let hid0 = self.hid0 & (super::HID0_ICE | crate::icache::HID0_ILOCK);
        let (pa, ctl) = if self.msr & super::msr::IR == 0 {
            (ea, hid0)
        } else {
            let (pa, attrs) = Self::bat_translate(&self.ibat, self.msr & super::msr::PR != 0, ea)?;
            (pa, if attrs & 0x20 != 0 { 0 } else { hid0 })
        };
        (bus.is_memory(pa) && bus.is_memory(pa + 3)).then(|| bus.ifetch_quiet(pa, ctl))
    }
}
