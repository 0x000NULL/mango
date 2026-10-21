//! mango-test: boot an image headless, run N fields, and check or dump what it shows.
//! Exit 0 = pass, 1 = a check failed, 2 = an error.

use anyhow::Result;
use clap::Parser;
use mango_core::tty;
use mango_test::{Press, boot, boot_tee_scaled, diff_image, frame, frame_hash, gpu_frame, psnr, run_field, write_png};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(about = "Mango's headless harness")]
struct Args {
    /// A disc (.iso/.gcm/.ciso, or inside a .zip) or a .dol.
    image: PathBuf,
    /// Fields to run.
    #[arg(long, default_value_t = 60)]
    frames: u32,
    /// Write the last field's picture here.
    #[arg(long)]
    png: Option<PathBuf>,
    /// Fail (exit 1) unless the last field's frame hash is this (16 hex digits).
    #[arg(long)]
    expect: Option<String>,
    /// Print our test programs' mailbox text at the end, and fail if it reports a failure.
    #[arg(long)]
    tty: bool,
    /// Print what the boot did (apploader, reads, report lines).
    #[arg(long)]
    boot: bool,
    /// Print the first N instructions executed after boot: pc and lr, and the opcode word only
    /// for our own programs (a title's code is never decoded; CLEAN-ROOM, 2026-10-21).
    #[arg(long, default_value_t = 0)]
    trace: u32,
    /// Hold buttons on port 1: FIELD:BUTTONS[:LEN], e.g. 300:A or 900:START:10 (repeatable).
    #[arg(long)]
    press: Vec<Press>,
    /// Run mango-gpu beside mango-sw and report the last field's PSNR against it (M3).
    #[arg(long)]
    psnr_against_sw: bool,
    /// With --psnr-against-sw: write mango-gpu's picture here.
    #[arg(long)]
    gpu_png: Option<PathBuf>,
    /// With --psnr-against-sw: write a difference heat map here.
    #[arg(long)]
    psnr_diff: Option<PathBuf>,
    /// With --psnr-against-sw: mango-gpu's render scale (1-4). Above 1 there is no PSNR (the
    /// gate is at 1x); --gpu-png gets the upscaled picture.
    #[arg(long, default_value_t = 1)]
    gpu_scale: u32,
    /// Write the sound of the fields run here, as a 48 kHz stereo 16-bit WAV, and print its
    /// xxh3 (the audio golden's hash).
    #[arg(long)]
    wav: Option<PathBuf>,
    /// Put a blank memory card in slot A (the title formats it; never written to disk).
    #[arg(long)]
    card: bool,
    /// Print each DSP task the machine boots or switches to (its microcode hash and size).
    #[arg(long)]
    dsp_tasks: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<bool> {
    let args = Args::parse();
    let mut gc = if args.psnr_against_sw { boot_tee_scaled(&args.image, args.gpu_scale)? } else { boot(&args.image)? };
    if args.boot {
        let b = &gc.boot;
        if gc.bus.di.disc.is_some() {
            println!("apploader {:?}, {} reads", b.apploader_date, b.reads.len());
            for (dst, len, off) in &b.reads {
                println!("  read {len:#x} bytes from disc {off:#x} to {dst:08x}");
            }
            for line in &b.log {
                println!("  apploader: {line}");
            }
        }
        println!("entry {:08x}", b.entry);
    }
    let own = args.trace > 0 && mango_test::own_program(&args.image);
    for _ in 0..args.trace {
        let pc = gc.cpu.pc;
        if own {
            println!("{pc:08x}  {:08x}", gc.bus.read32(pc & 0x01FF_FFFF));
        } else {
            println!("{pc:08x}  lr {:08x}", gc.cpu.lr);
        }
        if let Err(h) = gc.cpu.step(&mut gc.bus) {
            anyhow::bail!("the CPU stopped: {h:?}");
        }
    }
    if args.card {
        gc.bus.exi.insert_card(0, mango_core::card::CardImage::blank());
    }
    let mut ok = true;
    let mut sound = Vec::new();
    let mut tasks = gc.bus.dsp.task.started;
    gc.drain_audio(&mut Vec::new());
    for _ in 0..args.frames {
        if let Err(e) = run_field(&mut gc, &args.press) {
            eprintln!("{e}");
            ok = false;
            break;
        }
        gc.drain_audio(&mut sound);
        if args.dsp_tasks && gc.bus.dsp.task.started != tasks {
            tasks = gc.bus.dsp.task.started;
            let t = &gc.bus.dsp.task;
            println!("field {}: DSP task {tasks}: microcode {:016x?}, {:x} bytes from {:08x}", gc.fields, t.ucode_hash, t.iram_len, t.iram_mmem);
        }
    }
    if let Some(p) = &args.wav {
        mango_test::write_wav(&sound, p)?;
        println!("sound {} frames, pcm {:016x}", sound.len(), mango_test::pcm_hash(&sound));
    }
    let f = frame(&gc);
    let hash = format!("{:016x}", frame_hash(&f));
    println!("{} fields, {}x{}, frame {hash}", gc.fields, f.width, f.height);
    if let Some(p) = &args.png {
        write_png(&f, p)?;
    }
    if args.psnr_against_sw {
        let g = gpu_frame(&mut gc);
        if args.gpu_scale == 1 {
            println!("mango-gpu against mango-sw: {}", psnr(&f, &g)?);
        } else {
            println!("mango-gpu at {}x: {}x{} (no PSNR above 1x)", args.gpu_scale, g.width, g.height);
        }
        if let Some(p) = &args.gpu_png {
            write_png(&g, p)?;
        }
        if let (Some(p), 1) = (&args.psnr_diff, args.gpu_scale) {
            write_png(&diff_image(&f, &g), p)?;
        }
    }
    if args.tty {
        print!("{}", gc.tty());
        match tty::status(&gc.bus) {
            Some(tty::Status::Failed) => ok = false,
            None => {
                eprintln!("no mailbox: the program never started it");
                ok = false;
            }
            _ => {}
        }
    }
    if let Some(want) = &args.expect {
        if !want.eq_ignore_ascii_case(&hash) {
            eprintln!("frame {hash}, expected {want}");
            ok = false;
        }
    }
    Ok(ok)
}
