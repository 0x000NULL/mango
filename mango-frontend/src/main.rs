//! Mango: Fruit Basket No. 6, a GameCube emulator. The desktop player for mango-core: minifb
//! window, cpal audio, gilrs gamepads, the wgpu renderer (mango-gpu, with mango-sw where no
//! adapter opens), and the GUI of the Fruit Basket emulators (library, the game window with its
//! pause panel, save states, settings) on the shared `fruit-basket` crates, ported from
//! Starfruit's.
//!
//! Layout: `app` (screens and the game session), `runner` (the frame queue: emulation on its own
//! thread up to 2 fields ahead of the display), `ui` (basket-ui: window-resolution rendering),
//! `window` (minifb, input snapshot, full screen), `input` (the four controllers: buttons, sticks,
//! analog triggers, which ports are plugged in, rumble), `glue` (mango-core behind the generic
//! traits: the renderer, the 4:3 picture, the memory card, compressed save states), `pixels`
//! (BGR555 and the brand marks), `debug_ui` (hotkeys, register dump, screenshots, title bar),
//! `config` (CLI + constants).
//!
//! `--headless --frames N [--dump out.png] [--renderer sw|gpu] [--scale 1-4] [--press F:B[:L]]
//! <disc>` runs without a window and prints the speed and the frame hash. On the GPU each field
//! asks for the newest picture back (a field late, never waiting), as the window does; without a
//! hardware adapter, or once the device is lost, mango-sw draws. `--bench N <disc>` measures the
//! core's speed in one line: `bench <title> fields=N fps=F speed=Sx worst=Wms worst60=Wms p50=Wms
//! p90=Wms p99=Wms p999=Wms misses_q1=M misses_q2=M misses_q3=M slack_q2=Sms hash=H` (worst60 and
//! the percentiles over fields 61..N; the picture is taken every field, as when playing). The
//! misses are Starfruit's frame-queue gate, simulated from the measured field costs (`queue`): a
//! 59.94 Hz presenter with Q fields of lead. The PROGRESS speed table is always taken under
//! `--profile dist`. Exit status: 0 ok, 2 error.
//!
//! Default keys (controller 1): X=A Z=B C=X S=Y A=Z Q=L W=R Enter=START, the arrows push the
//! control stick (Left Shift: half way), I/K/J/L the C-stick. Esc pause; F5 save state; F7 load
//! state; Tab fast forward; F11 full screen; F2 save states; F4 reset; F6 write the memory card
//! now; N field step (paused); F10 dump registers; F12 screenshot. Gamepad by position: South=A
//! West=B East=X North=Y, the triggers L and R (analog), the right bumper Z, the left stick the
//! control stick and the right stick the C-stick, D-pad, Start. Keys and pad buttons are
//! rebindable in Settings.
//!
//! Four players: the keyboard and the first gamepad are player 1, the second to fourth gamepads
//! players 2-4 (`gamepad_ports` in the settings file pins pads to players by gilrs UUID); a
//! controller is plugged into a port while a pad is assigned to it, between fields; port 1
//! always has one.
//!
//! Memory card A is `<data dir>/mango/cards/<region>-A.raw` (`%APPDATA%\mango\cards` on Windows).
//! Nothing is written beside the discs but the save states the launcher contract names there
//! (`<stem>.sN.state`/`.png`). Loading a state never takes the card back in time.

mod affinity;
mod app;
mod brand;
mod config;
mod debug_ui;
mod glue;
mod input;
mod overlay;
mod pixels;
mod render_tests;
mod runner;
mod screens;
mod settings;
mod window;

// the generic half of the frontend (fruit-basket), under the module names Crabapple uses
use basket_app::{audio, icon, library, pacing, prefs, saves, slots};
use basket_ui as ui;

use anyhow::{Result, anyhow};
use clap::{CommandFactory, FromArgMatches};
use config::{Cli, RendererArg};
use mango_test::{Frame, Press, frame_hash, write_png};
use std::process::ExitCode;
use std::time::Instant;

/// macOS: ask the scheduler for the performance cores. The emulation runs on this thread (and
/// the frame queue's), and at the default QoS it can be parked on an efficiency core or preempted
/// for tens of milliseconds.
#[cfg(target_os = "macos")]
fn performance_cores() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    // SAFETY: plain FFI call on the current thread with constant arguments.
    let r = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    if r != 0 {
        eprintln!("warning: could not raise the thread's QoS ({r})");
    }
}

