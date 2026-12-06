export type CaptureKind = 'http' | 'https' | 'web_socket' | 'tls_tunnel' | 'tcp_tunnel';
export type CaptureSource = 'capture_proxy' | 'userspace_proxy' | 'replay';

export interface NetcapConfig {
  enabled: boolean;
  mitm_enabled: boolean;
  capture_userspace_proxy: boolean;
  capture_tun: boolean;
  proxy_listen: string | null;
  insecure_upstream: boolean;
  redact_secrets: boolean;
  max_entries: number;
  max_body_bytes: number;
  include_hosts: string[];
  exclude_hosts: string[];
}

export interface CaInfo {
  subject: string;
  sha256_fingerprint: string;
  subject_hash_old: string;
  android_filename: string;
  not_before_ms: number;
  not_after_ms: number;
}

export interface PcapStatsSnapshot {
  packet_count: number;
  total_bytes: number;
  dropped_packets: number;
  flow_count: number;
  dns_count: number;
}

export interface NetcapStatusSnapshot {
  ok: boolean;
  config: NetcapConfig;
  proxy_bound_addr: string | null;
  proxy_error: string | null;
  entry_count: number;
  latest_id: number;
  pcap: PcapStatsSnapshot;
  ca: CaInfo;
  lan_ips: string[];
  userspace_proxy_addr: string | null;
}

export interface CapturedHeader {
  name: string;
  value: string;
}

export interface WsFrameRecord {
  seq: number;
  timestamp_ms: number;
  direction: 'client' | 'server' | string;
  opcode: string;
  payload_len: number;
  text_preview: string | null;
  payload_b64: string | null;
  truncated: boolean;
}

export interface CapturedEntrySummary {
  id: number;
  kind: CaptureKind;
  source: CaptureSource;
  route_via: string;
  started_at_ms: number;
  duration_ms: number;
  scheme: string;
  method: string;
  host: string;
  port: number;
  path: string;
  url: string;
  sni: string | null;
  status: number | null;
  request_body_size: number;
  response_body_size: number;
  response_content_type: string | null;
  tx_bytes: number;
  rx_bytes: number;
  error: string | null;
  ws_frame_count: number;
  ws_open: boolean;
}

export interface CapturedEntryDetail extends CapturedEntrySummary {
  client_addr: string;
  http_version: string;
  status_text: string | null;
  request_headers: CapturedHeader[];
  request_body_truncated: boolean;
  request_body_text: string | null;
  request_body_b64: string | null;
  request_content_type: string | null;
  response_headers: CapturedHeader[];
  response_body_truncated: boolean;
  response_body_text: string | null;
  response_body_b64: string | null;
  ws_frames: WsFrameRecord[];
}

export interface L3FlowSummary {
  key: string;
  proto: string;
  src_ip: string;
  src_port: number;
  dst_ip: string;
  dst_port: number;
  domain: string | null;
  sni: string | null;
  tx_packets: number;
  rx_packets: number;
  tx_bytes: number;
  rx_bytes: number;
  first_seen_ms: number;
  last_seen_ms: number;
}

export interface DnsRecordSummary {
  timestamp_ms: number;
  domain: string;
  answers: string[];
  rcode: number;
}

export type CaptureWsEvent =
  | { type: 'init'; status: NetcapStatusSnapshot }
  | { type: 'entry_added'; entry: CapturedEntrySummary }
  | { type: 'entry_updated'; entry: CapturedEntrySummary }
  | { type: 'ws_frame'; entry_id: number; frame: WsFrameRecord }
  | { type: 'cleared'; scope: string }
  | {
      type: 'config_updated';
      config: NetcapConfig;
      proxy_bound_addr: string | null;
      proxy_error: string | null;
    }
  | { type: 'lagged'; skipped: number }
  | { type: 'remote_error'; error: string };

export interface NetcapTargetOpts {
  assetId?: string | null;
  accessKey?: string;
}

export interface NetcapConfigPatch {
  enabled?: boolean;
  mitm_enabled?: boolean;
  capture_userspace_proxy?: boolean;
  capture_tun?: boolean;
  proxy_listen?: string | null;
  insecure_upstream?: boolean;
  redact_secrets?: boolean;
  max_entries?: number;
  max_body_bytes?: number;
  include_hosts?: string[];
  exclude_hosts?: string[];
}

export interface ReplayOverride {
  method?: string;
  url?: string;
  headers?: CapturedHeader[];
  body_text?: string;
  body_b64?: string;
}

