import type { OpsAssetRef } from '../../lib/opsApi';
import {
  DEFAULT_HIGHLIGHT_RULES,
  DEFAULT_TRIGGERS,
  type HighlightRule,
  type TriggerRule,
} from '../SshTerminalUtils';

export interface SshWorkbenchProps {
  asset: OpsAssetRef;
  allSshAssets?: OpsAssetRef[];
  accessKey: string;
  dark: boolean;
  active?: boolean;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onBackToOverview?: () => void;
  onOpenCluster?: () => void;
  onOpenVault?: () => void;
}

export type SshViewMode = 'split' | 'terminal' | 'sftp' | 'ops' | 'tunnels';
export type TermEncoding = 'utf-8' | 'gbk' | 'gb18030';
export type PaneLayout = 'single' | 'split-h' | 'split-v';

export interface PtySubSession {
  id: string;
  label: string;
  reconnectKey: number;
}

export interface PtyStatusInfo {
  phase: 'connecting' | 'ready' | 'error' | 'closed';
  message?: string;
  fingerprint?: string;
  keyType?: string;
  viaTunnel?: boolean;
}

export interface AuthChallengePrompt {
  prompt: string;
  echo: boolean;
}

export interface PendingAuthChallenge {
  ptyId: string;
  name: string;
  instructions: string;
  prompts: AuthChallengePrompt[];
  submit: (responses: string[]) => void;
  cancel: () => void;
}

export interface TermPrefs {
  copyOnSelect: boolean;
  rightClickPaste: boolean;
  highlightEnabled: boolean;
  triggersEnabled: boolean;
  followCwd: boolean;
  showMetricsStrip: boolean;
}

export interface EditorFileState {
  path: string;
  content: string;
  dirty: boolean;
  saving: boolean;
  fullscreen: boolean;
}

export const STARTER_SNIPPETS: Array<{
  name: string;
  category: string;
  command: string;
  description: string;
}> = [
  { name: '磁盘占用', category: '排查', command: 'df -h', description: '查看文件系统磁盘使用率' },
  { name: '内存状态', category: '排查', command: 'free -h', description: '查看内存与 Swap' },
  { name: '监听端口', category: '网络', command: 'ss -tlnp', description: '列出 TCP 监听端口' },
  {
    name: '大文件扫描',
    category: '排查',
    command: 'du -sh {{dir:/var/log}}/* 2>/dev/null | sort -rh | head -n {{top:15}}',
    description: '带参数扫描大目录',
  },
  {
    name: '容器日志',
    category: 'Docker',
    command: 'docker logs --tail {{lines:100}} -f {{container}}',
    description: '跟踪指定容器日志',
  },
  {
    name: '服务日志',
    category: 'Systemd',
    command: 'journalctl -u {{unit:nginx}} -n {{lines:100}} -f',
    description: '跟踪 Systemd 日志',
  },
];

export const DEFAULT_BOOKMARKS = ['/etc', '/var/log', '/opt', '/tmp'];

export const VIRTUAL_KEYS = [
  { label: 'Esc', seq: '\x1b' },
  { label: 'Tab', seq: '\t' },
  { label: 'Ctrl+C', seq: '\x03' },
  { label: 'Ctrl+D', seq: '\x04' },
  { label: 'Ctrl+L', seq: '\x0c' },
  { label: '↑', seq: '\x1b[A' },
  { label: '↓', seq: '\x1b[B' },
  { label: '←', seq: '\x1b[D' },
  { label: '→', seq: '\x1b[C' },
  { label: '|', seq: '|' },
  { label: '/', seq: '/' },
  { label: '~', seq: '~' },
];

export const SPLIT_PCT_STORAGE_KEY = 'moralink_ssh_split_pct';
export const THEME_STORAGE_KEY = 'moralink_ssh_theme_v2';
export const HIGHLIGHTS_STORAGE_KEY = 'moralink_ssh_highlights_v1';
export const TRIGGERS_STORAGE_KEY = 'moralink_ssh_triggers_v1';
export const PREFS_STORAGE_KEY = 'moralink_ssh_prefs_v1';

export function loadPrefs(): TermPrefs {
  try {
    const raw = localStorage.getItem(PREFS_STORAGE_KEY);
    if (raw) {
      return {
        copyOnSelect: true,
        rightClickPaste: true,
        highlightEnabled: true,
        triggersEnabled: false,
        followCwd: true,
        showMetricsStrip: true,
        ...(JSON.parse(raw) as Partial<TermPrefs>),
      };
    }
  } catch {
    // ignore
  }
  return {
    copyOnSelect: true,
    rightClickPaste: true,
    highlightEnabled: true,
    triggersEnabled: false,
    followCwd: true,
    showMetricsStrip: true,
  };
}

export function loadHighlightRules(): HighlightRule[] {
  try {
    const raw = localStorage.getItem(HIGHLIGHTS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed) && parsed.length > 0) return parsed;
    }
  } catch {
    // ignore
  }
  return DEFAULT_HIGHLIGHT_RULES;
}

export function loadTriggerRules(): TriggerRule[] {
  try {
    const raw = localStorage.getItem(TRIGGERS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) return parsed;
    }
  } catch {
    // ignore
  }
  return DEFAULT_TRIGGERS;
}

export function loadBookmarks(assetId: string): string[] {
  try {
    const raw = localStorage.getItem(`moralink_sftp_bm_${assetId}`);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) return parsed;
    }
  } catch {
    // ignore
  }
  return DEFAULT_BOOKMARKS;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val >= 10 || idx === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[idx]}`;
}

export function formatUnixTime(ts: number | null): string {
  if (!ts) return '-';
  return new Date(ts * 1000).toLocaleString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  });
}

export function shellEscapeSingle(raw: string): string {
  return `'${raw.replaceAll("'", "'\\''")}'`;
}

export function joinRemotePath(cwd: string, name: string): string {
  const clean = cwd.replace(/\/+$/, '');
  return clean ? `${clean}/${name}` : `/${name}`;
}

export function parentDir(cwd: string): string {
  if (!cwd || cwd === '/') return '/';
  const trimmed = cwd.replace(/\/+$/, '');
  const idx = trimmed.lastIndexOf('/');
  return idx <= 0 ? '/' : trimmed.slice(0, idx);
}

export function isExtractableArchive(name: string): boolean {
  const low = name.toLowerCase();
  return (
    low.endsWith('.tar.gz') ||
    low.endsWith('.tgz') ||
    low.endsWith('.tar.xz') ||
    low.endsWith('.txz') ||
    low.endsWith('.tar.bz2') ||
    low.endsWith('.tbz2') ||
    low.endsWith('.tar') ||
    low.endsWith('.zip')
  );
}
