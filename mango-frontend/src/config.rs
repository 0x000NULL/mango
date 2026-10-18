//! Command line and fixed tuning constants.

use clap::{Parser, ValueEnum};
use std::path::PathBuf;
use std::time::Duration;

/// The product name: window title, settings header, docs.
pub const APP_NAME: &str = "Mango";

/// The frontend's picture for slots, thumbnails and the library: the GameCube frame filled into a
/// fixed 4:3 256x192, whatever the VI's resolution (`glue::Console::picture`). The game window
/// shows the frame itself, stretched to 4:3 (`screens::game`).
pub const SCREEN_W: usize = crate::glue::PIC_W;
pub const SCREEN_H: usize = crate::glue::PIC_H;
pub const SCREEN: crate::ui::Screen = crate::ui::Screen { w: SCREEN_W as u32, h: SCREEN_H as u32 };

/// The display's field rate: NTSC's 60000/1001 Hz (about 59.94), PAL's 50 Hz.
/// `Gamecube::run_frame` runs one VI field, so this is also the emulated frame rate.
pub fn fps(pal: bool) -> f64 {
    if pal { 50.0 } else { 60_000.0 / 1001.0 }
}

/// One field of wall time.
pub fn frame_period(pal: bool) -> Duration {
    Duration::from_secs_f64(1.0 / fps(pal))
}

/// The audio rate the output runs at: the AI's 48 kHz (silence until the DSP, M5).
pub const AUDIO_RATE: u32 = 48_000;

/// Audio ring buffer capacity (0.25 s); audio-clocked pacing keeps it near 0.05 s.
pub const AUDIO_BUFFERING: crate::audio::Buffering = crate::audio::Buffering { ring_secs: 0.25, target_secs: 0.05 };
/// Maximum relative speed adjustment applied by audio-clocked pacing (+-2%).
pub const AUDIO_PACE_MAX_ADJUST: f64 = 0.02;

/// Title bar refresh interval.
pub const TITLE_REFRESH: Duration = Duration::from_millis(500);
/// Minimum interval between window presents while fast-forwarding.
pub const FAST_FORWARD_PRESENT: Duration = Duration::from_millis(16);

/// `--renderer`: what draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum RendererArg {
    /// mango-gpu (wgpu); mango-sw where no hardware adapter opens.
    Gpu,
    /// mango-sw, the CPU reference renderer, at 1x.
    Sw,
}

impl RendererArg {
    pub fn kind(self) -> crate::glue::RendererKind {
        match self {
            RendererArg::Gpu => crate::glue::RendererKind::Gpu,
            RendererArg::Sw => crate::glue::RendererKind::Software,
        }
    }
}

#[derive(Parser, Debug, Clone)]
#[command(name = "mango", about = "Mango, a GameCube emulator (Fruit Basket No. 6)", version)]
pub struct Cli {
    /// A disc (.iso, .gcm, .ciso, or one inside a .zip), or a .dol. Without it the library opens.
    #[arg(value_name = "DISC")]
    pub rom: Option<PathBuf>,
    /// The renderer for this run (default: Settings › Screen, the GPU).
    #[arg(long, value_enum)]
    pub renderer: Option<RendererArg>,
    /// The GPU renderer's internal resolution for this run, 1x to 4x (headless: the dump is that
    /// many times the size).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=4))]
    pub scale: Option<u32>,
    /// Fixed picture scale (240 lines * N, 4:3) and a window that fits it exactly; default: the
    /// 1280x800 design size with the largest whole-number picture that fits.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10))]
    pub window_scale: Option<u32>,
    /// Start the game from save-state slot N (1-8); an empty or unreadable slot boots normally.
    #[arg(long, value_name = "N", requires = "rom", value_parser = clap::value_parser!(u8).range(1..=8))]
    pub slot: Option<u8>,
    /// Start the game from power-on, without the resume point. The resume point is kept;
    /// quitting this run replaces it as usual.
    #[arg(long, requires = "rom")]
    pub no_resume: bool,
    /// Borderless window covering the display, for this run only (nothing is saved).
    #[arg(long, conflicts_with = "window_scale")]
    pub fullscreen: bool,
    /// The pause menu's Quit exits the program (code 0) instead of returning to the library.
    #[arg(long)]
    pub exit_on_quit: bool,
    /// Extra library folder (repeatable). The folder of a disc given on the command line is
    /// always included.
    #[arg(long, value_name = "DIR")]
    pub library: Vec<PathBuf>,
    /// Do not open an audio device; pacing uses the wall clock only.
    #[arg(long)]
    pub no_audio: bool,
    /// Open the audio device but output silence.
    #[arg(long)]
    pub mute: bool,
    /// Run N fields as fast as possible, print the speed, the field-time percentiles, the
    /// frame-queue misses and the frame hash, then exit.
    #[arg(long, value_name = "N")]
    pub bench: Option<u32>,
    /// Disable frame pacing: run as fast as the host allows.
    #[arg(long)]
    pub fullspeed: bool,
    /// Quit after N emulated fields (automated smoke tests).
    #[arg(long, hide = true, value_name = "N")]
    pub exit_after: Option<u64>,
    /// Run without a window: `--frames` fields, then print the speed and the frame hash
    /// (mango-test's).
    #[arg(long)]
    pub headless: bool,
    /// Fields to run headless.
    #[arg(long, default_value_t = 60)]
    pub frames: u32,
    /// Headless: write the picture of the last field as a PNG at its own size.
    #[arg(long, value_name = "PNG")]
    pub dump: Option<PathBuf>,
    /// Headless / bench: a scripted press on port 1, `FIELD:BUTTONS[:LEN]` (`mango_test::Press`;
    /// repeatable).
    #[arg(long, value_name = "PRESS")]
    pub press: Vec<mango_test::Press>,
}