function netcapApiBase(target?: NetcapTargetOpts): string {
  const aid = target?.assetId?.trim();
  return aid ? `/api/local/netcap/remote/${encodeURIComponent(aid)}` : '/api/local/netcap';
}

function authHeaders(localToken: string, target?: NetcapTargetOpts): Record<string, string> {
  const out: Record<string, string> = {};
  const tok = localToken.trim();
  if (tok) out.Authorization = `Bearer ${tok}`;
  const ak = target?.accessKey?.trim();
  if (target?.assetId?.trim() && ak) {
    out['X-MoraLink-Access-Key'] = ak;
  }
  return out;
}

async function fetchNetcapJson<T>(
  path: string,
  localToken: string,
  init?: RequestInit,
  target?: NetcapTargetOpts,
): Promise<T> {
  const resp = await fetch(path, {
    ...init,
    headers: {
      ...authHeaders(localToken, target),
      ...(init?.headers || {}),
    },
  });
  const data = (await resp.json().catch(() => ({}))) as T & { ok?: boolean; error?: string };
  if (!resp.ok || data.ok === false) {
    throw new Error(data.error || `HTTP ${resp.status}`);
  }
  return data;
}

export function getNetcapStatus(
  localToken: string,
  target?: NetcapTargetOpts,
): Promise<NetcapStatusSnapshot> {
  return fetchNetcapJson<NetcapStatusSnapshot>(
    `${netcapApiBase(target)}/status`,
    localToken,
    undefined,
    target,
  );
}

export function updateNetcapConfig(
  localToken: string,
  patch: NetcapConfigPatch,
  target?: NetcapTargetOpts,
): Promise<NetcapStatusSnapshot> {
  return fetchNetcapJson<NetcapStatusSnapshot>(
    `${netcapApiBase(target)}/config`,
    localToken,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    },
    target,
  );
}

export function listNetcapEntries(
  localToken: string,
  params?: {
    q?: string;
    method?: string;
    status?: string;
    host?: string;
    kind?: string;
    after_id?: number;
    limit?: number;
  },
  target?: NetcapTargetOpts,
): Promise<{ ok: boolean; entries: CapturedEntrySummary[]; latest_id: number }> {
  const qs = new URLSearchParams();
  if (params?.q) qs.set('q', params.q);
  if (params?.method) qs.set('method', params.method);
  if (params?.status) qs.set('status', params.status);
  if (params?.host) qs.set('host', params.host);
  if (params?.kind) qs.set('kind', params.kind);
  if (params?.after_id != null) qs.set('after_id', String(params.after_id));
  if (params?.limit != null) qs.set('limit', String(params.limit));
  const suffix = qs.toString() ? `?${qs.toString()}` : '';
  return fetchNetcapJson(`${netcapApiBase(target)}/entries${suffix}`, localToken, undefined, target);
}

export function getNetcapEntryDetail(
  localToken: string,
  id: number,
  redact?: boolean,
  target?: NetcapTargetOpts,
): Promise<{ ok: boolean; entry: CapturedEntryDetail }> {
  const q = redact == null ? '' : `?redact=${redact ? 'true' : 'false'}`;
  return fetchNetcapJson(`${netcapApiBase(target)}/entries/${id}${q}`, localToken, undefined, target);
}

export function replayNetcapEntry(
  localToken: string,
  id: number,
  overrideReq?: ReplayOverride,
  target?: NetcapTargetOpts,
): Promise<{ ok: boolean; entry: CapturedEntryDetail }> {
  return fetchNetcapJson(
    `${netcapApiBase(target)}/replay/${id}`,
    localToken,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(overrideReq || {}),
    },
    target,
  );
}

export function clearNetcapEntries(
  localToken: string,
  scope: 'all' | 'http' | 'tun' = 'all',
  target?: NetcapTargetOpts,
): Promise<{ ok: boolean; scope: string }> {
  return fetchNetcapJson(
    `${netcapApiBase(target)}/clear`,
    localToken,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ scope }),
    },
    target,
  );
}

export function getNetcapFlows(
  localToken: string,
  limit = 300,
  target?: NetcapTargetOpts,
): Promise<{
  ok: boolean;
  flows: L3FlowSummary[];
  dns: DnsRecordSummary[];
  pcap_bytes: number;
  pcap_packets?: number;
}> {
  return fetchNetcapJson(
    `${netcapApiBase(target)}/flows?limit=${limit}`,
    localToken,
    undefined,
    target,
  );
}

