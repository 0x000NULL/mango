//! How `mango_core` plugs into the generic frontend traits: [`Console`] (the machine with its
//! renderer, the host's four controllers, the picture, and the sound at `config::AUDIO_RATE`), the
//! slot trait through [`Machine`], and the library's [`GcPlatform`].
//!
//! The renderer is mango-gpu (wgpu) or mango-sw (the CPU reference), chosen by [`Hardware`]. With
//! no hardware adapter the GPU choice falls back to mango-sw, and [`Console::renderer_note`] says
//! why (the game window shows it). A change of renderer or scale in a running game goes through a
//! save state, which loads under either renderer with the same picture.
//!
//! The frame is the renderer's (the VI's size times the render scale: 640x480 at 1x, 1280x960 at
//! 2x). The game window stretches it to 4:3; everything else (slot pictures, thumbnails, the
//! library) works on a fixed 4:3 copy, 256x192 BGR555 as in every fruit, [`Console::picture`]:
//! each of its dots is the average of the frame's dots under it.
//!
//! Memory card A (a Memory Card 2043, 16 MB) is a raw image per region (`<data dir>/mango/cards/
//! <region>-A.raw`, [`card_path`]), never beside the disc; a save state never carries it, so
//! loading a slot never rolls a card back. Slot B stays empty.
//!
//! Save states: the core's raw state, compressed with lz4_flex. The body starts with a 4-byte
//! tag naming the compression ([`BODY_LZ4`], or [`BODY_RAW`] for none), so a later change of
//! compression still reads the slots written before it.
//!
//! Sound: the core's own output (`Gamecube::drain_audio`), 48 kHz stereo, as long as the emulated
//! time it covered, so the audio-clocked pacing follows the machine.

use crate::input::{Controllers, PORTS, PadIn};
use crate::library::{Art, Platform, RomInfo};
use crate::slots::{SlotFormat, Snapshot};
use anyhow::{Context, Result};
use mango_core::Gamecube;
use mango_core::card::{CARD_SIZE, CardImage};
use mango_core::si::Pad;
use std::path::{Path, PathBuf};

/// The fixed picture of the frontend (slots, library art, thumbnails): 4:3, the fruits' size.
pub const PIC_W: usize = 256;
pub const PIC_H: usize = 192;

/// The slot header's state version: mango-core's (`state::VERSION`). A slot from another version
/// is listed as such, not loaded.
pub const STATE_VERSION: u32 = mango_core::state::VERSION;

/// Mango's slot files: `MNGO`, [`STATE_VERSION`], a 256x192 BGR555 picture (the frame).
pub const MANGO_SLOTS: SlotFormat =
    SlotFormat { magic: *b"MNGO", core_version: STATE_VERSION, emulator: env!("CARGO_PKG_VERSION"), frame_w: PIC_W, frame_h: PIC_H };

/// Where a session that quits mid-game keeps its place (`<disc>.s9.state`): past the eight
/// slots, so the slot lists never show it.
pub const RESUME_SLOT: u8 = 9;

/// The library's only system tag.
pub const SYSTEM_GC: &str = "gc";

/// A slot body's first four bytes: the core's state compressed by lz4_flex's block format, its
/// raw length in front (`compress_prepend_size`).
pub const BODY_LZ4: [u8; 4] = *b"LZ4B";
/// A slot body's first four bytes: the core's state as it is.
pub const BODY_RAW: [u8; 4] = *b"RAW ";

/// The core's state as a slot body: [`BODY_LZ4`], then the compressed bytes.
pub fn pack_state(raw: &[u8]) -> Vec<u8> {
    let mut body = BODY_LZ4.to_vec();
    body.extend_from_slice(&lz4_flex::compress_prepend_size(raw));
    body
}

/// A slot body back to the core's state.
pub fn unpack_state(body: &[u8]) -> Result<Vec<u8>, String> {
    let (tag, rest) = body.split_at_checked(4).ok_or("the state body is too short")?;
    match <[u8; 4]>::try_from(tag).unwrap() {
        BODY_LZ4 => lz4_flex::decompress_size_prepended(rest).map_err(|e| format!("the state does not decompress: {e}")),
        BODY_RAW => Ok(rest.to_vec()),
        t => Err(format!("a state compressed as {:?}, which this build does not read", String::from_utf8_lossy(&t))),
    }
}

/// Which renderer draws (the settings file's `renderer = "gpu"` or `"software"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererKind {
    /// mango-gpu (wgpu), at the render scale.
    #[default]
    Gpu,
    /// mango-sw, the CPU reference, at 1x.
    Software,
}

/// The machine's drawing as a game starts (Settings › Screen): the renderer and the GPU's
/// render scale (1-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hardware {
    pub renderer: RendererKind,
    pub scale: u32,
}

