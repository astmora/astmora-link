import * as React from 'react';
import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import '@xterm/xterm/css/xterm.css';
import { ClipboardPaste, Copy, Eraser, TextSelect } from 'lucide-react';
import { IS_MAC, readClipboardText, writeClipboardText } from '../../lib/clipboard';
import { buildSshPtyWsUrl } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { AssetContextMenu, type ContextMenuEntry } from '../desktop/AssetContextMenu';
import {
  applyAnsiHighlight,
  extractCwdFromOsc7,
  extractCwdFromTitle,
  resolveTerminalTheme,
  stripAnsi,
  type CompiledHighlightRule,
  type TermThemeId,
  type TriggerRule,
} from '../SshTerminalUtils';
import type {
  AuthChallengePrompt,
  PendingAuthChallenge,
  PtyStatusInfo,
  TermEncoding,
} from './types';

export interface XtermPtyPaneProps {
  ptyId: string;
  assetId: string;
  accessKey: string;
  reconnectKey: number;
  visible: boolean;
  active: boolean;
  onFocusPane: () => void;
  themeId: TermThemeId;
  dark: boolean;
  fontSize: number;
  encoding: TermEncoding;
  copyOnSelect: boolean;
  rightClickPaste: boolean;
  highlightEnabled: boolean;
  compiledHighlights: CompiledHighlightRule[];
  triggersEnabled: boolean;
  triggerRules: TriggerRule[];
  recording: boolean;
  onRecordChunk: (text: string) => void;
  clearSignal: number;
  searchQuery: string;
  searchStep: { dir: 1 | -1; nonce: number } | null;
  onSearchStats?: (stats: { total: number; index: number }) => void;
  broadcastEnabled: boolean;
  onBroadcastInput: (sourcePtyId: string, data: string) => void;
  onCwdChange?: (cwd: string) => void;
  onTypedCd?: (targetArg: string) => void;
  onCopiedSelection?: () => void;
  onStatusChange: (status: PtyStatusInfo) => void;
  onBindSender: (ptyId: string, fn: ((data: string) => void) | null) => void;
  onAuthChallenge: (challenge: PendingAuthChallenge | null) => void;
}

