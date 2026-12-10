import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "preact/hooks";
import type { GatewayIdentity } from "./gateway-servers";

type StartupOptions = {
  config_dir: string;
  port: number;
  expose_lan: boolean;
  scan_targets: string[];
  log_native_queue: boolean;
  log_proxy_startup: boolean;
  linus64_scan_subnet?: string | null;
  linus64_scan_supported?: boolean;
};

export type SessionInfo = {
  id: number;
  address: string;
  controlAddress: string | null;
  managed: boolean;
  managerStatus: {
    status: "running" | "stopped" | "unavailable";
    instance?: string | null;
    settings?: StartupOptions;
    identity?: GatewayIdentity;
  } | null;
  error: string | null;
};

type Action = "status" | "start" | "stop" | "restart";
type Confirmation = {
  action: "stop" | "restart";
  options?: Record<string, unknown>;
};

export function ManagementPanel({ selection, pending, onAction }: {
  selection: SessionInfo;
  pending: boolean;
  onAction: (action: Action, options?: Record<string, unknown>) => void;
}) {
  const [settings, setSettings] = useState<StartupOptions>();
  const [settingsError, setSettingsError] = useState("");
  const [confirmation, setConfirmation] = useState<Confirmation>();
  const active = selection.managerStatus?.status;
  const running = active === "running";
  const instance = selection.managerStatus?.instance;

  useEffect(() => {
    let current = true;
    setConfirmation(undefined);
    setSettings(undefined);
    setSettingsError("");
    const currentSettings = selection.managerStatus?.settings;
    if (running && currentSettings) {
      setSettings(currentSettings);
    } else {
      invoke<StartupOptions>("management_settings", { id: selection.id }).then(
        (result) => { if (current) setSettings(result); },
        (reason: unknown) => { if (current) setSettingsError(String(reason)); },
      );
    }
    return () => { current = false; };
  }, [selection.id]);

  return (
    <section class="gateway-management" aria-label="Gateway daemon">
      <h2>Gateway daemon</h2>
      <p role="status">{pending
        ? "Checking Gateway readiness…"
        : running
          ? selection.controlAddress
            ? `Running · Control API ready at ${selection.controlAddress}`
            : "Running · Control API unavailable from FOH"
          : active === "stopped"
            ? "Stopped · Management service is available"
            : "Gateway state unavailable"}</p>
      {selection.error && <p role="alert">{selection.error}</p>}
      <form key={selection.id} onSubmit={(event) => {
        event.preventDefault();
        if (pending) return;
        const options = settings ? editedOptions(settings, new FormData(event.currentTarget)) : {};
        if (running) {
          setConfirmation({ action: "restart", options });
        } else {
          onAction("start", options);
        }
      }}>
        <details>
          <summary>Startup options</summary>
          {settings && (
            <fieldset disabled={pending || Boolean(confirmation)}>
              <label>Configuration directory <input name="config_dir" defaultValue={settings.config_dir} required /></label>
              <label>Control API port <input name="port" type="number" min="0" max="65535" defaultValue={settings.port} required /></label>
              <label><input name="expose_lan" type="checkbox" defaultChecked={settings.expose_lan} /> Enable Control API LAN access</label>
              <label>CODA Legacy Scan targets <input name="scan_targets" defaultValue={settings.scan_targets.join(", ")} /></label>
              <label><input name="log_native_queue" type="checkbox" defaultChecked={settings.log_native_queue} /> Log Native Device transactions</label>
              <label><input name="log_proxy_startup" type="checkbox" defaultChecked={settings.log_proxy_startup} /> Log Proxy Device startup</label>
              {settings.linus64_scan_supported && (
                <label>LINUS6.4 Scan subnet <input name="linus64_scan_subnet" defaultValue={settings.linus64_scan_subnet ?? ""} /></label>
              )}
              <label><input name="save_defaults" type="checkbox" /> Save for future starts</label>
            </fieldset>
          )}
          {settingsError && <p role="alert">{settingsError}</p>}
          {!settings && !settingsError && <p role="status">Loading startup options…</p>}
        </details>
        <div class="gateway-actions">
          <button type="button" disabled={pending || Boolean(confirmation)} onClick={() => onAction("status")}>Check status</button>
          {(running || active === "stopped") && <button type="submit" disabled={pending || Boolean(confirmation) || (running && !instance)}>{running ? "Restart Gateway" : "Start Gateway"}</button>}
          {running && <button type="button" disabled={pending || Boolean(confirmation) || !instance} onClick={() => setConfirmation({ action: "stop" })}>Stop Gateway</button>}
        </div>
      </form>
      {confirmation && (
        <div class="gateway-confirm" role="alert">
          <p>{confirmation.action === "stop" ? "Stop the Gateway?" : "Restart the Gateway with these startup options?"} Active Controller connections will be interrupted.</p>
          <button type="button" onClick={() => setConfirmation(undefined)}>Cancel</button>
          <button type="button" onClick={() => {
            const { action, options } = confirmation;
            setConfirmation(undefined);
            onAction(action, { ...options, confirmed: true, expected_instance: instance });
          }}>{confirmation.action === "stop" ? "Confirm stop" : "Confirm restart"}</button>
        </div>
      )}
    </section>
  );
}

function editedOptions(settings: StartupOptions, fields: FormData) {
  const scanTargets = String(fields.get("scan_targets") ?? "")
    .split(",").map((target) => target.trim()).filter(Boolean);
  const updated = {
    config_dir: String(fields.get("config_dir")).trim(),
    port: Number(fields.get("port")),
    expose_lan: fields.has("expose_lan"),
    scan_targets: scanTargets,
    log_native_queue: fields.has("log_native_queue"),
    log_proxy_startup: fields.has("log_proxy_startup"),
    linus64_scan_subnet: fields.has("linus64_scan_subnet")
      ? String(fields.get("linus64_scan_subnet")).trim()
      : settings.linus64_scan_subnet,
  };
  return {
    ...Object.fromEntries(Object.entries(updated).filter(([key, value]) =>
      JSON.stringify(value) !== JSON.stringify(settings[key as keyof StartupOptions]),
    )),
    save_defaults: fields.has("save_defaults"),
  };
}
