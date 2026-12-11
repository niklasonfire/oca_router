import { invoke } from "@tauri-apps/api/core";
import { render } from "preact";
import { useEffect, useState } from "preact/hooks";
import { App } from "../../src/App";
import type { ControlRequest } from "../../src/control-api";
import "../../src/style.css";
import "./style.css";

const gatewayRequest: ControlRequest = async (path, init) => {
  if (path !== "/proxies" || (init?.method && init.method !== "GET")) {
    throw new Error("This Control API operation is unavailable in the desktop app.");
  }
  init?.signal?.throwIfAborted();
  const response = await invoke<{ status: number; body: string }>("gateway_proxies");
  init?.signal?.throwIfAborted();
  return new Response(response.body || null, { status: response.status });
};

function Desktop() {
  const [address, setAddress] = useState<string | null>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    invoke<string | null>("gateway_address").then(setAddress, (reason: unknown) => {
      setError(String(reason));
      setAddress(null);
    });
  }, []);

  if (address === undefined) return <p role="status">Opening OCA Router…</p>;

  if (address !== null) {
    return (
      <>
        <aside class="gateway-session" aria-label="Gateway connection">
          <span>Gateway <strong>{address}</strong></span>
          <button type="button" onClick={async () => {
            try {
              await invoke("disconnect_gateway");
              setAddress(null);
            } catch (reason) {
              setError(String(reason));
            }
          }}>Change Gateway</button>
          {error && <span role="alert">{error}</span>}
        </aside>
        <App request={gatewayRequest} />
      </>
    );
  }

  return (
    <main class="gateway-connect">
      <h1>Connect to a Gateway</h1>
      <form onSubmit={async (event) => {
        event.preventDefault();
        if (pending) return;
        const fields = new FormData(event.currentTarget);
        setError("");
        setPending(true);
        try {
          const selected = await invoke<string>("connect_gateway", {
            address: fields.get("address"),
            token: fields.get("token"),
          });
          setAddress(selected);
        } catch (reason) {
          setError(String(reason));
        } finally {
          setPending(false);
        }
      }} autocomplete="off">
        <label for="gateway-address">Gateway address</label>
        <input id="gateway-address" name="address" placeholder="192.168.1.20:8080" required disabled={pending} />
        <p>Enter a hostname or IP address. The default port is 8080.</p>
        <label for="gateway-token">Gateway token</label>
        <input id="gateway-token" type="password" name="token" autocomplete="off" required disabled={pending} />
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
