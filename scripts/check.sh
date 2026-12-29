#!/usr/bin/env bash
# Runs what must pass before a commit. CI runs these checks too, and more.
set -uo pipefail
cd "$(dirname "$0")/.." || exit

status=0
run() {
    echo "== $*"
    "$@" || status=1
}

run cargo fmt --all --check
run cargo clippy --quiet --locked --all-targets -- -D warnings
run cargo test --quiet --locked --workspace
run scripts/check-crate-boundaries.sh
if command -v node >/dev/null; then
    run node --test --test-reporter=dot crates/dlna-ctl-web/tests/rules.test.mjs
else
    echo "== node is not installed. Only CI tests the scripts of the web page"
fi
for tool in deny audit; do
    if ! command -v "cargo-$tool" >/dev/null; then
        echo "== cargo $tool is not installed. Only CI checks this"
    elif [ "$tool" = deny ]; then
        run cargo deny --log-level error check
    else
        run cargo audit --quiet
    fi
done

[ "$status" = 0 ] && echo "ALL OK" || echo "NOT READY"
exit "$status"
