import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "preact/hooks";

export type GatewayIdentity = { id: string; name: string };
type DiscoveredGateway = GatewayIdentity & { addresses: string[] };
type RememberedGateway = GatewayIdentity & { address: string };

const storageKey = "oca-router.remembered-gateways";
const identityPattern = /^[0-9a-f]{32}$/;

function readRemembered(): RememberedGateway[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(storageKey) ?? "[]");
    if (!Array.isArray(value)) return [];
    return value.filter((gateway): gateway is RememberedGateway =>
      gateway !== null && typeof gateway === "object"
      && typeof gateway.id === "string" && identityPattern.test(gateway.id)
      && typeof gateway.name === "string" && gateway.name.trim().length > 0
      && typeof gateway.address === "string" && gateway.address.length > 0);
  } catch {
    return [];
  }
}

export function rememberServer(identity: GatewayIdentity | undefined, address: string) {
  if (!identity || !identityPattern.test(identity.id) || !identity.name || !address) return;
  const { id, name } = identity;
  try {
    const previous = readRemembered().filter((gateway) => gateway.id !== id);
    localStorage.setItem(storageKey, JSON.stringify([{ id, name, address }, ...previous]));
  } catch {
    // The operator can still connect when local storage is unavailable.
  }
}

export function GatewayServers({ disabled, onChoose }: {
  disabled: boolean;
  onChoose: (address: string, id: string) => void;
}) {
  const [discovered, setDiscovered] = useState<DiscoveredGateway[]>();
  const [unavailable, setUnavailable] = useState(false);
  const [remembered] = useState(readRemembered);

  useEffect(() => {
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    async function discover() {
      try {
        const servers = await invoke<DiscoveredGateway[]>("discover_gateway_servers");
        if (active) {
          setDiscovered(servers);
          setUnavailable(false);
        }
      } catch {
        if (active) {
          setDiscovered([]);
          setUnavailable(true);
        }
      } finally {
        if (active) timer = setTimeout(discover, 2_000);
      }
    }
    void discover();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, []);

  const available = discovered ?? [];
  const rememberedNames = new Map(remembered.map((gateway) => [gateway.id, gateway.name]));
  const known = new Set(available.map((gateway) => gateway.id));
  const rows = [
    ...available.map((gateway) => ({
      ...gateway,
      name: rememberedNames.get(gateway.id) ?? gateway.name,
      present: true,
    })),
    ...remembered.filter((gateway) => !known.has(gateway.id)).map((gateway) => ({
      ...gateway,
      addresses: [gateway.address],
      present: false,
    })),
  ].sort((first, second) => first.name.localeCompare(second.name) || first.id.localeCompare(second.id));

  return (
    <section class="gateway-servers" aria-labelledby="gateway-servers-heading">
      <h2 id="gateway-servers-heading">Gateway servers</h2>
      {discovered === undefined && <p role="status">Looking for servers on this network…</p>}
      {unavailable && <p role="status">Network discovery is unavailable. Enter the Gateway address below.</p>}
      {rows.length === 0 && discovered !== undefined && !unavailable && (
        <p role="status">No Gateway servers discovered. Enter the Gateway address below.</p>
      )}
      {rows.length > 0 && (
        <ul>
          {rows.map((server) => (
            <li key={server.id}>
              <div>
                <strong>{server.name}</strong>
                <span>{server.present ? "Discovered" : "Not discovered"}</span>
              </div>
              <div class="gateway-server-addresses">
                {server.addresses.map((address) => (
                  <button type="button" disabled={disabled} key={address}
                    aria-label={`Select ${server.name} at ${address}`}
                    onClick={() => onChoose(address, server.id)}>
                    {address}
                  </button>
                ))}
              </div>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
