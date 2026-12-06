/**
 * Canonical port constants for MoraLink / Astmora Link frontend.
 * Kept in sync with `crates/control-proto/src/ports.rs`.
 *
 * Server port plan:
 * - Mesh / 组网 (UDP): 16880 (Relay & STUN), 16881 (Server Exit / Managed Node)
 * - Service / 服务 (TCP): 16888 (Unified Control Plane HTTP/WS + Web Console)
 */
export const DEFAULT_RELAY_PORT = 16880;
export const DEFAULT_SERVER_NODE_UDP_PORT = 16881;
export const DEFAULT_SERVER_PORT = 16888;
export const DEFAULT_LOCAL_API_PORT = 16889;
export const DEFAULT_STREAM_UDP_PORT = 16890;
export const DEFAULT_RELEASES_PORT = 16895;
export const DEFAULT_LAN_WEB_PORT = 16899;
export const DEFAULT_PROXY_PORT = 10808;
export const DEFAULT_LOCAL_DNS_PORT = 15353;

export const DEFAULT_SERVER_URL_PLACEHOLDER = `http://服务器IP:${DEFAULT_SERVER_PORT}`;
export const DEFAULT_MOBILE_SERVER_URL_PLACEHOLDER = `服务端地址，如 https://link.example.com:${DEFAULT_SERVER_PORT}`;

export interface ConsoleUrlHealthHint {
  active_server_url?: string | null;
  console_url?: string | null;
  console_port?: number | null;
}

/**
 * Resolves the canonical Server Web Console URL from `/api/v1/health` hints.
 * Prefers server-advertised `console_url`, then applies `console_port` if distinct,
 * avoiding hardcoded port rewriting in the frontend.
 */
export function resolveServerConsoleUrl(
  health: ConsoleUrlHealthHint | null | undefined,
  effectiveServerUrl: string,
): string | undefined {
  const direct = (health?.console_url || '').trim();
  if (direct) {
    return direct.replace(/\/+$/, '');
  }
  const raw = (health?.active_server_url || effectiveServerUrl || '').trim();
  if (!raw) return undefined;
  const consolePort = health?.console_port;
  if (consolePort && consolePort > 0) {
    try {
      const u = new URL(raw);
      u.port = String(consolePort);
      return u.toString().replace(/\/+$/, '');
    } catch {
      return raw.replace(/\/+$/, '');
    }
  }
  return raw.replace(/\/+$/, '');
}
