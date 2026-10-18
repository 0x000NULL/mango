//! The game window (Olive's desktop mocks `Olive-Desk-Play` and `-Pause`, night theme): a 56 px
//! head, the picture centred, and a 44 px foot of key hints. Nothing is ever drawn over the
//! picture but the pause scrim.
//!
//! The picture is the renderer's frame (the VI's size, 640x480 and so on, times the GPU's render
//! scale) shown at 4:3, whatever the resolution (CORE-ABI v1.3): Integer scales the lines by a
//! whole number (480 lines count as 240) and fits the width to 4:3; Fill takes the largest 4:3
//! rectangle that fits.
//!
//! * Playing: head `‹ Library`, the status line (`<game> · 59.8 fps · 2× integer · 320×240`),
//!   Save state, Pause and Full screen buttons; foot Esc / F5 / F7 / Tab hints and
//!   `mango <version> · card written <HH:MM>`. With no GPU the status line says the software
//!   renderer draws.
//! * Paused: the picture under a 62 % black scrim and the 400 px side panel: MANGO No.6 (the
//!   pixel face), Resume, the 2×2 grid (Save state, Load state…, Fast forward, Controls…), four
//!   slot thumbnails at 4:3, Screen (Integer · N× | Fill), Frame queue (2 fields | Off),
//!   Renderer (GPU | Software), Quit to library.
//! * Resume: the picture of where the last session quit, scrimmed, and a panel asking whether
//!   to resume or start over.
//!
//! Driven like every screen: `update(&input, &view)` reports an [`Outcome`] for the app, then
//! `render(&mut canvas, &view)` draws; the rectangles of the last render answer the mouse.

use crate::overlay::{pixel_height, pixel_text, pixel_width};
use crate::settings::ScreenFit;
use crate::slots::SlotSet;
use crate::ui::Rgb;
use crate::ui::canvas::Canvas;
use crate::ui::input::{Action, UiInput};
use crate::ui::text::Style;
use crate::ui::tokens::hex;
use minifb::Key;
use std::time::SystemTime;
use tiny_skia::{PathBuilder, Transform};

// --- the night theme of the mocks ---------------------------------------------------------------

pub const BG: Rgb = hex(0x141414);
pub const PANEL: Rgb = hex(0x1C1B19);
pub const INK: Rgb = hex(0xEDE6D6);
pub const RULE: Rgb = hex(0x3A3733);
pub const MUTED: Rgb = hex(0xA39D90);
pub const FADED: Rgb = hex(0x8C8679);
pub const SEED: Rgb = hex(0xE5483C);
/// The pause scrim: rgba(0, 0, 0, 0.62).
pub const SCRIM_ALPHA: f32 = 0.62;

pub const HEAD_H: f32 = 56.0;
pub const FOOT_H: f32 = 44.0;
pub const PAD_X: f32 = 24.0;
pub const PANEL_W: f32 = 400.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }
    fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

/// The 4:3 unit a frame `ph` lines tall is scaled by: 240 lines (a 480-line frame counts as
/// 240) and the width that makes them 4:3.
pub fn unit_4_3(ph: usize) -> (f32, f32) {
    let lines = if ph > 300 { ph / 2 } else { ph }.max(1) as f32;
    (lines * 4.0 / 3.0, lines)
}

/// Where a `pw` × `ph` frame goes in `area`, always at 4:3: the whole-number `fixed` scale of
/// its unit ([`unit_4_3`]; or the largest that fits) or, with `Fill`, the largest 4:3 rectangle.
/// The width `pw` does not change the shape. Returns the rectangle and the head's scale text.
pub fn picture_rect(area: Rect, fit: ScreenFit, fixed: Option<u32>, _pw: usize, ph: usize) -> (Rect, String) {
    let (sw, sh) = unit_4_3(ph);
    match fit {
        ScreenFit::Integer => {
            let max = ((area.w / sw).floor().min((area.h / sh).floor()) as u32).max(1);
            let s = fixed.map(|f| f.min(max)).unwrap_or(max).max(1) as f32;
            let (w, h) = ((sw * s).round(), sh * s);
            (
                Rect::new((area.x + (area.w - w) / 2.0).floor(), (area.y + (area.h - h) / 2.0).floor(), w, h),
                format!("{}× integer", s as u32),
            )
        }
        ScreenFit::Fill => {
            let k = (area.w / sw).min(area.h / sh).max(0.25);
            let (w, h) = ((sw * k).floor(), (sh * k).floor());
            (Rect::new((area.x + (area.w - w) / 2.0).floor(), (area.y + (area.h - h) / 2.0).floor(), w, h), "fill".to_string())
        }
    }
}

/// Nearest-neighbour blit of a `fw` x `fh` 0RGB picture into `r` (any size), clipped to the
/// canvas: the game's own colours, untouched.
pub fn blit_fit_rgb(cv: &mut Canvas, fb: &[u32], fw: usize, fh: usize, r: Rect) {
    let (x0, y0, w, h) = (r.x as i32, r.y as i32, r.w.max(1.0) as i32, r.h.max(1.0) as i32);
    let (cw, ch) = (cv.pix.width() as i32, cv.pix.height() as i32);
    let cols: Vec<usize> = (0..w).map(|dx| (dx as usize * fw / w as usize).min(fw - 1)).collect();
    let data = cv.pix.data_mut();
    for dy in 0..h {
        let y = y0 + dy;
        if y < 0 || y >= ch {
            continue;
        }
        let sy = (dy as usize * fh / h as usize).min(fh - 1);
        let row = &fb[sy * fw..(sy + 1) * fw];
        for (dx, &sx) in cols.iter().enumerate() {
            let x = x0 + dx as i32;
            if x < 0 || x >= cw {
                continue;
            }
            let c = row[sx];
            let i = (y as usize * cw as usize + x as usize) * 4;
            data[i] = (c >> 16) as u8;
            data[i + 1] = (c >> 8) as u8;
            data[i + 2] = c as u8;
            data[i + 3] = 255;
        }
    }
}

