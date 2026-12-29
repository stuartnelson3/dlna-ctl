#!/usr/bin/env bash
# Fails if a crate depends on something that belongs in a crate above it.
# See section 3 of the brief and docs/PLAN.md, M0.
set -euo pipefail
cd "$(dirname "$0")/.."

status=0

# check CRATE NAME...: CRATE must not depend on NAME, or on a crate from the
# same family, such as ratatui-core.
check() {
    local crate=$1 tree name
    shift
    # A separate assignment, so that a failure of cargo stops the script.
    tree=$(cargo tree --locked -p "$crate" -e normal --prefix none --format '{p}')
    for name in "$@"; do
        if grep -E "^${name}([-_][^ ]*)? " <<<"$tree"; then
            echo "error: $crate must not depend on $name" >&2
            status=1
        fi
    done
}

check dlna-ctl-core ratatui crossterm
check dlna-ctl-upnp toml ratatui crossterm
check dlna-ctl-server ratatui crossterm zbus
# A client must not need the player, so the messages between them must not.
check dlna-ctl-protocol dlna-ctl-core dlna-ctl-upnp hyper ratatui crossterm

exit "$status"
