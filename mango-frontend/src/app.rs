//! Application state machine: which screen is up, the running game session, and the per-frame
//! update/render split that `main.rs` drives.
//!
//! Screens: Library (01), the game window with its pause panel (`screens::game`), Save states
//! (03), Settings (04). Only the game window, playing, advances the emulator.
//!
//! Each pass of the main loop is one refresh: the session presents one field (`Session::step`:
//! the oldest one the frame queue finished, `runner`), then `pace` sleeps to the next refresh.
//!
//! Files: save states and the resume point beside the disc (`<stem>.sN.state`, the launcher
//! contract's names); memory card A in `<data dir>/mango/cards/<region>-A.raw` (`glue::card_path`),
//! written a moment after the game's last write to it, on reset and on quit; screenshots in
//! `<pictures>/Mango`; the library index, captures and covers in `<cache>/mango`.

use crate::audio::AudioOut;
use crate::config::{self, AUDIO_PACE_MAX_ADJUST, Cli, FAST_FORWARD_PRESENT, TITLE_REFRESH};
use crate::debug_ui::{self, Hotkey, HotkeyMap, TitleInfo};
use crate::glue::{Console, Hardware, MANGO_SLOTS, Machine};
use crate::input::{Controllers, PORTS, PadReport};
use crate::library::Library;
use crate::pacing::{FpsCounter, Pacer, paced_period};
use crate::runner::{DEPTH, Field, Runner};
use crate::screens::game::{GameScreen, Mode, Outcome, View};
use crate::screens::library::{LibraryOutcome, LibraryScreen};
use crate::screens::settings::{SettingsCtx, SettingsOutcome, SettingsScreen};
use crate::screens::states::{StatesCtx, StatesOutcome, StatesScreen};
use crate::settings::{AudioMode, PictureSize, ResumeMode, Settings};
use crate::slots::{self, SlotSet};
use crate::ui::fmt::frames_to_secs;
use crate::ui::input::{KeyMap, PadMap, UiInput};
use crate::ui::{self, Canvas, Fonts};
use crate::window::Video;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    Library,
    Game,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Library,
    Game,
    SaveStates { back: Back },
    Settings { back: Back },
}

pub const TOAST_TIME: Duration = Duration::from_millis(1500);

/// A slot error or `broken` reason that means "written by another state version": basket-app
/// words it "state format N, this build reads M", the core "a state from version N".
fn old_version(why: &str) -> bool {
    why.contains("state format") || why.contains("save state version") || why.contains("a state from version")
}

/// The title a disc file gives the game: the library's display name of its file name, else the
/// file stem.
pub fn game_title(rom: &Path) -> String {
    let file = rom.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match crate::library::names::from_file_name(&file) {
        Some(n) => n.title,
        None => rom.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "GameCube".into()),
    }
}

/// The console's SRAM file and what it holds.
pub struct SramFile {
    pub path: PathBuf,
    last: [u8; mango_core::exi::SRAM_SIZE],
    pub writes: u64,
}

/// Memory card A's file and when it is owed a write.
pub struct CardFile {
    pub path: PathBuf,
    /// The session field of the game's last write to the card not yet in the file.
    pending: Option<u64>,
    pub writes: u64,
}

/// A loaded game and everything that runs it.
pub struct Session {
    /// The console and its frame queue.
    pub runner: Runner,
    pub rom: PathBuf,
    pub game: String,
    pub pal: bool,
    /// Memory card A's file.
    pub card: CardFile,
    /// The console's SRAM file.
    pub sram: SramFile,
    pub slots: SlotSet,
    pub audio: Option<AudioOut>,
    pub pacer: Pacer,
    pub fps: FpsCounter,
    pub paused: bool,
    /// Fast-forward is switched on (Tab); it runs only while not paused.
    pub ff_on: bool,
    pub fast: bool,
    was_fast: bool,
    /// Fields shown in this session (also the card's write clock).
    pub frames: u64,
    /// The field on screen.
    pub field: Field,
    last_present: Instant,
    last_title: Instant,
    pub started: Instant,
    pub toast: Option<(String, Instant)>,
    /// Wall time between the last two fields shown.
    pub paced_ms: f64,
    last_step: Option<Instant>,
    /// Fields after the game's last card write before the card file is written (Settings ›
    /// Saves).
    pub autosave_frames: u64,
    /// The resume question is up, over this picture (0RGB, the 4:3 picture where the last
    /// session quit).
    pub resume_prompt: Option<Vec<u32>>,
    /// When the card file was last written (the file's time at start).
    pub save_written: Option<SystemTime>,
    /// The renderer asked for, and the note the game window shows when the GPU is not drawing.
    pub hardware: Hardware,
    pub renderer_note: Option<String>,
    /// The CPU stopped and the toast said so.
    halt_shown: bool,
}

/// Where a session's memory card lives.
pub enum SaveAt {
    /// The desktop's cards folder: `<region>-A.raw` (`glue::card_path`).
    Folder(PathBuf),
    /// This exact file (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    File(PathBuf),
}