impl Default for Hardware {
    /// The settings' defaults: the GPU at native 1x.
    fn default() -> Self {
        Hardware { renderer: RendererKind::Gpu, scale: 1 }
    }
}

/// The region a disc's game code names (YAGCD 18.3.1's letter): `USA`, `EUR` or `JPN`; anything
/// else (and a bare DOL) is treated as `USA`. Each region has its own cards, as consoles do.
pub fn region_name(letter: u8) -> &'static str {
    match letter {
        b'P' => "EUR",
        b'J' => "JPN",
        _ => "USA",
    }
}

/// Memory card A for `region` in `cards_dir`: `<region>-A.raw`.
pub fn card_path(cards_dir: &Path, region: &str) -> PathBuf {
    cards_dir.join(format!("{region}-A.raw"))
}

/// The console's SRAM, one battery-backed store for the whole console (YAGCD 10.5: the
/// language, sound mode, RTC bias and both slots' Flash IDs, which a format writes):
/// `sram.bin` in the folder above the cards (`<data>/mango`; 2026-10-19).
pub fn sram_path(card: &Path) -> PathBuf {
    let cards = card.parent().unwrap_or(Path::new("."));
    cards.parent().unwrap_or(cards).join("sram.bin")
}

/// The SRAM file's backup (the one before the last write).
pub fn sram_backup(path: &Path) -> PathBuf {
    path.with_extension("bin.bak")
}

/// The saved SRAM: the file, else its backup, when either is 64 bytes.
pub fn read_sram(path: &Path) -> Option<[u8; mango_core::exi::SRAM_SIZE]> {
    let read = |p: &Path| std::fs::read(p).ok().and_then(|d| d.try_into().ok());
    read(path).or_else(|| read(&sram_backup(path)))
}

/// 0RGB -> BGR555 (the top 5 of each 8 bits).
pub fn bgr555(p: u32) -> u16 {
    (((p >> 19) & 31) | ((p >> 11) & 31) << 5 | ((p >> 3) & 31) << 10) as u16
}

/// A game in the frontend: the machine, the image it plays, its renderer, the host's controllers
/// (re-applied after every reset and state load) and its last picture.
pub struct Console {
    pub gc: Gamecube,
    /// The disc (or DOL) image.
    pub image: PathBuf,
    /// The four controllers as the host holds them.
    ctl: Controllers,
    /// What was asked for, and what draws (the GPU may have fallen back).
    hw: Hardware,
    drawing: RendererKind,
    /// Why the GPU is not drawing, when it was asked for and is not.
    renderer_note: Option<String>,
    /// The CPU stopped (an instruction this build lacks): the machine runs no further.
    halted: Option<String>,
    /// Slot A's card was written since its file last took it (`take_card`).
    card_unsaved: bool,
    /// The last frame, 0RGB, `frame_w` x `frame_h`.
    frame: Vec<u32>,
    frame_w: usize,
    frame_h: usize,
    /// The core's sound, ready for `drain_audio`, and the CPU's cycle count when the machine
    /// (re)started.
    audio: Vec<[i16; 2]>,
    sound_from: u64,
}

impl Console {
    /// The machine as it is, drawing with whatever renderer it has (mango-sw from `boot`).
    pub fn new(gc: Gamecube, image: &Path) -> Console {
        let mut c = Console {
            sound_from: gc.cpu.cycles,
            gc,
            image: image.to_path_buf(),
            ctl: Controllers::default(),
            hw: Hardware { renderer: RendererKind::Software, scale: 1 },
            drawing: RendererKind::Software,
            renderer_note: None,
            halted: None,
            card_unsaved: false,
            frame: Vec::new(),
            frame_w: 0,
            frame_h: 0,
            audio: Vec::new(),
        };
        c.apply_ports();
        c.refresh_frame();
        c
    }

    /// Opens an image (`.iso`, `.gcm`, `.ciso`, one inside a `.zip`, or a `.dol`) and boots it
    /// with mango-sw drawing.
    pub fn open(image: &Path) -> Result<Console> {
        Ok(Console::new(mango_test::boot(image)?, image))
    }

    /// Opens and boots an image drawing with `hw` (a game session).
    pub fn open_with(image: &Path, hw: Hardware) -> Result<Console> {
        let mut c = Console::open(image)?;
        c.install(hw);
        c.refresh_frame();
        Ok(c)
    }

