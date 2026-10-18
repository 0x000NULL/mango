//! The settings file: one human-readable TOML file in the user's config folder
//! (`<config dir>/mango/settings.toml`).
//!
//! * Loaded at start ([`Settings::load`]): a missing file, a missing key or a malformed value
//!   falls back to the default for that key alone.
//! * Written atomically on change ([`Settings::save`]). Keys this version does not know are kept:
//!   the raw table is read along with the file and the known keys are overlaid on it when saving.
//! * Command-line flags override the file for the run only ([`Settings::apply_cli`]); saving
//!   writes the file's own values back for every setting that still has its overlaid value.
//!
//! Keyboard bindings are stored by key *name* (the text printed on the keycap, see
//! [`crate::ui::input::key_name`]) because `minifb::Key` has no serde support. `[keymap]` is the
//! keyboard (player 1's), `[gamepad]` the layout every pad shares and `gamepad_ports` optionally
//! pins pads (gilrs UUIDs) to players 1-4 (Crabapple's scheme).
//!
//! The picture is always 4:3 (CORE-ABI v1.3): `picture` and `screen` choose only its size;
//! `renderer` and `scale` choose what draws it and at what internal resolution.

use crate::config::Cli;
use crate::debug_ui::{HOTKEYS, Hotkey, HotkeyMap};
use crate::input::{default_keymap, default_padmap};
use crate::prefs::take;
pub use crate::prefs::{Hidden, KeyBindings, PadBindings};
use crate::ui::input::{KeyMap, PadMap, bindable, key_from_name, key_name};
use anyhow::Result;
use basket_app::pads::{Ports, parse_uuid};
use minifb::Key;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Size of the game picture when the screen is whole-number scaled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureSize {
    /// A whole-number multiple of 240 lines at 4:3 (1..=10; the screen offers 1..=6).
    Fixed(u32),
    /// The largest whole-number scale that fits the window.
    Largest,
}

impl Serialize for PictureSize {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            PictureSize::Fixed(n) => s.serialize_u32(*n),
            PictureSize::Largest => s.serialize_str("largest"),
        }
    }
}

impl<'de> Deserialize<'de> for PictureSize {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(u32),
            S(String),
        }
        match Raw::deserialize(d)? {
            Raw::N(n) if (1..=10).contains(&n) => Ok(PictureSize::Fixed(n)),
            Raw::S(s) if s.eq_ignore_ascii_case("largest") => Ok(PictureSize::Largest),
            _ => Err(serde::de::Error::custom("picture must be 1..=10 or \"largest\"")),
        }
    }
}

/// How the picture fills its area (the pause panel's Screen control).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenFit {
    /// Whole-number scale of the lines ([`PictureSize`]); every line the same height.
    #[default]
    Integer,
    /// As large as fits at 4:3 (lines may differ by a pixel).
    Fill,
}

/// Fast-forward speed limit while fast-forward is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FfLimit {
    #[default]
    X2,
    X4,
    Unlimited,
}

impl FfLimit {
    /// Speed multiple, `None` = no limit.
    pub fn factor(self) -> Option<u32> {
        match self {
            FfLimit::X2 => Some(2),
            FfLimit::X4 => Some(4),
            FfLimit::Unlimited => None,
        }
    }

    /// `2×`, `4×` or `max` (the pause panel's button).
    pub fn label(self) -> &'static str {
        match self {
            FfLimit::X2 => "2×",
            FfLimit::X4 => "4×",
            FfLimit::Unlimited => "max",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMode {
    #[default]
    On,
    /// Device open, silence output (pacing still follows the audio clock).
    Muted,
    /// No device; pacing uses the wall clock.
    Off,
}

/// The library's tabs: one system, so one tab of every game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryTab {
    #[default]
    All,
}

impl LibraryTab {
    pub const ALL: [LibraryTab; 1] = [LibraryTab::All];

    pub fn label(self) -> &'static str {
        match self {
            LibraryTab::All => "All",
        }
    }

