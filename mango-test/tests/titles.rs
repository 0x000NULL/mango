//! M2's commercial frames: each title's hash after a fixed number of fields, pinned only after the
//! PNG was reviewed (never committed). Regression anchors, not correctness claims.
//! The discs come from `MANGO_ROMS` (read only); without it these tests skip.

use mango_test::{Press, frame, frame_hash, roms_dir, run_with_input};

/// The frame hash of `disc` (a path under MANGO_ROMS, as in its MANIFEST) after `fields`, with
/// `presses` (`--press` syntax) on port 1.
fn title_hash(disc: &str, fields: u32, presses: &[&str]) -> Option<String> {
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping {disc}");
        return None;
    };
    let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
    let gc = run_with_input(&dir.join(disc), fields, &presses).unwrap();
    Some(format!("{:016x}", frame_hash(&frame(&gc))))
}

/// The title screen: logo, island, PRESS START (approved 2026-10-17, with range fog).
#[test]
fn wind_waker_title_screen() {
    let disc = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    if let Some(hash) = title_hash(disc, 1200, &[]) {
        assert_eq!(hash, "2a97ac2d4269dd82");
    }
}

/// The title screen after the no-memory-card prompts (A, A) and Start through the opening movie
/// (approved 2026-10-17).
#[test]
fn melee_title_screen() {
    let disc = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    if let Some(hash) = title_hash(disc, 1900, &["400:A", "700:A", "1300:START"]) {
        assert_eq!(hash, "0a1e3736f7c51258");
    }
}
