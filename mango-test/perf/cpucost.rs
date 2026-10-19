//! Where the interpreter's time goes (M6's profile before speed work, docs/M6-DESIGN.md):
//! `cpucost <image> <fields> <measured> <mode> [arg]` runs the image to `fields` with no renderer
//! and looks at the last `measured` fields.
//!
//! - `time`: ms a field and guest instructions a field (`Gamecube::run_frame`, the real loop).
//! - `hist`: the same fields stepped one instruction at a time from here, counting each PC: the
//!   hottest PCs, the primary opcodes, and the loops (a backward branch and its body) with their
//!   share of every instruction, the ceiling an idle-loop fast path could reach.
//! - `lite N`: an inexact ceiling for the per-instruction overhead. `Cpu::step` (the devices'
//!   tick, the interrupt line, the BAT fetch translation) runs every Nth instruction only; the
//!   others fetch through a translation cached per 4 KB page and call `execute_one`. The guest
//!   diverges, so only the time means anything. With `IDLE`, both ceilings at once.
//! - `step`: `time` stepped one instruction at a time from here (with `IDLE`, below).
//! - `split`: sampled timing of the step's parts (`split` below).
//! - `sw` as the last argument keeps mango-sw behind the GPU instead of no renderer.
//!
//! `PRESS=400:A,700:A,1300:START` scripts port 1 as mango-test's `--press` does (Melee).
//! `PNG=out.png` writes the last frame, `SHOTS=<prefix>:<every>` one every so many fields before
//! the measured ones (with `sw`; no renderer leaves the XFB unwritten).
//! `WARM=fast` runs the fields before the measured ones on `Cpu::run_fast` (the same machine).
//! `IDLE=80307ef4:3` skips a spin loop in `step`, `hist`, `split` and `lite` (`Idle`).

use mango_core::Gamecube;
use mango_core::bus::Bus;
use mango_core::cpu::{Cpu, Halt};
use mango_core::gx::NullRenderer;
use mango_test::{Press, boot, frame_hash, gpu_frame, run_field};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

/// One field the way `Gamecube::run_frame` runs it, with `run` in place of `Cpu::run`.
fn field_with(gc: &mut Gamecube, run: &mut impl FnMut(&mut Cpu, &mut Bus, u64) -> Result<(), Halt>) -> Result<(), Halt> {
    loop {
        let cpl = gc.bus.vi.cycles_per_line();
        let next = (gc.cpu.cycles / cpl + 1) * cpl;
        run(&mut gc.cpu, &mut gc.bus, next)?;
        let line = gc.bus.vi.frame_line(next);
        gc.bus.vi.start_line(line);
        if line == 0 || line == gc.bus.vi.field_lines(false) {
            gc.fields += 1;
            gc.bus.end_field();
            gc.bus.si.vblank();
            return Ok(());
        }
    }
}

/// The instruction at a physical address, if it is RAM.
fn word(bus: &Bus, pa: u32) -> u32 {
    if bus.is_memory(pa) && (pa as usize) + 4 <= bus.ram.len() { bus.ram_read32(pa) } else { 0 }
}

/// A short name for an opcode: the primary, and the extended field where there is one.
fn class(op: u32) -> String {
    let p = op >> 26;
    match p {
        4 => format!("p4/{}", (op >> 1) & 0x1F),
        19 | 31 | 63 => format!("p{p}/{}", (op >> 1) & 0x3FF),
        59 => format!("p59/{}", (op >> 1) & 0x1F),
        _ => format!("p{p}"),
    }
}

/// The target of a relative branch (b, bc) at `pc`, if `op` is one and it goes backwards.
fn back_target(pc: u32, op: u32) -> Option<u32> {
    let disp = match op >> 26 {
        18 if op & 2 == 0 => ((op & 0x03FF_FFFC) << 6) as i32 >> 6,
        16 if op & 2 == 0 => (op & 0xFFFC) as u16 as i16 as i32,
        _ => return None,
    };
    (disp <= 0).then(|| pc.wrapping_add(disp as u32))
}

/// The ceiling of skipping one spin loop (`IDLE=<pc hex>:<length>`, `step`/`hist`/`split`): at
/// its head, while the word it polls is zero, the clock jumps by whole iterations to the line's
/// end or the decrementer, whichever is first. Inexact (a device deadline in between is late), so
/// only the time means anything.
struct Idle {
    head: Option<(u32, u64)>,
    skipped: u64,
}

impl Idle {
    fn from_env() -> anyhow::Result<Idle> {
        let head = match std::env::var("IDLE") {
            Ok(v) => {
                let (pc, len) = v.split_once(':').unwrap_or((&v, "3"));
                Some((u32::from_str_radix(pc, 16)?, len.parse()?))
            }
            Err(_) => None,
        };
        Ok(Idle { head, skipped: 0 })
    }

