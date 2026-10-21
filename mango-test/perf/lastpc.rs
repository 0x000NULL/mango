//! Where a title went before the CPU stopped: `lastpc <image> <from-field> [ram-dump]` runs the
//! image to `from-field`, then one instruction at a time (the reference interpreter, as
//! `Gamecube::run_frame` steps the lines) until the CPU stops, and prints the last 256 PCs (with
//! lr) and the registers; with a path, it also writes RAM there. It reads only the emulated
//! machine's state, never its code: no opcode words (CLEAN-ROOM, 2026-10-21). Its output about
//! titles stays out of git.

use mango_test::{boot, run_field};
use std::collections::VecDeque;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&a[1]);
    let from: u64 = a[2].parse()?;
    let mut gc = boot(&path)?;
    while gc.fields < from {
        run_field(&mut gc, &[])?;
    }
    let mut last: VecDeque<(u32, u32)> = VecDeque::with_capacity(256);
    let halt = loop {
        let cpl = gc.bus.vi.cycles_per_line();
        let next = (gc.cpu.cycles / cpl + 1) * cpl;
        let mut stopped = None;
        while gc.cpu.cycles < next {
            let pc = gc.cpu.pc;
            if last.len() == 256 {
                last.pop_front();
            }
            last.push_back((pc, gc.cpu.lr));
            if let Err(h) = gc.cpu.run(&mut gc.bus, gc.cpu.cycles + 1) {
                stopped = Some(h);
                break;
            }
        }
        if let Some(h) = stopped {
            break h;
        }
        let line = gc.bus.vi.frame_line(next);
        gc.bus.vi.start_line(line);
        if line == 0 || line == gc.bus.vi.field_lines(false) {
            gc.fields += 1;
            gc.bus.end_field();
            gc.bus.si.vblank();
            if gc.fields % 10 == 0 {
                eprintln!("field {}", gc.fields);
            }
        }
    };
    println!("field {}: the CPU stopped: {halt:?}", gc.fields);
    for (pc, lr) in &last {
        println!("{pc:08x}  lr {lr:08x}");
    }
    let c = &gc.cpu;
    println!("pc {:08x} lr {:08x} ctr {:08x} msr {:08x} srr0 {:08x} srr1 {:08x}", c.pc, c.lr, c.ctr, c.msr, c.srr0, c.srr1);
    for (i, r) in c.gpr.iter().enumerate() {
        print!("r{i}={r:08x}{}", if i % 8 == 7 { "\n" } else { " " });
    }
    if let Some(out) = a.get(3) {
        std::fs::write(out, &gc.bus.ram)?;
        println!("RAM written to {out}");
    }
    Ok(())
}