    /// The next tab (`step` 1) or the previous one (-1), wrapping.
    pub fn step(self, step: i32) -> LibraryTab {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as i32;
        Self::ALL[(i + step).rem_euclid(Self::ALL.len() as i32) as usize]
    }

    /// The library system tag this tab shows (`Library::entries_in`): `None` for every game.
    pub fn system(self) -> Option<&'static str> {
        match self {
            LibraryTab::All => None,
        }
    }
}

/// Quitting mid-game keeps the place (`<rom>.s9.state`); what the next start does with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeMode {
    /// Offer Resume / Start over.
    #[default]
    Ask,
    /// Resume straight away.
    Always,
    /// Neither keep nor offer it.
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pacing {
    #[default]
    AudioClocked,
    WallClock,
}

/// The GPU's internal resolutions: native 1x to 4x (2026-10-16: desktop 2x-4x).
pub const SCALES: std::ops::RangeInclusive<u32> = 1..=4;

/// Every [`Hotkey`], in the order the settings file lists them.
pub const ALL_HOTKEYS: [Hotkey; 10] = [
    Hotkey::Pause,
    Hotkey::FrameStep,
    Hotkey::DumpIo,
    Hotkey::Screenshot,
    Hotkey::SaveNow,
    Hotkey::SaveState,
    Hotkey::LoadState,
    Hotkey::SaveStates,
    Hotkey::Reset,
    Hotkey::FullScreen,
];

/// Settings-file name of a hotkey.
pub fn hotkey_id(h: Hotkey) -> &'static str {
    match h {
        Hotkey::Pause => "pause",
        Hotkey::FrameStep => "frame_step",
        Hotkey::DumpIo => "dump_io",
        Hotkey::Screenshot => "screenshot",
        Hotkey::SaveNow => "save_now",
        Hotkey::SaveState => "save_state",
        Hotkey::LoadState => "load_state",
        Hotkey::SaveStates => "save_states",
        Hotkey::Reset => "reset",
        Hotkey::FullScreen => "full_screen",
    }
}

/// Hotkey -> key name, plus the fast-forward toggle. Escape always pauses and is not stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyBindings {
    pub keys: BTreeMap<String, String>,
    pub fast_forward: String,
}

impl Default for HotkeyBindings {
    fn default() -> Self {
        Self::from_hotkeys(&HotkeyMap::default())
    }
}

impl HotkeyBindings {
    pub fn from_hotkeys(hk: &HotkeyMap) -> Self {
        let mut keys = BTreeMap::new();
        for h in ALL_HOTKEYS {
            // Escape also pauses but is not rebindable: store the other key.
            let k = hk.keys.iter().find(|(k, x)| *x == h && *k != Key::Escape).map(|(k, _)| *k);
            if let Some(k) = k {
                keys.insert(hotkey_id(h).to_string(), key_name(k));
            }
        }
        HotkeyBindings { keys, fast_forward: key_name(hk.fast_forward) }
    }

    /// The live map; missing or unknown entries keep their default key. Escape pauses always.
    pub fn to_hotkeys(&self) -> HotkeyMap {
        let mut keys = Vec::new();
        for (dk, h) in HOTKEYS {
            if *dk == Key::Escape {
                keys.push((Key::Escape, *h));
                continue;
            }
            let k = self.keys.get(hotkey_id(*h)).and_then(|n| key_from_name(n)).filter(|k| bindable(*k) && *k != Key::Escape);
            keys.push((k.unwrap_or(*dk), *h));
        }
        let fast_forward = key_from_name(&self.fast_forward).filter(|k| bindable(*k)).unwrap_or(Key::Tab);
        HotkeyMap { keys, fast_forward }
    }
}

