import * as React from 'react';
import type { ITheme } from '@xterm/xterm';

export type TermThemeId =
  | 'auto'
  | 'light'
  | 'solarized-light'
  | 'default'
  | 'tokyo-night'
  | 'dracula'
  | 'one-dark'
  | 'catppuccin'
  | 'solarized';

export interface TermThemePreset {
  id: TermThemeId;
  label: string;
  bg: string;
  theme: ITheme;
}

export const TERMINAL_THEMES: Record<TermThemeId, TermThemePreset> = {
  auto: {
    id: 'auto',
    label: '跟随外观 (推荐)',
    bg: '#ffffff',
    theme: {
      background: '#ffffff',
      foreground: '#1e293b',
      cursor: '#2563eb',
      cursorAccent: '#ffffff',
      selectionBackground: '#bfdbfe',
      selectionForeground: '#0f172a',
    },
  },
  light: {
    id: 'light',
    label: '浅色瓷白',
    bg: '#ffffff',
    theme: {
      background: '#ffffff',
      foreground: '#1e293b',
      cursor: '#2563eb',
      cursorAccent: '#ffffff',
      selectionBackground: '#bfdbfe',
      selectionForeground: '#0f172a',
      black: '#0f172a',
      red: '#dc2626',
      green: '#15803d',
      yellow: '#b45309',
      blue: '#2563eb',
      magenta: '#9333ea',
      cyan: '#0891b2',
      white: '#64748b',
      brightBlack: '#475569',
      brightRed: '#ef4444',
      brightGreen: '#16a34a',
      brightYellow: '#d97706',
      brightBlue: '#3b82f6',
      brightMagenta: '#a855f7',
      brightCyan: '#06b6d4',
      brightWhite: '#94a3b8',
    },
  },
  'solarized-light': {
    id: 'solarized-light',
    label: 'Solarized Light',
    bg: '#fdf6e3',
    theme: {
      background: '#fdf6e3',
      foreground: '#586e75',
      cursor: '#2aa198',
      cursorAccent: '#fdf6e3',
      selectionBackground: '#eee8d5',
      black: '#073642',
      red: '#dc322f',
      green: '#859900',
      yellow: '#b58900',
      blue: '#268bd2',
      magenta: '#d33682',
      cyan: '#2aa198',
      white: '#eee8d5',
    },
  },
  default: {
    id: 'default',
    label: '经典暗黑',
    bg: '#121316',
    theme: {
      background: '#121316',
      foreground: '#e4e4e7',
      cursor: '#d4d4d8',
      selectionBackground: '#3f3f46',
    },
  },
  'tokyo-night': {
    id: 'tokyo-night',
    label: 'Tokyo Night',
    bg: '#1a1b26',
    theme: {
      background: '#1a1b26',
      foreground: '#c0caf5',
      cursor: '#7aa2f7',
      selectionBackground: '#33467c',
      black: '#15161e',
      red: '#f7768e',
      green: '#9ece6a',
      yellow: '#e0af68',
      blue: '#7aa2f7',
      magenta: '#bb9af7',
      cyan: '#7dcfff',
      white: '#a9b1d6',
    },
  },
  dracula: {
    id: 'dracula',
    label: 'Dracula',
    bg: '#282a36',
    theme: {
      background: '#282a36',
      foreground: '#f8f8f2',
      cursor: '#ff79c6',
      selectionBackground: '#44475a',
      black: '#21222c',
      red: '#ff5555',
      green: '#50fa7b',
      yellow: '#f1fa8c',
      blue: '#bd93f9',
      magenta: '#ff79c6',
      cyan: '#8be9fd',
      white: '#f8f8f2',
    },
  },
  'one-dark': {
    id: 'one-dark',
    label: 'One Dark',
    bg: '#1e2127',
    theme: {
      background: '#1e2127',
      foreground: '#abb2bf',
      cursor: '#528bff',
      selectionBackground: '#3e4451',
      black: '#1e2127',
      red: '#e06c75',
      green: '#98c379',
      yellow: '#d19a66',
      blue: '#61afef',
      magenta: '#c678dd',
      cyan: '#56b6c2',
      white: '#abb2bf',
    },
  },
  catppuccin: {
    id: 'catppuccin',
    label: 'Catppuccin',
    bg: '#1e1e2e',
    theme: {
      background: '#1e1e2e',
      foreground: '#cdd6f4',
      cursor: '#f5e0dc',
      selectionBackground: '#585b70',
      black: '#45475a',
      red: '#f38ba8',
      green: '#a6e3a1',
      yellow: '#f9e2af',
      blue: '#89b4fa',
      magenta: '#f5c2e7',
      cyan: '#94e2d5',
      white: '#bac2de',
    },
  },
  solarized: {
    id: 'solarized',
    label: 'Solarized',
    bg: '#002b36',
    theme: {
      background: '#002b36',
      foreground: '#93a1a1',
      cursor: '#2aa198',
      selectionBackground: '#073642',
      black: '#073642',
      red: '#dc322f',
      green: '#859900',
      yellow: '#b58900',
      blue: '#268bd2',
      magenta: '#d33682',
      cyan: '#2aa198',
      white: '#eee8d5',
    },
  },
};

