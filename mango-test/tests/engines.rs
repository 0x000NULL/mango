//! M6's engine equality test (docs/M6-DESIGN.md): the reference interpreter and another engine
//! (`Cpu::run_fast`, or the JIT on run_fast) run the same program in lockstep, and every field the whole machine (its save state, so the
//! CPU with DEC and the time base, RAM, every device) and every exception taken (cycle, vector,
//! SRR0) must be identical. The fast loop runs with its check on: every unpolled instruction
//! asserts that `step`'s polling would have done nothing there.
//!
//! The titles come from `MANGO_ROMS` (read only); without it they skip.

use mango_core::Engine;
use mango_core::gx::NullRenderer;
use mango_test::{Press, boot, repo_root, run_field};
use std::path::Path;

/// Runs `path` for `fields` on the interpreter and `engine`, comparing every field; returns the
/// fast loop's idle loops and skipped instructions.
fn lockstep(path: &Path, fields: u64, presses: &[Press], renderer: bool, engine: Engine) -> (Vec<u32>, u64) {
    let mut gcs = [Engine::Interp, engine].map(|engine| {
        let mut gc = boot(path).unwrap();
        if !renderer {
            gc.bus.gx.renderer = Box::new(NullRenderer);
        }
        gc.engine = engine;
        if engine == Engine::Jit {
            mango_jit::install(&mut gc).unwrap();
        }
        gc.cpu.exception_log = Some(Box::default());
        gc.fast.check = true;
        gc
    });
    for field in 0..fields {
        for gc in &mut gcs {
            run_field(gc, presses).unwrap();
        }
        let [a, b] = &mut gcs;
        let (la, lb) = (a.cpu.exception_log.replace(Box::default()), b.cpu.exception_log.replace(Box::default()));
        assert_eq!(la, lb, "{}: field {field}: the exceptions taken differ", path.display());
        let (sa, sb) = (a.save_state().unwrap(), b.save_state().unwrap());
        if sa != sb {
            let first = sa.iter().zip(&sb).position(|(x, y)| x != y).unwrap_or(sa.len().min(sb.len()));
            panic!(
                "{}: field {field}: the machines differ (state byte {first} of {}; cycles {} and {}, pc {:08x} and {:08x})",
                path.display(),
                sa.len(),
                a.cpu.cycles,
                b.cpu.cycles,
                a.cpu.pc,
                b.cpu.pc
            );
        }
    }
    if engine == Engine::Jit {
        let (compiled, runs) = gcs[1].jit.as_ref().unwrap().counts();
        eprintln!("{}: the JIT compiled {compiled} blocks and ran {runs}", path.display());
        assert!(compiled > 0 && runs > compiled, "{}: the JIT ran no blocks ({compiled} compiled, {runs} runs)", path.display());
    }
    let fast = &gcs[1].fast;
    (fast.idle_seen.clone(), fast.skipped)
}

fn program(name: &str, fields: u64) -> (Vec<u32>, u64) {
    for engine in jit_too() {
        lockstep(&repo_root().join("tests/roms/bin").join(name), fields, &[], true, engine);
    }
    lockstep(&repo_root().join("tests/roms/bin").join(name), fields, &[], true, Engine::Fast)
}

/// The JIT as well where this platform has one.
fn jit_too() -> Vec<Engine> {
    if mango_jit::supported() { vec![Engine::Jit] } else { vec![] }
}

#[test]
fn hello_is_identical_under_run_fast() {
    program("hello.iso", 60);
}

#[test]
fn cputest_is_identical_under_run_fast() {
    program("cputest.iso", 30);
}

#[test]
fn gxtests_are_identical_under_run_fast() {
    for n in ["gxtest.iso", "gxtest2.iso", "gxtest3.iso", "gxtest4.iso", "gxtest5.iso", "gxtest6.iso"] {
        program(n, 30);
    }
}

/// The instruction cache program (M6-ICACHE): stores, DMA and HID0 writes over code it runs.
#[test]
fn icache_is_identical_under_run_fast() {
    program("icache.iso", 30);
}

/// The audio timing probe: AISCNT against the time base and AIDINTs per block, at both DSP rates
/// (M5), so its reads land at the same cycles under both engines.
#[test]
fn audiotest_is_identical_under_run_fast() {
    program("audiotest.iso", 200);
}

fn title(disc: &str, fields: u64, presses: &[&str]) {
    let Some(dir) = std::env::var_os("MANGO_ROMS") else {
        eprintln!("MANGO_ROMS is unset: skipping {disc}");
        return;
    };
    let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
    for engine in [Engine::Fast].into_iter().chain(jit_too()) {
        let (idle, skipped) = lockstep(&Path::new(&dir).join(disc), fields, &presses, false, engine);
        eprintln!("{disc}: {fields} fields identical under {engine:?}; idle loops {idle:08x?}, {skipped} instructions skipped");
        assert!(!idle.is_empty(), "{disc}: the fast loop found no idle loop");
    }
}

#[test]
fn wind_waker_is_identical_under_run_fast() {
    title("Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso", 1200, &[]);
}

#[test]
fn melee_is_identical_under_run_fast() {
    // titles.rs's melee_reaches_a_match: into a match on Great Bay by field 3900.
    let presses = [
        "400:A", "700:A", "1300:START", "1950:START", "2250:START:12", "2500:START:12", "2750:A:12", "3050:A:12",
        "3310:SUP+SRIGHT:30", "3340:SUP:9", "3340:SRIGHT:5", "3370:A:8", "3420:START:8", "3760:SRIGHT:60",
    ];
    title("Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso", 3900, &presses);
}
