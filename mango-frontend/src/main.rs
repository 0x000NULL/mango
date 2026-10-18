//! mango: `mango --headless --frames N [--dump out.png] [--renderer sw|gpu] [--scale 1-4] <disc>`.
//! Prints the fields run per second and the CPU's speed (the speed table in PROGRESS is always
//! taken under `--profile dist`). The window arrives at M4.
//!
//! On the GPU, each field asks for the newest picture back (a field late, never waiting), as the
//! window will. Without a hardware adapter, or once the device is lost, mango-sw draws.

use anyhow::{Result, bail};
use clap::{Parser, ValueEnum};
use mango_test::{Frame, boot, frame_hash, gpu_frame, write_png};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Renderer {
    Sw,
    Gpu,
}

#[derive(Parser)]
#[command(name = "mango", about = "MANGO, a GameCube emulator")]
struct Args {
    /// A disc (.iso/.gcm/.ciso, or inside a .zip) or a .dol.
    image: PathBuf,
    /// Run without a window (the only mode until M4).
    #[arg(long)]
    headless: bool,
    #[arg(long, default_value_t = 60)]
    frames: u32,
    /// Write the last field's picture as a PNG.
    #[arg(long)]
    dump: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = Renderer::Sw)]
    renderer: Renderer,
    /// The GPU renderer's internal resolution, 1x to 4x (the dump is that many times the size).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=4))]
    scale: u32,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if !args.headless {
        bail!("the window arrives at M4; use --headless");
    }
    let mut gc = boot(&args.image)?;
    if args.renderer == Renderer::Gpu {
        match mango_gpu::GpuRenderer::with_options(args.scale, mango_gpu::cache_dir().as_deref()) {
            Ok(r) => {
                eprintln!("GPU: {}", r.adapter());
                gc.bus.gx.renderer = Box::new(r);
            }
            Err(e) => eprintln!("the GPU renderer did not open ({e}): using the software renderer"),
        }
    }
    let start = Instant::now();
    let cycles0 = gc.cpu.cycles;
    let mut f = Frame { width: 0, height: 0, rgba: Vec::new() };
    for _ in 0..args.frames {
        if let Err(h) = gc.run_frame() {
            bail!("field {}: the CPU stopped: {h:x?}", gc.fields);
        }
        f = gpu_frame(&mut gc);
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{} fields in {:.2} s: {:.1} fields/s, {:.1} MIPS; frame {:016x}",
        args.frames,
        secs,
        args.frames as f64 / secs,
        (gc.cpu.cycles - cycles0) as f64 / secs / 1e6,
        frame_hash(&f)
    );
    if let Some(p) = &args.dump {
        write_png(&f, p)?;
    }
    Ok(())
}
