# ADR-0005: The side facing Native Devices is layered and protocol-agnostic

**Status:** accepted · 2026-12-02

## Context

The Gateway is meant for any media-technology device with a public control API, not
only amplifiers and mixers. Its only Adapter, CODA Legacy, shaped the code: one UDP
request per reply, text commands, a broadcast Scan that reports model and MAC, and a
Device Profile that is "four channels with Gain and Mute". The second device class,
Allen & Heath SQ (`docs/research/allenheath-sq.md`), breaks each of these: a persistent
TCP stream of binary MIDI, changes pushed by the device, no discovery, no identity, a
tree of several hundred objects, and parameter addresses that depend on a firmware
generation the device does not report. More protocols will follow (HTTP/JSON,
WebSocket, OSC, line protocols with subscriptions, serial behind network bridges).

Options:

1. Generalise from CODA: keep one monolithic Adapter per vendor and widen the trait
   whenever a new vendor needs something.
2. Layer the Native side so that each concern is solved once and Adapters combine
   existing pieces.
3. A generic plugin runtime (scripts or Companion-style modules) that loads vendor
   behaviour at runtime.

## Decision

Option 2. The Native side is as abstract as the seam between the OCA stack and the
Gateway (ADR-0002). It has these layers, each knowing nothing about the ones above it:

| Layer | Owns | Does not know |
| --- | --- | --- |
| **Transport** | Moving bytes to an endpoint: connect, reconnect, datagrams or streams | Message boundaries, vendor semantics |
| **Codec** | Framing and encoding: bytes ↔ vendor messages | Which message answers which request |
| **Interaction** | Matching replies to requests, pushed changes, pacing, keepalive, liveness | OCA, Device Profiles |
| **Adapter** | Vendor addressing ↔ OCA objects, Device Profiles, identity, discovery, how a write is confirmed | OCP.1, the Gateway's cache and queues |
| **Gateway core** | Proxy Devices, cache, confirmed writes, transaction queue, polling, Control API | Any vendor protocol |

The Gateway core talks to Adapters only in protocol-neutral terms: Native Device
endpoints, object addresses from the Device Profile, typed values, pushed change events,
and declared capabilities (discovery, push, poll, confirmation by read-back or by ack).

Specifically:

- An **endpoint** is whatever the Transport needs (host and port, URL, bridged serial
  port), not a `SocketAddr`. **Identity stays the MAC** ([glossary](../../GLOSSARY.md)): reported by the
  protocol where possible, otherwise taken from the host's neighbour table.
- **Discovery is an optional Adapter capability.** Every Adapter supports setting up a
  Native Device by endpoint and Device Profile; a Scan is offered only where the
  protocol has one.
- A **Device Profile is data**: the object tree (role paths, OCA classes, ranges) plus
  the Adapter's address for each object. It is chosen from what the Native Device
  reports, or by the user at setup when the device reports nothing. When the choice
  cannot be verified on the wire (SQ vs SQ+ firmware), the setup says so to the user.
- **Change detection** is either pushed by the Interaction layer or polled by the
  Gateway core; both feed the same cache and `PropertyChanged` path.
- A **Native command** is a vendor message as the Codec renders it: text for text
  protocols, hex for binary ones.
- Transports and Codecs are shared between Adapters. A vendor that differs only in
  addressing reuses everything below the Adapter.

## Considered options

- **Generalise from CODA (1)** was rejected: each new vendor would widen one trait in a
  different direction, and every Adapter would carry its own copy of reconnect, framing
  and pacing.
- **Plugin runtime (3)** was rejected for now: it adds a scripting or IPC boundary, a
  security surface and a second test story before two Adapters exist. Companion modules
  stay a protocol reference, not a backend (`docs/research/bitfocus-companion.md`).

## Consequences

- CODA Legacy is moved onto the layers first, with no behaviour change, so the existing
  tests prove the seams before the SQ Adapter uses them.
- `ChannelProperty`, `PropertyValue` and `DeviceProfile` are replaced by profile-driven
  object addresses and typed values; the Control API's role paths stay as they are.
- Native Simulators follow the same layering and reuse the Transport and Codec of
  their Adapter.
- The OCA stack is unaffected by this decision; it only gains classes the Device
  Profiles need (e.g. `OcaPanBalance`), per ADR-0002.
