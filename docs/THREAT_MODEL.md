# Threat model

Update this document in the same commit as any behaviour it describes.

**Status:** M1 is in progress. The commit that adds the test for a control changes its status to `done` and names the test.

## Trust boundary

The LAN is semi-trusted at best. Any device on it can answer a discovery request, claim to be the amp, or return hostile XML. Every byte from the network is untrusted, including bytes from a pinned device.

UPnP has no authentication and no encryption. This program cannot add them.

The config file and the command line are trusted. The person who runs the program controls both.

## What we protect

- **The computer that runs the program:** no code execution, no crash, no unbounded memory use, no control of the terminal.
- **Other hosts:** no device can make the program send requests to a host of its choice.
- **The speakers and the people near them:** no volume change that nobody asked for.
- **Privacy:** library titles and LAN addresses stay on the machine.

## Controls

| Threat | Control | Milestone | Status |
|---|---|---|---|
| Remote connection to this program | No TCP listener. The only bound socket is the temporary UDP socket for discovery | M1 | done: `discovery.rs` closes it after each search. Check with `ss` in M5 |
| A device sends us to another host | See "Address policy" | M1 | done: tests in `address.rs`, `description.rs` and `discovery.rs`, redirect test in `http.rs`. No code reads names or proxy settings |
| Hostile track URL passed to the amp | The URL must be `http` and on the media server's host. Otherwise the item is shown as unplayable | M1 | done: tests in `didl.rs` |
| Oversized or slow replies | See "Limits" | M1 | done: tests in `http.rs` and `discovery.rs` |
| Endless container | See "Limits". Stop at an empty page, whatever `TotalMatches` says | M2 | planned |
| XML attacks | Reject any `DOCTYPE`. Resolve only the five predefined entities and character references. No recursion on nesting depth. No comparison of each attribute with all others | M1 | done: tests in `xml.rs` |
| Terminal escape codes | See "Display text" | M1 | done: tests in `text.rs`, `soap.rs`, `description.rs`, `didl.rs` and `connection_manager.rs` |
| SOAP or DIDL injection | One function builds all SOAP and one builds all DIDL. Each escapes every text value. No other code writes XML. Never forward the server's DIDL to the amp | M1 | done: tests in `soap.rs`, `metadata.rs` and `av_transport.rs` |
| Panic on bad input | Parsers return `Result`. No `unwrap`, `expect` or unchecked indexing on network data. Clippy enforces this in `dlna-ctl-upnp` | M1 | done for each parser so far: the lint, and tests of bad input in each module. `SCPD`: planned |
| Bad numbers | Checked parsing for position, duration, volume, counts and source format. No arithmetic that can overflow | M1 | done for DIDL, times and position: tests in `didl.rs`, `time.rs` and `av_transport.rs`. Volume: planned |
| Volume change that nobody asked for | See "Volume" | M3 | planned |
| Another device takes the place of a pinned one | If a pinned device does not answer, show an error. Never fall back to discovery | M3 | planned |
| Private data in logs | Log only to `--log-file`. Log titles and addresses only at debug level. Remove control characters from logged text | M4 | planned |
| Supply chain | Short dependency list, committed lockfile, `cargo-deny` and `cargo-audit` in CI, and a weekly `cargo-audit` | M0 | done: `ci.yml`, `scheduled.yml` |

### Address policy

- A host must be an IPv4 literal in `10.0.0.0/8`, `172.16.0.0/12` or `192.168.0.0/16`. Link-local and loopback addresses are refused.
- The host in a discovery reply's `LOCATION` must equal the address that sent the reply.
- `URLBase`, control URLs and `SCPDURL` must stay on the host of the description. The port can differ. A `URLBase` that breaks this rule is ignored, and the location takes its place.
- No redirects, no DNS, no proxy environment variables.
- A URL is printable ASCII without spaces or backslashes. This stops a URL that adds lines to a request. A server that sends unescaped non-ASCII URLs gets unplayable items.

Tests need loopback addresses. They pass a different policy in as a value. The real binary has no flag and no environment variable that relaxes the policy.

### Limits

Count the bytes that arrive. Do not trust `Content-Length`.

| Item | Limit |
|---|---|
| Discovery reply | 2 KB |
| Device or service description | 64 KB |
| URL | 2 KB |
| Status line and headers of a reply | 16 KB |
| Browse page | 4 MB |
| Any other SOAP reply | 64 KB |
| Connect timeout | 3 s |
| Total time for a request | 10 s |
| Discovered devices | 64 |
| Queue entries | 10,000 |

A real page of 200 albums is under 60 KB, so the browse limit leaves much room. The queue limit is new in this document: without it, a hostile server could send pages until memory runs out. The program shows a message when an add reaches it.

### Display text

Titles, artists, albums, device names, fault descriptions and the amp's `Sink` value are untrusted. `dlna-ctl-upnp` removes control characters (C0, DEL, C1) and bidirectional overrides from them. A line break or a tab becomes a space, so that words stay apart.

- Do this **after** character references are resolved. `&#27;` is an escape character too.
- Do it in the protocol crate, so every frontend is safe.
- Never do it to an ID or a URL. Send those back unchanged, and never display an ID.

### Volume

The amp drives speakers directly. A wrong value can hurt ears and damage speakers.

- Only a key press causes a volume write. Start, connect, reconnect and track change never do.
- One press is one step of 2. Presses made while a change is in flight are ignored.
- The program reads the volume first. If the read fails, it does not write.
- The value stays inside the amp's range and under `max_volume`.
- If the amp goes offline, a waiting press is dropped.

A hostile device that claims to be the amp can lie about the current volume. It cannot use that to make the real amp loud, because the write goes back to the same device.

## Process hardening

- `#![forbid(unsafe_code)]` in all three crates.
- The program never needs root or an extra capability. The README says to run it as a normal user.
- The program writes no file except the log.

## Fuzz targets

| Target | Milestone | Last run |
|---|---|---|
| `ssdp_response` | M2 | none |
| `description` | M2 | none |
| `soap_response` | M2 | none |
| `didl` | M2 | none |
| `step` | M3 | none |

Each one must run for 120 seconds without a crash before M5 ends.

## Risks that remain

No UPnP controller can prevent these:

- Any device on the LAN can control the amp directly. It does not need this program.
- An attacker who takes over the address of a pinned device can pretend to be that device.
- Anyone who can read LAN traffic can see what plays.
- During discovery, a hostile device can use the name of the real amp. Pin both devices in the config to avoid this.

## Not in scope

- A hostile user on the same computer.
- A fault in the amp itself that a valid UPnP command triggers.
- A hostile audio file. This program never opens one; the amp does.
