# OCA Router

OCA Router connects professional audio equipment to AES70 controllers. The
`ocagwd` daemon presents each configured amplifier or mixer as its own AES70
device over OCP.1, with DNS-SD discovery. Use `ocagw` to configure the gateway,
inspect devices, and read or change their controls.

## Compatibility matrix

| Manufacturer | Physical model | Adapter | Typical controls | Hardware acceptance report |
| --- | --- | --- | --- | --- |
| CODA Audio | LINUS14D | `coda-legacy` | Channel gain and mute | [✅ (firmware 3.70)](docs/acceptance/reports/2026-12-07-coda-legacy-linus14d-456a3c4.yaml) |
| CODA Audio | LINUS14, LINUS12C, LINUS10-C, LINUS5-C | `coda-legacy` | Channel gain and mute | ⚪ |
| CODA Audio | LINUS6.4 | `coda-linus64` | Gain, mute, routing, snapshots, and telemetry | [✅ (V4.8)](docs/acceptance/reports/2026-12-14-coda-linus64-linus64-41d8b8c-v4.8-explorer.yaml) · [Earlier V4.8 run](docs/acceptance/reports/2026-12-11-coda-linus64-linus64-41d8b8c-v4.8.yaml) · [❌ (V1.6, required reads failed)](docs/acceptance/reports/2026-12-11-coda-linus64-linus64-41d8b8c.yaml) |
| Allen & Heath | SQ-5, SQ-6, SQ-7 | `allenheath-sq` | Fader, mute, pan, balance, sends, and assignments | ⚪ |
| Allen & Heath | SQ5+, SQ6+, SQ7+ | `allenheath-sq` | Fader, mute, pan, balance, sends, and assignments | ⚪ |

**Legend** · ⚪ No report · 🟡 Incomplete · ✅ Passed · ❌ Failed

Acceptance applies to the physical model, firmware, and Gateway build recorded in the report.

### Run a hardware acceptance test

1. Connect the Gateway and an AES70 Controller to the real device on an isolated test network with audio sources silent.
2. Verify setup, reads and writes, device-side changes, and recovery after disconnect and Gateway restart. Restore the original values after testing. [Hardware acceptance runbook](docs/acceptance/adapter-hardware.md)
3. Record the tester, model, firmware, Gateway commit, and results with evidence. Submit the filled YAML to `docs/acceptance/reports/` in a pull request. [Report template](docs/acceptance/hardware-report-template.yaml)

## Run the gateway

On Linux, install Rust with rustup. Cargo fetches the pinned
[OCA Stack](https://github.com/niklasonfire/oca_rust_opus) revision over public
HTTPS.

```sh
cargo build --locked --workspace
./target/debug/ocagwd --config-dir "$HOME/.local/state/gateway"
```

Open another terminal and scan for devices on the local network.

```sh
./target/debug/ocagw scan
```

For endpoint-based devices, select the adapter and provide an address.
Run `ocagw ui` on the Gateway host to open the local device overview. In a
headless session it prints the address. Release binaries contain the WebUI.
For a source build, run `npm ci --prefix ui` and `npm run build --prefix ui`
with Node.js 24 before building the Rust workspace.

The [operator guide](docs/user-guide.md) walks through setup for each adapter,
Raspberry Pi installation, and access from an AES70 controller.

## Documentation

- [Command reference](docs/gateway-reference.md) covers the CLI, HTTP control API,
  simulators, local development, and cross-compilation.
- [Device protocol coverage](docs/linus64-command-matrix.md) lists LINUS6.4 commands
  and their test coverage.
- [Hardware acceptance](docs/acceptance/adapter-hardware.md) explains how to test
  an adapter against a physical device.

## CI and release status

[GitHub Actions](https://github.com/niklasonfire/oca_router/actions/workflows/ci.yml)
runs Rust and AES70.js checks and builds Raspberry Pi binaries for armhf and
arm64.

## Licensing

The Router's Rust code is under the [MIT License](LICENSE). The optional
JavaScript controller test is under [GPL-2.0-only](LICENSES/GPL-2.0-only.txt).
See [third-party notices](THIRD_PARTY_NOTICES.md) for the Stack and test
dependencies.
