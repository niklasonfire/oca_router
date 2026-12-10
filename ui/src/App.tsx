import { useEffect, useMemo, useState } from "preact/hooks";
import { ControlApiError, type ControlRequest, type ProxyDevice, listProxyDevices, sameOrigin } from "./control-api";

type Overview =
  | { kind: "loading" }
  | { kind: "failed"; message: string; needsToken: boolean }
  | { kind: "ready"; devices: ProxyDevice[] };

export function App({ request }: { request?: ControlRequest }) {
  const [token, setToken] = useState("");
  const controlRequest = useMemo<ControlRequest>(() => request ?? ((path, init) => {
    const headers = new Headers(init?.headers);
    if (token) headers.set("Authorization", `Bearer ${token}`);
    return sameOrigin(path, { ...init, headers });
  }), [request, token]);
  const [overview, setOverview] = useState<Overview>({ kind: "loading" });
  const [revision, setRevision] = useState(0);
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
          <button type="button" disabled={overview.kind === "loading"} onClick={() => setRevision((n) => n + 1)}>
            Refresh
          </button>
        </div>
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
        {overview.kind === "ready" && overview.devices.length > 0 && <DeviceTable devices={overview.devices} />}
      </main>
    </>
  );
}

function DeviceTable({ devices }: { devices: ProxyDevice[] }) {
  return (
    <div class="table-wrap" role="region" aria-label="Configured devices" tabIndex={0}>
      <table>
        <colgroup span={3} />
        <colgroup span={3} />
        <thead>
          <tr class="column-groups">
            <th scope="colgroup" colSpan={3}>Native Device</th>
            <th scope="colgroup" colSpan={3}>Proxy Device</th>
          </tr>
          <tr>
            <th scope="col">MAC address</th>
            <th scope="col">Device Profile</th>
            <th scope="col">Reachability</th>
            <th scope="col">Name</th>
            <th scope="col">Presentation</th>
            <th scope="col">OCP.1 port</th>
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
