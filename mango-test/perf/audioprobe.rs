//! What a title asks of the audio hardware (M5-DESIGN step 1): `audioprobe <image> <fields>
//! [presses...]` runs the image and prints, by field, each DSP task booted (its microcode hash
//! and size), the mails to the DSP after it, the audio DMA set-ups (DSP 5030h-5036h), the DSP
//! control register's writes, the AICR writes and any DVD audio-stream commands (DI E1h-E4h), and
//! how many samples of the blocks the DMA plays sit at full scale (read at the field's end, when a
//! block set up in it is still unchanged: the CPU refills it three blocks later). It reads the
//! hardware register trace and those blocks; the output about titles stays out of git.

use mango_test::{Press, boot, run_field};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&a[1]);
    let fields: u64 = a[2].parse()?;
    let presses = a[3..].iter().map(|p| p.parse()).collect::<anyhow::Result<Vec<Press>>>()?;
    let mut gc = boot(&path)?;
    gc.bus.io_trace = Some(mango_core::bus::IoTrace { capacity: 1 << 20, log: Default::default() });
    let mut started = 0;
    let mut mails_seen = 0;
    // Mails after the newest task: the first few verbatim, then counted by their high half.
    let mut verbatim = 0;
    let mut by_high: BTreeMap<u16, u64> = BTreeMap::new();
    let (mut dma_hi, mut dma_lo) = (0u32, 0u32);
    let mut dma_setups: BTreeMap<(u32, u32), u64> = BTreeMap::new();
    let mut di_cmd = [0u32; 3];
    let mut csr_writes: BTreeMap<u16, u64> = BTreeMap::new();
    // Samples of the played blocks: in all, at full scale (i16::MIN or MAX), and at 30000 or more.
    let (mut played, mut full, mut near) = (0u64, 0u64, 0u64);
    let mut blocks = Vec::new();
    for _ in 0..fields {
        run_field(&mut gc, &presses)?;
        let f = gc.fields;
        let t = &gc.bus.dsp.task;
        if t.started != started {
            started = t.started;
            println!(
                "field {f}: task {started} booted: ucode {:016x?}, IRAM {:08x}+{:x} at {:x}, DRAM {:08x}, init {:x}",
                t.ucode_hash, t.iram_mmem, t.iram_len, t.iram_addr, t.dram_mmem, t.init_vector
            );
            verbatim = 0;
        }
        let log = &gc.bus.dsp.mail_log;
        for &m in &log[mails_seen..] {
            if started > 0 && verbatim < 40 {
                println!("field {f}: mail {m:08x}");
                verbatim += 1;
            } else {
                *by_high.entry((m >> 16) as u16).or_default() += 1;
            }
        }
        mails_seen = log.len();
        let trace = gc.bus.io_trace.as_mut().unwrap();
        for acc in trace.log.drain(..) {
            if !acc.write {
                continue;
            }
            match acc.pa {
                0x0C00_5030 if acc.size == 4 => (dma_hi, dma_lo) = (acc.value >> 16, acc.value & 0xFFFF),
                0x0C00_5030 => dma_hi = acc.value,
                0x0C00_5032 => dma_lo = acc.value,
                0x0C00_5036 => {
                    let start = (dma_hi & 0x3FF) << 16 | (dma_lo & 0xFFE0);
                    let n = dma_setups.entry((start, (acc.value & 0x7FFF) * 32)).or_default();
                    if *n == 0 {
                        println!("field {f}: audio DMA {start:08x}+{:x} {}", (acc.value & 0x7FFF) * 32, if acc.value & 0x8000 != 0 { "play" } else { "stop" });
                    }
                    *n += 1;
                    if acc.value & 0x8000 != 0 {
                        blocks.push((start as usize, (acc.value & 0x7FFF) as usize * 32));
                    }
                }
                // The DSP control register: the first of each value written, then a count.
                0x0C00_500A => {
                    let n = csr_writes.entry(acc.value as u16).or_default();
                    if *n == 0 {
                        println!("field {f}: DSP CSR <- {:04x}", acc.value);
                    }
                    *n += 1;
                }
                0x0C00_6C00 => println!("field {f}: AICR <- {:08x}", acc.value),
                0x0C00_6C04 => println!("field {f}: AIVR <- {:08x}", acc.value),
                0x0C00_6008 => di_cmd[0] = acc.value,
                0x0C00_600C => di_cmd[1] = acc.value,
                0x0C00_6010 => di_cmd[2] = acc.value,
                0x0C00_601C if acc.value & 1 != 0 && (0xE1..=0xE4).contains(&(di_cmd[0] >> 24)) => {
                    println!("field {f}: DI stream command {:08x} {:08x} {:08x}", di_cmd[0], di_cmd[1], di_cmd[2])
                }
                _ => {}
            }
        }
        for (start, len) in blocks.drain(..) {
            for b in gc.bus.ram.get(start..start + len).unwrap_or(&[]).chunks_exact(2) {
                let v = i16::from_be_bytes([b[0], b[1]]);
                played += 1;
                full += (v == i16::MIN || v == i16::MAX) as u64;
                near += (v.unsigned_abs() >= 30000) as u64;
            }
        }
    }
    println!("after field {}: {} mails; later mails by high half: {by_high:x?}", gc.fields, mails_seen);
    println!("audio DMA set-ups (start, length) -> count: {dma_setups:x?}");
    println!("played block samples: {played}, at full scale {full}, at 30000 or more {near}");
    println!("DSP CSR writes (value -> count): {csr_writes:x?}");
    println!("mails from the DSP still queued: {:x?}; CSR now {:04x}", gc.bus.dsp.outbox, gc.bus.dsp.csr);
    Ok(())
}
