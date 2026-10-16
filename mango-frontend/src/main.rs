//! mango: `mango --headless --frames N [--dump out.png] [--renderer sw|gpu] <disc>`. Prints the
//! fields run per second and the CPU's speed (the speed table in PROGRESS is always taken under
//! `--profile dist`). The window arrives at M4.

use anyhow::{Result, bail};
use clap::{Parser, ValueEnum};
use mango_test::{boot, frame, frame_hash, write_png};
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
}

fn main() -> Result<()> {
    let args = Args::parse();
    if !args.headless {
        bail!("the window arrives at M4; use --headless");
    }
    if args.renderer == Renderer::Gpu && !mango_gpu::available() {
        eprintln!("no GPU renderer in this build: using the software renderer");
    }
    let mut gc = boot(&args.image)?;
    let start = Instant::now();
    let cycles0 = gc.cpu.cycles;
    for _ in 0..args.frames {
        if let Err(h) = gc.run_frame() {
            bail!("field {}: the CPU stopped: {h:x?}", gc.fields);
        }
    }
    let secs = start.elapsed().as_secs_f64();
    let f = frame(&gc);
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
