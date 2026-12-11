//! Mango's C ABI for the Fruit Basket mobile apps: `fb_mango_*`, as specified by fruit-basket-ios
//! `docs/CORE-ABI.md` (v1.6) and this repo's `docs/ffi-v1.7.md`.
//!
//! Every call of v1.0 and v1.1, v1.3's `FbFile`, `create_disc`, `set_disc`, `disc_id`, `set_pad`,
//! `set_axes`, `pad_analog`, `rumble` and `card_*`, and all of v1.7: the renderer, its scale,
//! status and note, the cache directory, suspend, the JIT, `game_id`, `title`, `region` and
//! `probe`.
//!
//! This crate is an rlib; each app's one native library links it. Never add frontend
//! dependencies here, or any crate that compiles C: it must build for aarch64-apple-ios(-sim) and
//! aarch64-linux-android, into the apps' one libfbcore.a (v1.7 rule (l)). iOS builds link no JIT
//! (`mango-jit` is not a dependency there).
//!
//! The renderer note carries the driver's own words after a fallback (rule (b)): the last error
//! lines wgpu and naga log, at most 2 KiB. mango-ffi installs a `log` logger for that at the first
//! GPU open; when the app's library has installed its own, the note has no driver lines.
//!
//! Every function accepts a NULL core and returns an error or zero. No panic crosses the
//! boundary: each body runs under `catch_unwind`, and a panic poisons the core, so every later
//! call returns `FB_ERR_PANIC` or zero until `fb_mango_destroy`.
//!
//! The GPU opens at the first `run_frame` (or the first after `set_renderer`), never at create
//! (rule (b)). From `fb_mango_suspend` until the next `run_frame` no call touches the GPU (rule
//! (j)): saves and loads use the copy suspend took, and the picture is read from CPU memory.
//!
//! # Safety
//!
//! The functions are `unsafe` because they take raw pointers. Every pointer must be NULL or valid
//! for the documented length for the duration of the call; a core must come from
//! `fb_mango_create` or `fb_mango_create_disc`, not yet destroyed, and be used from one thread at
//! a time. A state buffer goes back through `fb_mango_buffer_free` with the length it was
//! returned with. A disc's `FbFile` `ctx` and `read` must stay valid until `destroy`.

#![allow(clippy::missing_safety_doc)] // the shared contract above covers every function

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;

use mango_core::boot::{BootError, CPU_CLOCK};
use mango_core::card::{CARD_SIZE, CardImage};
use mango_core::disc::{Disc, DiscError, ReaderSource};
use mango_core::exi::SRAM_SIZE;
use mango_core::si::Pad;
use mango_core::{Engine, Gamecube};
use mango_gpu::{Backends, DeviceLoss, GpuRenderer};

pub const ABI_VERSION: u32 = 1;
/// The minor CORE-ABI version: the newest revision whose calls the core carries (v1.7 in part:
/// the crate docs list what this slice has).
pub const ABI_MINOR: u32 = 7;
/// What `fb_mango_audio_read` produces.
pub const SAMPLE_RATE: u32 = mango_core::audio::RATE;
/// The audio ring keeps at most this many stereo frames (200 ms); older ones are dropped.
pub const AUDIO_CAP: usize = SAMPLE_RATE as usize / 5;
/// The base picture (PAL: 640 x 576) and the largest render scale.
pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 480;
pub const PAL_HEIGHT: u32 = 576;
pub const MAX_SCALE: u32 = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FbStatus {
    Ok = 0,
    ErrArg = 1,
    ErrRom = 2,
    ErrBios = 3,
    ErrState = 4,
    ErrSave = 5,
    ErrPanic = 6,
    /// v1.8's code, adopted by v1.7: an image that is truncated or cannot be read.
    ErrIo = 7,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FbInfo {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub sample_rate: u32,
    pub ports: u32,
}

/// CORE-ABI v1.1 `FbDisplayFlags`, and v1.3's `FB_DISPLAY_ASPECT_4_3`.
pub const FB_DISPLAY_VARIABLE_SIZE: u32 = 1 << 0;
pub const FB_DISPLAY_ASPECT_4_3: u32 = 1 << 1;

/// CORE-ABI v1.1 `FbDisplay`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FbDisplay {
    pub base_width: u32,
    pub base_height: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub tv_par_num: u32,
    pub tv_par_den: u32,
    pub flags: u32,
}

/// CORE-ABI v1.3 `FbFile`: one file of a disc image, read through the app's callback.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FbFile {
    /// UTF-8 file name without directories (Mango goes by content, never by name).
    pub name: *const c_char,
    /// Bytes.
    pub size: u64,
    /// The app's handle.
    pub ctx: *mut c_void,
    /// Reads `len` bytes at `offset` into `buf`; returns the bytes read (fewer only at the end
    /// of the file), or a negative value on an I/O error.
    pub read: Option<ReadFn>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FbFile>() == 32);

pub type ReadFn = unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize) -> i64;

/// v1.7 `FbMangoRenderer`.
pub const FB_MANGO_RENDERER_AUTO: u32 = 0;
pub const FB_MANGO_RENDERER_SOFTWARE: u32 = 1;
pub const FB_MANGO_RENDERER_VULKAN: u32 = 2;
pub const FB_MANGO_RENDERER_METAL: u32 = 3;
pub const FB_MANGO_RENDERER_GL: u32 = 4;

/// v1.7 `FbMangoRendererStatus`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FbMangoRendererStatus {
    pub asked: u32,
    pub active: u32,
    pub fell_back: u32,
    pub scale: u32,
    pub asked_scale: u32,
    pub max_scale: u32,
}

/// v1.3 `FbPadKind`: any kind but NONE plugs in a standard controller.
pub const FB_PAD_NONE: u32 = 0;
pub const FB_PAD_DIGITAL: u32 = 1;
pub const FB_PAD_DUALSHOCK: u32 = 2;

/// v1.7 `FbMangoRegion` (rule (k)).
pub const FB_MANGO_REGION_USA: u32 = 0;
pub const FB_MANGO_REGION_EUR: u32 = 1;
pub const FB_MANGO_REGION_JPN: u32 = 2;

/// The input mask's bits (CORE-ABI's one layout) that Mango reads, rule (d).
pub mod mask {
    pub const A: u32 = 1 << 0;
    pub const B: u32 = 1 << 1;
    pub const START: u32 = 1 << 3;
    pub const RIGHT: u32 = 1 << 4;
    pub const LEFT: u32 = 1 << 5;
    pub const UP: u32 = 1 << 6;
    pub const DOWN: u32 = 1 << 7;
    pub const R: u32 = 1 << 8;
    pub const X: u32 = 1 << 10;
    pub const Y: u32 = 1 << 11;
    pub const L2: u32 = 1 << 12;
    pub const R2: u32 = 1 << 13;
}

