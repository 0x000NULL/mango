//! How big a decoded font F-Zero GX's buffer holds, by variation (CLEAN-ROOM, Exposures,
//! 2026-10-21): `fontsize <image> <at> <fields> <size>...` (sizes in hex) runs the image once per
//! size with the ROM's ANSI font decoding to that many bytes (ours, cut short or padded with 5Ah),
//! and prints for each run: the field the CPU stopped at (if it did), the first field whose frame
//! differs from the first size's run, the UART's length, and the RAM bytes that differ from the
//! first run outside the decoded font, at field `at` and at the end (as address ranges). It also
//! prints where the decoded font lies at field `at` (found as data: our own font's first 40h
//! bytes), how far the padding reaches there, the bytes just past our font's size, and the EXI
//! DMAs. Runtime observation only; its output about titles stays out of git.

use mango_core::font::glyphs::{yay0_decode, yay0_encode};
use mango_core::font::{ANSI_ADDRESS, rom_byte};
use mango_test::{boot, frame, frame_hash, run_field};
use std::path::PathBuf;

const RAM: usize = 24 << 20;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&a[1]);
    let at_field: u64 = a[2].parse()?;
    let fields: u64 = a[3].parse()?;
    let sizes = a[4..].iter().map(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16)).collect::<Result<Vec<_>, _>>()?;
    let ours = yay0_decode(&(0..0x3000).map(|i| rom_byte(ANSI_ADDRESS + i)).collect::<Vec<_>>()).expect("our font decodes");
    println!("our decoded font: {:x} bytes", ours.len());
    let mut first: Option<(Vec<u64>, Vec<u8>, Vec<u8>)> = None;
    let find = |ram: &[u8]| -> Vec<usize> { ram.windows(0x40).enumerate().filter(|(_, w)| *w == &ours[..0x40]).map(|(i, _)| i).collect() };
    let ranges = |a: &[u8], b: &[u8], skip: &dyn Fn(usize) -> bool| -> (usize, String) {
        let (mut n, mut out, mut open) = (0, Vec::new(), None::<usize>);
        for i in 0..=RAM {
            let d = i < RAM && a[i] != b[i] && !skip(i);
            n += d as usize;
            match (d, open) {
                (true, None) => open = Some(i),
                (false, Some(s)) => {
                    out.push(format!("{:08x}+{:x}", 0x8000_0000 | s as u32, i - s));
                    open = None;
                }
                _ => {}
            }
        }
        let shown = out.len().min(12);
        (n, format!("{}{}", out[..shown].join(" "), if out.len() > shown { format!(" (+{} more)", out.len() - shown) } else { String::new() }))
    };
    for &size in &sizes {
        let mut font = ours.clone();
        font.resize(size, 0x5A);
        let image = yay0_encode(&font);
        if image.len() > 0x3000 {
            println!("size {size:x}: its Yay0 image is {:x} bytes, more than the 3000h read; skipped", image.len());
            continue;
        }
        let mut gc = boot(&path)?;
        gc.bus.exi.rom_font = Some(image);
        gc.bus.io_trace = Some(mango_core::bus::IoTrace { capacity: 1 << 20, log: Default::default() });
        let (mut mar, mut len) = (0u32, 0u32);
        let mut hashes = Vec::new();
        let mut stopped = None;
        let mut early = Vec::new();
        while gc.fields < fields {
            if gc.fields == at_field {
                gc.bus.land_all();
                early = gc.bus.ram_slice(0, RAM).to_vec();
            }
            if let Err(e) = run_field(&mut gc, &[]) {
                stopped = Some((gc.fields, e.to_string()));
                break;
            }
            hashes.push(frame_hash(&frame(&gc)));
            for acc in gc.bus.io_trace.as_mut().unwrap().log.drain(..) {
                match (acc.write, acc.pa) {
                    (true, 0x0C00_6804) => mar = acc.value,
                    (true, 0x0C00_6808) => len = acc.value,
                    (true, 0x0C00_680C) if acc.value & 3 == 3 && first.is_none() && len != 0x100 => {
                        println!("field {}: EXI 0 DMA {} {mar:08x}+{len:x}", gc.fields, if acc.value & 0xC == 0 { "read" } else { "write" })
                    }
                    _ => {}
                }
            }
        }
        gc.bus.land_all();
        let ram = gc.bus.ram_slice(0, RAM).to_vec();
        let at = find(&early);
        let at_hex: Vec<String> = at.iter().map(|i| format!("{:08x}", 0x8000_0000 | *i as u32)).collect();
        print!("size {size:x}: at field {at_field} the font is at [{}]", at_hex.join(", "));
        for &d in &at {
            // How far the padding (5Ah) or our font's own last bytes reach there.
            let mut e = d + ours.len().min(size);
            while e < RAM && early[e] == 0x5A {
                e += 1;
            }
            print!(", padding to {:08x}", 0x8000_0000 | e as u32);
            let past = d + ours.len();
            print!(" (the 20h bytes at {:08x}: {:02x?})", 0x8000_0000 | past as u32, &early[past..past + 0x20]);
        }
        match &stopped {
            Some((f, e)) => print!(", the CPU stopped at field {f} ({e})"),
            None => print!(", ran {fields} fields"),
        }
        print!(", UART {} bytes", gc.bus.exi.uart.len());
        if let Some((h0, r0, e0)) = &first {
            match hashes.iter().zip(h0).position(|(x, y)| x != y) {
                Some(f) => print!(", frames differ from field {}", f + 1),
                None => print!(", frames as the first run's"),
            }
            let skip = |i: usize| at.iter().any(|&d| i >= d && i < d + size.max(sizes[0]));
            let (n, r) = ranges(&early, e0, &skip);
            print!("
  at field {at_field}, {n} RAM bytes differ outside the font: {r}");
            let (n, r) = ranges(&ram, r0, &skip);
            print!("
  at the end, {n}: {r}");
        }
        println!();
        if first.is_none() {
            first = Some((hashes, ram, early));
        }
    }
    Ok(())
}
