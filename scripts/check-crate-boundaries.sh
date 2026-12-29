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
check dlna-ctl-web dlna-ctl-core dlna-ctl-upnp dlna-ctl-server ratatui crossterm zbus

# The terminal program is a client. Only the player inside it, and the
# question for the devices, may know the crates of the player. Tests can too.
for file in crates/dlna-ctl/src/*.rs; do
    case ${file##*/} in
        standalone.rs | choice.rs | test_support.rs) continue ;;
    esac
    if sed '/^#\[cfg(test)\]$/,$d' "$file" | grep -nE 'dlna_ctl_(core|server|upnp)'; then
        echo "error: $file must use the player only through the protocol" >&2
        status=1
    fi
done

exit "$status"
