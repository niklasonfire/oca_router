import { invoke } from "@tauri-apps/api/core";
import { render } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { App } from "../../src/App";
import type { ControlRequest } from "../../src/control-api";
import { ManagementPanel, type SessionInfo } from "./management";
import { GatewayServers, rememberServer } from "./gateway-servers";
import "../../src/style.css";
import "./style.css";

function controlRequest(id: number): ControlRequest {
  return async (path, init) => {
    init?.signal?.throwIfAborted();
    if (init?.body != null && typeof init.body !== "string") {
      throw new Error("The Control API expects a JSON request body.");
    }
    const response = await invoke<{ status: number; body: string }>("gateway_control", {
      id,
      method: init?.method ?? "GET",
      path,
      body: init?.body ?? null,
    });
    init?.signal?.throwIfAborted();
    return new Response(response.body || null, { status: response.status });
  };
}

function Desktop() {
  const [selection, setSelection] = useState<SessionInfo | null>();
  const [mode, setMode] = useState<"control" | "management">("control");
  const [targetAddress, setTargetAddress] = useState("");
  const [expectedIdentity, setExpectedIdentity] = useState<string>();
  const tokenInput = useRef<HTMLInputElement>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const selectionId = selection?.id;
  const request = useMemo(() => selectionId === undefined ? undefined : controlRequest(selectionId), [selectionId]);

  useEffect(() => {
    invoke<SessionInfo | null>("gateway_selection").then(setSelection, (reason: unknown) => {
      setError(String(reason));
      setSelection(null);
    });
  }, []);

  useEffect(() => {
    if (expectedIdentity) tokenInput.current?.focus();
  }, [expectedIdentity, targetAddress]);

  if (selection === undefined) return <p role="status">Opening OCA Router…</p>;

  if (selection) {
    return (
      <>
        <aside class="gateway-session" aria-label="Gateway connection">
          <span>Gateway <strong>{selection.address}</strong></span>
          <button type="button" disabled={pending} onClick={async () => {
            try {
              await invoke("disconnect_gateway");
              setError("");
              setSelection(null);
            } catch (reason) {
              setError(String(reason));
            }
          }}>Change Gateway</button>
          {error && <span role="alert">{error}</span>}
        </aside>
        {selection.managed && (
          <ManagementPanel selection={selection} pending={pending} onAction={async (action, options) => {
            setPending(true);
            setError("");
            try {
              setSelection(await invoke<SessionInfo>("management_action", { id: selection.id, action, options }));
            } catch (reason) {
              setError(String(reason));
              setSelection(await invoke<SessionInfo | null>("gateway_selection"));
            } finally {
              setPending(false);
            }
          }} />
        )}
        {selection.controlAddress && !pending && <App key={selection.id} request={request} />}
      </>
    );
  }

  return (
    <main class="gateway-connect">
      <h1>Connect to a Gateway</h1>
      <GatewayServers disabled={pending} onChoose={(address, id) => {
        setMode("management");
        setTargetAddress(address);
        setExpectedIdentity(id);
        setError("");
      }} />
      <form onSubmit={async (event) => {
        event.preventDefault();
        if (pending) return;
        const fields = new FormData(event.currentTarget);
        setError("");
        setPending(true);
        try {
          const selected = await invoke<SessionInfo>(mode === "management" ? "connect_management" : "connect_gateway", {
            address: targetAddress,
            token: fields.get("token"),
            ...(mode === "management" && { expectedIdentity }),
          });
          if (selected.managed) rememberServer(selected.managerStatus?.identity, selected.address);
          setSelection(selected);
        } catch (reason) {
          setError(String(reason));
        } finally {
          setPending(false);
        }
      }} autocomplete="off">
        <label for="gateway-address">Gateway address</label>
        <input id="gateway-address" name="address" placeholder={mode === "management" ? "192.168.1.20:8081" : "192.168.1.20:8080"} value={targetAddress} onInput={(event) => {
          setTargetAddress(event.currentTarget.value);
          setExpectedIdentity(undefined);
        }} required disabled={pending} />
        <p>Enter a hostname or IP address. The default port is {mode === "management" ? "8081" : "8080"}.</p>
        <label for="gateway-token">Gateway token</label>
        <input key={expectedIdentity ? `${expectedIdentity}:${targetAddress}` : "manual"} ref={tokenInput} id="gateway-token" type="password" name="token" autocomplete="off" required disabled={pending} />
        <label><input type="checkbox" checked={mode === "management"} disabled={pending} onChange={(event) => {
          setMode(event.currentTarget.checked ? "management" : "control");
          setExpectedIdentity(undefined);
        }} /> Manage the Gateway daemon</label>
        <button type="submit" disabled={pending}>{pending ? "Connecting…" : "Connect"}</button>
        {error && <p role="alert">{error}</p>}
      </form>
    </main>
  );
}

window.addEventListener("keydown", (event) => {
  if (event.key === "F5" || (event.ctrlKey && event.key.toLowerCase() === "r")) {
    event.preventDefault();
    window.location.reload();
  }
});

render(<Desktop />, document.getElementById("app")!);
