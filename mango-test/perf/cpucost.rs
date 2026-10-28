//! Where the interpreter's time goes (M6's profile before speed work, docs/M6-DESIGN.md):
//! `cpucost <image> <fields> <measured> <mode> [arg]` runs the image to `fields` with no renderer
//! and looks at the last `measured` fields.
//!
//! - `time`: ms a field and guest instructions a field (`Gamecube::run_frame`, the real loop).
//! - `hist`: the same fields stepped one instruction at a time from here, counting each PC: the
//!   hottest PCs, and the loops (a backward jump of the PC and the PCs it spans) with their share
//!   of every instruction, the ceiling an idle-loop fast path could reach.
//! - `lite N`: an inexact ceiling for the per-instruction overhead. `Cpu::step` (the devices'
//!   tick, the interrupt line, the BAT fetch translation) runs every Nth instruction only; the
//!   others fetch through a translation cached per 4 KB page and call `execute_one`. The guest
//!   diverges, so only the time means anything.
//! - `step`: `time` stepped one instruction at a time from here.
//! - `split`: sampled timing of the step's parts (`split` below).
//! - `sw` as the last argument keeps mango-sw behind the GPU instead of no renderer.
//!
//! `PRESS=400:A,700:A,1300:START` scripts port 1 as mango-test's `--press` does (Melee).
//! `PNG=out.png` writes the last frame, `SHOTS=<prefix>:<every>` one every so many fields before
//! the measured ones (with `sw`; no renderer leaves the XFB unwritten).
//! `WARM=fast` runs the fields before the measured ones on `Cpu::run_fast` (the same machine).
//!
//! A title's code is never decoded here: PCs are locations only, and no instruction word is read
//! or printed (CLEAN-ROOM Exposures, 2026-10-28; that day retired the opcode histogram, the
//! opcode classes in `split` and the `IDLE` spin-loop skip, which decoded the loop's load).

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

#[cfg(target_arch = "x86_64")]
fn tsc() -> u64 {
    // SAFETY: rdtsc has no preconditions on x86-64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Sampled timing of `Cpu::step`'s parts: about one instruction in 64 (a random gap, so loops
/// do not alias) has its device tick and interrupt line, and its fetch translation, run once
/// more and timed alone (both are idempotent here), then the step itself is timed. The step's
/// time is split by whether it fed the GX FIFO or took an exception.
fn split(gc: &mut Gamecube, measured: u32) -> anyhow::Result<()> {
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
    }
    let mut acc = Acc::default();
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = 0u64;
    let (t0, w0) = (tsc(), Instant::now());
    for _ in 0..measured {
        field_with(gc, &mut |cpu, bus, until| {
            while cpu.cycles < until {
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
                let _ = cpu.clone().translate_fetch(bus, cpu.pc);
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
            // (from, to) -> times: each step that moved the PC backwards, at most 1 KB, without
            // taking an exception (a vector is not a loop).
            let mut back: HashMap<(u32, u32), u64> = HashMap::new();
            for _ in 0..measured {
                field_with(&mut gc, &mut |cpu, bus, until| {
                    while cpu.cycles < until {
                        let (pc, exc) = (cpu.pc, cpu.exception_counts.iter().sum::<u64>());
                        *pcs.entry(pc).or_default() += 1;
                        cpu.step(bus)?;
                        if cpu.pc <= pc && pc - cpu.pc <= 0x400 && cpu.exception_counts.iter().sum::<u64>() == exc {
                            *back.entry((pc, cpu.pc)).or_default() += 1;
                        }
                    }
                    Ok(())
                })
                .map_err(|h| anyhow::anyhow!("{h:x?}"))?;
            }
            report_hist(&pcs, &back);
        }
        "split" => split(&mut gc, measured)?,
        "step" => {
            for _ in 0..measured {
                field_with(&mut gc, &mut |cpu, bus, until| {
                    while cpu.cycles < until {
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
            // A count of instructions, not the clock.
            let mut count = 0u64;
            for _ in 0..measured {
                field_with(&mut gc, &mut |cpu, bus, until| {
                    while cpu.cycles < until {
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

fn report_hist(pcs: &HashMap<u32, u64>, back: &HashMap<(u32, u32), u64>) {
    let total: u64 = pcs.values().sum();
    let pct = |n: u64| 100.0 * n as f64 / total as f64;
    println!("{} distinct PCs, {total} instructions", pcs.len());

    // Loops: each backward jump of the PC, its body the PCs from where it lands to where it left.
    let mut loops: Vec<(u32, u32, u64, u64)> = back
        .iter()
        .map(|(&(from, to), &n)| (to, from, n, (to..=from).step_by(4).map(|p| pcs.get(&p).copied().unwrap_or(0)).sum()))
        .collect();
    loops.sort_by(|a, b| b.3.cmp(&a.3));
    println!("loops (target..from, times the PC jumped back, share of all instructions in the body):");
    for &(t, b, n, body) in loops.iter().take(12) {
        println!("  {t:08x}..{b:08x} {n:>10} {:5.2}%", pct(body));
    }

    let mut hot: Vec<_> = pcs.iter().collect();
    hot.sort_by(|a, b| b.1.cmp(a.1));
    println!("hottest PCs:");
    for (pc, n) in hot.iter().take(30) {
        println!("  {pc:08x} {:5.2}%", pct(**n));
    }
}
