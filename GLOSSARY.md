# OCA Router glossary

A network appliance that makes pro-audio devices with proprietary control APIs appear on
the network as AES70 (OCA) devices. OCA controllers discover and control them as if they
spoke OCA natively.

Development platform: CODA Audio LINUS amplifiers. Long-term scope: every device with a
public control API.

## Vocabulary

| Term | Meaning |
| --- | --- |
| **OCA Router** | The project that provides the Gateway. |
| **Gateway** | The running system that presents Native Devices as Proxy Devices. |
| **Native Device** | A real device on the network that speaks a vendor protocol, not OCA. E.g. a LINUS14 amplifier. |
| **Proxy Device** | The OCA device the Gateway presents on behalf of exactly one Native Device. Controllers discover and control it as if it were the Native Device. |
| **Adapter** | Translation between OCA and one vendor protocol, e.g. *Coda Legacy* (LINUS14/12C/10-C/5-C) or *Coda 6.4* (LINUS6.4). One Adapter serves many Native Devices. |
| **Physical model** | The manufacturer's model designation for the actual Native Device under test. |
| **Device Profile** | The mapping within an Adapter that defines which controls a Proxy Device presents and how they correspond to the Native Device. A Device Profile can serve multiple physical models. |
| **Scan** | Asking the network which Native Devices exist (e.g. CODA's `*GETDEVINFO` broadcast). Finds candidates; it does not set anything up. Optional per Adapter: a protocol without discovery is set up by endpoint instead. |
| **Native Device identity** | A Native Device is identified by its MAC address, never its IP. An IP change is a rediscovery, not a new device. |
| **Offline** | A set-up Native Device that does not answer. Its Proxy Device stays advertised: reads return the last known value, writes fail. |
| **Confirmed write** | A write the Gateway reports as OK only after the Native Device has shown the new value (read-back or vendor ack). See ADR-0003. |
| **Endpoint** | Where the Gateway reaches a Native Device: host and port, URL, or a bridged serial port. Can change; the MAC stays. |
| **Transport** | Moves bytes to and from an Endpoint (UDP, TCP, HTTP, …). Shared between Adapters. See ADR-0005. |
| **Codec** | Turns bytes into vendor messages and back (CODA text lines, MIDI). Shared between Adapters. See ADR-0005. |
| **Interaction** | The exchange of vendor messages with a Native Device, including matching replies, handling pushed changes, and maintaining liveness. See ADR-0005. |
| **Native command** | A raw vendor-protocol message sent straight to a Native Device, bypassing OCA, the cache and confirmation. For debugging and building Adapters only. |
| **Claim** | A Gateway setting up a Native Device, which makes that Gateway its controller. A Native Device should be claimed by at most one Gateway. A second claim is refused unless forced. |
| **Native Simulator** | A fake Native Device that speaks an Adapter's vendor protocol and keeps state. Every Adapter ships one so Proxy Devices can be tested without hardware. |
| **Control API** | The Gateway's HTTP/JSON management interface (scan, add, remove, inspect), served by the `ocagwd` daemon. The `ocagw` CLI and the GUI are clients of it. |
| **Controller** | Any OCA client that discovers and controls Proxy Devices (e.g. AES70 Explorer). The Gateway is never one. |
| **OCA stack** | `oca_rust_opus`: the AES70 device implementation the Gateway is built on. A separate project, developed in parallel. |
| **Hardware Acceptance Report** | The YAML record of a test run on a physical model with a specific Device Profile, firmware version, and Gateway build. It records observations and the outcome, including incomplete runs. |

## Relationships

- One **Gateway** hosts many **Proxy Devices**.
- One **Proxy Device** ↔ exactly one **Native Device**.
- One **Adapter** serves every **Native Device** speaking its vendor protocol.
- A **Native Device** is controlled by the Gateway *or* by its vendor's own software, not both
  (CODA states this for LINUS Control).
