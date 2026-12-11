export type ControlRequest = (path: string, init?: RequestInit) => Promise<Response>;

export type ProxyDevice = {
  mac: string;
  name: string;
  port: number;
  reachable: boolean;
  device_profile: string;
  device_revision?: string;
  profile_warning?: string | null;
  settings?: Record<string, unknown>;
  error?: string;
};

export const sameOrigin: ControlRequest = (path, init) => fetch(path, init);

type ScanStatus = "controllable" | "not_controllable" | "no_device_profile";

export type ScanCandidate = {
  mac: string;
  model: string;
  address: string;
  status: ScanStatus;
};

export class ControlApiError extends Error {
  constructor(readonly status: number, message?: string) {
    super(message || `Control API returned HTTP ${status}.`);
  }
}

async function requireSuccess(response: Response) {
  if (response.ok) return response;
  const body: { error?: string } | null = await response.json().catch(() => null);
  throw new ControlApiError(response.status, body?.error);
}

export async function listProxyDevices(request: ControlRequest, signal: AbortSignal): Promise<ProxyDevice[]> {
  const response = await requireSuccess(await request("/proxies", { signal, cache: "no-store" }));
  return response.json();
}

export async function scanNativeDevices(request: ControlRequest): Promise<ScanCandidate[]> {
  const response = await requireSuccess(await request("/scan", { method: "POST" }));
  return response.json();
}

type EndpointSetup = {
  adapter: string;
  endpoint: string;
  name?: string;
  profile?: string;
  settings: Record<string, string | number>;
};

async function postProxy(request: ControlRequest, path: string, setup: EndpointSetup | Record<string, never>): Promise<ProxyDevice> {
  const response = await requireSuccess(await request(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(setup),
  }));
  return response.json();
}

export function addProxyByMac(request: ControlRequest, mac: string) {
  return postProxy(request, `/proxies/${encodeURIComponent(mac)}`, {});
}

export function addProxyByEndpoint(request: ControlRequest, setup: EndpointSetup) {
  return postProxy(request, "/proxies", setup);
}

export async function removeProxyDevice(request: ControlRequest, mac: string): Promise<void> {
  await requireSuccess(await request(`/proxies/${encodeURIComponent(mac)}`, { method: "DELETE" }));
}