impl Session {
    /// Boot `rom` with memory card A from `card` (a blank card until the first write), with a
    /// frame queue of `depth` fields (0 or `runner::DEPTH`), under mango-sw.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(rom: &Path, card: PathBuf, audio_mode: AudioMode, device: Option<&str>, volume: u8, depth: usize) -> Result<Self> {
        let hw = Hardware { renderer: crate::glue::RendererKind::Software, scale: 1 };
        Self::with_hardware(rom, SaveAt::File(card), audio_mode, device, volume, depth, hw)
    }

    /// [`Session::new`] drawing with `hw`, the card at `card`.
    pub fn with_hardware(
        rom: &Path,
        card: SaveAt,
        audio_mode: AudioMode,
        device: Option<&str>,
        volume: u8,
        depth: usize,
        hw: Hardware,
    ) -> Result<Self> {
        let mut console = Console::open_with(rom, hw)?;
        let card = match card {
            SaveAt::File(p) => p,
            SaveAt::Folder(dir) => crate::glue::card_path(&dir, console.region()),
        };
        let game = match game_title(rom) {
            t if t.is_empty() => console.header_name(),
            t => t,
        };
        println!("disc: {game} [{}]", console.code());
        if let Some(dir) = card.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            eprintln!("warning: {}: {e}", dir.display());
        }
        console.insert_card(crate::glue::read_card(&card));
        let sram_path = crate::glue::sram_path(&card);
        if let Some(sram) = crate::glue::read_sram(&sram_path) {
            console.set_sram(sram);
        }
        let sram = SramFile { path: sram_path, last: console.sram(), writes: 0 };
        if card.is_file() {
            println!("memory card A: {}", card.display());
        }
        let save_written = std::fs::metadata(&card).and_then(|m| m.modified()).ok();
        let slots = crate::glue::scan_slots(rom);
        let audio = if audio_mode == AudioMode::Off {
            None
        } else {
            match AudioOut::open_on(config::AUDIO_RATE as f64, audio_mode == AudioMode::Muted, device, config::AUDIO_BUFFERING) {
                Ok(a) => {
                    a.set_gain(crate::audio::volume_gain(volume));
                    Some(a)
                }
                Err(e) => {
                    eprintln!("warning: audio unavailable ({e:#}); running without sound");
                    None
                }
            }
        };
        let pal = console.pal();
        let field = shown_field(&console);
        let renderer_note = console.renderer_note().map(str::to_string);
        let now = Instant::now();
        let mut s = Session {
            runner: Runner::new(console, depth),
            rom: rom.to_path_buf(),
            game,
            pal,
            card: CardFile { path: card, pending: None, writes: 0 },
            sram,
            slots,
            audio,
            pacer: Pacer::new(),
            fps: FpsCounter::new(),
            paused: false,
            ff_on: false,
            fast: false,
            was_fast: false,
            frames: 0,
            field,
            last_present: now,
            last_title: now,
            started: now,
            toast: None,
            paced_ms: 0.0,
            last_step: None,
            autosave_frames: 60,
            resume_prompt: None,
            save_written,
            hardware: hw,
            renderer_note: None,
            halt_shown: false,
        };
        if let Some(note) = renderer_note {
            s.show_toast(note.clone());
            s.renderer_note = Some(note);
        }
        Ok(s)
    }

    /// Show the next field: the oldest one the queue finished (a frame step while paused), with
    /// its sound. False when none was ready (the last one stays up).
    pub fn step(&mut self) -> bool {
        let field = if self.paused {
            self.runner.step_field()
        } else {
            // fast forward waits for the next field instead of spinning
            let wait = if self.fast { config::frame_period(self.pal) } else { Duration::ZERO };
            match self.runner.next_field(wait) {
                Some(f) => f,
                None => return false,
            }
        };
        let t0 = Instant::now();
        if let Some(last) = self.last_step {
            self.paced_ms = t0.duration_since(last).as_secs_f64() * 1000.0;
        }
        self.last_step = Some(t0);
        self.present(field);
        true
    }

    fn present(&mut self, field: Field) {
        self.frames += 1;
        if let Some(a) = &mut self.audio
            && !self.fast
        {
            a.push(&field.audio);
        }
        self.take_writes(&field);
        if let Some(why) = &field.halted
            && !self.halt_shown
        {
            self.halt_shown = true;
            self.show_toast(format!("Stopped: {why}"));
        }
        if self.card.pending.is_some_and(|f| self.frames.saturating_sub(f) >= self.autosave_frames.max(1)) {
            self.flush_save();
        }
        self.field = field;
        self.fps.tick();
    }

    /// A field's card write starts (or restarts) the card file's wait.
    fn take_writes(&mut self, field: &Field) {
        if let Some(sram) = field.sram
            && sram != self.sram.last
        {
            self.write_sram(sram);
        }
        if field.card_written {
            self.card.pending = Some(self.frames);
        }
    }

    /// Write memory card A's file when the game changed the card since its last write.
    pub fn flush_save(&mut self) {
        self.card.pending = None;
        let Some(data) = self.runner.with(|c| c.take_card()) else { return };
        self.write_card(&data);
    }

    /// Write the SRAM file the field it changes: the last file becomes the backup first, then
    /// the new one replaces it atomically.
    fn write_sram(&mut self, sram: [u8; mango_core::exi::SRAM_SIZE]) {
        let path = &self.sram.path;
        if path.is_file()
            && let Err(e) = std::fs::copy(path, crate::glue::sram_backup(path))
        {
            eprintln!("SRAM backup failed: {e}");
        }
        match crate::saves::write_atomic(path, &sram) {
            Ok(()) => {
                self.sram.last = sram;
                self.sram.writes += 1;
            }
            Err(e) => eprintln!("SRAM save failed: {e:#}"),
        }
    }

    fn write_card(&mut self, data: &[u8]) {
        match crate::saves::write_atomic(&self.card.path, data) {
            Ok(()) => {
                self.card.writes += 1;
                self.save_written = Some(SystemTime::now());
                println!("memory card written: {}", self.card.path.display());
            }
            Err(e) => eprintln!("memory card save failed: {e:#}"),
        }
    }

    /// Write the card file now (F6), changed or not. Returns whether slot A holds a card.
    pub fn write_save_now(&mut self) -> Result<bool> {
        self.card.pending = None;
        let Some(data) = self.runner.with(|c| {
            c.take_card();
            c.card()
        }) else {
            return Ok(false);
        };
        crate::saves::write_atomic(&self.card.path, &data)?;
        self.card.writes += 1;
        self.save_written = Some(SystemTime::now());
        Ok(true)
    }

    /// Audio queue reset after a state load or a fast-forward edge.
    pub fn resync(&mut self) {
        if let Some(a) = &mut self.audio {
            a.flush();
        }
        self.pacer.reset();
        self.fps.reset();
    }

    /// Apply the fast-forward switch: it runs while switched on and not paused.
    pub fn update_fast(&mut self) {
        self.fast = self.ff_on && !self.paused;
        if self.fast != self.was_fast {
            self.resync();
            self.was_fast = self.fast;
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            if !paused {
                self.pacer.reset();
                self.fps.reset();
            }
        }
        self.runner.set_running(!paused);
        self.update_fast();
    }

    /// Draw with `hw` (Settings › Screen, the pause panel's renderer): the machine goes through a
    /// save state into the new renderer, between fields.
    pub fn set_hardware(&mut self, hw: Hardware) {
        if hw == self.hardware {
            return;
        }
        self.hardware = hw;
        let note = self.runner.with(|c| {
            c.set_hardware(hw);
            c.renderer_note().map(str::to_string)
        });
        self.renderer_note = note;
        self.machine_changed();
    }

    /// The frame queue on or off.
    pub fn set_queue(&mut self, on: bool) {
        self.runner.set_depth(if on { DEPTH } else { 0 });
        self.runner.set_running(!self.paused);
    }

    /// The four controllers (and which are plugged in) for the fields that start from now on.
    pub fn set_controllers(&mut self, c: Controllers) {
        self.runner.set_controllers(c);
    }

    /// The rumble motors as the field on screen left them; all off while paused.
    pub fn rumble(&self) -> [bool; PORTS] {
        if self.paused { [false; PORTS] } else { self.field.rumble }
    }

    /// The machine changed under the queue (a state, a reset, a renderer change): the fields
    /// queued from before are dropped and the picture is the machine's.
    fn machine_changed(&mut self) {
        // what the dropped fields wrote to the card is in the machine still, and owed to its file
        for f in self.runner.clear() {
            self.take_writes(&f);
        }
        self.field = self.runner.with(|c| shown_field(c));
        self.halt_shown = false;
        self.resync();
    }

    /// Power-cycle (the card stays, and is written first).
    pub fn reset(&mut self) {
        self.flush_save();
        if let Err(e) = self.runner.with(|c| c.reset()) {
            eprintln!("reset: {e:#}");
        }
        self.machine_changed();
    }

    pub fn show_toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        println!("{text}");
        self.toast = Some((text, Instant::now()));
    }

    /// The toast still showing at `now`.
    pub fn toast_at(&mut self, now: Instant) -> Option<&str> {
        if let Some((_, t)) = &self.toast
            && now.duration_since(*t) >= TOAST_TIME
        {
            self.toast = None;
        }
        self.toast.as_ref().map(|(s, _)| s.as_str())
    }

    /// Save the machine into `slot` (the machine as the queue has it: up to two fields past the
    /// picture on screen; the slot's thumbnail is its own frame).
    pub fn save_slot(&mut self, slot: u8) -> Result<()> {
        let rom = self.rom.clone();
        let meta = self.runner.with(|c| {
            let play = frames_to_secs(c.frame_count(), config::fps(c.pal()));
            let m = Machine::saving(c).map_err(|e| anyhow::anyhow!("couldn't save state: {e}"))?;
            Ok::<_, anyhow::Error>(MANGO_SLOTS.save(&m, &rom, slot, play)?)
        })?;
        self.slots.set(meta);
        Ok(())
    }

    /// `--slot N`: load `slot` into the freshly booted machine. A failed load leaves the boot
    /// untouched (the core swaps in the decoded state only on success), so play goes on from it.
    pub fn load_start_slot(&mut self, slot: u8) -> bool {
        match self.load_slot(slot) {
            Ok(()) => {
                println!("loaded slot {slot}");
                true
            }
            Err(e) => {
                eprintln!("error: slot {slot}: {e}; starting from a fresh boot");
                // Not blocking: the game boots fresh and says why in the status line.
                let why = match &e {
                    slots::SlotError::Missing => format!("Slot {slot} is empty"),
                    _ if old_version(&e.to_string()) => format!("Slot {slot} is from another version of Mango; started fresh"),
                    _ => format!("Couldn't load slot {slot}; started fresh"),
                };
                self.show_toast(why);
                false
            }
        }
    }

    pub fn load_slot(&mut self, slot: u8) -> Result<(), slots::SlotError> {
        let rom = self.rom.clone();
        let meta = self.runner.with(|c| MANGO_SLOTS.load(&mut Machine::new(c), &rom, slot))?;
        self.slots.set(meta);
        self.machine_changed();
        Ok(())
    }

    /// Keep the place on quitting (`RESUME_SLOT`, never one of the eight).
    pub fn save_resume(&mut self) -> Result<()> {
        let rom = self.rom.clone();
        self.runner.with(|c| {
            let play = frames_to_secs(c.frame_count(), config::fps(c.pal()));
            let m = Machine::saving(c).map_err(|e| anyhow::anyhow!("couldn't save state: {e}"))?;
            Ok::<_, anyhow::Error>(MANGO_SLOTS.save(&m, &rom, crate::glue::RESUME_SLOT, play)?)
        })?;
        Ok(())
    }

    /// The picture of a loadable resume state, if there is one (0RGB).
    pub fn resume_picture(&self) -> Option<Vec<u32>> {
        match MANGO_SLOTS.read_meta(&self.rom, crate::glue::RESUME_SLOT) {
            Ok(m) if m.broken.is_none() => Some(crate::pixels::bgr555_frame_0rgb(&m.frame_full)),
            Ok(m) => {
                let why = m.broken.unwrap_or_default();
                eprintln!("resume: {why}");
                None
            }
            Err(_) => None,
        }
    }

    /// Go back to where the last session quit.
    pub fn load_resume(&mut self) -> Result<(), slots::SlotError> {
        let rom = self.rom.clone();
        self.runner.with(|c| MANGO_SLOTS.load(&mut Machine::new(c), &rom, crate::glue::RESUME_SLOT))?;
        self.machine_changed();
        Ok(())
    }

    /// At the start of a game: resume straight away, or ask, when there is a place to resume.
    pub fn offer_resume(&mut self, mode: ResumeMode) {
        if mode == ResumeMode::Off {
            return;
        }
        let Some(picture) = self.resume_picture() else {
            // A resume point this build cannot load (another state format, or damaged): the
            // game starts fresh and says so, without asking or stopping.
            if let Ok(m) = MANGO_SLOTS.read_meta(&self.rom, crate::glue::RESUME_SLOT)
                && let Some(why) = m.broken
            {
                self.show_toast(if old_version(&why) {
                    "Couldn't resume: the save state is from another version of Mango"
                } else {
                    "Couldn't resume: the save state is damaged"
                });
            }
            return;
        };
        if mode == ResumeMode::Always {
            self.answer_resume(true);
        } else {
            self.set_paused(true);
            self.resume_prompt = Some(picture);
        }
    }

    /// The answer: resume (true) or start over; play starts either way.
    pub fn answer_resume(&mut self, resume: bool) {
        self.resume_prompt = None;
        if resume {
            match self.load_resume() {
                Ok(()) => self.show_toast("Resumed where you left off"),
                Err(e) => {
                    eprintln!("resume: {e}");
                    self.show_toast(if old_version(&e.to_string()) {
                        "Couldn't resume: the save state is from another version of Mango"
                    } else {
                        "Couldn't resume"
                    });
                }
            }
        }
        self.set_paused(false);
    }

    pub fn title(&self) -> String {
        debug_ui::format_title(&TitleInfo { game: &self.game, fps: self.fps.fps, paused: self.paused, fast_forward: self.fast })
    }
}

/// The console's current picture as a field (a new session, a state just loaded).
fn shown_field(c: &Console) -> Field {
    let (f, w, h) = c.frame();
    Field {
        frame: f.to_vec(),
        w,
        h,
        audio: Vec::new(),
        frames: c.frame_count(),
        card_written: false,
        rumble: c.rumble(),
        sram: Some(c.sram()),
        halted: c.halted().map(str::to_string),
    }
}

