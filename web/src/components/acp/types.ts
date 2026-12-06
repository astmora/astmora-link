export interface AcpOptionItem {
  id: string;
  name: string;
}

export interface AcpAgentInfo {
  id: string;
  name: string;
  available: boolean;
  transport: 'acp_stdio' | 'claude_stream_json' | 'codex_exec_json' | string;
  source: string;
  binary_path?: string | null;
  command_preview?: string;
  probed?: boolean;
  modes?: AcpOptionItem[];
  models?: AcpOptionItem[];
  current_mode?: string | null;
  current_model?: string | null;
}

export interface AcpUsage {
  used_tokens?: number | null;
  context_size?: number | null;
}

export interface ChatToolCall {
  call_id: string;
  name: string;
  detail: string;
  arguments?: unknown;
  output?: string;
  status: 'running' | 'completed' | 'failed' | string;
}

export interface ChatMessage {
  id: string;
  role: 'user' | 'assistant';
  content: string;
  thinking: string;
  tools: ChatToolCall[];
  created_at: number;
  streaming?: boolean;
  stop_reason?: string | null;
  error?: string | null;
  usage?: AcpUsage | null;
  model?: string | null;
  mode?: string | null;
  reused_session?: boolean;
}

export interface ChatSessionSummary {
  id: string;
  title: string;
  acp_agent: string;
  cwd: string;
  message_count: number;
  created_at: number;
  updated_at: number;
  last_preview: string;
}

export interface StoredChatSession extends ChatSessionSummary {
  acp_session_id?: string | null;
  mode?: string | null;
  model?: string | null;
  read_only?: boolean;
  messages: ChatMessage[];
}

export interface AcpMachineTarget {
  /** `'local'` for this console's local host, or `asset.id` for remote cluster machines. */
  key: string;
  isLocal: boolean;
  assetId?: string;
  name: string;
  rawName: string;
  hostLabel: string;
  online: boolean;
  platform?: string;
  kind: string;
  virtualIp?: string;
  nodeCode?: string;
  agents: AcpAgentInfo[];
  availableCount: number;
  totalCount: number;
  activePoolCount?: number;
  scannedAt?: number;
  lastError?: string | null;
}

export function transportLabel(t: string): string {
  switch (t) {
    case 'acp_stdio':
      return 'ACP stdio';
    case 'claude_stream_json':
      return 'stream-json';
    case 'codex_exec_json':
      return 'exec-json';
    default:
      return t || 'ACP';
  }
}

export function sourceLabel(s: string): string {
  switch (s) {
    case 'builtin':
      return '内置目录';
    case 'zed_registry':
      return 'Zed 注册表';
    case 'path_scan':
      return 'PATH 自动扫描';
    case 'custom_config':
      return '自定义配置';
    default:
      return s || '自动发现';
  }
}

export function formatTimeShort(ts: number): string {
  if (!ts) return '';
  return new Date(ts * 1000).toLocaleTimeString('zh-CN', {
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
}

export function formatTokens(u?: AcpUsage | null): string | null {
  if (!u || !u.used_tokens) return null;
  const used =
    u.used_tokens >= 1000
      ? `${(u.used_tokens / 1000).toFixed(1)}k`
      : String(u.used_tokens);
  if (u.context_size) {
    const ctx =
      u.context_size >= 1000
        ? `${Math.round(u.context_size / 1000)}k`
        : String(u.context_size);
    return `${used}/${ctx} tok`;
  }
  return `${used} tok`;
}

export function normalizeAcpAgents(raw: unknown): AcpAgentInfo[] {
  if (!Array.isArray(raw)) return [];
  return raw
    .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object'))
    .map((item) => ({
      id: String(item.id || ''),
      name: String(item.name || item.id || 'ACP Agent'),
      available: Boolean(item.available),
      transport: String(item.transport || 'acp_stdio'),
      source: String(item.source || 'builtin'),
      binary_path: typeof item.binary_path === 'string' ? item.binary_path : null,
      command_preview: typeof item.command_preview === 'string' ? item.command_preview : '',
      probed: Boolean(item.probed),
      modes: Array.isArray(item.modes) ? (item.modes as AcpOptionItem[]) : [],
      models: Array.isArray(item.models) ? (item.models as AcpOptionItem[]) : [],
      current_mode: typeof item.current_mode === 'string' ? item.current_mode : null,
      current_model: typeof item.current_model === 'string' ? item.current_model : null,
    }))
    .filter((a) => a.id.length > 0);
}
