import * as React from 'react';
import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import '@xterm/xterm/css/xterm.css';
import {
  CheckCircle2,
  Download,
  LayoutGrid,
  Loader2,
  Play,
  Plus,
  Radio,
  RotateCcw,
  Send,
  Sparkles,
  Terminal as TerminalIcon,
  Trash2,
  XCircle,
} from 'lucide-react';
import {
  assetBelongsToGroup,
  getGroupColorStyle,
  isAssetInDefaultGroup,
  isUserGroup,
  type AssetGroupSummary,
} from '../lib/groupsApi';
import {
  buildSshPtyWsUrl,
  formatOpsError,
  opsApi,
  type BatchExecHostResult,
  type OpsAssetRef,
  type OpsSnippet,
  type UnifiedBatchResponse,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Input, Label, Select } from './ui/input';
import {
  loadSavedTerminalTheme,
  resolveTerminalTheme,
  useDocumentDarkMode,
  type TermThemeId,
} from './SshTerminalUtils';

interface SshClusterWorkbenchProps {
  sshAssets: OpsAssetRef[];
  allAssets?: OpsAssetRef[];
  groups?: AssetGroupSummary[];
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

interface UnifiedRowDraft {
  id: string;
  assetId: string;
  driver: string;
  database: string;
  command: string;
}

function defaultDriverForAsset(a: OpsAssetRef): string {
  const k = (a.kind || '').toLowerCase();
  if (['mysql', 'postgres', 'sqlite', 'redis', 'docker', 'ssh'].includes(k)) return k;
  if (k === 'http' || k === 'custom') return 'http';
  return 'ssh';
}

function defaultProbeForDriver(driver: string): string {
  switch (driver) {
    case 'mysql':
      return 'SELECT VERSION() AS version, NOW() AS now_time';
    case 'postgres':
      return 'SELECT version(), NOW()';
    case 'sqlite':
      return "SELECT sqlite_version() AS version, COUNT(*) AS tables FROM sqlite_master WHERE type='table'";
    case 'redis':
      return 'INFO server';
    case 'docker':
      return 'ps -a';
    case 'http':
      return 'GET /';
    default:
      return 'hostname && uptime && df -h / | tail -n 1';
  }
}

function MiniClusterTerminal({
  asset,
  accessKey,
  reconnectKey,
  themeId,
  isDark,
  broadcastEnabled,
  onBroadcastInput,
  onBindSender,
}: {
  asset: OpsAssetRef;
  accessKey: string;
  reconnectKey: number;
  themeId: TermThemeId;
  isDark: boolean;
  broadcastEnabled: boolean;
  onBroadcastInput: (sourceId: string, data: string) => void;
  onBindSender: (assetId: string, fn: ((data: string) => void) | null) => void;
}) {
  const containerRef = React.useRef<HTMLDivElement | null>(null);
  const termRef = React.useRef<Terminal | null>(null);
  const [phase, setPhase] = React.useState<'connecting' | 'ready' | 'error' | 'closed'>('connecting');
  const [statusMsg, setStatusMsg] = React.useState('连接中…');

  const broadcastRef = React.useRef(broadcastEnabled);
  broadcastRef.current = broadcastEnabled;
  const broadcastCbRef = React.useRef(onBroadcastInput);
  broadcastCbRef.current = onBroadcastInput;
  const bindCbRef = React.useRef(onBindSender);
  bindCbRef.current = onBindSender;

  React.useEffect(() => {
    if (termRef.current) {
      termRef.current.options.theme = resolveTerminalTheme(themeId, isDark).theme;
    }
  }, [themeId, isDark]);

  React.useEffect(() => {
    const el = containerRef.current;
    if (!el || !accessKey.trim()) return;

    const preset = resolveTerminalTheme(themeId, isDark);
    const term = new Terminal({
      cursorBlink: true,
      fontFamily: '"JetBrains Mono", "Cascadia Code", Menlo, Consolas, monospace',
      fontSize: 12,
      theme: preset.theme,
      scrollback: 4000,
    });
    termRef.current = term;
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    try {
      fit.fit();
    } catch {
      // ignore
    }

    setPhase('connecting');
    setStatusMsg('正在连接…');
    term.writeln(`\x1b[90m[${asset.name}] 正在建立 SSH 会话…\x1b[0m`);

    const ws = new WebSocket(buildSshPtyWsUrl(accessKey, asset.id, term.cols || 80, term.rows || 24));
    ws.binaryType = 'arraybuffer';
    let closedByEffect = false;
    let pingTimer: number | null = null;

    const sendInput = (data: string) => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'input', data }));
      }
    };
    bindCbRef.current(asset.id, sendInput);

    const dataSub = term.onData((data) => {
      sendInput(data);
      if (broadcastRef.current) {
        broadcastCbRef.current(asset.id, data);
      }
    });

    let resizeTimer: number | null = null;
    let lastCols = 0;
    let lastRows = 0;
    let hadError = false;
    let cleanExit = false;

    const sendDebouncedResize = () => {
      if (el.offsetWidth <= 0 || el.offsetHeight <= 0) return;
      try {
        fit.fit();
        if (ws.readyState === WebSocket.OPEN && (term.cols !== lastCols || term.rows !== lastRows)) {
          lastCols = term.cols;
          lastRows = term.rows;
          ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
        }
      } catch {
        // ignore
      }
    };

    const ro = new ResizeObserver(() => {
      if (resizeTimer !== null) window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(sendDebouncedResize, 60);
    });
    ro.observe(el);

    ws.onopen = () => {
      pingTimer = window.setInterval(() => {
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: 'ping' }));
        }
      }, 20000);
    };

    ws.onmessage = (ev) => {
      if (closedByEffect) return;
      if (ev.data instanceof ArrayBuffer) {
        term.write(new Uint8Array(ev.data));
        return;
      }
      if (typeof ev.data === 'string') {
        try {
          const msg = JSON.parse(ev.data) as { type?: string; message?: string; host?: string; port?: number };
          if (msg.type === 'ready') {
            setPhase('ready');
            setStatusMsg(`${msg.host}:${msg.port}`);
            sendDebouncedResize();
          } else if (msg.type === 'error') {
            hadError = true;
            setPhase('error');
            setStatusMsg(msg.message || '连接失败');
            term.writeln(`\r\n\x1b[31m[错误] ${msg.message || '连接失败'}\x1b[0m`);
          } else if (msg.type === 'exit') {
            cleanExit = true;
            setPhase('closed');
            setStatusMsg('会话已结束');
          }
        } catch {
          term.write(ev.data);
        }
      }
    };
    ws.onerror = () => {
      if (!closedByEffect && !hadError) {
        hadError = true;
        setPhase('error');
        setStatusMsg('WebSocket 异常');
      }
    };
    ws.onclose = () => {
      if (!closedByEffect && !hadError && !cleanExit) {
        setPhase('closed');
        setStatusMsg('已断开');
      }
    };

    return () => {
      closedByEffect = true;
      bindCbRef.current(asset.id, null);
      if (pingTimer !== null) window.clearInterval(pingTimer);
      if (resizeTimer !== null) window.clearTimeout(resizeTimer);
      ro.disconnect();
      dataSub.dispose();
      try {
        if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'close' }));
        ws.close();
      } catch {
        // ignore
      }
      term.dispose();
      termRef.current = null;
    };
    // Keep themeId out of WS teardown deps so switching themes never kills active SSH sessions
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [asset.id, accessKey, reconnectKey]);

  const preset = resolveTerminalTheme(themeId, isDark);

  return (
    <div className="flex min-h-0 flex-col overflow-hidden rounded-lg border bg-card">
      <div className="flex items-center justify-between gap-2 border-b bg-muted/40 px-2.5 py-1 text-[11px]">
        <div className="flex min-w-0 items-center gap-1.5">
          <span
            className={cn(
              'h-2 w-2 shrink-0 rounded-full',
              phase === 'ready'
                ? 'bg-emerald-500'
                : phase === 'error'
                  ? 'bg-destructive'
                  : 'bg-amber-500',
            )}
          />
          <span className="truncate font-semibold">{asset.name}</span>
          <span className="truncate font-mono text-[10px] text-muted-foreground">{statusMsg}</span>
        </div>
      </div>
      <div
        ref={containerRef}
        style={{ backgroundColor: preset.bg }}
        className="min-h-0 flex-1 overflow-hidden px-1 py-0.5"
      />
    </div>
  );
}