/// The pad's own bits (YAGCD 9.2.2, `si::Pad::buttons`).
mod pad {
    pub const LEFT: u16 = 1 << 0;
    pub const RIGHT: u16 = 1 << 1;
    pub const DOWN: u16 = 1 << 2;
    pub const UP: u16 = 1 << 3;
    pub const Z: u16 = 1 << 4;
    pub const R: u16 = 1 << 5;
    pub const L: u16 = 1 << 6;
    pub const A: u16 = 1 << 8;
    pub const B: u16 = 1 << 9;
    pub const X: u16 = 1 << 10;
    pub const Y: u16 = 1 << 11;
    pub const START: u16 = 1 << 12;
}

/// A port as the app holds it, as the pad reports it: rule (d)'s table, by position (the app's
/// south button is the pad's A), the sticks 0..255 with 128 at rest and up the larger, each
/// trigger's travel the larger of its axis and full when its bit is set, its click the bit.
pub fn to_pad(m: u32, axes: &[i16; 6]) -> Pad {
    const MAP: [(u32, u16); 12] = [
        (mask::B, pad::A),
        (mask::Y, pad::B),
        (mask::A, pad::X),
        (mask::X, pad::Y),
        (mask::START, pad::START),
        (mask::RIGHT, pad::RIGHT),
        (mask::LEFT, pad::LEFT),
        (mask::UP, pad::UP),
        (mask::DOWN, pad::DOWN),
        (mask::R, pad::Z),
        (mask::L2, pad::L),
        (mask::R2, pad::R),
    ];
    let buttons = MAP.iter().filter(|(bit, _)| m & bit != 0).fold(0, |b, (_, p)| b | p);
    let x = |v: i16| ((v as i32 + 32768) >> 8) as u8;
    let y = |v: i16| ((32768 - v as i32) >> 8).min(255) as u8;
    let trigger = |v: i16, bit: u32| if m & bit != 0 { 255 } else { (v.max(0) >> 7) as u8 };
    Pad {
        buttons,
        stick: (x(axes[0]), y(axes[1])),
        c_stick: (x(axes[2]), y(axes[3])),
        triggers: (trigger(axes[4], mask::L2), trigger(axes[5], mask::R2)),
    }
}

/// FNV-1a 64 (the apps' goldens, and a DOL's `game_id`).
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// The region of a game code's fourth letter (rule (k)): E USA, J JPN, P and U EUR; any other,
/// and a DOL, USA.
pub fn region_of(letter: u8) -> u32 {
    match letter {
        b'J' => FB_MANGO_REGION_JPN,
        b'P' | b'U' => FB_MANGO_REGION_EUR,
        _ => FB_MANGO_REGION_USA,
    }
}

/// The driver's last error lines (rule (b)): what wgpu and naga log at error level, the newest
/// kept, at most `DRIVER_LOG_CAP` bytes. Shared by every core in the process.
static DRIVER_LOG: Mutex<String> = Mutex::new(String::new());
pub const DRIVER_LOG_CAP: usize = 2048;

struct DriverLog;

impl log::Log for DriverLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Error && (m.target().starts_with("wgpu") || m.target().starts_with("naga"))
    }

    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            keep_driver_line(&r.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn keep_driver_line(line: &str) {
    let mut s = DRIVER_LOG.lock().unwrap_or_else(|e| e.into_inner());
    s.push_str(line.trim_end());
    s.push('\n');
    if s.len() > DRIVER_LOG_CAP {
        let mut cut = s.len() - DRIVER_LOG_CAP;
        while !s.is_char_boundary(cut) {
            cut += 1;
        }
        s.drain(..cut);
    }
}

/// Installs the driver-line logger once (nothing when the app has its own) and forgets the lines
/// kept so far: called as a GPU opens.
fn listen_to_the_driver() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    static LOGGER: DriverLog = DriverLog;
    ONCE.call_once(|| {
        if log::set_logger(&LOGGER).is_ok() {
            log::set_max_level(log::LevelFilter::Error);
        }
    });
    DRIVER_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn driver_lines() -> String {
    DRIVER_LOG.lock().unwrap_or_else(|e| e.into_inner()).trim_end().replace('\n', " / ")
}

/// An `FbFile` as a seekable reader. A failed read is an I/O error to the disc reader (a disc
/// error to the game); it never panics.
#[derive(Clone, Copy)]
struct CallbackReader {
    ctx: *mut c_void,
    read: ReadFn,
    size: u64,
    pos: u64,
}

// SAFETY: the core is driven from one thread at a time (CORE-ABI), and the callback is only
// called from inside an fb_mango_ call, on the thread that made it; the app keeps ctx valid
// while the core holds the disc. `Send` is only needed because `DiscSource` requires it.
unsafe impl Send for CallbackReader {}

impl Read for CallbackReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = buf.len().min(self.size.saturating_sub(self.pos) as usize);
        if len == 0 {
            return Ok(0);
        }
        let n = unsafe { (self.read)(self.ctx, self.pos, buf.as_mut_ptr(), len) };
        if n < 0 || n as usize > len {
            return Err(std::io::Error::other(format!("read of {len} at {} gave {n}", self.pos)));
        }
        self.pos += n as u64;
        Ok(n as usize)
    }
}

impl Seek for CallbackReader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = p.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

/// What a core was created from, for `reset`.
enum Boot {
    Dol(Vec<u8>),
    Disc(CallbackReader),
}

/// Why an image did not boot: `FB_ERR_IO` when it could not be read, else `FB_ERR_ROM`.
fn boot_status(e: &BootError) -> FbStatus {
    match e {
        BootError::Disc(DiscError::Io(_)) => FbStatus::ErrIo,
        _ => FbStatus::ErrRom,
    }
}

/// A disc through its callback, checked as `create_disc` checks it: a GameCube header and a
/// loadable apploader (else `FB_ERR_ROM`), and a file as long as its header says (its FST's end;
/// CISO's block map), else `FB_ERR_IO`, as for a read that fails.
fn open_disc(r: &CallbackReader) -> Result<Disc, FbStatus> {
    let src = ReaderSource::new(CallbackReader { pos: 0, ..*r }).map_err(|_| FbStatus::ErrIo)?;
    let mut disc = Disc::open(Box::new(src)).map_err(|e| boot_status(&BootError::Disc(e)))?;
    let h = &disc.header;
    if disc.size() < h.fst_offset as u64 + h.fst_size as u64 {
        return Err(FbStatus::ErrIo);
    }
    disc.apploader().map_err(|e| boot_status(&BootError::Disc(e)))?;
    Ok(disc)
}

fn boot(b: &Boot) -> Result<Gamecube, FbStatus> {
    let gc = match b {
        Boot::Dol(d) => Gamecube::with_dol(d).map_err(|e| boot_status(&e))?,
        Boot::Disc(r) => Gamecube::with_disc(open_disc(r)?).map_err(|e| boot_status(&e))?,
    };
    let mut gc = gc;
    mango_sw::install(&mut gc);
    Ok(gc)
}

