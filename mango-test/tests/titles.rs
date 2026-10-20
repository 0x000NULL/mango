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

/// M4's card exit: Melee formats a blank card in slot A and creates its game data; the card and
/// the console's SRAM (battery backed, as the frontend keeps it) then go into a fresh machine,
/// which must mount the card with its save and write nothing to it. Twice: the card in from the
/// start (the unlock at the same cycle as before) and the card put in at field 300 (another
/// unlock challenge, so the ID the library derives must not depend on it). Pinned after the
/// sheet was reviewed (2026-10-19): the opening movie at field 1000, and "has saved
/// Game Data. Load from this Memory Card?" at field 1500.
#[test]
fn melee_card_save_survives_a_restart() {
    use mango_core::card::CardImage;
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the card save");
        return;
    };
    let disc = dir.join("Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso");
    // format (Yes, then OK) and create the game data (Yes)
    let presses: Vec<Press> = ["300:LEFT", "330:A", "500:A", "600:A"].iter().map(|p| p.parse().unwrap()).collect();
    let mut gc = mango_test::boot(&disc).unwrap();
    gc.bus.exi.insert_card(0, CardImage::blank());
    while gc.fields < 800 {
        run_field(&mut gc, &presses).unwrap();
    }
    let card = gc.bus.exi.cards[0].clone().unwrap();
    assert!(card.dirty, "Melee wrote the card");
    assert_eq!(&card.data[0x2000..0x2006], b"GALE01", "Melee's file is in the directory (YAGCD 12.3)");
    let sram = gc.bus.exi.sram;
    assert_ne!(sram, mango_core::exi::default_sram(), "the format wrote slot A's Flash ID");

    for (insert_at, to, pin) in [(0u64, 1000u64, "cdc3d508972b11dc"), (300, 1500, "f0c29de707505486")] {
        let mut gc = mango_test::boot(&disc).unwrap();
        gc.bus.exi.sram = sram;
        let mut waiting = Some(CardImage { data: card.data.clone(), dirty: false });
        while gc.fields < to {
            if gc.fields == insert_at {
                gc.bus.exi.insert_card(0, waiting.take().unwrap());
            }
            run_field(&mut gc, &[]).unwrap();
        }
        let after = gc.bus.exi.cards[0].as_ref().unwrap();
        assert!(!after.dirty && after.data == card.data, "card in at field {insert_at}: the restart wrote nothing to the card");
        assert_eq!(format!("{:016x}", frame_hash(&frame(&gc))), pin, "card in at field {insert_at}: the frame at field {to}");
    }
}

/// The frame after `fields` and the sound of fields 0-`fields` of `disc`, with no input (as
/// `mango-test --wav` hashes it: from field 0, the boot's own time not part of it).
fn frame_and_sound(disc: &str, fields: u64) -> Option<(String, String)> {
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping {disc}");
        return None;
    };
    let mut gc = mango_test::boot(&dir.join(disc)).unwrap();
    let mut sound = Vec::new();
    gc.drain_audio(&mut Vec::new());
    while gc.fields < fields {
        run_field(&mut gc, &[]).unwrap();
        gc.drain_audio(&mut sound);
    }
    Some((format!("{:016x}", frame_hash(&frame(&gc))), format!("{:016x}", pcm_hash(&sound))))
}

/// M5's listening batch 2, approved on 2026-10-19: the sound of
/// fields 0-2400 with no input. Wind Waker's opening and title music (the Zelda microcode's HLE;
/// effect sends not mixed).
#[test]
fn wind_waker_title_sound() {
    let disc = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    if let Some(got) = frame_and_sound(disc, 2400) {
        assert_eq!(got, ("ca6efb6e2f1cf36a".into(), "72689d50c200dac8".into()));
    }
}

/// Batch 2 (2026-10-19): Pikmin's opening and its attract play (its microcode's HLE;
/// 2-bit ADPCM our reading).
#[test]
fn pikmin_attract_sound() {
    if let Some(got) = frame_and_sound("Pikmin/Pikmin.iso", 2400) {
        assert_eq!(got, ("a1f6dd5614b55af7".into(), "1772837fce47f3f9".into()));
    }
}

/// Batch 2 (2026-10-19): Luigi's Mansion's opening to its forest scene (Pikmin's HLE).
#[test]
fn luigis_mansion_opening_sound() {
    if let Some(got) = frame_and_sound("Luigi's Mansion/Luigi's Mansion.iso", 2400) {
        assert_eq!(got, ("af1f8c9786f9e9c0".into(), "218a4097603a8b37".into()));
    }
}

/// M5's listening batch 3, approved on 2026-10-19: Metroid Prime's
/// opening and title music, fields 0-2400 with no input (the AX HLE with its studio submixes).
#[test]
fn metroid_prime_opening_sound() {
    if let Some(got) = frame_and_sound("Metroid Prime (v1.00)/Metroid Prime (v1.00).iso", 2400) {
        assert_eq!(got, ("72468cc5d5de5f6c".into(), "6b8e5ab967de6121".into()));
    }
}
