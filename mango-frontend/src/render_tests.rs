//! Review renders: `cargo test -p mango-frontend -- render` writes PNGs of every screen under
//! `target/ui-renders/` (never committed: a real game's picture is game art) to compare with the
//! mocks by eye, and checks that none is blank.
//!
//! The game window uses a real game only when asked: `MANGO_ROM=<disc>` (read only, nothing is
//! written beside it; a title runs 600 fields under mango-sw, so it is never automatic: title
//! runs go one at a time). Otherwise Mango's hello disc stands in.

#![cfg(test)]

use crate::config::{SCREEN_H, SCREEN_W};
use crate::glue::Console;
use crate::screens::game::{GameScreen, Mode, View};
use crate::settings::ScreenFit;
use crate::slots::SlotSet;
use crate::ui::{Canvas, Fonts};
use std::path::PathBuf;

pub fn out_dir() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("ui-renders");
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A 256x192 BGR555 test picture: diagonal colour bands that differ by `seed`.
pub fn test_frame(seed: u16) -> Vec<u16> {
    (0..SCREEN_W * SCREEN_H)
        .map(|i| {
            let (x, y) = ((i % SCREEN_W) as u16, (i / SCREEN_W) as u16);
            let r = (x / 8 + seed * 7) & 0x1F;
            let g = (y / 6 + seed * 3) & 0x1F;
            let b = ((x + y) / 14 + seed * 11) & 0x1F;
            r | g << 5 | b << 10
        })
        .collect()
}

/// Write `cv` as `target/ui-renders/<name>.png` and check it is not blank (many colours, and
/// no colour covering nearly everything).
pub fn save_and_check(name: &str, cv: &Canvas) {
    let path = out_dir().join(format!("{name}.png"));
    cv.save_png(&path).unwrap();
    let (w, h) = (cv.width() as u32, cv.height() as u32);
    let mut counts = std::collections::HashMap::new();
    for y in (0..h).step_by(3) {
        for x in (0..w).step_by(3) {
            *counts.entry(cv.pixel(x, y)).or_insert(0usize) += 1;
        }
    }
    let total: usize = counts.values().sum();
    let top = counts.values().copied().max().unwrap_or(0);
    assert!(counts.len() > 8, "{name}: only {} colours", counts.len());
    assert!(top * 100 < total * 98, "{name}: one colour covers {top} of {total} samples");
    println!("wrote {}", path.display());
}

/// The game to show: `MANGO_ROM` when set, else the hello disc, run for `frames`.
pub fn sample_game(frames: u32) -> (Console, String) {
    let candidates: Vec<PathBuf> = std::env::var_os("MANGO_ROM").map(PathBuf::from).into_iter().collect();
    for p in candidates {
        if let Ok(mut c) = Console::open(&p) {
            for _ in 0..frames {
                c.run_frame();
            }
            return (c, crate::app::game_title(&p));
        }
    }
    let mut c = crate::glue::tests::console();
    for _ in 0..frames.min(60) {
        c.run_frame();
    }
    (c, "Hello, World".to_string())
}

fn slots_with_two() -> SlotSet {
    let mut set = SlotSet { slots: vec![None; 8] };
    let now = std::time::SystemTime::now();
    for (n, seed, ago) in [(1u8, 0u16, 600u64), (2, 3, 3 * 86_400)] {
        set.set(crate::slots::SlotMeta {
            slot: n,
            path: PathBuf::from(format!("game.s{n}.state")),
            frame: 1000 * n as u64,
            saved_at: now - std::time::Duration::from_secs(ago),
            play_secs: 60,
            core_ver: crate::glue::STATE_VERSION,
            emulator: "test".into(),
            size: 1,
            frame_full: test_frame(seed),
            broken: None,
        });
    }
    set
}

/// The game window's faces, at the 1280x800 design size and the 960x640 minimum.
#[test]
fn render_game_window() {
    let (c, title) = sample_game(600);
    let slots = slots_with_two();
    let mut s = GameScreen::new();
    let mut cv = Canvas::new(1280, 800, Fonts::new());
    let shots: [(&str, Mode, ScreenFit, bool); 5] = [
        ("02-playing", Mode::Playing, ScreenFit::Integer, true),
        ("02-playing-fill", Mode::Playing, ScreenFit::Fill, true),
        ("02-paused", Mode::Paused, ScreenFit::Integer, true),
        ("02-paused-noqueue", Mode::Paused, ScreenFit::Integer, false),
        ("02-resume", Mode::Resume, ScreenFit::Integer, true),
    ];
    let resume: Vec<u32> = crate::pixels::bgr555_frame_0rgb(&test_frame(9));
    for (name, mode, fit, queue) in shots {
        s.mode = mode.clone();
        let (f, fw, fh) = c.frame();
        let (p, w, h) = if mode == Mode::Resume { (&resume[..], SCREEN_W, SCREEN_H) } else { (f, fw, fh) };
        let view = View {
            pic: p,
            pic_w: w,
            pic_h: h,
            game: &title,
            fps: 59.83,
            queue,
            gpu: true,
            note: None,
            slots: &slots,
            slot: 1,
            fast: false,
            ff_label: "2×",
            fit,
            fixed_scale: None,
            save_written: Some(std::time::SystemTime::now()),
            toast: None,
            fullscreen: false,
        };
        s.render(&mut cv, &view);
        save_and_check(name, &cv);
        if name == "02-paused" || name == "02-playing" {
            let mut small = Canvas::new(960, 640, Fonts::new());
            s.render(&mut small, &view);
            save_and_check(&format!("{name}-960"), &small);
        }
    }
}
