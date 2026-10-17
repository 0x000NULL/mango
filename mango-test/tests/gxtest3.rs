//! M3's pixel-engine scene (tests/roms/gxtest3, MIT): logic ops, blending into RGBA6 and RGB565
//! (quantized after the blend), PE_CMODE1's constant alpha under a source-alpha blend, early z
//! under a failing alpha compare, and the subtract blend. One pixel per feature, each derived by
//! hand from the program's values (blend (v + 127) / 255; quantize by bit replication), within
//! the XFB's YCbCr round trip, until the contact sheet is reviewed and the hash pinned.

use mango_core::tty;
use mango_test::{frame, repo_root, run};

fn near(got: [u8; 3], want: u32) -> bool {
    let w = [(want >> 16) as u8, (want >> 8) as u8, want as u8];
    got.iter().zip(w).all(|(g, w)| g.abs_diff(w) <= 4)
}

#[test]
fn gxtest3_draws_its_scene() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest3.iso"), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("gxtest3: drawn"), "{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    let f = frame(&gc);
    let px = |x: u32, y: u32| {
        let o = ((y * f.width + x) * 4) as usize;
        [f.rgba[o], f.rgba[o + 1], f.rgba[o + 2]]
    };
    let checks: [(&str, u32, u32, u32); 13] = [
        // Seed C8322A with 0F0F0F.
        ("XOR", 42, 130, 0xC73D25),
        ("OR", 87, 130, 0xCF3F2F),
        ("AND", 132, 130, 0x08020A),
        ("NOT destination", 177, 130, 0x37CDD5),
        // Ink in RGBA6 is 181818; seed at alpha 80h over it: (c 128 + d 127 + 127) / 255 =
        // 70, 25, 21 (hex), then 6 bits each: 71, 24, 20.
        ("RGBA6 after the blend", 275, 130, 0x712420),
        // RGB565: the same blend, 5/6/5 bits: 73, 24, 21.
        ("RGB565 after the blend", 365, 130, 0x732421),
        // RGBA6 with constant alpha 40h: the color as in RGBA6 above (the blend still weighs by
        // the TEV's alpha 80h), the alpha 40h, 6 bits: 41h. White by destination alpha 41h:
        // (255 * 65 + c * 190 + 127) / 255 = 95, 5C, 59; 6 bits: 96, 5D, 59.
        ("constant alpha under a source-alpha blend", 530, 130, 0x965D59),
        // Early z: the ramp wrote z 0.5 where its alpha failed, so blue at 0.7 never shows.
        ("early z, alpha failed: seed stays", 40, 350, 0xC8322A),
        ("early z, alpha passed: ink", 180, 350, 0x1A1A1A),
        ("logic clear", 260, 350, 0x000000),
        ("logic copy", 320, 350, 0x0F0F0F),
        ("logic no-op", 380, 350, 0xC8322A),
        // Seed - 404040, saturating.
        ("subtract", 530, 350, 0x880000),
    ];
    for (what, x, y, want) in checks {
        let got = px(x, y);
        assert!(near(got, want), "{what}: ({x}, {y}) is {got:02x?}, want {want:06x}");
    }
}

/// The golden, approved from gxtest3's contact sheet (2026-10-17).
#[test]
fn gxtest3_golden() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest3.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", mango_test::frame_hash(&frame(&gc))), "f600839b196f2b92");
}