export function resolveTerminalTheme(themeId: TermThemeId, isDark: boolean): TermThemePreset {
  if (themeId === 'auto') {
    return isDark ? TERMINAL_THEMES.default : TERMINAL_THEMES.light;
  }
  return TERMINAL_THEMES[themeId] || (isDark ? TERMINAL_THEMES.default : TERMINAL_THEMES.light);
}

export function loadSavedTerminalTheme(
  storageKey = 'moralink_ssh_theme_v2',
  legacyKey = 'moralink_ssh_theme_v1',
): TermThemeId {
  try {
    const saved = localStorage.getItem(storageKey) as TermThemeId | null;
    if (saved && saved in TERMINAL_THEMES) {
      return saved;
    }
    const legacy = localStorage.getItem(legacyKey) as TermThemeId | null;
    if (legacy && legacy !== 'default' && legacy in TERMINAL_THEMES) {
      return legacy;
    }
  } catch {
    // ignore storage errors
  }
  return 'auto';
}

export function useDocumentDarkMode(): boolean {
  const [isDark, setIsDark] = React.useState(() =>
    typeof document !== 'undefined' ? document.documentElement.classList.contains('dark') : false,
  );
  React.useEffect(() => {
    if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') return;
    const root = document.documentElement;
    const sync = () => setIsDark(root.classList.contains('dark'));
    sync();
    const obs = new MutationObserver(sync);
    obs.observe(root, { attributes: true, attributeFilter: ['class'] });
    return () => obs.disconnect();
  }, []);
  return isDark;
}

export interface HighlightRule {
  id: string;
  label: string;
  pattern: string;
  color: 'red' | 'amber' | 'green' | 'cyan' | 'magenta' | 'blue';
  enabled: boolean;
}

export const DEFAULT_HIGHLIGHT_RULES: HighlightRule[] = [
  {
    id: 'err',
    label: '错误 / 异常',
    pattern: '\\b(ERROR|FATAL|CRITICAL|PANIC|Exception|Traceback|Failed|FAILED)\\b',
    color: 'red',
    enabled: true,
  },
  {
    id: 'warn',
    label: '警告',
    pattern: '\\b(WARN|WARNING|DEPRECATED|TIMEOUT)\\b',
    color: 'amber',
    enabled: true,
  },
  {
    id: 'ok',
    label: '成功 / 运行中',
    pattern: '\\b(SUCCESS|OK|PASSED|READY|active \\(running\\))\\b',
    color: 'green',
    enabled: true,
  },
  {
    id: 'ip',
    label: 'IPv4 地址',
    pattern: '\\b(?:\\d{1,3}\\.){3}\\d{1,3}(?::\\d{1,5})?\\b',
    color: 'cyan',
    enabled: true,
  },
  {
    id: 'http',
    label: 'HTTP 4xx/5xx',
    pattern: '\\bHTTP/[12](?:\\.[01])?\\s+[45]\\d{2}\\b',
    color: 'magenta',
    enabled: true,
  },
];

const ANSI_COLOR_OPEN: Record<HighlightRule['color'], string> = {
  red: '\x1b[1;31m',
  amber: '\x1b[1;33m',
  green: '\x1b[1;32m',
  cyan: '\x1b[36m',
  magenta: '\x1b[1;35m',
  blue: '\x1b[1;34m',
};

