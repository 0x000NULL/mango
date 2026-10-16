# Compatibility

Every test program and title, with its result. Hashed goldens come from mango-sw at 1x and are
pinned only after a contact sheet is reviewed.

## Our own test programs (`tests/roms`, MIT)

| Program | Boots from | Result | Gate |
|---|---|---|---|
| hello | hello.iso (HLE boot + our apploader), hello.dol | Reaches its main loop; the heartbeat counts one per field; the same picture both ways | `mango-test/tests/boot.rs` (M0) |

The hello picture (paper, eight bars in the house colours, an ink rule, a seed-red square walking
across) is not pinned yet: its golden goes with M2's contact sheet, and its FNV-1a 64 app golden
with M7.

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