/// What the file held before the command line was overlaid, and the state right after.
#[derive(Clone, Debug)]
pub struct CliOverlay {
    original: Settings,
    overlaid: Settings,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub picture: PictureSize,
    pub screen: ScreenFit,
    pub ff_limit: FfLimit,
    /// 0..=10
    pub volume: u8,
    pub library_folders: Vec<PathBuf>,
    /// `None` = the default output device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<String>,
    pub audio: AudioMode,
    pub pacing: Pacing,
    /// Fields after the game's last write to the memory card before its file is written: 60,
    /// 300 or 600.
    pub autosave_frames: u64,
    pub keymap: KeyBindings,
    pub hotkeys: HotkeyBindings,
    /// Gamepad bindings, by gilrs button name; every pad uses them.
    pub gamepad: PadBindings,
    /// gilrs UUIDs of the pads that drive players 1-4, in that order; pads not listed fill the
    /// free players in connection order. Empty = connection order only.
    pub gamepad_ports: Vec<String>,
    /// What draws: "gpu" (mango-gpu) or "software" (mango-sw, 1x). The GPU falls back to the
    /// software renderer where no adapter opens.
    pub renderer: crate::glue::RendererKind,
    /// The GPU's internal resolution, 1-4 (1 = native 640x528).
    pub scale: u32,
    /// The Cranelift JIT (M6; until then the interpreter runs whatever this says).
    pub jit: bool,
    /// Emulation runs up to 2 fields ahead of the display on its own thread (`runner`), so a
    /// heavy field does not drop a frame; off, each field is emulated just before it is shown
    /// (the lowest input lag, for fast machines).
    pub frame_queue: bool,
    /// Resume where the last session quit.
    pub resume: ResumeMode,
    /// The library tab last shown.
    pub library_tab: LibraryTab,
    /// Remembered window size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<(u32, u32)>,
    /// Keys of the file this version does not know; written back on save.
    #[serde(skip)]
    extra: Hidden<toml::Table>,
    /// Set by [`Settings::apply_cli`].
    #[serde(skip)]
    cli: Hidden<Option<Box<CliOverlay>>>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            picture: PictureSize::Largest,
            screen: ScreenFit::Integer,
            ff_limit: FfLimit::X2,
            volume: 10,
            library_folders: Vec::new(),
            audio_device: None,
            audio: AudioMode::On,
            pacing: Pacing::AudioClocked,
            autosave_frames: 60,
            keymap: KeyBindings::from_keymap(&default_keymap()),
            hotkeys: HotkeyBindings::default(),
            gamepad: PadBindings::from_padmap(&default_padmap()),
            gamepad_ports: Vec::new(),
            renderer: crate::glue::RendererKind::Gpu,
            scale: 1,
            jit: true,
            frame_queue: true,
            resume: ResumeMode::Ask,
            library_tab: LibraryTab::All,
            window: None,
            extra: Hidden::default(),
            cli: Hidden::default(),
        }
    }
}

/// Every key this version writes.
const KNOWN_KEYS: [&str; 20] = [
    "picture",
    "screen",
    "ff_limit",
    "volume",
    "library_folders",
    "audio_device",
    "audio",
    "pacing",
    "autosave_frames",
    "keymap",
    "hotkeys",
    "gamepad",
    "gamepad_ports",
    "renderer",
    "scale",
    "jit",
    "frame_queue",
    "resume",
    "library_tab",
    "window",
];

impl Settings {
    /// `<config dir>/mango/settings.toml`.
    pub fn default_path() -> Option<PathBuf> {
        crate::prefs::config_path(crate::app::APP_DIR)
    }

