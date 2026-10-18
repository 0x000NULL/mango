//! minifb window: resizable (or borderless at the display's size for full screen), presents
//! the window-resolution canvas every screen draws into, and gathers the per-frame input
//! snapshot.

use crate::ui::Canvas;
use crate::ui::input::{KeyMap, PadRepeat, UiInput, actions};
use anyhow::{Result, anyhow};
use basket_app::pads::PadPoll;
use minifb::{InputCallback, KeyRepeat, MouseButton, MouseMode, Scale, ScaleMode, Window, WindowOptions};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The primary display's size in pixels.
#[cfg(windows)]
pub fn display_size() -> Option<(usize, usize)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: GetSystemMetrics takes an index and has no other preconditions.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    (w > 0 && h > 0).then_some((w as usize, h as usize))
}

/// The primary display's size: not available through minifb off Windows, so full screen falls
/// back to a borderless window of the current size there.
#[cfg(not(windows))]
pub fn display_size() -> Option<(usize, usize)> {
    None
}

struct CharSink(Arc<Mutex<Vec<char>>>);

impl InputCallback for CharSink {
    fn add_char(&mut self, uni_char: u32) {
        if let Some(c) = char::from_u32(uni_char)
            && !c.is_control()
        {
            self.0.lock().unwrap().push(c);
        }
    }
}

pub struct Video {
    window: Window,
    buf: Vec<u32>,
    chars: Arc<Mutex<Vec<char>>>,
    pad_repeat: PadRepeat,
    mouse_was_down: bool,
    title: String,
    fullscreen: bool,
    /// The window's size before full screen, to go back to.
    windowed: (usize, usize),
    cache_dir: Option<std::path::PathBuf>,
}

impl Video {
    /// Open a resizable window of `w` x `h` client pixels.
    pub fn new(title: &str, w: usize, h: usize) -> Result<Self> {
        Ok(Self::wrap(Self::open(title, w, h, false)?, title, (w, h), false))
    }

    /// `--fullscreen` (and F11): a borderless window covering the display at its top-left corner
    /// (the display size where the platform reports it, else `w` x `h`).
    pub fn new_fullscreen(title: &str, w: usize, h: usize) -> Result<Self> {
        let (dw, dh) = display_size().unwrap_or((w, h));
        let mut window = Self::open(title, dw, dh, true)?;
        window.set_position(0, 0);
        Ok(Self::wrap(window, title, (w, h), true))
    }

    fn wrap(window: Window, title: &str, windowed: (usize, usize), fullscreen: bool) -> Self {
        let chars = Arc::new(Mutex::new(Vec::new()));
        let mut v = Video {
            window,
            buf: Vec::new(),
            chars,
            pad_repeat: PadRepeat::new(&crate::input::GC_BUTTONS),
            mouse_was_down: false,
            title: title.to_string(),
            fullscreen,
            windowed,
            cache_dir: None,
        };
        v.window.set_input_callback(Box::new(CharSink(v.chars.clone())));
        v
    }

    fn open(title: &str, w: usize, h: usize, borderless: bool) -> Result<Window> {
        let opts = WindowOptions {
            resize: !borderless,
            borderless,
            title: !borderless,
            scale: Scale::X1,
            scale_mode: ScaleMode::Stretch,
            ..WindowOptions::default()
        };
        let mut window = Window::new(title, w, h, opts).map_err(|e| anyhow!("creating window: {e}"))?;
        // minifb rate-limits update() to 250 fps by default; pacing is ours.
        window.set_target_fps(0);
        Ok(window)
    }