/// Run-time options: the command line plus what the settings file resolved to.
#[derive(Clone, Debug)]
pub struct RunOptions {
    pub fullspeed: bool,
    pub exit_after: Option<u64>,
    /// Fixed picture scale (`--window-scale N` or Settings › Picture size); None = largest that fits.
    pub scale: Option<u32>,
    /// `--window-scale N` was given: the window opens at exactly the picture's size (plus the chrome).
    pub exact_window: bool,
    /// `--fullscreen`: borderless at the display size for this run (the window size isn't saved).
    pub fullscreen: bool,
    /// `--exit-on-quit`: Quit to library ends the program instead of opening the library.
    pub exit_on_quit: bool,
}

pub struct App {
    pub screen: Screen,
    pub session: Option<Session>,
    pub keymap: KeyMap,
    pub padmap: PadMap,
    pub hotkeys: HotkeyMap,
    pub opts: RunOptions,
    pub canvas: Canvas,
    pub quit: bool,
    /// Per port, the gamepads' sticks after this pass's poll (`Gamepads::axes`) and their button
    /// mask (`PadPoll::mask`), and the ports that have a pad with their triggers
    /// (`input::PadWatch`), for the controllers.
    pub pad_axes: [[i16; 4]; PORTS],
    pub pad_masks: [u16; PORTS],
    pub pad_watch: PadReport,
    /// Current slot (1..=8): what in-game F5/F7 act on; the last slot used in any menu.
    pub slot_cursor: u8,
    pub library: Library,
    library_screen: LibraryScreen,
    pub game_screen: GameScreen,
    /// The window title names the game; in the library it is set once.
    title_is_library: bool,
    pub settings: Settings,
    settings_path: Option<PathBuf>,
    settings_screen: SettingsScreen,
    audio_devices: Vec<String>,
    /// Settings changed: re-apply to the video/audio/session on the next loop iteration.
    pub settings_dirty: bool,
    /// Fast-forward speed limit as a multiple of real time (None = as fast as the host allows).
    pub ff_limit: Option<u32>,
    /// The save-states screen while it is open, and (without a session) the game it shows.
    states: Option<StatesScreen>,
    states_rom: Option<(PathBuf, String, SlotSet)>,
    /// Frame step requested while paused (N).
    step: bool,
    pad_pause: crate::input::PadPause,
    /// Full screen on/off was asked for (F11, the head's button); `main` reopens the window.
    pub fullscreen_request: bool,
    /// The picture the window shows (the field, or the resume point's picture).
    pic: Vec<u32>,
    /// Where memory card files go (`<data dir>/mango/cards`).
    cards_dir: PathBuf,
    /// mango-gpu's pipeline cache folder.
    shader_cache: Option<PathBuf>,
}

/// The folder name under the user's config, data and cache dirs.
pub const APP_DIR: &str = "mango";

impl App {
    pub fn new(cli: &Cli) -> Result<Self> {
        let settings_path = Settings::default_path();
        let settings = settings_path.as_deref().map(Settings::load).unwrap_or_default();
        Self::with_settings(cli, settings, settings_path)
    }

    /// An app over `settings` (`settings_path` None: nothing is written, for tests).
    pub fn with_settings(cli: &Cli, mut settings: Settings, settings_path: Option<PathBuf>) -> Result<Self> {
        settings.apply_cli(cli);
        let scale = match (cli.window_scale, settings.picture) {
            (Some(n), _) => Some(n),
            (None, PictureSize::Fixed(n)) => Some(n),
            (None, PictureSize::Largest) => None,
        };
        let opts = RunOptions {
            fullspeed: cli.fullspeed,
            exit_after: cli.exit_after,
            scale,
            exact_window: cli.window_scale.is_some(),
            fullscreen: cli.fullscreen,
            exit_on_quit: cli.exit_on_quit,
        };
        let keymap = settings.to_keymap();
        let padmap = settings.to_padmap();
        let hotkeys = settings.to_hotkeys();
        let ff_limit = settings.ff_limit.factor();
        let folders = Self::library_folders(&settings, cli.rom.as_deref());
        let cache = if settings_path.is_some() { Self::cache_dir() } else { None };
        let library = Library::new(folders, cache, std::sync::Arc::new(crate::glue::GcPlatform::default()));
        // tests (no settings file) keep their cards in a folder of their own
        let cards_dir = match (&settings_path, Self::cards_dir()) {
            (Some(_), Some(d)) => d,
            _ => std::env::temp_dir().join(format!("mango-cards-{}", std::process::id())),
        };
        let mut app = App {
            screen: Screen::Library,
            session: None,
            keymap,
            padmap,
            hotkeys,
            opts,
            canvas: Canvas::new(ui::tokens::layout::DESIGN_W, ui::tokens::layout::DESIGN_H, Fonts::new()),
            quit: false,
            pad_axes: [[0; 4]; PORTS],
            pad_masks: [0; PORTS],
            pad_watch: PadReport::keyboard(),
            slot_cursor: 1,
            library,
            library_screen: LibraryScreen::new(),
            game_screen: GameScreen::new(),
            title_is_library: false,
            settings,
            settings_path,
            settings_screen: SettingsScreen::new(),
            audio_devices: AudioOut::list_devices(),
            settings_dirty: false,
            ff_limit,
            states: None,
            states_rom: None,
            step: false,
            pad_pause: crate::input::PadPause::default(),
            fullscreen_request: false,
            pic: Vec::new(),
            cards_dir,
            shader_cache: mango_gpu::cache_dir(),
        };
        app.library_screen.set_tab(app.settings.library_tab);
        if let Some(rom) = &cli.rom {
            app.start_game(rom, cli.offers_resume())?;
            app.library_screen.select(rom);
            if let Some(n) = cli.slot {
                app.slot_cursor = n;
                if let Some(s) = app.session.as_mut() {
                    s.load_start_slot(n);
                }
            }
        }
        Ok(app)
    }

    /// `<cache dir>/mango`: the library index, title captures, covers and the window icon.
    pub fn cache_dir() -> Option<PathBuf> {
        dirs::cache_dir().map(|d| d.join(APP_DIR))
    }

    /// `<data dir>/mango/cards`: the memory cards, one per region.
    pub fn cards_dir() -> Option<PathBuf> {
        dirs::data_dir().map(|d| d.join(APP_DIR).join("cards"))
    }

    /// `<pictures>/Mango` (else `<cache>/mango/screenshots`): F12's screenshots.
    pub fn screenshots_dir() -> PathBuf {
        dirs::picture_dir()
            .map(|d| d.join(config::APP_NAME))
            .or_else(|| Self::cache_dir().map(|d| d.join("screenshots")))
            .unwrap_or_else(|| PathBuf::from("screenshots"))
    }

