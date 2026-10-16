#!/bin/sh
# Compiles Mango's own test programs (tests/roms, MIT) to ELF files in tests/roms/build. Runs inside
# the toolchain container (scripts/build-test-roms.sh starts it): Debian's gcc-powerpc-linux-gnu,
# freestanding, with our own crt0, linker scripts and runtime; no libogc, no SDK (CLEAN-ROOM).
# The repo is mounted at /src, so no host path can reach the output.
set -eu

CC=powerpc-linux-gnu-gcc
# -Wa,-m750cl: the assembler takes the Gekko's paired-single and psq mnemonics (cputest).
# -msdata=none: no small-data bases for crt0 to set up. -g0 and --build-id=none: nothing in the
# output depends on the build machine or the time.
CFLAGS="-mcpu=750 -Wa,-m750cl -mbig-endian -mhard-float -msdata=none -fno-pic -O2 -std=c11 -Wall -Werror -ffreestanding -fno-builtin -fno-asynchronous-unwind-tables -fno-ident -g0"
LDFLAGS="-nostdlib -static -Wl,--build-id=none -Wl,-z,norelro -Wl,--no-warn-rwx-segments"

cd /src/tests/roms
rm -rf build
mkdir -p build

$CC $CFLAGS $LDFLAGS -T apploader/apploader.ld apploader/apploader.c -lgcc -o build/apploader.elf

for dir in */; do
    name="${dir%/}"
    case "$name" in apploader|common|bin|build) continue ;; esac
    $CC $CFLAGS $LDFLAGS -I common -T common/gc.ld common/crt0.S common/mrt.c "$name"/*.c -lgcc -o "build/$name.elf"
done
$CC --version | head -1 > build/compiler.txt
ls -l build
