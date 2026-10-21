#!/usr/bin/env bash
# Runs scripts/fetch-tests.sh in a Linux container (Windows / Git Bash, or any box without a C
# toolchain). TESTS_DIR defaults to $MANGO_TESTS_DIR, else tools/tests.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="${1:-${MANGO_TESTS_DIR:-$ROOT/tools/tests}}"
mkdir -p "$DIR"
DIR="$(cd "$DIR" && pwd)"
IMAGE="$(awk '$1 == "image" { print $2 }' "$ROOT/scripts/rom-toolchain-pin.txt")"
SNAPSHOT="$(awk '$1 == "snapshot" { print $2 }' "$ROOT/scripts/rom-toolchain-pin.txt")"
src="$ROOT"; tests="$DIR"
if command -v cygpath >/dev/null 2>&1; then src="$(cygpath -w "$ROOT")"; tests="$(cygpath -w "$DIR")"; fi
INNER="echo 'deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/$SNAPSHOT bookworm main' > /etc/apt/sources.list \
 && rm -f /etc/apt/sources.list.d/debian.sources && apt-get -qq -o Acquire::Retries=5 update \
 && DEBIAN_FRONTEND=noninteractive apt-get -qq -o Acquire::Retries=5 install -y --no-install-recommends make gcc g++ cmake python3 libc6-dev curl unzip ca-certificates >/dev/null \
 && sh /src/scripts/fetch-tests.sh /tests"
MSYS_NO_PATHCONV=1 docker run --rm -v "$src:/src" -v "$tests:/tests" "$IMAGE" sh -c "$INNER"