/// v1.3's swap: the lid is held open this many fields before it closes on the new disc.
pub const SWAP_FIELDS: u64 = 60;

/// The GPU drawing behind the machine: its kind, and its device's loss (then mango-sw draws, the
/// machine exact; `GpuRenderer` falls back by itself).
struct Gpu {
    kind: u32,
    loss: DeviceLoss,
    scale: u32,
    max_scale: u32,
    adapter: String,
}

/// One emulated GameCube behind an opaque `FbCore*`.
pub struct FbCore {
    gc: Gamecube,
    poisoned: Cell<bool>,
    boot: Boot,
    /// The renderer asked for, and whether it opens at the next `run_frame`.
    asked: u32,
    reopen: bool,
    gpu: Option<Gpu>,
    /// Why the asked GPU is not drawing, when it did not open.
    note: String,
    /// The status and note as of the last `run_frame` (v1.7: a loss reported later, as while
    /// suspended, shows only after the next field runs in the foreground).
    shown: (FbMangoRendererStatus, String),
    /// Between `fb_mango_suspend` and the next `run_frame`: no GPU call.
    suspended: bool,
    /// The CPU stopped (an instruction this build lacks): the machine runs no further.
    halted: bool,
    /// RGBA8888 of `frame`; its pointer changes only with the render scale (rule (a)).
    rgba: Vec<u8>,
    frame: (u32, u32),
    audio: VecDeque<[i16; 2]>,
    sound: Vec<[i16; 2]>,
    /// The host's inputs (rule (g): they survive reset and state_load): each port's mask, its six
    /// axes, and whether a controller is plugged in.
    masks: [u32; 4],
    axes: [[i16; 6]; 4],
    plugged: [bool; 4],
    /// A card taken out of its slot (`card_insert` false), kept for when it goes back in.
    parked: [Option<CardImage>; 2],
    /// Written by the game since the app last read it (`card_read`, `sram_read`).
    card_dirty: Cell<[bool; 2]>,
    sram_seen: Cell<[u8; SRAM_SIZE]>,
    /// No field has run since create or reset (the SRAM may be restored).
    fresh: bool,
    /// The render scale asked for (1-4), and the driver's cache directory.
    asked_scale: u32,
    cache_dir: Option<PathBuf>,
    /// Whether the CPU runs on the JIT (rule (e)); applied at the next run_frame.
    jit_on: bool,
    /// The field at which the lid closes on the disc `set_disc` put in.
    lid_closes_at: Option<u64>,
}

impl FbCore {
    fn new(gc: Gamecube, boot: Boot) -> FbCore {
        let sram = gc.bus.exi.sram;
        let mut core = FbCore {
            gc,
            poisoned: Cell::new(false),
            boot,
            asked: FB_MANGO_RENDERER_AUTO,
            reopen: true,
            gpu: None,
            note: String::new(),
            shown: (FbMangoRendererStatus::default(), String::new()),
            suspended: false,
            halted: false,
            rgba: Vec::with_capacity(frame_bytes(1)),
            frame: (0, 0),
            audio: VecDeque::with_capacity(AUDIO_CAP),
            sound: Vec::new(),
            masks: [0; 4],
            axes: [[0; 6]; 4],
            plugged: [true, false, false, false],
            parked: [None, Some(CardImage::blank())],
            card_dirty: Cell::new([false; 2]),
            sram_seen: Cell::new(sram),
            fresh: true,
            asked_scale: 1,
            cache_dir: None,
            jit_on: jit_supported(),
            lid_closes_at: None,
        };
        core.gc.bus.exi.insert_card(0, CardImage::blank());
        core.apply_engine();
        core.apply_ports();
        core.refresh_frame();
        core.show_status();
        core
    }

    /// The host's controllers into the machine (after create, reset and state_load too).
    fn apply_ports(&mut self) {
        for p in 0..4 {
            self.gc.bus.si.pads[p] = self.plugged[p].then(|| to_pad(self.masks[p], &self.axes[p]));
        }
    }

    /// The JIT when asked for and it starts, else the fast run loop: the same machine. A JIT that
    /// cannot start (no executable memory) is not asked for again.
    fn apply_engine(&mut self) {
        self.gc.engine = Engine::Fast;
        #[cfg(not(target_os = "ios"))]
        if self.jit_on {
            if self.gc.jit.is_some() || mango_jit::install(&mut self.gc).is_ok() {
                self.gc.engine = Engine::Jit;
            } else {
                self.jit_on = false;
            }
        }
    }

    fn jit(&self) -> bool {
        self.gc.engine == Engine::Jit && self.gc.jit.is_some()
    }

    /// The game's writes to the cards since the last field, kept until the app reads them.
    fn poll_cards(&mut self) {
        let mut d = self.card_dirty.get();
        for (slot, dirty) in d.iter_mut().enumerate() {
            if let Some(c) = self.gc.bus.exi.cards[slot].as_mut() {
                *dirty |= std::mem::take(&mut c.dirty);
            }
        }
        self.card_dirty.set(d);
    }

    /// The card in a slot, in it or parked.
    fn card(&self, slot: usize) -> Option<&CardImage> {
        self.gc.bus.exi.cards[slot].as_ref().or(self.parked[slot].as_ref())
    }

    fn disc_header(&self) -> Option<&mango_core::disc::DiscHeader> {
        self.gc.bus.di.disc.as_ref().map(|d| &d.header)
    }

    /// Rule (f): the disc's game code in lower case, or `gc-<FNV-1a 64 of the DOL>`.
    fn game_id(&self) -> String {
        match (&self.boot, self.disc_header()) {
            (_, Some(h)) => h.id().to_ascii_lowercase(),
            (Boot::Dol(d), None) => format!("gc-{:016x}", fnv1a(d)),
            (Boot::Disc(_), None) => String::new(),
        }
    }

    fn set_disc(&mut self, r: Option<CallbackReader>) -> FbStatus {
        let Some(r) = r else {
            self.gc.bus.di.set_cover(true);
            self.lid_closes_at = None;
            return FbStatus::Ok;
        };
        let disc = match open_disc(&r) {
            Ok(d) => d,
            Err(s) => return s,
        };
        if self.disc_header().is_none_or(|h| h.id() != disc.header.id()) {
            return FbStatus::ErrRom;
        }
        // The old disc is never read again: its callbacks may go once this returns.
        let di = &mut self.gc.bus.di;
        if !di.cover_open() {
            di.set_cover(true);
            self.lid_closes_at = Some(self.gc.fields + SWAP_FIELDS);
        } else if self.lid_closes_at.is_none() {
            self.lid_closes_at = Some(self.gc.fields);
        }
        di.disc = Some(disc);
        self.boot = Boot::Disc(r);
        FbStatus::Ok
    }

