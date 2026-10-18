//! A texture the CPU rewrites between two draws (tests/roms/gxtest5, MIT): drawn red, rewritten
//! green, drawn again with no EFB copy between. Under mango-sw the first quad is red and the
//! second green; mango-gpu must draw the same (`tests/gpu.rs`), which its texture hash memo got
//! wrong before Bus told it which pages were written.

use mango_core::tty;
use mango_test::{frame, repo_root, run};

#[test]
fn gxtest5_draws_the_rewritten_texture() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest5.iso"), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("gxtest5: drawn"), "{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    let (red, green) = gxtest5_quads(&frame(&gc));
    assert!(red[0] > 200 && red[1] < 60 && red[2] < 60, "the first quad: {red:?}");
    assert!(green[1] > 200 && green[0] < 60 && green[2] < 60, "the second quad: {green:?}");
}

/// The golden, approved from gxtest5's contact sheet (2026-10-18).
#[test]
fn gxtest5_golden() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest5.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", mango_test::frame_hash(&frame(&gc))), "75ae8d44c67cf3bf");
}

/// The two quads' centres.
fn gxtest5_quads(f: &mango_test::Frame) -> ([u8; 3], [u8; 3]) {
    let px = |x: u32, y: u32| {
        let o = ((y * f.width + x) * 4) as usize;
        [f.rgba[o], f.rgba[o + 1], f.rgba[o + 2]]
    };
    (px(80, 80), px(224, 80))
}