/// Nearest-neighbour blit of a `fw` x `fh` indexed picture into `r` (slot thumbnails).
pub fn blit_fit(cv: &mut Canvas, fb: &[u16], fw: usize, fh: usize, lut: &[u32], r: Rect) {
    let rgb: Vec<u32> = fb.iter().map(|&p| lut[(p & 0x7FFF) as usize]).collect();
    blit_fit_rgb(cv, &rgb, fw, fh, r);
}

/// Darken `r` with black at `alpha` (the scrim).
pub fn scrim(cv: &mut Canvas, r: Rect, alpha: f32) {
    let mut p = tiny_skia::Paint::default();
    p.set_color(tiny_skia::Color::from_rgba(0.0, 0.0, 0.0, alpha).unwrap_or(tiny_skia::Color::BLACK));
    if let Some(rr) =
        tiny_skia::Rect::from_xywh(r.x.max(0.0), r.y.max(0.0), r.w.min(cv.width() - r.x.max(0.0)), r.h.min(cv.height() - r.y.max(0.0)))
    {
        cv.pix.fill_rect(rr, &p, Transform::identity(), None);
    }
}

// --- what the app shows ----------------------------------------------------------------------

/// Which face of the game window is up.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Playing,
    Paused,
    /// Resume where the last session quit, or start over.
    Resume,
}

/// Everything the window shows that the app owns.
pub struct View<'a> {
    /// The picture: the frame at its own size (or the resume point's 4:3 picture), 0RGB,
    /// `pic_w` x `pic_h`.
    pub pic: &'a [u32],
    pub pic_w: usize,
    pub pic_h: usize,
    pub game: &'a str,
    /// Frames shown per second.
    pub fps: f64,
    /// The frame queue is on (`runner`): emulation runs up to 2 fields ahead.
    pub queue: bool,
    /// The GPU renderer is chosen (Settings › Screen; it may have fallen back, `note`).
    pub gpu: bool,
    /// Why the GPU is not drawing although it was chosen.
    pub note: Option<&'a str>,
    pub slots: &'a SlotSet,
    /// The slot F5/F7 act on (1..=8).
    pub slot: u8,
    pub fast: bool,
    pub ff_label: &'static str,
    pub fit: ScreenFit,
    /// `--window-scale N` / Settings › Picture size; None = the largest that fits.
    pub fixed_scale: Option<u32>,
    /// When the memory card's file was last written (None: never).
    pub save_written: Option<SystemTime>,
    pub toast: Option<&'a str>,
    pub fullscreen: bool,
}

/// What the screen asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// Open the pause panel.
    Pause,
    /// Close it and play on.
    Resume,
    /// Save into the current slot.
    SaveState,
    /// Open the Save states screen.
    LoadStates,
    /// Load slot `n` (a thumbnail).
    LoadSlot(u8),
    /// Make slot `n` the current one.
    SelectSlot(u8),
    ToggleFast,
    /// Settings › Controls.
    Controls,
    SetFit(ScreenFit),
    /// The frame queue on (true) or off.
    SetQueue(bool),
    /// The picture: the VI's TV output (true) or the framebuffer.
    SetRenderer(bool),
    QuitToLibrary,
    FullScreen,
    /// The resume question's answer: true = resume.
    AnswerResume(bool),
}

/// Pause panel items, in ↑↓ order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Resume,
    SaveState,
    LoadState,
    FastForward,
    Controls,
    States,
    Screen,
    Queue,
    Renderer,
    Quit,
}

const ITEMS: [Item; 10] = [
    Item::Resume,
    Item::SaveState,
    Item::LoadState,
    Item::FastForward,
    Item::Controls,
    Item::States,
    Item::Screen,
    Item::Queue,
    Item::Renderer,
    Item::Quit,
];

/// A clickable thing of the last render.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Library,
    HeadSave,
    HeadPause,
    HeadFull,
    Item(Item),
    Slot(u8),
    Fit(ScreenFit),
    Queue(bool),
    Renderer(bool),
    ResumeYes,
    ResumeNo,
}

pub struct GameScreen {
    pub mode: Mode,
    /// Pause panel focus.
    pub focus: Item,
    hits: Vec<(Rect, Hit)>,
    /// Where the picture went in the last render.
    picture: Rect,
}

impl Default for GameScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl GameScreen {
    pub fn new() -> Self {
        GameScreen { mode: Mode::Playing, focus: Item::Resume, hits: Vec::new(), picture: Rect::default() }
    }

    /// Open the pause panel with Resume focused.
    pub fn pause(&mut self) {
        self.mode = Mode::Paused;
        self.focus = Item::Resume;
    }

    pub fn play(&mut self) {
        self.mode = Mode::Playing;
    }

