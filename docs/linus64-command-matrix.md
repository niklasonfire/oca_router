# LINUS6.4 command matrix

The inventory covers the 42 LINUS6.4 commands in CODA LINUS Control 2.9.7. Two V908 bridge commands are excluded. Firmware 4.20 is the hardware acceptance baseline. The loopback Native Simulator has synthetic wire fixtures for all 42 applicable commands. The Proxy Device uses the executable OCA stack at `3a4564ec77bf201ad834112c01eab4bd5f99c60f`. [CODA protocol reference](https://linus-control-docs.pages.dev/third_party_linus64), [CODA downloads](https://codaaudio.com/CAD/downloads.html), [LINUS6.4 product specifications](https://codaaudio.com/electronics/linus6-4/)

Each role path below resolves in the LINUS6.4 profile. Substitute 1 through 4 for `{channel}`. A block denotes the sensors listed under that block. Several commands are used together for a complete operation, such as enumerating snapshots, computing the all-channel mute state, or confirming a recall.

| Native command | OCA role paths | Native fields and behavior |
| --- | --- | --- |
| `get_device_info` | `Identity` | `hw_addr`, `model`, `ip_addr`, `ip_mask` and available `serial`, `sw_version`, `hw_version`, `desc` |
| `set_ip_static` | `Apply Static IPv4` | Request `ip_address` plus `netmask`. Example ACK reports the old settings. |
| `set_snapshot` | `Snapshots/Recall` | `path` is an exact, padded folder/file string. Unknown paths can return `Error`. |
| `get_snapshot_folders` | `Snapshots/Catalogue` | `folders` list |
| `get_snapshot_files` | `Snapshots/Catalogue` | Request `folder`, reply `files`. Preserve spaces. |
| `get_snapshot_last_loaded` | `Snapshots/Last Loaded Path`, `Snapshots/Running State Conforms`, `Snapshots/Recall` | `snapshot_last_loaded` plus `conform running state` |
| `set_mute_all` | `Mute All Channels`, `All Channel Mute State`, `Channel {channel}/Mute` | Request `enable`, ACK `mute`. Affects all four independent outputs. |
| `set_channel_mute` | `Channel {channel}/Mute`, `All Channel Mute State` | `channel`, request `enable`, ACK `mute` |
| `get_channel_mute` | `Channel {channel}/Mute`, `All Channel Mute State` | `channel`, reply `mute` |
| `set_channel_gain` | `Channel {channel}/Gain` | `channel`, request/ACK `gain` in dB |
| `get_channel_gain` | `Channel {channel}/Gain` | `channel`, reply `gain` in dB |
| `set_channel_gain_down` | `Channel {channel}/Adjust Gain`, `Channel {channel}/Gain` | `channel`, dB `step`, ACK `step` and resulting `gain` |
| `set_channel_gain_up` | `Channel {channel}/Adjust Gain`, `Channel {channel}/Gain` | `channel`, dB `step`, ACK `step` and resulting `gain` |
| `set_channel_delay` | `Channel {channel}/Delay` | `channel`, request/ACK `delay` in ms |
| `get_channel_delay` | `Channel {channel}/Delay` | `channel`, reply `delay` in ms |
| `set_fall_back_enabled` | `Fallback Enable` | Request `enable`, ACK `enabled` |
| `get_fall_back_enabled` | `Fallback Enable` | Reply `fall_back_enabled` |
| `get_fall_back_active` | `Fallback Active` | Boolean `fall_back_active` |
| `get_fall_back_time` | `Fallback Time` | Numeric `fall_back_time`. The table gives no unit. |
| `set_fall_back_revert_to_primary_source` | `Select Primary Source` | Explicit action, status ACK |
| `set_fall_back_revert_to_secondary_source` | `Select Secondary Source` | Explicit action, status ACK |
| `set_standby` | `Standby` | Request `enable`, ACK `standby` |
| `get_standby` | `Standby` | Reply `standby` |
| `set_group_clear` | `Clear Group` | Explicit action, status ACK |
| `set_identify` | `Identify` | `enable`, `time` in seconds, ACK `identify` |
| `get_bridge_mode_12` | `Bridge 1-2 Active` | Boolean `bridge_mode_12` |
| `get_bridge_mode_34` | `Bridge 3-4 Active` | Boolean `bridge_mode_34` |
| `get_bridge_mode_56` | Excluded (V908 only) | V908-only Boolean `bridge_mode_56` |
| `get_bridge_mode_78` | Excluded (V908 only) | V908-only Boolean `bridge_mode_78` |
| `set_pilot_freq` | `Pilot Detector/Frequency` | Request/ACK `freq` in Hz. The heading drops the initial `s`. |
| `get_pilot_freq` | `Pilot Detector/Frequency` | Reply `pilot_freq` in Hz |
| `set_pilot_threshold` | `Pilot Detector/Threshold dBFS` | Request/ACK `threshold` in dBFS |
| `get_pilot_threshold` | `Pilot Detector/Threshold dBFS` | Reply `pilot_threshold` in dBFS |
| `set_pilot_timer_edge_down` | `Pilot Detector/Off Time` | Request/ACK `time` in ms |
| `get_pilot_timer_edge_down` | `Pilot Detector/Off Time` | Reply `pilot_timer_edge_down` in ms |
| `set_pilot_timer_edge_up` | `Pilot Detector/On Time` | Request/ACK `time` in ms |
| `get_pilot_timer_edge_up` | `Pilot Detector/On Time` | Reply `pilot_timer_edge_up` in ms |
| `set_pilot_source` | `Pilot Source`, `Pilot Detector/Select Dante Source` | Request/ACK `source`. See input IDs below. |
| `get_pilot_source` | `Pilot Source`, `Pilot Detector/Source ID`, `Pilot Detector/Select Dante Source` | Reply `pilot_source` |
| `set_channel_impedance_points_list` | `Channel {channel}/Impedance Points` | `channel`, `impedance_points_list` with `freq`, `max`, `min`, `level` (volts) |
| `get_channel_impedance_points_list` | `Channel {channel}/Impedance Points` | `channel`, reply `impedance_points_list` |
| `set_channel_sine_impedance_measurement_enable` | `Channel {channel}/Sine Impedance Measurement` | `channel`, request/ACK `enable` |
| `get_channel_sine_impedance_measurement_enable` | `Channel {channel}/Sine Impedance Measurement` | `channel`, reply `impedance_sine_measurement_enable` |
| `get_readback` | `Telemetry`, `Channel {channel}/Telemetry`, `Pilot Detector/Select Dante Source` | One aggregate object of optional numeric, Boolean and text fields |

## Settings, actions and readings

| Role path | Class and wire value |
| --- | --- |
| `Channel {channel}/Gain` | `OcaGain` in dB. The range is −99 to +15 dB, rounded to a tenth of a dB. |
| `Channel {channel}/Mute` | `OcaMute` with the standard muted/unmuted enum. |
| `All Channel Mute State` | `OcaStringSensor` yielding `Muted`, `Unmuted` or `Mixed`. |
| `Channel {channel}/Delay` | `OcaDelay` from 0 to 0.250 s (0–250 ms native on V4.8). |
| `Standby` | `OcaSwitch` with Operating and Standby. |
| `Fallback Enable`, `Channel {channel}/Sine Impedance Measurement` | `OcaSwitch` with Disabled and Enabled. Start sine excitation only through deliberate operator input. |
| `Fallback Active`, `Bridge 1-2 Active`, `Bridge 3-4 Active` | `OcaBooleanSensor`. |
| `Fallback Time` | `OcaFloat32Sensor` in native units. The manual does not define the unit. |
| `Pilot Source` | `OcaSwitch` with Analog 1–4 and LiNET 1–8. The one-based OCA position 5 maps to native ID 101. |
| `Pilot Detector/Frequency` | `OcaFrequencyActuator` from 0 to 96000 Hz. |
| `Pilot Detector/Threshold dBFS` | `OcaFloat32Actuator` from −144 to +12 dBFS. |
| `Pilot Detector/On Time`, `Pilot Detector/Off Time` | `OcaDelay` from 0 to 65.536 seconds. The Adapter drops fractional milliseconds before writing. |
| `Pilot Detector/Source ID` | `OcaFloat32Sensor` with native ID 1–4, 101–108 or 301–308. Use this sensor while Dante is selected. |
| `Channel {channel}/Impedance Points` | `OcaJsonActuator` with an array of `{freq, min, max, level}` number objects. The native `level` is in volts. A Set replaces the complete list. An empty array clears it. Frequency must be positive, the bounds must be nonnegative and ordered, and level must be nonnegative. |
| `Snapshots/Catalogue` | `OcaJsonSensor` with `{"folders":[{"folder":"17","files":["17 Delay Rack          "]}]}`. The actual result includes every reported folder and its files. Join the folder and file with `/` and retain the original padding. |
| `Snapshots/Last Loaded Path`, `Snapshots/Running State Conforms` | `OcaStringSensor` and `OcaBooleanSensor` from the last-loaded reply. |
| `Identity` | `OcaStringSensor` leaves for MAC Address, Model, Serial Number, Hardware Version, Software Version, Device Description, IPv4 Address and IPv4 Netmask. The Device Manager keeps the MAC as its stable serial identity. |

The JSON value classes use an OcaString with a 4,096-byte UTF-8 limit. Set the value of each action through its `OcaJsonActuator` role. The matching Get returns the last confirmed request for that role since Gateway startup, or JSON `null` before the first success. Every valid Set is an invocation, including identical requests. The Gateway keeps action history in memory and starts with an empty history after restart. Actions are never sent during setup, polling or Get. Successful snapshot recall confirms the exact last-loaded path, invalidates affected values and schedules fresh state reads. Confirmed edits refresh `Snapshots/Running State Conforms` from the amplifier and publish changes to subscribers. A rejected edit leaves the known conformance reading intact. An omitted or malformed snapshot field is unavailable independently of the other field. A vendor error supplies neither reading.

| Action role | Request schema |
| --- | --- |
| `Mute All Channels` | `{"enabled":true}` with a Boolean. |
| `Channel {channel}/Adjust Gain` | `{"delta_db":-1.5}` with a signed numeric change that rounds to at least 0.1 dB in magnitude. |
| `Snapshots/Recall` | `{"path":"17/17 Delay Rack          "}` using the exact catalogue path. |
| `Identify` | `{"enabled":true,"duration_seconds":3}` with a Boolean and a duration. When enabled the duration must be positive. |
| `Select Primary Source`, `Select Secondary Source`, `Clear Group` | `{}`. |
| `Pilot Detector/Select Dante Source` | `{"input":8}` with an integer from 1 to 8. The Gateway requires a current Dante selection, a Dante lock, or an active Dante input before sending the SET. |
| `Apply Static IPv4` | `{"address":"192.168.1.40","netmask":"255.255.255.0"}`. Uses the same reservations, same-MAC destination verification and atomic save as `ocagw device set-ip-static`. Repeating a verified address and mask rechecks the destination and saves it without resending the SET. |

The Control API takes scalar input or a structured `value` in the PUT body. The CLI accepts the same scalar or a shell-quoted JSON object or array. Live generic numeric and Boolean values appear as `{"number":...}` and `{"boolean":...}`. A structured value appears as `{"json":...}`. Strings appear directly. Gain, Mute and Switch keep their existing representations.

The pinned stack advertises standard ClassIDs `1.1.1.8` for `OcaFrequencyActuator` and `1.1.2.1.12` for `OcaStringSensor`. Stock AES70.js 2.0.23 resolves both during tree discovery. [Stack device YAML reference](https://github.com/niklasonfire/oca_rust_opus/blob/3a4564ec77bf201ad834112c01eab4bd5f99c60f/docs/device-yaml.md)

### Measured ranges on LINUS6.4 V4.8

The [native range report](acceptance/reports/2026-12-14-coda-linus64-linus64-41d8b8c-v4.8-ranges.yaml)
records the channel and Pilot Detector probes. Channel 2 accepted 250 ms and
rejected 250.001 ms. It accepted +15 dB and rejected +15.1 dB. Use those
channel limits for this profile. The [LINUS Control manual, §§6.2.1–6.2.2](https://linus-control-docs.pages.dev/operation_manual)
describes relative group adjustments and does not establish these channel limits.

The pilot ranges above are Gateway operating windows bounded by tested values.
The [protocol sections on pilot frequency, threshold and timers](https://linus-control-docs.pages.dev/third_party_linus64#get_pilot_freq)
give units without DSP limits. V4.8 stored even negative frequencies and
times. A matching GET only verifies storage. The Native Simulator enforces
the profile's writable ranges and mapped source IDs. Fallback Time is
read-only and returned 2. Its display scale remains provisional.

### Pilot Detector hardware verification

Pilot Detector settings and source selection are outside the required
LINUS6.4 hardware acceptance scope. CODA documents the pilot commands and
nominal source IDs in its shared LINUS6.4 and V-Series protocol. The
manual leaves the meaning of source ID `0` and the valid IDs for each
hardware variant unspecified. [CODA protocol, `set_pilot_source` and `get_pilot_source`](https://linus-control-docs.pages.dev/third_party_linus64#set_pilot_source)

The LINUS6.4 V4.8 returned `OK` and read back all 30 tested IDs, including
values outside the documented ranges. These replies verify the stored
selector value. Physical input routing and pilot detection remain
unverified. [V4.8 hardware report](acceptance/reports/2026-12-11-coda-linus64-linus64-41d8b8c-v4.8.yaml)

## Readback sensors

One verified `get_readback` reply supplies the full telemetry sample. A change to a sampled value is published via OCA `PropertyChanged`. Optional or malformed fields are unavailable. A missing field clears its previous sample, and an OCA Get returns `DeviceError` until the field is provided again. The Control API reports the read error. An explicitly reported text value such as `Unknown` remains text. No engineering units are assigned to fields whose units CODA does not define in this manual.

| Native field | Role under `Channel {channel}/Telemetry` |
| --- | --- |
| `V{channel}` | Output Voltage |
| `I{channel}` | Output Current |
| `GRRMS{channel}` | RMS Gain Reduction |
| `GRPK{channel}` | Peak Gain Reduction |
| `GR1DYN{channel}` | Dynamics 1 Gain Reduction |
| `GR2DYN{channel}` | Dynamics 2 Gain Reduction |
| `GRAMP{channel}` | Amplifier Gain Reduction |
| `Z{channel}` | Load Impedance |
| `Zf{channel}` | Impedance Frequency |

Every channel telemetry leaf is an `OcaFloat32Sensor`. The top-level `Telemetry` block contains the following leaves.

| Native field | Role under `Telemetry` | Type |
| --- | --- | --- |
| `S1`–`S8` | Input 1 Level through Input 8 Level | Float32 |
| `AMPON` | Amplifier On | Boolean |
| `OVERTEMP` | Over Temperature | Boolean |
| `AVGLIM` | Average Limiter Active | Boolean |
| `TEMP` | Temperature | Float32 |
| `SMPS` | Power Supply Reading | Float32 |
| `SMPS_RAIL` | Power Supply Rail | Float32 |
| `SMPS_DCERR` | Power Supply DC Error | Boolean |
| `AES1LOCK`–`AES4LOCK` | AES Input 1 Lock through AES Input 4 Lock | Boolean |
| `AES1FS`–`AES4FS` | AES Input 1 Sample Rate through AES Input 4 Sample Rate | String |
| `DANTEACTIVE1`–`DANTEACTIVE4` | Dante Input 1 Active through Dante Input 4 Active | Boolean |
| `DANTELOCK` | Dante Lock | Boolean |
| `DANTEFS` | Dante Sample Rate | String |
| `ACTIVESOURCE` | Active Source | String |
| `PILOTLEVEL` | Pilot Level | Float32 |
| `PILOTPRESENT` | Pilot Present | Boolean |
| `GPI0`, `GPI1` | GPI 0, GPI 1 | Boolean |
| `RLY` | Relay State | Boolean |

The Gateway publishes finite display ranges for all LINUS6.4 Float32 sensors, including Fallback Time and Pilot Detector Source ID. These ranges are display metadata in the native values. The Adapter forwards the reading unchanged, including finite values outside the displayed range.

The [LINUS6.4 operator guide](user-guide.md#operate-a-coda-linus64) covers simulator limitations and the outstanding physical firmware 4.20 acceptance.
