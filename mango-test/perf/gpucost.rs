//! What drawing costs the emulation thread: `gpucost <image> <fields> <measured>` runs the image
//! to `fields`, timing the last `measured` fields under each renderer (none, mango-sw, mango-gpu
//! with the frontend's deferred frames, mango-gpu waiting for every frame), and mango-gpu's split
//! of its time. M3's measurement before specialised pipelines (PROGRESS).

use mango_core::gx::NullRenderer;
use mango_test::{boot, frame_hash, gpu_frame, run_field};
use std::path::PathBuf;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&a[1]);
    let (fields, measured): (u32, u32) = (a[2].parse()?, a[3].parse()?);
    let only = a.get(4).cloned();
    for which in ["none", "sw", "gpu", "gpu-sync"] {
        if only.as_deref().is_some_and(|o| o != which) {
            continue;
        }
        let mut gc = boot(&path)?;
        let mut times = None;
        match which {
            "none" => gc.bus.gx.renderer = Box::new(NullRenderer),
            "sw" => {}
            _ => {
                let mut r = mango_gpu::GpuRenderer::new().map_err(anyhow::Error::msg)?;
                r.sync_frames = which == "gpu-sync";
                times = Some(r.times.clone());
                gc.bus.gx.renderer = Box::new(r);
            }
        }
        let mut start = Instant::now();
        let mut before = mango_gpu::Times::default();
        let mut last = gpu_frame(&mut gc);
        for f in 0..fields {
            if f == fields - measured {
                start = Instant::now();
                if let Some(t) = &times {
                    before = *t.lock().unwrap();
                }
            }
            run_field(&mut gc, &[])?;
            last = gpu_frame(&mut gc);
        }
        let per = |d: std::time::Duration| d.as_secs_f64() * 1000.0 / measured as f64;
        println!("{which:>8}: {:.2} ms a field over the last {measured}; frame {:016x}", per(start.elapsed()), frame_hash(&last));
        if let Some(t) = &times {
            let t = *t.lock().unwrap();
            println!(
                "          draw {:.2} (textures {:.2}), texture copies {:.2}, XFB copies {:.2}, frame {:.2}; flush {:.2} (within those)",
                per(t.draw - before.draw),
                per(t.textures - before.textures),
                per(t.texture_copy - before.texture_copy),
                per(t.xfb_copy - before.xfb_copy),
                per(t.frame - before.frame),
                per(t.flush - before.flush)
            );
            let n = |a: u64, b: u64| (a - b) as f64 / measured as f64;
            println!(
                "          a field: {:.1} texture copies recorded, {:.1} landed, {:.1} by force; landing {:.2} ms",
                n(t.copies_recorded, before.copies_recorded),
                n(t.copies_landed, before.copies_landed),
                n(t.copies_forced, before.copies_forced),
                per(t.landing - before.landing)
            );
            println!(
                "          a field: submit {:.2} ms, {:.0} passes, {:.0} draw calls, {:.0} snapshots",
                per(t.submit - before.submit),
                n(t.passes, before.passes),
                n(t.draw_calls, before.draw_calls),
                n(t.snapshots, before.snapshots)
            );
        }
    }
    Ok(())
}
