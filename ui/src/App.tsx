import { useEffect, useMemo, useState } from "preact/hooks";
import { ControlApiError, type ControlRequest, type ProxyDevice, listProxyDevices, removeProxyDevice, sameOrigin } from "./control-api";

import { EndpointSetupForm } from "./EndpointSetupForm";
import { ScanPanel } from "./ScanPanel";

type Overview =
  | { kind: "loading" }
  | { kind: "failed"; message: string; needsToken: boolean }
  | { kind: "ready"; devices: ProxyDevice[] };

type Removal =
  | { kind: "idle" }
  | { kind: "confirm" | "pending"; device: ProxyDevice }
  | { kind: "success"; device: ProxyDevice }
  | { kind: "failure"; device: ProxyDevice; reason: string };

function identify(device: ProxyDevice) {
  return `${device.name} (${device.mac})`;
}

export function App({ request }: { request?: ControlRequest }) {
  const [token, setToken] = useState("");
  const controlRequest = useMemo<ControlRequest>(() => request ?? ((path, init) => {
    const headers = new Headers(init?.headers);
    if (token) headers.set("Authorization", `Bearer ${token}`);
    return sameOrigin(path, { ...init, headers });
  }), [request, token]);
  const [overview, setOverview] = useState<Overview>({ kind: "loading" });
  const [revision, setRevision] = useState(0);
  const [removal, setRemoval] = useState<Removal>({ kind: "idle" });

  const refresh = () => setRevision((n) => n + 1);

  const managementUrl = localManagementUrl(window.location);

  useEffect(() => {
    const controller = new AbortController();
    setOverview({ kind: "loading" });
    listProxyDevices(controlRequest, controller.signal).then(
      (devices) => {
        if (!controller.signal.aborted) setOverview({ kind: "ready", devices });
      },
      (error: unknown) => {
        if (!controller.signal.aborted) {
          setOverview({
            kind: "failed",
            message: error instanceof Error ? error.message : String(error),
            needsToken: !request && error instanceof ControlApiError && error.status === 401,
          });
        }
      },
    );
    return () => controller.abort();
  }, [controlRequest, request, revision]);

  async function remove(device: ProxyDevice) {
    setRemoval({ kind: "pending", device });
    try {
      await removeProxyDevice(controlRequest, device.mac);
      setRemoval({ kind: "success", device });
      refresh();
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      setRemoval({ kind: "failure", device, reason });
    }
  }


  return (
    <>
      <header class="masthead">
        <div class="masthead-inner">
          <span class="brand-mark" aria-hidden="true"><i /><i /><i /></span>
          <span>OCA Router</span>
          {managementUrl && <a class="gateway-management" href={managementUrl}>Gateway lifecycle</a>}
        </div>
      </header>
      <main>
        <div class="overview-heading">
          <h1>Device overview</h1>
          <button type="button" disabled={overview.kind === "loading"} onClick={refresh}>
            Refresh
          </button>
        </div>
        {removal.kind === "success" && <p class="notice" role="status">Removed {identify(removal.device)}.</p>}
        {removal.kind === "failure" && (
          <p class="notice" role="alert">Could not remove {identify(removal.device)}. {removal.reason}</p>
        )}
        {overview.kind === "loading" && <p class="notice" role="status">Loading configured devices…</p>}
        {overview.kind === "failed" && (
          <section class="notice" role="alert">
            <h2>Could not load configured devices</h2>
            {overview.needsToken ? (
              <form class="gateway-token" onSubmit={(event) => {
                event.preventDefault();
                const field = new FormData(event.currentTarget).get("token");
                setToken(typeof field === "string" ? field.trim() : "");
                setRevision((n) => n + 1);
              }}>
                <p>Enter the Gateway token shown by <code>ocagw token show</code>.</p>
                <label for="gateway-token">Gateway token</label>
                <div>
                  <input id="gateway-token" name="token" type="password" autoComplete="off" required />
                  <button type="submit">Connect</button>
                </div>
              </form>
            ) : <p>{overview.message}</p>}
          </section>
        )}
        {overview.kind === "ready" && overview.devices.length === 0 && (
          <section class="notice" role="status">
            <h2>No Native Devices configured</h2>
            <p>Add a Native Device to the Gateway to see it and its Proxy Device here.</p>
          </section>
        )}
        {overview.kind === "ready" && overview.devices.length > 0 && (
          <DeviceTable
            devices={overview.devices}
            removal={removal}
            onChoose={(device) => setRemoval({ kind: "confirm", device })}
            onCancel={() => setRemoval({ kind: "idle" })}
            onRemove={remove}
          />
        )}
        <ScanPanel
          request={controlRequest}
          devices={overview.kind === "ready" ? overview.devices : undefined}
          onSetupComplete={refresh}
        />
        <EndpointSetupForm request={controlRequest} ready={overview.kind === "ready"} onSetupComplete={refresh} />
      </main>
    </>
  );
}

