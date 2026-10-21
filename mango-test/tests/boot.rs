//! The M0 gate: our hello program, booted from hello.iso through the HLE boot and our apploader
//! (and as a bare hello.dol), reaches its main loop. Plus the check that the committed programs
//! are built from the current sources.

use mango_core::tty;
use mango_test::{frame, frame_hash, repo_root, run};

fn bin(name: &str) -> std::path::PathBuf {
    repo_root().join("tests/roms/bin").join(name)
}

fn reaches_main_loop(image: &str) -> u64 {
    let mut gc = run(&bin(image), 30).unwrap();
    let text = gc.tty();
    assert!(text.contains("hello: start, lowmem magic 0d15ea5e, memory 01800000\n"), "{image}: {text:?}");
    assert!(text.contains("hello: main loop\n"), "{image}: {text:?}");
    assert_eq!(tty::status(&gc.bus), Some(tty::Status::Running));
    // The loop keeps running: one heartbeat a field.
    let before = tty::heartbeat(&gc.bus).unwrap();
    for _ in 0..30 {
        gc.run_frame().unwrap();
    }
    let after = tty::heartbeat(&gc.bus).unwrap();
    assert_eq!(after - before, 30, "{image}: heartbeat {before} -> {after}");
    // The picture after the loop's 80th pass (the box has walked 80 steps).
    while tty::heartbeat(&gc.bus).unwrap() < 80 {
        gc.run_frame().unwrap();
    }
    assert_eq!(tty::heartbeat(&gc.bus), Some(80));
    frame_hash(&frame(&gc))
}

#[test]
fn hello_iso_reaches_its_main_loop() {
    let gc = mango_test::boot(&bin("hello.iso")).unwrap();
    assert_eq!(gc.boot.apploader_date, "2026/10/16");
    assert_eq!(gc.boot.entry, 0x8000_3100);
    assert_eq!(gc.boot.log, ["Mango apploader: init", "Mango apploader: entry 80003100"]);
    // BB2, the DOL header, the DOL's sections, the FST.
    assert!(gc.boot.reads.len() >= 4, "{:?}", gc.boot.reads);
    // The low-memory globals the boot and the apploader set (YAGCD 4.2.1).
    let r = |a| gc.bus.ram_read32(a);
    assert_eq!(&gc.bus.ram[0..6], b"MNGE01");
    assert_eq!(r(0x1C), 0xC233_9F3D);
    assert_eq!(r(0x20), 0x0D15_EA5E);
    assert_eq!(r(0xF8), 162_000_000);
    assert_eq!(r(0xFC), 486_000_000);
    assert_eq!(r(0x34), r(0x38));
    // Our system call handler (CLEAN-ROOM): isync; rfi.
    assert_eq!((r(0xC00), r(0xC04)), (0x4C00_012C, 0x4C00_0064));
    reaches_main_loop("hello.iso");
}

/// The golden after 30 fields, approved from the M2 contact sheet
/// (2026-10-16). Bar 1 is paper on the paper background, so seven bars show.
#[test]
fn hello_golden() {
    let gc = run(&bin("hello.iso"), 30).unwrap();
    assert_eq!(format!("{:016x}", frame_hash(&frame(&gc))), "084b6ac0f305d218");
}

#[test]
fn hello_dol_reaches_its_main_loop_with_the_same_picture() {
    // The DOL path skips the apploader, so the CPU's clock differs by the apploader's cycles: the
    // pictures are compared after the same number of loop passes, not fields.
    let a = reaches_main_loop("hello.dol");
    let b = reaches_main_loop("hello.iso");
    assert_eq!(a, b);
}

/// The debug tools decode opcodes only for our own programs (`own_program`): an image listed in
/// MANIFEST, never anything else, a copy with one byte changed included.
#[test]
fn only_our_programs_count_as_ours() {
    let root = repo_root();
    let hello = root.join("tests/roms/bin/hello.iso");
    assert!(mango_test::own_program(&hello));
    assert!(!mango_test::own_program(&root.join("Cargo.toml")));
    let mut data = std::fs::read(&hello).unwrap();
    data[0x100] ^= 1;
    let copy = std::env::temp_dir().join(format!("mango-own-{}.iso", std::process::id()));
    std::fs::write(&copy, &data).unwrap();
    let ours = mango_test::own_program(&copy);
    let _ = std::fs::remove_file(&copy);
    assert!(!ours, "a changed copy of hello.iso");
}

#[test]
fn own_programs_are_current() {
    let root = repo_root();
    let manifest = std::fs::read_to_string(root.join("tests/roms/bin/MANIFEST")).unwrap();
    let mut listed = Vec::new();
    for line in manifest.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
        // sha1sum's "<sha>  <path>" (text) or "<sha> *<path>" (binary).
        let (sha, path) = line.split_once(' ').unwrap();
        let path = path.trim_start_matches([' ', '*']);
        let data = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(mango_test::sha1(&data), sha, "{path} changed since tests/roms/bin was built: run scripts/build-test-roms.sh");
        listed.push(path.to_string());
    }
    let mut stack = vec![root.join("tests/roms")];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                if !rel.ends_with("/build") {
                    stack.push(p);
                }
            } else if !rel.starts_with("tests/roms/bin/") {
                assert!(listed.contains(&rel), "{rel} is not in tests/roms/bin/MANIFEST: run scripts/build-test-roms.sh");
            }
        }
    }
    for out in ["tests/roms/bin/hello.dol", "tests/roms/bin/hello.iso"] {
        assert!(listed.iter().any(|l| l == out), "{out} missing from MANIFEST");
    }
}
