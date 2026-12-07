# ADR-0001: One Proxy Device per Native Device

**Status:** accepted · 2026-12-01

## Context

A Gateway fronts many Native Devices. It could present them to Controllers as one OCA
device holding a sub-block per Native Device, or as one OCA device per Native Device.

## Decision

Each Native Device gets its own **Proxy Device**: its own OCP.1 TCP port, its own
`_oca._tcp` DNS-SD advertisement, and its own `OcaDeviceManager`. All of them share the
Gateway's IP address.

## Consequences

- Controllers list "LINUS14 #3", not "Gateway". Users see the devices they own, and
  Controllers that already know how to show an amplifier work without changes.
- Per-device semantics (locking, subscriptions, device state, reachability) stay per
  Native Device instead of being multiplexed inside one tree.
- The Gateway runs N device runtimes, and each needs a port that stays the same across
  reboots so statically configured Controllers keep working.
- Rejected: one aggregate device. Simpler, but it hides the Native Devices behind a vendor-
  neutral box, which defeats the purpose.
