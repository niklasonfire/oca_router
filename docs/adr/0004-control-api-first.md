# ADR-0004: One Control API; the CLI comes first and the GUI follows

**Status:** accepted · 2026-12-01

## Context

The Gateway runs for a long time (Proxy Devices, polling, mDNS). People need to manage
it, and so do coding agents. Options: a one-shot CLI that *is* the process and is
configured by editing files, or a daemon with a control API that clients call.

## Decision

A daemon (`ocagwd`) owns all state and exposes the **Control API**: HTTP/JSON,
described in OpenAPI, bound to localhost by default and exposed on the LAN only when
enabled. The CLI (`ocagw`) is a thin client of the Control API and is built first. A web
GUI comes later and uses the same API.

The CLI is built for agents. Every command has `--json` output, which is the default when
stdout is not a TTY. Exit codes are stable. There are no interactive prompts: input comes
from command-line arguments. The planned `ocagw device show` command will dump a
Proxy Device's tree and live values. `ocagw native send <mac> '<raw>'` sends a
Native command for debugging.

## Consequences

- Adding or removing a Native Device happens at runtime, without restarting other Proxy
  Devices or dropping their Controller sessions.
- Nothing the GUI can do is missing from the CLI, and nothing is missing from the API.
- Rejected: a one-shot CLI configured by files. Every change would mean a restart, and the
  GUI would need a second integration path.
