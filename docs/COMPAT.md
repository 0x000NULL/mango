# Compatibility

Every test program and title, with its result. Hashed goldens come from mango-sw at 1x and are
pinned only after a contact sheet is reviewed.

## Our own test programs (`tests/roms`, MIT)

| Program | Boots from | Result | Gate |
|---|---|---|---|
| hello | hello.iso (HLE boot + our apploader), hello.dol | Reaches its main loop; the heartbeat counts one per field; the same picture both ways | `mango-test/tests/boot.rs` (M0) |

| cputest | cputest.iso, cputest.dol | PASS: integer (libgcc 64-bit division, carries, strings, reservations, XER), FP (rounding modes, fused multiply-add, FPSCR, NaN priority, conversions, fres), paired singles and GQR quantization (clamping), exceptions (sc, trap, FP enabled, alignment, decrementer through its own handlers), the MMU (its own hashed page table, R/C, DSI on a miss and on PP = 11) | `mango-test/tests/cputest.rs` (M1) |

The hello picture (paper, eight bars in the house colours, an ink rule, a seed-red square walking
across) is not pinned yet: its golden goes with M2's contact sheet, and its FNV-1a 64 app golden
with M7.

## The FPU against TestFloat 3e (`mango-test/tests/testfloat.rs`)

4,856,992 cases, 0 mismatches (2026-10-16), in all four FPSCR rounding modes, tininess before
rounding: f64/f32 add, sub, mul, div and mulAdd (fadd(s), fsub(s), fmul(s), fdiv(s), fmadd(s);
mulAdd sampled every 15th case), f64_to_f32 (frsp), f64_to_i32 (fctiw; fctiwz in minMag),
f64_eq and f64_lt_quiet (fcmpu).

Exclusions, each a place where the Gekko differs from IEEE/TestFloat by its manuals:
- **NaN results are compared as "a NaN"**, not bit for bit: TestFloat's default NaN is x86's;
  the PowerPC propagates frA, then frB, then frC, quieted (PEM 3.3.1.7), and generates
  7FF80000_00000000 (PEM 3.3.1.7, Figure 3-17). Those rules are in `cpu/fpu_tests.rs`.
- **Invalid integer conversions are compared on their flags only**: the PowerPC's saturated
  values (7FFFFFFFh / 80000000h, NaN to 80000000h) are PEM table 3-12's, not TestFloat's.
- **fres, frsqrte, ps_res, ps_rsqrte** are estimates (Gekko manual 12: within 1/4096) and not in
  TestFloat; `cpu/fpu_tests.rs` checks the bound and the special cases.
- **Non-IEEE mode** (FPSCR[NI], Gekko manual tables 2-21/2-22) and **paired singles / psq_***
  (Gekko manual 2.2, 2.3.4.3.12, chapter 12) are Gekko-only; `cpu/fpu_tests.rs`.
- **Single-precision operations take single operands**: TestFloat's f32 cases are run with the
  operands loaded as singles, as a program would; the PEM leaves double-range operands to the
  single instructions undefined.
- **sqrt** is not tested: the Gekko has no fsqrt or fsqrts (Gekko manual 2.3.1.2); they raise an illegal-instruction program exception.

## Exit titles (`MANGO_ROMS`)

| Title | ID | Status |
|---|---|---|
| Super Smash Bros. Melee (v1.00) | GALE01 | not run yet (M1: CPU; M2: title screen) |
| The Legend of Zelda: The Wind Waker | GZLE01 | not run yet |
| Metroid Prime (v1.00) | GM8E01 | not run yet |
| Pikmin | GPIE01 | not run yet |
| Luigi's Mansion | GLME01 | not run yet |
| F-Zero GX | GFZE01 | not run yet |

## Per-game hacks

None.