    fn hit_at(&self, m: (f32, f32)) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(m)).map(|(_, h)| *h)
    }

    /// Where the picture went in the last render.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn picture(&self) -> Rect {
        self.picture
    }

    /// React to this frame's input (the app has already handled the hotkeys).
    pub fn update(&mut self, input: &UiInput, v: &View) -> Outcome {
        match self.mode.clone() {
            Mode::Playing => self.update_playing(input),
            Mode::Paused => self.update_paused(input, v),
            Mode::Resume => self.update_resume(input),
        }
    }

    fn update_playing(&mut self, input: &UiInput) -> Outcome {
        if !input.clicked {
            return Outcome::None;
        }
        match self.hit_at(input.mouse) {
            Some(Hit::Library) => Outcome::QuitToLibrary,
            Some(Hit::HeadSave) => Outcome::SaveState,
            Some(Hit::HeadPause) => Outcome::Pause,
            Some(Hit::HeadFull) => Outcome::FullScreen,
            _ => Outcome::None,
        }
    }

    fn activate(&mut self, item: Item, v: &View) -> Outcome {
        match item {
            Item::Resume => Outcome::Resume,
            Item::SaveState => Outcome::SaveState,
            Item::LoadState => Outcome::LoadStates,
            Item::FastForward => Outcome::ToggleFast,
            Item::Controls => Outcome::Controls,
            Item::States => {
                if v.slots.get(v.slot).is_some_and(|m| m.broken.is_none()) {
                    Outcome::LoadSlot(v.slot)
                } else {
                    Outcome::None
                }
            }
            Item::Screen => Outcome::SetFit(if v.fit == ScreenFit::Integer { ScreenFit::Fill } else { ScreenFit::Integer }),
            Item::Queue => Outcome::SetQueue(!v.queue),
            Item::Renderer => Outcome::SetRenderer(!v.gpu),
            Item::Quit => Outcome::QuitToLibrary,
        }
    }

    fn update_paused(&mut self, input: &UiInput, v: &View) -> Outcome {
        let items = ITEMS;
        if input.clicked {
            match self.hit_at(input.mouse) {
                Some(Hit::Library) => return Outcome::QuitToLibrary,
                Some(Hit::Item(i)) => {
                    self.focus = i;
                    return self.activate(i, v);
                }
                Some(Hit::Slot(n)) => {
                    self.focus = Item::States;
                    return if v.slot == n { self.activate(Item::States, v) } else { Outcome::SelectSlot(n) };
                }
                Some(Hit::Fit(f)) => {
                    self.focus = Item::Screen;
                    return Outcome::SetFit(f);
                }
                Some(Hit::Queue(on)) => {
                    self.focus = Item::Queue;
                    return Outcome::SetQueue(on);
                }
                Some(Hit::Renderer(gpu)) => {
                    self.focus = Item::Renderer;
                    return Outcome::SetRenderer(gpu);
                }
                _ => {}
            }
        }
        let pos = items.iter().position(|i| *i == self.focus).unwrap_or(0);
        for a in &input.actions {
            match a {
                Action::Up => self.focus = items[pos.saturating_sub(1)],
                Action::Down => self.focus = items[(pos + 1).min(items.len() - 1)],
                Action::Left | Action::Right => {
                    let right = *a == Action::Right;
                    match self.focus {
                        Item::SaveState if right => self.focus = Item::LoadState,
                        Item::LoadState if !right => self.focus = Item::SaveState,
                        Item::FastForward if right => self.focus = Item::Controls,
                        Item::Controls if !right => self.focus = Item::FastForward,
                        Item::States => {
                            let n = if right { (v.slot % 8) + 1 } else { (v.slot + 6) % 8 + 1 };
                            return Outcome::SelectSlot(n);
                        }
                        Item::Screen => return Outcome::SetFit(if right { ScreenFit::Fill } else { ScreenFit::Integer }),
                        Item::Queue => return Outcome::SetQueue(!right),
                        Item::Renderer => return Outcome::SetRenderer(!right),
                        _ => {}
                    }
                }
                Action::Back => return Outcome::Resume,
                _ => {}
            }
        }
        if input.pressed(Key::Enter) || input.pressed(Key::NumPadEnter) || input.action(Action::Confirm) {
            return self.activate(self.focus, v);
        }
        Outcome::None
    }

    fn update_resume(&mut self, input: &UiInput) -> Outcome {
        if input.clicked {
            match self.hit_at(input.mouse) {
                Some(Hit::ResumeYes) => return Outcome::AnswerResume(true),
                Some(Hit::ResumeNo) => return Outcome::AnswerResume(false),
                _ => {}
            }
        }
        if input.pressed(Key::Enter) || input.pressed(Key::NumPadEnter) || input.action(Action::Confirm) || input.action(Action::Start) {
            return Outcome::AnswerResume(true);
        }
        if input.pressed(Key::Escape) || input.action(Action::Back) {
            return Outcome::AnswerResume(false);
        }
        Outcome::None
    }

    // --- render ------------------------------------------------------------------------------

    pub fn render(&mut self, cv: &mut Canvas, v: &View) {
        self.hits.clear();
        let (w, h) = (cv.width(), cv.height());
        cv.clear(BG);
        let side = !matches!(self.mode, Mode::Playing);
        let main = Rect::new(0.0, HEAD_H, if side { (w - PANEL_W).max(160.0) } else { w }, (h - HEAD_H - FOOT_H).max(1.0));
        let (pic, scale_text) = picture_rect(main, v.fit, v.fixed_scale, v.pic_w, v.pic_h);
        self.picture = pic;
        cv.set_clip(Some(crate::ui::canvas::Clip { x: main.x as i32, y: main.y as i32, w: main.w as i32, h: main.h as i32 }));
        blit_fit_rgb(cv, v.pic, v.pic_w, v.pic_h, pic);
        cv.set_clip(None);
        if matches!(self.mode, Mode::Paused | Mode::Resume) {
            scrim(cv, main, SCRIM_ALPHA);
        }
        self.head(cv, v, &scale_text);
        let panel = Rect::new(w - PANEL_W, HEAD_H, PANEL_W, h - HEAD_H - FOOT_H);
        match self.mode.clone() {
            Mode::Playing => {}
            Mode::Paused => self.paused_panel(cv, v, panel, &scale_text),
            Mode::Resume => self.resume_panel(cv, v, panel),
        }
        self.foot(cv, v);
    }

    fn head(&mut self, cv: &mut Canvas, v: &View, scale_text: &str) {
        let w = cv.width();
        cv.fill_rect(0.0, 0.0, w, HEAD_H, BG);
        cv.fill_rect(0.0, HEAD_H - 1.0, w, 1.0, RULE);
        let cy = (HEAD_H - 1.0) / 2.0;
        // ‹ Library
        let link = Style::interface(15.0).color(MUTED);
        chevron(cv, PAD_X, cy, 18.0, MUTED);
        let lw = text_mid(cv, PAD_X + 24.0, cy, "Library", &link);
        self.hits.push((Rect::new(PAD_X - 4.0, cy - 22.0, lw + 32.0, 44.0), Hit::Library));
        let mut right = w - PAD_X;
        if self.mode == Mode::Playing {
            // Full screen, Pause, Save state (right to left)
            // pressed (ink) while the window is full screen
            let full = Rect::new(right - 44.0, cy - 22.0, 44.0, 44.0);
            frame(cv, full, 1.5, if v.fullscreen { INK } else { RULE });
            fullscreen_icon(cv, full.x + 12.0, full.y + 12.0, 20.0, if v.fullscreen { INK } else { MUTED });
            self.hits.push((full, Hit::HeadFull));
            right = full.x - 16.0;
            let pause = Rect::new(right - 44.0, cy - 22.0, 44.0, 44.0);
            frame(cv, pause, 1.5, INK);
            pause_icon(cv, pause.x + 13.0, pause.y + 13.0, 18.0, INK);
            self.hits.push((pause, Hit::HeadPause));
            right = pause.x - 16.0;
            let st = Style::interface(14.0).color(INK);
            let bw = cv.measure("Save state", &st) + 28.0;
            let save = Rect::new(right - bw, cy - 20.0, bw, 40.0);
            frame(cv, save, 1.5, INK);
            text_mid(cv, save.x + 14.0, save.cy(), "Save state", &st);
            self.hits.push((save, Hit::HeadSave));
            right = save.x - 16.0;
        }
        // the status, centred in the space between
        let left = PAD_X + 24.0 + lw + 16.0;
        let status = match (&self.mode, v.toast) {
            (Mode::Playing, Some(t)) => t.to_string(),
            (Mode::Playing, None) => {
                let mut s = format!("{} · {:.1} fps · {} · {}×{}", v.game, v.fps, scale_text, v.pic_w, v.pic_h);
                if let Some(note) = v.note {
                    s.push_str(&format!(" · {note}"));
                }
                if v.fast {
                    s.push_str(&format!(" · fast forward {}", v.ff_label));
                }
                s
            }
            (Mode::Paused, Some(t)) => format!("{} · {t}", v.game),
            (Mode::Paused, None) | (Mode::Resume, _) => format!("{} · paused", v.game),
        };
        let st = Style::data(12.0).color(if v.toast.is_some() && matches!(self.mode, Mode::Playing | Mode::Paused) { INK } else { MUTED });
        let max = (right - left).max(40.0);
        let status = cv.fonts.ellipsize(&st, &status, max);
        let sw = cv.measure(&status, &st);
        // centred on the window when there is room, else in the free span
        let x = ((w - sw) / 2.0).clamp(left, (right - sw).max(left));
        text_mid(cv, x, cy, &status, &st);
    }

    fn foot(&mut self, cv: &mut Canvas, v: &View) {
        let (w, h) = (cv.width(), cv.height());
        let y0 = h - FOOT_H;
        cv.fill_rect(0.0, y0, w, FOOT_H, BG);
        cv.fill_rect(0.0, y0, w, 1.0, RULE);
        let cy = y0 + (FOOT_H + 1.0) / 2.0;
        let hints: Vec<(&str, &str)> = match &self.mode {
            Mode::Playing => vec![("Esc", "Pause"), ("F5", "Save state"), ("F7", "Load state"), ("Tab", "Fast forward")],
            Mode::Paused => vec![("Esc", "Resume"), ("↑↓", "Move"), ("Enter", "Choose")],
            Mode::Resume => vec![("Enter", "Resume"), ("Esc", "Start over")],
        };
        let verb = Style::interface(13.0).color(MUTED);
        let mut x = PAD_X;
        for (k, label) in hints {
            x += kcap(cv, x, cy, k, MUTED) + 8.0;
            x += text_mid(cv, x, cy, label, &verb) + 20.0;
        }
        let mut right = format!("mango {}", env!("CARGO_PKG_VERSION"));
        if self.mode == Mode::Playing
            && let Some(t) = v.save_written
        {
            right.push_str(&format!(" · card written {}", when(t)));
        }
        let st = Style::data(11.0).color(FADED);
        let rw = cv.measure(&right, &st);
        if w - PAD_X - rw > x {
            text_mid(cv, w - PAD_X - rw, cy, &right, &st);
        }
    }

    /// The side panel's frame: panel colour and the 2 px ink rule on its left.
    fn panel_frame(cv: &mut Canvas, p: Rect) {
        cv.fill_rect(p.x, p.y, p.w, p.h, PANEL);
        cv.fill_rect(p.x, p.y, 2.0, p.h, INK);
    }

    /// MANGO No.6 in the pixel face, and the mono line under it. Returns the y below.
    fn panel_head(cv: &mut Canvas, x: f32, y: f32, w: f32, sub: &str) -> f32 {
        // Silkscreen 24 px (bold) for the name, 16 px for the number: caps 15 and 10 px tall
        let (s1, s2) = (3.0, 2.0);
        let base = y + 4.0 + pixel_height(s1);
        pixel_text(cv, x, base - pixel_height(s1), crate::brand::WORDMARK, s1, INK);
        // bold: the name drawn twice, a dot apart
        pixel_text(cv, x + 1.0, base - pixel_height(s1), crate::brand::WORDMARK, s1, INK);
        let nw = pixel_width(crate::brand::NUMBER, s2);
        pixel_text(cv, x + w - nw, base - pixel_height(s2), crate::brand::NUMBER, s2, SEED);
        let st = Style::data(12.0).color(MUTED);
        let sub = cv.fonts.ellipsize(&st, sub, w);
        cv.text(x, base + 10.0, &sub, &st);
        base + 10.0 + 16.0
    }

    fn focus_ring(&self, cv: &mut Canvas, item: Item, r: Rect) {
        if self.focus == item {
            ring(cv, r);
        }
    }

    fn paused_panel(&mut self, cv: &mut Canvas, v: &View, p: Rect, scale_text: &str) {
        Self::panel_frame(cv, p);
        let (x, w) = (p.x + 2.0 + PAD_X, p.w - 2.0 - 2.0 * PAD_X);
        // the mock's spacing from 800 px windows up; closer rows on short ones (640 at least)
        let tight = p.h < 640.0;
        let (gap, row_h) = if tight { (8.0, 44.0) } else { (16.0, 52.0) };
        let mut y = Self::panel_head(cv, x, p.y + PAD_X, w, &format!("paused · {}", v.game)) + gap;

        // Resume
        let r = Rect::new(x, y, w, 52.0);
        cv.fill_rect(r.x, r.y, r.w, r.h, INK);
        let st = Style::interface_bold(18.0).color(BG);
        let tw = cv.measure("Resume", &st);
        let kw = kcap_width(cv, "Esc");
        let x0 = r.x + (r.w - tw - 12.0 - kw) / 2.0;
        text_mid(cv, x0, r.cy(), "Resume", &st);
        kcap(cv, x0 + tw + 12.0, r.cy(), "Esc", BG);
        self.hits.push((r, Hit::Item(Item::Resume)));
        self.focus_ring(cv, Item::Resume, r);
        y += 52.0 + gap;

        // the 2x2 grid
        let gw = ((w - 8.0) / 2.0).floor();
        let ff = format!("Fast forward {}", v.ff_label);
        let cells: [(Item, &str, Option<&str>); 4] = [
            (Item::SaveState, "Save state", Some("F5")),
            (Item::LoadState, "Load state…", Some("F7")),
            (Item::FastForward, ff.as_str(), Some("Tab")),
            (Item::Controls, "Controls…", None),
        ];
        for (i, (item, label, key)) in cells.iter().enumerate() {
            let r = Rect::new(x + (i % 2) as f32 * (gw + 8.0), y + (i / 2) as f32 * 52.0, gw, 44.0);
            let on = *item == Item::FastForward && v.fast;
            if on {
                cv.fill_rect(r.x, r.y, r.w, r.h, INK);
            } else {
                frame(cv, r, 1.5, INK);
            }
            let st = Style::interface(14.0).color(if on { BG } else { INK });
            text_mid(cv, r.x + 12.0, r.cy(), label, &st);
            if let Some(k) = key {
                let kw = kcap_width(cv, k);
                kcap(cv, r.x + r.w - 12.0 - kw, r.cy(), k, if on { BG } else { MUTED });
            }
            self.hits.push((r, Hit::Item(*item)));
            self.focus_ring(cv, *item, r);
        }
        y += 44.0 + 8.0 + 44.0 + gap;

        // States: the page of four holding the current slot (4:3)
        let label = Style::label().size(11.0).color(MUTED);
        cv.text(x, y, "States", &label);
        y += 14.0 + 8.0;
        let cw = ((w - 3.0 * 8.0) / 4.0).floor();
        let th = (cw * 3.0 / 4.0).round();
        let first = (v.slot.max(1) - 1) / 4 * 4 + 1;
        let states_top = y;
        for i in 0..4u8 {
            let n = first + i;
            let r = Rect::new(x + i as f32 * (cw + 8.0), y, cw, th);
            let sel = n == v.slot;
            let (caption, cap_color) = match v.slots.get(n) {
                Some(m) => {
                    let lut = crate::pixels::color_lut();
                    if m.broken.is_some() {
                        let grey: Vec<u16> = m.frame_full.iter().map(|&c| crate::pixels::grey555(c)).collect();
                        blit_fit(cv, &grey, crate::config::SCREEN_W, crate::config::SCREEN_H, lut, r);
                    } else {
                        blit_fit(cv, &m.frame_full, crate::config::SCREEN_W, crate::config::SCREEN_H, lut, r);
                    }
                    if sel {
                        frame(cv, Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0), 2.0, INK);
                    } else {
                        frame(cv, Rect::new(r.x - 1.0, r.y - 1.0, r.w + 2.0, r.h + 2.0), 1.0, RULE);
                    }
                    (format!("{n} · {}", when(m.saved_at)), if sel { INK } else { MUTED })
                }
                None => {
                    cv.dashed_rect(r.x, r.y, r.w, r.h, 1.5, 4.0, if sel { INK } else { RULE });
                    (format!("{n} · empty"), if sel { INK } else { FADED })
                }
            };
            cv.text(r.x, r.y + th + 6.0, &caption, &Style::data(10.0).color(cap_color));
            self.hits.push((Rect::new(r.x, r.y, r.w, th + 20.0), Hit::Slot(n)));
        }
        self.focus_ring(cv, Item::States, Rect::new(x, states_top, w, th + 20.0));
        y += th + 6.0 + 14.0 + gap;

        // Screen, Frame queue
        cv.fill_rect(x, y, w, 1.0, RULE);
        let lab = Style::label().size(11.0).color(MUTED);
        // Screen: Integer · N× | Fill
        let row = Rect::new(x, y, w, row_h);
        text_mid(cv, x, row.cy(), "Screen", &lab);
        let int_label = if v.fit == ScreenFit::Integer {
            format!("Integer · {}", scale_text.trim_end_matches(" integer"))
        } else {
            "Integer".to_string()
        };
        let segs = segmented(cv, x + w, row.cy(), &[int_label.as_str(), "Fill"], if v.fit == ScreenFit::Integer { 0 } else { 1 });
        self.hits.push((segs[0], Hit::Fit(ScreenFit::Integer)));
        self.hits.push((segs[1], Hit::Fit(ScreenFit::Fill)));
        self.focus_ring(cv, Item::Screen, Rect::new(segs[0].x, segs[0].y, segs[1].x + segs[1].w - segs[0].x, segs[0].h));
        y += row_h;
        cv.fill_rect(x, y - 1.0, w, 1.0, RULE);
        // Frame queue: 2 fields | Off
        let row = Rect::new(x, y, w, row_h);
        text_mid(cv, x, row.cy(), "Frame queue", &lab);
        let segs = segmented(cv, x + w, row.cy(), &["2 fields", "Off"], if v.queue { 0 } else { 1 });
        self.hits.push((segs[0], Hit::Queue(true)));
        self.hits.push((segs[1], Hit::Queue(false)));
        self.focus_ring(cv, Item::Queue, Rect::new(segs[0].x, segs[0].y, segs[1].x + segs[1].w - segs[0].x, segs[0].h));
        y += row_h;
        cv.fill_rect(x, y - 1.0, w, 1.0, RULE);
        // Renderer: GPU | Software
        let row = Rect::new(x, y, w, row_h);
        text_mid(cv, x, row.cy(), "Renderer", &lab);
        let segs = segmented(cv, x + w, row.cy(), &["GPU", "Software"], if v.gpu { 0 } else { 1 });
        self.hits.push((segs[0], Hit::Renderer(true)));
        self.hits.push((segs[1], Hit::Renderer(false)));
        self.focus_ring(cv, Item::Renderer, Rect::new(segs[0].x, segs[0].y, segs[1].x + segs[1].w - segs[0].x, segs[0].h));
        y += row_h;
        cv.fill_rect(x, y - 1.0, w, 1.0, RULE);

        // Quit to library · save written
        let by = (p.y + p.h - if tight { 22.0 } else { PAD_X + 22.0 }).max(y + 22.0);
        let st = Style::interface(15.0).color(MUTED);
        let qw = text_mid(cv, x, by, "Quit to library", &st);
        cv.fill_rect(x, by + 9.0, qw, 1.0, MUTED);
        let q = Rect::new(x, by - 22.0, qw, 44.0);
        self.hits.push((q, Hit::Item(Item::Quit)));
        self.focus_ring(cv, Item::Quit, Rect::new(x - 4.0, by - 14.0, qw + 8.0, 28.0));
        if let Some(t) = v.save_written {
            let s = format!("card written {}", when(t));
            let st = Style::data(11.0).color(FADED);
            let sw = cv.measure(&s, &st);
            text_mid(cv, x + w - sw, by, &s, &st);
        }
    }

    fn resume_panel(&mut self, cv: &mut Canvas, v: &View, p: Rect) {
        Self::panel_frame(cv, p);
        let (x, w) = (p.x + 2.0 + PAD_X, p.w - 2.0 - 2.0 * PAD_X);
        let mut y = Self::panel_head(cv, x, p.y + PAD_X, w, &format!("{} · where you left off", v.game)) + 16.0;
        let title = Style::display(34.0).color(INK);
        cv.text(x, y - 4.0, "Resume?", &title);
        y += 34.0 + 14.0;
        let reading = Style::reading(15.0).color(MUTED);
        y += cv.paragraph(
            x,
            y,
            w,
            "The picture is where you quit last time. Resume from there, or start the game from the beginning.",
            &reading,
            1.45,
            4,
        ) + 16.0;
        let r = Rect::new(x, y, w, 52.0);
        cv.fill_rect(r.x, r.y, r.w, r.h, INK);
        let st = Style::interface_bold(18.0).color(BG);
        let tw = cv.measure("Resume", &st);
        let kw = kcap_width(cv, "Enter");
        let x0 = r.x + (r.w - tw - 12.0 - kw) / 2.0;
        text_mid(cv, x0, r.cy(), "Resume", &st);
        kcap(cv, x0 + tw + 12.0, r.cy(), "Enter", BG);
        self.hits.push((r, Hit::ResumeYes));
        y += 52.0 + 8.0;
        let r = Rect::new(x, y, w, 44.0);
        frame(cv, r, 1.5, INK);
        let st = Style::interface(14.0).color(INK);
        text_mid(cv, r.x + 12.0, r.cy(), "Start over", &st);
        let kw = kcap_width(cv, "Esc");
        kcap(cv, r.x + r.w - 12.0 - kw, r.cy(), "Esc", MUTED);
        self.hits.push((r, Hit::ResumeNo));
    }
}