    /// Load the file. Never fails: a missing file gives the defaults, a missing or malformed key
    /// gives that key's default, unknown keys are kept for [`Settings::save`]. A file that is not
    /// TOML at all is copied to `<name>.bad` and the defaults are used.
    pub fn load(path: &Path) -> Settings {
        let mut s = Settings::default();
        let Some(table) = crate::prefs::read(path) else { return s };
        macro_rules! field {
            ($f:ident) => {
                if let Some(v) = take(&table, stringify!($f)) {
                    s.$f = v;
                }
            };
        }
        field!(picture);
        field!(screen);
        field!(ff_limit);
        field!(volume);
        field!(library_folders);
        field!(audio_device);
        field!(audio);
        field!(pacing);
        field!(autosave_frames);
        field!(keymap);
        field!(hotkeys);
        field!(gamepad);
        field!(gamepad_ports);
        field!(renderer);
        field!(scale);
        field!(jit);
        field!(frame_queue);
        field!(resume);
        field!(library_tab);
        field!(window);
        s.volume = s.volume.min(10);
        s.autosave_frames = s.autosave_frames.max(1);
        if !SCALES.contains(&s.scale) {
            s.scale = 1;
        }
        // fill gaps (a hand-written file may name only some buttons)
        s.keymap = KeyBindings::from_keymap(&s.to_keymap());
        s.hotkeys = HotkeyBindings::from_hotkeys(&s.hotkeys.to_hotkeys());
        s.gamepad = PadBindings::from_padmap(&s.to_padmap());
        s.extra = Hidden(table);
        s
    }

    /// The values to write: the live ones, except that a setting still holding the value the
    /// command line gave it goes back to what the file had.
    fn persistable(&self) -> Settings {
        let mut out = self.clone();
        out.cli = Hidden(None);
        if let Some(c) = &self.cli.0 {
            macro_rules! keep {
                ($($f:ident),*) => { $( if out.$f == c.overlaid.$f { out.$f = c.original.$f.clone(); } )* };
            }
            keep!(picture, audio, library_folders, renderer, scale);
        }
        out
    }

    /// Write the file atomically (creating its folder). Unknown keys from the loaded file are
    /// kept; comments in it are not.
    pub fn save(&self, path: &Path) -> Result<()> {
        crate::prefs::write(path, crate::config::APP_NAME, &self.extra.0, &KNOWN_KEYS, &self.persistable())
    }

    /// Overlay `--window-scale`, `--renderer`, `--scale`, `--mute`, `--no-audio` and `--library`
    /// for this run only:
    /// [`Settings::save`] writes the file's own values for those settings back unless the player
    /// changed them on the Settings screen meanwhile.
    pub fn apply_cli(&mut self, cli: &Cli) {
        let original = match &self.cli.0 {
            Some(c) => c.original.clone(),
            None => self.clone(),
        };
        if let Some(n) = cli.window_scale {
            self.picture = PictureSize::Fixed(n.clamp(1, 10));
        }
        if let Some(r) = cli.renderer {
            self.renderer = r.kind();
        }
        if let Some(n) = cli.scale {
            self.scale = n.clamp(*SCALES.start(), *SCALES.end());
        }
        if cli.no_audio {
            self.audio = AudioMode::Off;
        } else if cli.mute {
            self.audio = AudioMode::Muted;
        }
        for d in &cli.library {
            if !self.library_folders.contains(d) {
                self.library_folders.push(d.clone());
            }
        }
        let mut overlaid = self.clone();
        overlaid.cli = Hidden(None);
        self.cli = Hidden(Some(Box::new(CliOverlay { original, overlaid })));
    }

    pub fn to_keymap(&self) -> KeyMap {
        self.keymap.to_keymap(default_keymap())
    }

    #[allow(clippy::wrong_self_convention)]
    pub fn from_keymap(&mut self, km: &KeyMap) {
        self.keymap = KeyBindings::from_keymap(km);
    }

    pub fn to_hotkeys(&self) -> HotkeyMap {
        self.hotkeys.to_hotkeys()
    }

    #[allow(clippy::wrong_self_convention)]
    pub fn from_hotkeys(&mut self, hk: &HotkeyMap) {
        self.hotkeys = HotkeyBindings::from_hotkeys(hk);
    }

    pub fn to_padmap(&self) -> PadMap {
        self.gamepad.to_padmap(default_padmap())
    }

    #[allow(clippy::wrong_self_convention)]
    pub fn from_padmap(&mut self, pm: &PadMap) {
        self.gamepad = PadBindings::from_padmap(pm);
    }

