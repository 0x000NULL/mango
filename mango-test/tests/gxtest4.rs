//! M3's copies that the CPU sees (tests/roms/gxtest4, MIT): a copy read straight back, a copy
//! overwritten in part by the CPU before it is drawn, two overlapping copies. Under mango-sw the
//! program finishes and the pictures show what each scene leaves; mango-gpu must match its RAM
//! and text byte for byte (`tests/gpu.rs`).

use mango_core::tty;
use mango_test::{frame, repo_root, run};

#[test]
fn gxtest4_draws_its_scene() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest4.iso"), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("gxtest4: drawn"), "{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    for k in ["a ", "b ", "c "] {
        assert!(text.lines().any(|l| l.starts_with(k)), "{text}");
    }
    let f = frame(&gc);
    let px = |x: u32, y: u32| {
        let o = ((y * f.width + x) * 4) as usize;
        [f.rgba[o], f.rgba[o + 1], f.rgba[o + 2]]
    };
    // Scene 2: the CPU's red over the copy's first two rows of tiles (8 texel rows, drawn 2x).
    let top = px(184, 20);
    assert!(top[0] > 200 && top[1] < 60 && top[2] < 60, "scene 2's red rows: {top:?}");
    let below = px(184, 120);
    assert!(!(below[0] > 200 && below[1] < 60 && below[2] < 60), "scene 2 below the red: {below:?}");
    // Scene 3: rows 16-47 of the texture are the newer, green copy (screen y 48 on).
    let green = px(344, 90);
    assert!(green[1] > green[0] + 40 && green[1] > green[2] + 40, "scene 3's newer copy: {green:?}");
    let older = px(344, 24);
    assert!(!(older[1] > older[0] + 40 && older[1] > older[2] + 40), "scene 3's older copy: {older:?}");
}

/// The golden, approved from gxtest4's contact sheet (2026-10-17).
#[test]
fn gxtest4_golden() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest4.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", mango_test::frame_hash(&frame(&gc))), "2e1c2c9ffa57961e");
}
