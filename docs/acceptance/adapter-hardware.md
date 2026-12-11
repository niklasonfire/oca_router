# Adapter hardware acceptance

Each Adapter needs at least one passing run on a real Native Device from a
supported Device Profile. A run covers one physical model, Device Profile,
firmware version and Gateway build. Use the same procedure for a first
acceptance, a new model or firmware, and a regression check.

## Prepare a run

Copy the [report template](hardware-report-template.yaml). Record the actual
model and firmware from the unit, the Gateway commit, the host and Controller
versions, and the setup method. Record effective Adapter settings that affect
behavior. For example, an SQ run should include the selected firmware generation,
MIDI channel and verified fader law.

Set up the Native Device according to the [user guide](../user-guide.md). Use
an isolated test setup with sources silent and note the original values before
any write. For CODA, close LINUS Control before connecting the Gateway. Export
the Proxy Device tree, using the MAC or exact Proxy Device name as `device`.

```sh
ocagw --json device show "$device" > proxy-tree.json
jq -r '.objects[] | select(.value != null or has("error")) | [.path, .class] | @tsv' proxy-tree.json
```

Use the export as the property inventory. It includes mapped properties with
read errors, so a failed read still gets a report entry. The Device Profile
changes the inventory automatically. Use the Adapter's instructions for allowed
values, expected rounding, feature prerequisites and commands outside the tree.
If setup fails, record the setup result and the error before proceeding. When
publishing evidence, redact credentials and equipment or network identifiers
that the tester wants to keep private.

## Run the common checks

| Check ID | Expected observation |
| --- | --- |
| `setup` | Scan or Endpoint setup selects the expected Device Profile. The Proxy Device is reachable and presents the expected identity and object tree. |
| `controller-connect` | An AES70 Controller connects to the advertised Proxy Device. Where DNS-SD is enabled, browse for `_oca._tcp` and compare the endpoint with `device list`. |
| `property-read` | The Controller reads the value expected at the Native Device. Check units, channel or destination and switch position as applicable. |
| `property-write` | The Controller changes a property and receives a confirmed result. An independent observation on the Native Device verifies the applied value and target. Use distinguishable states on neighboring channels or destinations to catch misrouting. |
| `native-change` | A change on the Native Device reaches the subscribed Controller on the matching property without a manual refresh. Record the observed update time and the configured poll interval if applicable. |
| `offline-recovery` | While the Native Device is disconnected, a write fails. Once the device returns, the existing Proxy Device observes a fresh value from it. |
| `gateway-restart` | The same Proxy Device identity and port return after a Gateway restart, and a live read succeeds without setting up the device again. |

Start with one read and one write per property on small profiles. For repeated
structures on large profiles, describe the sampling in `coverage_notes` and
record the sampled role paths. Cover every distinct control or native mapping
and the first and last instances of each repeated group. Use `native-change`
for each control family that can be changed locally. Each property entry names
its exact `role_path`, such as
`Channel 4/Mute`. Use separate entries for different targets. Record the before,
requested, expected, observed and restored values for any property write.
Include evidence such as a front-panel observation, screenshot or redacted log.

## Add Adapter checks

| First run | Checks to add |
| --- | --- |
| `coda-legacy` / `LINUS14D` | Read and write Gain and Mute on all four channels. Confirm physical channel numbering with distinct values and record the Legacy read-back. Use the [v0.1 runbook](v0.1-hardware.md) for Pi 2 and native channel-numbering diagnostics. |
| `coda-linus64` / `LINUS6.4` | Use Endpoint setup. Start with firmware `4.20` if available and record the installed version. Check Gain and Mute on all outputs. Check Standby and Fallback Enable in both positions. Read the Sine Impedance Measurement enable state on every output. Schedule the enable write as an additional check on a fixture prepared for intentional output excitation. |

Give extra checks stable IDs. For the LINUS6.4, use a separate check for the
static IPv4 move on an isolated network with a verified free address and a way
to restore the original settings. Use the [LINUS6.4 command matrix](../linus64-command-matrix.md)
to select any additional Native command tests and record those under their own
IDs. For Fallback Enable, a property pass verifies the enable state. Actual
failover needs its own check with suitable inputs.

Treat Pilot Detector settings and Pilot Source selection as additional
LINUS6.4 checks. A source read-back verifies the selector value. Physical
routing requires an independent observation with a known input signal.
[Pilot Detector hardware verification](../linus64-command-matrix.md#pilot-detector-hardware-verification)

## Record results for GitHub

Submit completed YAML reports by pull request under `docs/acceptance/reports/`,
with a file name such as `<date>-<adapter>-<model>-<gateway-short-sha>.yaml`.
Mark each planned check as `required` or `additional` before the run. Each row
uses one of these results.

| Result | Meaning |
| --- | --- |
| `pass` | Expected behavior observed on hardware and documented. |
| `fail` | Behavior differed from the expectation. Add the observation and a reproducible sequence or issue link. |
| `blocked` | The test could not be completed. Record the prerequisite or failure that prevented it. |
| `not_run` | The test was deferred or has yet to be run. Record the reason when submitting a partial run. |
| `not_applicable` | The check does not apply to the model or setup. Record why. |

For the first hardware acceptance, the common checks and selected Adapter
checks form the required scope. Conditional features that need a separate
fixture can be `additional`. A passing run has evidence for every `pass`, a
`pass` for each applicable required check, and a reason for each
`not_applicable`. A required `fail` makes the overall run fail. Otherwise a
required `blocked` or `not_run` makes it incomplete. Additional checks keep
their own results. Keep partial runs and failures as evidence for follow-up.

A future GitHub job can read the YAML reports and render rows keyed by Adapter,
physical model, Device Profile, firmware, effective settings and Gateway commit.
Link each row to its report and display the result of individual checks alongside
the overall status. Keep separate runs available when the same combination is
retested. Combinations with no report display `Untested`.
