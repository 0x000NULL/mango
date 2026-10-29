//! M6-ICACHE's homebrew gate: icache (tests/roms/icache, MIT) checks the instruction cache from
//! inside, against the Gekko manual, and reports a line per case and PASS or FAIL through the
//! mailbox. Booted both ways, from its disc through our apploader and as a bare DOL, on the engine
//! `MANGO_ENGINE` names (the instruction cache model, docs/M6-ICACHE.md step 2).

use mango_core::tty;
use mango_test::{repo_root, run};

const CASES: [&str; 10] = [
    "1 a loop overwrites its own line",
    "2 icbi refetches the line",
    "3 a line never fetched",
    "4 icbi invalidates the whole set",
    "5 DMA over a cached line",
    "6 ICFI invalidates everything",
    "7 eviction refetches the line",
    "8 ICE off fetches from memory",
    "9 a locked cache serves hits and fills nothing",
    "10 a cache-inhibited block fetches from memory",
];

fn passes(image: &str) {
    let path = repo_root().join("tests/roms/bin").join(image);
    let mut gc = run(&path, 1).unwrap();
    for _ in 0..120 {
        if tty::status(&gc.bus) != Some(tty::Status::Running) {
            break;
        }
        gc.run_frame().unwrap();
    }
    let text = gc.tty();
    for case in CASES {
        assert!(text.contains(&format!("icache: case {case}: ok\n")), "{image}: case {case} did not pass:\n{text}");
    }
    assert!(text.contains("PASS (0 failures)\n"), "{image}:\n{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{image}");
}

#[test]
fn icache_iso_passes() {
    passes("icache.iso");
}

#[test]
fn icache_dol_passes() {
    passes("icache.dol");
}