// Matches ANSI CSI / OSC / 2-byte escape sequences so we never corrupt escape codes or TUIs
const ANSI_SEQ_RE = /(\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_])/g;

export interface CompiledHighlightRule {
  re: RegExp;
  open: string;
}

export function compileHighlightRules(rules: HighlightRule[]): CompiledHighlightRule[] {
  const out: CompiledHighlightRule[] = [];
  for (const r of rules) {
    if (!r.enabled || !r.pattern.trim()) continue;
    try {
      out.push({
        re: new RegExp(r.pattern, 'g'),
        open: ANSI_COLOR_OPEN[r.color] || ANSI_COLOR_OPEN.cyan,
      });
    } catch {
      // ignore invalid user regex
    }
  }
  return out;
}

/**
 * Applies keyword regex highlighting ONLY to plain text outside ANSI escape sequences.
 * Uses single-pass non-overlapping span merging so later rules can NEVER corrupt earlier ANSI codes.
 */
export function applyAnsiHighlight(chunk: string, compiled: CompiledHighlightRule[]): string {
  if (!chunk || compiled.length === 0) return chunk;
  // Skip full-screen TUI cursor positioning frames
  if (chunk.includes('\x1b[?1049h') || chunk.includes('\x1b[2J') || chunk.includes('\x1b[H')) {
    return chunk;
  }

  const parts = chunk.split(ANSI_SEQ_RE);
  for (let i = 0; i < parts.length; i += 2) {
    const seg = parts[i];
    if (!seg) continue;

    const spans: Array<{ start: number; end: number; open: string; prio: number }> = [];
    for (let prio = 0; prio < compiled.length; prio++) {
      const rule = compiled[prio];
      rule.re.lastIndex = 0;
      let m: RegExpExecArray | null;
      while ((m = rule.re.exec(seg)) !== null) {
        if (m[0].length === 0) {
          rule.re.lastIndex += 1;
          continue;
        }
        spans.push({ start: m.index, end: m.index + m[0].length, open: rule.open, prio });
        if (spans.length > 500) break;
      }
    }
    if (spans.length === 0) continue;

    spans.sort((a, b) => a.start - b.start || a.prio - b.prio);
    let out = '';
    let cursor = 0;
    for (const sp of spans) {
      if (sp.start < cursor) continue;
      if (sp.start > cursor) out += seg.slice(cursor, sp.start);
      out += `${sp.open}${seg.slice(sp.start, sp.end)}\x1b[39;22m`;
      cursor = sp.end;
    }
    if (cursor < seg.length) out += seg.slice(cursor);
    parts[i] = out;
  }
  return parts.join('');
}

export interface TriggerRule {
  id: string;
  label: string;
  pattern: string;
  response: string;
  sendEnter: boolean;
  enabled: boolean;
}

export const DEFAULT_TRIGGERS: TriggerRule[] = [
  {
    id: 'ssh-yes',
    label: 'SSH 首次主机确认 (yes/no)',
    pattern: 'Are you sure you want to continue connecting',
    response: 'yes',
    sendEnter: true,
    enabled: false,
  },
  {
    id: 'press-enter',
    label: 'Press Enter to continue',
    pattern: 'Press Enter to continue',
    response: '',
    sendEnter: true,
    enabled: false,
  },
];

export function stripAnsi(raw: string): string {
  return raw.replace(ANSI_SEQ_RE, '');
}

// ── Parameterized Snippets {{var}} or {{var:default}} ──────────────────────

export interface SnippetVarSpec {
  name: string;
  defaultValue: string;
}

export function extractSnippetVars(template: string): SnippetVarSpec[] {
  const re = /\{\{\s*([^{}:]+?)(?::([^{}]*))?\s*\}\}/g;
  const seen = new Map<string, SnippetVarSpec>();
  let m: RegExpExecArray | null;
  while ((m = re.exec(template)) !== null) {
    const name = m[1].trim();
    if (!name || seen.has(name)) continue;
    seen.set(name, { name, defaultValue: (m[2] ?? '').trim() });
  }
  return Array.from(seen.values());
}

export function renderSnippetTemplate(
  template: string,
  values: Record<string, string>,
): string {
  return template.replace(
    /\{\{\s*([^{}:]+?)(?::([^{}]*))?\s*\}\}/g,
    (_full, rawName: string, rawDef?: string) => {
      const name = rawName.trim();
      const val = values[name];
      return val !== undefined ? val : (rawDef ?? '').trim();
    },
  );
}

