#!/usr/bin/env bash
# A profile-guided build of the program (docs/running.md, "A profile-guided build").
#
#   scripts/pgo-build.sh [--keep] [--profile FILE] [--stop N] [--init "OPTIONS"] DISC ...
#
# Builds an instrumented copy of `solstice`, runs it as a training workload -- a type D IPL from
# each DISC (a licensed internal code disc, by path or URL, as `--cdrom` takes it) to past the
# logo panel, on the instruction clock -- merges the profiles the runs leave, and builds the
# program again with them.  `--stop` (the step cap) and `--init` (more `solstice init` options,
# such as a model's) apply to the DISCs after them.  `--keep` keeps the work directory and the
# merged profile in it, crates/target/pgo-work/solstice.profdata; `--profile FILE` skips the
# training and builds with a kept profile.  The training runs are a workload, not a test: what
# they reach is not checked beyond their exit and the logo panel.
#
# Needs the toolchain's `llvm-profdata` (`rustup component add llvm-tools`).  The profile belongs
# to the compiler, the source and the release profile's settings it was made with: make it again
# after any of them changes.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
crates=$root/crates
host=$(rustc -vV | sed -n 's/^host: //p')
profdata=$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata
work=$crates/target/pgo-work
out=$crates/target/pgo

stop=600000000
init=""
keep=0
profile=""
runs=()
while [ $# -gt 0 ]; do
    case $1 in
        --stop) stop=$2; shift 2 ;;
        --init) init=$2; shift 2 ;;
        --keep) keep=1; shift ;;
        --profile) profile=$(cd "$(dirname "$2")" && pwd)/$(basename "$2"); shift 2 ;;
        -h|--help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "pgo-build: unknown option $1" >&2; exit 2 ;;
        *) runs+=("$stop|$init|$1"); shift ;;
    esac
done
if [ -z "$profile" ] && [ ${#runs[@]} -eq 0 ]; then
    echo "pgo-build: name at least one disc to train on, or --profile FILE (--help)" >&2; exit 2
fi
if [ ! -x "$profdata" ]; then
    echo "pgo-build: no llvm-profdata at $profdata: rustup component add llvm-tools" >&2; exit 1
fi

# `--target` keeps RUSTFLAGS off the build scripts; the program lands under $host/release.
build() { (cd "$crates" && RUSTFLAGS="$1" cargo build --release -p solstice --target "$host" --target-dir "$2"); }

trained=0
if [ -z "$profile" ]; then
    trained=1; rm -rf "$work"; mkdir -p "$work/raw"
    build "-Cprofile-generate=$work/raw" "$work/target"
    gen=$work/target/$host/release/solstice
    n=0
    for run in "${runs[@]}"; do
        n=$((n + 1)); IFS='|' read -r s opts disc <<< "$run"; m=$work/machine-$n
        # shellcheck disable=SC2086  # the --init options are words
        "$gen" init "$m" --station 0.0=3477-FC:$((23230 + n)) --serial 10-54321 --unique-id 0004AC054321 $opts > "$m.init" 2>&1
        printf '\n[clock]\nsource = "instructions"\ntod_start = "2026-06-15"\n' >> "$m/chassis.toml"
        echo "pgo-build: training run $n: D IPL from $disc to $s steps"
        rc=0
        LLVM_PROFILE_FILE=$work/raw/run-$n-%p-%m.profraw env -u DISPLAY -u WAYLAND_DISPLAY \
            "$gen" boot "$m" --ipl D --keyswitch M --cdrom "$disc" --no-panel --stop "$s" > "$m.boot" 2>&1 || rc=$?
        # The cap is the expected end (exit 0); anything else leaves the profile unwritten or partial.
        if [ $rc -ne 0 ]; then echo "pgo-build: training run $n exited $rc (see $m.boot)" >&2; exit 1; fi
        grep -m1 'logo panel' "$m.boot" || echo "pgo-build: training run $n did not reach the logo panel" >&2
    done
    profile=$work/solstice.profdata
    "$profdata" merge -o "$profile" "$work"/raw/*.profraw
fi

build "-Cprofile-use=$profile" "$out"
echo "pgo-build: $out/$host/release/solstice"
if [ $trained -eq 1 ] && [ $keep -eq 0 ]; then rm -rf "$work"; fi