fn main() -> ExitCode {
    // Before any thread exists: every thread started later inherits it.
    let cpus = affinity::describe(affinity::pin());
    eprintln!("mango: {cpus}");
    #[cfg(target_os = "macos")]
    performance_cores();
    // `--version` shows the CPU choice too (a bug report's first line).
    let version: &'static str = Box::leak(format!("{} ({cpus})", env!("CARGO_PKG_VERSION")).into_boxed_str());
    let cli = match Cli::from_arg_matches(&Cli::command().version(version).get_matches()) {
        Ok(c) => c,
        Err(e) => e.exit(),
    };
    let r = if cli.bench.is_some() {
        bench(&cli)
    } else if cli.headless {
        headless(&cli)
    } else {
        run(&cli)
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mango: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// A console for `--headless` and `--bench`: the image booted, drawing with `--renderer` (mango-sw
/// by default, the reference) at `--scale`.
fn headless_console(cli: &Cli) -> Result<glue::Console> {
    let rom = cli.rom.as_ref().ok_or_else(|| anyhow!("--headless and --bench need a disc image"))?;
    let renderer = cli.renderer.unwrap_or(RendererArg::Sw).kind();
    glue::Console::open_with(rom, glue::Hardware { renderer, scale: cli.scale.unwrap_or(1) })
}

/// Port 1 from the scripted presses at `field`: the buttons and the control stick.
fn pressed(presses: &[Press], field: u64) -> input::PadIn {
    let (buttons, stick) = mango_test::held(presses, field);
    input::PadIn { buttons, stick, ..input::PadIn::default() }
}

/// The console's picture as mango-test's frame (RGBA at its own size).
fn frame_of(c: &glue::Console) -> Frame {
    let (f, w, h) = c.frame();
    Frame { width: w as u32, height: h as u32, rgba: f.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 0xFF]).collect() }
}

/// `--headless`: run the disc for `--frames` fields with the presses, print the speed and the
/// frame hash, optionally dump the picture.
fn headless(cli: &Cli) -> Result<()> {
    let mut c = headless_console(cli)?;
    let start = Instant::now();
    let cycles0 = c.gc.cpu.cycles;
    for _ in 0..cli.frames {
        c.set_input(pressed(&cli.press, c.frame_count()));
        c.run_frame();
        if let Some(why) = c.halted() {
            return Err(anyhow!("{why}"));
        }
    }
    let secs = start.elapsed().as_secs_f64();
    let f = frame_of(&c);
    println!(
        "{} fields in {:.2} s: {:.1} fields/s, {:.1} MIPS; frame {}x{} {:016x}",
        cli.frames,
        secs,
        cli.frames as f64 / secs,
        (c.gc.cpu.cycles - cycles0) as f64 / secs / 1e6,
        f.width,
        f.height,
        frame_hash(&f)
    );
    if let Some(p) = &cli.dump {
        write_png(&f, p)?;
    }
    Ok(())
}

/// `--bench N`: N fields unpaced, the picture taken every field, then one line: title, fields,
/// fields per second, speed against NTSC (60), the worst field time (overall and after field
/// 60), the 50th, 90th, 99th and 99.9th percentile field times after field 60, the frame-queue
/// misses at Q = 1, 2, 3 and the smallest margin at Q = 2, the frame hash.
fn bench(cli: &Cli) -> Result<()> {
    let rom = cli.rom.as_ref().ok_or_else(|| anyhow!("--bench needs a disc image"))?;
    let fields = cli.bench.unwrap_or(600);
    let mut c = headless_console(cli)?;
    let (mut worst, mut worst60) = (0f64, 0f64);
    let mut steady = Vec::with_capacity(fields as usize);
    let t0 = Instant::now();
    let mut last = t0;
    // What each field cost, in seconds (the frame-queue simulation).
    let mut costs = Vec::with_capacity(fields as usize);
    for f in 1..=fields {
        c.set_input(pressed(&cli.press, c.frame_count()));
        c.run_frame();
        if let Some(why) = c.halted() {
            return Err(anyhow!("{why}"));
        }
        let now = Instant::now();
        let dt = (now - last).as_secs_f64();
        costs.push(dt);
        worst = worst.max(dt);
        if f > 60 {
            worst60 = worst60.max(dt);
            steady.push(dt);
        }
        last = now;
    }
    let dt = t0.elapsed().as_secs_f64();
    steady.sort_by(f64::total_cmp);
    let pct = |p: f64| -> f64 {
        if steady.is_empty() {
            return 0.0;
        }
        let i = ((steady.len() as f64 * p).ceil() as usize).clamp(1, steady.len()) - 1;
        steady[i] * 1000.0
    };
    let misses = |q: usize| queue(&costs, q).0;
    let slack_q2 = queue(&costs, 2).1;
    let title = rom.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    println!(
        "bench {title:?} fields={fields} fps={:.1} speed={:.2}x worst={:.2}ms worst60={:.2}ms p50={:.2}ms p90={:.2}ms p99={:.2}ms p999={:.2}ms misses_q1={} misses_q2={} misses_q3={} slack_q2={:.2}ms hash={:016x}",
        fields as f64 / dt,
        fields as f64 / dt / 60.0,
        worst * 1000.0,
        worst60 * 1000.0,
        pct(0.5),
        pct(0.9),
        pct(0.99),
        pct(0.999),
        misses(1),
        misses(2),
        misses(3),
        slack_q2 * 1000.0,
        frame_hash(&frame_of(&c))
    );
    Ok(())
}

/// The presenter's period: 59.94 Hz.
const PERIOD: f64 = 1001.0 / 60_000.0;

