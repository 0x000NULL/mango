//! Start-up on the GPU: `startup <image> [fields]` times opening the device, building the
//! renderer, the draw pipelines it compiles, and the fields to the first frame mango-gpu holds.
//! Run it twice for cold and warm. The pipeline cache goes in MANGO_CACHE_DIR (else none). A
//! driver's own shader cache survives between runs too: on NVIDIA, point
//! __GL_SHADER_DISK_CACHE_PATH at an empty directory for a cold driver.

use mango_test::{boot, run_field};
use std::path::PathBuf;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&a[1]);
    let fields: u32 = a.get(2).map(|f| f.parse()).transpose()?.unwrap_or(30);
    let start = Instant::now();
    let mut gc = boot(&path)?;
    let booted = start.elapsed();
    let dir = std::env::var_os("MANGO_CACHE_DIR").map(std::path::PathBuf::from);
    let r = mango_gpu::GpuRenderer::with_options(1, dir.as_deref()).map_err(anyhow::Error::msg)?;
    let made = start.elapsed();
    let times = r.times.clone();
    gc.bus.gx.renderer = Box::new(r);
    let mut first = None;
    for f in 0..fields {
        run_field(&mut gc, &[])?;
        let layout = gc.bus.vi.layout();
        if first.is_none() && gc.bus.gx.renderer.frame(&layout, &gc.bus.ram).is_some() {
            first = Some((f, start.elapsed()));
        }
    }
    let total = start.elapsed();
    let t = *times.lock().unwrap();
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    println!(
        "boot {:.0} ms; renderer {:.0} ms (device {:.0}, setup {:.0}); {} draw pipelines in {:.0} ms (waited {:.0} ms, {} draws stood in); first frame {}; {} fields in {:.0} ms",
        ms(booted),
        ms(made - booted),
        ms(t.open),
        ms(t.setup),
        t.pipeline_count,
        ms(t.pipelines),
        ms(t.pipeline_waits),
        t.stand_ins,
        first.map(|(f, d)| format!("at field {f}, {:.0} ms", ms(d))).unwrap_or("none".into()),
        fields,
        ms(total)
    );
    Ok(())
}
