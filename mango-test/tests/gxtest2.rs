//! M2's second GX scene (tests/roms/gxtest2, MIT): lighting, RGBA8/I4/IA8/RGB5A3 textures, an
//! EFB-to-texture copy, fog and indirect textures. One pixel per feature, each derived by hand
//! from the program's values, until the contact sheet is reviewed and the hash pinned.

use mango_core::tty;
use mango_test::{frame, repo_root, run};

fn near(got: [u8; 3], want: u32) -> bool {
    let w = [(want >> 16) as u8, (want >> 8) as u8, want as u8];
    got.iter().zip(w).all(|(g, w)| g.abs_diff(w) <= 4)
}

#[test]
fn gxtest2_draws_its_scene() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest2.iso"), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("gxtest2: drawn"), "{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    let f = frame(&gc);
    let px = |x: u32, y: u32| {
        let o = ((y * f.width + x) * 4) as usize;
        [f.rgba[o], f.rgba[o + 1], f.rgba[o + 2]]
    };
    let checks: [(&str, u32, u32, u32); 6] = [
        // Texel (0, 0): red 0, green 0, blue 80h.
        ("RGBA8 texel (0, 0)", 235, 45, 0x000080),
        // Texel (7, 7): intensity 7 + 7 = Eh, x 11h.
        ("I4 texel (7, 7)", 405, 215, 0xEEEEEE),
        // An IA8 square with alpha 0 over RGB5A3's opaque 25/6/5.
        ("RGB5A3 through a clear IA8 square", 460, 60, 0xCE3129),
        // Depth 0.1 under linear fog: 0.9 ink + 0.1 paper.
        ("fog at depth 0.1", 244, 350, 0x2F2E2D),
        // Depth 0.9: 0.1 ink + 0.9 paper.
        ("fog at depth 0.9", 394, 350, 0xDCD8CD),
        ("paper", 5, 5, 0xF4EFE3),
    ];
    for (what, x, y, want) in checks {
        let got = px(x, y);
        assert!(near(got, want), "{what}: ({x}, {y}) is {got:02x?}, want {want:06x}");
    }
    // The lit dome: brighter towards the light (upper left) than away from it; its copy in cell
    // 4 at half resolution matches it.
    let lum = |p: [u8; 3]| p[0] as u32 + p[1] as u32 + p[2] as u32;
    assert!(lum(px(60, 90)) > lum(px(170, 180)), "{:?} {:?}", px(60, 90), px(170, 180));
    // (Through RGB565: a 5-bit channel moves by up to 8.)
    let (a, b) = (px(110, 130), px(110, 350));
    assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 8), "{a:?} vs its copy {b:?}");
}

/// The golden, approved from gxtest2's contact sheet (2026-10-17).
#[test]
fn gxtest2_golden() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest2.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", mango_test::frame_hash(&frame(&gc))), "dc9b75207061b34c");
}
