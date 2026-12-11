#!/usr/bin/env bash
# Builds the desktop binaries (mango, mango-test) with profile-guided optimisation, training on
# our own test programs only (tests/roms/bin, MIT, committed), so any machine with the repo, CI
# included, regenerates the same profile: no disc, no title, nothing committed. The profile lives
# in target/pgo/ (never committed); the optimised binaries land in target/pgo-use/dist/.
#
#   scripts/pgo-build.sh [--target TRIPLE] [STEP...]   steps: instrument train merge use (default: all four)
#
# --target (or CARGO_BUILD_TARGET): instrument and build for that target, the binaries under
#             target/pgo-train/<triple>/dist/ and target/pgo-use/<triple>/dist/; training an
#             x86_64-apple-darwin build on an arm64 Mac runs through Rosetta (`arch -x86_64`).
#             Without it, the host, and the paths below.
# instrument: mango-test, `--profile dist` with -Cprofile-generate into target/pgo-train (the
#             build scripts' own counters are dropped);
# train:      every disc in tests/roms/bin headless for PGO_FRAMES fields (default 600) on mango-sw,
#             with the CPU on PGO_ENGINE (default jit, the desktop's default; the JIT's own code
#             is not profiled, the bus, the devices, the DSP and the renderer are);
# PGO_JOBS:   cargo jobs (default 4);
# merge:      the counters into target/pgo/mango.profdata with the toolchain's llvm-profdata
#             (`rustup component add llvm-tools`), the LLVM version beside it;
# use:        `--profile dist` with -Cprofile-use into target/pgo-use.
#
# Results never depend on the profile (the core is deterministic): a stale one only loses gain.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${CARGO_BUILD_TARGET:-}
steps=()
while [ $# -gt 0 ]; do
  case "$1" in
    --target) target=$2; shift 2 ;;
    --target=*) target=${1#--target=}; shift ;;
    *) steps+=("$1"); shift ;;
  esac
done
[ ${#steps[@]} -eq 0 ] && steps=(instrument train merge use)
frames=${PGO_FRAMES:-600}
engine=${PGO_ENGINE:-jit}
jobs=${PGO_JOBS:-4}

llvm=$(rustc -vV | sed -n 's/^LLVM version: //p' | tr -d '\r')
host=$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')
profdata="$(rustc --print sysroot | tr -d '\r')/lib/rustlib/$host/bin/llvm-profdata"
[ -x "$profdata" ] || profdata="$profdata.exe"

win() { if command -v cygpath > /dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }
raw=$(win "$PWD/target/pgo-train/raw")
prof=$(win "$PWD/target/pgo/mango.profdata")
# cargo's flag and output directories for the target (with --target, cargo adds <triple>/)
tflag=()
sub=""
if [ -n "$target" ]; then
  tflag=(--target "$target")
  sub="$target/"
fi
run=()
if [ "$target" = x86_64-apple-darwin ] && [ "$host" = aarch64-apple-darwin ]; then
  run=(arch -x86_64)
fi
bin=target/pgo-train/${sub}dist/mango-test
[ -x "$bin" ] || bin="$bin.exe"

for step in "${steps[@]}"; do
  case "$step" in
    instrument)
      rm -rf target/pgo-train/raw
      mkdir -p target/pgo-train/raw
      RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-Cprofile-generate=$raw" cargo build --locked -j "$jobs" --profile dist -p mango-test \
        --bin mango-test --target-dir target/pgo-train ${tflag[@]+"${tflag[@]}"}
      # the build scripts ran instrumented too (without --target): only the training runs count
      rm -f target/pgo-train/raw/*.profraw
      bin=target/pgo-train/${sub}dist/mango-test
      [ -x "$bin" ] || bin="$bin.exe"
      ;;
    train)
      # (the ${a[@]+...} form: macOS's bash 3.2 calls an empty array unbound under set -u)
      for iso in tests/roms/bin/*.iso; do
        out=$(MANGO_ENGINE=$engine ${run[@]+"${run[@]}"} "$bin" "$iso" --frames "$frames" 2>&1) || {
          echo "train: $(basename "$iso" .iso) failed: $(echo "$out" | tail -3)" >&2
          exit 2
        }
        echo "train: $(basename "$iso" .iso): $(echo "$out" | tail -1)"
      done
      # the instrumented binary really ran: its counters are there and not empty
      count=$(find target/pgo-train/raw -name '*.profraw' -size +0 | wc -l | tr -d ' ')
      if [ "$count" -eq 0 ]; then
        echo "train: no non-empty .profraw in target/pgo-train/raw (did the instrumented binary run?)" >&2
        exit 2
      fi
      echo "train: $count non-empty profile file(s)"
      ;;
    merge)
      if [ ! -x "$profdata" ]; then
        echo "no llvm-profdata in the toolchain: rustup component add llvm-tools" >&2
        exit 2
      fi
      if ! "$profdata" --version | grep -q "LLVM version $llvm"; then
        echo "llvm-profdata is not the toolchain's LLVM $llvm" >&2
        exit 2
      fi
      mkdir -p target/pgo
      "$profdata" merge -o "$prof" target/pgo-train/raw/*.profraw
      echo "$llvm" > target/pgo/LLVM
      echo "merge: target/pgo/mango.profdata ($(wc -c < target/pgo/mango.profdata) bytes, LLVM $llvm)"
      ;;
    use)
      RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-Cprofile-use=$prof" cargo build --locked -j "$jobs" --profile dist -p mango-test \
        -p mango-frontend --target-dir target/pgo-use ${tflag[@]+"${tflag[@]}"}
      echo "use: target/pgo-use/${sub}dist/"
      ;;
    *)
      echo "unknown step $step (instrument train merge use)" >&2
      exit 2
      ;;
  esac
done