    /// The Pear icon where the platform allows it (`basket_app::icon`); `cache_dir` holds the
    /// `.ico` Windows loads from disk.
    pub fn set_brand_icon(&mut self, cache_dir: Option<&std::path::Path>) {
        self.cache_dir = cache_dir.map(|p| p.to_path_buf());
        crate::icon::install(&mut self.window, cache_dir, &crate::brand::ICON);
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// The window size to remember (the windowed one while full screen).
    pub fn windowed_size(&self) -> (usize, usize) {
        if self.fullscreen { self.windowed } else { self.size() }
    }

    /// Full screen on or off: the window is opened again, borderless at the display's size or
    /// at the size it had before.
    pub fn set_fullscreen(&mut self, on: bool) -> Result<()> {
        if on == self.fullscreen {
            return Ok(());
        }
        let window = if on {
            self.windowed = self.size();
            let (w, h) = self.windowed;
            let (dw, dh) = display_size().unwrap_or((w, h));
            let mut win = Self::open(&self.title, dw, dh, true)?;
            win.set_position(0, 0);
            win
        } else {
            let (w, h) = self.windowed;
            let mut win = Self::open(&self.title, w, h, false)?;
            win.set_position(80, 60);
            win
        };
        self.window = window;
        self.window.set_input_callback(Box::new(CharSink(self.chars.clone())));
        self.fullscreen = on;
        self.mouse_was_down = true; // the click that asked for it is not a new click
        let dir = self.cache_dir.clone();
        crate::icon::install(&mut self.window, dir.as_deref(), &crate::brand::ICON);
        Ok(())
    }

    /// Current client size.
    pub fn size(&self) -> (usize, usize) {
        let (w, h) = self.window.get_size();
        (w.max(1), h.max(1))
    }

    /// Present a window-resolution canvas (it is resized to the window first by the caller).
    pub fn present_canvas(&mut self, canvas: &Canvas) -> Result<()> {
        let (w, h) = self.size();
        canvas.to_0rgb(&mut self.buf);
        if self.buf.len() != w * h {
            // the window changed size between layout and present; draw next frame instead
            self.window.update();
            return Ok(());
        }
        self.window.update_with_buffer(&self.buf, w, h).map_err(|e| anyhow!("presenting canvas: {e}"))
    }

    /// Pump window events without redrawing.
    pub fn poll(&mut self) {
        self.window.update();
    }

    pub fn is_open(&self) -> bool {
        self.window.is_open()
    }

    pub fn set_title(&mut self, title: &str) {
        if self.title != title {
            self.title = title.to_string();
            self.window.set_title(title);
        }
    }

    /// Everything that happened since the last update, as the screens want it. `map` is the
    /// keyboard layout and `pads` the gamepads (all on the one port).
    pub fn gather_input(&mut self, map: &KeyMap, pads: &[PadPoll], now: Instant) -> UiInput {
        let pressed = self.window.get_keys_pressed(KeyRepeat::No);
        let repeated = self.window.get_keys_pressed(KeyRepeat::Yes);
        let down = self.window.get_keys();
        let chars: Vec<char> = std::mem::take(&mut *self.chars.lock().unwrap());
        let mouse = self.window.get_mouse_pos(MouseMode::Pass).unwrap_or((-1.0, -1.0));
        let mouse_down = self.window.get_mouse_down(MouseButton::Left);
        let clicked = mouse_down && !self.mouse_was_down;
        self.mouse_was_down = mouse_down;
        let wheel = self.window.get_scroll_wheel().map(|(_, y)| y).unwrap_or(0.0);
        // the menus follow player 1 (the keyboard and the pads on port 1)
        let pad = pads.first().cloned().unwrap_or_default();
        let (pad_pressed, pad_repeated) = self.pad_repeat.update(pad.mask, now);
        let acts = actions(map, &pressed, &repeated, pad_pressed, pad_repeated);
        let game_mask = crate::input::sanitize(map.mask(|k| down.contains(&k)) | pad.mask);
        // rebinding in Settings, and Guide to pause, take a button from any player's pad
        let mut pad_buttons = pad.pressed;
        for b in pads.iter().skip(1).flat_map(|p| &p.pressed) {
            if !pad_buttons.contains(b) {
                pad_buttons.push(*b);
            }
        }
        UiInput { pressed, repeated, down, chars, mouse, mouse_down, clicked, wheel, actions: acts, pad_buttons, game_mask }
    }
}
