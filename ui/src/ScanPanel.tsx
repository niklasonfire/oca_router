import { useState } from "preact/hooks";
import {
  type ControlRequest,
  type ProxyDevice,
  type ScanCandidate,
  addProxyByMac,
  scanNativeDevices,
} from "./control-api";

type Scan =
  | { kind: "idle" }
  | { kind: "scanning" }
  | { kind: "failed"; message: string }
  | { kind: "complete"; candidates: ScanCandidate[] };

type SetupResult =
  | { kind: "pending" }
  | { kind: "success" }
  | { kind: "failure"; message: string };

function eligibility(candidate: ScanCandidate, configured: Set<string>) {
  switch (candidate.status) {
    case "not_controllable": return "Not controllable";
    case "no_device_profile": return "No Device Profile";
    case "controllable": return configured.has(candidate.mac) ? "Already configured" : "Can be set up";
  }
}

function setupMessage(result: SetupResult | undefined) {
  switch (result?.kind) {
    case "pending": return "Setting up…";
    case "success": return "Setup complete";
    case "failure": return `Setup failed. ${result.message}`;
    default: return "";
  }
}

export function ScanPanel({
  request,
  devices,
  onSetupComplete,
}: {
  request: ControlRequest;
  devices: ProxyDevice[] | undefined;
  onSetupComplete: () => void;
}) {
  const [scan, setScan] = useState<Scan>({ kind: "idle" });
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [results, setResults] = useState<Map<string, SetupResult>>(new Map());
  const [settingUp, setSettingUp] = useState(false);
  const configured = new Set(devices?.map((device) => device.mac));
  const candidates = scan.kind === "complete" ? scan.candidates : [];
  const eligible = (candidate: ScanCandidate) => candidate.status === "controllable"
    && !configured.has(candidate.mac)
    && results.get(candidate.mac)?.kind !== "success";
  const selectedCandidates = candidates.filter((candidate) => selected.has(candidate.mac) && eligible(candidate));

  async function runScan() {
    setScan({ kind: "scanning" });
    setSelected(new Set());
    setResults(new Map());
    try {
      setScan({ kind: "complete", candidates: await scanNativeDevices(request) });
    } catch (error) {
      setScan({ kind: "failed", message: error instanceof Error ? error.message : String(error) });
    }
  }

  function select(mac: string, checked: boolean) {
    setSelected((previous) => {
      const next = new Set(previous);
      if (checked) next.add(mac);
      else next.delete(mac);
      return next;
    });
  }

  async function setUpSelected() {
    setSettingUp(true);
    setSelected(new Set());
    for (const candidate of selectedCandidates) {
      const mac = candidate.mac;
      setResults((previous) => new Map(previous).set(mac, { kind: "pending" }));
      try {
        const proxy = await addProxyByMac(request, mac);
        const result: SetupResult = proxy.error
          ? { kind: "failure", message: proxy.error }
          : { kind: "success" };
        setResults((previous) => new Map(previous).set(mac, result));
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        setResults((previous) => new Map(previous).set(mac, { kind: "failure", message }));
      }
    }
    onSetupComplete();
    setSettingUp(false);
  }

  return (
    <section class="device-tools" aria-labelledby="scan-heading">
      <div class="section-heading">
        <h2 id="scan-heading">Find Native Devices</h2>
        <button type="button" disabled={!devices || scan.kind === "scanning" || settingUp} onClick={runScan}>
          Scan
        </button>
      </div>
      {scan.kind === "scanning" && <p role="status">Scanning for Native Devices…</p>}
      {scan.kind === "failed" && <p role="alert">{scan.message}</p>}
      {scan.kind === "complete" && candidates.length === 0 && <p role="status">No Native Devices found</p>}
      {candidates.length > 0 && (
        <>
          <div class="table-wrap scan-results" role="region" aria-label="Scan results" tabIndex={0}>
            <table>
              <thead>
                <tr>
                  <th scope="col">Select</th>
                  <th scope="col">Model</th>
                  <th scope="col">MAC address</th>
                  <th scope="col">Address</th>
                  <th scope="col">Status</th>
                  <th scope="col">Setup result</th>
                </tr>
              </thead>
              <tbody>
                {candidates.map((candidate) => (
                  <tr key={candidate.mac}>
                    <td>{eligible(candidate) && (
                      <input
                        type="checkbox"
                        aria-label={`Select ${candidate.model}, ${candidate.mac}`}
                        checked={selected.has(candidate.mac)}
                        disabled={!devices || settingUp}
                        onChange={(event) => select(candidate.mac, event.currentTarget.checked)}
                      />
                    )}</td>
                    <th scope="row">{candidate.model}</th>
                    <td class="numeric">{candidate.mac}</td>
                    <td>{candidate.address}</td>
                    <td>
                      {configured.has(candidate.mac) && candidate.status !== "controllable" && "Already configured. "}
                      {eligibility(candidate, configured)}
                    </td>
                    <td aria-live="polite">{setupMessage(results.get(candidate.mac))}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div class="tool-actions">
            <button type="button" disabled={!devices || settingUp || selectedCandidates.length === 0} onClick={setUpSelected}>
              Set up selected
            </button>
          </div>
        </>
      )}
    </section>
  );
}