export function SshClusterWorkbench({
  sshAssets,
  allAssets,
  groups = [],
  accessKey,
  onNotify,
}: SshClusterWorkbenchProps) {
  const [mode, setMode] = React.useState<'batch' | 'unified' | 'grid'>('batch');
  const [mountedGrid, setMountedGrid] = React.useState(false);
  React.useEffect(() => {
    if (mode === 'grid') setMountedGrid(true);
  }, [mode]);
  const [selectedIds, setSelectedIds] = React.useState<string[]>(() =>
    sshAssets.slice(0, 4).map((a) => a.id),
  );
  const [snippets, setSnippets] = React.useState<OpsSnippet[]>([]);

  const opsAssets = React.useMemo(() => {
    const src = allAssets && allAssets.length > 0 ? allAssets : sshAssets;
    return src.filter((a) =>
      [
        'ssh',
        'server',
        'nas',
        'router',
        'edge',
        'mysql',
        'postgres',
        'sqlite',
        'redis',
        'docker',
        'http',
        'custom',
      ].includes((a.kind || '').toLowerCase()),
    );
  }, [allAssets, sshAssets]);

  // Unified multi-protocol batch state
  const [unifiedRows, setUnifiedRows] = React.useState<UnifiedRowDraft[]>(() =>
    sshAssets.slice(0, 2).map((a, idx) => {
      const drv = defaultDriverForAsset(a);
      return {
        id: `u-${idx}-${a.id}`,
        assetId: a.id,
        driver: drv,
        database: '',
        command: defaultProbeForDriver(drv),
      };
    }),
  );
  const [unifiedRunning, setUnifiedRunning] = React.useState(false);
  const [unifiedResult, setUnifiedResult] = React.useState<UnifiedBatchResponse | null>(null);

  // Batch Exec state
  const [command, setCommand] = React.useState('hostname && uptime && df -h / | tail -n 1');
  const [timeoutSecs, setTimeoutSecs] = React.useState('30');
  const [running, setRunning] = React.useState(false);
  const [results, setResults] = React.useState<BatchExecHostResult[]>([]);

  // Multi-Host Grid Terminal + Broadcast state
  const [broadcastEnabled, setBroadcastEnabled] = React.useState(true);
  const [broadcastLine, setBroadcastLine] = React.useState('');
  const [gridReconnectKey, setGridReconnectKey] = React.useState(1);
  const gridSendersRef = React.useRef<Record<string, (data: string) => void>>({});

  React.useEffect(() => {
    const validIds = new Set(sshAssets.map((a) => a.id));
    setSelectedIds((prev) => {
      const next = prev.filter((id) => validIds.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [sshAssets]);

  React.useEffect(() => {
    if (!accessKey.trim()) return;
    void opsApi
      .listSnippets(accessKey)
      .then(setSnippets)
      .catch(() => {});
  }, [accessKey]);

  const toggleId = (id: string) => {
    setSelectedIds((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  };

  const handleBatchRun = async (e: React.FormEvent) => {
    e.preventDefault();
    if (selectedIds.length === 0) {
      onNotify('请至少勾选一台 SSH 主机', 'error');
      return;
    }
    if (!command.trim()) return;
    setRunning(true);
    try {
      const res = await opsApi.sshBatchExec(accessKey, {
        assetIds: selectedIds,
        command: command.trim(),
        timeoutSecs: Number(timeoutSecs) || 30,
      });
      setResults(res);
      const okCount = res.filter((r) => r.ok).length;
      onNotify(`批量执行完成：${okCount}/${res.length} 台成功`);
    } catch (err) {
      onNotify(`批量执行失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setRunning(false);
    }
  };

  const exportResults = () => {
    if (results.length === 0) return;
    const text = results
      .map(
        (r) =>
          `=== ${r.assetName || r.assetId} (${r.ok ? 'OK' : 'FAIL'} · exit=${r.exitCode} · ${r.elapsedMs}ms) ===\n${r.stdout || r.stderr || r.error || '(无输出)'}\n`,
      )
      .join('\n');
    const blob = new Blob([text], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `batch-exec-${Date.now()}.txt`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
  };

  const handleBindGridSender = React.useCallback(
    (id: string, fn: ((data: string) => void) | null) => {
      if (fn) gridSendersRef.current[id] = fn;
      else delete gridSendersRef.current[id];
    },
    [],
  );

  const handleGridBroadcast = React.useCallback((sourceId: string, data: string) => {
    for (const [id, fn] of Object.entries(gridSendersRef.current)) {
      if (id !== sourceId) fn(data);
    }
  }, []);

  const sendBroadcastLine = (e: React.FormEvent) => {
    e.preventDefault();
    if (!broadcastLine.trim()) return;
    const payload = `${broadcastLine}\r`;
    for (const fn of Object.values(gridSendersRef.current)) {
      fn(payload);
    }
    setBroadcastLine('');
  };

  const handleRunUnifiedBatch = async () => {
    const valid = unifiedRows.filter((r) => r.assetId && r.command.trim());
    if (valid.length === 0) {
      onNotify('请至少添加一条有效的跨资产巡检任务', 'error');
      return;
    }
    setUnifiedRunning(true);
    try {
      const res = await opsApi.unifiedBatch(accessKey, {
        items: valid.map((r) => ({
          asset: r.assetId,
          type: r.driver || undefined,
          database: r.database.trim() || undefined,
          command: r.command.trim(),
          timeoutSecs: Number(timeoutSecs) || 30,
        })),
        source: 'web',
      });
      setUnifiedResult(res);
      onNotify(
        `跨资产并发巡检完成：${res.succeeded} 成功 / ${res.blocked} 策略拦截 / ${res.failed} 失败`,
        res.ok ? 'default' : 'error',
      );
    } catch (err) {
      onNotify(`跨资产批处理失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setUnifiedRunning(false);
    }
  };

  const loadOpsProbesForAssets = (targetAssets: OpsAssetRef[], label?: string) => {
    const next = targetAssets.slice(0, 20).map((a, idx) => {
      const drv = defaultDriverForAsset(a);
      return {
        id: `probe-${idx}-${a.id}`,
        assetId: a.id,
        driver: drv,
        database: '',
        command: defaultProbeForDriver(drv),
      };
    });
    if (next.length === 0) {
      onNotify(
        label ? `分组「${label}」暂无可巡检的运维资产` : '暂无可巡检的运维资产（SSH/SQL/Redis/Docker）',
        'error',
      );
      return;
    }
    setUnifiedRows(next);
    if (label) {
      onNotify(`已按「${label}」填充 ${next.length} 项健康探针`);
    }
  };

  const loadAllOpsHealthProbes = () => loadOpsProbesForAssets(opsAssets);

  const defaultSshIds = React.useMemo(
    () => sshAssets.filter((a) => isAssetInDefaultGroup(a, groups)).map((a) => a.id),
    [sshAssets, groups],
  );
  const defaultOpsAssets = React.useMemo(
    () => opsAssets.filter((a) => isAssetInDefaultGroup(a, groups)),
    [opsAssets, groups],
  );

  const isDark = useDocumentDarkMode();
  const gridAssets = sshAssets.filter((a) => selectedIds.includes(a.id)).slice(0, 4);
  const themeId = React.useMemo(() => loadSavedTerminalTheme(), []);

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      {/* Header bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card/80 px-4 py-2 text-xs">
        <div className="flex items-center gap-2">
          <LayoutGrid className="h-4 w-4 text-sky-500" />
          <span className="font-semibold">SSH 集群批量执行 & 多主机同屏终端</span>
          <Badge variant="outline" className="font-mono text-[10px]">
            已选 {selectedIds.length} / {sshAssets.length} 台
          </Badge>
        </div>
        <div className="flex items-center rounded-md bg-muted/60 p-0.5 text-[11px]">
          <button
            type="button"
            onClick={() => setMode('batch')}
            className={cn(
              'rounded px-2.5 py-1 transition-colors',
              mode === 'batch'
                ? 'bg-background font-medium text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            SSH 批量执行
          </button>
          <button
            type="button"
            onClick={() => setMode('unified')}
            className={cn(
              'rounded px-2.5 py-1 transition-colors',
              mode === 'unified'
                ? 'bg-background font-medium text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            跨资产统一巡检 (多协议)
          </button>
          <button
            type="button"
            onClick={() => setMode('grid')}
            className={cn(
              'rounded px-2.5 py-1 transition-colors',
              mode === 'grid'
                ? 'bg-background font-medium text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            多主机同屏终端 (最多 4 格)
          </button>
        </div>
      </div>

      {/* Host selection strip (SSH batch & grid modes) */}
      {mode !== 'unified' && (
      <div className="flex flex-wrap items-center gap-1.5 border-b bg-muted/20 px-4 py-2 text-xs">
        <span className="text-[11px] font-medium text-muted-foreground">目标主机：</span>
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="h-6 px-2 text-[11px]"
          onClick={() =>
            setSelectedIds(
              selectedIds.length === sshAssets.length ? [] : sshAssets.map((a) => a.id),
            )
          }
        >
          {selectedIds.length === sshAssets.length ? '全不选' : '全选'}
        </Button>
        {groups.length > 0 &&
          groups
            .filter(isUserGroup)
            .map((grp) => ({
              grp,
              memberIds: sshAssets
                .filter((a) => assetBelongsToGroup(a, grp))
                .map((a) => a.id),
            }))
            .filter((x) => x.memberIds.length > 0)
            .map(({ grp, memberIds }) => {
              const style = getGroupColorStyle(grp.color);
              const allIn =
                memberIds.length > 0 && memberIds.every((id) => selectedIds.includes(id));
              return (
                <button
                  key={`grp-${grp.id}`}
                  type="button"
                  title={allIn ? `取消选择「${grp.name}」分组主机` : `仅选「${grp.name}」分组主机`}
                  onClick={() =>
                    setSelectedIds(
                      allIn
                        ? selectedIds.filter((id) => !memberIds.includes(id))
                        : memberIds,
                    )
                  }
                  className={cn(
                    'inline-flex h-6 items-center gap-1 rounded border px-2 text-[10.5px] font-medium transition-colors',
                    allIn
                      ? style.badge
                      : 'border-border/75 bg-background/70 text-muted-foreground hover:text-foreground',
                  )}
                >
                  <span className={cn('h-1.5 w-1.5 rounded-full', style.dot)} />
                  <span>{grp.name}</span>
                  <span className="font-mono text-[9.5px] opacity-75">({memberIds.length})</span>
                </button>
              );
            })}
        {defaultSshIds.length > 0 && (() => {
          const allDefaultIn = defaultSshIds.every((id) => selectedIds.includes(id));
          return (
            <button
              type="button"
              title={allDefaultIn ? '取消选择默认分组主机' : '仅选默认分组主机'}
              onClick={() =>
                setSelectedIds(
                  allDefaultIn
                    ? selectedIds.filter((id) => !defaultSshIds.includes(id))
                    : defaultSshIds,
                )
              }
              className={cn(
                'inline-flex h-6 items-center gap-1 rounded border px-2 text-[10.5px] font-medium transition-colors',
                allDefaultIn
                  ? 'border-primary/50 bg-primary/10 text-foreground'
                  : 'border-border/75 bg-background/70 text-muted-foreground hover:text-foreground',
              )}
            >
              <span>默认分组</span>
              <span className="font-mono text-[9.5px] opacity-75">({defaultSshIds.length})</span>
            </button>
          );
        })()}
        {sshAssets.length === 0 ? (
          <span className="text-muted-foreground">暂无可用 SSH / 服务器资产</span>
        ) : (
          sshAssets.map((a) => {
            const on = selectedIds.includes(a.id);
            return (
              <button
                key={a.id}
                type="button"
                onClick={() => toggleId(a.id)}
                className={cn(
                  'flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] transition-colors',
                  on
                    ? 'border-sky-500/60 bg-sky-500/15 font-medium text-foreground'
                    : 'border-border bg-background text-muted-foreground hover:text-foreground',
                )}
              >
                <span
                  className={cn(
                    'h-1.5 w-1.5 rounded-full',
                    a.online ? 'bg-emerald-500' : 'bg-muted-foreground/40',
                  )}
                />
                <span>{a.name}</span>
              </button>
            );
          })
        )}
      </div>
      )}

      {/* Mode 1: Batch Command Execution */}
      {mode === 'batch' && (
        <div className="flex min-h-0 flex-1 flex-col overflow-hidden p-4 gap-3">
          <form onSubmit={handleBatchRun} className="space-y-2 rounded-lg border bg-card p-3 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <Label className="text-xs">批量执行 Shell 脚本（并发下发到所有已选主机）</Label>
              {snippets.length > 0 && (
                <div className="flex flex-wrap items-center gap-1">
                  {snippets.slice(0, 5).map((s) => (
                    <button
                      key={s.id}
                      type="button"
                      onClick={() => setCommand(s.command)}
                      className="rounded bg-muted px-2 py-0.5 text-[10.5px] text-muted-foreground hover:bg-accent hover:text-foreground"
                    >
                      {s.name}
                    </button>
                  ))}
                </div>
              )}
            </div>
            <textarea
              value={command}
              onChange={(e) => setCommand(e.target.value)}
              rows={3}
              placeholder="输入要在所选全部服务器上并发执行的命令…"
              className="w-full rounded-md border bg-background p-2 font-mono text-xs outline-none focus:ring-1 focus:ring-ring"
            />
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 text-[11px] text-muted-foreground">
                <span>单机超时(s):</span>
                <Input
                  value={timeoutSecs}
                  onChange={(e) => setTimeoutSecs(e.target.value)}
                  className="h-7 w-16 font-mono text-xs"
                />
              </div>
              <div className="flex items-center gap-2">
                {results.length > 0 && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={exportResults}
                  >
                    <Download className="h-3.5 w-3.5" />
                    导出结果
                  </Button>
                )}
                <Button
                  type="submit"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={running || selectedIds.length === 0}
                >
                  {running ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Play className="h-3.5 w-3.5" />
                  )}
                  并发执行 ({selectedIds.length} 台)
                </Button>
              </div>
            </div>
          </form>

          {/* Per-host results */}
          <div className="min-h-0 flex-1 space-y-2.5 overflow-y-auto">
            {results.length > 0 && (
              <div className="flex items-center gap-3 text-xs">
                <Badge variant="success" className="text-[11px]">
                  成功 {results.filter((r) => r.ok).length}
                </Badge>
                <Badge
                  variant={results.some((r) => !r.ok) ? 'destructive' : 'secondary'}
                  className="text-[11px]"
                >
                  失败 {results.filter((r) => !r.ok).length}
                </Badge>
              </div>
            )}

            {results.map((r) => (
              <div key={r.assetId} className="overflow-hidden rounded-lg border bg-card">
                <div className="flex items-center justify-between gap-2 border-b bg-muted/30 px-3 py-1.5 text-xs">
                  <div className="flex items-center gap-2">
                    {r.ok ? (
                      <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                    ) : (
                      <XCircle className="h-3.5 w-3.5 text-destructive" />
                    )}
                    <span className="font-semibold">{r.assetName || r.assetId}</span>
                    <Badge
                      variant={r.ok ? 'success' : 'destructive'}
                      className="font-mono text-[10px]"
                    >
                      exit {r.exitCode}
                    </Badge>
                  </div>
                  <span className="font-mono text-[10.5px] text-muted-foreground">
                    {r.elapsedMs}ms
                  </span>
                </div>
                <pre className="max-h-56 overflow-auto bg-muted/25 dark:bg-[#14171d] p-2.5 font-mono text-[11px] text-foreground">
                  {r.error || r.stdout || r.stderr || '(无输出)'}
                </pre>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Mode 1.5: Unified Multi-Protocol Batch Diagnostics */}
      {mode === 'unified' && (
        <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-hidden p-4">
          <div className="space-y-2.5 rounded-lg border bg-card p-3 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <div className="font-semibold">跨资产多协议并发批处理 (/api/v1/ops/batch)</div>
                <div className="text-[11px] text-muted-foreground">
                  同一次提交并发诊断 SSH、MySQL、PostgreSQL、SQLite、Redis 与 Docker，每条独立走类型断言、硬护栏策略与审计记录
                </div>
              </div>
              <div className="flex items-center gap-1.5">
                <Button type="button" size="sm" variant="outline" className="h-7 text-xs" onClick={loadAllOpsHealthProbes}>
                  <Sparkles className="h-3.5 w-3.5 text-amber-500" />
                  一键填充全资产健康探针
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 text-xs"
                  onClick={() => {
                    const first = opsAssets[0];
                    const drv = first ? defaultDriverForAsset(first) : 'ssh';
                    setUnifiedRows((prev) => [
                      ...prev,
                      {
                        id: `u-${Date.now()}`,
                        assetId: first?.id || '',
                        driver: drv,
                        database: '',
                        command: defaultProbeForDriver(drv),
                      },
                    ]);
                  }}
                >
                  <Plus className="h-3.5 w-3.5" />
                  添加行
                </Button>
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={unifiedRunning || unifiedRows.length === 0}
                  onClick={() => void handleRunUnifiedBatch()}
                >
                  {unifiedRunning ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Play className="h-3.5 w-3.5" />}
                  并发巡检 ({unifiedRows.length})
                </Button>
              </div>
            </div>

            {(groups.length > 0 || defaultOpsAssets.length > 0) && (
              <div className="flex flex-wrap items-center gap-1.5 border-t border-border/60 pt-2">
                <span className="text-[11px] font-medium text-muted-foreground">按分组快速填充：</span>
                {groups
                  .filter(isUserGroup)
                  .map((grp) => ({
                    grp,
                    members: opsAssets.filter((a) => assetBelongsToGroup(a, grp)),
                  }))
                  .filter((x) => x.members.length > 0)
                  .map(({ grp, members }) => {
                    const style = getGroupColorStyle(grp.color);
                    return (
                      <button
                        key={`unified-grp-${grp.id}`}
                        type="button"
                        onClick={() => loadOpsProbesForAssets(members, grp.name)}
                        className="inline-flex h-6 items-center gap-1 rounded border border-border/75 bg-background/70 px-2 text-[10.5px] font-medium text-muted-foreground transition-colors hover:border-primary/40 hover:text-foreground"
                      >
                        <span className={cn('h-1.5 w-1.5 rounded-full', style.dot)} />
                        <span>{grp.name}</span>
                        <span className="font-mono text-[9.5px] opacity-75">({members.length})</span>
                      </button>
                    );
                  })}
                {defaultOpsAssets.length > 0 && (
                  <button
                    type="button"
                    onClick={() => loadOpsProbesForAssets(defaultOpsAssets, '默认分组')}
                    className="inline-flex h-6 items-center gap-1 rounded border border-border/75 bg-background/70 px-2 text-[10.5px] font-medium text-muted-foreground transition-colors hover:border-primary/40 hover:text-foreground"
                  >
                    <span>默认分组</span>
                    <span className="font-mono text-[9.5px] opacity-75">
                      ({defaultOpsAssets.length})
                    </span>
                  </button>
                )}
              </div>
            )}

            <div className="max-h-56 space-y-1.5 overflow-y-auto">
              {unifiedRows.map((row) => (
                <div key={row.id} className="grid grid-cols-12 items-center gap-1.5">
                  <Select
                    value={row.assetId}
                    onChange={(e) => {
                      const nextAsset = opsAssets.find((a) => a.id === e.target.value);
                      const nextDrv = nextAsset ? defaultDriverForAsset(nextAsset) : row.driver;
                      setUnifiedRows((prev) =>
                        prev.map((x) =>
                          x.id === row.id
                            ? {
                                ...x,
                                assetId: e.target.value,
                                driver: nextDrv,
                                command: defaultProbeForDriver(nextDrv),
                              }
                            : x,
                        ),
                      );
                    }}
                    className="col-span-3 h-7 text-xs"
                  >
                    <option value="">选择资产…</option>
                    {opsAssets.map((a) => (
                      <option key={a.id} value={a.id}>
                        {a.name} ({a.kind})
                      </option>
                    ))}
                  </Select>
                  <Select
                    value={row.driver}
                    onChange={(e) =>
                      setUnifiedRows((prev) =>
                        prev.map((x) => (x.id === row.id ? { ...x, driver: e.target.value } : x)),
                      )
                    }
                    className="col-span-2 h-7 font-mono text-xs"
                  >
                    <option value="ssh">ssh</option>
                    <option value="mysql">mysql</option>
                    <option value="postgres">postgres</option>
                    <option value="sqlite">sqlite</option>
                    <option value="redis">redis</option>
                    <option value="docker">docker</option>
                    <option value="http">http (generic)</option>
                  </Select>
                  <Input
                    value={row.database}
                    onChange={(e) =>
                      setUnifiedRows((prev) =>
                        prev.map((x) => (x.id === row.id ? { ...x, database: e.target.value } : x)),
                      )
                    }
                    placeholder="db (可选)"
                    className="col-span-2 h-7 font-mono text-xs"
                  />
                  <Input
                    value={row.command}
                    onChange={(e) =>
                      setUnifiedRows((prev) =>
                        prev.map((x) => (x.id === row.id ? { ...x, command: e.target.value } : x)),
                      )
                    }
                    placeholder="命令 / SQL / Redis / Docker 子命令"
                    className="col-span-4 h-7 font-mono text-xs"
                  />
                  <div className="col-span-1 flex justify-end">
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="h-7 w-7"
                      onClick={() => setUnifiedRows((prev) => prev.filter((x) => x.id !== row.id))}
                    >
                      <Trash2 className="h-3.5 w-3.5 text-muted-foreground hover:text-destructive" />
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          </div>

          <div className="min-h-0 flex-1 space-y-2.5 overflow-y-auto">
            {unifiedResult && (
              <>
                <div className="flex items-center gap-2 text-xs">
                  <Badge variant="success">成功 {unifiedResult.succeeded}</Badge>
                  <Badge variant={unifiedResult.blocked > 0 ? 'destructive' : 'secondary'}>
                    策略拦截 {unifiedResult.blocked}
                  </Badge>
                  <Badge variant={unifiedResult.failed > 0 ? 'destructive' : 'secondary'}>
                    失败 {unifiedResult.failed}
                  </Badge>
                </div>
                {unifiedResult.results.map((r, idx) => (
                  <div key={`${r.assetId}-${idx}`} className="overflow-hidden rounded-lg border bg-card">
                    <div className="flex items-center justify-between gap-2 border-b bg-muted/30 px-3 py-1.5 text-xs">
                      <div className="flex items-center gap-2">
                        {r.ok ? (
                          <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                        ) : (
                          <XCircle className="h-3.5 w-3.5 text-destructive" />
                        )}
                        <span className="font-semibold">{r.assetName || r.assetId}</span>
                        <Badge variant="outline" className="font-mono text-[10px]">
                          {r.driver || 'ops'}
                        </Badge>
                        <Badge variant={r.ok ? 'success' : 'destructive'} className="font-mono text-[10px]">
                          {r.status}
                        </Badge>
                      </div>
                      <span className="font-mono text-[10.5px] text-muted-foreground">{r.durationMs}ms</span>
                    </div>
                    <pre className="max-h-56 overflow-auto bg-muted/25 dark:bg-[#14171d] p-2.5 font-mono text-[11px] text-foreground">
                      {r.error
                        ? r.error
                        : r.stdout
                          ? r.stdout
                          : r.queryResult
                            ? JSON.stringify(
                                {
                                  columns: r.queryResult.columns.map((c) => c.name),
                                  rows: r.queryResult.rows.slice(0, 20),
                                  rowsAffected: r.queryResult.rowsAffected,
                                },
                                null,
                                2,
                              )
                            : r.data !== undefined
                              ? JSON.stringify(r.data, null, 2)
                              : '(无输出)'}
                    </pre>
                  </div>
                ))}
              </>
            )}
          </div>
        </div>
      )}

      {/* Mode 2: Multi-Host Live Split Terminal Grid + Cross-Host Broadcast (lazy keep-alive) */}
      {mountedGrid && (
        <div
          className={
            mode === 'grid' ? 'flex min-h-0 flex-1 flex-col overflow-hidden' : 'hidden'
          }
        >
          <div className="flex flex-wrap items-center gap-2 border-b bg-card/50 px-3 py-1.5 text-xs">
            <Button
              type="button"
              size="sm"
              variant={broadcastEnabled ? 'secondary' : 'outline'}
              className="h-7 text-xs"
              onClick={() => setBroadcastEnabled((v) => !v)}
            >
              <Radio className={cn('h-3.5 w-3.5', broadcastEnabled && 'text-emerald-500')} />
              跨主机键盘广播：{broadcastEnabled ? '已开启' : '已关闭'}
            </Button>

            <form onSubmit={sendBroadcastLine} className="flex flex-1 min-w-[200px] items-center gap-1.5">
              <Input
                value={broadcastLine}
                onChange={(e) => setBroadcastLine(e.target.value)}
                placeholder="输入命令按回车，同时广播发送到下方所有主机终端…"
                className="h-7 flex-1 font-mono text-xs"
              />
              <Button type="submit" size="sm" variant="outline" className="h-7 text-xs">
                <Send className="h-3 w-3" />
                广播执行
              </Button>
            </form>

            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 text-xs"
              onClick={() => setGridReconnectKey((k) => k + 1)}
            >
              <RotateCcw className="h-3 w-3" />
              全部重连
            </Button>
          </div>

          {gridAssets.length === 0 ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-2 text-xs text-muted-foreground">
              <TerminalIcon className="h-6 w-6 opacity-50" />
              <span>请在上方勾选 1～4 台 SSH 主机以开启同屏分格终端</span>
            </div>
          ) : (
            <div
              className={cn(
                'grid min-h-0 flex-1 gap-2 p-2',
                gridAssets.length === 1
                  ? 'grid-cols-1'
                  : gridAssets.length === 2
                    ? 'grid-cols-1 md:grid-cols-2'
                    : 'grid-cols-1 md:grid-cols-2 md:grid-rows-2',
              )}
            >
              {gridAssets.map((a) => (
                <MiniClusterTerminal
                  key={a.id}
                  asset={a}
                  accessKey={accessKey}
                  reconnectKey={gridReconnectKey}
                  themeId={themeId}
                  isDark={isDark}
                  broadcastEnabled={broadcastEnabled}
                  onBroadcastInput={handleGridBroadcast}
                  onBindSender={handleBindGridSender}
                />
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
