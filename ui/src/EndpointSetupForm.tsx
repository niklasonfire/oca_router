import type { TargetedSubmitEvent } from "preact";
import { useState } from "preact/hooks";
import { type ControlRequest, type ProxyDevice, addProxyByEndpoint } from "./control-api";

const adapters = [
  { id: "coda-legacy", name: "CODA Legacy", port: 3000, profiles: ["LINUS14", "LINUS14D", "LINUS12C", "LINUS10-C", "LINUS5-C"] },
  { id: "coda-linus64", name: "CODA LINUS6.4", port: 6791, profiles: ["LINUS6.4"] },
  { id: "allenheath-sq", name: "Allen & Heath SQ", port: 51325, profiles: ["SQ", "SQ+"] },
] as const;

type Result =
  | { kind: "idle" }
  | { kind: "setting-up" }
  | { kind: "error"; message: string }
  | { kind: "success"; device: ProxyDevice };

export function EndpointSetupForm({
  request,
  ready,
  onSetupComplete,
}: {
  request: ControlRequest;
  ready: boolean;
  onSetupComplete: () => void;
}) {
  const [adapter, setAdapter] = useState<(typeof adapters)[number]>(adapters[0]);
  const [profile, setProfile] = useState("");
  const [result, setResult] = useState<Result>({ kind: "idle" });
  const isSq = adapter.id === "allenheath-sq";

  async function submit(event: TargetedSubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const endpoint = String(fields.get("endpoint")).trim();
    if (!endpoint) {
      setResult({ kind: "error", message: "Enter the Native Device’s Endpoint." });
      return;
    }
    const name = String(fields.get("name")).trim();
    const settings: Record<string, string | number> = {};
    if (isSq) {
      settings.midi_channel = Number(fields.get("midi_channel"));
      if (profile === "SQ") {
        const firmware = fields.get("firmware");
        if (typeof firmware === "string" && firmware) settings.firmware = firmware;
      }
    }
    setResult({ kind: "setting-up" });
    try {
      const device = await addProxyByEndpoint(request, {
        adapter: adapter.id,
        endpoint,
        profile: profile || undefined,
        name: name || undefined,
        settings,
      });
      setResult({ kind: "success", device });
      onSetupComplete();
    } catch (error) {
      setResult({ kind: "error", message: error instanceof Error ? error.message : String(error) });
    }
  }

  return (
    <section class="device-tools endpoint-setup">
      <details>
        <summary id="endpoint-heading">Set up by Endpoint</summary>
        <form aria-labelledby="endpoint-heading" onSubmit={submit}>
          <fieldset disabled={!ready || result.kind === "setting-up"}>
            <div class="setup-fields">
              <label>
                Adapter
                <select name="adapter" value={adapter.id} onChange={(event) => {
                  const next = adapters.find((choice) => choice.id === event.currentTarget.value);
                  if (next) setAdapter(next);
                  setProfile("");
                }}>
                  {adapters.map((choice) => <option key={choice.id} value={choice.id}>{choice.name}</option>)}
                </select>
              </label>
              <label>
                Endpoint
                <input name="endpoint" placeholder={`192.0.2.10:${adapter.port}`} autoComplete="off" required />
                <small>Host or host:port. The default port is {adapter.port}.</small>
              </label>
              <label>
                Device Profile
                <select name="profile" value={profile} required={isSq} onChange={(event) => setProfile(event.currentTarget.value)}>
                  <option value="">{isSq ? "Choose a Device Profile" : "Automatic from reported model"}</option>
                  {adapter.profiles.map((id) => <option key={id} value={id}>{id}</option>)}
                </select>
              </label>
              <label>
                Proxy Device name (optional)
                <input name="name" />
              </label>
              {isSq && (
                <label>
                  MIDI channel
                  <input name="midi_channel" type="number" min={1} max={16} step={1} defaultValue={1} required />
                </label>
              )}
              {isSq && profile === "SQ" && (
                <label>
                  SQ firmware
                  <select name="firmware">
                    <option value="">Unspecified (Gateway assumes 1.5)</option>
                    <option value="1.5">1.5</option>
                    <option value="1.6">1.6</option>
                  </select>
                </label>
              )}
            </div>
            {isSq && (
              <p class="setup-note">
                Use SQ for SQ-5, SQ-6, or SQ-7 on firmware 1.5 or 1.6. Use SQ+ for SQ5+, SQ6+, or SQ7+ on
                firmware 2.x. The Adapter cannot verify this choice, the fader law, or the MIDI channel.
                Set the mixer’s NRPN Fader Law to Linear Taper and use the mixer’s configured MIDI channel.
              </p>
            )}
            <div class="tool-actions">
              <button type="submit">{result.kind === "setting-up" ? "Setting up…" : "Set up Native Device"}</button>
            </div>
          </fieldset>
          {result.kind === "error" && <p role="alert">Setup failed. {result.message}</p>}
          {result.kind === "success" && (
            <p role="status">
              Setup complete for {result.device.name} ({result.device.mac}).
              {result.device.profile_warning && ` ${result.device.profile_warning}`}
            </p>
          )}
        </form>
      </details>
    </section>
  );
}