function DeviceTable({
  devices,
  removal,
  onChoose,
  onCancel,
  onRemove,
}: {
  devices: ProxyDevice[];
  removal: Removal;
  onChoose: (device: ProxyDevice) => void;
  onCancel: () => void;
  onRemove: (device: ProxyDevice) => void;
}) {
  return (
    <div class="table-wrap" role="region" aria-label="Configured devices" tabIndex={0}>
      <table>
        <colgroup span={3} />
        <colgroup span={4} />
        <thead>
          <tr class="column-groups">
            <th scope="colgroup" colSpan={3}>Native Device</th>
            <th scope="colgroup" colSpan={4}>Proxy Device</th>
          </tr>
          <tr>
            <th scope="col">MAC address</th>
            <th scope="col">Device Profile</th>
            <th scope="col">Reachability</th>
            <th scope="col">Name</th>
            <th scope="col">Presentation</th>
            <th scope="col">OCP.1 port</th>
            <th scope="col">Actions</th>
          </tr>
        </thead>
        <tbody>
          {devices.map((device) => (
            <tr key={device.mac}>
              <th scope="row" class="numeric">{device.mac}</th>
              <td>
                {device.device_profile}
                {device.profile_warning && <small class="device-note">{device.profile_warning}</small>}
              </td>
              <td>
                <span class={device.reachable ? "state good" : "state offline"}>
                  {device.reachable ? "Reachable" : "Offline"}
                </span>
              </td>
              <td>{device.name}</td>
              <td>
                <span class={device.error ? "state failed" : "state good"}>
                  {device.error ? "Not presented" : "Presented"}
                </span>
                {device.error && <small class="device-note">{device.error}</small>}
              </td>
              <td class="numeric">{device.port}</td>
              <td>
                {removal.kind === "confirm" && removal.device.mac === device.mac ? (
                  <div class="remove-confirmation">
                    <p>Remove {identify(device)}?</p>
                    <div class="remove-actions">
                      <button type="button" onClick={onCancel}>Cancel</button>
                      <button type="button" class="danger" onClick={() => onRemove(device)}>Confirm removal</button>
                    </div>
                  </div>
                ) : (
                  <button
                    type="button"
                    class="danger"
                    aria-label={`Remove ${identify(device)}`}
                    disabled={removal.kind === "pending"}
                    onClick={() => onChoose(device)}
                  >
                    {removal.kind === "pending" && removal.device.mac === device.mac ? "Removing…" : "Remove"}
                  </button>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function localManagementUrl(location: Location): string | undefined {
  if (!["127.0.0.1", "localhost", "[::1]"].includes(location.hostname)) return;
  const port = new URLSearchParams(location.search).get("manage");
  if (port && /^[0-9]{1,5}$/.test(port) && Number(port) > 0 && Number(port) <= 65535) {
    return `http://127.0.0.1:${Number(port)}/`;
  }
}