    /// Settings folders, then the command-line disc's folder, else `./Games` when it exists.
    fn library_folders(settings: &Settings, rom: Option<&Path>) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = settings.library_folders.clone();
        if let Some(parent) = rom.and_then(|r| r.parent()) {
            let p = if parent.as_os_str().is_empty() { PathBuf::from(".") } else { parent.to_path_buf() };
            if !folders.contains(&p) {
                folders.push(p);
            }
        }
        if folders.is_empty() {
            let games = PathBuf::from("Games");
            if games.is_dir() {
                folders.push(games);
            }
        }
        folders
    }

    fn update_library(&mut self, input: &UiInput) -> Result<()> {
        self.library.poll();
        match self.library_screen.update(input, &self.library) {
            LibraryOutcome::None => {}
            LibraryOutcome::Quit => self.quit = true,
            LibraryOutcome::Play(p) => {
                if let Err(e) = self.start_game(&p, true) {
                    eprintln!("cannot start {}: {e:#}", p.display());
                }
            }
            LibraryOutcome::ResumeLatest(p) => match self.start_game(&p, false) {
                Ok(()) => {
                    let latest = self.session.as_ref().and_then(|s| s.slots.latest().map(|m| m.slot));
                    if let (Some(n), Some(s)) = (latest, self.session.as_mut()) {
                        self.slot_cursor = n;
                        match s.load_slot(n) {
                            Ok(()) => println!("resumed slot {n}"),
                            Err(e) => eprintln!("state load failed: {e}"),
                        }
                    }
                }
                Err(e) => eprintln!("cannot start {}: {e:#}", p.display()),
            },
            LibraryOutcome::OpenStates(p) => self.open_states(Back::Library, Some(&p)),
            LibraryOutcome::TabChanged(t) => {
                self.settings.library_tab = t;
                self.save_settings();
            }
            LibraryOutcome::OpenFolder(p) => Self::open_folder(&p),
            LibraryOutcome::OpenSettings => {
                self.open_settings(Back::Library);
                // folders are added on the System spread
                self.settings_screen.show_spread(1);
            }
        }
        Ok(())
    }

    /// Show a folder in the desktop's file manager (explorer / open / xdg-open).
    fn open_folder(p: &Path) {
        if !p.is_dir() {
            eprintln!("open folder: {} does not exist", p.display());
            return;
        }
        let program = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if let Err(e) = std::process::Command::new(program).arg(p).spawn() {
            eprintln!("open folder: {e}");
        }
    }

    /// Boot `rom` and switch to the game window. `offer_resume`: a plain start (not one that
    /// loads a slot straight away) picks up where the last session quit, per Settings › Resume.
    pub fn start_game(&mut self, rom: &Path, offer_resume: bool) -> Result<()> {
        let card = SaveAt::Folder(self.cards_dir.clone());
        let depth = if self.settings.frame_queue { DEPTH } else { 0 };
        let hw = self.settings.hardware();
        let mut s =
            Session::with_hardware(rom, card, self.settings.audio, self.settings.audio_device.as_deref(), self.settings.volume, depth, hw)?;
        s.autosave_frames = self.settings.autosave_frames;
        self.game_screen = GameScreen::new();
        if offer_resume {
            s.offer_resume(self.settings.resume);
            if s.resume_prompt.is_some() {
                self.game_screen.mode = Mode::Resume;
            }
        }
        s.set_paused(s.resume_prompt.is_some());
        self.title_is_library = false;
        self.slot_cursor = s.slots.latest().map(|m| m.slot).unwrap_or(1);
        self.session = Some(s);
        self.screen = Screen::Game;
        Ok(())
    }

    /// Flush saves and drop the session (Quit to library); back to the library.
    pub fn end_game(&mut self) {
        if let Some(mut s) = self.session.take() {
            self.finish_session(&mut s);
            self.library_screen.select(&s.rom);
            self.library_screen.refresh_slots();
        }
        self.title_is_library = false;
        self.screen = Screen::Library;
    }

    /// A session ends (Quit, or the window closing): keep the place for Resume, write the
    /// memory card, count the play time.
    fn finish_session(&mut self, s: &mut Session) {
        s.set_paused(true);
        // a session still at the question has not played: keep the place it would resume
        if self.settings.resume != ResumeMode::Off
            && s.frames > 0
            && s.resume_prompt.is_none()
            && let Err(e) = s.save_resume()
        {
            eprintln!("resume state: {e:#}");
        }
        s.flush_save();
        self.library.record_played(&s.rom, frames_to_secs(s.frames, config::fps(s.pal)));
    }

    /// Initial window size: `--window-scale N` means a 320x240 picture at N plus the head and the
    /// foot, else the remembered size, else the 1280x800 design size.
    pub fn initial_window_size(&self) -> (usize, usize) {
        use crate::screens::game::{FOOT_H, HEAD_H};
        match (self.opts.exact_window, self.opts.scale, self.settings.window) {
            (true, Some(s), _) => {
                let (w, h) = (320, 240);
                ((w * s).max(640) as usize, (h * s + (HEAD_H + FOOT_H) as u32) as usize)
            }
            (_, _, Some((w, h))) if w >= 480 && h >= 400 => (w as usize, h as usize),
            _ => (ui::tokens::layout::DESIGN_W as usize, ui::tokens::layout::DESIGN_H as usize),
        }
    }

    /// Push the current settings into the audio and the session; persist them.
    pub fn apply_settings(&mut self) {
        self.settings_dirty = false;
        self.opts.scale = match self.settings.picture {
            PictureSize::Fixed(n) => Some(n),
            PictureSize::Largest => None,
        };
        self.ff_limit = self.settings.ff_limit.factor();
        if let Some(s) = self.session.as_mut() {
            s.autosave_frames = self.settings.autosave_frames;
            s.set_queue(self.settings.frame_queue);
            // the renderer and its scale change now, through a save state
            s.set_hardware(self.settings.hardware());
            let gain = crate::audio::volume_gain(self.settings.volume);
            match self.settings.audio {
                AudioMode::Off => {
                    s.audio = None;
                }
                mode => {
                    let want_device = self.settings.audio_device.clone();
                    let reopen = s.audio.is_none()
                        || s.audio.as_ref().map(|a| a.device_name() != want_device.as_deref().unwrap_or("")).unwrap_or(false)
                            && want_device.is_some();
                    if reopen {
                        match AudioOut::open_on(
                            config::AUDIO_RATE as f64,
                            mode == AudioMode::Muted,
                            want_device.as_deref(),
                            config::AUDIO_BUFFERING,
                        ) {
                            Ok(a) => s.audio = Some(a),
                            Err(e) => eprintln!("warning: audio unavailable ({e:#})"),
                        }
                        s.resync();
                    }
                    if let Some(a) = s.audio.as_mut() {
                        a.set_muted(mode == AudioMode::Muted);
                        a.set_gain(gain);
                    }
                }
            }
        }
        self.keymap = self.settings.to_keymap();
        self.padmap = self.settings.to_padmap();
        self.hotkeys = self.settings.to_hotkeys();
        let rom = self.session.as_ref().map(|s| s.rom.clone());
        let folders = Self::library_folders(&self.settings, rom.as_deref());
        if folders != self.library.folders() {
            self.library = Library::new(folders, Self::cache_dir(), std::sync::Arc::new(crate::glue::GcPlatform::default()));
            self.library_screen = LibraryScreen::new();
        }
        self.save_settings();
    }

    fn save_settings(&self) {
        if let Some(p) = &self.settings_path
            && let Err(e) = self.settings.save(p)
        {
            eprintln!("warning: settings not saved: {e:#}");
        }
    }

    /// Open the settings manual from the game or the library.
    pub fn open_settings(&mut self, back: Back) {
        if let Some(s) = self.session.as_mut() {
            s.set_paused(true);
        }
        self.settings_screen.reset();
        let dir = self.session.as_ref().and_then(|s| s.rom.parent().map(|p| p.to_path_buf()));
        self.settings_screen.set_game_dir(dir);
        self.screen = Screen::Settings { back };
    }

    fn update_settings(&mut self, input: &UiInput, back: Back) {
        let outcome = {
            let mut ctx = SettingsCtx {
                settings: &mut self.settings,
                keymap: &mut self.keymap,
                padmap: &mut self.padmap,
                hotkeys: &mut self.hotkeys,
                audio_devices: &self.audio_devices,
                cards_dir: &self.cards_dir,
                shader_cache: self.shader_cache.as_deref(),
                rebinding: false,
            };
            self.settings_screen.update(input, &mut ctx)
        };
        match outcome {
            SettingsOutcome::None => {}
            SettingsOutcome::Changed => {
                self.settings.from_keymap(&self.keymap);
                self.settings.from_padmap(&self.padmap);
                self.settings.from_hotkeys(&self.hotkeys);
                self.settings_dirty = true;
            }
            SettingsOutcome::Back => {
                self.settings_screen.reset();
                self.go_back(back);
            }
            SettingsOutcome::OpenFolder(p) => Self::open_folder(&p),
            SettingsOutcome::ClearShaderCache => match mango_gpu::cache_dir() {
                Some(dir) => println!("shader cache: {} file(s) deleted in {}", mango_gpu::clear_cache(&dir), dir.display()),
                None => println!("shader cache: no cache folder"),
            },
        }
    }

    /// One iteration: react to input, advance the emulator if it is running.
    pub fn update(&mut self, input: &UiInput, video: &Video) -> Result<()> {
        self.step = false;
        // full screen works on every screen but Settings (where keys may be being rebound);
        // the game window handles its own
        if matches!(self.screen, Screen::Library | Screen::SaveStates { .. }) && self.hotkeys.pressed(input).contains(&Hotkey::FullScreen) {
            self.fullscreen_request = true;
        }
        match self.screen {
            Screen::Game => self.update_game(input, video.is_fullscreen())?,
            Screen::Library => self.update_library(input)?,
            Screen::SaveStates { back } => self.update_states(input, back)?,
            Screen::Settings { back } => self.update_settings(input, back),
        }
        Ok(())
    }

    /// The rumble motors the pads should run now: the shown field's while the game is played;
    /// none while it is paused, on another screen or closed.
    pub fn rumble(&self) -> [bool; PORTS] {
        match &self.session {
            Some(s) if self.screen == Screen::Game && self.game_screen.mode == Mode::Playing => s.rumble(),
            _ => [false; PORTS],
        }
    }

    /// Open the save-states screen for the running game (or for `rom` from the library).
    pub fn open_states(&mut self, back: Back, rom: Option<&Path>) {
        if let Some(s) = self.session.as_mut() {
            s.set_paused(true);
            self.states_rom = None;
        } else if let Some(rom) = rom {
            self.states_rom = Some((rom.to_path_buf(), game_title(rom), MANGO_SLOTS.scan(rom)));
        } else {
            return;
        }
        self.states = Some(StatesScreen::new(self.slot_cursor));
        self.screen = Screen::SaveStates { back };
    }

    fn update_states(&mut self, input: &UiInput, back: Back) -> Result<()> {
        let Some(mut screen) = self.states.take() else {
            self.go_back(back);
            return Ok(());
        };
        let outcome = {
            let (slots, game, running) = match (&self.session, &self.states_rom) {
                (Some(s), _) => (&s.slots, s.game.as_str(), true),
                (None, Some((_, name, slots))) => (slots, name.as_str(), false),
                (None, None) => {
                    self.go_back(back);
                    return Ok(());
                }
            };
            let ctx = StatesCtx { slots, game, running };
            let mut o = screen.update(input, &ctx);
            if o == StatesOutcome::None && !screen.dialog_open() && input.pressed(minifb::Key::Escape) {
                o = StatesOutcome::Back;
            }
            o
        };
        self.slot_cursor = screen.selected().clamp(1, 8);
        let mut keep = true;
        match outcome {
            StatesOutcome::None => {}
            StatesOutcome::Back => {
                keep = false;
                self.go_back(back);
            }
            StatesOutcome::Load(n) => {
                self.slot_cursor = n;
                if self.session.is_none()
                    && let Some((rom, _, _)) = self.states_rom.take()
                {
                    self.start_game(&rom, false)?;
                }
                if let Some(s) = self.session.as_mut() {
                    match s.load_slot(n) {
                        Ok(()) => {
                            println!("state loaded from slot {n}");
                            s.set_paused(false);
                            self.game_screen.play();
                            keep = false;
                            self.screen = Screen::Game;
                        }
                        Err(e) => eprintln!("state load failed: {e}"),
                    }
                }
            }
            StatesOutcome::SaveOver(n) => {
                self.slot_cursor = n;
                if let Some(s) = self.session.as_mut() {
                    match s.save_slot(n) {
                        Ok(()) => println!("state saved to slot {n}"),
                        Err(e) => {
                            eprintln!("state save failed: {e:#}");
                            s.show_toast(save_failed(&e));
                        }
                    }
                }
            }
            StatesOutcome::Delete(n) => {
                let rom = self.session.as_ref().map(|s| s.rom.clone()).or_else(|| self.states_rom.as_ref().map(|(r, _, _)| r.clone()));
                if let Some(rom) = rom {
                    match slots::delete(&rom, n) {
                        Ok(()) => {
                            println!("deleted slot {n}");
                            if let Some(s) = self.session.as_mut() {
                                s.slots.clear(n);
                            }
                            if let Some((_, _, set)) = self.states_rom.as_mut() {
                                set.clear(n);
                            }
                        }
                        Err(e) => eprintln!("{e:#}"),
                    }
                }
            }
        }
        self.states = if keep { Some(screen) } else { None };
        Ok(())
    }

    /// Back to where a screen was opened from: the game (paused if its pause panel is up) or
    /// the library.
    fn go_back(&mut self, back: Back) {
        self.screen = match back {
            Back::Game if self.session.is_some() => {
                let playing = self.game_screen.mode == Mode::Playing;
                if let Some(s) = self.session.as_mut() {
                    s.set_paused(!playing);
                }
                Screen::Game
            }
            _ => Screen::Library,
        };
    }

    /// Quit to library (or out of the program with `--exit-on-quit`).
    fn quit_to_library(&mut self) {
        self.end_game();
        if self.opts.exit_on_quit {
            self.quit = true;
        }
    }

    /// What the game window shows, into `self.pic`: the resume point's picture while the
    /// question is up, else the field on screen. Returns its size.
    fn compose(&mut self) -> (usize, usize) {
        let Some(s) = self.session.as_ref() else { return (0, 0) };
        self.pic.clear();
        if let Some(p) = &s.resume_prompt {
            self.pic.extend_from_slice(p);
            return (config::SCREEN_W, config::SCREEN_H);
        }
        self.pic.extend_from_slice(&s.field.frame);
        (s.field.w, s.field.h)
    }

    /// The game window's view of the session (`compose` has filled `self.pic`).
    #[allow(clippy::too_many_arguments)]
    fn view<'a>(
        pic: &'a [u32],
        (pic_w, pic_h): (usize, usize),
        s: &'a Session,
        toast: Option<&'a str>,
        slot: u8,
        settings: &Settings,
        opts: &RunOptions,
        fullscreen: bool,
    ) -> View<'a> {
        View {
            pic,
            pic_w,
            pic_h,
            game: &s.game,
            fps: s.fps.fps,
            queue: s.runner.depth() > 0,
            gpu: settings.renderer == crate::glue::RendererKind::Gpu,
            note: s.renderer_note.as_deref(),
            slots: &s.slots,
            slot,
            fast: s.fast,
            ff_label: settings.ff_limit.label(),
            fit: settings.screen,
            fixed_scale: opts.scale,
            save_written: s.save_written,
            toast,
            fullscreen,
        }
    }

    /// The game window's frame: `fullscreen` for the head's button.
    fn update_game(&mut self, input: &UiInput, fullscreen: bool) -> Result<()> {
        let mut hotkeys: Vec<Hotkey> = self.hotkeys.pressed(input);
        let now = Instant::now();
        // the controller route to the pause panel: Guide, or Z+START held 1 s
        if self.pad_pause.update(&input.pad_buttons, input.game_mask, now) && !hotkeys.contains(&Hotkey::Pause) {
            hotkeys.push(Hotkey::Pause);
        }
        let ff_pressed = input.pressed(self.hotkeys.fast_forward);
        let slot = self.slot_cursor;
        if self.session.is_none() {
            return Ok(());
        }
        let mode = self.game_screen.mode.clone();
        let size = self.compose();

        // --- what the panels and the head's buttons ask for ---------------------------------
        let outcome = {
            let s = self.session.as_mut().expect("session");
            let toast = s.toast_at(now).map(str::to_string);
            let s = self.session.as_ref().expect("session");
            let view = Self::view(&self.pic, size, s, toast.as_deref(), slot, &self.settings, &self.opts, fullscreen);
            self.game_screen.update(input, &view)
        };
        let mut outcomes = vec![outcome];

        // --- hotkeys --------------------------------------------------------------------------
        match mode {
            Mode::Playing | Mode::Paused => {
                let paused = mode == Mode::Paused;
                for hk in &hotkeys {
                    outcomes.push(match hk {
                        Hotkey::Pause if paused => Outcome::Resume,
                        Hotkey::Pause => Outcome::Pause,
                        Hotkey::SaveState => Outcome::SaveState,
                        Hotkey::LoadState | Hotkey::SaveStates if paused => Outcome::LoadStates,
                        Hotkey::FullScreen => Outcome::FullScreen,
                        Hotkey::FrameStep if paused => {
                            self.step = true;
                            Outcome::None
                        }
                        _ => Outcome::None,
                    });
                }
                if ff_pressed {
                    outcomes.push(Outcome::ToggleFast);
                }
            }
            Mode::Resume => {}
        }
        for o in outcomes {
            if self.handle_outcome(o, now) {
                return Ok(());
            }
        }

        // --- the hotkeys that act on the running game -------------------------------------------
        let mut states = false;
        let shots = Self::screenshots_dir();
        let Some(s) = self.session.as_mut() else { return Ok(()) };
        if self.game_screen.mode == Mode::Playing {
            for hk in &hotkeys {
                match hk {
                    Hotkey::DumpIo => s.runner.with(debug_ui::dump_io),
                    Hotkey::Screenshot => match s.runner.with(|c| debug_ui::screenshot(c, &shots)) {
                        Ok(p) => {
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            s.show_toast(format!("Screenshot {name}"));
                        }
                        Err(e) => eprintln!("screenshot failed: {e:#}"),
                    },
                    Hotkey::SaveNow => match s.write_save_now() {
                        Ok(true) => s.show_toast("Memory card written"),
                        Ok(false) => s.show_toast("No memory card in slot A"),
                        Err(e) => eprintln!("memory card save failed: {e:#}"),
                    },
                    Hotkey::LoadState => match s.load_slot(slot) {
                        Ok(()) => s.show_toast(format!("Loaded slot {slot}")),
                        Err(e) => {
                            eprintln!("state load failed: {e}");
                            s.show_toast(format!("Slot {slot}: {e}"));
                        }
                    },
                    Hotkey::Reset => {
                        s.reset();
                        s.show_toast("Reset");
                    }
                    Hotkey::SaveStates => states = true,
                    _ => {}
                }
            }
        }
        if states {
            self.open_states(Back::Game, None);
            return Ok(());
        }
        let Some(s) = self.session.as_mut() else { return Ok(()) };
        let playing = self.game_screen.mode == Mode::Playing;
        s.set_paused(!playing);
        let keys = self.keymap.mask(|k| input.down.contains(&k));
        let held = crate::input::controllers(keys, input.is_down(minifb::Key::LeftShift), self.pad_masks, self.pad_axes, &self.pad_watch);
        // paused, nothing is held, but nothing is unplugged either
        s.set_controllers(if playing { held } else { held.released() });
        if (!s.paused || self.step) && s.step() && self.opts.exit_after.is_some_and(|n| s.frames >= n) {
            self.quit = true;
        }
        Ok(())
    }

    /// Act on what the game window asked for. True when the screen changed (stop this frame).
    fn handle_outcome(&mut self, o: Outcome, now: Instant) -> bool {
        let slot = self.slot_cursor;
        let Some(s) = self.session.as_mut() else { return true };
        match o {
            Outcome::None => {}
            Outcome::Pause => {
                s.set_paused(true);
                self.game_screen.pause();
            }
            Outcome::Resume => {
                s.set_paused(false);
                self.game_screen.play();
            }
            Outcome::SaveState => match s.save_slot(slot) {
                Ok(()) => s.show_toast(format!("Saved to slot {slot}")),
                Err(e) => {
                    eprintln!("state save failed: {e:#}");
                    s.show_toast(save_failed(&e));
                }
            },
            Outcome::LoadStates => {
                self.open_states(Back::Game, None);
                return true;
            }
            Outcome::LoadSlot(n) => {
                self.slot_cursor = n;
                match s.load_slot(n) {
                    Ok(()) => {
                        s.show_toast(format!("Loaded slot {n}"));
                        s.set_paused(false);
                        self.game_screen.play();
                    }
                    Err(e) => s.show_toast(format!("Slot {n}: {e}")),
                }
            }
            Outcome::SelectSlot(n) => self.slot_cursor = n.clamp(1, 8),
            Outcome::ToggleFast => {
                s.ff_on = !s.ff_on;
                s.update_fast();
                let label = self.settings.ff_limit.label();
                s.show_toast(if s.ff_on { format!("Fast forward {label} on") } else { "Fast forward off".to_string() });
            }
            Outcome::Controls => {
                self.open_settings(Back::Game);
                self.settings_screen.show_spread(0);
                return true;
            }
            Outcome::SetFit(f) => {
                if self.settings.screen != f {
                    self.settings.screen = f;
                    self.save_settings();
                }
            }
            Outcome::SetRenderer(gpu) => {
                let kind = if gpu { crate::glue::RendererKind::Gpu } else { crate::glue::RendererKind::Software };
                if self.settings.renderer != kind {
                    self.settings.renderer = kind;
                    s.set_hardware(self.settings.hardware());
                    match &s.renderer_note {
                        Some(note) => s.show_toast(note.clone()),
                        None if gpu => s.show_toast(format!("Renderer: GPU at {}x", self.settings.scale)),
                        None => s.show_toast("Renderer: software (1x)"),
                    }
                    self.save_settings();
                }
            }
            Outcome::SetQueue(on) => {
                if self.settings.frame_queue != on {
                    self.settings.frame_queue = on;
                    s.set_queue(on);
                    s.show_toast(if on { "Frame queue on: 2 fields ahead" } else { "Frame queue off" });
                    self.save_settings();
                }
            }
            Outcome::QuitToLibrary => {
                self.quit_to_library();
                return true;
            }
            Outcome::FullScreen => self.fullscreen_request = true,
            Outcome::AnswerResume(yes) => {
                s.answer_resume(yes);
                self.game_screen.play();
            }
        }
        let _ = now;
        false
    }

    /// Draw the game window into the canvas (also used by the render tests).
    pub fn render_game(&mut self, w: u32, h: u32, fullscreen: bool) {
        self.canvas.resize(w, h);
        if self.session.is_none() {
            return;
        }
        let size = self.compose();
        let toast = self.session.as_mut().expect("session").toast_at(Instant::now()).map(str::to_string);
        let s = self.session.as_ref().expect("session");
        let view = Self::view(&self.pic, size, s, toast.as_deref(), self.slot_cursor, &self.settings, &self.opts, fullscreen);
        self.game_screen.render(&mut self.canvas, &view);
    }

    /// Draw the current screen and present it.
    pub fn render(&mut self, video: &mut Video) -> Result<()> {
        let (w, h) = video.size();
        match self.screen {
            Screen::Game => {
                let Some(s) = self.session.as_mut() else { return Ok(()) };
                if !s.fast || s.last_present.elapsed() >= FAST_FORWARD_PRESENT {
                    self.render_game(w as u32, h as u32, video.is_fullscreen());
                    video.present_canvas(&self.canvas)?;
                    if let Some(s) = self.session.as_mut() {
                        s.last_present = Instant::now();
                    }
                } else {
                    video.poll();
                }
                if let Some(s) = self.session.as_mut()
                    && s.last_title.elapsed() >= TITLE_REFRESH
                {
                    video.set_title(&s.title());
                    s.last_title = Instant::now();
                }
            }
            Screen::SaveStates { .. } => {
                self.canvas.resize(w as u32, h as u32);
                let (slots, game, running) = match (&self.session, &self.states_rom) {
                    (Some(s), _) => (&s.slots, s.game.as_str(), true),
                    (None, Some((_, name, slots))) => (slots, name.as_str(), false),
                    (None, None) => return Ok(()),
                };
                let ctx = StatesCtx { slots, game, running };
                if let Some(screen) = self.states.as_mut() {
                    screen.render(&mut self.canvas, &ctx);
                }
                video.present_canvas(&self.canvas)?;
            }
            Screen::Settings { .. } => {
                self.canvas.resize(w as u32, h as u32);
                let ctx = SettingsCtx {
                    settings: &mut self.settings,
                    keymap: &mut self.keymap,
                    padmap: &mut self.padmap,
                    hotkeys: &mut self.hotkeys,
                    audio_devices: &self.audio_devices,
                    cards_dir: &self.cards_dir,
                    shader_cache: self.shader_cache.as_deref(),
                    rebinding: false,
                };
                self.settings_screen.render(&mut self.canvas, &ctx);
                video.present_canvas(&self.canvas)?;
            }
            Screen::Library => {
                self.canvas.resize(w as u32, h as u32);
                self.library.poll();
                self.library_screen.render(&mut self.canvas, &self.library);
                video.present_canvas(&self.canvas)?;
                if !self.title_is_library {
                    video.set_title(config::APP_NAME);
                    self.title_is_library = true;
                }
            }
        }
        Ok(())
    }

    /// Sleep until the next refresh is due.
    pub fn pace(&mut self) {
        match (self.screen, self.session.as_mut()) {
            (Screen::Game, Some(s)) if !s.paused => {
                if self.opts.fullspeed {
                    return;
                }
                let base_period = config::frame_period(s.pal);
                if s.fast {
                    if let Some(n) = self.ff_limit.filter(|n| *n > 1) {
                        s.pacer.wait(base_period / n);
                    }
                    return;
                }
                let period = match (&s.audio, self.settings.pacing) {
                    (Some(a), crate::settings::Pacing::AudioClocked) => {
                        paced_period(base_period, a.fill(), a.target_fill(), AUDIO_PACE_MAX_ADJUST)
                    }
                    _ => base_period,
                };
                s.pacer.wait(period);
            }
            (_, s) => {
                if let Some(s) = s {
                    s.pacer.reset();
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
    }

    /// Final save flush, remembered window size and the exit statistics line.
    pub fn shutdown(&mut self, window: (usize, usize)) {
        if !self.opts.exact_window && !self.opts.fullscreen {
            self.settings.window = Some((window.0 as u32, window.1 as u32));
            self.save_settings();
        }
        if let Some(mut s) = self.session.take() {
            self.finish_session(&mut s);
            let audio_stats = match &s.audio {
                Some(a) => format!("audio underruns {}, dropped frames {}", a.underruns(), a.dropped()),
                None => "no audio".to_string(),
            };
            let wall = s.started.elapsed().as_secs_f64();
            println!(
                "exit after {} fields in {wall:.2}s (avg {:.2} fps); frame queue {} (late refreshes {}); late frames {}; sleep margin {:?}; {audio_stats}",
                s.frames,
                s.frames as f64 / wall.max(1e-9),
                s.runner.depth(),
                s.runner.late,
                s.pacer.late_frames,
                s.pacer.margin()
            );
        }
    }
}

/// The toast for a state save that failed: the machine could not be read (nothing was written),
/// or the slot's file could not be.
fn save_failed(e: &anyhow::Error) -> String {
    if e.to_string().starts_with("couldn't save state") { "Couldn't save state".to_string() } else { format!("Save failed: {e}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glue::tests::{hello_in, temp_dir, write_card};
    use crate::input::PadIn;

    fn session(rom: &Path, depth: usize) -> Session {
        let card = rom.with_file_name("cards").join("USA-A.raw");
        Session::new(rom, card, AudioMode::Off, None, 10, depth).unwrap()
    }

    fn rom_in(tag: &str) -> (PathBuf, PathBuf) {
        let dir = temp_dir(&format!("app-{tag}"));
        let rom = hello_in(&dir, "Hello (World).iso");
        (dir, rom)
    }

    /// Show `n` fields, waiting for each (a test machine is not a 59.94 Hz display).
    fn play(s: &mut Session, n: usize) {
        s.set_paused(false);
        for _ in 0..n {
            let t = Instant::now();
            while !s.step() {
                assert!(t.elapsed() < Duration::from_secs(30), "no field");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// The sound stays on the presenter's clock over a long run: each refresh plays the shown
    /// field's frames (as many as its emulated time; silence until M5), the DAC drains at its
    /// real rate, and the presenter's period is the audio-clocked pacing's (`pace`). Over an hour
    /// the ring stays near its target: the presenter settles on the machine's own field rate and
    /// nothing drifts.
    #[test]
    fn audio_holds_the_presenter_clock() {
        let mut c = crate::glue::tests::console();
        let mut per_field = Vec::new();
        let mut out = Vec::new();
        for _ in 0..120 {
            c.run_frame();
            out.clear();
            c.drain_audio(&mut out);
            per_field.push(out.len());
        }
        let per_field = &per_field[60..]; // steady play
        let rate = config::AUDIO_RATE as f64;
        let target = (config::AUDIO_BUFFERING.target_secs * rate) as usize;
        let base = config::frame_period(false);
        let hour = (3600.0 * config::fps(false)) as usize;
        let run = |k: f64| {
            let (mut fill, mut min, mut max) = (target as f64, f64::MAX, 0f64);
            for i in 0..hour {
                fill += per_field[i % per_field.len()] as f64 * k;
                let period = paced_period(base, fill.max(0.0) as usize, target, AUDIO_PACE_MAX_ADJUST);
                fill -= rate * period.as_secs_f64();
                if i > 600 {
                    min = min.min(fill);
                    max = max.max(fill);
                }
            }
            (min, max)
        };
        let field = per_field.iter().max().copied().unwrap() as f64;
        let near = |(min, max): (f64, f64)| min > target as f64 - 2.0 * field && max < target as f64 + 2.0 * field;
        assert!(near(run(1.0)), "fill {:?} around {target}", run(1.0));
        // the check bites: sound 3 % faster than the clock (beyond the pacing's 2 %) runs away
        assert!(!near(run(1.03)), "a 3 % drift is caught");
    }

    #[test]
    fn titles_come_from_the_file_name() {
        assert_eq!(game_title(Path::new("C:/Games/Super Smash Bros. Melee (USA).iso")), "Super Smash Bros. Melee");
        assert_eq!(game_title(Path::new("hello.iso")), "hello");
    }

    #[test]
    fn a_state_the_renderer_cannot_read_back_is_not_written() {
        // A renderer whose readback fails (mango-gpu's failed map) refuses its part of a state.
        struct Failing;
        impl mango_core::gx::Renderer for Failing {
            fn save_state(&mut self) -> Result<Vec<u8>, String> {
                Err("the EFB's readback did not map".into())
            }
        }
        let (_dir, rom) = rom_in("savefail");
        let mut s = session(&rom, 0);
        play(&mut s, 5);
        s.set_paused(true);
        s.runner.with(|c| c.gc.bus.gx.renderer = Box::new(Failing));
        let e = s.save_slot(3).unwrap_err();
        assert_eq!(save_failed(&e), "Couldn't save state");
        assert!(!crate::slots::slot_path(&rom, 3).exists(), "no slot file");
        assert!(s.save_resume().is_err());
        assert!(!crate::slots::slot_path(&rom, crate::glue::RESUME_SLOT).exists(), "no resume file");
    }

    #[test]
    fn start_slot_loads_a_saved_state_and_an_empty_one_keeps_the_boot() {
        let (dir, rom) = rom_in("slot");
        for depth in [0, DEPTH] {
            let mut s = session(&rom, depth);
            assert!(!s.load_start_slot(4), "empty slot");
            assert_eq!(s.runner.with(|c| c.frame_count()), 0, "the boot is untouched");
            play(&mut s, 30);
            s.set_paused(true);
            s.save_slot(4).unwrap();
            let frame = s.runner.with(|c| c.frame_count());
            let mut fresh = session(&rom, depth);
            assert!(fresh.load_start_slot(4));
            assert_eq!(fresh.runner.with(|c| c.frame_count()), frame, "booted from slot 4");
            assert_eq!(fresh.field.frames, frame, "the picture is the state's");
            let mut e = session(&rom, depth);
            assert!(!e.load_start_slot(5));
            assert_eq!(e.toast.as_ref().map(|t| t.0.as_str()), Some("Slot 5 is empty"));
            let _ = slots::delete(&rom, 4);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quitting_keeps_the_place_and_the_next_start_offers_it() {
        let (dir, rom) = rom_in("resume");
        let mut s = session(&rom, DEPTH);
        s.offer_resume(ResumeMode::Ask);
        assert!(s.resume_prompt.is_none() && !s.paused, "nothing to resume yet");
        play(&mut s, 40);
        s.set_paused(true);
        s.save_resume().unwrap();
        let place = s.runner.with(|c| c.frame_count());
        assert!(s.slots.slots.iter().all(|m| m.is_none()), "not one of the eight slots");
        assert!(crate::slots::slot_path(&rom, 9).is_file(), "<disc>.s9.state");

        let mut ask = session(&rom, DEPTH);
        ask.offer_resume(ResumeMode::Ask);
        assert!(ask.paused, "the game waits for the answer");
        let pic = ask.resume_prompt.clone().expect("the picture at quitting");
        assert_eq!(pic.len(), config::SCREEN_W * config::SCREEN_H);
        ask.answer_resume(true);
        assert!(!ask.paused && ask.resume_prompt.is_none());
        ask.set_paused(true);
        assert_eq!(ask.field.frames, place, "resumed");

        let mut fresh = session(&rom, DEPTH);
        fresh.offer_resume(ResumeMode::Ask);
        fresh.answer_resume(false);
        fresh.set_paused(true);
        assert_eq!(fresh.field.frames, 0, "Start over boots fresh");

        let mut always = session(&rom, 0);
        always.offer_resume(ResumeMode::Always);
        assert!(always.resume_prompt.is_none() && !always.paused);
        assert_eq!(always.runner.with(|c| c.frame_count()), place);

        let mut off = session(&rom, 0);
        off.offer_resume(ResumeMode::Off);
        assert!(off.resume_prompt.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn states_from_another_version_start_fresh_with_a_notice() {
        let (dir, rom) = rom_in("oldstates");
        let mut s = session(&rom, 0);
        play(&mut s, 5);
        let old = crate::slots::SlotFormat { core_version: crate::glue::STATE_VERSION + 1, ..MANGO_SLOTS };
        s.runner.with(|c| old.save(&Machine::saving(c).unwrap(), &rom, crate::glue::RESUME_SLOT, 1)).unwrap();
        for mode in [ResumeMode::Ask, ResumeMode::Always] {
            let mut r = session(&rom, 0);
            r.offer_resume(mode);
            assert!(r.resume_prompt.is_none() && !r.paused, "{mode:?}: no question, play starts");
            assert_eq!(r.runner.with(|c| c.frame_count()), 0, "{mode:?}: a fresh boot");
            let toast = r.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
            assert!(toast.contains("another version"), "{mode:?}: {toast:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The card a game writes lands in its file a moment after the last write (and on reset),
    /// never beside the disc; a state load never rolls it back, and the next session loads it.
    #[test]
    fn a_session_writes_its_card_after_the_last_write() {
        for depth in [DEPTH, 0] {
            let dir = temp_dir(&format!("app-card-{depth}"));
            let rom = hello_in(&dir, "Card Test (USA).iso");
            let mut s = session(&rom, depth);
            assert_eq!(s.game, "Card Test");
            assert!(s.save_written.is_none(), "depth {depth}: no card file yet");
            s.autosave_frames = 5;
            play(&mut s, 3);
            s.set_paused(true);
            s.save_slot(1).unwrap();
            // what a game's save leaves on the card, reported by the next field it runs
            s.runner.clear();
            s.runner.with(|c| write_card(c, 0x8000, 0x5A));
            play(&mut s, 1);
            s.set_paused(true);
            assert!(!s.card.path.is_file(), "depth {depth}: not at once");
            play(&mut s, 3);
            s.set_paused(true);
            assert!(!s.card.path.is_file(), "depth {depth}: still waiting a moment after the last write");
            play(&mut s, 2);
            s.set_paused(true);
            let card = std::fs::read(&s.card.path).expect("the card file, a moment after the write");
            assert_eq!((card.len(), card[0x8000]), (mango_core::card::CARD_SIZE, 0x5A), "depth {depth}");
            assert!(s.save_written.is_some(), "the foot says when");
            assert_eq!(s.card.writes, 1);
            assert!(!s.sram.path.is_file(), "depth {depth}: no SRAM file while the SRAM is as it was");
            // a game writes the SRAM (a format's Flash ID): its file follows that field
            s.runner.clear();
            s.runner.with(|c| {
                let mut sram = c.sram();
                sram[0x14] = 0xA5;
                c.set_sram(sram)
            });
            // the fields the queue ran ahead with still carry the SRAM before the write
            play(&mut s, DEPTH + 1);
            s.set_paused(true);
            assert_eq!(std::fs::read(&s.sram.path).unwrap()[0x14], 0xA5, "depth {depth}: the SRAM file");
            assert_eq!(s.sram.path, dir.join("sram.bin"), "depth {depth}: one file above the cards");
            // a reset writes the card owed first and keeps the SRAM (battery backed)
            s.runner.with(|c| write_card(c, 0x9000, 0x6B));
            s.reset();
            assert_eq!(std::fs::read(&s.card.path).unwrap()[0x9000], 0x6B, "depth {depth}: the reset wrote the card first");
            assert_eq!(s.runner.with(|c| c.sram()[0x14]), 0xA5, "depth {depth}: the reset kept the SRAM");
            assert!(s.load_slot(1).is_ok());
            assert_eq!(s.runner.with(|c| c.sram()[0x14]), 0xA5, "depth {depth}: an older state does not roll the SRAM back");
            assert_eq!(s.runner.with(|c| c.card().unwrap()[0x8000]), 0x5A, "depth {depth}: an older state does not roll the card back");
            drop(s);
            let mut again = session(&rom, 0);
            assert!(again.save_written.is_some(), "the file's time at start");
            assert_eq!(again.runner.with(|c| c.card().unwrap()[0x9000]), 0x6B, "depth {depth}: the next session reads the card");
            assert_eq!(again.runner.with(|c| c.sram()[0x14]), 0xA5, "depth {depth}: and its SRAM");
            assert!(!again.runner.with(|c| c.card_dirty()), "loading is not a write");
            let names: Vec<String> =
                std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert!(names.iter().all(|n| !n.ends_with(".raw")), "no card beside the disc: {names:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The SRAM file: a new one, the backup kept at each write, the backup read when the file is
    /// not an SRAM.
    #[test]
    fn the_sram_file_and_its_backup() {
        let (dir, rom) = rom_in("sram");
        let mut s = session(&rom, 0);
        for v in [1u8, 2] {
            s.runner.clear();
            s.runner.with(|c| {
                let mut sram = c.sram();
                sram[0x3A] = v;
                c.set_sram(sram)
            });
            play(&mut s, DEPTH + 1);
            s.set_paused(true);
        }
        assert_eq!(s.sram.writes, 2);
        assert_eq!(std::fs::read(&s.sram.path).unwrap()[0x3A], 2);
        assert_eq!(std::fs::read(crate::glue::sram_backup(&s.sram.path)).unwrap()[0x3A], 1, "the one before");
        drop(s);
        std::fs::write(dir.join("sram.bin"), b"torn").unwrap();
        let mut again = session(&rom, 0);
        assert_eq!(again.runner.with(|c| c.sram()[0x3A]), 1, "a file that is not an SRAM: the backup");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F6 writes the card now, changed or not.
    #[test]
    fn writing_the_card_now() {
        let (dir, rom) = rom_in("cardnow");
        let mut s = session(&rom, 0);
        assert!(s.write_save_now().unwrap());
        assert_eq!(std::fs::read(&s.card.path).unwrap().len(), mango_core::card::CARD_SIZE, "a blank card");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The renderer changes mid-game through a save state: the field count and the picture carry
    /// on. gxtest draws with the GX and copies to the XFB once: started on the GPU at 2x, the
    /// picture is the GPU's at 2x; switched to mango-sw, the same picture at 1x; switched back,
    /// the GPU shows RAM's scan-out (the copy reached RAM) until the game copies again. Without a
    /// GPU the session draws with mango-sw and says why.
    #[test]
    fn the_renderer_changes_mid_game() {
        use crate::glue::RendererKind::{Gpu, Software};
        let dir = temp_dir("app-renderer");
        let rom = dir.join("gxtest.iso");
        std::fs::write(&rom, include_bytes!("../../tests/roms/bin/gxtest.iso")).unwrap();
        let card = dir.join("cards").join("USA-A.raw");
        let gpu2 = Hardware { renderer: Gpu, scale: 2 };
        let mut s = Session::with_hardware(&rom, SaveAt::File(card), AudioMode::Off, None, 10, DEPTH, gpu2).unwrap();
        let shown = |s: &mut Session, n: usize| {
            play(s, n);
            s.set_paused(true);
            (s.field.w, s.field.h, s.field.frame.clone())
        };
        let gpu = s.runner.with(|c| c.drawing()) == Gpu;
        let (w, h, _) = shown(&mut s, 20);
        if gpu {
            assert!(s.renderer_note.is_none());
            assert_eq!((w, h), (1280, 960), "the GPU at 2x");
        } else {
            assert_eq!(s.renderer_note.as_deref(), Some("No GPU: the software renderer draws"));
            assert_eq!(s.toast.as_ref().map(|t| t.0.as_str()), s.renderer_note.as_deref(), "and the game window says so");
        }
        let at = s.runner.with(|c| c.frame_count());
        s.set_hardware(Hardware { renderer: Software, scale: 2 });
        assert_eq!(s.runner.with(|c| (c.frame_count(), c.drawing())), (at, Software), "the game carries on where it was");
        assert!(s.renderer_note.is_none(), "software was asked for");
        let (w, h, sw) = shown(&mut s, 3);
        assert_eq!((w, h), (640, 480), "mango-sw draws at 1x");
        s.set_hardware(gpu2);
        assert_eq!(s.runner.with(|c| c.drawing()) == Gpu, gpu);
        let (w, h, back) = shown(&mut s, 3);
        assert_eq!((w, h, back == sw), (640, 480, true), "the picture carries across");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Players 2-4 reach their ports from their pads; a port with no pad is unplugged.
    #[test]
    fn every_player_reaches_the_game() {
        let (dir, rom) = rom_in("players");
        let rom_s = rom.to_string_lossy().into_owned();
        let mut settings = Settings::default();
        settings.frame_queue = false;
        let mut app = App::with_settings(&cli(&[&rom_s, "--no-audio", "--no-resume", "--renderer", "sw"]), settings, None).unwrap();
        app.pad_masks = [0, crate::input::B, 0, crate::input::START];
        app.pad_axes[3] = [32767, 0, 0, 0];
        app.pad_watch = PadReport { connected: 0b1010, triggers: [(0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (0.5, 0.0)] };
        let held = UiInput { down: vec![minifb::Key::X], ..UiInput::default() };
        app.update_game(&held, false).unwrap();
        let ports = app.session.as_mut().unwrap().runner.with(|c| c.gc.bus.si.pads);
        assert_eq!(ports[0].map(|p| p.buttons), Some(crate::input::A), "the keyboard is player 1");
        assert_eq!(ports[1].map(|p| p.buttons), Some(crate::input::B));
        assert!(ports[2].is_none(), "no pad on port 3");
        assert_eq!(ports[3].map(|p| (p.buttons, p.stick, p.triggers)), Some((crate::input::START, (224, 128), (112, 0))));
        // paused: nothing held, nothing unplugged
        app.handle_outcome(Outcome::Pause, Instant::now());
        app.update_game(&held, false).unwrap();
        app.handle_outcome(Outcome::Resume, Instant::now());
        app.pad_masks = [0; PORTS];
        app.pad_axes = [[0; 4]; PORTS];
        app.pad_watch.triggers = [(0.0, 0.0); PORTS];
        app.update_game(&UiInput::default(), false).unwrap();
        let ports = app.session.as_mut().unwrap().runner.with(|c| c.gc.bus.si.pads);
        assert!(ports[1].is_some() && ports[3].is_some());
        assert!(ports.iter().flatten().all(|p| *p == crate::glue::to_pad(PadIn::default())), "released");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The controller's motor runs the player's pad while the game is played, and stops when it
    /// pauses or quits (`main` sends `input::rumble_calls(app.rumble())` every pass).
    #[test]
    fn rumble_follows_the_game_and_stops_when_it_pauses_or_quits() {
        use crate::input::{RUMBLE_STRENGTH, rumble_calls};
        let (dir, rom) = rom_in("rumble");
        let rom_s = rom.to_string_lossy().into_owned();
        let mut settings = Settings::default();
        settings.frame_queue = false;
        let mut app = App::with_settings(&cli(&[&rom_s, "--no-audio", "--no-resume", "--renderer", "sw"]), settings, None).unwrap();
        app.pad_watch.connected = 0b0010;
        app.update_game(&UiInput::default(), false).unwrap();
        assert_eq!(app.rumble(), [false; PORTS]);
        // the game's motor-on poll command (YAGCD 9.2.3) on channel 2: SI channel 1's output buffer
        let motor = |app: &mut App, on: u32| {
            app.session.as_mut().unwrap().runner.with(|c| c.gc.bus.si.write32(0x0C, 0x0040_0000 | on));
        };
        motor(&mut app, 1);
        app.update_game(&UiInput::default(), false).unwrap();
        assert_eq!(app.rumble(), [false, true, false, false]);
        assert_eq!(rumble_calls(app.rumble())[1], (1, RUMBLE_STRENGTH, RUMBLE_STRENGTH));
        assert_eq!(rumble_calls(app.rumble())[0], (0, 0.0, 0.0));
        app.handle_outcome(Outcome::Pause, Instant::now());
        assert_eq!(app.rumble(), [false; PORTS], "paused");
        app.handle_outcome(Outcome::Resume, Instant::now());
        app.update_game(&UiInput::default(), false).unwrap();
        assert_eq!(app.rumble(), [false, true, false, false]);
        motor(&mut app, 0);
        app.update_game(&UiInput::default(), false).unwrap();
        assert_eq!(app.rumble(), [false; PORTS], "motor off");
        motor(&mut app, 1);
        app.update_game(&UiInput::default(), false).unwrap();
        app.handle_outcome(Outcome::QuitToLibrary, Instant::now());
        assert_eq!(app.rumble(), [false; PORTS], "quit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_forward_is_a_toggle_that_rests_while_paused() {
        let (dir, rom) = rom_in("ff");
        let mut s = session(&rom, 0);
        s.ff_on = true;
        s.update_fast();
        assert!(s.fast);
        s.set_paused(true);
        assert!(!s.fast && s.ff_on, "paused: not running fast, still switched on");
        s.set_paused(false);
        assert!(s.fast);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cli(args: &[&str]) -> Cli {
        use clap::Parser;
        Cli::parse_from(std::iter::once("mango").chain(args.iter().copied()))
    }

    #[test]
    fn the_app_routes_the_pause_panel() {
        let (dir, rom) = rom_in("route");
        let rom_s = rom.to_string_lossy().into_owned();
        let mut app = App::with_settings(&cli(&[&rom_s, "--no-audio", "--renderer", "sw"]), Settings::default(), None).unwrap();
        assert_eq!(app.screen, Screen::Game);
        assert_eq!(app.session.as_ref().unwrap().runner.depth(), DEPTH, "the frame queue is on by default");
        assert!(!app.handle_outcome(Outcome::Pause, Instant::now()));
        assert!(app.session.as_ref().unwrap().paused);
        assert_eq!(app.game_screen.mode, Mode::Paused);
        app.handle_outcome(Outcome::SetQueue(false), Instant::now());
        assert_eq!(app.session.as_ref().unwrap().runner.depth(), 0);
        assert!(!app.settings.frame_queue, "kept in the settings");
        app.handle_outcome(Outcome::SaveState, Instant::now());
        assert!(app.session.as_ref().unwrap().slots.get(1).is_some());
        // the pause panel's renderer switch is kept in the settings and applies at once
        app.handle_outcome(Outcome::SetRenderer(false), Instant::now());
        assert_eq!(app.settings.renderer, crate::glue::RendererKind::Software);
        assert_eq!(app.session.as_ref().unwrap().hardware.renderer, crate::glue::RendererKind::Software);
        app.handle_outcome(Outcome::Resume, Instant::now());
        assert!(!app.session.as_ref().unwrap().paused);
        app.render_game(1280, 800, false);
        assert!(app.handle_outcome(Outcome::QuitToLibrary, Instant::now()));
        assert_eq!(app.screen, Screen::Library);
        assert!(!app.quit, "back to the library");
        // --exit-on-quit: Quit ends the program
        let mut app = App::with_settings(
            &cli(&[&rom_s, "--no-audio", "--exit-on-quit", "--no-resume", "--renderer", "sw"]),
            Settings::default(),
            None,
        )
        .unwrap();
        app.handle_outcome(Outcome::QuitToLibrary, Instant::now());
        assert!(app.quit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The controller reaches the console only while the game is played.
    #[test]
    fn the_controller_reaches_the_game_only_while_playing() {
        let (dir, rom) = rom_in("buttons");
        let rom_s = rom.to_string_lossy().into_owned();
        let mut settings = Settings::default();
        settings.frame_queue = false;
        let mut app = App::with_settings(&cli(&[&rom_s, "--no-audio", "--no-resume", "--renderer", "sw"]), settings, None).unwrap();
        app.render_game(1280, 800, false);
        let held = UiInput { down: vec![minifb::Key::X, minifb::Key::Left, minifb::Key::Q], ..UiInput::default() };
        app.update_game(&held, false).unwrap();
        let pad =
            |app: &mut App| app.session.as_mut().unwrap().runner.with(|c| c.gc.bus.si.pads[0].map(|p| (p.buttons, p.stick, p.triggers)));
        assert_eq!(
            pad(&mut app),
            Some((crate::input::A | crate::input::L, (32, 128), (224, 0))),
            "X is A, the left arrow pushes the stick, Q is L fully down"
        );
        app.handle_outcome(Outcome::Pause, Instant::now());
        app.update_game(&held, false).unwrap();
        app.handle_outcome(Outcome::Resume, Instant::now());
        app.update_game(&UiInput::default(), false).unwrap();
        assert_eq!(pad(&mut app), Some((0, (128, 128), (0, 0))), "released");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