    fn show_status(&mut self) {
        self.shown = (self.status(), self.note());
    }

    fn scale(&self) -> u32 {
        self.gpu.as_ref().filter(|g| g.loss.why().is_none()).map_or(1, |g| g.scale)
    }

    /// The picture from CPU memory when suspended (the copies landed: RAM holds the XFB), else
    /// the renderer's.
    fn refresh_frame(&mut self) {
        let (w, h, rgba) = if self.suspended { self.gc.frame() } else { self.gc.renderer_frame() };
        let want = frame_bytes(self.scale());
        if self.rgba.capacity() < want.max(rgba.len()) {
            self.rgba = Vec::with_capacity(want.max(rgba.len()));
        }
        self.rgba.clear();
        self.rgba.extend_from_slice(&rgba);
        self.frame = (w, h);
    }

    /// The asked renderer behind the machine: a GPU of the asked kind (AUTO: Mango's order) that
    /// has a hardware adapter, else mango-sw with the reason in the note. A machine that has run
    /// carries over through a save state (the desktop's renderer switch); one the old renderer
    /// cannot read back keeps drawing as before.
    fn open_renderer(&mut self) {
        self.reopen = false;
        let state = if self.gc.fields > 0 {
            match self.gc.save_state() {
                Ok(s) => Some(s),
                Err(e) => {
                    self.note = format!("the renderer did not change: the state could not be taken ({e})");
                    return;
                }
            }
        } else {
            None
        };
        self.gpu = None;
        self.note.clear();
        let backends = match self.asked {
            FB_MANGO_RENDERER_VULKAN => Some(Backends::VULKAN),
            FB_MANGO_RENDERER_METAL => Some(Backends::METAL),
            FB_MANGO_RENDERER_GL => Some(Backends::GL),
            _ => None,
        };
        let (scale, cache) = (self.asked_scale, self.cache_dir.as_deref());
        if self.asked != FB_MANGO_RENDERER_SOFTWARE {
            listen_to_the_driver();
        }
        let opened = match (self.asked, backends) {
            (FB_MANGO_RENDERER_SOFTWARE, _) => None,
            (_, Some(b)) => Some(GpuRenderer::with_backends(scale, cache, b)),
            (_, None) => Some(GpuRenderer::with_options(scale, cache)),
        };
        match opened {
            Some(Ok(r)) => {
                let kind = match r.adapter().backend {
                    wgpu::Backend::Vulkan => FB_MANGO_RENDERER_VULKAN,
                    wgpu::Backend::Metal => FB_MANGO_RENDERER_METAL,
                    wgpu::Backend::Gl => FB_MANGO_RENDERER_GL,
                    // DX12 is a desktop backend only (the ffi's tests on Windows).
                    _ => FB_MANGO_RENDERER_VULKAN,
                };
                self.gpu =
                    Some(Gpu { kind, loss: r.device_loss(), scale: r.scale(), max_scale: r.max_scale(), adapter: r.adapter().to_string() });
                self.gc.bus.gx.renderer = Box::new(r);
            }
            Some(Err(e)) => {
                self.note = e;
                mango_sw::install(&mut self.gc);
            }
            None => mango_sw::install(&mut self.gc),
        }
        if let Some(s) = state
            && let Err(e) = self.gc.load_state(&s)
        {
            self.note = format!("{} (the state did not carry over: {e})", self.note);
        }
    }

    fn run_frame(&mut self) {
        self.suspended = false;
        self.fresh = false;
        if self.reopen {
            self.open_renderer();
        }
        if self.jit() != self.jit_on {
            self.apply_engine();
        }
        if self.lid_closes_at.is_some_and(|at| self.gc.fields >= at) {
            self.lid_closes_at = None;
            self.gc.bus.di.set_cover(false);
        }
        if !self.halted && self.gc.run_frame().is_err() {
            self.halted = true;
        }
        self.poll_cards();
        self.gc.drain_audio(&mut self.sound);
        self.audio.extend(self.sound.drain(..));
        let excess = self.audio.len().saturating_sub(AUDIO_CAP);
        self.audio.drain(..excess);
        self.refresh_frame();
        self.show_status();
    }

    /// Power cycle: the image in the drive (after a swap, the new disc) booted afresh with the lid
    /// closed; the SRAM, the cards, the renderer choice, the scale, the JIT setting and the host
    /// inputs stay. The GPU opens again at the next `run_frame`.
    fn reset(&mut self) -> FbStatus {
        self.poll_cards();
        let mut gc = match boot(&self.boot) {
            Ok(gc) => gc,
            Err(s) => return s,
        };
        gc.bus.exi.sram = self.gc.bus.exi.sram;
        for slot in 0..2 {
            if let Some(card) = self.gc.bus.exi.cards[slot].take() {
                gc.bus.exi.insert_card(slot, card);
            }
        }
        self.gc = gc;
        self.gpu = None;
        self.reopen = true;
        self.halted = false;
        self.fresh = true;
        self.lid_closes_at = None;
        self.audio.clear();
        self.apply_engine();
        self.apply_ports();
        self.refresh_frame();
        FbStatus::Ok
    }

    /// The cards, the SRAM, the disc and its lid, and the host inputs stay as they are.
    fn state_load(&mut self, data: &[u8]) -> FbStatus {
        let sram = self.gc.bus.exi.sram;
        let open = self.gc.bus.di.cover_open();
        if self.gc.load_state(data).is_err() {
            return FbStatus::ErrState;
        }
        self.gc.bus.exi.sram = sram;
        self.gc.bus.di.set_cover(open);
        self.halted = false;
        self.audio.clear();
        self.apply_ports();
        self.refresh_frame();
        FbStatus::Ok
    }

    fn status(&self) -> FbMangoRendererStatus {
        let drawing = self.gpu.as_ref().filter(|g| g.loss.why().is_none());
        let active = drawing.map_or(FB_MANGO_RENDERER_SOFTWARE, |g| g.kind);
        FbMangoRendererStatus {
            asked: self.asked,
            active,
            fell_back: (active == FB_MANGO_RENDERER_SOFTWARE && self.asked != FB_MANGO_RENDERER_SOFTWARE && !self.reopen) as u32,
            scale: self.scale(),
            asked_scale: self.asked_scale,
            max_scale: drawing.map_or(1, |g| g.max_scale),
        }
    }

    /// The adapter, or why mango-sw draws, with the driver's own last error lines after a
    /// fallback (rule (b)).
    fn note(&self) -> String {
        let why = match &self.gpu {
            Some(g) => match g.loss.why() {
                Some(why) => format!("a GPU error: {why}"),
                None => return g.adapter.clone(),
            },
            None => self.note.clone(),
        };
        match driver_lines() {
            d if d.is_empty() || why.is_empty() => why,
            d => format!("{why}; the driver said: {d}"),
        }
    }

