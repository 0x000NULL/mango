# hello

Mango's first program and the M0 gate (MIT). It boots from `hello.iso` through our apploader,
or as `hello.dol`. It draws the Mango paper background, eight bars in the house colours, an ink
rule, and a seed-red square that walks across the bottom.

**Seven bars show, not eight.** Bar 1 is Paper (F4EFE3h), the same colour as the background,
so the visible bars start at x = 128.

Golden: `084b6ac0f305d218` after 30 fields from `hello.iso` (`mango-test/tests/boot.rs`),
approved from the M2 contact sheet on 2026-10-16.
