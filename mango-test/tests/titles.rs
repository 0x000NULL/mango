//! M2's commercial frames: each title's hash after a fixed number of fields, pinned only after the
//! PNG was reviewed (never committed). Regression anchors, not correctness claims.
//! The discs come from `MANGO_ROMS` (read only); without it these tests skip.

use mango_test::{Press, frame, frame_hash, pcm_hash, roms_dir, run_field, run_with_input};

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
/// (approved 2026-10-17), at field 1900; and the sound of fields 0-2400 (the prompts' sounds, the
/// movie's music, the title), listened to and approved on 2026-10-18 at b0b30c1.
#[test]
fn melee_title_screen() {
    let disc = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping {disc}");
        return;
    };
    let presses: Vec<Press> = ["400:A", "700:A", "1300:START"].iter().map(|p| p.parse().unwrap()).collect();
    let mut gc = mango_test::boot(&dir.join(disc)).unwrap();
    let mut sound = Vec::new();
    // From field 0, as mango-test --wav hashes it (the boot's own time is not part of it).
    gc.drain_audio(&mut Vec::new());
    while gc.fields < 2400 {
        run_field(&mut gc, &presses).unwrap();
        gc.drain_audio(&mut sound);
        if gc.fields == 1900 {
            assert_eq!(format!("{:016x}", frame_hash(&frame(&gc))), "0a1e3736f7c51258");
        }
    }
    assert_eq!(format!("{:016x}", pcm_hash(&sound)), "dcf5c4bb9daebc10");
}

/// M4's scripted run into a match (approved 2026-10-18): past the prompts and the title, 1-P
/// Mode, Regular Match, Classic, Kirby picked with the stick, Start; at field 3900 Kirby walks
/// right on Great Bay against Link, the clock running. The gate's title runs use run_fast
/// (MANGO_ENGINE=fast) since the interpreter gave the same state bytes at field 3900.
#[test]
fn melee_reaches_a_match() {
    let disc = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    let presses = [
        "400:A", "700:A", "1300:START", "1950:START", "2250:START:12", "2500:START:12", "2750:A:12", "3050:A:12",
        "3310:SUP+SRIGHT:30", "3340:SUP:9", "3340:SRIGHT:5", "3370:A:8", "3420:START:8", "3760:SRIGHT:60",
    ];
    if let Some(hash) = title_hash(disc, 3900, &presses) {
        assert_eq!(hash, "0f2d06e38e201096");
    }
}