    /// The field rate as the VI times it: two fields a frame.
    fn fps(&self) -> (u32, u32) {
        let vi = &self.gc.bus.vi;
        let (num, den) = (2 * CPU_CLOCK as u64, vi.cycles_per_line() * vi.lines_per_frame());
        let g = gcd(num, den);
        ((num / g) as u32, (den / g) as u32)
    }

    fn pal(&self) -> bool {
        self.gc.bus.vi.format() == 1
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The largest frame at a scale: PAL's 640 x 576, scaled.
fn frame_bytes(scale: u32) -> usize {
    (WIDTH * scale * PAL_HEIGHT * scale * 4) as usize
}

/// The machine behind a core, for this crate's tests (not part of the C ABI).
#[doc(hidden)]
pub fn machine(core: &FbCore) -> &Gamecube {
    &core.gc
}

/// The machine behind a core, to change as a game would, for this crate's tests (not part of the
/// C ABI).
#[doc(hidden)]
pub fn machine_mut(core: &mut FbCore) -> &mut Gamecube {
    &mut core.gc
}

/// The GPU's device-loss handle, for this crate's tests (not part of the C ABI).
#[doc(hidden)]
pub fn device_loss(core: &FbCore) -> Option<DeviceLoss> {
    core.gpu.as_ref().map(|g| g.loss.clone())
}

/// Run `f` on a live core: `dead` for NULL or a poisoned core, and on a panic (which poisons it).
unsafe fn with_ref<T>(core: *const FbCore, dead: T, f: impl FnOnce(&FbCore) -> T) -> T {
    let Some(c) = (unsafe { core.as_ref() }) else { return dead };
    if c.poisoned.get() {
        return dead;
    }
    match catch_unwind(AssertUnwindSafe(|| f(c))) {
        Ok(v) => v,
        Err(_) => {
            c.poisoned.set(true);
            dead
        }
    }
}

unsafe fn with_mut<T>(core: *mut FbCore, dead: T, f: impl FnOnce(&mut FbCore) -> T) -> T {
    let Some(c) = (unsafe { core.as_mut() }) else { return dead };
    if c.poisoned.get() {
        return dead;
    }
    match catch_unwind(AssertUnwindSafe(|| f(&mut *c))) {
        Ok(v) => v,
        Err(_) => {
            c.poisoned.set(true);
            dead
        }
    }
}

/// The status for a call on `core` that cannot run: NULL is a bad argument, poisoned a panic.
unsafe fn dead_status(core: *const FbCore) -> FbStatus {
    if core.is_null() { FbStatus::ErrArg } else { FbStatus::ErrPanic }
}

/// The status for a bad argument: `FB_ERR_ARG`, or `FB_ERR_PANIC` if the core is poisoned.
unsafe fn bad_arg(core: *const FbCore) -> FbStatus {
    match unsafe { core.as_ref() } {
        Some(c) if c.poisoned.get() => FbStatus::ErrPanic,
        _ => FbStatus::ErrArg,
    }
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if ptr.is_null() || len == 0 { None } else { Some(unsafe { std::slice::from_raw_parts(ptr, len) }) }
}

fn give(core: Result<FbCore, FbStatus>, out: *mut FbStatus) -> *mut FbCore {
    let (ptr, status) = match core {
        Ok(c) => (Box::into_raw(Box::new(c)), FbStatus::Ok),
        Err(s) => (std::ptr::null_mut(), s),
    };
    if let Some(out) = unsafe { out.as_mut() } {
        *out = status;
    }
    ptr
}

/// Copies `s` snprintf style: the full length without the NUL is returned whatever `cap` is; at
/// most cap - 1 bytes are copied and the string is NUL-terminated when cap > 0 (`out` may be
/// NULL when cap is 0).
unsafe fn put_str(s: &str, out: *mut c_char, cap: usize) -> usize {
    if !out.is_null() && cap > 0 {
        let mut n = s.len().min(cap - 1);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(out.cast::<u8>(), cap) };
        dst[..n].copy_from_slice(&s.as_bytes()[..n]);
        dst[n] = 0;
    }
    s.len()
}

/// The callback reader of `files[0]` (v1.3's rules; the rest are ignored).
unsafe fn first_file(files: *const FbFile, count: usize) -> Option<CallbackReader> {
    if files.is_null() || count == 0 {
        return None;
    }
    let f = unsafe { &*files };
    Some(CallbackReader { ctx: f.ctx, read: f.read?, size: f.size, pos: 0 })
}

/// The core's version, as a NUL-terminated string with static lifetime.
#[unsafe(no_mangle)]
pub extern "C" fn fb_mango_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn fb_mango_abi_version() -> u32 {
    ABI_VERSION
}

/// v1.1+: 7.
#[unsafe(no_mangle)]
pub extern "C" fn fb_mango_abi_minor() -> u32 {
    ABI_MINOR
}

/// Create a core from a DOL in memory (homebrew), booted by HLE with the drive empty. `bios` is
/// ignored: no IPL ever. Anything else is `FB_ERR_ROM`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_create(
    rom: *const u8,
    rom_len: usize,
    _bios: *const u8,
    _bios_len: usize,
    out: *mut FbStatus,
) -> *mut FbCore {
    let Some(rom) = (unsafe { bytes(rom, rom_len) }) else { return give(Err(FbStatus::ErrArg), out) };
    let core = catch_unwind(|| {
        let b = Boot::Dol(rom.to_vec());
        boot(&b).map(|gc| FbCore::new(gc, b))
    });
    give(core.unwrap_or(Err(FbStatus::ErrRom)), out)
}

/// v1.3. Create a core from a GCM/ISO or CISO image read through `files[0]` (by content; the
/// rest are ignored). Its `ctx` and `read` stay valid until `destroy`. `FB_ERR_ROM` for anything
/// without a GameCube disc header or apploader; `FB_ERR_IO` for an image that cannot be read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_create_disc(files: *const FbFile, count: usize, out: *mut FbStatus) -> *mut FbCore {
    let Some(r) = (unsafe { first_file(files, count) }) else { return give(Err(FbStatus::ErrArg), out) };
    let core = catch_unwind(AssertUnwindSafe(|| {
        let b = Boot::Disc(r);
        boot(&b).map(|gc| FbCore::new(gc, b))
    }));
    give(core.unwrap_or(Err(FbStatus::ErrRom)), out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_destroy(core: *mut FbCore) {
    if !core.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(core) })));
    }
}

/// 640 x 480 (PAL 640 x 576), the field rate from the VI's timing, 48 kHz, four ports.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_info(core: *const FbCore) -> FbInfo {
    unsafe {
        with_ref(core, FbInfo::default(), |c| {
            let (fps_num, fps_den) = c.fps();
            let height = if c.pal() { PAL_HEIGHT } else { HEIGHT };
            FbInfo { width: WIDTH, height, fps_num, fps_den, sample_rate: SAMPLE_RATE, ports: 4 }
        })
    }
}

