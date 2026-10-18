//! Fog's exponential modes and a steep level of detail (tests/roms/gxtest6, MIT): the operations
//! mango-gpu still computes with the GPU's own approximations (exp2, log2, sqrt; COMPAT). Under
//! mango-sw the strips run from the base color into the fog color (modes 4 and 5) or back
//! (6 and 7), and the floor goes from level 0's checkerboard through every level to the last;
//! mango-gpu must match in the GPU gate (`tests/gpu.rs`).

use mango_core::tty;
use mango_test::{frame, repo_root, run};

/// The golden, approved from gxtest6's contact sheet (2026-10-18).
#[test]
fn gxtest6_golden() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest6.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", mango_test::frame_hash(&frame(&gc))), "7168ef7f0fab8b0d");
}

#[test]
fn gxtest6_draws_its_scene() {
    let gc = run(&repo_root().join("tests/roms/bin/gxtest6.iso"), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("gxtest6: drawn"), "{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{text}");
    let f = frame(&gc);
    let px = |x: u32, y: u32| {
        let o = ((y * f.width + x) * 4) as usize;
        [f.rgba[o] as i32, f.rgba[o + 1] as i32, f.rgba[o + 2] as i32]
    };
    let near = |c: [i32; 3], want: [i32; 3]| c.iter().zip(want).all(|(a, b)| (a - b).abs() <= 12);
    let (base, fog) = ([40, 120, 200], [200, 60, 200]);
    // Modes 4 and 5 fog towards the far end; 6 and 7 are their reverse.
    for (i, (left, right)) in [(base, fog), (base, fog), (fog, base), (fog, base)].into_iter().enumerate() {
        let y = 36 + 48 * i as u32;
        assert!(near(px(20, y), left), "strip {i} left: {:?}", px(20, y));
        assert!(near(px(620, y), right), "strip {i} right: {:?}", px(620, y));
    }
    // Mode 5 (exp2 of zn squared) lags mode 4 at the same depth.
    assert!(px(120, 84)[0] < px(120, 36)[0], "mode 5 behind mode 4: {:?} {:?}", px(120, 84), px(120, 36));
    // The floor: level 0's greys near, the last level's magenta at the horizon.
    let g = px(320, 355);
    assert!((g[0] - g[1]).abs() < 12 && (g[1] - g[2]).abs() < 12, "the near floor is grey: {g:?}");
    let m = px(320, 249);
    assert!(m[0] > 180 && m[1] < 80 && m[2] > 180, "the horizon is the last level: {m:?}");
}
