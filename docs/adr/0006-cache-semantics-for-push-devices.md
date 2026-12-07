# ADR-0006: Cache semantics for push devices

**Status:** accepted · 2026-12-04

## Context

An SQ Proxy Device has about 4,000 mapped properties with sends. A Controller can
read the whole tree in one burst. Each unsampled value needs a native TCP round
trip, while the mixer pushes subsequent changes made at the surface. Keeping
session samples limits both wire traffic and the time a Controller waits for
a full-tree read.

## Decision

Use the Adapter's push capability (ADR-0005) to select session-based freshness. When
a Controller reads a property, use its cached value if a read, push, or confirmed
write supplied that value during the current connection. The Control API uses the
same cache.

A disconnect invalidates the session's known values. Offline reads return the last
known value, if one exists. This also applies from opening the push session until
its first `Connected` event. On connect or reconnect, a paced resync repopulates the
cache. Until a property is sampled in the new connection, a Get needs a native read.
Confirm writes by set and read-back per ADR-0003, then update the cache with the
confirmed value. Polling Adapters retain their 100 ms freshness window.

Each Proxy Device reserves the larger of twice its mapped property count and
the configured pending command floor, capped at the stack maximum of 65,535.
This gives a default SQ Proxy Device room for a cold Get across the entire tree
from one Controller.

## Consequences

- A Controller can read the initialized tree without using pending command slots or
  sending more native requests.
- During the initial read or a resync, Gets for unsampled properties queue for the
  Native Device. With default sizing, a single full-tree Get burst fits even before
  the first resync completes. Simultaneous traffic across sessions can still fill
  the shared slots and receive `Busy`.
- A missed push leaves the cached value stale until a later push or resync samples
  the property. `native send` passthrough writes bypass the cache, so a silent write
  has the same limit.
- Confirmed writes during the initial read or a resync share the Native Device's
  single transaction queue with paced reads. Their latency includes queue wait
  and can grow under load. The ADR-0003 deadline bounds each native confirmation
  exchange from dispatch.
