# ADR-0002: The OCA stack is a dependency developed in parallel

**Status:** accepted · 2026-12-01

## Context

The Gateway needs an AES70 device implementation. `oca_rust_opus` is one, but it stores
property values inside its objects and has no way to forward a write to external hardware,
or to inject a change that happened outside. It also lacks classes the Gateway needs
(`OcaGain`, `OcaMute`, `OcaDelay`, …).

Options: depend on it and extend it upstream; fork it; or wrap it from outside through
`CommandObserver` (which fires *after* the value is stored, so it is a hack).

## Decision

`oca_rust_opus` stays a separate project and a plain dependency of the Gateway. Whatever
the Gateway needs from it is built there, driven by the Gateway's needs, and kept
generic. A real hardware device needs hardware-backed properties as much as the Gateway does.

Responsibility rule: **everything the AES70 standard covers goes into the OCA stack;
anything that only applies to the Gateway goes into the Gateway.** The stack knows
nothing about Gateways, Adapters or vendor protocols. The Gateway never touches OCP.1
framing or the object model's internals.

What the stack must offer so standard objects can be backed by something other than
in-memory values counts as stack work, even though the standard doesn't describe it. That
covers a backing seam for property reads and writes, deferred command completion, and
injecting changes that happened outside. Any real hardware device needs these too.

## Consequences

- The two repos move in lockstep for a while. Gateway work regularly opens issues and
  changes in the stack.
- Anything vendor-specific that leaks into the stack is a defect.