    #[inline]
    fn skip(&mut self, cpu: &mut Cpu, bus: &mut Bus, until: u64) {
        if let Some((head, len)) = self.head {
            if cpu.pc == head && spinning(cpu, bus) {
                let n = (until.min(cpu.next_event()).saturating_sub(cpu.cycles + 1) / len) * len;
                cpu.cycles += n;
                self.skipped += n;
            }
        }
    }
}

/// At a spin loop's head (`lwz rD,d(rA)`): whether the word it loads is still zero.
fn spinning(cpu: &Cpu, bus: &mut Bus) -> bool {
    let mut c = cpu.clone();
    let Ok(pa) = c.translate_fetch(bus, cpu.pc) else { return false };
    let op = word(bus, pa);
    if op >> 26 != 32 {
        return false;
    }
    let ra = ((op >> 16) & 31) as usize;
    let ea = if ra == 0 { 0 } else { cpu.gpr[ra] }.wrapping_add(op as u16 as i16 as i32 as u32);
    c.translate_data(bus, ea, false).is_ok_and(|pa| bus.is_memory(pa) && word(bus, pa) == 0)
}

#[cfg(target_arch = "x86_64")]
fn tsc() -> u64 {
    // SAFETY: rdtsc has no preconditions on x86-64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Sampled timing of `Cpu::step`'s parts: about one instruction in 64 (a random gap, so loops
/// do not alias) has its device tick and interrupt line, and its fetch translation, run once
/// more and timed alone (both are idempotent here), then the step itself is timed. The step's
/// time is split by opcode class, and by whether it fed the GX FIFO.
fn split(gc: &mut Gamecube, measured: u32, idle: &mut Idle) -> anyhow::Result<()> {
    #[derive(Default)]
    struct Acc {
        n: u64,
        tick: u64,
        fetch: u64,
        empty: u64,
        clone: u64,
        step: u64,
        gx_n: u64,
        gx: u64,
        exc_n: u64,
        exc: u64,
        class: HashMap<String, (u64, u64)>,
    }
    let mut acc = Acc::default();
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = 0u64;
    let (t0, w0) = (tsc(), Instant::now());
    for _ in 0..measured {
        field_with(gc, &mut |cpu, bus, until| {
            while cpu.cycles < until {
                idle.skip(cpu, bus, until);
                if cpu.cycles < next {
                    cpu.step(bus)?;
                    continue;
                }
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                next = cpu.cycles + 32 + (rng % 64);
                let z = tsc();
                let copy = cpu.clone();
                let y = tsc();
                drop(copy);
                let x = tsc();
                acc.empty += x - y;
                acc.clone += (y - z).saturating_sub(x - y);
                let a = tsc();
                bus.now = cpu.cycles;
                bus.tick();
                let _ = bus.interrupt_line();
                let b = tsc();
                let op = cpu.clone().translate_fetch(bus, cpu.pc).ok().map(|pa| word(bus, pa));
                let c = tsc();
                let (fifo, exc) = (bus.gx_fifo_bytes, cpu.exception_counts.iter().sum::<u64>());
                let d = tsc();
                cpu.step(bus)?;
                let e = tsc();
                acc.n += 1;
                acc.tick += b - a;
                acc.fetch += c - b;
                acc.step += e - d;
                if bus.gx_fifo_bytes != fifo {
                    acc.gx_n += 1;
                    acc.gx += e - d;
                } else if cpu.exception_counts.iter().sum::<u64>() != exc {
                    acc.exc_n += 1;
                    acc.exc += e - d;
                } else if let Some(op) = op {
                    let s = acc.class.entry(class(op)).or_default();
                    s.0 += 1;
                    s.1 += e - d;
                }
            }
            Ok(())
        })
        .map_err(|h| anyhow::anyhow!("{h:x?}"))?;
    }
    let ns_per_tick = w0.elapsed().as_secs_f64() * 1e9 / (tsc() - t0) as f64;
    // The timer's own cost comes off every reading, and the copy's off the fetch.
    let e = acc.empty as f64 / acc.n as f64;
    let ns = |t: u64, n: u64| (t as f64 / n.max(1) as f64 - e).max(0.0) * ns_per_tick;
    println!("{} samples; ns a sampled instruction, the timer's own {:.2} ns taken off:", acc.n, e * ns_per_tick);
    println!(
        "  step {:.2}: device tick + interrupt line {:.2}, fetch translation {:.2}",
        ns(acc.step, acc.n),
        ns(acc.tick, acc.n),
        ns(acc.fetch.saturating_sub(acc.clone), acc.n)
    );
    let step_net = (acc.step as f64 - e * acc.n as f64).max(1.0);
    let share = |t: u64| 100.0 * t as f64 / step_net;
    println!(
        "  steps that fed the GX FIFO: {} ({:.1}% of samples), {:.1} ns each, {:.1}% of step time",
        acc.gx_n,
        100.0 * acc.gx_n as f64 / acc.n as f64,
        ns(acc.gx, acc.gx_n),
        share(acc.gx)
    );
    println!("  steps that took an exception: {}, {:.1} ns each, {:.1}% of step time", acc.exc_n, ns(acc.exc, acc.exc_n), share(acc.exc));
    let mut cl: Vec<_> = acc.class.iter().collect();
    cl.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    println!("  by opcode (share of step time, ns each, share of samples):");
    for (c, (n, t)) in cl.iter().take(30) {
        println!("    {c:>10} {:5.2}% {:7.1} ns {:5.2}%", share(*t), ns(*t, *n), 100.0 * *n as f64 / acc.n as f64);
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&a[1]);
    let (fields, measured): (u32, u32) = (a[2].parse()?, a[3].parse()?);
    let mode = a.get(4).map(String::as_str).unwrap_or("time");
    let sw = a.last().is_some_and(|s| s == "sw");
    let mut gc = boot(&path)?;
    if !sw {
        gc.bus.gx.renderer = Box::new(NullRenderer);
    }
    let presses: Vec<Press> = match std::env::var("PRESS") {
        Ok(p) => p.split(',').map(str::parse).collect::<anyhow::Result<_>>()?,
        Err(_) => Vec::new(),
    };
    let mut idle = Idle::from_env()?;
    // The engines run the same machine, so the fields before the measured ones may run on the
    // fast loop whatever MANGO_ENGINE measures.
    let measured_engine = gc.engine;
    if std::env::var("WARM").is_ok_and(|v| v == "fast") {
        gc.engine = mango_core::Engine::Fast;
    }
    let shots = std::env::var("SHOTS").ok().and_then(|v| v.rsplit_once(':').map(|(p, n)| (p.to_string(), n.parse::<u64>().unwrap_or(300))));
    for _ in 0..fields - measured {
        run_field(&mut gc, &presses)?;
        if let Some((prefix, every)) = &shots {
            if gc.fields % every == 0 {
                mango_test::write_png(&gpu_frame(&mut gc), std::path::Path::new(&format!("{prefix}-{:05}.png", gc.fields)))?;
            }
        }
    }
    gc.engine = measured_engine;
    let (c0, x0) = (gc.cpu.cycles, gc.cpu.exception_counts);
    let start = Instant::now();
    match mode {
        "time" => {
            for _ in 0..measured {
                run_field(&mut gc, &presses)?;
            }
        }
        "hist" => {
            let mut pcs: HashMap<u32, u64> = HashMap::new();
            for _ in 0..measured {
                field_with(&mut gc, &mut |cpu, bus, until| {
                    while cpu.cycles < until {
                        idle.skip(cpu, bus, until);
                        *pcs.entry(cpu.pc).or_default() += 1;
                        cpu.step(bus)?;
                    }
                    Ok(())
                })
                .map_err(|h| anyhow::anyhow!("{h:x?}"))?;
            }
            report_hist(&mut gc, &pcs);
        }
        "split" => split(&mut gc, measured, &mut idle)?,
        "step" => {
            for _ in 0..measured {
                field_with(&mut gc, &mut |cpu, bus, until| {
                    while cpu.cycles < until {
                        idle.skip(cpu, bus, until);
                        cpu.step(bus)?;
                    }
                    Ok(())
                })
                .map_err(|h| anyhow::anyhow!("{h:x?}"))?;
            }
        }
        "lite" => {
            let n: u64 = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(32);
            // (msr, page) -> physical page of the last fetch translation.
            let mut page: Option<(u32, u32, u32)> = None;
            // A count, not the clock: the idle skip jumps the clock past multiples of n.
            let mut count = 0u64;
            for _ in 0..measured {
                field_with(&mut gc, &mut |cpu, bus, until| {
                    while cpu.cycles < until {
                        idle.skip(cpu, bus, until);
                        count += 1;
                        if count % n == 0 {
                            cpu.step(bus)?;
                            page = None;
                            continue;
                        }
                        let pc = cpu.pc;
                        let pa = match page {
                            Some((m, p, pp)) if m == cpu.msr && p == pc >> 12 => pp | (pc & 0xFFF),
                            _ => match cpu.translate_fetch(bus, pc) {
                                Ok(pa) => {
                                    page = Some((cpu.msr, pc >> 12, pa & !0xFFF));
                                    pa
                                }
                                Err(_) => {
                                    cpu.cycles += 1;
                                    continue;
                                }
                            },
                        };
                        let op = bus.read32(pa);
                        cpu.cycles += 1;
                        let msr = cpu.msr;
                        cpu.execute_one(bus, op)?;
                        if cpu.msr != msr {
                            page = None;
                        }
                    }
                    Ok(())
                })
                .map_err(|h| anyhow::anyhow!("{h:x?}"))?;
            }
        }
        m => anyhow::bail!("unknown mode {m}"),
    }
    let el = start.elapsed();
    let instr = gc.cpu.cycles - c0;
    let ms = el.as_secs_f64() * 1000.0 / measured as f64;
    println!(
        "{mode}: {ms:.2} ms a field over fields {}-{fields}; {:.2} M instructions a field, {:.1} MIPS, {:.2} ns an instruction",
        fields - measured,
        instr as f64 / measured as f64 / 1e6,
        instr as f64 / el.as_secs_f64() / 1e6,
        el.as_secs_f64() * 1e9 / instr as f64
    );
    if idle.head.is_some() {
        println!("idle: skipped {:.2} M instructions a field", idle.skipped as f64 / measured as f64 / 1e6);
    }
    let x: Vec<String> = (0..32)
        .filter(|&v| gc.cpu.exception_counts[v] != x0[v])
        .map(|v| format!("{:03X}h {:.1}", v << 8, (gc.cpu.exception_counts[v] - x0[v]) as f64 / measured as f64))
        .collect();
    println!("exceptions a field: {}", x.join(", "));
    let frame = gpu_frame(&mut gc);
    println!("frame {:016x}", frame_hash(&frame));
    if let Ok(p) = std::env::var("PNG") {
        mango_test::write_png(&frame, std::path::Path::new(&p))?;
    }
    Ok(())
}

fn report_hist(gc: &mut Gamecube, pcs: &HashMap<u32, u64>) {
    let total: u64 = pcs.values().sum();
    let pct = |n: u64| 100.0 * n as f64 / total as f64;
    // Fetch words through the CPU's own translation with MSR[IR] set (the field may end inside
    // a handler), from a copy each time (an ISI changes the MSR); a PC it no longer maps falls
    // back to the usual 80000000h/C0000000h BATs.
    let mut fetch = |pc: u32| {
        let mut cpu = gc.cpu.clone();
        cpu.msr |= mango_core::cpu::msr::IR;
        let pa = cpu.translate_fetch(&mut gc.bus, pc).unwrap_or(pc & 0x3FFF_FFFF);
        word(&gc.bus, pa)
    };
    let words: HashMap<u32, u32> = pcs.keys().map(|&pc| (pc, fetch(pc))).collect();

    println!("{} distinct PCs, {total} instructions", pcs.len());
    let mut by_class: HashMap<String, u64> = HashMap::new();
    for (pc, n) in pcs {
        *by_class.entry(class(words[pc])).or_default() += n;
    }
    let mut classes: Vec<_> = by_class.into_iter().collect();
    classes.sort_by(|a, b| b.1.cmp(&a.1));
    println!("opcodes:");
    for (c, n) in classes.iter().take(40) {
        println!("  {c:>10} {:5.2}%", pct(*n));
    }

    // Loops: each backward branch executed, its body [target, branch].
    let mut loops: Vec<(u32, u32, u64, u64)> = Vec::new();
    for (&pc, &n) in pcs {
        if let Some(t) = back_target(pc, words[&pc]) {
            if pc.wrapping_sub(t) <= 0x400 {
                let body: u64 = (t..=pc).step_by(4).map(|p| pcs.get(&p).copied().unwrap_or(0)).sum();
                loops.push((t, pc, n, body));
            }
        }
    }
    loops.sort_by(|a, b| b.3.cmp(&a.3));
    println!("loops (target..branch, times the branch ran, share of all instructions in the body):");
    for &(t, b, n, body) in loops.iter().take(12) {
        println!("  {t:08x}..{b:08x} {n:>10} {:5.2}%", pct(body));
        if b.wrapping_sub(t) <= 0x40 {
            for p in (t..=b).step_by(4) {
                println!(
                    "      {p:08x}: {:08x} x{}",
                    words.get(&p).copied().unwrap_or_else(|| fetch(p)),
                    pcs.get(&p).copied().unwrap_or(0)
                );
            }
        }
    }

    let mut hot: Vec<_> = pcs.iter().collect();
    hot.sort_by(|a, b| b.1.cmp(a.1));
    println!("hottest PCs:");
    for (pc, n) in hot.iter().take(30) {
        println!("  {pc:08x}: {:08x} {:5.2}%", words[pc], pct(**n));
    }
}
