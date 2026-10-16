//! The FPU against Berkeley TestFloat 3e (BSD-3-Clause; scripts/fetch-tests.sh writes the vectors
//! into MANGO_TESTS_DIR/testfloat/vectors). Every case runs through the real instruction (fadd,
//! fadds, fmadd, frsp, fctiw, fcmpu, ...) with the FPSCR's rounding mode set and its status read
//! back. Documented differences (docs/COMPAT.md, "FPU vs TestFloat"):
//! - NaN results are compared as NaN only (the PowerPC's NaN rules are our own tests' business);
//! - an invalid integer conversion is compared on its flags only (TestFloat's saturated value
//!   follows its x86 build; the PowerPC's is PEM table 3-12's);
//! - TestFloat's f32 operations are run on the PowerPC's single-precision instructions with the
//!   operands loaded as singles, as a program would.
//!
//! Missing vectors skip, or fail under MANGO_TESTS_REQUIRED=1 (CI).

use mango_core::bus::Bus;
use mango_core::cpu::fpscr;
use mango_core::cpu::softfloat::is_nan;
use mango_core::cpu::{Cpu, double_to_single, msr, single_to_double};
use std::path::Path;

const A: u32 = 1;
const B: u32 = 2;
const C: u32 = 3;
const D: u32 = 4;

fn a_form(primary: u32, xo: u32) -> u32 {
    (primary << 26) | (D << 21) | (A << 16) | (B << 11) | (C << 6) | (xo << 1)
}

fn x_form(xo: u32) -> u32 {
    (63 << 26) | (D << 21) | (A << 16) | (B << 11) | (xo << 1)
}

#[derive(Clone, Copy)]
enum Kind {
    /// Two or three operands, a result in the same format: (opcode word, single, three operands)
    Arith {
        op: u32,
        single: bool,
        three: bool,
    },
    ToF32,
    ToI32,
    Eq,
    Lt,
}

struct Rig {
    cpu: Cpu,
    bus: Bus,
}

impl Rig {
    fn new() -> Rig {
        let mut cpu = Cpu::new();
        cpu.msr = msr::FP;
        cpu.pc = 0x1000;
        Rig { cpu, bus: Bus::new() }
    }

    fn run(&mut self, op: u32, rn: u32) {
        self.cpu.fpscr = rn;
        self.cpu.pc = 0x1000;
        self.cpu.execute_one(&mut self.bus, op).unwrap();
    }

    /// TestFloat's flags: inexact 1, underflow 2, overflow 4, infinite 8, invalid 16.
    fn flags(&self) -> u32 {
        let f = self.cpu.fpscr;
        (f & fpscr::XX != 0) as u32
            | ((f & fpscr::UX != 0) as u32) << 1
            | ((f & fpscr::OX != 0) as u32) << 2
            | ((f & fpscr::ZX != 0) as u32) << 3
            | ((f & fpscr::VX != 0) as u32) << 4
    }
}