// --- small parts ---------------------------------------------------------------------------------

/// `HH:MM` today, else the day (`Oct 3`).
pub fn when(t: SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = t.into();
    when_at(local, chrono::Local::now())
}

pub fn when_at<Tz: chrono::TimeZone>(t: chrono::DateTime<Tz>, now: chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    if t.date_naive() == now.date_naive() { t.format("%H:%M").to_string() } else { t.format("%b %-d").to_string() }
}

/// Text vertically centred on `cy`. Returns its width.
fn text_mid(cv: &mut Canvas, x: f32, cy: f32, text: &str, st: &Style) -> f32 {
    let (asc, desc, _) = cv.fonts.line_metrics(st.face, st.size);
    cv.text_baseline(x, (cy + (asc - desc) / 2.0).round(), text, st)
}

/// A rectangle outline `t` px thick, inside `r`.
fn frame(cv: &mut Canvas, r: Rect, t: f32, c: Rgb) {
    cv.fill_rect(r.x, r.y, r.w, t, c);
    cv.fill_rect(r.x, r.y + r.h - t, r.w, t, c);
    cv.fill_rect(r.x, r.y, t, r.h, c);
    cv.fill_rect(r.x + r.w - t, r.y, t, r.h, c);
}

/// The focus mark: a 3 px ink outline 3 px outside `r`.
fn ring(cv: &mut Canvas, r: Rect) {
    frame(cv, Rect::new(r.x - 6.0, r.y - 6.0, r.w + 12.0, r.h + 12.0), 3.0, INK);
}