export function XtermPtyPane({
  ptyId,
  assetId,
  accessKey,
  reconnectKey,
  visible,
  active,
  onFocusPane,
  themeId,
  dark,
  fontSize,
  encoding,
  copyOnSelect,
  rightClickPaste,
  highlightEnabled,
  compiledHighlights,
  triggersEnabled,
  triggerRules,
  recording,
  onRecordChunk,
  clearSignal,
  searchQuery,
  searchStep,
  onSearchStats,
  broadcastEnabled,
  onBroadcastInput,
  onCwdChange,
  onTypedCd,
  onCopiedSelection,
  onStatusChange,
  onBindSender,
  onAuthChallenge,
}: XtermPtyPaneProps) {
  const containerRef = React.useRef<HTMLDivElement | null>(null);
  const termRef = React.useRef<Terminal | null>(null);
  const fitRef = React.useRef<FitAddon | null>(null);
  const wsRef = React.useRef<WebSocket | null>(null);
  const searchMatchIdxRef = React.useRef<number>(0);
  const lastSearchQueryRef = React.useRef<string>('');
  const typedLineBufRef = React.useRef<string>('');
  const triggerCooldownRef = React.useRef<Record<string, number>>({});
  const inAltScreenRef = React.useRef<boolean>(false);
  const sendInputRef = React.useRef<((data: string) => void) | null>(null);
  const [termMenu, setTermMenu] = React.useState<{
    x: number;
    y: number;
    hasSelection: boolean;
  } | null>(null);

  const encodingRef = React.useRef(encoding);
  encodingRef.current = encoding;
  const copyOnSelectRef = React.useRef(copyOnSelect);
  copyOnSelectRef.current = copyOnSelect;
  const rightClickPasteRef = React.useRef(rightClickPaste);
  rightClickPasteRef.current = rightClickPaste;
  const highlightOnRef = React.useRef(highlightEnabled);
  highlightOnRef.current = highlightEnabled;
  const highlightsRef = React.useRef(compiledHighlights);
  highlightsRef.current = compiledHighlights;
  const triggersOnRef = React.useRef(triggersEnabled);
  triggersOnRef.current = triggersEnabled;
  const triggersRef = React.useRef(triggerRules);
  triggersRef.current = triggerRules;
  const recordingRef = React.useRef(recording);
  recordingRef.current = recording;
  const recordCbRef = React.useRef(onRecordChunk);
  recordCbRef.current = onRecordChunk;
  const broadcastRef = React.useRef(broadcastEnabled);
  broadcastRef.current = broadcastEnabled;
  const broadcastCbRef = React.useRef(onBroadcastInput);
  broadcastCbRef.current = onBroadcastInput;
  const searchStatsRef = React.useRef(onSearchStats);
  searchStatsRef.current = onSearchStats;
  const cwdCbRef = React.useRef(onCwdChange);
  cwdCbRef.current = onCwdChange;
  const typedCdCbRef = React.useRef(onTypedCd);
  typedCdCbRef.current = onTypedCd;
  const copiedCbRef = React.useRef(onCopiedSelection);
  copiedCbRef.current = onCopiedSelection;
  const statusCbRef = React.useRef(onStatusChange);
  statusCbRef.current = onStatusChange;
  const bindCbRef = React.useRef(onBindSender);
  bindCbRef.current = onBindSender;
  const authChallengeCbRef = React.useRef(onAuthChallenge);
  authChallengeCbRef.current = onAuthChallenge;

  React.useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    const preset = resolveTerminalTheme(themeId, dark);
    term.options.fontSize = fontSize;
    term.options.theme = preset.theme;
    try {
      fitRef.current?.fit();
      const ws = wsRef.current;
      if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
      }
    } catch {
      // ignore
    }
  }, [fontSize, themeId, dark]);

  React.useEffect(() => {
    if (clearSignal > 0 && active) {
      termRef.current?.clear();
    }
  }, [clearSignal, active]);

  React.useEffect(() => {
    if (!visible) return;
    const t = window.setTimeout(() => {
      try {
        fitRef.current?.fit();
        const term = termRef.current;
        const ws = wsRef.current;
        if (term && ws && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
        }
        if (active) term?.focus();
      } catch {
        // ignore
      }
    }, 30);
    return () => window.clearTimeout(t);
  }, [visible, active]);

  // Scrollback search
  React.useEffect(() => {
    if (!visible || !active) return;
    const term = termRef.current;
    const q = searchQuery.trim().toLowerCase();
    if (!term || !q) {
      lastSearchQueryRef.current = '';
      searchMatchIdxRef.current = 0;
      searchStatsRef.current?.({ total: 0, index: 0 });
      return;
    }

    const buf = term.buffer.active;
    const matches: Array<{ row: number; col: number }> = [];
    for (let row = 0; row < buf.length; row++) {
      const lineText = buf.getLine(row)?.translateToString(true) ?? '';
      const lower = lineText.toLowerCase();
      let from = 0;
      while (from < lower.length) {
        const hit = lower.indexOf(q, from);
        if (hit < 0) break;
        matches.push({ row, col: hit });
        from = hit + Math.max(1, q.length);
      }
    }

    if (matches.length === 0) {
      searchStatsRef.current?.({ total: 0, index: 0 });
      return;
    }

    if (lastSearchQueryRef.current !== q) {
      lastSearchQueryRef.current = q;
      searchMatchIdxRef.current = matches.length - 1;
    } else if (searchStep) {
      searchMatchIdxRef.current =
        (searchMatchIdxRef.current + searchStep.dir + matches.length) % matches.length;
    } else {
      searchMatchIdxRef.current = Math.min(searchMatchIdxRef.current, matches.length - 1);
    }

    const target = matches[searchMatchIdxRef.current];
    term.scrollToLine(Math.max(0, target.row - 4));
    term.select(target.col, target.row, q.length);
    searchStatsRef.current?.({
      total: matches.length,
      index: searchMatchIdxRef.current + 1,
    });
  }, [searchQuery, searchStep, visible, active]);

  React.useEffect(() => {
    const el = containerRef.current;
    if (!el || !accessKey.trim()) return;

    const preset = resolveTerminalTheme(themeId, dark);
    const term = new Terminal({
      cursorBlink: true,
      fontFamily: '"JetBrains Mono", "Cascadia Code", Menlo, Consolas, monospace',
      fontSize,
      theme: preset.theme,
      scrollback: 10000,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    try {
      fit.fit();
    } catch {
      // ignore
    }
    termRef.current = term;
    fitRef.current = fit;

    statusCbRef.current({ phase: 'connecting', message: '正在建立 SSH 会话…' });
    term.writeln('\x1b[90m[MoraLink SSH] 正在连接目标主机…\x1b[0m');

    const url = buildSshPtyWsUrl(accessKey, assetId, term.cols || 120, term.rows || 32);
    const ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    wsRef.current = ws;

    let pingTimer: number | null = null;
    let resizeTimer: number | null = null;
    let copyTimer: number | null = null;
    let closedByEffect = false;

    const sendInput = (data: string) => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'input', data }));
      }
    };
    sendInputRef.current = sendInput;
    bindCbRef.current(ptyId, sendInput);

    // Selection -> Auto Copy (classic terminal behavior)
    const selSub = term.onSelectionChange(() => {
      if (!copyOnSelectRef.current) return;
      const sel = term.getSelection();
      if (!sel) return;
      if (copyTimer !== null) window.clearTimeout(copyTimer);
      copyTimer = window.setTimeout(() => {
        const cur = term.getSelection();
        if (cur && navigator.clipboard?.writeText) {
          void navigator.clipboard.writeText(cur).then(() => {
            copiedCbRef.current?.();
          });
        }
      }, 140);
    });

    // Title change -> Follow CWD if shell puts path in terminal title
    const titleSub = term.onTitleChange((title) => {
      const detected = extractCwdFromTitle(title);
      if (detected) cwdCbRef.current?.(detected);
    });

    const dataDisposable = term.onData((data) => {
      sendInput(data);
      if (broadcastRef.current) {
        broadcastCbRef.current(ptyId, data);
      }
      // Track typed `cd` / `cd <path>` commands for shells without OSC 7
      if (data === '\r' || data === '\n') {
        const line = typedLineBufRef.current.trim();
        typedLineBufRef.current = '';
        if (line === 'cd' || line === 'cd ~') {
          typedCdCbRef.current?.('~');
        } else {
          const cdMatch = /^cd\s+(.+)$/.exec(line);
          if (cdMatch) {
            typedCdCbRef.current?.(cdMatch[1]);
          }
        }
      } else if (data === '\x7f' || data === '\b') {
        typedLineBufRef.current = typedLineBufRef.current.slice(0, -1);
      } else if (data === '\x03' || data === '\x15') {
        typedLineBufRef.current = '';
      } else if (data.length === 1 && data >= ' ') {
        typedLineBufRef.current = (typedLineBufRef.current + data).slice(-256);
      }
    });

    // Right click paste or native terminal context menu
    const onContextMenu = (ev: MouseEvent) => {
      if (ev.altKey && ev.shiftKey) return;
      ev.preventDefault();
      ev.stopPropagation();
      if (rightClickPasteRef.current) {
        void readClipboardText().then((txt) => {
          if (txt) {
            sendInput(txt);
            if (broadcastRef.current) broadcastCbRef.current(ptyId, txt);
          }
        });
        return;
      }
      setTermMenu({
        x: ev.clientX,
        y: ev.clientY,
        hasSelection: term.hasSelection(),
      });
    };
    el.addEventListener('contextmenu', onContextMenu);

    const sendResize = () => {
      try {
        fit.fit();
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
        }
      } catch {
        // ignore
      }
    };

    const resizeObserver = new ResizeObserver(() => {
      if (el.offsetWidth <= 0 || el.offsetHeight <= 0) return;
      if (resizeTimer !== null) window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(sendResize, 50);
    });
    resizeObserver.observe(el);

    ws.onopen = () => {
      pingTimer = window.setInterval(() => {
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: 'ping' }));
        }
      }, 20000);
    };

    const decoderUtf8 = new TextDecoder('utf-8', { fatal: false });
    let activeDecoderEnc = 'utf-8';
    let activeDecoder = decoderUtf8;
    const compiledTriggersCache = new Map<string, RegExp | null>();
    let hadError = false;
    let cleanExit = false;

    ws.onmessage = (ev) => {
      if (closedByEffect) return;
      if (ev.data instanceof ArrayBuffer) {
        const bytes = new Uint8Array(ev.data);
        const enc = encodingRef.current;
        if (enc !== activeDecoderEnc) {
          activeDecoderEnc = enc;
          try {
            activeDecoder = enc === 'utf-8' ? decoderUtf8 : new TextDecoder(enc, { fatal: false });
          } catch {
            activeDecoder = decoderUtf8;
          }
        }
        let decoded: string;
        try {
          decoded = activeDecoder.decode(bytes, { stream: true });
        } catch {
          decoded = decoderUtf8.decode(bytes, { stream: true });
        }

        // Track alternate-screen TUI mode (vim / htop / less / tmux) so highlights & triggers never interfere
        if (
          decoded.includes('\x1b[?1049h') ||
          decoded.includes('\x1b[?47h') ||
          decoded.includes('\x1b[?1047h')
        ) {
          inAltScreenRef.current = true;
        }
        if (
          decoded.includes('\x1b[?1049l') ||
          decoded.includes('\x1b[?47l') ||
          decoded.includes('\x1b[?1047l')
        ) {
          inAltScreenRef.current = false;
        }

        // Check OSC 7 CWD announcement
        const oscCwd = extractCwdFromOsc7(decoded);
        if (oscCwd) cwdCbRef.current?.(oscCwd);

        // Recording raw decoded text
        if (recordingRef.current) {
          recordCbRef.current(decoded);
        }

        // Auto-response triggers (skipped in alt-screen TUIs, with 2.5s per-rule cooldown)
        if (!inAltScreenRef.current && triggersOnRef.current && triggersRef.current.length > 0) {
          const plain = stripAnsi(decoded.length > 4096 ? decoded.slice(-4096) : decoded);
          const now = Date.now();
          for (const rule of triggersRef.current) {
            if (!rule.enabled || !rule.pattern.trim()) continue;
            const lastAt = triggerCooldownRef.current[rule.id] || 0;
            if (now - lastAt < 2500) continue;
            const cacheKey = `${rule.id}:${rule.pattern}`;
            if (!compiledTriggersCache.has(cacheKey)) {
              try {
                compiledTriggersCache.set(cacheKey, new RegExp(rule.pattern, 'i'));
              } catch {
                compiledTriggersCache.set(cacheKey, null);
              }
            }
            const re = compiledTriggersCache.get(cacheKey);
            const matched = re
              ? re.test(plain)
              : plain.toLowerCase().includes(rule.pattern.toLowerCase());
            if (matched) {
              triggerCooldownRef.current[rule.id] = now;
              const reply = rule.sendEnter ? `${rule.response}\r` : rule.response;
              window.setTimeout(() => sendInput(reply), 80);
            }
          }
        }

        // Apply regex keyword highlight when enabled (and not inside full-screen TUI or huge burst)
        if (
          !inAltScreenRef.current &&
          highlightOnRef.current &&
          highlightsRef.current.length > 0 &&
          decoded.length <= 16384
        ) {
          term.write(applyAnsiHighlight(decoded, highlightsRef.current));
        } else if (enc === 'utf-8') {
          term.write(bytes);
        } else {
          term.write(decoded);
        }
        return;
      }

      if (typeof ev.data === 'string') {
        try {
          const msg = JSON.parse(ev.data) as {
            type?: string;
            message?: string;
            host?: string;
            port?: number;
            username?: string;
            fingerprint?: string;
            keyType?: string;
            viaTunnel?: boolean;
            exitCode?: number;
            name?: string;
            instructions?: string;
            prompts?: AuthChallengePrompt[];
          };
          if (msg.type === 'connecting') {
            statusCbRef.current({
              phase: 'connecting',
              message: `连接 ${msg.username || 'root'}@${msg.host}:${msg.port}${msg.viaTunnel ? ' (隧道)' : ''}…`,
              viaTunnel: msg.viaTunnel,
            });
          } else if (msg.type === 'auth_challenge') {
            const prompts = Array.isArray(msg.prompts) ? msg.prompts : [];
            statusCbRef.current({
              phase: 'connecting',
              message: '等待 MFA/2FA 动态验证码…',
            });
            term.writeln(
              '\x1b[36m[MoraLink SSH] 服务器要求 MFA/2FA 二次验证，请在弹窗中输入动态码…\x1b[0m',
            );
            authChallengeCbRef.current({
              ptyId,
              name: msg.name || '',
              instructions: msg.instructions || '',
              prompts,
              submit: (responses: string[]) => {
                if (ws.readyState === WebSocket.OPEN) {
                  ws.send(JSON.stringify({ type: 'auth_response', responses }));
                }
                authChallengeCbRef.current(null);
              },
              cancel: () => {
                if (ws.readyState === WebSocket.OPEN) {
                  ws.send(JSON.stringify({ type: 'auth_cancel' }));
                }
                authChallengeCbRef.current(null);
              },
            });
          } else if (msg.type === 'ready') {
            authChallengeCbRef.current(null);
            statusCbRef.current({
              phase: 'ready',
              message: `${msg.username || 'root'}@${msg.host}:${msg.port}`,
              fingerprint: msg.fingerprint,
              keyType: msg.keyType,
              viaTunnel: msg.viaTunnel,
            });
            term.writeln(
              `\x1b[32m[MoraLink SSH] 已连接 ${msg.username || 'root'}@${msg.host}:${msg.port}${msg.viaTunnel ? ' · 加密隧道' : ''}\x1b[0m\r\n`,
            );
            sendResize();
            term.focus();
          } else if (msg.type === 'error') {
            hadError = true;
            authChallengeCbRef.current(null);
            const errText = msg.message || 'SSH 连接失败';
            statusCbRef.current({ phase: 'error', message: errText });
            term.writeln(`\r\n\x1b[31;1m[错误]\x1b[0m ${errText}`);
          } else if (msg.type === 'exit') {
            cleanExit = true;
            authChallengeCbRef.current(null);
            statusCbRef.current({
              phase: 'closed',
              message: `会话已结束 (exit ${msg.exitCode ?? 0})`,
            });
            term.writeln(`\r\n\x1b[33m[会话结束 · exit=${msg.exitCode ?? 0}]\x1b[0m`);
          }
        } catch {
          term.write(ev.data);
        }
      }
    };

    ws.onerror = () => {
      if (!closedByEffect && !hadError) {
        hadError = true;
        statusCbRef.current({ phase: 'error', message: 'WebSocket 终端通道异常' });
      }
    };

    ws.onclose = () => {
      if (!closedByEffect && !hadError && !cleanExit) {
        statusCbRef.current({ phase: 'closed', message: '连接已断开' });
      }
    };

    return () => {
      closedByEffect = true;
      sendInputRef.current = null;
      bindCbRef.current(ptyId, null);
      if (pingTimer !== null) window.clearInterval(pingTimer);
      if (resizeTimer !== null) window.clearTimeout(resizeTimer);
      if (copyTimer !== null) window.clearTimeout(copyTimer);
      el.removeEventListener('contextmenu', onContextMenu);
      resizeObserver.disconnect();
      selSub.dispose();
      titleSub.dispose();
      dataDisposable.dispose();
      try {
        if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'close' }));
        ws.close();
      } catch {
        // ignore
      }
      term.dispose();
      termRef.current = null;
      fitRef.current = null;
      wsRef.current = null;
    };
  }, [ptyId, assetId, accessKey, reconnectKey]);

  const bg = resolveTerminalTheme(themeId, dark).bg;
  const termMenuEntries: ContextMenuEntry[] = termMenu
    ? [
        {
          type: 'item',
          id: 'term-copy',
          label: '复制',
          icon: <Copy className="h-3.5 w-3.5" />,
          hint: IS_MAC ? '⌘C' : 'Ctrl+Shift+C',
          disabled: !termMenu.hasSelection,
          onSelect: () => {
            const sel = termRef.current?.getSelection();
            if (sel) {
              void writeClipboardText(sel).then((ok) => {
                if (ok) copiedCbRef.current?.();
              });
            }
            termRef.current?.focus();
          },
        },
        {
          type: 'item',
          id: 'term-paste',
          label: '粘贴',
          icon: <ClipboardPaste className="h-3.5 w-3.5" />,
          hint: IS_MAC ? '⌘V' : 'Ctrl+Shift+V',
          onSelect: () => {
            void readClipboardText().then((txt) => {
              if (txt) {
                sendInputRef.current?.(txt);
                if (broadcastRef.current) broadcastCbRef.current(ptyId, txt);
              }
            });
            termRef.current?.focus();
          },
        },
        { type: 'separator', id: 'term-sep' },
        {
          type: 'item',
          id: 'term-select-all',
          label: '全选',
          icon: <TextSelect className="h-3.5 w-3.5" />,
          onSelect: () => {
            termRef.current?.selectAll();
            termRef.current?.focus();
          },
        },
        {
          type: 'item',
          id: 'term-clear',
          label: '清屏',
          icon: <Eraser className="h-3.5 w-3.5" />,
          onSelect: () => {
            termRef.current?.clear();
            termRef.current?.focus();
          },
        },
      ]
    : [];

  return (
    <div
      onMouseDown={onFocusPane}
      style={{ backgroundColor: bg }}
      className={cn(
        'relative h-full w-full min-h-0 min-w-0 overflow-hidden px-1.5 py-1',
        !visible && 'hidden',
        active && 'ring-1 ring-inset ring-sky-500/40',
      )}
    >
      <div ref={containerRef} className="h-full w-full overflow-hidden" />
      <AssetContextMenu
        open={Boolean(termMenu)}
        x={termMenu?.x ?? 0}
        y={termMenu?.y ?? 0}
        entries={termMenuEntries}
        compact
        onClose={() => setTermMenu(null)}
      />
    </div>
  );
}