// ── CWD Detection (OSC 7 / Terminal Title) ─────────────────────────────────

export function extractCwdFromOsc7(chunk: string): string | null {
  // OSC 7 format: \x1b]7;file://hostname/path/to/dir(\x07|\x1b\\)
  const re = /\x1b\]7;file:\/\/[^/\x07\x1b]*(\/[^\x07\x1b]*)(?:\x07|\x1b\\)/g;
  let last: string | null = null;
  let m: RegExpExecArray | null;
  while ((m = re.exec(chunk)) !== null) {
    try {
      last = decodeURIComponent(m[1]);
    } catch {
      last = m[1];
    }
  }
  return last;
}

export function extractCwdFromTitle(title: string): string | null {
  // Typical bash/zsh prompt title: "root@server: /etc/nginx" or "ubuntu@host:/var/log"
  const m = /:\s*(\/[^\s]*|~(?:\/[^\s]*)?)\s*$/.exec(title.trim());
  if (!m) return null;
  const raw = m[1].trim();
  return raw.startsWith('/') ? raw : null;
}

export function resolveRemoteCdPath(currentCwd: string, targetArg: string): string | null {
  const arg = targetArg.trim().replace(/^["']|["']$/g, '');
  if (!arg || arg === '-' || arg === '~' || arg.startsWith('~/') || arg.includes('$')) {
    return null;
  }
  if (arg.startsWith('/')) {
    return normalizePosixPath(arg);
  }
  const base = currentCwd.replace(/\/+$/, '');
  return normalizePosixPath(`${base}/${arg}`);
}

export function normalizePosixPath(path: string): string {
  const parts = path.split('/');
  const stack: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      stack.pop();
    } else {
      stack.push(part);
    }
  }
  return `/${stack.join('/')}`;
}

// ── Recursive Folder Drop File Collector ───────────────────────────────────

export interface DroppedUploadItem {
  file: File;
  relativePath: string;
}

interface WebkitEntryLike {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  file?: (cb: (f: File) => void, err?: (e: unknown) => void) => void;
  createReader?: () => {
    readEntries: (cb: (entries: WebkitEntryLike[]) => void, err?: (e: unknown) => void) => void;
  };
}

async function readAllDirEntries(entry: WebkitEntryLike): Promise<WebkitEntryLike[]> {
  if (!entry.createReader) return [];
  const reader = entry.createReader();
  const all: WebkitEntryLike[] = [];
  while (true) {
    const batch = await new Promise<WebkitEntryLike[]>((resolve, reject) => {
      reader.readEntries(resolve, reject);
    });
    if (batch.length === 0) break;
    all.push(...batch);
  }
  return all;
}

async function walkEntry(
  entry: WebkitEntryLike,
  prefix: string,
  out: DroppedUploadItem[],
): Promise<void> {
  if (entry.isFile && entry.file) {
    const f = await new Promise<File>((resolve, reject) => {
      entry.file!(resolve, reject);
    });
    const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
    out.push({ file: f, relativePath: rel });
  } else if (entry.isDirectory) {
    const nextPrefix = prefix ? `${prefix}/${entry.name}` : entry.name;
    const children = await readAllDirEntries(entry);
    for (const child of children) {
      await walkEntry(child, nextPrefix, out);
    }
  }
}

export async function collectDroppedUploadItems(
  dt: DataTransfer,
): Promise<DroppedUploadItem[]> {
  const items = dt.items;
  if (items && items.length > 0) {
    const entries: WebkitEntryLike[] = [];
    for (let i = 0; i < items.length; i++) {
      const it = items[i] as DataTransferItem & {
        webkitGetAsEntry?: () => WebkitEntryLike | null;
      };
      const entry = it.webkitGetAsEntry?.();
      if (entry) entries.push(entry);
    }
    if (entries.length > 0) {
      const out: DroppedUploadItem[] = [];
      for (const e of entries) {
        await walkEntry(e, '', out);
      }
      if (out.length > 0) return out;
    }
  }
  return Array.from(dt.files || []).map((f) => ({
    file: f,
    relativePath: (f as File & { webkitRelativePath?: string }).webkitRelativePath || f.name,
  }));
}
