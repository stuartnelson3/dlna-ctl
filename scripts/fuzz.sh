#!/usr/bin/env bash
# Runs fuzz targets in parallel. It needs nightly Rust and cargo-fuzz.
#
#   scripts/fuzz.sh 120             all targets, 120 seconds each
#   scripts/fuzz.sh 60 step step    one target twice, with two random seeds
#
# After a failure, the input is in fuzz/artifacts/TARGET/.
set -euo pipefail
cd "$(dirname "$0")/.."

seconds=${1:?"usage: scripts/fuzz.sh SECONDS [TARGET...]"}
shift
if [ $# = 0 ]; then
    # The names have no spaces. The bash of macOS has no mapfile.
    # shellcheck disable=SC2046
    set -- $(cargo +nightly fuzz list)
fi
cargo +nightly fuzz build

logs=$(mktemp -d)
number=0
jobs=()
for target in "$@"; do
    number=$((number + 1))
    log=$logs/$number-$target.log
    mkdir -p "fuzz/corpus/$target"
    (
        if nice cargo +nightly fuzz run "$target" "fuzz/corpus/$target" "fuzz/seeds/$target" \
            -- -max_total_time="$seconds" -timeout=10 >"$log" 2>&1; then
            echo "ok      $target: $(grep DONE "$log" || true)"
        else
            echo "FAILED  $target: $(grep -A1 panicked "$log" | tr '\n' ' ' || true) see $log"
            exit 1
        fi
    ) &
    jobs+=($!)
done

status=0
for job in "${jobs[@]}"; do
    wait "$job" || status=1
done
exit "$status"
