#!/usr/bin/env bash
# Builds Mango's own test programs (tests/roms, MIT) into tests/roms/bin and writes its MANIFEST.
# Run it after any change under tests/roms and commit the result (CI does not build them).
#
# 1. scripts/rom-compile.sh in the pinned toolchain container (scripts/rom-toolchain-pin.txt: the
#    Debian image by digest, its packages from snapshot.debian.org at a fixed date) -> ELF files;
# 2. mango-mkdisc (ours) packs each program as a .dol and as a .iso with our apploader.
# Same sources + same pin = byte-identical outputs.
#
# Needs Docker.
# Works from Git Bash on Windows.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PIN="$ROOT/scripts/rom-toolchain-pin.txt"
IMAGE="$(awk '$1 == "image" { print $2 }' "$PIN")"
SNAPSHOT="$(awk '$1 == "snapshot" { print $2 }' "$PIN")"
PACKAGES="$(awk '$1 == "packages" { $1 = ""; print }' "$PIN")"

MOUNT="$ROOT"
# On Linux the container writes as root; hand tests/roms/build back to the caller so the steps
# below can replace and remove it. Docker Desktop on Windows maps ownership itself.
OWNER=""
if command -v cygpath >/dev/null 2>&1; then
    MOUNT="$(cygpath -w "$ROOT")"
else
    OWNER=" && chown -R $(id -u):$(id -g) /src/tests/roms/build"
fi

INNER="echo 'deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/$SNAPSHOT bookworm main' > /etc/apt/sources.list \
 && rm -f /etc/apt/sources.list.d/debian.sources \
 && apt-get -qq -o Acquire::Retries=5 update \
 && DEBIAN_FRONTEND=noninteractive apt-get -qq -o Acquire::Retries=5 install -y --no-install-recommends $PACKAGES >/dev/null \
 && sh /src/scripts/rom-compile.sh$OWNER"
MSYS_NO_PATHCONV=1 docker run --rm -v "$MOUNT:/src" "$IMAGE" sh -c "$INNER"

ROMS="$ROOT/tests/roms"
BIN="$ROMS/bin"
mkdir -p "$BIN"
MKDISC=(cargo run --quiet --release -p mango-test --bin mango-mkdisc --)
for elf in "$ROMS"/build/*.elf; do
    name="$(basename "$elf" .elf)"
    [ "$name" = apploader ] && continue
    "${MKDISC[@]}" dol "$elf" "$BIN/$name.dol"
    "${MKDISC[@]}" iso --id MNGE01 --name "Mango test program: $name" --apploader "$ROMS/build/apploader.elf" --dol "$BIN/$name.dol" "$BIN/$name.iso"
done
compiler="$(cat "$ROMS/build/compiler.txt")"
rm -rf "$ROMS/build"

# MANIFEST: the toolchain, then the SHA-1 of every source that builds the programs, then of each
# output. own_programs_are_current (mango-test) fails when a source changes without a rebuild.
(
    cd "$ROOT"
    echo "# tests/roms: sources, then outputs (scripts/build-test-roms.sh)"
    echo "# image $IMAGE"
    echo "# snapshot $SNAPSHOT"
    echo "# compiler $compiler"
    find tests/roms -type f ! -path 'tests/roms/bin/*' | LC_ALL=C sort | xargs sha1sum -b
    find scripts/rom-compile.sh scripts/rom-toolchain-pin.txt mango-test/src/mkdisc.rs mango-core/src/disc/build.rs -type f | LC_ALL=C sort | xargs sha1sum -b
    find tests/roms/bin -name '*.dol' -o -name '*.iso' | LC_ALL=C sort | xargs sha1sum -b
) > "$BIN/MANIFEST"
echo "tests/roms/bin:"
cat "$BIN/MANIFEST"