export function regenerateNetcapCa(
  localToken: string,
  target?: NetcapTargetOpts,
): Promise<{ ok: boolean; ca: CaInfo }> {
  return fetchNetcapJson(
    `${netcapApiBase(target)}/ca/regenerate`,
    localToken,
    {
      method: 'POST',
    },
    target,
  );
}

export async function fetchNetcapCaPem(
  localToken: string,
  target?: NetcapTargetOpts,
): Promise<string> {
  const resp = await fetch(`${netcapApiBase(target)}/ca?format=pem`, {
    headers: authHeaders(localToken, target),
  });
  if (!resp.ok) {
    throw new Error(`获取 CA 证书失败 (HTTP ${resp.status})`);
  }
  return resp.text();
}

export function buildNetcapDownloadUrl(
  kind: 'ca-pem' | 'ca-der' | 'ca-android' | 'har' | 'pcap',
  localToken: string,
  redact?: boolean,
  target?: NetcapTargetOpts,
): string {
  const base = netcapApiBase(target);
  const qs = new URLSearchParams();
  const tok = localToken.trim();
  if (tok) qs.set('token', tok);
  const ak = target?.accessKey?.trim();
  if (target?.assetId?.trim() && ak) qs.set('access_key', ak);
  if (kind === 'ca-pem') {
    qs.set('format', 'pem');
    return `${base}/ca?${qs.toString()}`;
  }
  if (kind === 'ca-der') {
    qs.set('format', 'der');
    return `${base}/ca?${qs.toString()}`;
  }
  if (kind === 'ca-android') {
    qs.set('format', 'android');
    return `${base}/ca?${qs.toString()}`;
  }
  if (kind === 'har') {
    if (redact != null) qs.set('redact', redact ? 'true' : 'false');
    return `${base}/export/har?${qs.toString()}`;
  }
  return `${base}/export/pcap?${qs.toString()}`;
}

export function openNetcapWebSocket(
  localToken: string,
  onEvent: (ev: CaptureWsEvent) => void,
  onStateChange?: (connected: boolean) => void,
  target?: NetcapTargetOpts,
): () => void {
  let closed = false;
  let ws: WebSocket | null = null;
  let reconnectTimer: number | null = null;

  const connect = () => {
    if (closed || typeof window === 'undefined') return;
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const aid = target?.assetId?.trim();
    const qs = new URLSearchParams();
    const tok = localToken.trim();
    if (tok) qs.set('token', tok);
    const ak = target?.accessKey?.trim();
    if (aid && ak) qs.set('access_key', ak);
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    const path = aid
      ? `/ws/local/netcap/remote/${encodeURIComponent(aid)}`
      : '/ws/local/netcap';
    const url = `${proto}//${window.location.host}${path}${suffix}`;
    ws = new WebSocket(url);
    ws.onopen = () => onStateChange?.(true);
    ws.onclose = () => {
      onStateChange?.(false);
      if (!closed) {
        reconnectTimer = window.setTimeout(connect, 2000);
      }
    };
    ws.onerror = () => {
      onStateChange?.(false);
    };
    ws.onmessage = (msg) => {
      try {
        const parsed = JSON.parse(String(msg.data)) as CaptureWsEvent;
        onEvent(parsed);
      } catch {
        /* ignore malformed ws frame */
      }
    };
  };

  connect();
  return () => {
    closed = true;
    if (reconnectTimer != null) window.clearTimeout(reconnectTimer);
    if (ws) {
      ws.onclose = null;
      ws.close();
    }
  };
}

function shellEscape(raw: string): string {
  return `'${raw.replace(/'/g, `'\\''`)}'`;
}

export function buildCurlCommand(entry: CapturedEntryDetail): string {
  const skip = new Set(['host', 'content-length', 'connection', 'proxy-connection']);
  const parts = [`curl -X ${entry.method} ${shellEscape(entry.url)}`];
  for (const h of entry.request_headers) {
    if (skip.has(h.name.toLowerCase())) continue;
    parts.push(`  -H ${shellEscape(`${h.name}: ${h.value}`)}`);
  }
  if (entry.request_body_text) {
    parts.push(`  --data-raw ${shellEscape(entry.request_body_text)}`);
  } else if (entry.request_body_b64) {
    parts.push(`  --data-binary @- # base64: ${entry.request_body_b64.slice(0, 64)}`);
  }
  return parts.join(' \\\n');
}