    /// Puts `hw`'s renderer behind the GPU (the machine just booted, or a state is about to be
    /// loaded over it). mango-sw when the GPU does not open, with the reason kept.
    fn install(&mut self, hw: Hardware) {
        self.hw = hw;
        self.renderer_note = None;
        if hw.renderer == RendererKind::Gpu {
            match mango_gpu::GpuRenderer::with_options(hw.scale.clamp(1, 4), mango_gpu::cache_dir().as_deref()) {
                Ok(r) => {
                    println!("GPU: {}", r.adapter());
                    if r.scale() < hw.scale {
                        self.renderer_note = Some(format!("This GPU draws up to {}x", r.max_scale()));
                    }
                    self.gc.bus.gx.renderer = Box::new(r);
                    self.drawing = RendererKind::Gpu;
                    return;
                }
                Err(e) => {
                    eprintln!("the GPU renderer did not open ({e}): the software renderer draws");
                    self.renderer_note = Some("No GPU: the software renderer draws".into());
                }
            }
        }
        mango_sw::install(&mut self.gc);
        self.drawing = RendererKind::Software;
    }

    /// Draw with `hw` from now on: the machine goes through a save state, so the game carries on
    /// where it was under the other renderer or scale.
    pub fn set_hardware(&mut self, hw: Hardware) {
        if hw == self.hw {
            return;
        }
        // A state the renderer cannot read back: keep drawing as before.
        let state = match self.gc.save_state() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("renderer change: the state could not be taken ({e}); drawing as before");
                return;
            }
        };
        self.install(hw);
        if let Err(e) = self.gc.load_state(&state) {
            eprintln!("renderer change: the state did not load ({e})");
        }
        self.apply_ports();
        self.refresh_frame();
    }

    pub fn drawing(&self) -> RendererKind {
        self.drawing
    }

    /// Why the GPU is not drawing although it was asked for.
    pub fn renderer_note(&self) -> Option<&str> {
        self.renderer_note.as_deref()
    }

    /// The CPU stopped: what it hit.
    pub fn halted(&self) -> Option<&str> {
        self.halted.as_deref()
    }

    /// Runs one field and takes its picture (nothing once the CPU has stopped).
    pub fn run_frame(&mut self) {
        if self.halted.is_none()
            && let Err(h) = self.gc.run_frame()
        {
            let why = format!("the CPU stopped at field {}: {h:x?}", self.gc.fields);
            eprintln!("{why}");
            self.halted = Some(why);
        }
        self.make_sound();
        self.refresh_frame();
    }

    /// A PAL machine (50 fields a second): the VI's format.
    pub fn pal(&self) -> bool {
        self.gc.bus.vi.format() == 1
    }

    /// Hands the host's controllers to the machine: a controller in each port that has one (port
    /// 1 always), with its buttons, sticks and triggers.
    fn apply_ports(&mut self) {
        for i in 0..PORTS {
            self.gc.bus.si.pads[i] = self.ctl.is_connected(i).then(|| to_pad(self.ctl.pads[i]));
        }
    }

    /// Controller 1 (the other ports stay as they are).
    pub fn set_input(&mut self, pad: PadIn) {
        self.ctl.pads[0] = pad;
        self.apply_ports();
    }

    /// All four controllers and which are plugged in (applied now: between fields).
    pub fn set_controllers(&mut self, c: Controllers) {
        self.ctl = c;
        self.apply_ports();
    }

    /// The four controllers as the host holds them.
    pub fn controllers(&self) -> Controllers {
        self.ctl
    }

    /// Each port's rumble motor (`Si::rumble`).
    pub fn rumble(&self) -> [bool; PORTS] {
        std::array::from_fn(|i| self.gc.bus.si.rumble(i))
    }

    /// Puts a card image into slot A.
    pub fn insert_card(&mut self, card: CardImage) {
        self.gc.bus.exi.insert_card(0, card);
    }

    /// Whether the game wrote slot A's card since the last call (the core's flag moves to
    /// `card_unsaved`, which only `take_card` clears): once a field, so the frontend knows when
    /// the last write was.
    pub fn poll_card(&mut self) -> bool {
        let Some(card) = self.gc.bus.exi.cards[0].as_mut() else { return false };
        let written = std::mem::take(&mut card.dirty);
        self.card_unsaved |= written;
        written
    }

    /// Slot A's image when the game wrote it since the last call.
    pub fn take_card(&mut self) -> Option<Vec<u8>> {
        self.poll_card();
        if !std::mem::take(&mut self.card_unsaved) {
            return None;
        }
        self.card()
    }

    /// Slot A's card was written and not yet taken.
    pub fn card_dirty(&self) -> bool {
        self.card_unsaved || self.gc.bus.exi.cards[0].as_ref().is_some_and(|c| c.dirty)
    }

    /// The SRAM as it stands.
    pub fn sram(&self) -> [u8; mango_core::exi::SRAM_SIZE] {
        self.gc.bus.exi.sram
    }

    /// Restore a saved SRAM (before the game reads it, at the start).
    pub fn set_sram(&mut self, sram: [u8; mango_core::exi::SRAM_SIZE]) {
        self.gc.bus.exi.sram = sram;
    }

    /// Slot A's image as it stands.
    pub fn card(&self) -> Option<Vec<u8>> {
        self.gc.bus.exi.cards[0].as_ref().map(|c| c.data.clone())
    }

    /// The renderer's picture.
    pub fn refresh_frame(&mut self) {
        let (w, h, rgba) = self.gc.renderer_frame();
        self.frame_w = w as usize;
        self.frame_h = h as usize;
        self.frame.clear();
        self.frame.extend(rgba.as_chunks::<4>().0.iter().map(|p| (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32));
    }

    /// Audio made since the last call, stereo frames at `config::AUDIO_RATE`, appended to `out`:
    /// exactly as many as the emulated time that passed.
    pub fn drain_audio(&mut self, out: &mut Vec<[i16; 2]>) {
        out.append(&mut self.audio);
    }

    /// The core's sound for the field just run (its rate is `config::AUDIO_RATE`).
    fn make_sound(&mut self) {
        const _: () = assert!(crate::config::AUDIO_RATE == mango_core::audio::RATE);
        self.gc.drain_audio(&mut self.audio);
    }

    /// The sound starts over with the machine (a reset, a state load; the core restarts its own).
    fn restart_sound(&mut self) {
        self.audio.clear();
        self.sound_from = self.gc.cpu.cycles;
    }

    /// Power cycle: the same disc booted afresh with the same renderer; the card (its contents and
    /// its dirty flag) and the host's controllers stay.
    pub fn reset(&mut self) -> Result<()> {
        let card = self.gc.bus.exi.cards[0].take();
        let sram = self.gc.bus.exi.sram;
        self.gc = mango_test::boot(&self.image)?;
        self.gc.bus.exi.sram = sram;
        let hw = self.hw;
        self.install(hw);
        if let Some(card) = card {
            self.gc.bus.exi.insert_card(0, card);
        }
        self.halted = None;
        self.restart_sound();
        self.apply_ports();
        self.refresh_frame();
        Ok(())
    }

    pub fn frame_count(&self) -> u64 {
        self.gc.fields
    }

    /// The machine as a slot body (`pack_state`); an error when the renderer cannot read its
    /// part back (nothing is saved then).
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        Ok(pack_state(&self.gc.save_state().map_err(|e| e.to_string())?))
    }

    /// Load a slot body (the machine is untouched on failure); the card, the SRAM (battery
    /// backed, as the card is kept) and the host's controllers stay, and the picture is the
    /// state's.
    pub fn load_state(&mut self, body: &[u8]) -> Result<(), String> {
        let raw = unpack_state(body)?;
        let sram = self.gc.bus.exi.sram;
        self.gc.load_state(&raw).map_err(|e| e.to_string())?;
        self.gc.bus.exi.sram = sram;
        self.halted = None;
        self.restart_sound();
        self.apply_ports();
        self.refresh_frame();
        Ok(())
    }

    /// The last frame as the console shows it: 0RGB, at its own size.
    pub fn frame(&self) -> (&[u32], usize, usize) {
        (&self.frame, self.frame_w, self.frame_h)
    }

    /// The frontend's picture: the frame filled into 256x192 (each dot the average of the
    /// frame's dots it covers), 0RGB.
    pub fn picture_0rgb(&self) -> Vec<u32> {
        fit_4_3(&self.frame, self.frame_w, self.frame_h)
    }

    /// The frontend's picture as BGR555 (slot files).
    pub fn picture(&self) -> Vec<u16> {
        self.picture_0rgb().into_iter().map(bgr555).collect()
    }

    /// The frontend's picture as packed RGB8 (the launcher's slot `.png`, title captures).
    pub fn picture_rgb(&self) -> Vec<u8> {
        self.picture_0rgb().into_iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect()
    }

    /// The disc's six-character ID (`GALE01`), empty for a bare DOL.
    pub fn code(&self) -> String {
        match &self.gc.bus.di.disc {
            Some(d) => d.header.id(),
            None => String::new(),
        }
    }

    /// The disc's region (`region_name`).
    pub fn region(&self) -> &'static str {
        region_name(self.gc.bus.di.disc.as_ref().map(|d| d.header.region()).unwrap_or(b'E'))
    }

    /// The name in the disc header, empty for a bare DOL.
    pub fn header_name(&self) -> String {
        self.gc.bus.di.disc.as_ref().map(|d| d.header.name.trim().to_string()).unwrap_or_default()
    }
}