/// v1.1. Base 640 x 480 (PAL 576), max 4x, pixel aspect 1/1, variable size, 4:3.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_display(core: *const FbCore) -> FbDisplay {
    unsafe {
        with_ref(core, FbDisplay::default(), |c| FbDisplay {
            base_width: WIDTH,
            base_height: if c.pal() { PAL_HEIGHT } else { HEIGHT },
            max_width: WIDTH * MAX_SCALE,
            max_height: PAL_HEIGHT * MAX_SCALE,
            tv_par_num: 1,
            tv_par_den: 1,
            flags: FB_DISPLAY_VARIABLE_SIZE | FB_DISPLAY_ASPECT_4_3,
        })
    }
}

/// v1.1. The picture's size as the VI programs it, times the render scale in effect; a NULL or
/// poisoned core writes 0 x 0. NULL pointers are skipped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_frame_size(core: *const FbCore, width: *mut u32, height: *mut u32) {
    let (w, h) = unsafe { with_ref(core, (0, 0), |c| c.frame) };
    if let Some(p) = unsafe { width.as_mut() } {
        *p = w;
    }
    if let Some(p) = unsafe { height.as_mut() } {
        *p = h;
    }
}

/// Power cycle: the same image boots again; the SRAM, the cards and the renderer choice stay.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_reset(core: *mut FbCore) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    unsafe { with_mut(core, dead, |c| c.reset()) }
}

/// Runs to the start of the next field. The GPU opens here the first time (and after
/// `set_renderer`). A machine whose CPU stopped keeps its last picture (still `FB_OK`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_run_frame(core: *mut FbCore) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    unsafe {
        with_mut(core, dead, |c| {
            c.run_frame();
            FbStatus::Ok
        })
    }
}

/// The frame, RGBA8888 of `frame_size`, A = 255: on a GPU the previous field's picture, on
/// mango-sw the field just run. The pointer changes only when the render scale does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_framebuffer(core: *const FbCore) -> *const u8 {
    unsafe { with_ref(core, std::ptr::null(), |c| c.rgba.as_ptr()) }
}

/// Stereo frames at 48 kHz, interleaved L, R.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_audio_read(core: *mut FbCore, out: *mut i16, max_frames: usize) -> usize {
    if out.is_null() || max_frames == 0 {
        return 0;
    }
    unsafe {
        with_mut(core, 0, |c| {
            let n = max_frames.min(c.audio.len());
            let dst = std::slice::from_raw_parts_mut(out.cast::<[i16; 2]>(), n);
            for (d, s) in dst.iter_mut().zip(c.audio.drain(..n)) {
                *d = s;
            }
            n
        })
    }
}

/// The machine as a state (Mango's `MNGOCORE` format; no disc, cards or SRAM), returned in a
/// buffer for `fb_mango_buffer_free`. After `fb_mango_suspend` it makes no GPU call. A GPU that
/// cannot be read back is `FB_ERR_STATE`, nothing written; never a device loss.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_state_save(core: *mut FbCore, out: *mut *mut u8, out_len: *mut usize) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    if out.is_null() || out_len.is_null() {
        return unsafe { bad_arg(core) };
    }
    unsafe {
        with_mut(core, dead, |c| match c.gc.save_state() {
            Ok(s) => {
                let buf = s.into_boxed_slice();
                *out_len = buf.len();
                *out = Box::into_raw(buf).cast::<u8>();
                FbStatus::Ok
            }
            Err(_) => FbStatus::ErrState,
        })
    }
}

/// See `fb_mango_state_save`. A state of another game or version, or garbage, is
/// `FB_ERR_STATE` and changes nothing. The cards and the SRAM stay. After `fb_mango_suspend` it
/// makes no GPU call (the device takes the state at the next `run_frame`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_state_load(core: *mut FbCore, data: *const u8, len: usize) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    let Some(data) = (unsafe { bytes(data, len) }) else {
        return unsafe { bad_arg(core) };
    };
    unsafe { with_mut(core, dead, |c| c.state_load(data)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_buffer_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }
}

/// v1.7. What draws, from the next `run_frame` on, the machine carried over exactly. Default
/// AUTO. Unknown values: `FB_ERR_ARG`, nothing changes. A GPU kind this device lacks shows in
/// the status (mango-sw draws, `fell_back` 1).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_renderer(core: *mut FbCore, renderer: u32) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    if renderer > FB_MANGO_RENDERER_GL {
        return unsafe { bad_arg(core) };
    }
    unsafe {
        with_mut(core, dead, |c| {
            c.asked = renderer;
            c.reopen = true;
            c.shown.0.asked = renderer;
            FbStatus::Ok
        })
    }
}

/// v1.7. As of the last `run_frame` (before the first: as of create, SOFTWARE active); `asked`
/// is always as set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_renderer_status(core: *const FbCore, out: *mut FbMangoRendererStatus) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    let Some(out) = (unsafe { out.as_mut() }) else { return unsafe { bad_arg(core) } };
    unsafe {
        with_ref(core, dead, |c| {
            *out = c.shown.0;
            FbStatus::Ok
        })
    }
}

/// v1.7. The adapter in use, or after a fallback, why; snprintf style.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_renderer_note(core: *const FbCore, out: *mut c_char, cap: usize) -> usize {
    unsafe { with_ref(core, 0, |c| put_str(&c.shown.1, out, cap)) }
}

/// v1.7 rule (j). Before the app leaves the foreground: the GPU's work finishes and what a save
/// and the picture need is copied to CPU memory; until the next `run_frame` no call touches the
/// GPU. Idempotent; nothing to do on mango-sw. `FB_ERR_STATE` if the GPU could not be read
/// (never a device loss).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_suspend(core: *mut FbCore) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    unsafe {
        with_mut(core, dead, |c| {
            if c.gc.suspend().is_err() {
                return FbStatus::ErrState;
            }
            c.suspended = true;
            FbStatus::Ok
        })
    }
}

/// Whether this build has a JIT for this CPU (desktop and Android; never iOS).
pub fn jit_supported() -> bool {
    #[cfg(not(target_os = "ios"))]
    return mango_jit::supported();
    #[cfg(target_os = "ios")]
    false
}

/// Port `port`'s buttons (CORE-ABI's mask; rule (d) says which Mango reads). Other ports: nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_input(core: *mut FbCore, port: u32, m: u32) {
    unsafe {
        with_mut(core, (), |c| {
            if let Some(slot) = c.masks.get_mut(port as usize) {
                *slot = m;
                c.apply_ports();
            }
        })
    }
}

/// v1.3. `FB_PAD_NONE` unplugs; any other kind plugs in a standard controller. Default: port 0
/// in, 1-3 out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_pad(core: *mut FbCore, port: u32, kind: u32) {
    unsafe {
        with_mut(core, (), |c| {
            if let Some(p) = c.plugged.get_mut(port as usize) {
                *p = kind != FB_PAD_NONE;
                c.apply_ports();
            }
        })
    }
}

