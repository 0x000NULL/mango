//! M4's save states (M4-DESIGN): a state taken at a field and loaded again gives the same
//! machine, so the fields after it give the same frames and RAM, in the machine it was taken in
//! and in a freshly booted one. A state that is not whole, or for another version, is refused
//! with the machine untouched. Under mango-sw, our programs; the titles with MANGO_ROMS.

use mango_core::Gamecube;
use mango_core::state::StateError;
use mango_test::{Press, boot, frame, frame_hash, repo_root, roms_dir, run_field};
use std::path::Path;

fn ram_hash(gc: &Gamecube) -> u64 {
    xxhash_rust::xxh3::xxh3_64(&gc.bus.ram)
}

/// Run `fields` more, giving the frame's and RAM's hashes after each.
fn after(gc: &mut Gamecube, fields: u32) -> Vec<(u64, u64)> {
    (0..fields)
        .map(|_| {
            run_field(gc, &[]).unwrap();
            (frame_hash(&frame(gc)), ram_hash(gc))
        })
        .collect()
}

fn round_trip(path: &Path, at: u32, then: u32) {
    let name = path.file_name().unwrap().to_string_lossy();
    let mut gc = boot(path).unwrap();
    for _ in 0..at {
        run_field(&mut gc, &[]).unwrap();
    }
    let state = gc.save_state().unwrap();
    let first = after(&mut gc, then);
    // The same machine, back to the state.
    gc.load_state(&state).unwrap();
    assert_eq!(after(&mut gc, then), first, "{name}: the fields after loading in the same machine");
    // A fresh one.
    let mut fresh = boot(path).unwrap();
    fresh.load_state(&state).unwrap();
    assert_eq!(after(&mut fresh, then), first, "{name}: the fields after loading in a fresh machine");
    // Saving the loaded state again gives the same bytes.
    let mut again = boot(path).unwrap();
    again.load_state(&state).unwrap();
    assert!(again.save_state().unwrap() == state, "{name}: a loaded state saves as the same bytes");
}

#[test]
fn our_programs_round_trip() {
    let bin = repo_root().join("tests/roms/bin");
    for name in ["hello.iso", "gxtest.iso", "gxtest2.iso", "gxtest3.iso", "gxtest4.iso", "gxtest5.iso", "gxtest6.iso", "cputest.iso"] {
        round_trip(&bin.join(name), 20, 10);
    }
}

#[test]
fn bad_states_are_refused_and_change_nothing() {
    let path = repo_root().join("tests/roms/bin/gxtest2.iso");
    let mut gc = boot(&path).unwrap();
    for _ in 0..10 {
        run_field(&mut gc, &[]).unwrap();
    }
    let good = gc.save_state().unwrap();
    for _ in 0..5 {
        run_field(&mut gc, &[]).unwrap();
    }
    let before = gc.save_state().unwrap();
    let mut other_version = good.clone();
    other_version[8..12].copy_from_slice(&999u32.to_le_bytes());
    let mut flipped_length = good.clone();
    // The CPU section's length (after magic, version, game: 18 bytes, then the tag).
    flipped_length[22] ^= 1;
    for (what, bad, want) in [
        ("garbage", b"not a state at all".to_vec(), Some(StateError::NotAState)),
        ("another version", other_version, Some(StateError::Version(999))),
        ("truncated", good[..good.len() - 100].to_vec(), None),
        ("a section's length", flipped_length, None),
    ] {
        let e = gc.load_state(&bad).expect_err(what);
        if let Some(want) = want {
            assert_eq!(e, want, "{what}");
        }
        assert!(gc.save_state().unwrap() == before, "{what}: the machine changed");
    }
}

/// A run with presses that stops at each of `stops`, saves, and goes on in a freshly booted
/// machine from that state, must end in the continuous run's state byte for byte at `to`: the
/// presses land on the same SI polls whether or not a state was loaded on the way.
fn resumed_runs_match_the_continuous_one(path: &Path, presses: &[&str], stops: &[u64], to: u64) {
    let name = path.file_name().unwrap().to_string_lossy();
    let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
    let mut gc = boot(path).unwrap();
    let mut states = Vec::new();
    while gc.fields < to {
        if stops.contains(&gc.fields) {
            states.push((gc.fields, gc.save_state().unwrap()));
        }
        run_field(&mut gc, &presses).unwrap();
    }
    let end = gc.save_state().unwrap();
    for (at, state) in states {
        let mut fresh = boot(path).unwrap();
        fresh.load_state(&state).unwrap();
        assert_eq!(fresh.fields, at, "{name}: the field count after loading the state from field {at}");
        while fresh.fields < to {
            run_field(&mut fresh, &presses).unwrap();
        }
        assert!(fresh.save_state().unwrap() == end, "{name}: resumed from field {at}, the state at field {to} is not the continuous run's");
    }
}

#[test]
fn our_programs_resume_with_presses() {
    let bin = repo_root().join("tests/roms/bin");
    for name in ["hello.iso", "cputest.iso"] {
        resumed_runs_match_the_continuous_one(&bin.join(name), &["5:A:3", "12:START", "18:SUP+SRIGHT:4"], &[4, 12, 15], 30);
    }
}

/// Melee's menus with the M4 run's presses, resumed at the title, in the main menu and between
/// presses.
#[test]
fn melee_resumes_with_presses() {
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let melee = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    let presses = ["400:A", "700:A", "1300:START", "1950:START", "2250:START:12", "2500:START:12", "2750:A:12"];
    resumed_runs_match_the_continuous_one(&dir.join(melee), &presses, &[1900, 2255, 2600], 2800);
}

/// The nightly soak (MANGO_SOAK=1, the Linux box): resumed runs at many more checkpoints than the
/// gate's, one test per title so each runs in its own title slot.
fn soak(disc: &str, presses: &[&str], every: u64, to: u64) {
    if std::env::var("MANGO_SOAK").as_deref() != Ok("1") {
        eprintln!("MANGO_SOAK is not 1: skipping the soak");
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the soak");
        return;
    };
    let stops: Vec<u64> = (1..).map(|i| i * every).take_while(|&f| f < to).collect();
    resumed_runs_match_the_continuous_one(&dir.join(disc), presses, &stops, to);
}

/// Melee's whole M4 run to its match, resumed every 250 fields.
#[test]
fn soak_melee_to_its_match() {
    let presses = [
        "400:A", "700:A", "1300:START", "1950:START", "2250:START:12", "2500:START:12", "2750:A:12", "3050:A:12",
        "3310:SUP+SRIGHT:30", "3340:SUP:9", "3340:SRIGHT:5", "3370:A:8", "3420:START:8", "3760:SRIGHT:60",
    ];
    soak("Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso", &presses, 250, 3900);
}

#[test]
fn soak_wind_waker_title() {
    soak("Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso", &[], 100, 1200);
}

#[test]
fn soak_pikmin_attract() {
    soak("Pikmin/Pikmin.iso", &[], 200, 2400);
}

#[test]
fn soak_luigis_mansion_opening() {
    soak("Luigi's Mansion/Luigi's Mansion.iso", &[], 200, 2400);
}

#[test]
fn the_titles_round_trip() {
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    round_trip(&dir.join(ww), 1100, 100);
    let melee = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    round_trip(&dir.join(melee), 600, 100);
}