/// A host controller as the SI's: the sticks about 128 (YAGCD 9.2.2's ~32..128..~224, so the
/// host's +-96 reach), y up, and the analog triggers.
pub fn to_pad(p: PadIn) -> Pad {
    let axis = |v: i8| (128 + v as i32).clamp(0, 255) as u8;
    Pad {
        buttons: p.buttons & crate::input::PAD_BITS,
        stick: (axis(p.stick.0), axis(p.stick.1)),
        c_stick: (axis(p.c_stick.0), axis(p.c_stick.1)),
        triggers: p.triggers,
    }
}

/// `fw` x `fh` 0RGB -> 256x192 0RGB, each dot the box average of the source dots under it.
pub fn fit_4_3(src: &[u32], fw: usize, fh: usize) -> Vec<u32> {
    let mut out = vec![0u32; PIC_W * PIC_H];
    if fw == 0 || fh == 0 || src.len() < fw * fh {
        return out;
    }
    for y in 0..PIC_H {
        let (y0, y1) = (y * fh / PIC_H, ((y + 1) * fh / PIC_H).max(y * fh / PIC_H + 1));
        for x in 0..PIC_W {
            let (x0, x1) = (x * fw / PIC_W, ((x + 1) * fw / PIC_W).max(x * fw / PIC_W + 1));
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1.min(fh) {
                for &p in &src[sy * fw + x0..sy * fw + x1.min(fw)] {
                    r += p >> 16 & 0xFF;
                    g += p >> 8 & 0xFF;
                    b += p & 0xFF;
                    n += 1;
                }
            }
            let n = n.max(1);
            out[y * PIC_W + x] = ((r + n / 2) / n) << 16 | ((g + n / 2) / n) << 8 | ((b + n / 2) / n);
        }
    }
    out
}

