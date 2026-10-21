//! Mango's C ABI for the Fruit Basket mobile apps: `fb_mango_*`, as specified by fruit-basket-ios
//! `docs/CORE-ABI.md` (v1.6) and this repo's `docs/ffi-v1.7.md`.
//!
//! **M7 slice (b): the device-test subset**, for the apps' first runs on a phone's GPU (rule (j),
//! the background). It carries `create` (a DOL), `create_disc`, `destroy`, `info`, `display`,
//! `frame_size`, `reset`, `run_frame`, `framebuffer`, `audio_read`, `state_save`/`state_load`/
//! `buffer_free`, and of v1.7 `set_renderer`, `renderer_status`, `renderer_note` and `suspend`.
//! Not yet: input, SRAM, cards, `set_disc`, `disc_id`, the render scale, the cache directory,
//! the JIT, the game's identity and probe, and the driver's log lines in the note.
//!
//! This crate is an rlib; each app's one native library links it. Never add frontend
//! dependencies here, or any crate that compiles C: it must build for aarch64-apple-ios(-sim) and
//! aarch64-linux-android, into the apps' one libfbcore.a (v1.7 rule (l)).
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
use std::ffi::{c_char, c_void};
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};

use mango_core::Gamecube;
use mango_core::boot::{BootError, CPU_CLOCK};
use mango_core::disc::{Disc, DiscError, ReaderSource};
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

fn boot(b: &Boot) -> Result<Gamecube, FbStatus> {
    let gc = match b {
        Boot::Dol(d) => Gamecube::with_dol(d).map_err(|e| boot_status(&e))?,
        Boot::Disc(r) => {
            let src = ReaderSource::new(CallbackReader { pos: 0, ..*r }).map_err(|_| FbStatus::ErrIo)?;
            let disc = Disc::open(Box::new(src)).map_err(|e| boot_status(&BootError::Disc(e)))?;
            Gamecube::with_disc(disc).map_err(|e| boot_status(&e))?
        }
    };
    let mut gc = gc;
    mango_sw::install(&mut gc);
    Ok(gc)
}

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
}

impl FbCore {
    fn new(gc: Gamecube, boot: Boot) -> FbCore {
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
        };
        core.refresh_frame();
        core.show_status();
        core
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
        let opened = match (self.asked, backends) {
            (FB_MANGO_RENDERER_SOFTWARE, _) => None,
            (_, Some(b)) => Some(GpuRenderer::with_backends(1, None, b)),
            (_, None) => Some(GpuRenderer::with_options(1, None)),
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
                self.gpu = Some(Gpu { kind, loss: r.device_loss(), scale: r.scale(), max_scale: r.max_scale(), adapter: r.adapter().to_string() });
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
        if self.reopen {
            self.open_renderer();
        }
        if !self.halted && self.gc.run_frame().is_err() {
            self.halted = true;
        }
        self.gc.drain_audio(&mut self.sound);
        self.audio.extend(self.sound.drain(..));
        let excess = self.audio.len().saturating_sub(AUDIO_CAP);
        self.audio.drain(..excess);
        self.refresh_frame();
        self.show_status();
    }

    /// Power cycle: the same image booted afresh; the SRAM, the cards and the renderer choice
    /// stay. The GPU opens again at the next `run_frame`.
    fn reset(&mut self) -> FbStatus {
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
        self.audio.clear();
        self.refresh_frame();
        FbStatus::Ok
    }

    fn state_load(&mut self, data: &[u8]) -> FbStatus {
        let sram = self.gc.bus.exi.sram;
        if self.gc.load_state(data).is_err() {
            return FbStatus::ErrState;
        }
        self.gc.bus.exi.sram = sram;
        self.halted = false;
        self.audio.clear();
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
            asked_scale: 1,
            max_scale: drawing.map_or(1, |g| g.max_scale),
        }
    }

    fn note(&self) -> String {
        match &self.gpu {
            Some(g) => match g.loss.why() {
                Some(why) => format!("a GPU error: {why}"),
                None => g.adapter.clone(),
            },
            None => self.note.clone(),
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

    #[test]
    fn snprintf_style_strings() {
        let mut buf = [0x55u8; 4];
        assert_eq!(unsafe { put_str("mango", buf.as_mut_ptr().cast(), 4) }, 5);
        assert_eq!(&buf, b"man\0");
        assert_eq!(unsafe { put_str("mango", std::ptr::null_mut(), 0) }, 5);
    }
}
