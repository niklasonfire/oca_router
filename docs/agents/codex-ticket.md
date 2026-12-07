# codex-ticket profile

Project rules for the `codex-ticket` skill. The orchestrator reads this file at the start of every invocation; Codex never reads it directly, the orchestrator copies the parts it needs into the prompt.

## Defaults

- Base branch: `main`
- Worktree root: `.claude/worktrees` (worktree `codex-<N>`; git-ignored)
- Model / effort: `gpt-6.2-sol` / `high`
- Sandbox: `workspace-write` (probe `codex sandbox -c sandbox_mode='"workspace-write"' -- touch …` succeeded on this host)
- Report language: English (code, comments and commit messages English)
- Commit style: imperative English title ending in `(#N)`; no attribution lines, no model names

## Tracker

See `docs/agents/issue-tracker.md`. In this environment only `gh api` (REST) works:
- Read: `gh api repos/niklasonfire/oca_router/issues/<N>` and `.../issues/<N>/comments`
- Comment: `gh api repos/niklasonfire/oca_router/issues/<N>/comments -f body=@<file>` (or `-F body=@file`)
- Close: `gh api -X PATCH repos/niklasonfire/oca_router/issues/<N> -f state=closed -f state_reason=completed`
- Stack work belongs on `niklasonfire/oca_rust_opus` (ADR-0002), never implemented here.

## Orchestrator reading

- `CONTEXT.md` (glossary)
- `docs/adr/0001`–`0004`
- Spec issue #1 (v0.1 tracer bullet)

## Codex reading

- `CONTEXT.md`
- `docs/adr/*.md`
- Spec issue #1 and the ticket itself (pasted into the prompt by the orchestrator)
- `~/.claude/skills/tdd/SKILL.md` — read and follow

## Invariants

- One Proxy Device per Native Device: own TCP port, own `_oca._tcp` advert, own DeviceManager; ports stable per MAC (ADR-0001).
- Native Devices keyed by MAC, never IP.
- No AES70/OCP.1 framing or object-model internals in this repo; nothing vendor-specific in the stack (ADR-0002). Check: no OCP.1 PDU encoding code outside `oca_rust_opus`.
- Confirmed writes: OK only after read-back/vendor ack matches the rounded native value, else `DeviceError` (~200 ms) (ADR-0003).
- One UDP transaction in flight per Native Device; writes ahead of polls; mismatched replies dropped.
- Control API binds localhost by default; LAN only with bearer token (ADR-0004). CLI and API can do everything the GUI can.
- CLI: `--json` (default when stdout is no TTY), stable exit codes, no prompts.
- Gateway is never an OCA Controller.
- Only `ocagwd` writes config; writes atomic.
- Tests run at Seam A: real `ocagwd` + temp config dir + Simulators on loopback, driven via `ocagw` / Control API / OCP.1 only.

## Checks

Output into `$R/verify/`:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo build --workspace`
- Full test suite: `cargo test --locked --workspace`, plus `npm ci && npm test` in `tests/controller` (AES70.js, since #3)
- Cross-builds + emulator (orchestrator, host has the Ubuntu cross gcc packages since 2026-12-01; Codex sandbox has no cross linker): `cargo build --locked --release --target <t> -p gateway --bins` for `armv7-unknown-linux-gnueabihf` and `aarch64-unknown-linux-gnu`, `cargo build --locked -p coda-legacy --bin coda-legacy-sim`, then `python3 scripts/qemu-smoke.py <t>` for both. Required before merge while GitHub Actions is unavailable.
- Conformance (since #10): `scripts/fetch-aes70js-suite.sh` once, then `AES70JS_SUITE=<main checkout>/.reference/aes70js-testsuite scripts/run-conformance.sh` → must report `6 passed, 0 failed, 0 missing` for normal and fragmented.
- Known failures: none
- CI (`.github/workflows/ci.yml`, since #11): push `codex/issue-<N>`, wait for the Actions run on its head SHA via `gh api repos/niklasonfire/oca_router/actions/runs?head_sha=<sha>`; green CI is required before merge.

## Forbidden paths

- `target/`, `.claude/worktrees/`, any runtime config (`config.yaml` with bearer token), test temp config dirs.

## Lab

`none`. Hardware acceptance (real LINUS, Pi 2/Pi 4) stays manual with the user; such criteria are left open, not faked.

## Close

English resolution comment: Resolution, Built, Measurements (table of all runs, if any), Acceptance, Not reached (with evidence), Next, Environment state. Update spec #1 only if asked. Keep no evidence beyond the comment.

## Lessons

- Codex cannot write a linked worktree's index even with `WRITABLE=<main>/.git` (Codex protects `.git`); it commits via a temp index. Orchestrator runs `git reset -q` in the worktree before verifying (#2, #8).
- Codex cannot install rustup targets or tools outside the worktree: pre-install targets yourself, and add `$HOME/.cargo $HOME/.local` to `WRITABLE` when a ticket needs tools (#11).
- Review findings arrive on almost every ticket (#3–#6: high or medium each time); always run the independent review before merge, and run tests ≥3× (flaky port/timing races showed up only on repeat runs) (#7).
- Before each launch, check that the goal file exists and actually appears in the prompt (`grep` a phrase from the goal in `$R/prompt.md`). #12 once started with an empty goal, because the command that should have written the goal file had been blocked.
