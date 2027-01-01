#!/usr/bin/env bash
# Runs dlna-ctl in a hidden terminal of 80x24, so that a script can press keys
# and read the screen. It needs tmux.
#
#   scripts/tui.sh fakes              start with fake devices, without sound
#   scripts/tui.sh start CONFIG       start with the devices of a config file, and
#                                     with the queue of the last start
#   scripts/tui.sh service            the same as fakes, but dlna-ctld is the player
#   scripts/tui.sh keys j l Space     press keys, with the names of tmux
#   scripts/tui.sh show               print the screen
#   scripts/tui.sh do status          send a command to it, as a script would
#   scripts/tui.sh log                print the path of the log
#   scripts/tui.sh end                quit, and stop everything that this started
#
# DLNA_CTL_TUI is another name for the session, to run two at the same time.
set -euo pipefail
cd "$(dirname "$0")/.."

name=${DLNA_CTL_TUI:-dlna-ctl-tui}
directory=${TMPDIR:-/tmp}/$name-$UID
# Its own socket for commands. It never talks to a dlna-ctl of the user.
runtime=$directory/run
terminal() { tmux -L "$name" -f /dev/null "$@"; }

# start CONFIG [OPTION...]
start() {
    local config=$1
    shift
    cargo build --quiet --bin dlna-ctl
    rm -f "$directory/log"
    mkdir -p -m 700 "$runtime"
    terminal new-session -d -x 80 -y 24 -s main \
        "XDG_RUNTIME_DIR='$runtime' XDG_STATE_HOME='$directory' RUST_LOG=\${RUST_LOG:-debug,zbus=warn} target/debug/dlna-ctl --config '$config' --log-file '$directory/log' $* 2>'$directory/errors'"
    terminal set-option -g status off
}

fakes() {
    mkdir -p "$directory"
    rm -f "$directory/queue"
    cargo build --quiet -p dlna-ctl-core --example fake_devices
    target/debug/examples/fake_devices >"$directory/fakes.toml" 2>&1 &
    echo $! >"$directory/fakes.pid"
    for _ in $(seq 50); do
        grep -q renderer "$directory/fakes.toml" && break
        sleep 0.1
    done
    sleep 0.1
}

# Stops a program by the file with its process ID.
stop() {
    [ -f "$1" ] || return 0
    kill "$(cat "$1")" 2>/dev/null || true
    rm "$1"
}

case ${1:-} in
fakes)
    fakes
    start "$directory/fakes.toml" --queue-file "$directory/queue"
    ;;
service)
    fakes
    printf '[player]\nmax_volume = 100\n' >>"$directory/fakes.toml"
    cargo build --quiet --bin dlna-ctld
    mkdir -p -m 700 "$runtime"
    XDG_RUNTIME_DIR=$runtime target/debug/dlna-ctld --config "$directory/fakes.toml" \
        --queue-file "$directory/queue" >"$directory/service.log" 2>&1 &
    echo $! >"$directory/service.pid"
    for _ in $(seq 50); do
        [ -S "$runtime/dlna-ctl.sock" ] && break
        sleep 0.1
    done
    start "$directory/fakes.toml"
    ;;
start)
    mkdir -p "$directory"
    start "$(realpath "${2:?"start needs a config file"}")" --queue-file "$directory/queue"
    ;;
keys)
    shift
    for key in "$@"; do
        terminal send-keys -t main "$key"
        sleep 0.1
    done
    ;;
do)
    shift
    # The config file of the user can name the socket of a real player.
    XDG_CONFIG_HOME=$directory/no-config XDG_RUNTIME_DIR=$runtime target/debug/dlna-ctl "$@"
    ;;
show) terminal capture-pane -t main -p ;;
log) echo "$directory/log" ;;
end)
    terminal send-keys -t main C-c 2>/dev/null || true
    for _ in $(seq 40); do
        terminal has-session -t main 2>/dev/null || break
        sleep 0.1
    done
    cat "$directory/errors"
    stop "$directory/service.pid"
    stop "$directory/fakes.pid"
    ;;
*)
    sed -n '2,/^set /p' "$0" | grep '^#' | cut -c3-
    exit 2
    ;;
esac