/// The frame-queue gate (Starfruit's, 2026-10-13), from what each field cost to emulate
/// (seconds): a presenter shows field i (from 0) at P_i = (i + q) x PERIOD, and emulation may
/// start field i only once field i - q has been shown, so it never banks more than q fields:
/// start_i = max(finish_(i-1), i x PERIOD), finish_i = start_i + cost_i, the first field starting
/// at 0. Returns the misses (finish_i > P_i) and the smallest slack P_i - finish_i. `runner` is
/// this rule running for real.
fn queue(costs: &[f64], q: usize) -> (usize, f64) {
    let (mut finish, mut misses, mut slack) = (0f64, 0, f64::INFINITY);
    for (i, &c) in costs.iter().enumerate() {
        finish = finish.max(i as f64 * PERIOD) + c;
        let due = (i + q) as f64 * PERIOD;
        misses += (finish > due) as usize;
        slack = slack.min(due - finish);
    }
    (misses, slack)
}

/// The windowed player.
fn run(cli: &Cli) -> Result<()> {
    let mut app = app::App::new(cli)?;
    let (w, h) = app.initial_window_size();
    let title = match &app.session {
        Some(s) => s.title(),
        None => config::APP_NAME.to_string(),
    };
    if app.session.is_none() {
        println!("library: {} folder(s)", app.library.folders().len());
    }
    let mut video = if cli.fullscreen { window::Video::new_fullscreen(&title, w, h)? } else { window::Video::new(&title, w, h)? };
    video.set_brand_icon(app::App::cache_dir().as_deref());
    let (vw, vh) = video.size();
    println!("window: {vw}x{vh}{}", if cli.fullscreen { " (fullscreen)" } else { "" });
    let mut pads = basket_app::pads::Gamepads::new(app.settings.ports());
    let mut watch = crate::input::PadWatch::new(app.settings.ports());

    while video.is_open() && !app.quit {
        let polls = pads.poll_ports(&[&app.padmap; crate::input::PORTS]);
        for port in 0..crate::input::PORTS {
            app.pad_axes[port] = pads.axes(port);
            app.pad_masks[port] = polls.get(port).map(|p| p.mask).unwrap_or(0);
        }
        app.pad_watch = watch.poll();
        let input = video.gather_input(&app.keymap, &polls, Instant::now());
        app.update(&input, &video)?;
        if app.quit {
            break;
        }
        if app.fullscreen_request {
            app.fullscreen_request = false;
            let on = !video.is_fullscreen();
            if let Err(e) = video.set_fullscreen(on) {
                eprintln!("full screen: {e:#}");
            }
        }
        if app.settings_dirty {
            app.apply_settings();
            pads.set_ports(app.settings.ports());
            watch.set_ports(app.settings.ports());
        }
        app.render(&mut video)?;
        // the motors: every pass, so a pause or a closed game stops them
        for (port, strong, weak) in crate::input::rumble_calls(app.rumble()) {
            pads.set_rumble_dual(port, strong, weak);
        }
        app.pace();
    }
    for port in 0..crate::input::PORTS {
        pads.set_rumble_dual(port, 0.0, 0.0);
    }
    let size = video.windowed_size();
    app.shutdown(size);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_banks_at_most_q_fields() {
        // A long run of light fields cannot pay for a 50 ms field at Q = 2: at most 2 x 16.68 ms
        // can be banked, and the heavy field needs more than that beyond its own period.
        let mut costs = vec![0.001; 1000];
        costs.push(0.050);
        assert_eq!(queue(&costs, 2).0, 1);
        assert_eq!(queue(&costs, 3).0, 0);
        // Steady fields within the period never miss, and the slack is q periods less the cost.
        let (m, s) = queue(&[0.010; 100], 2);
        assert_eq!(m, 0);
        assert!((s - (2.0 * PERIOD - 0.010)).abs() < 1e-9);
        // A field over the period with no lead misses.
        assert_eq!(queue(&[0.010, 0.020, 0.010], 1).0, 1);
    }

    #[test]
    fn presses_hold_their_fields() {
        let p: Vec<Press> = ["10:A:3", "11:START"].iter().map(|s| s.parse().unwrap()).collect();
        assert_eq!(pressed(&p, 9).buttons, 0);
        assert_eq!(pressed(&p, 11).buttons, input::A | input::START);
        assert_eq!(pressed(&p, 13).buttons, input::START);
        assert_eq!(pressed(&p, 17).buttons, 0);
        let s: Vec<Press> = ["5:SLEFT+A:2", "6:SUP"].iter().map(|s| s.parse().unwrap()).collect();
        assert_eq!(pressed(&s, 5).stick, (-mango_test::STICK, 0));
        assert_eq!(pressed(&s, 6).stick, (-mango_test::STICK, mango_test::STICK));
        assert_eq!(pressed(&s, 7).stick, (0, mango_test::STICK));
        assert_eq!(pressed(&s, 6).buttons, input::A);
    }
}
