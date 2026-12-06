// Typed REST client for Astmora Link Lightweight Gateway (NPM-style proxy, SNI TLS, ACME & Spaceship DNS)

export interface GatewayListenerConfig {
  enabled: boolean;
  httpBind: string;
  httpsBind: string;
}

export interface GatewayStatusSnapshot {
  enabled: boolean;
  httpBind: string;
  httpsBind: string;
  httpRunning: boolean;
  httpAddr?: string | null;
  httpError?: string | null;
  httpsRunning: boolean;
  httpsAddr?: string | null;
  httpsError?: string | null;
  routeCount: number;
  enabledRouteCount: number;
  certCount: number;
  dnsProviderCount: number;
  totalRequests: number;
  totalErrors: number;
}

export type GatewayUpstreamKind = 'direct' | 'peerlink' | 'self_console' | 'static';
export type GatewayAuthMode = 'none' | 'basic' | 'moralink';

export interface GatewayRouteView {
  id: string;
  name: string;
  domains: string[];
  pathPrefix: string;
  stripPrefix: boolean;
  upstreamKind: GatewayUpstreamKind | string;
  upstreamScheme: 'http' | 'https' | string;
  upstreamHost: string;
  upstreamPort: number;
  upstreamNodeId?: string | null;
  upstreamTlsInsecure: boolean;
  certId?: string | null;
  forceHttps: boolean;
  websocketEnabled: boolean;
  preserveHost: boolean;
  customHeaders: Record<string, string>;
  authMode: GatewayAuthMode | string;
  basicUsername: string;
  hasBasicPassword: boolean;
  enabled: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface SaveGatewayRouteInput {
  name: string;
  domains: string[];
  pathPrefix?: string;
  stripPrefix?: boolean;
  upstreamKind?: GatewayUpstreamKind;
  upstreamScheme?: 'http' | 'https';
  upstreamHost?: string;
  upstreamPort?: number;
  upstreamNodeId?: string | null;
  upstreamTlsInsecure?: boolean;
  certId?: string | null;
  forceHttps?: boolean;
  websocketEnabled?: boolean;
  preserveHost?: boolean;
  customHeaders?: Record<string, string>;
  authMode?: GatewayAuthMode;
  basicUsername?: string;
  basicPassword?: string;
  enabled?: boolean;
}

export interface GatewayCertView {
  id: string;
  name: string;
  domains: string[];
  source: 'manual' | 'acme_http01' | 'acme_dns01' | string;
  dnsProviderId?: string | null;
  acmeEmail: string;
  acmeStaging: boolean;
  notBefore?: number | null;
  notAfter?: number | null;
  issuer: string;
  autoRenew: boolean;
  lastError: string;
  createdAt: number;
  updatedAt: number;
}

export interface ManualCertInput {
  name: string;
  certPem: string;
  keyPem: string;
  domains?: string[];
}

export interface AcmeCertInput {
  name?: string;
  domains: string[];
  email: string;
  challenge: 'http01' | 'dns01';
  dnsProviderId?: string;
  staging?: boolean;
  autoRenew?: boolean;
  propagationSecs?: number;
}

export interface GatewayDnsProviderView {
  id: string;
  name: string;
  provider: string;
  apiBaseUrl: string;
  hasCredentials: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface SaveDnsProviderInput {
  name: string;
  provider?: string;
  apiBaseUrl?: string;
  apiKey?: string;
  apiSecret?: string;
}

export interface SpaceshipDomainItem {
  name: string;
  lifecycleStatus?: string;
  expirationDate?: string;
  autoRenew?: boolean;
  [key: string]: unknown;
}

export interface SpaceshipDomainsPage {
  items: SpaceshipDomainItem[];
  total?: number;
}

export interface SpaceshipDnsRecord {
  type: string;
  name: string;
  ttl?: number;
  address?: string;
  cname?: string;
  value?: string;
  exchange?: string;
  preference?: number;
  aliasName?: string;
  nameserver?: string;
  [key: string]: unknown;
}

export interface SpaceshipDnsRecordsPage {
  items: SpaceshipDnsRecord[];
  total?: number;
}

export interface GatewayAccessLogEntry {
  ts: number;
  clientIp: string;
  method: string;
  host: string;
  path: string;
  routeId?: string | null;
  routeName?: string | null;
  upstreamKind: string;
  status: number;
  latencyMs: number;
  tls: boolean;
}

export interface DiscoveredPort {
  port: number;
  bindAddr: string;
  connectHost: string;
  process: string;
  suggestedScheme: 'http' | 'https' | string;
}

async function gwFetch<T>(accessKey: string, path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  const trimmedKey = accessKey.trim();
  if (trimmedKey && trimmedKey !== '__lan_cookie__') {
    headers.set('Authorization', `Bearer ${trimmedKey}`);
  }
  if (init.body && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
  const resp = await fetch(path, { ...init, headers });
  const text = await resp.text();
  let parsed: Record<string, unknown> | null = null;
  if (text) {
    try {
      parsed = JSON.parse(text) as Record<string, unknown>;
    } catch {
      parsed = null;
    }
  }
  if (!resp.ok) {
    const msg =
      (parsed && typeof parsed.error === 'string' && parsed.error) ||
      text ||
      `HTTP ${resp.status}`;
    throw new Error(msg);
  }
  return (parsed as unknown as T) ?? (undefined as T);
}

export const gatewayApi = {
  getStatus: (accessKey: string) =>
    gwFetch<GatewayStatusSnapshot>(accessKey, '/api/v1/gateway/status'),

  updateConfig: (accessKey: string, config: GatewayListenerConfig) =>
    gwFetch<GatewayStatusSnapshot>(accessKey, '/api/v1/gateway/config', {
      method: 'PUT',
      body: JSON.stringify(config),
    }),

  listRoutes: (accessKey: string) =>
    gwFetch<GatewayRouteView[]>(accessKey, '/api/v1/gateway/routes'),

  createRoute: (accessKey: string, input: SaveGatewayRouteInput) =>
    gwFetch<GatewayRouteView>(accessKey, '/api/v1/gateway/routes', {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  updateRoute: (accessKey: string, id: string, input: SaveGatewayRouteInput) =>
    gwFetch<GatewayRouteView>(accessKey, `/api/v1/gateway/routes/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(input),
    }),

  deleteRoute: (accessKey: string, id: string) =>
    gwFetch<{ ok: boolean }>(accessKey, `/api/v1/gateway/routes/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  listCerts: (accessKey: string) =>
    gwFetch<GatewayCertView[]>(accessKey, '/api/v1/gateway/certs'),

  createManualCert: (accessKey: string, input: ManualCertInput) =>
    gwFetch<GatewayCertView>(accessKey, '/api/v1/gateway/certs/manual', {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  issueAcmeCert: (accessKey: string, input: AcmeCertInput) =>
    gwFetch<GatewayCertView>(accessKey, '/api/v1/gateway/certs/acme', {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  renewCert: (accessKey: string, id: string) =>
    gwFetch<GatewayCertView>(accessKey, `/api/v1/gateway/certs/${encodeURIComponent(id)}/renew`, {
      method: 'POST',
      body: JSON.stringify({}),
    }),

  deleteCert: (accessKey: string, id: string) =>
    gwFetch<{ ok: boolean }>(accessKey, `/api/v1/gateway/certs/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  listDnsProviders: (accessKey: string) =>
    gwFetch<GatewayDnsProviderView[]>(accessKey, '/api/v1/gateway/dns-providers'),

  createDnsProvider: (accessKey: string, input: SaveDnsProviderInput) =>
    gwFetch<GatewayDnsProviderView>(accessKey, '/api/v1/gateway/dns-providers', {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  updateDnsProvider: (accessKey: string, id: string, input: SaveDnsProviderInput) =>
    gwFetch<GatewayDnsProviderView>(
      accessKey,
      `/api/v1/gateway/dns-providers/${encodeURIComponent(id)}`,
      {
        method: 'PUT',
        body: JSON.stringify(input),
      },
    ),

  deleteDnsProvider: (accessKey: string, id: string) =>
    gwFetch<{ ok: boolean }>(
      accessKey,
      `/api/v1/gateway/dns-providers/${encodeURIComponent(id)}`,
      { method: 'DELETE' },
    ),

  listSpaceshipDomains: (accessKey: string, providerId: string, take = 100, skip = 0) =>
    gwFetch<SpaceshipDomainsPage>(
      accessKey,
      `/api/v1/gateway/dns-providers/${encodeURIComponent(providerId)}/domains?take=${take}&skip=${skip}`,
    ),

  listSpaceshipRecords: (accessKey: string, providerId: string, domain: string) =>
    gwFetch<SpaceshipDnsRecordsPage>(
      accessKey,
      `/api/v1/gateway/dns-providers/${encodeURIComponent(providerId)}/domains/${encodeURIComponent(domain)}/records?take=500&skip=0`,
    ),

  saveSpaceshipRecords: (
    accessKey: string,
    providerId: string,
    domain: string,
    items: SpaceshipDnsRecord[],
    force = false,
  ) =>
    gwFetch<{ ok: boolean }>(
      accessKey,
      `/api/v1/gateway/dns-providers/${encodeURIComponent(providerId)}/domains/${encodeURIComponent(domain)}/records`,
      {
        method: 'PUT',
        body: JSON.stringify({ force, items }),
      },
    ),

  deleteSpaceshipRecords: (
    accessKey: string,
    providerId: string,
    domain: string,
    items: SpaceshipDnsRecord[],
  ) =>
    gwFetch<{ ok: boolean }>(
      accessKey,
      `/api/v1/gateway/dns-providers/${encodeURIComponent(providerId)}/domains/${encodeURIComponent(domain)}/records`,
      {
        method: 'DELETE',
        body: JSON.stringify({ items }),
      },
    ),

  listLogs: (accessKey: string, limit = 150) =>
    gwFetch<GatewayAccessLogEntry[]>(accessKey, `/api/v1/gateway/logs?limit=${limit}`),

  discoverPorts: (accessKey: string, nodeId?: string) => {
    const qs = nodeId ? `?nodeId=${encodeURIComponent(nodeId)}` : '';
    return gwFetch<DiscoveredPort[]>(accessKey, `/api/v1/gateway/discover-ports${qs}`);
  },
};
