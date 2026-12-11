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

export class ControlApiError extends Error {
  constructor(readonly status: number) {
    super(`Control API returned HTTP ${status}.`);
  }
}

export async function listProxyDevices(request: ControlRequest, signal: AbortSignal): Promise<ProxyDevice[]> {
  const response = await request("/proxies", { signal, cache: "no-store" });
  if (!response.ok) throw new ControlApiError(response.status);
  return response.json();
}