/// A running machine as the generic slot code sees it (the trait is foreign, so a local wrapper
/// carries the impl). `Snapshot::save_state` takes `&self` and the core's needs `&mut` (pending
/// copies land first), so a machine about to be saved takes its state up front
/// ([`Machine::saving`]).
pub struct Machine<'a> {
    pub c: &'a mut Console,
    body: Option<Vec<u8>>,
    /// The picture as BGR555, made when `Snapshot::picture` first asks for it.
    picture: std::cell::OnceCell<Vec<u16>>,
}

impl<'a> Machine<'a> {
    /// A machine to load a slot into.
    pub fn new(c: &'a mut Console) -> Self {
        Machine { c, body: None, picture: std::cell::OnceCell::new() }
    }

    /// A machine to save: its state taken now. An error when it cannot be (`Console::save_state`),
    /// before anything is written.
    pub fn saving(c: &'a mut Console) -> Result<Self, String> {
        let body = Some(c.save_state()?);
        Ok(Machine { c, body, picture: std::cell::OnceCell::new() })
    }
}

impl Snapshot for Machine<'_> {
    fn save_state(&self) -> Vec<u8> {
        self.body.clone().expect("a machine saved through Machine::saving")
    }
    fn load_state(&mut self, body: &[u8]) -> Result<(), String> {
        self.c.load_state(body)
    }
    fn frame_count(&self) -> u64 {
        self.c.frame_count()
    }
    fn picture(&self) -> &[u16] {
        self.picture.get_or_init(|| self.c.picture())
    }
    /// The slot's `.png` for the Fruit Basket launcher: the 4:3 picture.
    fn picture_rgb(&self) -> Option<Vec<u8>> {
        Some(self.c.picture_rgb())
    }
}

/// A card file into a card: a missing file is a blank card; one of the wrong size is refused
/// (a blank card goes in, and the file is left alone until the game writes the card).
pub fn read_card(path: &Path) -> CardImage {
    match std::fs::read(path) {
        Ok(data) => match CardImage::from_bytes(data) {
            Some(card) => card,
            None => {
                eprintln!("warning: {} is not a {CARD_SIZE}-byte card image; a blank card is in slot A", path.display());
                CardImage::blank()
            }
        },
        Err(_) => CardImage::blank(),
    }
}

/// The slots of `disc`.
pub fn scan_slots(disc: &Path) -> crate::slots::SlotSet {
    MANGO_SLOTS.scan(disc)
}

/// The system on a case's label.
pub fn system_tag() -> &'static str {
    "GC"
}

/// Fields a title capture runs (20 s of game time: past the logos most discs open with).
pub const CAPTURE_FRAMES: u32 = 1200;

/// The library's view of the GameCube: `.iso`, `.gcm`, `.ciso` and `.zip` disc images, the
/// header's ID and name, slot pictures, and title captures run headless under mango-sw for
/// `capture_frames` fields ([`CAPTURE_FRAMES`]).
pub struct GcPlatform {
    pub capture_frames: u32,
}

impl Default for GcPlatform {
    fn default() -> Self {
        GcPlatform { capture_frames: CAPTURE_FRAMES }
    }
}

/// A 256x192 BGR555 picture as art.
pub fn art_from_frame(fb: &[u16]) -> Art {
    Art::new(PIC_W, PIC_H, crate::pixels::bgr555_frame_rgb(&fb[..PIC_W * PIC_H]))
}