fn hex(s: &str) -> u64 {
    u64::from_str_radix(s, 16).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn rn_of(mode: &str) -> u32 {
    match mode {
        "near_even" => 0,
        "minMag" => 1,
        "max" => 2,
        "min" => 3,
        other => panic!("{other}"),
    }
}

/// Runs one vector file; returns (cases, mismatches) and prints the first few mismatches.
fn check_file(path: &Path, kind: Kind, rn: u32) -> (usize, usize) {
    let text = std::fs::read_to_string(path).unwrap();
    let mut rig = Rig::new();
    let (mut n, mut bad) = (0, 0);
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.is_empty() {
            continue;
        }
        n += 1;
        let want_flags = hex(f[f.len() - 1]) as u32;
        let ok = match kind {
            Kind::Arith { op, single, three } => {
                let conv = |s: &str| if single { single_to_double(hex(s) as u32) } else { hex(s) };
                rig.cpu.ps0[A as usize] = conv(f[0]);
                // TestFloat's operand order is a, b, c for a*b + c: frA, frC, frB.
                if three {
                    rig.cpu.ps0[C as usize] = conv(f[1]);
                    rig.cpu.ps0[B as usize] = conv(f[2]);
                } else {
                    // Two operands: the instruction reads frB (add, sub, div) or frC (mul).
                    rig.cpu.ps0[B as usize] = conv(f[1]);
                    rig.cpu.ps0[C as usize] = conv(f[1]);
                }
                rig.run(op, rn);
                let want = hex(f[f.len() - 2]);
                let got = rig.cpu.ps0[D as usize];
                let value_ok = if single {
                    let want_d = single_to_double(want as u32);
                    if is_nan(want_d) { is_nan(got) } else { double_to_single(got) as u64 == want && single_to_double(want as u32) == got }
                } else if is_nan(want) {
                    is_nan(got)
                } else {
                    got == want
                };
                value_ok && rig.flags() == want_flags
            }
            Kind::ToF32 => {
                rig.cpu.ps0[B as usize] = hex(f[0]);
                rig.run(x_form(12), rn);
                let want = hex(f[1]);
                let got = rig.cpu.ps0[D as usize];
                let value_ok = if is_nan(single_to_double(want as u32)) { is_nan(got) } else { double_to_single(got) as u64 == want };
                value_ok && rig.flags() == want_flags
            }
            Kind::ToI32 => {
                rig.cpu.ps0[B as usize] = hex(f[0]);
                // fctiwz for minMag, fctiw otherwise (with the mode in FPSCR[RN]).
                rig.run(x_form(if rn == 1 { 15 } else { 14 }), rn);
                let got = rig.cpu.ps0[D as usize] as u32 as u64;
                let invalid = want_flags & 16 != 0;
                (invalid || got == hex(f[1])) && rig.flags() == want_flags
            }
            Kind::Eq | Kind::Lt => {
                rig.cpu.ps0[A as usize] = hex(f[0]);
                rig.cpu.ps0[B as usize] = hex(f[1]);
                rig.run(x_form(0) & !(31 << 21), 0); // fcmpu cr0
                let cr = rig.cpu.cr_field(0);
                let got = match kind {
                    Kind::Eq => cr & 2 != 0,
                    _ => cr & 8 != 0,
                };
                got == (f[2] == "1") && rig.flags() == want_flags
            }
        };
        if !ok {
            bad += 1;
            if bad <= 5 {
                eprintln!(
                    "{}: {line}  -> got {:016x} flags {:02x}",
                    path.file_name().unwrap().to_string_lossy(),
                    rig.cpu.ps0[D as usize],
                    rig.flags()
                );
            }
        }
    }
    (n, bad)
}

#[test]
fn fpu_matches_testfloat() {
    let Some(dir) = mango_test::tests_dir() else {
        eprintln!("MANGO_TESTS_DIR unset: skipping TestFloat");
        return;
    };
    let vectors = dir.join("testfloat/vectors");
    if !vectors.is_dir() {
        assert!(!mango_test::tests_required(), "{} missing: run scripts/fetch-tests.sh", vectors.display());
        eprintln!("{} missing: skipping TestFloat", vectors.display());
        return;
    }
    let arith = [
        ("f64_add", a_form(63, 21), false, false),
        ("f64_sub", a_form(63, 20), false, false),
        ("f64_mul", a_form(63, 25), false, false),
        ("f64_div", a_form(63, 18), false, false),
        ("f64_mulAdd", a_form(63, 29), false, true),
        ("f32_add", a_form(59, 21), true, false),
        ("f32_sub", a_form(59, 20), true, false),
        ("f32_mul", a_form(59, 25), true, false),
        ("f32_div", a_form(59, 18), true, false),
        ("f32_mulAdd", a_form(59, 29), true, true),
    ];
    let mut jobs: Vec<(String, Kind, u32)> = Vec::new();
    for mode in ["near_even", "minMag", "max", "min"] {
        for (name, op, single, three) in arith {
            jobs.push((format!("{name}-{mode}.txt"), Kind::Arith { op, single, three }, rn_of(mode)));
        }
        jobs.push((format!("f64_to_f32-{mode}.txt"), Kind::ToF32, rn_of(mode)));
        jobs.push((format!("f64_to_i32-{mode}.txt"), Kind::ToI32, rn_of(mode)));
    }
    jobs.push(("f64_eq.txt".into(), Kind::Eq, 0));
    jobs.push(("f64_lt_quiet.txt".into(), Kind::Lt, 0));
    // One thread per file, four at a time.
    let mut total = (0, 0);
    let mut failed = Vec::new();
    for chunk in jobs.chunks(4) {
        let results: Vec<(String, usize, usize)> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|(file, kind, rn)| {
                    let path = vectors.join(file);
                    let (kind, rn, file) = (*kind, *rn, file.clone());
                    s.spawn(move || {
                        assert!(path.is_file(), "{} missing: run scripts/fetch-tests.sh", path.display());
                        let (n, bad) = check_file(&path, kind, rn);
                        (file, n, bad)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (file, n, bad) in results {
            total.0 += n;
            total.1 += bad;
            if bad > 0 {
                failed.push(format!("{file}: {bad} of {n}"));
            }
        }
    }
    eprintln!("TestFloat: {} cases, {} mismatches", total.0, total.1);
    assert!(failed.is_empty(), "TestFloat mismatches:\n{}", failed.join("\n"));
}
