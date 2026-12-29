# dlna-ctl

A small UPnP/DLNA controller in Rust. It browses a media server, queues music, and plays it on a network amplifier without gaps. `SPEC.md` is the brief; it is local and not in git. See `docs/PLAN.md` for the work, `docs/DESIGN.md` for the playback design, and `docs/THREAT_MODEL.md` for security.

## Rules

- Work in small steps. Before you write code, state the plan in 2-3 lines.
- Put business rules in pure functions and test them directly. Keep I/O at the edges.
- Each change has a test. Fix a bug with a test that fails first.
- Investigate with the real devices before you decide on a cause. Record what the amp really does in `docs/SA2.md`.
- State edge cases and assumptions. Do not choose silently.
- Do not add a dependency that is not in section 7 of `SPEC.md` without asking.
- Do not add a feature from the "Not in v1" list without asking.
- Keep the crate boundaries: `dlna-ctl` depends on `dlna-ctl-server`, which depends on `dlna-ctl-core`, which depends on `dlna-ctl-upnp`. Never the other way. `dlna-ctl-protocol` depends on none of them, and `dlna-ctl-web` only on `dlna-ctl-protocol`.
- When a command for scripts changes, update `skills/dlna-ctl/SKILL.md` in the same commit.
- Update `docs/THREAT_MODEL.md` in the same commit as the behaviour it describes.
- Use the `simple-made-easy` skill for design and review, and the `simple-english` skill for prose, if they are installed.

## Testing

- `scripts/check.sh` runs all checks for a commit.
- `scripts/fuzz.sh SECONDS [TARGET...]` runs fuzz targets in parallel. CI runs each for 60 seconds. Name a target twice to use two random seeds. Use it after a change to a parser or to the player.
- `scripts/tui.sh` runs the program in a hidden terminal. `fakes` starts it with a fake media server and a fake amp, `keys` presses keys, `show` prints the screen, `do` sends a command as a script would, and `end` quits. Use it after each change to the UI.
- `cargo run -p dlna-ctl-core --example fake_devices` starts only the fakes, and prints a config file for them. They have an invented library, and make no sound. The tests in `crates/dlna-ctl-core/tests/` use the same fakes.
- `scripts/screenshot.py` and `scripts/page.mjs pictures` make the pictures in the README again. Run them when the terminal or the page looks different.
- `node --test crates/dlna-ctl-web/tests/rules.test.mjs` tests the rules of the web page. `scripts/page.mjs` tests the page in Chromium with the fakes, and `scripts/page.mjs DIRECTORY` also makes pictures. `scripts/page.mjs serve` runs it, to try it by hand. Use them after each change to the page.
- To test the media controls, run `dbus-run-session -- bash`. In that shell, use `scripts/tui.sh fakes` and `playerctl -p dlna_ctl`. This does not touch the controls of the desktop.
- `cargo run -p dlna-ctl-core --example stream_probe` plays on a real amp, to learn what it does. The rules below apply.
- A fake proves only what we already know. Test a change to playback on the real amp too.

## The amp

- Ask before any command that makes the amp play or changes its volume. It drives speakers in a home.
- Reads, such as `GetTransportInfo`, are fine.
- Do not go past the M1 gate in `docs/PLAN.md` without a go-ahead.

## Commits

- Work on `main`. Do not create branches.
- Ask before each commit. Show the files and the message, and wait for a yes.
- Before each commit, these must pass for the workspace: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- One fix per commit. Each commit has its test.
- Before each commit, check that `README.md` is still true. If it is not, update it in the same commit.
- Do not commit LAN addresses, hostnames, device UUIDs or the content of the library. The repository is public.
- End the message with the `Co-Authored-By` line from the session.
- Do not push, tag or release unless asked.
