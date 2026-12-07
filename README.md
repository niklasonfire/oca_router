# OCA Router

OCA Router connects professional audio equipment to AES70 controllers. The
`ocagwd` daemon presents each configured amplifier or mixer as its own AES70
device over OCP.1, with DNS-SD discovery. Use `ocagw` to configure the gateway,
inspect devices, and read or change their controls.

| Equipment | Adapter | Typical controls |
| --- | --- | --- |
| CODA Legacy LINUS amplifiers | `coda-legacy` | Channel gain and mute |
| CODA LINUS6.4 | `coda-linus64` | Gain, mute, routing, snapshots, and telemetry |
| Allen & Heath SQ and SQ+ | `allenheath-sq` | Fader, mute, pan, balance, sends, and assignments |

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
