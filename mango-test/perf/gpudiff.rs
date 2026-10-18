//! Where mango-gpu leaves mango-sw on this adapter: `gpudiff [image...] [--fields N]` (our
//! programs by default, 30 fields) runs each image with both renderers side by side and prints
//! every pixel that differs (up to 64, with both colours), then runs mango-gpu alone and prints
//! the RAM bytes that differ from mango-sw's, grouped into runs, and the copy ranges they fall
//! in. For the Mac's inexact pixels (M3).

use mango_test::{CopyLog, boot, boot_tee, frame, gpu_frame, ram_diff, repo_root, run, run_field};
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let mut images = Vec::new();
    let mut fields = 30;
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        if x == "--fields" {
            fields = a.next().unwrap().parse()?;
        } else {
            images.push(PathBuf::from(x));
        }
    }
    if images.is_empty() {
        let bin = repo_root().join("tests/roms/bin");
        for n in ["hello", "gxtest", "gxtest2", "gxtest3", "gxtest4", "gxtest5", "gxtest6"] {
            images.push(bin.join(format!("{n}.iso")));
        }
    }
    let r = mango_gpu::GpuRenderer::new().map_err(anyhow::Error::msg)?;
    println!("GPU: {}", r.adapter());
    drop(r);
    for path in &images {
        let name = path.file_name().unwrap().to_string_lossy();
        let mut gc = boot_tee(path)?;
        for _ in 0..fields {
            run_field(&mut gc, &[])?;
        }
        let sw = frame(&gc);
        let gpu = gpu_frame(&mut gc);
        let mut n = 0;
        let mut worst = 0;
        for (i, (s, g)) in sw.rgba.chunks(4).zip(gpu.rgba.chunks(4)).enumerate() {
            if s != g {
                n += 1;
                let d = s.iter().zip(g).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                worst = worst.max(d);
                if n <= 64 {
                    println!("{name}: pixel ({}, {}) sw {s:02x?} gpu {g:02x?}", i as u32 % sw.width, i as u32 / sw.width);
                }
            }
        }
        println!("{name}: {n} pixels differ in the frame, by at most {worst}");

        let sw = run(path, fields)?;
        let mut gc = boot(path)?;
        let log = CopyLog { gpu: mango_gpu::GpuRenderer::new().map_err(anyhow::Error::msg)?, ranges: Default::default() };
        let ranges = log.ranges.clone();
        gc.bus.gx.renderer = Box::new(log);
        for _ in 0..fields {
            run_field(&mut gc, &[])?;
            gpu_frame(&mut gc);
        }
        gc.bus.land_all();
        let copies = ranges.lock().unwrap().clone();
        for (s, l) in &copies {
            println!("{name}: copy to {s:08x}..{:08x}", s + l);
        }
        let (n, outside, _, _) = ram_diff(&gc.bus.ram, &sw.bus.ram, &copies);
        println!("{name}: {n} RAM bytes differ, {outside} outside the copies");
        let mut runs = 0;
        let mut i = 0;
        let (g, s) = (&gc.bus.ram, &sw.bus.ram);
        while i < g.len() && runs < 32 {
            if g[i] != s[i] {
                let start = i;
                while i < g.len() && g[i] != s[i] {
                    i += 1;
                }
                let end = i.min(start + 8);
                println!("{name}: RAM {start:08x}..{i:08x} sw {:02x?} gpu {:02x?}", &s[start..end], &g[start..end]);
                runs += 1;
            }
            i += 1;
        }
    }
    Ok(())
}