impl Cli {
    /// The command-line game picks up where the last session quit: not when it starts from a
    /// slot, nor with `--no-resume`.
    pub fn offers_resume(&self) -> bool {
        self.slot.is_none() && !self.no_resume
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_is_the_field_rate() {
        assert!((fps(false) - 59.94).abs() < 1e-3, "{}", fps(false));
        assert_eq!(fps(true), 50.0);
        for pal in [false, true] {
            assert!((frame_period(pal).as_secs_f64() - 1.0 / fps(pal)).abs() < 1e-9);
        }
        assert_eq!(SCREEN, crate::ui::Screen { w: 256, h: 192 });
    }

    #[test]
    fn slot_flag_needs_a_disc_and_a_slot_in_range() {
        let cli = Cli::try_parse_from(["mango", "--slot", "3", "game.iso"]).unwrap();
        assert_eq!(cli.slot, Some(3));
        assert_eq!(Cli::try_parse_from(["mango", "game.iso"]).unwrap().slot, None);
        // Slot 9 is the resume point: the launcher can never ask for it.
        for bad in ["0", "9", "x"] {
            assert!(Cli::try_parse_from(["mango", "--slot", bad, "game.iso"]).is_err(), "--slot {bad}");
        }
        assert!(Cli::try_parse_from(["mango", "--slot", "2"]).is_err());
    }

    #[test]
    fn no_resume_needs_a_disc_and_turns_the_resume_offer_off() {
        assert!(Cli::try_parse_from(["mango", "game.iso"]).unwrap().offers_resume());
        let cli = Cli::try_parse_from(["mango", "game.iso", "--no-resume"]).unwrap();
        assert!(cli.no_resume && !cli.offers_resume());
        assert!(!Cli::try_parse_from(["mango", "--slot", "2", "game.iso"]).unwrap().offers_resume());
        let cli = Cli::try_parse_from(["mango", "game.iso", "--no-resume", "--fullscreen", "--exit-on-quit"]).unwrap();
        assert!(cli.fullscreen && cli.exit_on_quit && !cli.offers_resume());
        assert!(Cli::try_parse_from(["mango", "--no-resume"]).is_err());
    }

    #[test]
    fn couch_flags_parse() {
        let cli = Cli::try_parse_from(["mango", "game.iso", "--fullscreen", "--exit-on-quit", "--slot", "1"]).unwrap();
        assert!(cli.fullscreen && cli.exit_on_quit);
        assert!(Cli::try_parse_from(["mango", "game.iso", "--fullscreen", "--window-scale", "3"]).is_err());
        // --scale is the GPU's, so it goes with --fullscreen
        assert!(Cli::try_parse_from(["mango", "game.iso", "--fullscreen", "--scale", "3"]).is_ok());
    }

    #[test]
    fn headless_command_line_parses() {
        let c = Cli::parse_from([
            "mango",
            "--headless",
            "--frames",
            "60",
            "--dump",
            "out.png",
            "--renderer",
            "gpu",
            "--scale",
            "2",
            "game.iso",
        ]);
        assert!(c.headless);
        assert_eq!((c.frames, c.renderer, c.scale), (60, Some(RendererArg::Gpu), Some(2)));
        assert_eq!(c.dump, Some(PathBuf::from("out.png")));
        assert_eq!(c.rom, Some(PathBuf::from("game.iso")));
        let c = Cli::parse_from(["mango", "--bench", "1200", "--press", "300:START", "--press", "400:A+B:10", "game.iso"]);
        assert_eq!((c.bench, c.headless, c.press.len()), (Some(1200), false, 2));
        assert_eq!((c.press[1].at, c.press[1].len), (400, 10));
        for bad in [&["mango", "--scale", "5", "g.iso"][..], &["mango", "--renderer", "metal", "g.iso"]] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }
    }
}