fn kcap_width(cv: &mut Canvas, label: &str) -> f32 {
    (cv.measure(label, &Style::data(12.0)) + 12.0).max(26.0).round()
}

/// The mocks' keycap: mono 12, at least 26×24, a 1.5 px border in the text colour. Centred on
/// `cy`; returns its width.
fn kcap(cv: &mut Canvas, x: f32, cy: f32, label: &str, c: Rgb) -> f32 {
    let w = kcap_width(cv, label);
    let r = Rect::new(x, (cy - 12.0).round(), w, 24.0);
    frame(cv, r, 1.5, c);
    let st = Style::data(12.0).color(c);
    let tw = cv.measure(label, &st);
    text_mid(cv, x + (w - tw) / 2.0, r.cy(), label, &st);
    w
}

/// A segmented control ending at `right`, centred on `cy`: 36 px buttons in a 1.5 px ink frame,
/// the chosen one ink with dark text. Returns the buttons' rectangles.
fn segmented(cv: &mut Canvas, right: f32, cy: f32, labels: &[&str], chosen: usize) -> Vec<Rect> {
    let st = Style::interface(13.0);
    let widths: Vec<f32> = labels.iter().map(|l| cv.measure(l, &st) + 24.0).collect();
    let total: f32 = widths.iter().sum::<f32>() + 3.0;
    let outer = Rect::new((right - total).round(), (cy - 19.5).round(), total, 39.0);
    frame(cv, outer, 1.5, INK);
    let mut x = outer.x + 1.5;
    let mut out = Vec::new();
    for (i, (l, bw)) in labels.iter().zip(&widths).enumerate() {
        let r = Rect::new(x, outer.y + 1.5, *bw, 36.0);
        if i == chosen {
            cv.fill_rect(r.x, r.y, r.w, r.h, INK);
        }
        text_mid(cv, r.x + 12.0, r.cy(), l, &st.color(if i == chosen { BG } else { INK }));
        out.push(r);
        x += bw;
    }
    out
}

