# Allen & Heath SQ: suitability and OCA mapping

Question: can the Gateway present an Allen & Heath SQ-5/6/7 mixer as a Proxy Device, and
which OCA objects represent its controls?

Answer: **yes, with limits.** The vendor documents a bidirectional protocol with get, set
and change messages for mutes, levels, pan/balance and assignments. It offers no device
identity, no discovery and no preamp, EQ or dynamics control. The Gateway's Adapter
interface, value types and Device Profiles are shaped for 4-channel amplifiers over UDP
and must be generalised first (see "Consequences").

## Sources

| Source | Version | Role |
| --- | --- | --- |
| [SQ MIDI Protocol Issue 5](https://www.allen-heath.com/content/uploads/2023/11/SQ-MIDI-Protocol-Issue5.pdf) | SQ firmware V1.5.0 or later | Original SQ wire format and parameter assignments. |
| [`bitfocus/companion-module-allenheath-sq`](https://github.com/bitfocus/companion-module-allenheath-sq) | commit `45ec612`, MIT | Secondary reference for behaviour reported by another implementation. |
| [SQ MIDI Protocol – Firmware V1.6](https://support.allen-heath.com/hc/en-gb/articles/47793519540497-SQ-MIDI-Protocol-Firmware-V1-6) | SQ-5/6/7, firmware 1.6 | Firmware-specific assignments and mixer behaviour. |
| [SQ+ MIDI Protocol – Firmware V2.0.3](https://support.allen-heath.com/hc/en-gb/articles/47793537575953-SQ-MIDI-Protocol-Firmware-V2-0-3) | SQ5+/SQ6+/SQ7+, firmware 2.0.3 | SQ+ assignments and mixer behaviour. |

Nothing was tested on hardware.

## Protocol

### Transport

- MIDI over TCP, port **51325**, to the mixer's IP. No framing beyond MIDI itself.
  Messages are MIDI Control Change, Program Change and Note On/Off.
- Running status may occur in the mixer's output; the Companion module runs a MIDI
  tokenizer over the byte stream (`src/midi/tokenize/`).
- The connection is long-lived. The module keeps one socket open and parses everything
  the mixer sends.
- Number of simultaneous TCP clients: **not documented.** A 2018 forum post claims the SQ
  allowed only one; unverified. Matters because MixPad and other tools may compete with
  the Gateway (cf. CONTEXT: one controller per Native Device).

### Mixer settings the Gateway cannot read

| Setting | Where | Effect |
| --- | --- | --- |
| MIDI channel `N` (1–16) | Utility › General › MIDI | Low nibble of every status byte (`BN`, `CN`, `9N`). Wrong channel: the mixer ignores us. |
| NRPN Fader Law | same screen | Linear Taper (14 bit, default) or Audio Taper (about 255 steps). Changes the level encoding in both directions. |

Both must be part of the Proxy Device setup. The MIDI channel could possibly be detected
by sending a get on each channel and seeing which one answers (untested idea).

### Reading and writing a parameter

An NRPN consists of an upper and a lower seven-bit address. Send both
address components on the configured MIDI channel before reading or writing.
For a write, follow the address with the upper and lower value components.
A read returns the same address/value frame that the mixer uses for a
surface change.

For example, the Gateway can read the mute on Input 19 over MIDI channel 3
with `B2 63 00 B2 62 12 B2 60 7F`. A reply ending in
`B2 06 00 B2 26 01` reports that the channel is muted. The example uses
the Input mute base plus 18 and the status byte for channel 3. The LR mute
uses its own address, separate from the Input range.

The Gateway writes explicit values and reads them back to confirm changes.
Relative increment and decrement commands are unnecessary for this path.
See the source manuals for scene and surface-control commands.

### Firmware-specific profiles

- SQ 1.5 exposes three matrices. SQ 1.6 adds master level and mute on
  matrices 4–6. On both, sends reach matrices 1–3.
- SQ+ exposes sends to all six matrices and reassigns master and matrix-send
  addresses. Select the profile at setup. A firmware mismatch can target
  the wrong control without producing a protocol error.
- The adapter's [profile code](../../crates/allenheath-sq/src/profile.rs)
  records the address ranges that it needs. Its
  [send layout](../../crates/allenheath-sq/src/sends.rs) calculates
  destinations as 14-bit offsets, so crossing a seven-bit boundary carries
  into the upper address byte.
- SQ+ also supports cues, MIDI Show Control and optional MIDI channels for
  RackUltra FX. These features are outside the current profile.

### Value conversion

Use Linear Taper on the mixer. A level uses both seven-bit components as a
14-bit integer. The adapter [interpolates between numeric reference
points](../../crates/allenheath-sq/src/taper.rs) from the published SQ mapping.
It also preserves the existing low-level behaviour between the mute code
and the quietest finite level. A single fitted line can produce different
raw values. The test suite checks with fractional settings and the complete
wire range.

The two halves of pan and balance are scaled separately. Each uses the
distance from the centre code to the end of that side. The
[conversion](../../crates/allenheath-sq/src/pan.rs) sends computed half steps
away from the centre, then decodes incoming values into the AES70 range.

### Behaviour relevant to the Gateway

- **Pushed changes:** the mixer sends set messages when values change on the surface
  (the module updates its level, mute and pan variables from them). Polling is not
  needed for the mapped parameters. Unverified on our side whether every parameter
  type is pushed and whether a second client receives them.
- **No echo of our own writes:** the module notes that an SQ-5 on firmware 1.5 does not
  echo a mute set. Confirmation (ADR-0003) therefore needs a get after the set. Whether
  level sets echo is unknown.
- **Bulk reads:** the Companion implementation staggers its startup reads.
  The Gateway independently schedules a paced read of the property tree.
- **No current-scene query.** The mixer sends a program change when a scene is
  recalled (stated in V1.6 and V2.0.3); the scene active at connect is unknown.
- **No identity:** no model, firmware, serial number or MAC query exists.
- **Firmware 1.6:** the module warns that mono matrices introduced in 1.6 are not
  controllable over MIDI and may disturb matrix addressing. The V1.6 document lists
  mutes and master levels for matrices 4–6 but no sends to them.

### Not available over MIDI (all three documents)

Preamp gain, phantom power, pad, HPF, gate, PEQ, compressor, delay, channel names and
colours, meters. SQ-5/6/7 share all channel counts; they differ only in soft keys and
soft rotaries, which are surface features.

## Suitability

| Gateway requirement | SQ | Verdict |
| --- | --- | --- |
| Read current value | Get for mute, level, pan, assign | Fits |
| Confirmed write (ADR-0003) | Set, then get | Fits; one TCP round trip more |
| Detect front-panel changes | Pushed by the mixer | Better than CODA; needs a push path |
| Scan | None documented | Gap: add by IP address, or probe port 51325 |
| Identity by MAC | None in protocol | Gap: ARP/neighbour table after connecting (same L2 only) |
| Device Profile from reported model | Neither model nor firmware reported | Gap: profiles `SQ` and `SQ+` with different address tables, chosen at setup |
| Native Simulator | Simple state machine over NRPN | Fits |
| One controller per device | Client limit unknown | Open: hardware test |

The SQ is a useful second device class precisely because it differs from CODA on every
axis the current code assumes: TCP instead of UDP, binary instead of text, push instead
of poll, a large object tree instead of four channels, and no self-description.

## OCA mapping

Conventions follow the existing Proxy Devices: one `OcaBlock` per strip under the root
block, role paths like `Input 1/Mute`. Levels use `OcaGain` in dB with range
**−90 to +10 dB, where −90 stands for −∞** (`00 00`), because OCA has no −∞. Pan and
balance use `OcaPanBalance.Position` from −1.0 (left) to +1.0 (right). An assign uses
`OcaSwitch` with positions `Off`, `On`.

### Phase 1: strip masters (about 350 workers in about 110 blocks)

| Block | Workers exposed by the profile |
| --- | --- |
| `Input n`, `Group n`, `FX Return n` | `Mute`, `Fader`, `Pan`, `LR Assign` |
| `LR`, `Aux n` | `Mute`, `Fader`, `Balance` |
| `FX Send n`, `DCA n` | `Mute`, `Fader` |
| `Matrix n` | `Mute`, `Fader`, and `Balance` on the first three matrices |
| `Mute Group n` | `Mute` |

Common objects keep their object numbers across firmware choices.

On the SQ an input's main fader *is* its send level to LR, so `Fader` and `Pan` use the
"to LR" parameters. `OcaPanBalance.MidpointGain` has no SQ counterpart; it reads a fixed
value and refuses writes.

### Phase 2: sends (implemented)

Per source block a child block `Sends`, inside it one block per destination:

| Path | Workers |
| --- | --- |
| `Input n/Sends/Aux m` | `Level` (`OcaGain`), `Pan` (`OcaPanBalance`), `Assign` (`OcaSwitch`) |
| `Input n/Sends/FX Send m` | `Level`, `Assign` |
| `Input n/Sends/Group m` | `Assign` |
| `Group n/Sends/…`, `FX Return n/Sends/…` | same pattern per the vendor tables |
| `LR/Sends/Matrix m`, `Aux n/Sends/Matrix m`, `Group n/Sends/Matrix m` | `Level`, `Balance`, `Assign` |

`OcaMatrix` was considered for sends and rejected: it addresses one cell at a time
through a proxy object, and common Controllers such as AES70 Explorer show it poorly.

A Group send row has one fewer Aux destination for each increase in the
one-based Group number, ending with no Aux sends for Group 12. The adapter
reserves object numbers for missing destinations and for all six matrices.
This keeps the object numbers of existing destinations stable across
profiles.

| Firmware | Send properties | All properties | Blocks incl. root | Total objects | Root recursive response | Loopback full read |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| SQ 1.5 | 3,655 | 4,007 | 1,943 | 5,952 | 115,118 bytes | about 66 s |
| SQ 1.6 | 3,655 | 4,013 | 1,946 | 5,961 | 115,292 bytes | about 66 s |
| SQ+ | 3,880 | 4,238 | 2,021 | 6,261 | 121,142 bytes | about 70 s |

The response sizes include OCP.1 framing. A single Controller's concurrent
Get of every property completed with zero errors in loopback tests both
during and after the initial read. Default slot counts are 8,014 on SQ 1.5,
8,026 on SQ 1.6 and 8,476 on SQ+. Cached Gets still complete without occupying
a slot. See [ADR-0006](../adr/0006-cache-semantics-for-push-devices.md).

### Later or not mapped

| Function | Reason |
| --- | --- |
| Scene recall | No query for the current scene and no documented echo, so a write cannot be confirmed. AES70 parameter datasets are the standard model but are heavy. Decide after a hardware test. |
| Soft keys, soft rotaries, MMC, MIDI DAW strips | Surface and DAW features, not mixer state. |
| RackUltra FX (SQ+) | Separate MIDI channels per unit and FX-model-dependent CC parameters. Candidate for a later phase. |
| `OcaDeviceManager` | Manufacturer `Allen & Heath`, model from setup (`SQ-5` … `SQ7+`), serial number = MAC, as for CODA. |

## Consequences for the Gateway and the OCA stack (input for the next step)

Design rule (user, 2026-12-02): the Gateway serves any kind of media-technology device,
not only amplifiers and mixers, and more vendor protocols will follow. The side facing
Native Devices must therefore stay as abstract as the seam between the OCA stack and the
Gateway. CODA over UDP and the SQ over TCP are two instances, not the template.

Candidate layering, to be settled in the design step:

| Layer | Knows | Examples |
| --- | --- | --- |
| Transport | Bytes, endpoint, connect, reconnect | UDP datagram, TCP stream, later TLS, HTTP, WebSocket, multicast, serial behind a network bridge |
| Codec | Bytes ↔ vendor messages, framing | CODA text lines, MIDI byte stream with running status, JSON, OSC |
| Interaction | Request/reply matching, pushed changes, pacing, keepalive | CODA: reply by command and channel; SQ: get answered by set, unsolicited sets |
| Adapter | Vendor addressing ↔ OCA objects, Device Profiles, identity, discovery | CODA Legacy, Allen & Heath SQ |
| Gateway core | Cache, confirmed writes, queue, polling, Proxy Devices | unchanged across protocols |

An endpoint is then more than a `SocketAddr` (a URL, a serial port behind a bridge), and
discovery is an optional capability of an Adapter, not a step every setup goes through.

- **Adapter interface:** today it assumes request/response per UDP transaction
  (`read_property`, `confirm_property_write`, `send_native(&str) -> String`). The SQ
  needs a persistent TCP session per Native Device, a stream of pushed changes, and
  binary Native commands (hex).
- **Value types:** `ChannelProperty::{Gain(u8), Mute(u8)}` and the matching
  `PropertyValue` cover CODA only. Needed: pan/balance and switch values, and object
  addresses that are not channel numbers.
- **Device Profile:** today `channels` plus a gain range. Needed: a full object tree
  with role paths, classes and ranges per profile.
- **Setup without Scan:** add a Native Device by IP address, Adapter and explicit
  Device Profile. Set the MIDI channel at setup and Linear Taper on the mixer.
  The Gateway gets the MAC from the neighbour table.
- **Firmware warning in the UX (user, 2026-12-02):** setup must make the SQ/SQ+ choice
  explicit and warn that a wrong choice moves other controls than intended and cannot
  be detected from the protocol. CLI, Control API and later the GUI show it.
- **Polling:** the SQ Adapter needs no poll set, but a full read after connecting and
  after reconnecting, paced.
- **OCA stack:** `OcaPanBalance` is not among the factory classes (`OcaBlock`,
  `OcaSwitch`, `OcaTemperatureSensor`, `OcaDynamics`, `OcaGain`, `OcaMute` at the pinned
  revision `77e60fa`). Needs the class plus backing support, and a check that
  `OcaSwitch` and nested blocks work with property backings.
- **Native Simulator:** an SQ simulator over TCP with NRPN state, get answers and
  optional push, as test double.

## Open questions (hardware or newer documents)

1. Do the SQ+ master addresses (`4F 50`…) and reassigned SQ addresses behave
   on hardware as shown in the V2.0.3 tables?
2. How many TCP clients does the SQ accept, and do all receive pushed changes?
3. Does the mixer echo level, pan and assign sets? Does it echo a scene recall sent
   over MIDI?
4. Does it send anything when idle, and how does it react to a half-open connection?
   (Keepalive strategy.)
5. Does a get on the wrong MIDI channel stay silent, which would allow channel detection?
6. How do split mono matrices behave for mute, level and balance on firmware 1.6 and
   2.x?
7. Which port and behaviour does network MIDI through a Dante/Waves option card use?
