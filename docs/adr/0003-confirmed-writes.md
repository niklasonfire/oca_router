# ADR-0003: Writes are confirmed by read-back before answering

**Status:** accepted · 2026-12-01

## Context

CODA's Legacy protocol does not acknowledge SET commands, and it pushes nothing: state is
only visible by polling. A Controller that sends `SetGain(-6 dB)` expects a status.

Options: answer OK at once and confirm later by polling; answer OK and never check; or send
the SET, read the value back, and only then answer.

## Decision

The Gateway sends the SET, immediately reads the value back, and answers `OK` only if the
read-back matches. On a timeout (~200 ms) or a mismatch it answers `DeviceError`.
The deadline covers the SET and GET together. Address rediscovery follows a timeout
after the write response, without retrying the SET.

Separately, every connected Native Device is polled (~1 s) for all mapped properties, and
any difference from the Gateway's last known value is emitted as `PropertyChanged`.

## Rounding

The Adapter rounds Gain to the nearest native tenth of a dB. Decimal halfway
values round away from zero, so 1.05 becomes 11 tenths and −6.05 becomes
−61 tenths. The Gateway uses the shortest decimal that round-trips the
Controller's f32 before applying the same rounding as the Control API.

## Consequences

- Each write takes a round trip longer, but the status a Controller sees is true.
- The OCA stack must be able to answer a command *later* rather than inside the dispatch
  call. Otherwise one slow Native Device stalls every session on that Proxy Device.
- Protocols that do acknowledge writes (e.g. CODA 6.4) can use the ack instead of a
  read-back. Confirming is the rule; how to confirm is up to the Adapter.
