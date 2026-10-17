//! M2's commercial frames: each title's hash after a fixed number of fields, pinned only after the
//! PNG was reviewed (never committed). Regression anchors, not correctness claims.
//! The discs come from `MANGO_ROMS` (read only); without it these tests skip.

use mango_test::{frame, frame_hash, roms_dir, run};

/// The frame hash of `disc` (a path under MANGO_ROMS, as in its MANIFEST) after `fields`.
fn title_hash(disc: &str, fields: u32) -> Option<String> {
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping {disc}");
        return None;
    };
    let gc = run(&dir.join(disc), fields).unwrap();
    Some(format!("{:016x}", frame_hash(&frame(&gc))))
}

/// The title screen: logo, island, PRESS START (approved 2026-10-17, with range fog).
#[test]
fn wind_waker_title_screen() {
    let disc = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    if let Some(hash) = title_hash(disc, 1200) {
        assert_eq!(hash, "2a97ac2d4269dd82");
    }
}