/// v1.3/v1.7. LX, LY (the main stick), RX, RY (the C-stick), L, R (the triggers' travel, 0..32767;
/// negative is 0). Sticks -32768..32767, Y positive down. Missing axes are at rest.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_axes(core: *mut FbCore, port: u32, axes: *const i16, count: u32) {
    let given: &[i16] = if axes.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(axes, count.min(6) as usize) } };
    unsafe {
        with_mut(core, (), |c| {
            if let Some(a) = c.axes.get_mut(port as usize) {
                *a = [0; 6];
                a[..given.len()].copy_from_slice(given);
                c.apply_ports();
            }
        })
    }
}

/// v1.3. True for a plugged-in controller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_pad_analog(core: *const FbCore, port: u32) -> bool {
    unsafe { with_ref(core, false, |c| c.plugged.get(port as usize).copied().unwrap_or(false)) }
}

/// v1.3. `out[0]` 255 while the port's motor runs, else 0; `out[1]` 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_rumble(core: *const FbCore, port: u32, out: *mut u8) {
    if out.is_null() {
        return;
    }
    let on = unsafe { with_ref(core, false, |c| (port as usize) < 4 && c.gc.bus.si.rumble(port as usize)) };
    unsafe { std::slice::from_raw_parts_mut(out, 2).copy_from_slice(&[if on { 255 } else { 0 }, 0]) };
}

/// The console's SRAM: 64 bytes, one per console, not per game.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_sram_size(core: *const FbCore) -> usize {
    unsafe { with_ref(core, 0, |_| SRAM_SIZE) }
}

/// Copies the SRAM (up to `cap` bytes); returns the bytes copied. Clears `sram_dirty`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_sram_read(core: *const FbCore, out: *mut u8, cap: usize) -> usize {
    if out.is_null() {
        return 0;
    }
    unsafe {
        with_ref(core, 0, |c| {
            let s = c.gc.bus.exi.sram;
            let n = cap.min(SRAM_SIZE);
            std::slice::from_raw_parts_mut(out, n).copy_from_slice(&s[..n]);
            c.sram_seen.set(s);
            n
        })
    }
}

/// Rule (h): exactly 64 bytes (else `FB_ERR_ARG`), before the first frame (after it:
/// `FB_ERR_SAVE`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_sram_write(core: *mut FbCore, data: *const u8, len: usize) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    let Some(data) = (unsafe { bytes(data, len) }).filter(|d| d.len() == SRAM_SIZE) else {
        return unsafe { bad_arg(core) };
    };
    unsafe {
        with_mut(core, dead, |c| {
            if !c.fresh {
                return FbStatus::ErrSave;
            }
            c.gc.bus.exi.sram.copy_from_slice(data);
            c.sram_seen.set(c.gc.bus.exi.sram);
            FbStatus::Ok
        })
    }
}

/// True when the game changed the SRAM since the last `sram_read` (or `sram_write`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_sram_dirty(core: *const FbCore) -> bool {
    unsafe { with_ref(core, false, |c| c.gc.bus.exi.sram != c.sram_seen.get()) }
}

/// v1.3. Slot 0 is memory card A, slot 1 card B: 16 MiB each (a Memory Card 2043); other slots 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_card_size(core: *const FbCore, slot: u32) -> usize {
    unsafe { with_ref(core, 0, |_| if slot < 2 { CARD_SIZE } else { 0 }) }
}

/// Copies the slot's card, in its slot or out (up to `cap` bytes); returns the bytes copied.
/// Clears `card_dirty`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_card_read(core: *const FbCore, slot: u32, out: *mut u8, cap: usize) -> usize {
    if out.is_null() || slot >= 2 {
        return 0;
    }
    unsafe {
        with_ref(core, 0, |c| {
            let Some(card) = c.card(slot as usize) else { return 0 };
            let n = cap.min(card.data.len());
            std::slice::from_raw_parts_mut(out, n).copy_from_slice(&card.data[..n]);
            let mut d = c.card_dirty.get();
            d[slot as usize] = false;
            c.card_dirty.set(d);
            n
        })
    }
}

/// Rule (h): exactly 16 MiB (else `FB_ERR_ARG`), at any time. In a slot after the first frame it
/// is a card swap: the game sees the card pulled and inserted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_card_write(core: *mut FbCore, slot: u32, data: *const u8, len: usize) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    let card = (unsafe { bytes(data, len) }).and_then(|d| CardImage::from_bytes(d.to_vec()));
    let (Some(card), true) = (card, slot < 2) else { return unsafe { bad_arg(core) } };
    let slot = slot as usize;
    unsafe {
        with_mut(core, dead, |c| {
            if c.gc.bus.exi.cards[slot].is_some() {
                c.gc.bus.exi.eject_card(slot);
                c.gc.bus.exi.insert_card(slot, card);
            } else {
                c.parked[slot] = Some(card);
            }
            let mut d = c.card_dirty.get();
            d[slot] = false;
            c.card_dirty.set(d);
            FbStatus::Ok
        })
    }
}

/// True when the game wrote the slot's card since the last `card_read` or `card_write`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_card_dirty(core: *const FbCore, slot: u32) -> bool {
    unsafe { with_ref(core, false, |c| slot < 2 && c.card_dirty.get()[slot as usize]) }
}

/// v1.3. Puts the slot's card in or takes it out (the game sees it); its contents stay. Default:
/// A in, B out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_card_insert(core: *mut FbCore, slot: u32, inserted: bool) {
    if slot >= 2 {
        return;
    }
    let slot = slot as usize;
    unsafe {
        with_mut(core, (), |c| {
            c.poll_cards();
            let exi = &mut c.gc.bus.exi;
            match (inserted, exi.cards[slot].is_some()) {
                (true, false) => exi.insert_card(slot, c.parked[slot].take().unwrap_or_else(CardImage::blank)),
                (false, true) => c.parked[slot] = exi.eject_card(slot),
                _ => {}
            }
        })
    }
}

/// v1.3. Changes the disc: the lid opens, and closes on the new one `SWAP_FIELDS` fields later.
/// `count` 0 only opens the lid. A disc of another game (or region) is `FB_ERR_ROM` and changes
/// nothing; an unreadable or truncated one `FB_ERR_IO`. The old disc's callbacks are free once
/// this returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_disc(core: *mut FbCore, files: *const FbFile, count: usize) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    let r = unsafe { first_file(files, count) };
    if count > 0 && r.is_none() {
        return unsafe { bad_arg(core) };
    }
    unsafe { with_mut(core, dead, |c| c.set_disc(r)) }
}