/// `‹` (the mocks' 24-unit chevron) in a `size` box whose left edge is `x`, centred on `cy`.
fn chevron(cv: &mut Canvas, x: f32, cy: f32, size: f32, c: Rgb) {
    let k = size / 24.0;
    let (ox, oy) = (x, cy - size / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(ox + 15.0 * k, oy + 5.0 * k);
    pb.line_to(ox + 8.0 * k, oy + 12.0 * k);
    pb.line_to(ox + 15.0 * k, oy + 19.0 * k);
    if let Some(p) = pb.finish() {
        cv.stroke_path(&p, 1.8, c, true, Transform::identity());
    }
}

fn pause_icon(cv: &mut Canvas, x: f32, y: f32, size: f32, c: Rgb) {
    let k = size / 24.0;
    cv.fill_rect(x + 6.0 * k, y + 5.0 * k, 4.0 * k, 14.0 * k, c);
    cv.fill_rect(x + 14.0 * k, y + 5.0 * k, 4.0 * k, 14.0 * k, c);
}

fn fullscreen_icon(cv: &mut Canvas, x: f32, y: f32, size: f32, c: Rgb) {
    let k = size / 24.0;
    let mut pb = PathBuilder::new();
    let pt = |a: f32, b: f32| (x + a * k, y + b * k);
    for corner in [
        [(4.0, 9.0), (4.0, 4.0), (9.0, 4.0)],
        [(20.0, 9.0), (20.0, 4.0), (15.0, 4.0)],
        [(4.0, 15.0), (4.0, 20.0), (9.0, 20.0)],
        [(20.0, 15.0), (20.0, 20.0), (15.0, 20.0)],
    ] {
        let (a, b, d) = (pt(corner[0].0, corner[0].1), pt(corner[1].0, corner[1].1), pt(corner[2].0, corner[2].1));
        pb.move_to(a.0, a.1);
        pb.line_to(b.0, b.1);
        pb.line_to(d.0, d.1);
    }
    if let Some(p) = pb.finish() {
        cv.stroke_path(&p, 1.8, c, true, Transform::identity());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::SlotSet;
    use crate::ui::text::Fonts;

    /// A 320x240 frame: the top half red, the bottom half blue.
    fn picture() -> Vec<u32> {
        (0..320 * 240).map(|i| if i < 320 * 120 { 0xC00000 } else { 0x0000C0 }).collect()
    }

    pub fn view<'a>(pic: &'a [u32], slots: &'a SlotSet) -> View<'a> {
        View {
            pic,
            pic_w: 320,
            pic_h: 240,
            game: "Hello",
            fps: 59.83,
            queue: true,
            gpu: true,
            note: None,
            slots,
            slot: 1,
            fast: false,
            ff_label: "2×",
            fit: ScreenFit::Integer,
            fixed_scale: None,
            save_written: None,
            toast: None,
            fullscreen: false,
        }
    }

    #[test]
    fn every_mode_is_shown_at_4_3() {
        let main = Rect::new(0.0, HEAD_H, 1280.0, 800.0 - HEAD_H - FOOT_H);
        // 320x240 in 1280x700: 2× (3× would be 720 tall)
        let (r, t) = picture_rect(main, ScreenFit::Integer, None, 320, 240);
        assert_eq!((r.x, r.y, r.w, r.h), (320.0, 166.0, 640.0, 480.0));
        assert_eq!(t, "2× integer");
        // 256, 368 and 512 across, 480 lines: the same 4:3 rectangle
        for (w, h) in [(256, 240), (368, 240), (512, 240), (640, 480)] {
            let (r, _) = picture_rect(main, ScreenFit::Integer, None, w, h);
            assert_eq!((r.w, r.h), (640.0, 480.0), "{w}x{h}");
        }
        let (r, t) = picture_rect(main, ScreenFit::Fill, None, 368, 240);
        assert_eq!((r.h, t.as_str()), (700.0, "fill"));
        assert!((r.w / r.h - 4.0 / 3.0).abs() < 0.01, "{}", r.w);
        let (r, _) = picture_rect(main, ScreenFit::Integer, Some(1), 640, 240);
        assert_eq!((r.w, r.h), (320.0, 240.0));
    }

    #[test]
    fn blits_keep_the_colours() {
        let mut cv = Canvas::new(400, 300, Fonts::new());
        cv.clear(BG);
        let pic = [0x123456u32, 0xABCDEF, 0x010203, 0xFEDCBA];
        blit_fit_rgb(&mut cv, &pic, 2, 2, Rect::new(10.0, 10.0, 4.0, 4.0));
        assert_eq!(cv.pixel(10, 10), [0x12, 0x34, 0x56]);
        assert_eq!(cv.pixel(13, 10), [0xAB, 0xCD, 0xEF]);
        assert_eq!(cv.pixel(13, 13), [0xFE, 0xDC, 0xBA]);
        assert_eq!(cv.pixel(9, 10), BG);
        blit_fit(&mut cv, &[0x001F, 0x7C00], 2, 1, crate::pixels::color_lut(), Rect::new(0.0, 0.0, 2.0, 1.0));
        assert_eq!((cv.pixel(0, 0), cv.pixel(1, 0)), ([255, 0, 0], [0, 0, 255]));
    }

    #[test]
    fn pause_navigation_and_activation() {
        let pic = picture();
        let slots = SlotSet::default();
        let mut v = view(&pic, &slots);
        let mut s = GameScreen::new();
        s.pause();
        let act = |a: Action| UiInput { actions: vec![a], ..UiInput::default() };
        let enter = UiInput { pressed: vec![Key::Enter], ..UiInput::default() };
        assert_eq!(s.update(&enter, &v), Outcome::Resume, "Resume is focused first");
        s.update(&act(Action::Down), &v);
        assert_eq!((s.focus, s.update(&enter, &v)), (Item::SaveState, Outcome::SaveState));
        s.update(&act(Action::Right), &v);
        assert_eq!((s.focus, s.update(&enter, &v)), (Item::LoadState, Outcome::LoadStates));
        s.update(&act(Action::Down), &v);
        assert_eq!((s.focus, s.update(&enter, &v)), (Item::FastForward, Outcome::ToggleFast));
        s.update(&act(Action::Down), &v);
        s.update(&act(Action::Down), &v);
        assert_eq!(s.focus, Item::States);
        assert_eq!(s.update(&act(Action::Right), &v), Outcome::SelectSlot(2));
        assert_eq!(s.update(&act(Action::Left), &v), Outcome::SelectSlot(8), "wraps");
        assert_eq!(s.update(&enter, &v), Outcome::None, "an empty slot does not load");
        s.update(&act(Action::Down), &v);
        assert_eq!(s.update(&enter, &v), Outcome::SetFit(ScreenFit::Fill));
        assert_eq!(s.update(&act(Action::Left), &v), Outcome::SetFit(ScreenFit::Integer));
        s.update(&act(Action::Down), &v);
        assert_eq!((s.focus, s.update(&enter, &v)), (Item::Queue, Outcome::SetQueue(false)), "the queue is on: Enter turns it off");
        assert_eq!(s.update(&act(Action::Left), &v), Outcome::SetQueue(true));
        v.queue = false;
        assert_eq!(s.update(&enter, &v), Outcome::SetQueue(true));
        s.update(&act(Action::Down), &v);
        assert_eq!(
            (s.focus, s.update(&enter, &v)),
            (Item::Renderer, Outcome::SetRenderer(false)),
            "the GPU is on: Enter picks the software renderer"
        );
        assert_eq!(s.update(&act(Action::Left), &v), Outcome::SetRenderer(true));
        assert_eq!(s.update(&act(Action::Right), &v), Outcome::SetRenderer(false));
        s.update(&act(Action::Down), &v);
        assert_eq!((s.focus, s.update(&enter, &v)), (Item::Quit, Outcome::QuitToLibrary));
    }

    #[test]
    fn the_resume_question() {
        let pic = picture();
        let slots = SlotSet::default();
        let v = view(&pic, &slots);
        let mut s = GameScreen::new();
        s.mode = Mode::Resume;
        assert_eq!(s.update(&UiInput { pressed: vec![Key::Enter], ..UiInput::default() }, &v), Outcome::AnswerResume(true));
        assert_eq!(s.update(&UiInput { pressed: vec![Key::Escape], ..UiInput::default() }, &v), Outcome::AnswerResume(false));
    }

    #[test]
    fn renders_each_face() {
        let pic = picture();
        let slots = SlotSet::default();
        let mut v = view(&pic, &slots);
        let mut cv = Canvas::new(1280, 800, Fonts::new());
        let mut s = GameScreen::new();
        s.render(&mut cv, &v);
        // the picture at 2× in the middle: top red, bottom blue; the head's rule
        assert_eq!(s.picture(), Rect::new(320.0, 166.0, 640.0, 480.0));
        assert_eq!(cv.pixel(330, 170), [0xC0, 0, 0]);
        assert_eq!(cv.pixel(330, 166 + 470), [0, 0, 0xC0]);
        assert_eq!(cv.pixel(640, 55), RULE);
        assert_eq!(cv.pixel(640, 800 - 44), RULE);
        assert_eq!(cv.pixel(5, 400), BG);
        let (pause, _) = *s.hits.iter().find(|(_, h)| *h == Hit::HeadPause).unwrap();
        let click = UiInput { mouse: (pause.x + 5.0, pause.y + 5.0), clicked: true, ..UiInput::default() };
        assert_eq!(s.update(&click, &v), Outcome::Pause);
        let (lib, _) = *s.hits.iter().find(|(_, h)| *h == Hit::Library).unwrap();
        assert_eq!(
            s.update(&UiInput { mouse: (lib.x + 5.0, lib.y + 20.0), clicked: true, ..UiInput::default() }, &v),
            Outcome::QuitToLibrary
        );
        // paused: the scrim darkens the picture, the panel has its ink rule
        s.pause();
        v.queue = false;
        s.render(&mut cv, &v);
        let c = cv.pixel((s.picture.x + 10.0) as u32, (s.picture.y + 10.0) as u32);
        let want = (0xC0 as f32 * (1.0 - SCRIM_ALPHA)).round() as i32;
        assert!((c[0] as i32 - want).abs() <= 2, "{c:?}");
        assert_eq!(cv.pixel(880, 400), INK, "the panel's left rule");
        assert_eq!(cv.pixel(1000, 780), BG, "the foot");
        let (on, _) = *s.hits.iter().find(|(_, h)| *h == Hit::Queue(true)).unwrap();
        assert_eq!(
            s.update(&UiInput { mouse: (on.x + 3.0, on.y + 3.0), clicked: true, ..UiInput::default() }, &v),
            Outcome::SetQueue(true)
        );
    }

    #[test]
    fn times_read_as_the_clock_or_the_day() {
        use chrono::TimeZone;
        let now = chrono::Utc.with_ymd_and_hms(2026, 10, 5, 14, 3, 0).unwrap();
        assert_eq!(when_at(chrono::Utc.with_ymd_and_hms(2026, 10, 5, 9, 7, 0).unwrap(), now), "09:07");
        assert_eq!(when_at(chrono::Utc.with_ymd_and_hms(2026, 10, 3, 9, 7, 0).unwrap(), now), "Oct 3");
    }
}
