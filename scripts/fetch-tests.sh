#!/bin/sh
# Fetches and builds the pinned test suites (scripts/tests-pin.txt) into TESTS_DIR, which becomes
# MANGO_TESTS_DIR. Today: Berkeley TestFloat 3e (BSD-3-Clause) on SoftFloat 3e, built with the host
# C compiler; testfloat_gen writes the FPU vectors mango-test/tests/testfloat.rs checks. And
# Khronos's glslang, which mango-gpu's shaders_write_valid_glsl_es runs over the shaders' GLSL ES:
# for Linux built from its source tarball with the host toolchain (any glibc), for Windows the
# prebuilt release (both, so a Windows box can use what the container fetched).
#
# Linux x86_64 (CI runs it natively: needs curl, unzip, make, gcc, g++, python3; CMake is fetched,
# pinned). On Windows run
# scripts/fetch-tests-docker.sh, which runs this in a container.
#
# usage: scripts/fetch-tests.sh [TESTS_DIR]
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIR="${1:-${MANGO_TESTS_DIR:-$ROOT/tools/tests}}"
mkdir -p "$DIR"
DIR="$(cd "$DIR" && pwd)"
PIN="$ROOT/scripts/tests-pin.txt"
SRC="$DIR/src"
mkdir -p "$SRC"
fetch() {
    name="$1"
    line="$(awk -v n="$name" '$1 == n' "$PIN")"
    url="$(echo "$line" | awk '{ print $2 }')"
    sum="$(echo "$line" | awk '{ print $3 }')"
    file="$SRC/$(basename "$url")"
    if [ ! -f "$file" ] || [ "$(sha256sum "$file" | cut -d' ' -f1)" != "$sum" ]; then
        curl -fsSL --retry 5 -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    got="$(sha256sum "$file" | cut -d' ' -f1)"
    if [ "$got" != "$sum" ]; then
        echo "$name: sha256 $got, pinned $sum" >&2
        exit 1
    fi
    echo "$file"
}

# glslang into glslang/<os>/bin, current when its STAMP matches (the pins and this script). Linux:
# the standalone compiler alone, no SPIR-V optimizer or HLSL (only GLSL ES is checked).
GL_STAMP="$DIR/glslang/STAMP"
GL_WANT="$(grep '^glslang-' "$PIN" | cat - "$0" | sha256sum | cut -d' ' -f1)"
if [ -f "$GL_STAMP" ] && [ "$(cat "$GL_STAMP")" = "$GL_WANT" ]; then
    echo "glslang: current ($DIR/glslang)"
else
    rm -rf "$DIR/glslang"
    GL_TAR="$(fetch glslang-src)"
    GL_CMAKE_TAR="$(fetch glslang-cmake)"
    GL_WORK="$DIR/glslang-build"
    rm -rf "$GL_WORK"
    mkdir -p "$GL_WORK/cmake" "$DIR/glslang/linux/bin" "$DIR/glslang/windows"
    tar xzf "$GL_TAR" -C "$GL_WORK"
    tar xzf "$GL_CMAKE_TAR" -C "$GL_WORK/cmake" --strip-components=1
    CMAKE="$GL_WORK/cmake/bin/cmake"
    "$CMAKE" -S "$GL_WORK"/glslang-[0-9]* -B "$GL_WORK/build" -DCMAKE_BUILD_TYPE=Release -DENABLE_OPT=OFF \
        -DGLSLANG_TESTS=OFF -DENABLE_HLSL=OFF -DBUILD_EXTERNAL=OFF -DGLSLANG_ENABLE_INSTALL=OFF \
        -DBUILD_SHARED_LIBS=OFF >/dev/null
    "$CMAKE" --build "$GL_WORK/build" -j4 --target glslang-standalone >/dev/null
    cp "$GL_WORK/build/StandAlone/glslang" "$DIR/glslang/linux/bin/glslang"
    rm -rf "$GL_WORK"
    zip="$(fetch glslang-windows)"
    (cd "$DIR/glslang/windows" && unzip -q "$zip" 'bin/glslang.exe')
    test -f "$DIR/glslang/windows/bin/glslang.exe"
    echo "$GL_WANT" > "$GL_STAMP"
    echo "glslang: $("$DIR/glslang/linux/bin/glslang" --version | head -1)"
fi

STAMP="$DIR/testfloat/STAMP"
WANT="$(grep -v '^glslang-' "$PIN" | cat - "$0" | sha256sum | cut -d' ' -f1)"
if [ -f "$STAMP" ] && [ "$(cat "$STAMP")" = "$WANT" ]; then
    echo "testfloat: vectors current ($DIR/testfloat)"
    exit 0
fi
SF_ZIP="$(fetch softfloat)"
TF_ZIP="$(fetch testfloat)"

WORK="$DIR/testfloat-build"
rm -rf "$WORK"
mkdir -p "$WORK"
(cd "$WORK" && unzip -q "$SF_ZIP" && unzip -q "$TF_ZIP")
make -s -C "$WORK/SoftFloat-3e/build/Linux-x86_64-GCC" -j4 >/dev/null
make -s -C "$WORK/TestFloat-3e/build/Linux-x86_64-GCC" -j4 testfloat_gen >/dev/null
GEN="$WORK/TestFloat-3e/build/Linux-x86_64-GCC/testfloat_gen"

OUT="$DIR/testfloat/vectors"
rm -rf "$DIR/testfloat"
mkdir -p "$OUT"

# Every rounding mode the FPSCR has, tininess before rounding (PEM 3.3.6.2.2), level 1. The fused
# multiply-adds generate 6.1M cases a mode at level 1; every 15th is kept (deterministic, spread
# over the whole set). fctiwz is f64_to_i32 in minMag; -exact because fctiw reports inexact.
for op in f64_add f64_sub f64_mul f64_div f64_mulAdd f32_add f32_sub f32_mul f32_div f32_mulAdd f64_to_f32 f64_to_i32; do
    for mode in near_even minMag max min; do
        case "$op" in
            *mulAdd) "$GEN" -tininessbefore "-r$mode" "$op" | awk 'NR % 15 == 1' > "$OUT/$op-$mode.txt" ;;
            f64_to_i32) "$GEN" -exact "-r$mode" "$op" > "$OUT/$op-$mode.txt" ;;
            *) "$GEN" -tininessbefore "-r$mode" "$op" > "$OUT/$op-$mode.txt" ;;
        esac
    done
done
for op in f64_eq f64_lt_quiet; do
    "$GEN" "$op" > "$OUT/$op.txt"
done
rm -rf "$WORK"
echo "$WANT" > "$STAMP"
du -sh "$OUT"
ls "$OUT" | wc -l
