# Run the Gateway on a Raspberry Pi

## Install and start the service

Use a Pi running a systemd-based Linux OS. Put the Pi and the CODA Audio
LINUS Native Devices on the same wired LAN. Use either LINUS Control or
third-party control for each amplifier. The Gateway counts as third-party
control, so close LINUS Control before operating that amplifier through the
Gateway. [CODA third-party control manual](https://www.codaaudio.com/docs/manuals/linus-control/third_party_control.html)

Check the OS architecture on the Pi with `dpkg --print-architecture` on
Raspberry Pi OS. Choose the matching pair of `ocagwd` and `ocagw` binaries.

| Raspberry Pi OS architecture | CI artifact | Example hardware |
| --- | --- | --- |
| `armhf` (32-bit) | `gateway-armv7-unknown-linux-gnueabihf` | Pi 2 Model B |
| `arm64` (64-bit) | `gateway-aarch64-unknown-linux-gnu` | Pi 4 |

Extract the artifact, or use the binaries from a [local cross-build](gateway-reference.md#build-for-raspberry-pi)
in `target/<target>/release/`. The binaries need a compatible GNU libc on the
Pi. Transfer the binary pair and this repository's `packaging/` directory to
the Pi, keeping `systemd/ocagwd.service` alongside `install.sh` under `packaging/`.
Run the following on the Pi, replacing `./gateway-arm-binaries` with the
directory containing the two binaries.

```sh
sh packaging/install.sh --dry-run ./gateway-arm-binaries
sudo sh packaging/install.sh ./gateway-arm-binaries
systemctl is-enabled ocagwd.service
systemctl status ocagwd.service
ocagw scan
```

The installer works with local files. It copies the binaries to `/usr/local/bin`,
creates the `ocagwd` system user if needed, and enables and starts the service.
systemd creates `/var/lib/gateway` for that user.

To upgrade, rerun the installer with the new binary pair and its matching
`packaging/` directory. The installer restarts the service to load the new
daemon. During shutdown, `ocagwd` withdraws the Proxy Device advertisements
and disconnects active Controller sessions. The new daemon restores the saved
Proxy Devices and advertises them again.

## Start a stopped Gateway

Run `ocagw daemon start` on the Gateway host. The command waits for the
Control API before reporting success. On an installed Pi, this starts
`ocagwd.service` through systemd and requires permission to start that
service. If your account needs elevation, use `sudo ocagw daemon start`.

On a host with a browser, `ocagw ui` opens the overview when the Gateway
is running. When the Gateway is stopped, it opens a loopback startup page.
Select **Start Gateway** and let the page wait for the Control API. The
overview then opens in the same tab. On a headless host the CLI prints the
URL. Keep the launcher running while you use the **Gateway lifecycle**
page. The running Gateway survives closing the browser or signing out of
the terminal or SSH session.

For development, build both binaries with `cargo build -p gateway --bins`
and run `target/debug/ocagw daemon start` or `target/debug/ocagw ui`.
The CLI launches the adjacent `ocagwd` executable using
`${XDG_STATE_HOME:-$HOME/.local/state}/gateway` on Linux. Use
`--config-dir DIR` after `daemon start` or `ui` to choose another
development configuration directory. The daemon writes startup diagnostics
to `ocagwd.log` in that directory.

## Choose startup options

Run `ocagw daemon settings` to see the defaults for the next start. The
startup page shows the configuration directory, Control API address and
port, LAN exposure, Scan targets, and diagnostics under **Startup options**.

```sh
ocagw daemon start --port 0 --scan-target 192.168.10.255:3000
ocagw daemon settings --port 8081 --loopback-only --save-defaults
```

Port `0` lets the Gateway select a free port. The command reports the
actual address when ready, and the startup page opens that address. Options
passed to `daemon start` apply once unless you pass `--save-defaults` or
select **Save as defaults for subsequent starts** on the startup page.
The installed service uses saved defaults on future boots. Editing installed
defaults or starting with overrides requires write access to the service's
state and runtime directories. Prefer a configuration directory inside
`/var/lib/gateway` on a packaged Pi so the service can write through its
systemd sandbox.

Use `--expose-lan` or `--loopback-only` for the Control API binding,
`--scan-target` for each CODA Legacy destination or `--clear-scan-targets`
to clear configured targets. `--log-native-queue` and `--log-proxy-startup`
enable diagnostic logging and accept an explicit `false` to disable a saved
setting. `--linus64-scan-subnet` requires a daemon build that supplies that
option.

## Stop or restart the Gateway

```sh
ocagw daemon status
ocagw daemon stop
ocagw daemon restart
ocagw daemon restart --port 8081 --log-native-queue
```

These commands run without prompts. Restart uses the last effective
settings, including one-time overrides. Supply options with the restart
command to apply changes. The CLI reports a successful restart once the
Control API is ready and shows its actual address.

From the overview opened by `ocagw ui`, choose **Gateway lifecycle**.
**Stop Gateway** and **Restart Gateway** ask you to confirm the displayed
Gateway address. Stopping or restarting interrupts active Controller
connections. To change options on restart, edit **Startup options** and
select **Apply options and restart**. The lifecycle page stays available
while the Gateway is stopped. On a headless host with an already-running
Gateway, use `ocagw ui --serve` to keep the lifecycle page available.

On a packaged Pi, the commands operate on `ocagwd.service`. In development
they can also control a directly launched `ocagwd` from the same build.
If it uses a nondefault directory, pass `--target-config-dir DIR` to the
daemon command, or `--config-dir DIR` to `ocagw ui`. An older daemon that
cannot confirm its identity must be stopped using its original terminal or
process manager.

## Scan and manage Proxy Devices

Run `ocagw` from a shell on the Pi. The default Control API listens on
`127.0.0.1:8080`, so you can also use `ocagw` over an SSH session on the Pi.

```sh
ocagw scan
ocagw scan --json
```

A Scan finds candidate Native Devices. Use the MAC from a `controllable`
result to set up a Proxy Device. That status means a Device Profile exists
for the model. `not_controllable` means a known unsupported model, while
`no_device_profile` means the Gateway lacks a profile for the reported model.
An empty Scan is valid and produces `[]` in JSON mode.

```sh
mac=02:36:84:51:12:34  # Replace with the MAC from your Scan.
ocagw device add "$mac" --name "Stage Left Amp"
ocagw device list
ocagw device show "$mac" --json
```

If you know the Native Device's Endpoint, you can set it up without a Scan.

```sh
ocagw device add --adapter coda-legacy --endpoint 192.168.1.20 --name "Stage Left Amp"
```

Use an address or hostname, with a port if needed (`amp.example:3000`).
Bracket IPv6 addresses before adding a port. CODA Legacy defaults to UDP
port 3000 and reports its MAC and model. The Gateway selects the Device
Profile from that model. An explicit `--profile LINUS14`, for example, is
accepted only if it matches the reported model's Device Profile.

A malformed Endpoint returns HTTP 422 and the CLI exits with code `2`.
If a valid Endpoint does not resolve or the Native Device does not answer,
the Control API returns HTTP 502 and the CLI exits with code `1`.

For an Adapter without protocol identity, supply `--profile <id>`. If you omit
it, the error lists the available Device Profile ids. The Gateway contacts the
Native Device on the local network and uses the Linux IPv4 neighbour table to
find its MAC. A missing MAC makes the command exit with code `1`.

An unverifiable Device Profile also requires `--profile` explicitly. The
Adapter's warning explains what using the wrong profile would do. Both
`device add` and `device show` print it as a `Warning:` line in a terminal.
The CLI JSON and Control API include `device_profile` and `profile_warning`.
The Gateway keeps the chosen Device Profile, name and port across restarts.

Omit `--name` to use the model and last four hexadecimal digits of the MAC as
the name. `device list` shows the MAC, Proxy Device name, OCP.1 TCP port,
Device Profile id and Native Device reachability, in that order. For an
unverifiable profile, the row ends with `Warning:` and the Adapter's warning.
`device show` lists the Proxy Device's tree with roles, classes, object
numbers and live values. Use the MAC or exact case-sensitive Proxy Device
name for `show`, `get`, `set` and `remove`. If names are ambiguous, use the MAC.

```sh
ocagw get "$mac" "Channel 1/Gain"
ocagw get "Stage Left Amp" "Channel 1/Mute"
ocagw set "Stage Left Amp" "Channel 1/Gain" -6.0
ocagw set "$mac" "Channel 1/Mute" true
ocagw set "$mac" "Channel 1/Mute" false
```

Each CODA Legacy Proxy Device has `Channel 1` through `Channel 4` blocks with Gain and Mute.
Gain is in dB (−99.0 to +15.0) and rounds to the nearest 0.1 dB. `true` mutes
the channel and `false` unmutes it. A successful `set` returns the confirmed
value after the Gateway reads it back from the Native Device.

While waiting for its Adapter, a Set can be delayed by at most one Endpoint
identification. The Gateway lets the current Native exchange finish first.
CODA Legacy bounds each of these reply waits by the configured timeout
(200 ms by default, up to 5000 ms).

For protocol troubleshooting, send a Native command to a set-up or freshly
scanned MAC. Quote the command to prevent shell wildcard expansion.

```sh
ocagw native send "$mac" '*GET_GAIN=0'
```

The reply is raw CODA Legacy text. Native commands bypass the cache and
confirmation. Commands without a reply, including documented `SET` commands,
can report a timeout after the Gateway has sent them. Use `ocagw set` for
normal Gain and Mute control.

To remove a setup and withdraw its advertisement, run `ocagw device remove "$mac"`.
Other Proxy Devices stay up.

Every command accepts `--json` and uses JSON when stdout is redirected or
piped. Commands run without prompts. Exit codes are `0` for success, `1` for
Gateway failure and `2` for user error. See the [README exit-code table](gateway-reference.md#exit-codes)
for examples.

## Operate a CODA LINUS6.4

Set up the amplifier by Endpoint using `coda-linus64`. The Adapter sends a
unicast `get_device_info` request over UDP. It selects the `LINUS6.4` Device
Profile from the reported model and uses the reported `hw_addr` as the MAC
and OCA serial number. The Gateway keeps the contacted address and port for
reads and writes. Use the amplifier's configured address or hostname.
Use the explicit static IPv4 operation below to move a reachable amplifier
and preserve its Proxy Device.

```sh
ocagw device add --adapter coda-linus64 --endpoint 192.168.1.46 --name "Front Fill"
ocagw device show "Front Fill" --json
ocagw get "Front Fill" "Channel 2/Gain"
ocagw set "Front Fill" "Channel 2/Gain" -6.05
ocagw set "Front Fill" "Channel 2/Mute" true
ocagw set "Front Fill" Standby Standby
ocagw set "Front Fill" "Fallback Enable" Enabled
```

UDP port 6791 is the default. Specify `--endpoint 192.168.1.46:6791` to
set the port explicitly. The Adapter uses Endpoint setup and does not
participate in Scan. CODA documents third-party control commands from
firmware 1.5. The Gateway counts as third-party control, so close LINUS
Control before operating the amplifier through the Gateway.
[CODA LINUS6.4 third-party protocol manual](https://linus-control-docs.pages.dev/third_party_linus64)

Each output block exposes Gain, Mute, Delay, Adjust Gain, Impedance Points,
Sine Impedance Measurement and telemetry. Standby, fallback, pilot detection,
bridge state, snapshots, identity and device telemetry have dedicated roles.
The CLI, Control API and OCP.1 share confirmed values and a per-device
transaction queue. Subscribe to OCA `PropertyChanged` for updates from
confirmed writes and polls. The default 200 ms deadline covers identity
verification and acknowledgement for ordinary writes. The measured V4.8 gain
range is −99.0 to +15.0 dB in 0.1 dB steps. Channel Delay accepts 0 to
0.250 seconds (250 ms). Enable sine impedance measurement
only when the installation is ready for intentional output excitation.
[LINUS6.4 command matrix and argument schemas](linus64-command-matrix.md)

Pilot Detector controls have provisional hardware coverage. The
[Pilot Detector hardware notes](linus64-command-matrix.md#pilot-detector-hardware-verification)
describe the open source-mapping questions.

```sh
ocagw set "Front Fill" "Channel 2/Delay" 0.125
ocagw set "Front Fill" "Channel 2/Adjust Gain" '{"delta_db":-1.5}'
ocagw set "Front Fill" "Mute All Channels" '{"enabled":true}'
ocagw set "Front Fill" Identify '{"enabled":true,"duration_seconds":3}'
ocagw get "Front Fill" "All Channel Mute State"
```

Each action Set is deliberate. Submitting the same gain adjustment twice
applies it twice. Action Get shows the last confirmed request since startup.
Gain, mute and other state are read from their own roles.

Each wire operation verifies the configured MAC and model, including after a
Gateway restart. When setup supplies hardware or software version text,
the Gateway shows it in `device show` and OCA Device Revision ID and keeps
that setup value across daemon restarts. The live `Identity` block reports
serial number, hardware and software versions, device description and IPv4
settings when the amplifier supplies them. If a different amplifier answers
at that Endpoint, the Proxy Device reports it as unreachable. It can recover on the next verified
exchange when the original amplifier returns. Identity and control are
separate UDP datagrams, so keep the Endpoint assigned to the same amplifier
while a command is in flight.

Use the MAC from `device list` for Native commands. The CLI's JSON output
wraps the amplifier's raw JSON reply in the `reply` string. Native commands
bypass cache updates and write confirmation, and still require a matching
MAC and model.

```sh
mac=02:36:84:51:6C:A0  # Replace with the amplifier's MAC.
ocagw native send "$mac" '{"command":"get_channel_mute","channel":2}'
```

Pass the target IPv4 address and netmask together. The same operation is
available through OCA's `Apply Static IPv4` action, the CLI role of the
same name, and `POST /proxies/{mac}/static-ipv4`. All accept the JSON fields
`address` and `netmask`. The Gateway checks the destination first. If the expected MAC
and model are already there with the requested address and mask, it saves the
Endpoint without sending another SET. A destination that identifies as a
different device produces a conflict.

When a SET is required, the Gateway verifies the device at the source and
sends the SET once. After an ACK or an uncertain send it probes the destination
for up to two seconds using only identity reads. An explicit amplifier
rejection ends the attempt. During the move and save, conflicting setup,
removal and address changes are refused or ordered after the active operation.
The UDP command port and OCP.1 Proxy Device port stay the same.

If the live move is verified but the save fails, the running Gateway uses the
verified Endpoint for diagnostics and control. Restore access to the
configuration file and retry the same address and mask to save the move.
The same retry can recover a verified move after a daemon restart.

```sh
ocagw device set-ip-static "Front Fill" 192.168.1.40 255.255.255.0
```

Read `Snapshots/Catalogue` and join the selected folder and file with a
slash, retaining trailing spaces. Pass that path to `Snapshots/Recall`.
The Gateway checks `Snapshots/Last Loaded Path` and refreshes the affected
controls. `Snapshots/Running State Conforms` reports whether the running
settings still match the loaded snapshot. The Gateway refreshes the reading
after confirmed edits and publishes changes to OCA subscribers.

```sh
ocagw get "Front Fill" "Snapshots/Catalogue"
ocagw set "Front Fill" "Snapshots/Recall" '{"path":"17/17 Delay Rack          "}'
ocagw get "Front Fill" "Snapshots/Running State Conforms"
ocagw get "Front Fill" "Telemetry/Temperature"
```

All telemetry in one refresh comes from the same native sample. An amplifier
can omit fields as input availability changes. These fields return an
unavailable reading rather than a numeric or Boolean default. In
`device show --json`, these objects have a null value and an error. The CLI
prints the full tree and returns exit code 1 when any live value is unavailable.

The Native Simulator uses IPv4 loopback, two synthetic snapshots and
operator-supplied optional telemetry. It models fallback transitions,
standby, persisted endpoint changes and impedance settings. It generates
no audio, measurements, physical bridge changes or sine excitation.
[Simulator setup and controls](gateway-reference.md#run-a-linus64-native-simulator)

### Manual LINUS6.4 hardware acceptance

Physical validation is outstanding on LINUS6.4 firmware 4.20. The hardware
owner runs it with a real amplifier and Raspberry Pi. With LINUS Control
closed, verify discovery, identity, all four outputs, gain range and
resolution, delay, and native ACK fields. The manual's `get_channel_mute`
request and reply examples show different channels. Confirm physical standby,
fallback state and timing, telemetry presence and units, and bridge indicators.
Check snapshot catalogue paths and padding, which settings recall changes,
and what a successful recall replies. Verify the static-IP move, the
retained MAC and OCP.1 port, and reconnection after restart. Check impedance
excitation only with an operator-approved load and procedure.

### Scan for LINUS6.4 amplifiers

On Linux, optionally set **LINUS6.4 Scan subnet** in the local WebUI startup
options or pass `ocagw daemon start --linus64-scan-subnet <network>/<prefix>`.
Use a directly attached IPv4 network address with a prefix between /24 and
/30. The Scan queries the usable host addresses on the selected interface over
UDP port 6791. Run `ocagw scan` to see the candidates and
`ocagw device add <MAC>` to set up a discovered Native Device.

For a one-time Scan subnet, start without saving. Enable **Save as defaults**
or pass `--save-defaults` to reuse the setting on future starts, including
boot. A standalone `ocagwd` accepts its own `--linus64-scan-subnet` launch
option and reads the `linus64_scan_subnet` field in `config.yaml`.

## Operate an Allen & Heath SQ

Connect the Pi and the mixer to the same local IPv4 network. On the mixer,
open **Utility › General › MIDI**, set **NRPN Fader Law** to **Linear Taper**,
and check the MIDI channel. At setup, choose the Device Profile explicitly.
Use `SQ` for SQ-5, SQ-6 and SQ-7 firmware 1.5 or 1.6. Use `SQ+` for SQ5+,
SQ6+ and SQ7+ firmware 2.x.

```sh
ocagw device add --adapter allenheath-sq --endpoint 192.168.1.30 --profile SQ --setting firmware=1.6 --name "FOH SQ"
ocagw device list
ocagw device show "FOH SQ" --json
ocagw set "FOH SQ" "Input 1/Mute" true
ocagw get "FOH SQ" "Input 1/Fader"
ocagw set "FOH SQ" "Input 48/Fader" -18
ocagw set "FOH SQ" "Input 1/Pan" -0.5
ocagw set "FOH SQ" "LR/Balance" 0
ocagw set "FOH SQ" "Group 1/LR Assign" Off
```

The default Endpoint port is TCP 51325. The default MIDI channel is 1.
For a mixer on MIDI channel 2, add `--setting midi_channel=2` to the setup
command. Valid channels are integers 1–16.

With profile `SQ`, set `--setting firmware=1.5` or `--setting firmware=1.6`.
Control API clients send the Device Profile in `profile` and the settings
in `settings`, for example `{"firmware": "1.6", "midi_channel": 2}` with
`POST /proxies`. SQ firmware 1.6 exposes Matrix 1–6. When the firmware is
omitted, including in older saved setups, the Gateway assumes 1.5, exposes
Matrix 1–3 and adds an assumption to the profile warning.

With profile `SQ+`, use `--profile SQ+` and omit the `firmware` setting.
SQ+ exposes Matrix 1–6 and rejects `firmware`. The chosen profile and
settings are saved across restarts and displayed by `device list` and
`device show` in human and JSON output. To switch profiles, use
`device remove` followed by `device add`.

Both profiles warn that the Gateway cannot verify the firmware generation,
fader law, or MIDI channel on the wire. A wrong generation (SQ vs SQ+)
changes other controls than the ones shown. A wrong fader law can change the
level scaling. A wrong MIDI channel leaves the Native Device unreachable
even if TCP connects. Check `device list` after setup to confirm the mixer
has answered a property read.

If the mixer moves to a new IP address that has no neighbour-table entry,
adding the new Endpoint can briefly open a second MIDI/TCP connection while
the Gateway learns the mixer's MAC. The mixer's TCP client limit is undocumented.

| Firmware | Properties | Blocks incl. root | Total objects | Loopback full read | Deferred command slots |
| --- | ---: | ---: | ---: | ---: | ---: |
| SQ 1.5 | 4,007 | 1,943 | 5,952 | about 66 s | 8,014 |
| SQ 1.6 | 4,013 | 1,946 | 5,961 | about 66 s | 8,026 |
| SQ+ | 4,238 | 2,021 | 6,261 | about 70 s | 8,476 |

There are 104 strip blocks on SQ 1.5 and 107 on SQ 1.6 and SQ+. The total also
includes the root block, the nested send blocks and the two managers.

| Strip blocks | Roles |
| --- | --- |
| Input 1–48, Group 1–12, FX Return 1–8 | Mute, Fader, Pan, LR Assign |
| LR, Aux 1–12 | Mute, Fader, Balance |
| FX Send 1–4, DCA 1–8 | Mute, Fader |
| Matrix 1–3 | Mute, Fader, Balance |
| Matrix 4–6 (SQ firmware 1.6 and SQ+) | Mute, Fader |
| Mute Group 1–8 | Mute |

Each eligible source strip has a `Sends` block. Use a destination and control
name to address a send, for example:

```sh
ocagw set 02:00:00:00:18:01 "Input 1/Sends/Aux 3/Level" -12
```

| Sources | Destination | Send controls |
| --- | --- | --- |
| Input, Group, FX Return | Aux | Level, Pan, Assign |
| Input, Group, FX Return | FX Send | Level, Assign |
| Input, FX Return | Group | Assign |
| LR, Aux, Group | Matrix | Level, Balance, Assign |

Group and Aux share a 12-bus pool. Group *g* has sends only to Aux numbers up
to 12 − *g*. SQ 1.5 and 1.6 have sends to Matrices 1–3. SQ 1.6 also exposes
Matrix 4–6 master Mute and Fader controls. SQ+ has sends to all six matrices.

Faders and send levels use −90 to +10 dB, with −90 dB representing −∞. Set Mute with
`true` (muted) or `false`. Set Pan or Balance from −1 (left) to +1 (right),
where 0 is centre. Pan and Balance report the confirmed position rounded to
the mixer's resolution. Their OCA MidpointGain reads 0 dB. Set LR and send Assign
with the names `Off` and `On` or the indices `1` and `2`. Human output
shows a number for Pan and Balance and the position name for Assign.
JSON uses `{"pan_balance": 0.5}` for a Pan or Balance value and
`{"switch": 2}` for a Switch value. A Switch response also includes
`position_name` alongside `value`. Gain and Mute values are JSON numbers
and booleans.

The Control API accepts scalar `value` settings such as
`{"value": -0.5}` for Pan or `{"value": "Off"}` for LR Assign. Invalid values
exit with code 2 in the CLI. A write succeeds after a get returns the
expected native value. The reply deadline starts when the Native Device
exchange is dispatched. A different value leaves the write pending until
that deadline so a matching value can still arrive.
If the read-back stays different, the Gateway returns `DeviceError` at the
deadline and keeps the TCP connection open.

The Gateway keeps one TCP connection per configured mixer during operation and recovery.
After 5 seconds without a received message, it sends a MIDI get to check liveness.
At the default 200 ms reply timeout, three consecutive unanswered probes are sent
about 200 ms apart. A silent mixer is detected within 10 seconds at the default
settings. Decoded MIDI traffic postpones idle probes. A matching reply to a
request or probe establishes reachability. Once probing starts, surface pushes
cannot extend the probe deadline.
A single unanswered read or write confirmation fails that request. Once the
mixer answers the liveness probe, requests resume on the same connection.

While the mixer is Offline, its Proxy Device stays advertised. OCA Get,
the Control API and `ocagw get` return the last known value. A property the
Gateway has never read returns an error. Writes return `DeviceError` to an OCA
Controller and HTTP 502 through the Control API. If the Gateway has opened the
push session and is still waiting for its first `Connected` event, reads follow
the same offline last-known rules.

TCP connection attempts and peer verification each time out after 1 second.
Reconnect backoff starts at 100 ms and tops out at 2 seconds. Once the old
connection closes, an answering mixer at its saved Endpoint typically becomes
reachable within 4 seconds of listening again at the default settings.

If an attempt fails, the Gateway looks up the mixer's MAC in the Linux kernel
neighbour table. IP follow relies on existing entries. The table must already
contain an unambiguous mapping from the new IPv4 address to the mixer's MAC.
The Gateway tries that address on the same TCP port.

Before sending MIDI, the Gateway checks the connected peer's IP against the
neighbour table. A complete entry for another MAC rejects the connection and
preserves the saved Endpoint. A missing entry is allowed at the saved Endpoint.
A candidate at a new IP requires a matching entry. The Gateway saves the new
Endpoint after a matching MIDI reply, and `ocagw device show` displays it across
Gateway restarts.

On connect and reconnect, the Gateway reads all mapped properties with 15 ms
between resync reads and one native transaction in flight. Controller writes
and explicit reads take priority. Confirmed writes during the initial read or
resync share that queue. They can take longer as work queues up, and the
per-transaction confirmation deadline starts at dispatch. A read that times
out is skipped. The
Gateway publishes changed values to subscribers as `PropertyChanged`, and
keeps the latest pending push per property while connected.

Push values, native read replies and confirmed writes are cached for the
current connection. Gets for a property still awaiting its first sample
use a native read. Reconnect invalidates session freshness. A missed push
leaves the cached value stale until a later push or resync. A `native send`
passthrough write bypasses the cache, so a silent write leaves the same stale
value.

At default settings, a single Controller's concurrent full-tree Get returned
zero errors in loopback tests both during and after the initial read. Gets
for unsampled properties wait for their native reads. `device show` completed
within its 10 s timeout in both states. The table above measures the paced
background full read independently of Controller traffic.

To debug MIDI, replace the example MAC with the Native Device MAC shown by
`device list`. This example reads Input 11 Mute on MIDI channel 3.

```sh
ocagw native send 02:00:00:00:18:01 'B2 63 00 B2 62 0A B2 60 7F'
```

SQ Native commands and replies use hex. You can omit spaces and use either
case. A command can include gets for distinct addresses and returns the last
get's reply. A repeated get address is rejected. Each batch must leave at
least one of the four probe addresses available, so split a batch that reads
Mute on Inputs 1–4. A replyless SQ set returns an empty reply. Use
`ocagw set` for normal control with confirmation.

## Read the token and opt in to LAN access

The `ocagwd` service generates a token on first start, even in localhost mode.
Read it on the Pi as the service user. Treat the output as a password.

```sh
sudo -u ocagwd /usr/local/bin/ocagw token show
```

When LAN exposure is enabled, all Control API requests require the bearer
token, including requests from localhost. HTTP carries the token in
cleartext. Enable LAN exposure only on a trusted network and restrict access
to the Control API port at the firewall. Proxy Device discovery and OCP.1 are
separate from the Control API and do not use its token.

On the Pi, run `sudo systemctl edit ocagwd.service` and add a service override.

```ini
[Service]
ExecStart=
ExecStart=/usr/local/bin/ocagwd --config-dir ${STATE_DIRECTORY} --expose-lan
```

The empty `ExecStart=` clears the packaged command. Save the override and run
`sudo systemctl restart ocagwd.service`. On the client, enter the token into
the environment to keep it out of shell history and command arguments. In Bash,
run `read -rs OCAGW_TOKEN`, paste the token, and press Enter. Then use the Pi's
LAN address in place of `192.168.1.10`.

```sh
export OCAGW_TOKEN
ocagw --address 192.168.1.10:8080 scan
unset OCAGW_TOKEN
```

`OCAGW_ADDRESS` can supply the address. To return to localhost mode, replace
`--expose-lan` with `--loopback-only` in the override and restart the service.
Keep the explicit flag so it also overrides any setting saved in the Gateway
configuration. Remove the firewall rule for LAN access to the Control API.

## Persistence and restart

`ocagwd` owns and atomically saves `/var/lib/gateway/config.yaml`. Manage
setups through `ocagw`. Each setup keeps its Native Device MAC, Adapter,
Device Profile, last known address, Proxy Device name and assigned OCP.1 port.
When a Native Device changes IP, rediscovery by MAC refreshes its address.
The token lives separately in `/var/lib/gateway/control-api-token` (mode
`0600`) and is reused across restarts.

Each Proxy Device reserves deferred command slots for all its Controllers.
`proxy_pending_command_capacity` sets a floor of 64 by default. The Gateway
uses the larger of that setting and twice the number of backed properties,
capped at 65,535, the stack maximum. The accepted floor ranges from 1 to 65,535.
Cached Gets use no deferred command slots. The pinned stack uses 40 bytes per slot on the measured host.
The default SQ+ allocation is about 340 KB. A floor of 65,535 reserves about
2.6 MB per Proxy Device.

On a clean stop, systemd sends SIGTERM. `ocagwd` drains the Control API and
withdraws Proxy Device advertisements before closing the listeners. At boot
it waits for `network-online.target` and restores and advertises the saved
Proxy Devices on the same ports. `device list` may briefly show a Native
Device as unreachable until communication resumes. systemd retries failed
starts with a delay and applies a restart limit.

## Troubleshooting

Start with `systemctl status ocagwd.service` and
`sudo journalctl -u ocagwd.service -b`. After fixing a startup problem that hit
the restart limit, run `sudo systemctl reset-failed ocagwd.service` and
`sudo systemctl start ocagwd.service`.

| Symptom | What to check |
| --- | --- |
| Service fails to start | Confirm the binary pair matches the Pi OS architecture and GNU libc. Check for a Control API port conflict and verify any existing token is owned by `ocagwd` with mode `0600`. If the service starts before the LAN is ready, check that the network manager's wait-online service is enabled. |
| Scan is empty | Check that the Pi and amplifier share a subnet and that the network passes UDP broadcast to the amplifier on port 3000 and allows replies to UDP port 3000 on the Pi. The default target is `255.255.255.255:3000`. To select the amplifier LAN, add its subnet broadcast address to `scan_targets` in `config.yaml` or use `--scan-target IP:3000`, then restart the service. |
| Explorer cannot discover a Proxy Device | Check that `device list` shows the Proxy Device as presented. On the Controller and Pi, allow mDNS UDP 5353 multicast (IPv4 `224.0.0.251`, IPv6 `ff02::fb`) on the local link and browse for `_oca._tcp`. Check VLAN boundaries and wireless client isolation. Try connecting to the Pi's IP and the Proxy Device port directly to distinguish discovery from TCP connectivity. |
| Proxy Device is listed but cannot be reached | Allow TCP from Controllers to the assigned Proxy Device port. Ports are assigned from `65000`–`65099` by default. If the journal reports a saved port conflict, free that port and run `ocagw device add "$mac"` to retry presentation. |
| `ocagw` cannot connect or returns a credentials error | Check the Control API address and port and whether LAN exposure is enabled. Allow TCP `8080` (or the configured port) from trusted clients only when exposing the Control API. If it is exposed, use the saved token even from the Pi. |
| Gain or Mute reads or writes fail | Run a Scan to refresh the Native Device address for the same MAC. Check UDP connectivity and the journal. Make sure LINUS Control has relinquished control of the amplifier. |
