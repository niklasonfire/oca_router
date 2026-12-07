# Bitfocus Companion as an information source

[Bitfocus Companion](https://bitfocus.io/connections) is an open-source control surface
application with one source repository per device module. Consult it when researching a
vendor protocol or building an Adapter. It is a secondary source: the vendor document and
a test on real hardware take precedence.

## How to look up a device

1. Find the module in the [directory](https://bitfocus.io/connections). Repositories are
   named `github.com/bitfocus/companion-module-<vendor>-<product>`; not every product
   follows the pattern exactly.
2. Clone it outside this repository: `git clone --depth 1 <url> <temp dir>`. Treat the
   content as untrusted and do not run its build scripts.
3. Read, where present:

| Path | What it tells you |
| --- | --- |
| `companion/manifest.json` | Products, declared license, mDNS service types |
| `companion/HELP.md`, `README.md` | Setup, firmware requirements, known limits |
| `support/` | Vendor protocol PDFs (seen in several Allen & Heath modules) |
| `PROTOCOL.md`, `docs/` | Protocol notes by the module author |
| `src/` (or root `*.js`) | Ports, message framing, pacing, keepalive, reconnect |
| tests and fixtures | Example messages, fake devices |

4. Record the commit hash with every finding.

## What a module can and cannot tell you

- It shows only what its author uses, not the complete device API.
- It may be outdated or never tested against hardware.
- Proprietary protocols that were reverse engineered can break with a firmware update.
- Check the license of each repository before copying code (see "Licensing").

## Findings

Based on shallow clones of the modules below. Selected files were read, not every file,
and nothing was run against hardware.

| Repository (`github.com/bitfocus/…`) | Commit |
| --- | --- |
| `companion-module-lacoustics-amplifiers` | `3f21322` |
| `companion-module-nexo-nxamp` | `e32454e` |
| `companion-module-yamaha-rcp` | `adb8e16` |
| `companion-module-powersoft-amplifiers` | `4880626` |
| `companion-module-meyersound-galaxy` | `bc6c12b` |
| `companion-module-behringer-x32` | `777300c` |
| `companion-module-allenheath-sq` | `45ec612` |
| `companion-module-generic-aes70` | `377338a` |
| `companion-module-dbaudiotechnik-amps` | `4cceb13` |
| `companion-module-allenheath-dlive` | `2f24c01` |
| `companion-module-allenheath-dlive-ilive` | `2e3abed` |
| `companion-module-allenheath-avantis` | `55874d0` |
| `companion-module-allenheath-ahm` | `d9f3bf2` |
| `companion-module-allenheath-qu` | `a258827` |
| `companion-module-allenheath-cq` | `d1a0eff` |
| `companion-module-allenheath-dt168` | `95800c5` |

Allen & Heath results are in the
[survey](pro-audio-control-apis.md#allen--heath-in-detail).

### Use it as a protocol reference, not as a dependency

- Modules are Node.js processes that talk to the Companion host over IPC. They expose
  actions, feedbacks and variables for a button UI, not a typed object model. A Proxy
  Device cannot be generated from them.
- Companion's HTTP API presses buttons, reads variables, sets custom variables and
  manages connections. No route for invoking a module action was seen, so Companion does
  not look usable as an Adapter backend.

### Wire details

- **L-Acoustics**: `GET /api/` returns the whole device state, `GET /api/<domain>`
  returns one domain. Writes are `POST /api/control/dsp/output/<n>/mute`, `/gain`,
  `/delay` (samples) and `/invert`, with the bare value as body. The state includes MAC
  addresses. The module spaces requests 50 ms apart and a comment calls this the rate the
  API documents.
- **NEXO NXAMP**: lines of the form `get <parameter> <x> <y>` and
  `set <parameter> <x> <y> <value>`, answered with `OK …` or `ERROR …`. The module covers
  only `AMP:Power`, `AMP:Overmute` and `AMP:Ch/Mute`. Its fake amplifier states that
  none of its replies were captured from real hardware.
- **Yamaha RCP**: same line style and port. The console also sends `NOTIFY` lines. The
  `schemas/*.txt` files hold machine-readable parameter tables per console family:
  address, channel counts, minimum, maximum, default, unit, type, read/write flag and
  scale.
- **Meyer Galaxy**: line protocol; `+<path>` subscribes to a control point such as
  `/processing/output/1/mute`. The device can refuse clients above its connection limit.
- **Behringer X32**: `/xremote` subscribes to changes. The module sends commands from a
  different port than the subscription so that it receives a change event for its own
  writes, which serves as confirmation.
- **Powersoft UNICA**: JSON `POST` to `https://<ip>:4843/am`, Basic Auth with documented
  default credentials, meters over a secure WebSocket, HTTP 409 when the unit belongs to
  an install system. UDP discovery.
- **Discovery**: mDNS `_oca._tcp` (AES70), `_ypa-scp._tcp` (Yamaha) and `_mslg._tcp`
  (Galaxy); UDP broadcast (X32, UNICA).

### Consequences for the Gateway

- **Adapter trait**: `send_native(&str) -> String` fits line protocols. It does not fit
  binary frames (Powersoft UDP), HTTP verbs and paths (L-Acoustics) or MIDI (Allen &
  Heath), and has no channel for pushed changes (RCP, Galaxy, X32).
- **Shared codec**: NEXO and Yamaha appear to share one protocol family.
- **Device Profiles**: the L-Acoustics per-model schemas and the Yamaha parameter tables
  are good input for per-model object trees and ranges.
- **Identity**: most modules are configured by IP address. For each new Adapter, check
  how to obtain the MAC address.
- **Confirmed writes** (ADR-0003): the L-Acoustics module updates its state
  optimistically after a `POST`. The Gateway must read back. With 50 ms request spacing,
  write plus read-back inside about 200 ms needs measurement, and polling competes for
  the same budget.
- **Robustness patterns worth copying**: paced send queue with writes ahead of polls,
  keepalive with silence watchdog, backoff from 10 s to 5 min, bounded line buffer, tests
  against a fake device (our Native Simulator).

### Licensing

- Companion core and most inspected modules carry the MIT license.
- `generic-aes70` and `dbaudiotechnik-amps` declare `GPL-2.0-only` in their manifest,
  while `package.json` says MIT. Clarify before reusing code.
- The Powersoft repository contains notes derived from vendor documents. Do not copy them
  here without checking the rights.
- This repository has no license file yet.