    /// What draws a game: the renderer and its scale.
    pub fn hardware(&self) -> crate::glue::Hardware {
        crate::glue::Hardware { renderer: self.renderer, scale: self.scale }
    }

    /// The pads' port assignment: four players, `gamepad_ports` first (an unreadable UUID is
    /// skipped), the rest in connection order.
    pub fn ports(&self) -> Ports {
        Ports::Assigned { count: crate::input::PORTS, ids: self.gamepad_ports.iter().filter_map(|t| parse_uuid(t)).collect() }
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::input::bit;
    use clap::Parser;
    use gilrs::Button;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mango-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn defaults() {
        let s = Settings::default();
        assert_eq!(s.picture, PictureSize::Largest);
        assert_eq!(s.screen, ScreenFit::Integer);
        assert_eq!(s.ff_limit, FfLimit::X2, "Tab toggles 2x");
        assert_eq!(s.volume, 10);
        assert!(s.library_folders.is_empty());
        assert_eq!(s.audio_device, None);
        assert_eq!(s.audio, AudioMode::On);
        assert_eq!(s.pacing, Pacing::AudioClocked);
        assert_eq!(s.autosave_frames, 60);
        assert_eq!(s.window, None);
        assert_eq!(s.keymap.0["A"], "X");
        assert_eq!(s.keymap.0["Z"], "A");
        assert_eq!(s.keymap.0["Y"], "S");
        assert_eq!(s.keymap.0["C_UP"], "I");
        assert_eq!(s.keymap.0["START"], "Enter");
        assert_eq!(s.gamepad.0["A"], "South");
        assert_eq!(s.gamepad.0["B"], "West");
        assert_eq!(s.hotkeys.fast_forward, "Tab");
        assert_eq!(s.hotkeys.keys["save_state"], "F5");
        assert_eq!(s.hotkeys.keys["load_state"], "F7");
        assert!(s.frame_queue, "the 2-field frame queue is on (docs/APP-NOTES.md)");
        assert_eq!(s.ports(), Ports::Assigned { count: 4, ids: vec![] }, "four players, in connection order");
        assert!(s.gamepad_ports.is_empty());
        assert_eq!((s.renderer, s.scale), (crate::glue::RendererKind::Gpu, 1), "the GPU at native 1x");
        assert!(s.jit);
    }

    #[test]
    fn ports_and_the_renderer_round_trip() {
        let d = temp_dir("ports");
        let p = d.join("settings.toml");
        let mut s = Settings::default();
        s.gamepad_ports = vec!["0123456789abcdef00010203040506ff".into(), "nope".into(), "01234567-89ab-cdef-0001-0203040506fe".into()];
        s.renderer = crate::glue::RendererKind::Software;
        s.scale = 3;
        s.jit = false;
        s.save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("renderer = \"software\""), "{text}");
        assert!(text.contains("scale = 3"), "{text}");
        let back = Settings::load(&p);
        assert_eq!(back, s);
        let Ports::Assigned { count, ids } = back.ports() else { panic!("assigned ports") };
        assert_eq!(count, 4);
        assert_eq!(ids.len(), 2, "the unreadable UUID is skipped");
        assert_eq!(ids[0][15], 0xFF);
        assert_eq!(ids[1][15], 0xFE);
        std::fs::write(&p, "renderer = \"gpu\"\nscale = 4\n").unwrap();
        assert_eq!(Settings::load(&p).hardware(), crate::glue::Hardware { renderer: crate::glue::RendererKind::Gpu, scale: 4 });
        std::fs::write(&p, "renderer = \"vulkan\"\nscale = 9\njit = 3\n").unwrap();
        let bad = Settings::load(&p);
        assert_eq!((bad.renderer, bad.scale, bad.jit), (crate::glue::RendererKind::Gpu, 1, true), "malformed values default");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn round_trip_in_temp_dir() {
        let d = temp_dir("rt");
        let p = d.join("sub").join("settings.toml");
        let mut s = Settings::default();
        s.picture = PictureSize::Fixed(3);
        s.screen = ScreenFit::Fill;
        s.ff_limit = FfLimit::Unlimited;
        s.volume = 7;
        s.library_folders = vec![PathBuf::from("C:/Games"), PathBuf::from("D:/roms")];
        s.audio_device = Some("Speakers (Realtek)".into());
        s.audio = AudioMode::Muted;
        s.pacing = Pacing::WallClock;
        s.autosave_frames = 600;
        s.window = Some((1024, 700));
        s.frame_queue = false;
        let mut km = default_keymap();
        km.rebind(bit("A"), Key::V);
        s.from_keymap(&km);
        let mut hk = HotkeyMap::default();
        hk.fast_forward = Key::Q;
        hk.keys.iter_mut().find(|(_, h)| *h == Hotkey::Reset).unwrap().0 = Key::F1;
        s.from_hotkeys(&hk);
        s.save(&p).unwrap();
        let back = Settings::load(&p);
        assert_eq!(back, s);
        assert_eq!(back.to_keymap(), km);
        assert_eq!(back.to_hotkeys().fast_forward, Key::Q);
        assert_eq!(back.to_hotkeys().key_for(Hotkey::Reset), Some(Key::F1));
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("picture = 3"), "{text}");
        assert!(text.contains("screen = \"fill\""), "{text}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn one_library_tab() {
        assert_eq!(LibraryTab::ALL.map(|t| t.label()), ["All"]);
        assert_eq!(LibraryTab::All.step(1), LibraryTab::All);
        assert_eq!(LibraryTab::All.system(), None);
    }

    #[test]
    fn largest_serialises_readably() {
        let d = temp_dir("readable");
        let p = d.join("s.toml");
        Settings::default().save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("picture = \"largest\""), "{text}");
        assert!(text.starts_with("# Mango settings."), "{text}");
        assert!(!text.contains("audio_device"), "None is omitted");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unknown_keys_survive_a_save() {
        let d = temp_dir("unknown");
        let p = d.join("settings.toml");
        std::fs::write(&p, "future_option = \"keep me\"\nvolume = 3\naudio_device = \"Old\"\n[future_table]\nx = 1\n").unwrap();
        let mut s = Settings::load(&p);
        assert_eq!(s.volume, 3);
        s.volume = 4;
        s.audio_device = None;
        s.save(&p).unwrap();
        let t: toml::Table = std::fs::read_to_string(&p).unwrap().parse().unwrap();
        assert_eq!(t["future_option"].as_str(), Some("keep me"));
        assert_eq!(t["future_table"]["x"].as_integer(), Some(1));
        assert_eq!(t["volume"].as_integer(), Some(4));
        assert!(t.get("audio_device").is_none(), "a cleared option does not linger");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_and_bad_keys_default() {
        let d = temp_dir("missing");
        let p = d.join("settings.toml");
        assert_eq!(Settings::load(&p), Settings::default(), "no file");
        std::fs::write(&p, "volume = 3\npicture = 99\nscreen = \"stretch\"\nautosave_frames = \"soon\"\n[keymap]\nA = \"V\"\n[gamepad]\nB = \"North\"\nSTART = \"Nonsense\"\n").unwrap();
        let s = Settings::load(&p);
        assert_eq!(s.volume, 3);
        assert_eq!(s.picture, PictureSize::Largest, "out of range");
        assert_eq!(s.screen, ScreenFit::Integer, "unknown variant");
        assert_eq!(s.autosave_frames, 60, "wrong type");
        let km = s.to_keymap();
        assert_eq!(km.key_for(bit("A")), Key::V);
        assert_eq!(km.key_for(bit("B")), Key::Z, "unnamed buttons keep their default");
        assert_eq!(s.keymap.0.len(), 16, "gaps are filled");
        let pm = s.to_padmap();
        assert_eq!(pm.button_for(bit("B")), Button::North);
        assert_eq!(pm.button_for(bit("START")), Button::Start, "a name that is no pad button keeps the default");
        assert_eq!(s.gamepad.0.len(), 16, "gaps are filled");
        std::fs::write(&p, "volume = 99\n").unwrap();
        assert_eq!(Settings::load(&p).volume, 10, "clamped");
        std::fs::write(&p, "this is [not toml").unwrap();
        assert_eq!(Settings::load(&p), Settings::default());
        assert!(d.join("settings.toml.bad").exists(), "unreadable file is kept");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn keymap_and_hotkey_conversions() {
        let mut s = Settings::default();
        assert_eq!(s.to_keymap(), default_keymap());
        assert_eq!(s.to_hotkeys(), HotkeyMap::default(), "defaults convert to the live defaults");
        assert_eq!(s.to_padmap(), default_padmap());
        let mut pm = default_padmap();
        pm.rebind(bit("A"), Button::North);
        s.from_padmap(&pm);
        assert_eq!(s.gamepad.0["A"], "North");
        assert_eq!(s.to_padmap(), pm);
        let mut hk = HotkeyMap::default();
        for (k, h) in hk.keys.iter_mut() {
            if *h == Hotkey::Reset {
                *k = Key::O;
            }
        }
        s.from_hotkeys(&hk);
        assert_eq!(s.hotkeys.keys["reset"], "O");
        let back = s.to_hotkeys();
        assert!(back.keys.contains(&(Key::Escape, Hotkey::Pause)), "Esc always pauses");
        assert!(back.keys.contains(&(Key::O, Hotkey::Reset)));
        s.hotkeys.keys.insert("screenshot".into(), "Nope".into());
        assert_eq!(s.to_hotkeys().key_for(Hotkey::Screenshot), Some(Key::F12));
    }

    #[test]
    fn cli_overlay_is_for_the_run_only() {
        let d = temp_dir("cli");
        let p = d.join("settings.toml");
        let mut s = Settings::default();
        s.picture = PictureSize::Fixed(2);
        s.library_folders = vec![PathBuf::from("C:/Games")];
        s.save(&p).unwrap();

        let cli = Cli::parse_from(["mango", "--window-scale", "3", "--renderer", "sw", "--scale", "2", "--mute", "--library", "E:/more"]);
        let mut s = Settings::load(&p);
        s.apply_cli(&cli);
        assert_eq!(s.picture, PictureSize::Fixed(3));
        assert_eq!(s.hardware(), crate::glue::Hardware { renderer: crate::glue::RendererKind::Software, scale: 2 });
        assert_eq!(s.audio, AudioMode::Muted);
        assert_eq!(s.library_folders, vec![PathBuf::from("C:/Games"), PathBuf::from("E:/more")]);

        s.volume = 5;
        s.save(&p).unwrap();
        let on_disk = Settings::load(&p);
        assert_eq!(on_disk.volume, 5);
        assert_eq!(on_disk.picture, PictureSize::Fixed(2));
        assert_eq!(on_disk.audio, AudioMode::On);
        assert_eq!((on_disk.renderer, on_disk.scale), (crate::glue::RendererKind::Gpu, 1), "the run's renderer is not saved");
        assert_eq!(on_disk.library_folders, vec![PathBuf::from("C:/Games")]);

        s.picture = PictureSize::Fixed(4);
        s.save(&p).unwrap();
        assert_eq!(Settings::load(&p).picture, PictureSize::Fixed(4));
        assert_eq!(Settings::load(&p).audio, AudioMode::On);

        let mut t = Settings::default();
        t.apply_cli(&Cli::parse_from(["mango", "--no-audio"]));
        assert_eq!(t.audio, AudioMode::Off);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn known_keys_cover_a_full_serialisation() {
        let mut s = Settings::default();
        s.audio_device = Some("x".into());
        s.window = Some((1, 2));
        let t = toml::Table::try_from(&s).unwrap();
        let mut keys: Vec<&str> = t.keys().map(String::as_str).collect();
        keys.sort();
        let mut known = KNOWN_KEYS.to_vec();
        known.sort();
        assert_eq!(keys, known);
    }
}
