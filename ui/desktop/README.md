# OCA Router FOH desktop

The Linux desktop app embeds the shared Vite frontend in a Tauri window. It
connects to a running Gateway through its Control API.

Install the amd64 Debian package from the **FOH desktop** workflow artifact
using `sudo apt install ./<downloaded-package>.deb`, then open **OCA Router**
from the application menu or run `oca-router-foh`.

Enable Control API LAN access on the Gateway with `control_api_expose_lan:
true` in its configuration or `ocagwd --expose-lan`. On the FOH laptop,
enter the Gateway hostname or IP address and its token. Append `:PORT` when
the Gateway uses a port other than 8080. The token is in the Gateway's
`control-api-token` file. Use LAN access on a trusted network because the
Control API sends the token over cleartext HTTP.

Press **F5** to reload the window. The Gateway connection is kept in memory
until you choose **Change Gateway** or close the window.

## Manage the Gateway daemon

On a Pi with the [management service enabled](../../packaging/README.md#opt-in-remote-daemon-management),
select **Manage the Gateway daemon** before connecting. Enter the management
address (default port 8081) and the Gateway token, even when the Gateway
daemon is stopped.

Use **Startup options** to edit the next start or restart. The app shows
whether the daemon is running and whether its Control API is accessible from
FOH. The device overview opens in the same window when the Control API is
ready. Confirm a stop or restart to interrupt the running Gateway.

## Discover and remember Gateway servers

When [advertising is enabled](../../packaging/README.md#advertise-a-management-server),
FOH lists the server by name and management address. Select the address, then
enter the Gateway token and connect. After authentication, FOH remembers the
server name, identity, and address. The token stays in the active window
session. If the server is later discovered at a different address, FOH
offers that address for a new authenticated connection.

A missing advertisement leaves the remembered address available for manual
connection. FOH can confirm that a Gateway daemon is stopped only after
authenticating to the server's management service. Enter an address manually
when multicast discovery is unavailable or the server is on a different
network.

## Build on Linux

Install the [Tauri Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux),
Rust 1.93 or later, Node.js 24, and Python 3. From the repository root, run:

```sh
npm ci --prefix ui
npm ci --prefix ui/desktop
npm --prefix ui/desktop run tauri -- build -- --locked
```

The installer is under `ui/desktop/src-tauri/target/release/bundle/deb/`
unless you override Cargo's target directory.

## Bundled software

- [Preact](https://github.com/preactjs/preact) is distributed under the MIT license.
- [Tauri](https://github.com/tauri-apps/tauri/tree/tauri-v2.13.0) and its
  [GStreamer asset plugin](https://github.com/tauri-apps/tauri-gstreamer-plugin/tree/gst-plugin-tauri-v0.0.2)
  are available under MIT or Apache 2.0. The package includes their MIT notice.
- Rust dependencies and the standard library carry the notices staged under
  `/usr/share/doc/oca-router/third-party/` in the Debian package.