/// v1.3. The disc in the drive: its game code, disc number and version, lower case
/// (`gzle01-0-00`); "" for a DOL. snprintf style.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_disc_id(core: *const FbCore, out: *mut c_char, cap: usize) -> usize {
    unsafe {
        with_ref(core, 0, |c| {
            let id = c.disc_header().map_or(String::new(), |h| format!("{}-{}-{:02}", h.id().to_ascii_lowercase(), h.disc_id, h.version));
            put_str(&id, out, cap)
        })
    }
}

/// v1.7 rule (a). The render scale asked for, 1-4 (else `FB_ERR_ARG`); in effect from the next
/// `run_frame`: min(asked, `max_scale`) on a GPU, 1 on mango-sw.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_render_scale(core: *mut FbCore, scale: u32) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    if !(1..=MAX_SCALE).contains(&scale) {
        return unsafe { bad_arg(core) };
    }
    unsafe {
        with_mut(core, dead, |c| {
            if scale != c.asked_scale {
                c.asked_scale = scale;
                // A GPU drawing opens again at the new scale; after a fallback only set_renderer
                // goes back to one (rule (b)).
                c.reopen |= c.gpu.as_ref().is_some_and(|g| g.loss.why().is_none());
                c.shown.0.asked_scale = scale;
            }
            FbStatus::Ok
        })
    }
}

/// v1.7 rule (c). The driver's pipeline cache directory (it must exist, else `FB_ERR_ARG`); NULL
/// or "" for none. Used when a GPU next opens.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_cache_dir(core: *mut FbCore, dir_utf8: *const c_char) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    let dir = if dir_utf8.is_null() { Some("") } else { unsafe { CStr::from_ptr(dir_utf8) }.to_str().ok() };
    let dir = match dir {
        Some("") => None,
        Some(d) if std::path::Path::new(d).is_dir() => Some(PathBuf::from(d)),
        _ => return unsafe { bad_arg(core) },
    };
    unsafe {
        with_mut(core, dead, |c| {
            c.cache_dir = dir;
            FbStatus::Ok
        })
    }
}

/// v1.7 rule (e). The JIT on or off from the next `run_frame`; the machine is the same either
/// way. `FB_ERR_ARG` for on where the build has no JIT (iOS).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_set_jit(core: *mut FbCore, on: bool) -> FbStatus {
    let dead = unsafe { dead_status(core) };
    if on && !jit_supported() {
        return unsafe { bad_arg(core) };
    }
    unsafe {
        with_mut(core, dead, |c| {
            c.jit_on = on;
            FbStatus::Ok
        })
    }
}

/// v1.7. Whether the CPU runs on the JIT now; false on iOS and for NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_jit(core: *const FbCore) -> bool {
    unsafe { with_ref(core, false, |c| c.jit()) }
}

/// v1.7 rule (f): the disc's game code in lower case (`gzle01`), or `gc-<FNV-1a 64 of the DOL>`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_game_id(core: *const FbCore, out: *mut c_char, cap: usize) -> usize {
    unsafe { with_ref(core, 0, |c| put_str(&c.game_id(), out, cap)) }
}

/// v1.7. The disc header's game name, UTF-8; "" for a DOL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_title(core: *const FbCore, out: *mut c_char, cap: usize) -> usize {
    unsafe { with_ref(core, 0, |c| put_str(c.disc_header().map_or("", |h| h.name.trim()), out, cap)) }
}

/// v1.7 rule (k): `FbMangoRegion` from the game code's fourth letter; USA for a DOL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_region(core: *const FbCore) -> u32 {
    unsafe { with_ref(core, FB_MANGO_REGION_USA, |c| c.disc_header().map_or(FB_MANGO_REGION_USA, |h| region_of(h.region()))) }
}

/// v1.7. Reads only the image's header (and the apploader's, as `create_disc` checks it):
/// `game_id`, `title` and `region` as above. `FB_ERR_ROM` for anything `create_disc` refuses
/// that way, `FB_ERR_IO` for an unreadable or truncated image, `FB_ERR_ARG` for a NULL file.
/// Nothing is kept after the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fb_mango_probe(
    file: *const FbFile,
    id: *mut c_char,
    id_cap: usize,
    title: *mut c_char,
    title_cap: usize,
    region: *mut u32,
) -> FbStatus {
    let Some(r) = (unsafe { first_file(file, 1) }) else { return FbStatus::ErrArg };
    let disc = match catch_unwind(AssertUnwindSafe(|| open_disc(&r))) {
        Ok(Ok(d)) => d,
        Ok(Err(s)) => return s,
        Err(_) => return FbStatus::ErrPanic,
    };
    let h = &disc.header;
    unsafe {
        put_str(&h.id().to_ascii_lowercase(), id, id_cap);
        put_str(h.name.trim(), title, title_cap);
        if let Some(r) = region.as_mut() {
            *r = region_of(h.region());
        }
    }
    FbStatus::Ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_core_abi() {
        use std::mem::{align_of, size_of};
        assert_eq!((size_of::<FbInfo>(), align_of::<FbInfo>()), (24, 4));
        assert_eq!((size_of::<FbDisplay>(), align_of::<FbDisplay>()), (28, 4));
        assert_eq!((size_of::<FbMangoRendererStatus>(), align_of::<FbMangoRendererStatus>()), (24, 4));
        assert_eq!(size_of::<FbStatus>(), 4);
        assert_eq!(FbStatus::ErrIo as u32, 7);
    }

    /// Rule (b): wgpu's and naga's error lines reach the note, the newest 2 KiB of them; other
    /// targets and levels do not.
    #[test]
    fn driver_lines_are_kept_bounded() {
        listen_to_the_driver();
        log::warn!(target: "wgpu_hal::gles::device", "a warning");
        log::error!(target: "my_app", "not the driver");
        for i in 0..100 {
            log::error!(target: "wgpu_hal::gles::device", "Shader compilation failed: line {i:03} of the info log");
        }
        let kept = DRIVER_LOG.lock().unwrap().clone();
        assert!(kept.len() <= DRIVER_LOG_CAP && kept.len() > DRIVER_LOG_CAP - 64, "{}", kept.len());
        assert!(kept.ends_with("line 099 of the info log\n") && !kept.contains("line 000"));
        assert!(!kept.contains("warning") && !kept.contains("not the driver"));
        assert!(driver_lines().contains(" / "), "one line in the note");
        listen_to_the_driver();
        assert_eq!(driver_lines(), "", "a GPU opening forgets the old lines");
    }

    #[test]
    fn region_letters() {
        assert_eq!([b'E', b'J', b'P', b'U', b'K', 0].map(region_of), [0, 2, 1, 1, 0, 0]);
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn snprintf_style_strings() {
        let mut buf = [0x55u8; 4];
        assert_eq!(unsafe { put_str("mango", buf.as_mut_ptr().cast(), 4) }, 5);
        assert_eq!(&buf, b"man\0");
        assert_eq!(unsafe { put_str("mango", std::ptr::null_mut(), 0) }, 5);
    }
}
