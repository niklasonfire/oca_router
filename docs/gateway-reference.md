# OCA Router command reference

The Gateway presents CODA Legacy and LINUS6.4 amplifiers and Allen & Heath SQ
and SQ+ mixers as AES70 Proxy Devices. Controllers can read and write amplifier Gain and Mute
and mixer strip controls, including Fader, Mute, Pan, Balance and LR Assign.
The CLI also sends raw Native commands for debugging.

For Raspberry Pi installation and day-to-day operation, see the
[user guide](user-guide.md). To validate a Pi 2 and a real LINUS amplifier
with AES70 Explorer, follow the [v0.1 hardware acceptance runbook](acceptance/v0.1-hardware.md).

## Build prerequisites

Cargo fetches the OCA Stack revision pinned in
`crates/gateway-core/Cargo.toml` over public HTTPS. If Cargo already has the
pinned revision and registry dependencies cached, use
`cargo build --offline --workspace`.

## Scan a LAN

Build the workspace and start the Gateway daemon on a host connected to the LAN.

```sh
cargo build --workspace
./target/debug/ocagwd --config-dir "$HOME/.local/state/gateway"
```

Run the CLI in another terminal.

```sh
./target/debug/ocagw scan
./target/debug/ocagw scan --json
```

The CODA Legacy Adapter sends `*GETDEVINFO` to `255.255.255.255:3000` by default.
The Gateway counts as third-party control. Use one control application per
amplifier as described in the [CODA protocol manual](https://www.codaaudio.com/docs/manuals/linus-control/third_party_control.html).

Set up a LINUS6.4 by Endpoint with `ocagw device add --adapter coda-linus64 --endpoint 192.168.1.46`.
The Adapter uses JSON over UDP port 6791 by default. See the [LINUS6.4 operator guide](user-guide.md#operate-a-coda-linus64).

`ocagw scan` prints one line per Native Device on a terminal. It emits a JSON array
when stdout is redirected or when you pass `--json`. A successful scan with no
replies produces `[]` in JSON mode. The `mac` field identifies the Native Device
across address changes. The `status` field describes setup availability.

| JSON status | Meaning |
| --- | --- |
| `controllable` | A Device Profile exists for the model. |
| `not_controllable` | The model is known to be uncontrollable (LINUS10 or LINUS CON). |
| `no_device_profile` | The Gateway has no Device Profile for the reported model. |

## Set up a Proxy Device

Run a Scan, then pass the Native Device MAC to the same `ocagwd` process.

```sh
./target/debug/ocagw device add 02:36:84:51:12:34
./target/debug/ocagw device add 02:36:84:51:12:35 --name "Stage Left Amp"
./target/debug/ocagw device list
./target/debug/ocagw device remove 02:36:84:51:12:34
./target/debug/ocagw device remove "Stage Left Amp"
```

You can also set up a Native Device directly by its Adapter and Endpoint,
without running a Scan.

```sh
./target/debug/ocagw device add --adapter coda-legacy --endpoint 192.168.1.20 --name "Stage Left Amp"
```

An Endpoint can use an IP address or hostname. Use `host:port` to specify a
port and brackets around an IPv6 address (`[2001:db8::20]:3000`). CODA Legacy
defaults to UDP port 3000. It reports its MAC and model, so the Gateway can
choose the Device Profile. If you supply `--profile`, it must match the
reported model's profile.

An Adapter without protocol identity requires `--profile <id>`. The Gateway
contacts the Native Device, then looks up its IPv4 address in the Linux
neighbour table. This requires the Native Device to be on the local network.
An unverifiable Device Profile always requires an explicit choice.
`device add` and `device show` print `Warning:` with the Adapter's explanation
of what a wrong choice would do.

Each Proxy Device has its own OCP.1 TCP port and, by default, an `_oca._tcp`
DNS-SD advertisement. Its default name is the model followed by the last four
hexadecimal digits of the MAC, such as `LINUS14 1234`. Its identity shows
the Adapter's manufacturer, the Native Device model and the MAC as the
serial number. The Gateway name appears as the device message and in the
`proxy` TXT record.

CODA Legacy Device Profiles expose four channel blocks with Gain
(−99.0 to +15.0 dB) and Mute. After a restart, `ocagwd` starts and advertises each set-up Proxy Device with its saved name and TCP port.
Removing a Proxy Device withdraws its advertisement before closing its port
and removes its saved setup.

`ocagw device list` shows the MAC, Proxy Device name, assigned TCP port,
Device Profile id and Native Device reachability. For an unverifiable
profile, the list appends `Warning:` and the Adapter's warning to its row.
Reachability starts as false after restart. A Scan, property poll or live read,
Native reply, or identity check refreshes it.
Add and remove return the affected Proxy Device, and list returns an array
sorted by MAC. JSON uses the fields
`mac`, `name`, `port`, `reachable`, `device_profile` and `profile_warning`.
`profile_warning` is null for a verifiable Device Profile.

`ocagw device remove`, `ocagw device show`, `ocagw get`, and `ocagw set` accept
a Native Device MAC or an exact, case-sensitive Proxy Device name. MAC syntax
takes precedence.
If multiple Proxy Devices have the same name, the CLI lists their MACs and exits
with code `2`. Use a candidate MAC to select the Proxy Device.

If a stored port is occupied at startup, `ocagwd` logs the conflict and keeps the
port reserved for that MAC. `ocagw device list` shows the Proxy Device as “not
presented” and includes an `error` field in JSON. Free the port and rerun
`ocagw device add <mac>` to retry presentation with the stored name and port.
Removing the setup releases its port for future assignments.

## Set up an Allen & Heath SQ

Put the mixer and the Gateway on the same local IPv4 network. On the mixer,
go to **Utility › General › MIDI**.
Set **NRPN Fader Law** to **Linear Taper** and check the MIDI channel.

```sh
./target/debug/ocagw device add --adapter allenheath-sq --endpoint 192.168.1.30 --profile SQ --setting firmware=1.6 --name "FOH SQ"
./target/debug/ocagw get "FOH SQ" "Input 1/Mute"
./target/debug/ocagw set "FOH SQ" "Input 48/Fader" -12
./target/debug/ocagw set "FOH SQ" "Input 1/Pan" -0.5
./target/debug/ocagw set "FOH SQ" "Group 1/LR Assign" Off
./target/debug/ocagw device show "FOH SQ"
```

The Adapter uses TCP port 51325 by default and MIDI channel 1. To select a
different MIDI channel, add `--setting midi_channel=2` at setup, or send
`"settings": {"midi_channel": 2}` with `POST /proxies`. The Adapter accepts
integer channels 1 through 16. It rejects unknown keys and invalid values
with HTTP 422 and CLI exit code 2. `device list` and `device show` display
the effective settings.

Choose an explicit Device Profile with `--profile`, or with the `profile`
field in `POST /proxies`. Use `SQ` for SQ-5, SQ-6 and SQ-7 running firmware
1.5 or 1.6. For `SQ`, use `--setting firmware=1.6` or
`"settings": {"firmware": "1.6"}` for Matrix 4–6. Omission selects 1.5 and
adds an assumption to the profile warning, including in older saved setups.
Explicitly selecting 1.5 or 1.6 clears that assumption.

Use `SQ+` for SQ5+, SQ6+ and SQ7+ running firmware 2.x. This profile rejects
the `firmware` setting and reports only `midi_channel` in its settings.
`device list` and `device show` display the chosen profile. To switch
profiles, use `device remove` followed by `device add`.

Both profiles warn that the Gateway cannot verify the firmware generation,
MIDI channel, or fader law on the wire. A wrong generation (SQ vs SQ+)
changes other controls than the ones shown. Verify Linear Taper and the
MIDI channel on the mixer. A MIDI channel mismatch leaves the Proxy Device
unreachable because no property read is answered.

| Firmware | Live properties | Blocks incl. root | Total OCA objects | Full read on loopback | Deferred command slots |
| --- | ---: | ---: | ---: | ---: | ---: |
| SQ 1.5 | 4,007 | 1,943 | 5,952 | about 66 s | 8,014 |
| SQ 1.6 | 4,013 | 1,946 | 5,961 | about 66 s | 8,026 |
| SQ+ | 4,238 | 2,021 | 6,261 | about 70 s | 8,476 |

The total includes the DeviceManager and SubscriptionManager. Strips expose
their master controls and, where applicable, a `Sends` block with one block
per destination. For example, `Input 1/Sends/Aux 3/Level` is a gain control.
SQ firmware 1.5 and 1.6 expose sends to Matrices 1–3. SQ+ exposes sends to
Matrices 1–6. See the [user guide](user-guide.md) for
send controls and firmware details.

Faders and send levels span −90 to +10 dB, with −90 dB representing −∞.
Pan and Balance range from −1 (left) to +1 (right), with 0 at the centre.
Assign takes `Off` or `On`, or their one-based indices `1` or `2`. The CLI
displays the position name in human output.

The Gateway reads the full tree on each connection, allowing one Native
Device transaction at a time and waiting 15 ms between resync reads.
Surface changes reach subscribed Controllers as `PropertyChanged`. Writes
use a Get to confirm the exact native value. On loopback, `device show`
completed within its 10 s timeout both during and after initialization.

For troubleshooting, use the Native Device MAC from `device list` and send
MIDI bytes as hex. The example reads Input 11 Mute on MIDI channel 3.

```sh
./target/debug/ocagw native send 02:00:00:00:18:01 'B2 63 00 B2 62 0A B2 60 7F'
```

Hex is case-insensitive and spaces are optional. Replies are printed as hex.
A replyless SQ set returns an empty reply. Native commands bypass cache and
confirmation.

## Read live Gain and Mute

```sh
./target/debug/ocagw device show "Stage Left Amp" --json
./target/debug/ocagw get 02:36:84:51:12:34 "Channel 1/Gain"
./target/debug/ocagw get "Stage Left Amp" "Channel 1/Mute"
```

Controllers and the Control API share a per-Native-Device cache. Polling
Adapters reuse samples for 100 ms. Push Adapters reuse values read, pushed
or confirmed in the current connection and serve the last known values
while disconnected. Reconnect starts a new session and a paced full read.
A missed push is corrected by the next resync.

When a refresh is needed, concurrent reads of the same property share a
Native Device transaction. A failed refresh returns `DeviceError` to an OCA
Controller and exit code `1` through the CLI. Each Proxy Device shares its
deferred Get and Set slots across Controller sessions. The default floor
is 64 slots, and capacity scales with backed property count up to 65,535.
A command that needs a slot receives `Busy` when all slots are occupied.
Cache hits complete immediately. At default settings, a single Controller's
full-tree Get burst completed with zero errors both during and after
initialization on loopback.

The stable `device show` JSON result has `mac`, `name`, `device_profile`,
`profile_warning`, a numeric `port`, and an `objects` array sorted by ONo.
Proxy Devices with Adapter settings also include a `settings` object.
It lists every object, including the root block and managers. The stable
`get` result is a single object in the same format as an `objects` entry.

```json
{"role":"Gain","path":"Channel 1/Gain","class":"OcaGain","ono":4097,"value":-9.8}
```

All entries have `role`, `path`, and `class` strings, a numeric `ono`, and a
`value`. Gain is a number in dB. Mute is a boolean, with `true` for muted.
Unmapped objects have `value: null`. When a mapped value cannot be read,
`device show` reports `value: null` and an `error` string for that object.
The Control API returns the full tree with HTTP 200. The CLI prints the full
tree and exits with code `1` if any values failed. Values are read one property
at a time. The CLI allows up to 10 seconds for the tree response. The root
block has an empty `role` and `path`. `get` takes an exact,
case-sensitive role path for a mapped value. An unknown or unmapped path exits
with code `2`.

The CODA Legacy Adapter matches Gain replies by command and channel. A matching
numeric Gain outside −99.0 to +15.0 dB fails immediately without rediscovery.
The Adapter checks the channel when a Mute reply includes one. Standard IPv4
amplifiers can reply to the Gateway on UDP port 3000. The Adapter serializes
requests to each amplifier on that port and discards late direct replies for one
reply interval after a timeout. Alternate ports and same-host simulators use a
fresh socket for each transaction.
[CODA Legacy protocol](https://www.codaaudio.com/docs/manuals/linus-control/third_party_control.html#get-mute)

## Poll for front-panel changes

The Gateway polls each set-up Native Device for its Adapter's poll set. For
CODA Legacy, this covers Gain and Mute on all four channels. Polls run about
every second while at least one Controller session is open on the corresponding
Proxy Device, and about every ten seconds otherwise. The first poll in each
mode is staggered by MAC across that mode's full interval. The OCA stack
observes a TCP close or reset normally within 200 ms. A
silent Controller counts until its keepalive timeout.

Polls share the same cached and in-flight reads as explicit Gets. The first
sample seeds the cache silently. A subsequent change is published to OCA
subscribers as `PropertyChanged`, and a failed publication is retried on
the next valid sample. Repeated samples of the same value are silent.
When a poll times out, it marks the Native Device unreachable and
releases the transaction queue before rediscovery. Backoff is per MAC. It
starts at five seconds, doubles on successive failures up to 60 seconds,
and resets when communication succeeds. An explicit Scan still runs during
backoff and clears it for the MACs it finds.

Confirmed writes and explicit operations take priority over queued polls.
An explicit Get that joins a queued poll gives that read explicit operation
priority. The current UDP transaction finishes before the next one starts,
and a write holds the queue through its read-back.

## Set Gain and Mute

```sh
./target/debug/ocagw set "Stage Left Amp" "Channel 1/Gain" -6.04
./target/debug/ocagw set 02:36:84:51:12:34 "Channel 1/Mute" true
./target/debug/ocagw set 02:36:84:51:12:34 "Channel 1/Mute" false
```

Gain accepts finite numbers from −99.0 to +15.0 dB. The Adapter rounds to the
nearest tenth of a dB, with decimal halves rounded away from zero in both
entry points. For example, 1.05 dB becomes 11 tenths and −6.05 dB becomes
−61 tenths. Mute accepts lowercase `true` for muted and
`false` for unmuted. The JSON result has the same fields as `get` and contains
the confirmed value. Terminal output shows that value.

Controllers and the Control API use the same confirmed-write path. The Gateway
sends the CODA Legacy SET to the Native Device's last known endpoint and
immediately sends a GET. Each pair runs together under one confirmation
deadline. Queued writes run in arrival order and get priority. After four
consecutive writes, the oldest waiting read or Native command gets a turn.
A fresh cached value can answer a Get during a write. A Get that needs UDP
waits for the same Native Device's queue, while reads on other Proxy Devices
proceed independently.

A successful read-back refreshes the cache for the current endpoint. A
failed write removes the property's cached value and returns OCA `DeviceError`
or CLI exit code `1`. A mismatch reports the expected and read-back values
in native units. After a timeout, address rediscovery runs in the background
without retrying the SET. Requests that need UDP wait in that Native Device's
queue while write-triggered rediscovery runs. During rediscovery backoff,
writes fail immediately with `DeviceError` or CLI exit code `1`.

The OCA stack publishes the confirmed value on a successful Controller Set,
including any rounded Gain. For a CLI or Control API write, the Gateway
injects confirmed Gain and Mute values so subscribers receive
`PropertyChanged` when the published value changes.

## Send a Native command

Use a set-up Native Device's MAC, or run a Scan to discover one for this
`ocagwd` process.

```sh
./target/debug/ocagw scan
./target/debug/ocagw native send 02:36:84:51:12:34 '*GET_GAIN=0'
```

`native send` bypasses cache and confirmation. The Native Device's transaction
queue tries the last known endpoint and waits up to 200 ms by default for a
matching reply. On timeout, it uses an overlapping Scan or starts one. A discovery
reply with the expected MAC lets the queue retry the command once at a new
endpoint. If the MAC is missing, subsequent commands fail with exit code `1`
during rediscovery backoff. An explicit Scan that finds the MAC clears the
backoff. When a set-up Native Device moves, `ocagwd` saves its new address
and keeps its Proxy Device and port.

For documented commands that send no reply, such as `*SET_GAIN`, the Adapter
checks the MAC before dispatch and sends the command once. The raw command
still reports a timeout while waiting for a reply.

On a terminal, `ocagw` prints the bypass notice and the raw reply. With `--json`
or redirected stdout, the Native Simulator's default first-channel gain gives
this result.

```json
{"request":"*GET_GAIN=0","reply":"*GAIN=1,0,0","bypasses_cache":true,"bypasses_confirmation":true}
```

The CODA Legacy Adapter matches documented replies by command and by channel
when the reply includes one. For an undocumented command, it takes the first
text reply from the device's endpoint on the transaction socket. Commands that
produce no reply time out.

## Exit codes

`ocagw` runs without prompts and writes diagnostics to stderr.

| Exit code | Meaning |
| --- | --- |
| `0` | Success, including an empty Scan or Proxy Device list. |
| `1` | Gateway failure, including an unavailable `ocagwd`, a failed Scan or configuration write, a failed live read from a Native Device, a write confirmation timeout or mismatch, a Native command timeout, or an exhausted Proxy Device port range. |
| `2` | User error, including an invalid command or argument, an unknown MAC, an unknown or ambiguous Proxy Device name, an unknown or unmapped role path, a model that cannot be set up, a duplicate add, removal of a device that is not set up, or missing or invalid bearer credentials (HTTP 401). |

For setup by Endpoint, a malformed Endpoint or invalid Adapter or Device
Profile input returns HTTP 422 and exits with `2`. If a valid Endpoint
cannot be resolved or contacted, or the neighbour table has no MAC, the
Control API returns HTTP 502 and the CLI exits with `1`.

## Control API and configuration

By default, the Control API listens only on `127.0.0.1:8080` and requires no
token. In this mode, it returns HTTP 421 unless the request's `Host` header
is `localhost`, `127.0.0.1`, or `[::1]`, optionally followed by a port.
Use `ocagwd --port PORT` and `ocagw --address 127.0.0.1:PORT scan` to use
another local port. The port setting persists across restarts. Port `0`
requests an OS-assigned port on every start. The CLI accepts `--address`,
`--token`, and `--json` on all commands.

```sh
curl -X POST http://127.0.0.1:8080/scan
curl -H 'Content-Type: application/json' -d '{"name":"Stage Left Amp"}' \
  http://127.0.0.1:8080/proxies/02:36:84:51:12:34
curl -H 'Content-Type: application/json' -d '{"adapter":"coda-legacy","endpoint":"192.168.1.20","profile":"LINUS14","name":"Stage Right Amp"}' \
  http://127.0.0.1:8080/proxies
curl http://127.0.0.1:8080/proxies
curl http://127.0.0.1:8080/proxies/02:36:84:51:12:34
curl http://127.0.0.1:8080/proxies/02:36:84:51:12:34/values/Channel%201%2FGain
curl -X PUT -H 'Content-Type: application/json' -d '{"value":-6.04}' \
  http://127.0.0.1:8080/proxies/02:36:84:51:12:34/values/Channel%201%2FGain
curl -X DELETE http://127.0.0.1:8080/proxies/02:36:84:51:12:34
curl -H 'Content-Type: application/json' -d '{"request":"*GET_GAIN=0"}' \
  http://127.0.0.1:8080/native/02:36:84:51:12:34/send
curl http://127.0.0.1:8080/openapi.json
```

`POST /proxies` sets up by Endpoint and returns HTTP 201 with the same
Proxy Device fields as Scan-based add. The request requires `adapter` and
`endpoint` and follows the CLI rules for `profile` and `name`. The add, list
and show responses expose `device_profile` and `profile_warning`.

`ocagwd` maintains `/var/lib/gateway/config.yaml`. Use `--config-dir DIR` to
select a different directory. The daemon owns this human-readable file and
saves its Control API port and LAN exposure setting alongside each set-up MAC's
Adapter, Device Profile, last known Endpoint, Proxy Device name and assigned
port. The bearer token has its own file. The daemon accepts legacy
`last_known_address` entries and writes them as `last_known_endpoint` with
`kind: host_port`, `host` and `port` on its next save. CODA Scan targets use
IPv4 address and port strings.

```yaml
gateway_name: "Stage Gateway"
proxy_port_min: 65000
proxy_port_max: 65099
proxy_advertise_mdns: true
proxy_pending_command_capacity: 64
active_poll_interval_ms: 1000
idle_poll_interval_ms: 10000
coda_legacy_reply_timeout_ms: 200
coda_linus64_reply_timeout_ms: 200
allenheath_sq_reply_timeout_ms: 200
control_api_port: 8080
control_api_expose_lan: false
scan_targets:
  - "192.168.1.255:3000"
proxies: {}
```

The Gateway name defaults to `Gateway`. Proxy Device listeners bind on all
IPv4 interfaces and take the first available port in the configured inclusive
range when first set up. The default range is 65000 through 65099. Set both
range bounds to `0` to let the OS allocate a port at setup. The actual port is
saved and reused on restart. The loopback default applies to the Control API.

`proxy_pending_command_capacity` sets the floor for deferred command slots.
The default floor is 64. Each Proxy Device uses the larger of that setting
and twice its backed property count, capped at the OCA stack maximum of
65,535. Set a higher floor to reserve more slots. `ocagwd` accepts settings
from 1 through 65,535. The OCA stack reserves the slots when the Proxy Device
starts. The pinned stack uses 40 bytes per slot on the measured host.
The default SQ+ allocation is about 340 KB. A floor of 65,535 reserves about
2.6 MB per Proxy Device.

`coda_legacy_reply_timeout_ms` sets the UDP reply timeout for Endpoint
identification, property reads, and Native commands, and the deadline for
the full SET and GET confirmation transaction. It accepts 1–5000 ms and
defaults to 200 ms. `ocagwd --log-native-queue` logs Scan requests and
requests that join a property read or wait for their Native Device's
transaction queue.

`coda_linus64_reply_timeout_ms` sets the UDP deadline for Endpoint identity,
property reads, write acknowledgments and Native commands. It accepts
1–5000 ms and defaults to 200 ms.

`allenheath_sq_reply_timeout_ms` sets the SQ request, probe and confirmed write
deadlines. It accepts 1–5000 ms and defaults to 200 ms. SQ TCP connection
attempts use a separate 1-second deadline.

`active_poll_interval_ms` and `idle_poll_interval_ms` set positive polling
intervals with defaults of 1,000 ms and 10,000 ms. The poller wakes at the
next due poll or after 250 ms, whichever comes first. This gives about four
session checks per second when idle polls are between deadlines.

Set `proxy_advertise_mdns: false` to disable Proxy Device discovery over DNS-SD.
Controllers can still connect directly to each OCP.1 TCP port. On SIGTERM or
SIGINT, `ocagwd` drains the Control API, then withdraws each Proxy Device's
advertisement before closing its listener.

Repeat `--scan-target IP:PORT` to override the file's targets for a single
daemon run. An empty target list uses the default broadcast. A Scan keeps
unconfigured discoveries in memory and refreshes the saved addresses of
set-up Native Devices it finds.

Each configuration write syncs a complete temporary file in the configuration
directory, renames it over `config.yaml`, and syncs the directory on Linux. A
directory sync failure after publication is logged as a warning. On startup,
the daemon removes leftover configuration temporary files. The restart test
verifies that it removes an incomplete file and loads the previous complete
setup, including the saved removal.

On the first start, `ocagwd` generates a bearer token even in loopback mode
and atomically saves it as `control-api-token` in the configuration directory
with mode `0600`. Give the daemon a writable configuration directory for initial
setup. Restarts reuse the token. On Unix, `ocagwd` exits with code `1` if
an existing token file belongs to another user or has permissions broader
than `0600`. On the Gateway host, run `ocagw token show` as a user with permission
to read the file. Pass the same `--config-dir DIR` used by the daemon if it
differs from the default. The command prints the token on a terminal and
outputs a JSON object with a `token` field with `--json` or when stdout is
redirected.

### Expose the Control API on the LAN

Start `ocagwd` with `--expose-lan` to listen on all IPv4 interfaces.
The daemon remembers this setting across restarts. Start with `--loopback-only`
to restore the localhost listener.
The daemon warns at startup that HTTP carries the token in cleartext.
Use LAN exposure only on trusted networks.

```sh
./target/debug/ocagwd --config-dir "$HOME/.local/state/gateway" --expose-lan
```

In another terminal on the Gateway host, read the token.

```sh
./target/debug/ocagw token show --config-dir "$HOME/.local/state/gateway"
```

On the client host, use the Gateway's LAN IP and the token you retrieved.
Prefer `OCAGW_TOKEN` over `--token` to keep the value out of process arguments
visible through `ps`. Populate the variable from a secure source so the
literal token stays out of shell history.

```sh
OCAGW_TOKEN="$TOKEN" ./target/debug/ocagw --address 192.168.1.10:8080 scan
```

`ocagw` also accepts `OCAGW_ADDRESS`. Explicit flags take precedence. When
`ocagw` sends a token from `OCAGW_TOKEN` to a non-loopback address, it names the
target in a warning on stderr.

With LAN exposure enabled, every Control API request requires
`Authorization: Bearer <token>`, including requests from localhost and requests
for the OpenAPI document. Missing or invalid credentials get HTTP 401.

## Run two Native Simulators

After building the workspace, run each command in its own terminal. Each Native
Simulator accepts a model and a MAC address, answers `*GETDEVINFO` over UDP, and
stores Gain and Mute for each of its four channels. Use `--scan-only` to answer discovery
while staying silent for other Native commands so `ocagw native send` can test
the timeout.

```sh
./target/debug/coda-legacy-sim --bind 127.0.0.1:13000 --model LINUS14 --mac 02:36:84:51:12:34
./target/debug/coda-legacy-sim --bind 127.0.0.1:13001 --model LINUS12C --mac 02:36:84:51:12:35
```

Run `ocagwd` with both loopback targets, then scan from another terminal.

```sh
./target/debug/ocagwd --config-dir "$HOME/.local/state/gateway" \
  --scan-target 127.0.0.1:13000 --scan-target 127.0.0.1:13001
./target/debug/ocagw scan --json
```

The default Simulator bind address is `127.0.0.1:3000`. The library also exposes
`coda_legacy::simulator::NativeSimulator`. Tests can bind a loopback address at
port `0` and get the allocated endpoint from `local_addr()`. The
`SimulatorControls` handle can set either value, inject stray replies, hold a
reply, or subscribe to timestamped packets.

Use `--stdin-control` to simulate front-panel changes in a running process.
Enter `gain 1 -98` to set channel 1 to −9.8 dB or `mute 1 1` to mute it
(`mute 1 0` unmutes). Enter `stray *GAIN=2,0,10` to inject a mismatched Gain
reply before the next property reply. Enter `hold` to pause the next property
reply, including a write confirmation read-back, and `release` to send it.
Enter `drop-write` to ignore the next Gain or Mute SET. Enter `alter-write` to
store the next Gain one tenth higher (one tenth lower at +15.0 dB), or invert
the next Mute. The Simulator prints `OK` after applying each stdin command.
Use `--log-packets` to log requests and outgoing replies with monotonic
timestamps to stderr. Enter `counts` to print the cumulative number of
requests received for each recognized command, for example
`OK *GETDEVINFO=1 *GET_GAIN=4 *GET_MUTE=4`.

## Run a LINUS6.4 Native Simulator

Run the simulator after building the workspace. It defaults to
`127.0.0.1:6791`. With `--bind 127.0.0.1:0`, use the port printed at
startup in the Endpoint setup command.

```sh
./target/debug/coda-linus64-sim --mac 02:36:84:51:6C:A0 --stdin-control
```

With `ocagwd` running, set up the simulator from another terminal.

```sh
./target/debug/ocagw device add --adapter coda-linus64 --endpoint 127.0.0.1
./target/debug/ocagw device show 02:36:84:51:6C:A0
```

With `--stdin-control`, enter `gain 1 -6.4` or `mute 1 true` to simulate
a front-panel change. Enter `drop-write` to discard the next native SET and
exercise the acknowledgment timeout. Enter `readback {"TEMP":31,"AES1FS":"Unknown"}`
to supply an optional fixture sample for the next aggregate reads. An empty
object clears the fixture. The Simulator accepts optional `S1` through `S8`
sample fields from the protocol's aggregate reply. Output commands and
output-only fields cover channels 1 through 4. Each accepted stdin command
prints `OK`.

The simulator binds IPv4 loopback only. Static IPv4 requests can rebind it to
another available loopback address on the same UDP port. The ACK reports
the previous address and mask. The in-memory configuration survives a daemon
restart while the Simulator keeps running. The snapshot catalogue has 21
folders and two synthetic saved configurations in slots 1 and 20. Snapshot
recall matches the original path including spaces and restores the modeled
configuration. Folder 21 represents the live slot, which starts empty in
this simulator. Identification uses the requested duration on a monotonic
clock. Fallback source actions model manual transitions without audio
detection. Disabled fallback rejects a secondary-source request, and the
fallback time uses the manual's example value of 2. Sine enable stores the
output setting without generating a signal. Readback combines standby and
source state with any operator-supplied fixture. Its synthetic secondary
source token is `source_sec`. Optional measurements are absent until supplied. [LINUS6.4 command matrix](linus64-command-matrix.md)

## Run the AES70.js Controller tests

Use Node.js 24 and run these commands from the workspace root. The test starts
a real Gateway and loopback Native Simulators, browses DNS-SD over IPv4
multicast on loopback, and connects to the advertised endpoints with AES70.js.
The live-read tests verify Gain in dB, Mute, invalid Gain handling, 40
concurrent cold Gets sharing one Native transaction, and `Busy` when a
configured capacity of 4 is full. The confirmed-write tests cover native
read-back, write errors, rounded Gain notifications, queue ordering, and
responsiveness across Controller sessions.
The LINUS6.4 tests exercise typed controls and telemetry, repeated actions,
snapshot recall, device identity, static IPv4 relocation and restart,
confirmed and polled PropertyChanged events, and timeout rejection. The polling tests measure
front-panel Gain and Mute notification latency,
check for silence on unchanged samples, and use Simulator request counts
and timestamps to verify the active and idle cadences. They also verify
queue priority and coalescing through the Simulator packet log. The
discovery test checks that DNS-SD goodbyes arrive before connections are
refused on `ocagw device remove` and SIGTERM. It also verifies that Controllers
rediscover and connect to both Proxy Devices after a restart.

```sh
cargo build --workspace
npm --prefix tests/controller ci
npm --prefix tests/controller test
```

The latency test uses a 300 ms active poll interval and allows an extra
400 ms for delivery. To measure latency with the Gateway's default 1 s active
poll interval, run the focused test from the workspace root.

```sh
OCAGW_TEST_DEFAULT_POLL=1 node --test --test-name-pattern='front-panel changes at' tests/controller/proxy-devices.test.js
```

The locking test uses two Controllers on one Proxy Device. The first locks
channel 1 Gain against writes and sets it to −3 dB. The second gets `Locked`
when it tries to set −6 dB. The Native Simulator's SET count stays unchanged
and its Gain stays at −3 dB. After unlock, the second Controller's write
reaches the Native Simulator and sets −6 dB.

The isolation test holds one Native Simulator's Gain read-back for 2,000 ms
while five Controller reads run. Static role reads on the writing Controller,
a second Controller on the same Proxy Device, and a Controller on another
Proxy Device must complete within 200 ms, while the reply is still held.
A Mute read that needs UDP on the other Native Device has the same 200 ms
limit. A Mute read that needs UDP on the slow Native Device waits behind the
confirmed write in that MAC's queue. The test checks the order in the Native
Simulator's packet log and requires the queued read and write to complete
within 200 ms of release. It prints the elapsed time of each command. A Get
with a fresh cached value can still complete while a write is in flight.
To vary the delay, set `OCAGW_TEST_SLOW_REPLY_MS` to an integer from 1000 to 8000.

```sh
OCAGW_TEST_SLOW_REPLY_MS=3000 node --test --test-name-pattern='slow Native Device' tests/controller/proxy-devices.test.js
```

The SQ Native Simulator prints its TCP listen address and defaults to MIDI
channel 1 and SQ firmware 1.5. Pass `--firmware 1.6` for SQ firmware 1.6
or `--firmware 2` for SQ+. Each mode answers gets for its own strip
controls.
With `--stdin-control`, use `set ROLE_PATH RAW` to change any
mapped control and push an update. For example, `set Input 1/Pan 16383`
moves that pan full right. You can also use its flat hexadecimal NRPN
(`set 2800 16383`). Use `get ROLE_PATH` or `get HEX_ADDRESS` to read the
raw value. The commands `mute INPUT 0|1` and `fader INPUT RAW`
set input controls. `counts` reports the gets and sets received on the
configured MIDI channel.

```sh
./target/debug/allenheath-sq-sim --bind 127.0.0.1:0 --midi-channel 1 --stdin-control
```

## Run AES70.js device conformance

Run these commands from the workspace root with Node.js 24 and the Rust build
prerequisites. The fetch script checks out DeutscheSoft AES70.js at
`bb92bb16decea3d2c5eb090d9c5e69e0d8d23338`, the OCA stack image's pin, in the
Git-ignored `.reference/aes70js-testsuite` directory. The pinned TCP suite
runs directly from its source checkout.

```sh
scripts/fetch-aes70js-suite.sh
scripts/run-conformance.sh
DEVICE=linus64 scripts/run-conformance.sh
DEVICE=sq scripts/run-conformance.sh
DEVICE=sq SQ_FIRMWARE=1.5 scripts/run-conformance.sh
DEVICE=sq SQ_PROFILE=SQ+ scripts/run-conformance.sh
```

Set `AES70JS_SUITE` to use a pinned checkout at another path. The runner reads
the checkout, builds the workspace, and starts `ocagwd` and a loopback
Native Simulator. The temporary config disables mDNS and requests OS-assigned
Proxy Device ports. Native timing and command capacity use the defaults.
The runner adds CODA Legacy after a Scan by default. `DEVICE=linus64` adds
the LINUS6.4 simulator by Endpoint and exercises the full LINUS6.4 profile.
`DEVICE=sq` selects profile `SQ` with an explicit firmware 1.6
setting. Add `SQ_FIRMWARE=1.5` to test the assumed firmware 1.5 setup.
`DEVICE=sq SQ_PROFILE=SQ+` starts the SQ+ simulator and selects profile
`SQ+`. Leave `SQ_FIRMWARE` unset for this profile. The script adds the SQ
Proxy Device by Endpoint with a local test neighbour table. The oracle starts
immediately after the add, while the SQ initial read is still in progress.
The TCP invocation tests the full tree directly and then through its packet
fragmentation proxy. The runner prints pass, fail, and missing counts for
each mode and exits nonzero on any failure, including diagnostics the oracle
can print with exit code zero. CI uses the same scripts.

## Develop the OCA stack in parallel

Add a `[patch]` override in the Git-ignored `.cargo/local.toml` when testing a
local stack checkout. Adjust the paths to the checkout on your machine.

```toml
[patch."https://github.com/niklasonfire/oca_rust_opus.git"]
oca-factory = { path = "/path/to/oca_rust_opus/crates/oca-factory" }
oca-net = { path = "/path/to/oca_rust_opus/crates/oca-net" }
```

Run `cargo --config .cargo/local.toml build --workspace` to apply the local
override. Keep the Git-pinned `Cargo.lock` for commits.

## Build for Raspberry Pi

CI checks the workspace on x86_64 and builds both ARM targets on every push and
pull request. Each ARM job runs a Scan under QEMU and uploads `ocagwd` and
`ocagw` as a `gateway-<target>` artifact. After extracting a downloaded artifact,
run `chmod +x ocagwd ocagw` to restore executable permissions.

| Target | Hardware |
| --- | --- |
| `armv7-unknown-linux-gnueabihf` | Raspberry Pi 2 Model B, 32-bit ARM baseline |
| `aarch64-unknown-linux-gnu` | Raspberry Pi 4, 64-bit ARM |

CI uses Rust 1.93.0 and the Ubuntu 24.04 GNU cross compilers. To reproduce the
builds on an x86_64 Ubuntu 24.04 host, install the compilers and guest libraries.
Cargo picks the linkers from `.cargo/config.toml`.

```sh
sudo apt-get update
sudo apt-get install gcc-arm-linux-gnueabihf libc6-dev-armhf-cross \
  gcc-aarch64-linux-gnu libc6-dev-arm64-cross qemu-user-static
```

From the repository root, build both release targets and the host Native Simulator.

```sh
rustup target add armv7-unknown-linux-gnueabihf aarch64-unknown-linux-gnu
cargo build --locked --release --target armv7-unknown-linux-gnueabihf -p gateway --bins
cargo build --locked --release --target aarch64-unknown-linux-gnu -p gateway --bins
cargo build --locked -p coda-legacy --bin coda-legacy-sim
```

The ARM binaries are in `target/<target>/release/` and link dynamically against
the target's GNU libc. With Python 3.10 or later, run the same smoke checks as CI.
They use a temporary configuration directory and OS-assigned loopback ports.

```sh
python3 scripts/qemu-smoke.py armv7-unknown-linux-gnueabihf
python3 scripts/qemu-smoke.py aarch64-unknown-linux-gnu
```

### Build without installing system packages

On an x86_64 Ubuntu 24.04 or newer host, the same cross tools can run from a
local directory. Use Ubuntu 24.04 APT sources for the downloads, then extract the
packages without installing them.

```sh
cross_root="$PWD/target/local-cross"
mkdir -p "$cross_root/debs"
(
  cd "$cross_root/debs" &&
  apt-get download \
    gcc-arm-linux-gnueabihf gcc-13-arm-linux-gnueabihf cpp-13-arm-linux-gnueabihf \
    binutils-arm-linux-gnueabihf libgcc-13-dev-armhf-cross libgcc-s1-armhf-cross \
    libc6-dev-armhf-cross libc6-armhf-cross linux-libc-dev-armhf-cross \
    gcc-aarch64-linux-gnu gcc-13-aarch64-linux-gnu cpp-13-aarch64-linux-gnu \
    binutils-aarch64-linux-gnu libgcc-13-dev-arm64-cross libgcc-s1-arm64-cross \
    libc6-dev-arm64-cross libc6-arm64-cross linux-libc-dev-arm64-cross \
    libsframe1 qemu-user-static &&
  for package in ./*.deb; do dpkg-deb -x "$package" "$cross_root" || exit; done
)
export PATH="$cross_root/usr/bin:$PATH"
export LD_LIBRARY_PATH="$cross_root/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="-C link-arg=--sysroot=$cross_root"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$cross_root"
```

Run the same build commands, then point QEMU at the extracted guest libraries.

```sh
python3 scripts/qemu-smoke.py armv7-unknown-linux-gnueabihf --sysroot "$cross_root/usr/arm-linux-gnueabihf"
python3 scripts/qemu-smoke.py aarch64-unknown-linux-gnu --sysroot "$cross_root/usr/aarch64-linux-gnu"
```
