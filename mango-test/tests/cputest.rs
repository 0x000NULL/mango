//! M1's homebrew gate: cputest (tests/roms/cputest, MIT) checks the Gekko from inside, against
//! values from the PEM, the Gekko manual and arithmetic, and reports PASS or FAIL through the
//! mailbox. Booted both ways, from its disc through our apploader and as a bare DOL.

use mango_core::tty;
use mango_test::{repo_root, run};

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
    for group in ["integer", "floating point", "paired singles", "exceptions", "mmu"] {
        assert!(text.contains(&format!("cputest: {group}\n")), "{image}: no {group} line in {text:?}");
    }
    assert!(!text.contains("FAIL"), "{image}:\n{text}");
    assert!(text.contains("PASS (0 failures)\n"), "{image}:\n{text}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Passed), "{image}");
}

#[test]
fn cputest_iso_passes() {
    passes("cputest.iso");
}

#[test]
fn cputest_dol_passes() {
    passes("cputest.dol");
}
