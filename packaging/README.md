# Router binary packages

CI uploads one archive per Linux ARM target. Each archive contains
`ocagw`, `ocagwd`, and `ocagw-manager` at its root, the project `LICENSE` and a
`THIRD_PARTY_NOTICES.md` index to the included third-party license files.
Keep the notices together with the executables when redistributing them.
The production WebUI ships in `ocagwd` and runs without Node.js on the rack host.
Building it from source requires Node.js 24.

To prepare a package locally, use the same Rust toolchain as the binaries
and run the release staging script against a fresh destination directory.
For example:

```sh
npm ci --prefix ui
npm run build --prefix ui
export RUSTUP_TOOLCHAIN=1.93.0
target=aarch64-unknown-linux-gnu
cargo build --locked --release --target "$target" -p gateway --bins
python3 scripts/package-gateway.py "$target" \
  "target/$target/release" "target/$target/package"
```

The staging script also supports `armv7-unknown-linux-gnueabihf` and
`x86_64-unknown-linux-gnu`. Its third-party files come from the locked
Cargo runtime dependencies, the Rust standard library, and the Stack
repository at the resolved revision. System glibc and GCC libraries
are supplied by the target operating system. The package includes
their license terms for reference.

## Opt-in remote daemon management

On the Pi, use the systemd installer from this checkout with the matching
Gateway binaries. To install on a fresh Pi without starting the Gateway, run
`sudo ./packaging/install.sh --no-start <bin-directory>`. The management
service stays disabled after installation. With Polkit installed, enable it
locally using `sudo systemctl enable --now ocagw-manager.service`. You can
retrieve the Gateway token locally with
`sudo -u ocagwd ocagw token show --config-dir /var/lib/gateway`, including
before the first daemon start.

The management service listens on TCP 8081 and stays available while
`ocagwd.service` is stopped. Set `OCAGW_MANAGER_ADDRESS` in a systemd
drop-in if the listener needs a different bind address or port. The package
limits the service account's systemd permission to starting, stopping, and
restarting `ocagwd.service`. The service and the managed Gateway share the
token in `/var/lib/gateway` even when the daemon uses a different startup
configuration directory. A custom directory must be writable by the
`ocagwd` account under the installed unit's filesystem policy.

Remote daemon management and Control API LAN exposure are independent.
Enable Control API LAN access in the Gateway startup options if FOH
should also manage devices after startup. Both services use cleartext
HTTP on the LAN, so enable them only on a trusted network.

To inspect or control the remote daemon from the FOH CLI, select the
management service with `--management-address HOST[:PORT]` on a
`daemon` operation. For example, with `OCAGW_TOKEN` set in the
operator's environment:

```sh
ocagw --json daemon --management-address 192.168.1.20 status
ocagw --json daemon --management-address 192.168.1.20 start --expose-lan
ocagw --json daemon --management-address 192.168.1.20 restart --port 8080
ocagw --json daemon --management-address 192.168.1.20 stop
```

### Advertise a management server

On a trusted local network, opt in to FOH discovery with a systemd drop-in
created using `sudo systemctl edit ocagw-manager.service`:

```ini
[Service]
Environment=OCAGW_MANAGER_ADVERTISE=true
Environment="OCAGW_MANAGER_NAME=Monitor rack"
```

Restart `ocagw-manager.service` to apply the drop-in. The name is optional
and defaults to the Pi's hostname. For a foreground service, use
`ocagw-manager --listen 0.0.0.0:8081 --advertise`.

Discovery uses `_ocagw._tcp.local.` and advertises the manager address, name,
and server identity while the management service is running. It works with
the Gateway daemon stopped. The manager stores its identity in
`/var/lib/gateway/gateway-id`, which stays the same when the Pi gets a new
address. The manager's bearer token is never advertised.
