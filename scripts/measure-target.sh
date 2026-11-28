#!/usr/bin/env bash
# How big target/ gets, and how fast an edit rebuilds, under build settings
# that differ only in env vars (nothing in Cargo.toml changes):
#   default        Cargo's defaults: full debug info, incremental
#   nodebug        debug info off (CARGO_PROFILE_DEV_DEBUG=false)
#   nodebug-noinc  debug info off and incremental off
# Each builds `cargo test --workspace --no-run` from clean in its own target
# dir (removed afterwards), then times a rebuild after touching one server
# file. Prints key=value lines for the dashboard and a table at the end.
set -euo pipefail
cd "$(dirname "$0")/.."
base="${MEASURE_DIR:-target-measure}"
configs=(default nodebug nodebug-noinc)
results=()
i=0
for c in "${configs[@]}"; do
    i=$((i + 1))
    dir="$base/$c"
    rm -rf "$dir"
    env_args=()
    case "$c" in
        default) ;;
        nodebug) env_args=(CARGO_PROFILE_DEV_DEBUG=false) ;;
        nodebug-noinc) env_args=(CARGO_PROFILE_DEV_DEBUG=false CARGO_INCREMENTAL=0) ;;
    esac
    echo "config=$c step=$i step_total=${#configs[@]} msg=\"building from clean\""
    t0=$(date +%s)
    env "${env_args[@]}" CARGO_TARGET_DIR="$dir" cargo test --workspace --no-run --quiet
    t1=$(date +%s)
    size_mb=$(du -sm "$dir" | cut -f1)
    # An edit-compile loop: touch one engine file, rebuild the tests.
    touch core/crates/claudash-server/src/engine/core.rs
    t2=$(date +%s)
    env "${env_args[@]}" CARGO_TARGET_DIR="$dir" cargo test --workspace --no-run --quiet
    t3=$(date +%s)
    echo "config=$c size_mb=$size_mb clean_build_s=$((t1 - t0)) rebuild_s=$((t3 - t2))"
    results+=("$c $size_mb $((t1 - t0)) $((t3 - t2))")
    rm -rf "$dir"
done
rmdir "$base" 2>/dev/null || true
printf '\n%-15s %8s %10s %9s\n' config size_MB clean_s rebuild_s
for r in "${results[@]}"; do printf '%-15s %8s %10s %9s\n' $r; done
