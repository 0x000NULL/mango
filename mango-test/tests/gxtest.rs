//! M2's GX scene (tests/roms/gxtest, MIT) through the reference renderer: the program draws six
//! cells through the GP FIFO and copies the EFB to the XFB. Until a review of its
//! contact sheet and the golden hash is pinned, this checks one pixel inside each feature it draws.

use mango_core::tty;
use mango_test::{frame, repo_root, run};

fn near(got: [u8; 3], want: u32) -> bool {
    let w = [(want >> 16) as u8, (want >> 8) as u8, want as u8];
    // The XFB's YCbCr round trip moves a channel by a few steps.
    got.iter().zip(w).all(|(g, w)| g.abs_diff(w) <= 4)
}

#[test]
fn gxtest_draws_its_scene() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest.iso"), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("gxtest: drawn"), "{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    let f = frame(&gc);
    assert_eq!((f.width, f.height), (640, 480));
    let px = |x: u32, y: u32| {
        let o = ((y * f.width + x) * 4) as usize;
        [f.rgba[o], f.rgba[o + 1], f.rgba[o + 2]]
    };
    let checks: [(&str, u32, u32, u32); 7] = [
        ("paper", 5, 5, 0xF4EFE3),
        // Ink through RGB565 (18h) times white.
        ("checker ink square", 290, 60, 0x181818),
        ("z: blue in front", 500, 170, 0x2A64C8),
        ("z: red hides green", 520, 120, 0xC8322A),
        // (c * 128 + 1Ah * 127) / 255 per channel.
        ("blend: half seed over ink", 110, 350, 0x712622),
        ("alpha compare kills the left", 240, 290, 0xF4EFE3),
        ("konst K0", 530, 400, 0x2AC864),
    ];
    for (what, x, y, want) in checks {
        let got = px(x, y);
        assert!(near(got, want), "{what}: ({x}, {y}) is {got:02x?}, want {want:06x}");
    }
}

/// The golden, approved from the M2 contact sheet (2026-10-16).
#[test]
fn gxtest_golden() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", mango_test::frame_hash(&frame(&gc))), "bcb3f13e590fba3f");
}