impl Platform for GcPlatform {
    fn extensions(&self) -> &'static [&'static str] {
        &["iso", "gcm", "ciso", "zip"]
    }

    fn probe(&self, path: &Path) -> RomInfo {
        self.probe_system(path).0
    }

    /// The disc's header, tagged [`SYSTEM_GC`]; an image that does not open as a GameCube disc
    /// has no tag.
    fn probe_system(&self, path: &Path) -> (RomInfo, String) {
        let rom_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        match mango_test::open_image(path) {
            Ok(mango_test::Image::Disc(d)) => {
                let info = RomInfo {
                    rom_len,
                    code: d.header.id(),
                    version: d.header.version,
                    save: "card".into(),
                    header_title: d.header.name.trim().to_string(),
                    unreadable: None,
                };
                (info, SYSTEM_GC.to_string())
            }
            Ok(mango_test::Image::Dol(_)) => {
                (RomInfo { rom_len, unreadable: Some("a DOL, not a disc".into()), ..RomInfo::default() }, String::new())
            }
            Err(e) => (RomInfo { rom_len, unreadable: Some(format!("{e:#}")), ..RomInfo::default() }, String::new()),
        }
    }

    fn slot_art(&self, rom: &Path) -> Option<Art> {
        MANGO_SLOTS.scan(rom).latest().map(|m| art_from_frame(&m.frame_full[..]))
    }

    /// Run `rom` for `capture_frames` under mango-sw and write the picture to `out` (temp file +
    /// rename).
    fn capture_title(&self, rom: &Path, out: &Path) -> Result<Art> {
        let mut c = Console::open(rom)?;
        for _ in 0..self.capture_frames {
            if c.gc.run_frame().is_err() {
                break;
            }
        }
        c.refresh_frame();
        let rgb = c.picture_rgb();
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = out.with_extension("png.tmp");
        std::fs::write(&tmp, crate::slots::encode_png(PIC_W, PIC_H, &rgb)?).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, out).with_context(|| format!("renaming {}", tmp.display()))?;
        Ok(Art::new(PIC_W, PIC_H, rgb))
    }
}

/// The library's save id for a disc: every game saves to the memory card.
pub fn save_name(save: &str) -> &'static str {
    match save {
        "card" => "Memory Card",
        _ => "no save",
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::library::capture::read_png;
    use crate::library::scan::scan_collect;
    use crate::slots::slot_path;
    use std::fs;

    /// Mango's own "hello world" disc (tests/roms, MIT): it prints on the TV. Its header names
    /// it "Mango test program: hello" (ID MNGE01).
    pub const HELLO: &[u8] = include_bytes!("../../tests/roms/bin/hello.iso");

    pub fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mango-frontend-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// `hello.iso` written as `<dir>/<name>`.
    pub fn hello_in(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, HELLO).unwrap();
        p
    }

    /// A console on the hello disc under mango-sw.
    pub fn console() -> Console {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = temp_dir(&format!("console-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        Console::open(&hello_in(&dir, "hello.iso")).unwrap()
    }

    /// What a game's save leaves on the card: a page written (the EXI path is the core's own
    /// tests'; here the bytes go in directly).
    pub fn write_card(c: &mut Console, at: usize, byte: u8) {
        let card = c.gc.bus.exi.cards[0].get_or_insert_with(CardImage::blank);
        card.data[at..at + 128].fill(byte);
        card.dirty = true;
    }

    #[test]
    fn hello_draws_a_picture() {
        let mut c = console();
        for _ in 0..60 {
            c.run_frame();
        }
        assert!(c.halted().is_none());
        let (f, w, h) = c.frame();
        assert!(w >= 320 && h >= 240, "{w}x{h}");
        let distinct: std::collections::HashSet<u32> = f.iter().copied().collect();
        assert!(distinct.len() > 1, "the text is on screen");
        assert_eq!(c.picture_0rgb().len(), PIC_W * PIC_H);
    }

    #[test]
    fn fit_4_3_averages_and_fills() {
        // 512x240: pairs across average, lines double up
        let src: Vec<u32> = (0..512 * 240).map(|i| if i % 2 == 0 { 0xFF0000 } else { 0x000000 }).collect();
        let out = fit_4_3(&src, 512, 240);
        assert_eq!(out.len(), 256 * 192);
        assert_eq!(out[0], 0x800000, "two dots, one red one black");
        let one = fit_4_3(&[0x123456], 1, 1);
        assert!(one.iter().all(|&p| p == 0x123456), "a single dot fills the picture");
        assert!(fit_4_3(&[], 0, 0).iter().all(|&p| p == 0));
    }

    #[test]
    fn probes_good_and_broken_images() {
        let dir = temp_dir("probe");
        hello_in(&dir, "Hello Test (World).iso");
        fs::write(dir.join("Tiny.gcm"), [0u8; 16]).unwrap();
        fs::write(dir.join("notes.txt"), "not a game").unwrap();
        let got = scan_collect(std::slice::from_ref(&dir), &[], &GcPlatform::default());
        assert_eq!(got.len(), 2, "{got:?}");
        let good = got.iter().find(|e| e.title == "Hello Test").expect("the hello disc");
        assert_eq!((good.subtitle.as_str(), good.save.as_str()), ("World", "card"));
        assert_eq!(good.code.len(), 6, "the six-character ID: {}", good.code);
        assert!(got.iter().find(|e| e.path.ends_with("Tiny.gcm")).unwrap().unreadable.is_some());
        assert_eq!(GcPlatform::default().probe_system(&dir.join("Tiny.gcm")).1, "", "an unreadable image has no tag");
        assert_eq!(GcPlatform::default().probe_system(&dir.join("Hello Test (World).iso")).1, "gc");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_bodies_name_their_compression() {
        let raw: Vec<u8> = (0..100_000u32).map(|i| (i / 1000) as u8).collect();
        let body = pack_state(&raw);
        assert_eq!(&body[..4], b"LZ4B");
        assert!(body.len() < raw.len() / 10, "{} bytes", body.len());
        assert_eq!(unpack_state(&body).unwrap(), raw);
        let mut plain = BODY_RAW.to_vec();
        plain.extend_from_slice(&raw);
        assert_eq!(unpack_state(&plain).unwrap(), raw, "an uncompressed body reads too");
        assert!(unpack_state(b"ZSTD....").unwrap_err().contains("ZSTD"));
        assert!(unpack_state(b"LZ").is_err());
    }

    #[test]
    fn slots_round_trip_a_real_machine_and_keep_the_card() {
        use crate::slots::SlotError;
        let rom = temp_dir("slots-rt").join("game.iso");
        let mut c = console();
        for _ in 0..3 {
            c.run_frame();
        }
        let frame = c.frame_count();
        let meta = MANGO_SLOTS.save(&Machine::saving(&mut c).unwrap(), &rom, 2, 458).unwrap();
        assert_eq!((meta.slot, meta.frame, meta.play_secs), (2, frame, 458));
        assert!(meta.broken.is_none());
        assert_eq!(meta.frame_full, c.picture(), "the thumbnail is the frame, 4:3, in BGR555");
        let pic = read_png(&rom.with_file_name("game.s2.png")).expect("slot picture");
        assert_eq!((pic.w, pic.h), (PIC_W, PIC_H));
        assert_eq!(pic.rgb, c.picture_rgb());
        let file = fs::read(slot_path(&rom, 2)).unwrap();
        assert_eq!(&file[..4], b"MNGO", "the slot magic");
        assert!(file.len() < 4 << 20, "compressed: {} bytes", file.len());
        // a card written after the state survives loading it
        write_card(&mut c, 0x4000, 7);
        for _ in 0..5 {
            c.run_frame();
        }
        let m2 = MANGO_SLOTS.load(&mut Machine::new(&mut c), &rom, 2).unwrap();
        assert_eq!((c.frame_count(), m2.frame), (frame, frame));
        assert_eq!(c.card().unwrap()[0x4000], 7, "the live card stays");
        // a future state version is listed, not loaded
        let body = c.save_state().unwrap();
        let mut bytes = MANGO_SLOTS.encode(10, 0, 1, &vec![0u16; PIC_W * PIC_H], &body);
        bytes[32..36].copy_from_slice(&(STATE_VERSION + 1).to_le_bytes());
        fs::write(slot_path(&rom, 3), &bytes).unwrap();
        assert!(MANGO_SLOTS.read_meta(&rom, 3).unwrap().broken.unwrap().contains("state format"));
        fs::write(slot_path(&rom, 4), b"nonsense").unwrap();
        assert!(matches!(MANGO_SLOTS.load(&mut Machine::new(&mut c), &rom, 4), Err(SlotError::Corrupt(_))));
    }

    #[test]
    fn the_controllers_and_the_card_survive_reset_and_load() {
        let mut c = console();
        let pad = PadIn { buttons: crate::input::A, stick: (10, -20), c_stick: (0, 30), triggers: (40, 0) };
        c.set_input(pad);
        c.run_frame();
        let s = c.save_state().unwrap();
        c.gc.bus.si.pads[0] = None;
        c.load_state(&s).unwrap();
        assert_eq!(c.gc.bus.si.pads[0], Some(to_pad(pad)), "the controller as the host holds it");
        write_card(&mut c, 0x2000, 9);
        c.reset().unwrap();
        assert_eq!(c.frame_count(), 0, "a fresh boot");
        assert_eq!(c.gc.bus.si.pads[0].map(|p| p.buttons), Some(crate::input::A));
        assert_eq!(c.card().unwrap()[0x2000], 9, "the card stays across a power cycle");
        assert!(c.card_dirty(), "and is still owed to its file");
        assert!(c.poll_card(), "written since the last poll");
        assert!(!c.poll_card() && c.card_dirty(), "a poll does not take it");
        assert_eq!(c.take_card().map(|d| d[0x2000]), Some(9));
        assert_eq!(c.take_card(), None, "taken once");
        assert!(!c.card_dirty());
    }

    #[test]
    fn pads_follow_the_plugs() {
        let mut c = console();
        assert!(c.gc.bus.si.pads[0].is_some() && c.gc.bus.si.pads[1].is_none(), "port 1 always has one");
        let mut ctl = Controllers { connected: 0b0101, ..Controllers::default() };
        ctl.pads[2] = PadIn { buttons: crate::input::START | crate::input::C_UP, stick: (-96, 96), ..PadIn::default() };
        c.set_controllers(ctl);
        let p = c.gc.bus.si.pads[2].expect("port 3 plugged in");
        assert_eq!(p.buttons, crate::input::START, "the C buttons are the host's, not the pad's");
        assert_eq!(p.stick, (32, 224), "YAGCD's ~32..~224, y up");
        assert!(c.gc.bus.si.pads[1].is_none() && c.gc.bus.si.pads[3].is_none());
        c.set_controllers(Controllers::default());
        assert!(c.gc.bus.si.pads[2].is_none(), "unplugged");
    }

    #[test]
    fn audio_has_the_emulated_length() {
        let mut c = console();
        let mut out = Vec::new();
        for _ in 0..60 {
            c.run_frame();
            c.drain_audio(&mut out);
        }
        let want = (c.gc.cpu.cycles - c.sound_from) as f64 / mango_core::audio::CYCLES_PER_FRAME as f64;
        assert!((out.len() as f64 - want).abs() <= 1.0, "{} vs {want}", out.len());
        assert!((out.len() as f64 / 48_000.0 - 1.0).abs() < 0.02, "a second for 60 fields: {}", out.len());
    }

    #[test]
    fn cards_are_per_region_and_bad_files_stay() {
        let d = Path::new("D:/cards");
        assert_eq!(card_path(d, region_name(b'E')), PathBuf::from("D:/cards/USA-A.raw"));
        assert_eq!(card_path(d, region_name(b'P')), PathBuf::from("D:/cards/EUR-A.raw"));
        assert_eq!(card_path(d, region_name(b'J')), PathBuf::from("D:/cards/JPN-A.raw"));
        let dir = temp_dir("cards");
        assert_eq!(read_card(&dir.join("none.raw")).data.len(), CARD_SIZE, "no file: a blank card");
        fs::write(dir.join("short.raw"), [1u8; 100]).unwrap();
        assert!(read_card(&dir.join("short.raw")).data.iter().all(|&b| b == 0xFF), "a bad file: a blank card");
        assert_eq!(fs::read(dir.join("short.raw")).unwrap().len(), 100, "and the file is left alone");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn colours_and_names() {
        assert_eq!(bgr555(0xFF0000), 0x001F);
        assert_eq!(bgr555(0x0000FF), 0x7C00);
        assert_eq!((save_name("card"), save_name("")), ("Memory Card", "no save"));
    }

    #[test]
    fn slot_format_is_mngo_and_resume_is_slot_9() {
        assert_eq!(&MANGO_SLOTS.magic, b"MNGO");
        assert_eq!((MANGO_SLOTS.frame_w, MANGO_SLOTS.frame_h), (256, 192));
        assert!(RESUME_SLOT as usize > crate::slots::SLOTS, "outside the eight slots");
        let p = slot_path(Path::new("C:/Games/Super Smash Bros. Melee (USA).iso"), RESUME_SLOT);
        assert_eq!(p, PathBuf::from("C:/Games/Super Smash Bros. Melee (USA).s9.state"));
    }

    #[test]
    fn title_capture_and_cover_are_named_by_the_stem() {
        let dir = temp_dir("capture");
        let rom = hello_in(&dir, "Hello Test (World).iso");
        let captures = dir.join("cache").join("captures");
        let capture = captures.join("title.png");
        let art = GcPlatform { capture_frames: 30 }.capture_title(&rom, &capture).expect("title capture");
        assert_eq!((art.w, art.h), (PIC_W, PIC_H));
        crate::library::capture::write_cover(&captures, &rom, &capture);
        assert!(crate::library::capture::cover_path(&captures, &rom).is_file(), "the cover");
        let _ = fs::remove_dir_all(&dir);
    }
}
