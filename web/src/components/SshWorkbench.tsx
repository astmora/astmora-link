import * as React from 'react';
import {
  Activity,
  Bot,
  ChevronDown,
  ChevronUp,
  Columns2,
  Highlighter,
  Info,
  KeyRound,
  Keyboard,
  LayoutGrid,
  Minus,
  Palette,
  Plus,
  Radio,
  RotateCcw,
  Rows2,
  Search,
  Settings2,
  SlidersHorizontal,
  Terminal as TerminalIcon,
  X,
  Zap,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type OpsCredentialView,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import {
  TERMINAL_THEMES,
  compileHighlightRules,
  loadSavedTerminalTheme,
  resolveTerminalTheme,
  type HighlightRule,
  type TermThemeId,
  type TriggerRule,
} from './SshTerminalUtils';
import { SshHostOpsPane, SshLiveMetricsStrip } from './ssh/SshLiveMetricsStrip';
import {
  SshConfigDialog,
  SshDeployKeyDialog,
  SshHighlightRulesDialog,
  SshMfaChallengeDialog,
  SshTriggerRulesDialog,
} from './ssh/SshSettingsModals';
import { SshSftpPane, type SshSftpPaneHandle } from './ssh/SshSftpPane';
import { SshSnippetsAndExecPane, SshVirtualKeysBar } from './ssh/SshSnippetsAndExecPane';
import { SshTunnelsPane } from './ssh/SshTunnelsPane';
import { XtermPtyPane } from './ssh/XtermPtyPane';
import {
  HIGHLIGHTS_STORAGE_KEY,
  PREFS_STORAGE_KEY,
  SPLIT_PCT_STORAGE_KEY,
  THEME_STORAGE_KEY,
  TRIGGERS_STORAGE_KEY,
  formatBytes,
  loadHighlightRules,
  loadPrefs,
  loadTriggerRules,
  type PaneLayout,
  type PendingAuthChallenge,
  type PtyStatusInfo,
  type PtySubSession,
  type SshViewMode,
  type SshWorkbenchProps,
  type TermEncoding,
  type TermPrefs,
} from './ssh/types';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Input, Select } from './ui/input';

const isNarrowViewport = () =>
  typeof window !== 'undefined' && window.innerWidth < 768;

export function SshWorkbench({
  asset,
  allSshAssets = [],
  accessKey,
  dark,
  active = true,
  onNotify,
  onBackToOverview,
  onOpenCluster,
  onOpenVault,
}: SshWorkbenchProps) {
  const [viewMode, setViewMode] = React.useState<SshViewMode>(() =>
    isNarrowViewport() ? 'terminal' : 'split',
  );
  const [mountedOps, setMountedOps] = React.useState(false);
  const [mountedTunnels, setMountedTunnels] = React.useState(false);
  React.useEffect(() => {
    if (viewMode === 'ops') setMountedOps(true);
    else if (viewMode === 'tunnels') setMountedTunnels(true);
  }, [viewMode]);
  const [configView, setConfigView] = React.useState<AssetOpsConfigView | null>(null);
  const [configLoaded, setConfigLoaded] = React.useState(false);

  // Draggable split width percentage
  const [splitPct, setSplitPct] = React.useState<number>(() => {
    const saved = Number(localStorage.getItem(SPLIT_PCT_STORAGE_KEY) || '58');
    return Number.isFinite(saved) && saved >= 25 && saved <= 80 ? saved : 58;
  });
  const splitContainerRef = React.useRef<HTMLDivElement | null>(null);
  const draggingSplitRef = React.useRef(false);
  const sftpRef = React.useRef<SshSftpPaneHandle | null>(null);

  // Terminal theme & preferences
  const [themeId, setThemeId] = React.useState<TermThemeId>(
    () => loadSavedTerminalTheme(THEME_STORAGE_KEY),
  );
  const [prefs, setPrefs] = React.useState<TermPrefs>(loadPrefs);
  const [highlightRules, setHighlightRules] = React.useState<HighlightRule[]>(loadHighlightRules);
  const [triggerRules, setTriggerRules] = React.useState<TriggerRule[]>(loadTriggerRules);

  // Modal visibility flags & MFA challenge
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [deployKeyOpen, setDeployKeyOpen] = React.useState(false);
  const [highlightDialogOpen, setHighlightDialogOpen] = React.useState(false);
  const [triggerDialogOpen, setTriggerDialogOpen] = React.useState(false);
  const [credentials, setCredentials] = React.useState<OpsCredentialView[]>([]);
  const [pendingChallenge, setPendingChallenge] = React.useState<PendingAuthChallenge | null>(null);

  // PTY multi-session & split layout
  const [ptys, setPtys] = React.useState<PtySubSession[]>([
    { id: 'pty-1', label: '终端 1', reconnectKey: 1 },
  ]);
  const [activePtyId, setActivePtyId] = React.useState('pty-1');
  const [secondaryPtyId, setSecondaryPtyId] = React.useState<string | null>(null);
  const [paneLayout, setPaneLayout] = React.useState<PaneLayout>('single');
  const [ptyStatuses, setPtyStatuses] = React.useState<Record<string, PtyStatusInfo>>({});
  const [fontSize, setFontSize] = React.useState(13);
  const [encoding, setEncoding] = React.useState<TermEncoding>('utf-8');
  const [recording, setRecording] = React.useState(false);
  const recordBufRef = React.useRef<string[]>([]);
  const [broadcastEnabled, setBroadcastEnabled] = React.useState(false);
  const [showVirtualKeys, setShowVirtualKeys] = React.useState(() => isNarrowViewport());
  const [snippetsCollapsed, setSnippetsCollapsed] = React.useState(() => isNarrowViewport());
  const [moreMenuOpen, setMoreMenuOpen] = React.useState(false);
  const moreMenuRef = React.useRef<HTMLDivElement | null>(null);
  const [clearSignal, setClearSignal] = React.useState(0);
  const [autoReconnectEnabled, setAutoReconnectEnabled] = React.useState(true);
  const [reconnectCountdown, setReconnectCountdown] = React.useState<number | null>(null);
  const ptySendersRef = React.useRef<Record<string, (data: string) => void>>({});

  // Terminal scrollback search
  const [termSearchOpen, setTermSearchOpen] = React.useState(false);
  const [termSearchQuery, setTermSearchQuery] = React.useState('');
  const [termSearchStep, setTermSearchStep] = React.useState<{
    dir: 1 | -1;
    nonce: number;
  } | null>(null);
  const [termSearchStats, setTermSearchStats] = React.useState({ total: 0, index: 0 });

  const compiledHighlights = React.useMemo(
    () => compileHighlightRules(highlightRules),
    [highlightRules],
  );

  React.useEffect(() => {
    localStorage.setItem(THEME_STORAGE_KEY, themeId);
  }, [themeId]);
  React.useEffect(() => {
    localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify(prefs));
  }, [prefs]);
  React.useEffect(() => {
    localStorage.setItem(HIGHLIGHTS_STORAGE_KEY, JSON.stringify(highlightRules));
  }, [highlightRules]);
  React.useEffect(() => {
    localStorage.setItem(TRIGGERS_STORAGE_KEY, JSON.stringify(triggerRules));
  }, [triggerRules]);

  React.useEffect(() => {
    if (!moreMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest?.('[data-native-select-menu="true"]')) return;
      if (moreMenuRef.current && !moreMenuRef.current.contains(target)) {
        setMoreMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMoreMenuOpen(false);
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [moreMenuOpen]);

  React.useEffect(() => {
    const onMove = (e: MouseEvent) => {
      if (!draggingSplitRef.current || !splitContainerRef.current) return;
      const rect = splitContainerRef.current.getBoundingClientRect();
      if (rect.width <= 0) return;
      const pct = Math.min(80, Math.max(25, ((e.clientX - rect.left) / rect.width) * 100));
      setSplitPct(pct);
    };
    const onUp = () => {
      if (!draggingSplitRef.current) return;
      draggingSplitRef.current = false;
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
    return () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
  }, []);

  React.useEffect(() => {
    localStorage.setItem(SPLIT_PCT_STORAGE_KEY, String(Math.round(splitPct)));
  }, [splitPct]);

  // Ctrl+F opens terminal search when in terminal/split view and SFTP code editor is not open
  React.useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
        if ((viewMode === 'split' || viewMode === 'terminal') && !sftpRef.current?.isEditorOpen()) {
          e.preventDefault();
          setTermSearchOpen(true);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [viewMode]);

  const activeStatus = ptyStatuses[activePtyId];

  // Exponential-backoff auto-reconnect only on unexpected network disconnects (never on auth error or clean `exit`)
  const reconnectAttemptsRef = React.useRef<Record<string, number>>({});
  React.useEffect(() => {
    if (activeStatus?.phase === 'ready') {
      reconnectAttemptsRef.current[activePtyId] = 0;
      setReconnectCountdown(null);
      return;
    }
    const isCleanExit = activeStatus?.message?.startsWith('会话已结束');
    if (
      activeStatus?.phase === 'closed' &&
      !isCleanExit &&
      autoReconnectEnabled &&
      configView?.ssh.configured
    ) {
      const attempt = reconnectAttemptsRef.current[activePtyId] ?? 0;
      if (attempt >= 5) {
        setReconnectCountdown(null);
        return;
      }
      const delaySecs = Math.min(30, 3 * Math.pow(2, attempt));
      reconnectAttemptsRef.current[activePtyId] = attempt + 1;
      setReconnectCountdown(delaySecs);
    } else {
      setReconnectCountdown(null);
    }
  }, [
    activePtyId,
    activeStatus?.phase,
    activeStatus?.message,
    autoReconnectEnabled,
    configView?.ssh.configured,
  ]);

  React.useEffect(() => {
    if (reconnectCountdown === null) return;
    if (reconnectCountdown <= 0) {
      setReconnectCountdown(null);
      setPtys((prev) =>
        prev.map((p) => (p.id === activePtyId ? { ...p, reconnectKey: p.reconnectKey + 1 } : p)),
      );
      return;
    }
    const timer = window.setTimeout(() => {
      setReconnectCountdown((c) => (c !== null ? c - 1 : null));
    }, 1000);
    return () => window.clearTimeout(timer);
  }, [reconnectCountdown, activePtyId]);

  const loadCredentials = React.useCallback(async () => {
    if (!accessKey.trim()) return;
    try {
      const list = await opsApi.listCredentials(accessKey);
      setCredentials(list);
    } catch {
      // ignore
    }
  }, [accessKey]);

  const loadConfig = React.useCallback(async () => {
    try {
      const cfg = await opsApi.getConfig(accessKey, asset.id);
      setConfigView(cfg);
      setConfigLoaded(true);
      if (!cfg.ssh.configured) {
        setSettingsOpen(true);
      }
    } catch (err) {
      setConfigLoaded(true);
      onNotify(`读取 SSH 配置失败: ${formatOpsError(err)}`, 'error');
    }
  }, [accessKey, asset.id, onNotify]);

  React.useEffect(() => {
    void loadConfig();
    void loadCredentials();
  }, [loadConfig, loadCredentials]);

  const reconnectActivePty = React.useCallback(() => {
    setReconnectCountdown(null);
    setPtys((prev) =>
      prev.map((p) => (p.id === activePtyId ? { ...p, reconnectKey: p.reconnectKey + 1 } : p)),
    );
  }, [activePtyId]);

  const reconnectAllPtys = React.useCallback(() => {
    setReconnectCountdown(null);
    setPtys((prev) => prev.map((p) => ({ ...p, reconnectKey: p.reconnectKey + 1 })));
  }, []);

  const addPtyTab = () => {
    const nextIdx = ptys.length + 1;
    const id = `pty-${Date.now()}`;
    setPtys((prev) => [...prev, { id, label: `终端 ${nextIdx}`, reconnectKey: 1 }]);
    setActivePtyId(id);
    return id;
  };

  const toggleSplitLayout = (target: PaneLayout) => {
    if (paneLayout === target) {
      setPaneLayout('single');
      return;
    }
    if (target !== 'single') {
      const other = ptys.find((p) => p.id !== activePtyId);
      if (other) {
        setSecondaryPtyId(other.id);
      } else {
        const nextIdx = ptys.length + 1;
        const id = `pty-${Date.now()}`;
        setPtys((prev) => [...prev, { id, label: `终端 ${nextIdx}`, reconnectKey: 1 }]);
        setSecondaryPtyId(id);
      }
    }
    setPaneLayout(target);
  };

  const closePtyTab = (id: string) => {
    if (ptys.length <= 1) return;
    setPtys((prev) => {
      const next = prev.filter((p) => p.id !== id);
      if (activePtyId === id && next[0]) setActivePtyId(next[next.length - 1].id);
      if (secondaryPtyId === id) {
        const fallback = next.find((p) => p.id !== activePtyId);
        setSecondaryPtyId(fallback ? fallback.id : null);
        if (!fallback) setPaneLayout('single');
      }
      return next;
    });
  };

  const handleBindSender = React.useCallback(
    (ptyId: string, fn: ((data: string) => void) | null) => {
      if (fn) ptySendersRef.current[ptyId] = fn;
      else delete ptySendersRef.current[ptyId];
    },
    [],
  );

  const handleBroadcastInput = React.useCallback((sourcePtyId: string, data: string) => {
    for (const [id, fn] of Object.entries(ptySendersRef.current)) {
      if (id !== sourcePtyId) fn(data);
    }
  }, []);

  const sendCommandToActivePty = React.useCallback(
    (cmd: string) => {
      const sender = ptySendersRef.current[activePtyId];
      if (!sender) {
        onNotify('当前终端未连接，请等待就绪后再发送', 'error');
        return;
      }
      sender(`${cmd}\r`);
      if (broadcastEnabled) {
        handleBroadcastInput(activePtyId, `${cmd}\r`);
      }
    },
    [activePtyId, broadcastEnabled, handleBroadcastInput, onNotify],
  );

  const sendRawSeqToActivePty = React.useCallback(
    (seq: string) => {
      ptySendersRef.current[activePtyId]?.(seq);
      if (broadcastEnabled) handleBroadcastInput(activePtyId, seq);
    },
    [activePtyId, broadcastEnabled, handleBroadcastInput],
  );

  const handleRecordChunk = React.useCallback((chunk: string) => {
    recordBufRef.current.push(chunk);
  }, []);

  const handleTerminalCwdChange = React.useCallback((cwd: string) => {
    sftpRef.current?.handleTerminalCwdChange(cwd);
  }, []);

  const handleTypedCd = React.useCallback((arg: string) => {
    sftpRef.current?.handleTypedCd(arg);
  }, []);

  const toggleRecording = () => {
    if (!recording) {
      recordBufRef.current = [];
      setRecording(true);
      onNotify('已开始录制当前终端输出');
      return;
    }
    setRecording(false);
    const text = recordBufRef.current.join('');
    recordBufRef.current = [];
    const blob = new Blob([text], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${asset.name}-pty-${Date.now()}.log`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    onNotify(`已导出终端日志 (${formatBytes(text.length)})`);
  };

  const handleConfigSaved = React.useCallback(
    (updated: AssetOpsConfigView) => {
      setConfigView(updated);
      reconnectAllPtys();
      if (viewMode === 'split' || viewMode === 'sftp') {
        sftpRef.current?.reload();
      }
    },
    [reconnectAllPtys, viewMode],
  );

  const handleSwitchedAuth = React.useCallback(async () => {
    await loadConfig();
    reconnectAllPtys();
  }, [loadConfig, reconnectAllPtys]);

  const handleOpenMonitor = React.useCallback(() => {
    setViewMode('ops');
  }, []);

  const handleRunOpsInTerminal = React.useCallback(
    (cmd: string) => {
      setViewMode('split');
      window.setTimeout(() => sendCommandToActivePty(cmd), 60);
    },
    [sendCommandToActivePty],
  );

  const handleToggleFollowCwd = React.useCallback(() => {
    setPrefs((p) => ({ ...p, followCwd: !p.followCwd }));
  }, []);

  const handleEnsureTerminalVisible = React.useCallback(() => {
    setViewMode((m) => (m === 'sftp' ? 'split' : m));
  }, []);

  const showTerminalPane = viewMode === 'split' || viewMode === 'terminal';
  const showSftpPane = viewMode === 'split' || viewMode === 'sftp';
  const sshConfigured = Boolean(configView?.ssh.configured);
  const readyCount = Object.values(ptyStatuses).filter((s) => s.phase === 'ready').length;
  const activeThemeBg = resolveTerminalTheme(themeId, dark).bg;
  const effectiveSecondaryId =
    paneLayout !== 'single' &&
    secondaryPtyId &&
    ptys.some((p) => p.id === secondaryPtyId && p.id !== activePtyId)
      ? secondaryPtyId
      : paneLayout !== 'single'
        ? ptys.find((p) => p.id !== activePtyId)?.id ?? null
        : null;

  const boundCredName =
    configView?.ssh.authKind === 'credential' && configView.ssh.credentialId
      ? credentials.find((c) => c.id === configView.ssh.credentialId)?.name || '已绑定'
      : null;
  const endpointSummary = configView
    ? `${configView.ssh.username}@${configView.ssh.host || '-'}:${configView.ssh.port}`
    : 'SSH';
  const connectionTooltip = [
    endpointSummary,
    asset.host_node_id ? '路由: 经代理节点 P2P 隧道' : '路由: 本地直连',
    boundCredName ? `凭据: ${boundCredName}` : null,
    configView?.ssh.jumpHostAssetId ? '跳板机: 已启用' : null,
    activeStatus?.fingerprint || activeStatus?.message || null,
  ]
    .filter(Boolean)
    .join('\n');
  const activeToolsCount =
    (prefs.highlightEnabled ? 1 : 0) +
    (prefs.triggersEnabled ? 1 : 0) +
    (broadcastEnabled ? 1 : 0) +
    (recording ? 1 : 0);

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      {/* Top SSH Toolbar — Clean 3-zone layout (Identity / Segmented View / High-freq + Tools Popover) */}
      <div className="flex min-h-10 shrink-0 flex-wrap items-center justify-between gap-x-2 gap-y-1 border-b border-border/80 bg-card/85 px-2.5 py-1 text-xs">
        {/* Left: Compact Connection Identity */}
        <div className="flex min-w-0 items-center gap-1.5" title={connectionTooltip}>
          {onBackToOverview && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 shrink-0 gap-1 px-2 text-xs text-muted-foreground hover:text-foreground"
              onClick={onBackToOverview}
              title="查看资产概览（保持当前 SSH 会话在线）"
              aria-label="查看资产概览"
              data-testid="ssh-back-overview"
            >
              <Info className="h-3.5 w-3.5" />
              概览
            </Button>
          )}
          <span
            className={cn(
              'h-2 w-2 shrink-0 rounded-full',
              activeStatus?.phase === 'ready'
                ? 'bg-emerald-500 shadow-[0_0_6px_rgba(16,185,129,0.6)]'
                : activeStatus?.phase === 'connecting'
                  ? 'animate-pulse bg-amber-400'
                  : activeStatus?.phase === 'error'
                    ? 'bg-destructive'
                    : 'bg-zinc-500',
            )}
          />
          <span className="hidden max-w-[180px] truncate font-semibold text-foreground sm:inline">
            {asset.name}
          </span>
          <span className="hidden max-w-[230px] truncate font-mono text-[11px] text-muted-foreground md:inline">
            {endpointSummary}
          </span>
          {asset.host_node_id && (
            <Badge variant="secondary" className="hidden h-5 px-1.5 text-[10.5px] xl:inline-flex">
              代理
            </Badge>
          )}
          {configView?.ssh.jumpHostAssetId && (
            <Badge variant="secondary" className="hidden h-5 px-1.5 text-[10.5px] xl:inline-flex">
              跳板机
            </Badge>
          )}
          {configView?.ssh.authKind === 'mfa' && (
            <Badge variant="secondary" className="hidden h-5 px-1.5 text-[10.5px] xl:inline-flex">
              MFA
            </Badge>
          )}
        </div>

        {/* Center: Unified Segmented View Switcher */}
        <div className="flex shrink-0 items-center rounded-md border border-border/75 bg-muted/55 p-0.5 text-[11.5px]">
          {(
            [
              { id: 'split', label: '分屏', mobileLabel: '分屏' },
              { id: 'terminal', label: '终端', mobileLabel: '终端' },
              { id: 'sftp', label: 'SFTP', mobileLabel: 'SFTP' },
              { id: 'ops', label: '监控/服务', mobileLabel: '监控' },
              { id: 'tunnels', label: '隧道', mobileLabel: '隧道' },
            ] as const
          ).map((m) => (
            <button
              key={m.id}
              type="button"
              onClick={() => setViewMode(m.id)}
              className={cn(
                'rounded px-2 py-0.5 transition-all sm:px-2.5',
                m.id === 'split' && 'hidden md:inline-block',
                viewMode === m.id
                  ? 'bg-background font-medium text-foreground shadow-sm ring-1 ring-border/70'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <span className="sm:hidden">{m.mobileLabel}</span>
              <span className="hidden sm:inline">{m.label}</span>
            </button>
          ))}
        </div>

        {/* Right: Dynamic Active Pills + High-Freq Controls + Terminal Tools Popover */}
        <div className="flex shrink-0 items-center gap-1">
          {recording && (
            <Button
              type="button"
              size="sm"
              variant="destructive"
              className="h-7 gap-1 px-2 text-[11px]"
              onClick={toggleRecording}
              title="停止录制并导出 .log 文件"
              aria-label="停止录制并导出终端日志"
            >
              <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-white" />
              停止导出
            </Button>
          )}
          {broadcastEnabled && (
            <Button
              type="button"
              size="sm"
              variant="secondary"
              className="h-7 gap-1 border border-emerald-500/40 bg-emerald-500/15 px-2 text-[11px] text-emerald-500 hover:bg-emerald-500/20"
              onClick={() => setBroadcastEnabled(false)}
              title="正在广播输入到本主机全部终端标签，点击关闭"
            >
              <Radio className="h-3 w-3" />
              广播{readyCount > 1 ? `(${readyCount})` : ''}
            </Button>
          )}

          <Button
            type="button"
            size="icon"
            variant={termSearchOpen ? 'secondary' : 'ghost'}
            className="h-7 w-7 text-muted-foreground hover:text-foreground"
            onClick={() => setTermSearchOpen((v) => !v)}
            title="搜索终端输出历史 (Ctrl+F)"
            aria-label="搜索终端输出历史"
          >
            <Search className="h-3.5 w-3.5" />
          </Button>

          {onOpenCluster && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 gap-1 px-2 text-[11.5px] text-muted-foreground hover:text-foreground"
              onClick={onOpenCluster}
              title="跨主机批量执行 & 多主机同屏分格终端"
              aria-label="跨主机批量执行"
              data-testid="ssh-cluster-exec"
            >
              <LayoutGrid className="h-3.5 w-3.5 text-sky-500" />
              <span className="hidden sm:inline">批量</span>
            </Button>
          )}

          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7 text-muted-foreground hover:text-foreground"
            onClick={reconnectActivePty}
            title="重连当前活跃终端标签"
            aria-label="重连当前活跃终端标签"
            data-testid="ssh-reconnect"
          >
            <RotateCcw className="h-3.5 w-3.5" />
          </Button>

          {/* Compact Terminal Tools Popover (Theme, Encoding, Highlight, Triggers, Broadcast, Record, Deploy Key, Bars) */}
          <div ref={moreMenuRef} className="relative">
            <Button
              type="button"
              size="sm"
              variant={moreMenuOpen ? 'secondary' : 'ghost'}
              className="relative h-7 gap-1 px-2 text-[11.5px] text-muted-foreground hover:text-foreground"
              onClick={() => setMoreMenuOpen((v) => !v)}
              title="终端工具、外观主题、编码与高级选项"
            aria-label="打开终端设置"
            data-testid="ssh-settings"
            >
              <SlidersHorizontal className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">工具</span>
              {activeToolsCount > 0 && (
                <span className="inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-primary/20 px-1 font-mono text-[10px] font-semibold text-primary">
                  {activeToolsCount}
                </span>
              )}
            </Button>

            {moreMenuOpen && (
              <div className="absolute right-0 top-full z-50 mt-1.5 w-72 rounded-[10px] border border-border/90 bg-popover p-2.5 text-xs text-popover-foreground shadow-[0_16px_40px_-8px_rgba(0,0,0,0.58)] ring-1 ring-white/[0.08] animate-native-menu">
                <div className="mb-2 space-y-2 border-b border-border/70 pb-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="flex items-center gap-1.5 text-[11.5px] text-muted-foreground">
                      <Palette className="h-3.5 w-3.5" />
                      终端主题
                    </span>
                    <Select
                      value={themeId}
                      onChange={(e) => setThemeId(e.target.value as TermThemeId)}
                      className="h-7 w-36 px-2 text-[11.5px]"
                    >
                      {Object.values(TERMINAL_THEMES).map((t) => (
                        <option key={t.id} value={t.id}>
                          {t.label}
                        </option>
                      ))}
                    </Select>
                  </div>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[11.5px] text-muted-foreground">字符编码</span>
                    <Select
                      value={encoding}
                      onChange={(e) => setEncoding(e.target.value as TermEncoding)}
                      className="h-7 w-36 px-2 font-mono text-[11.5px]"
                    >
                      <option value="utf-8">UTF-8</option>
                      <option value="gbk">GBK</option>
                      <option value="gb18030">GB18030</option>
                    </Select>
                  </div>
                </div>

                <div className="grid grid-cols-2 gap-1 border-b border-border/70 pb-2">
                  <button
                    type="button"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      setHighlightDialogOpen(true);
                    }}
                    className={cn(
                      'flex items-center gap-1.5 rounded-md px-2 py-1.5 text-left text-[11.5px] transition-colors hover:bg-accent',
                      prefs.highlightEnabled && 'bg-amber-500/10 text-amber-500',
                    )}
                  >
                    <Highlighter className="h-3.5 w-3.5 shrink-0" />
                    <span>关键词高亮</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      setTriggerDialogOpen(true);
                    }}
                    className={cn(
                      'flex items-center gap-1.5 rounded-md px-2 py-1.5 text-left text-[11.5px] transition-colors hover:bg-accent',
                      prefs.triggersEnabled && 'bg-sky-500/10 text-sky-400',
                    )}
                  >
                    <Bot className="h-3.5 w-3.5 shrink-0" />
                    <span>自动触发器</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setBroadcastEnabled((v) => !v)}
                    className={cn(
                      'flex items-center gap-1.5 rounded-md px-2 py-1.5 text-left text-[11.5px] transition-colors hover:bg-accent',
                      broadcastEnabled && 'bg-emerald-500/10 text-emerald-500',
                    )}
                  >
                    <Radio className="h-3.5 w-3.5 shrink-0" />
                    <span>多标签广播</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      toggleRecording();
                    }}
                    className={cn(
                      'flex items-center gap-1.5 rounded-md px-2 py-1.5 text-left text-[11.5px] transition-colors hover:bg-accent',
                      recording && 'bg-destructive/15 text-destructive',
                    )}
                  >
                    <span
                      className={cn(
                        'h-2.5 w-2.5 shrink-0 rounded-full',
                        recording ? 'bg-destructive' : 'border border-muted-foreground',
                      )}
                    />
                    <span>{recording ? '停止并导出' : '录制会话'}</span>
                  </button>
                </div>

                <div className="mt-2 space-y-1">
                  <button
                    type="button"
                    onClick={() => setPrefs((p) => ({ ...p, showMetricsStrip: !p.showMetricsStrip }))}
                    className="flex w-full items-center justify-between rounded-md px-2 py-1.5 text-[11.5px] hover:bg-accent"
                  >
                    <span className="flex items-center gap-1.5">
                      <Activity className="h-3.5 w-3.5 text-muted-foreground" />
                      底部性能监控条
                    </span>
                    <span className="text-[11px] text-muted-foreground">
                      {prefs.showMetricsStrip ? '已显示' : '已隐藏'}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setSnippetsCollapsed((v) => !v)}
                    className="flex w-full items-center justify-between rounded-md px-2 py-1.5 text-[11.5px] hover:bg-accent"
                  >
                    <span className="flex items-center gap-1.5">
                      <Zap className="h-3.5 w-3.5 text-amber-500" />
                      底部快捷指令栏
                    </span>
                    <span className="text-[11px] text-muted-foreground">
                      {snippetsCollapsed ? '已收起' : '已显示'}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setShowVirtualKeys((v) => !v)}
                    className="flex w-full items-center justify-between rounded-md px-2 py-1.5 text-[11.5px] hover:bg-accent"
                  >
                    <span className="flex items-center gap-1.5">
                      <Keyboard className="h-3.5 w-3.5 text-muted-foreground" />
                      触控快捷控制键
                    </span>
                    <span className="text-[11px] text-muted-foreground">
                      {showVirtualKeys ? '已显示' : '已隐藏'}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      setDeployKeyOpen(true);
                    }}
                    className="flex w-full items-center gap-1.5 rounded-md px-2 py-1.5 text-[11.5px] text-emerald-600 hover:bg-emerald-500/10 dark:text-emerald-400"
                  >
                    <KeyRound className="h-3.5 w-3.5" />
                    一键部署公钥（免密登录）
                  </button>
                </div>
              </div>
            )}
          </div>

          <Button
            type="button"
            size="sm"
            variant={sshConfigured ? 'outline' : 'default'}
            className="h-7 gap-1 px-2.5 text-[11.5px]"
            onClick={() => setSettingsOpen(true)}
          >
            <Settings2 className="h-3.5 w-3.5" />
            设置
          </Button>
        </div>
      </div>

      {/* Main Content Area — Terminal column stays mounted across view switches! */}
      <div ref={splitContainerRef} className="flex min-h-0 flex-1 overflow-hidden">
        {/* Terminal Column (ALWAYS mounted) */}
        <div
          style={viewMode === 'split' ? { width: `${splitPct}%` } : undefined}
          className={cn(
            'flex min-h-0 min-w-0 flex-col overflow-hidden',
            viewMode === 'split'
              ? 'shrink-0'
              : viewMode === 'terminal'
                ? 'flex-1'
                : 'hidden',
          )}
        >
          {/* PTY Sub-tabs & Split / Copy-Paste / Font Controls */}
          <div className="flex flex-wrap items-center justify-between gap-1.5 border-b bg-muted/30 px-2 py-1 text-[11px]">
            <div className="flex items-center gap-1 overflow-x-auto">
              {ptys.map((p) => {
                const st = ptyStatuses[p.id];
                const isPrimary = activePtyId === p.id;
                const isSecond = effectiveSecondaryId === p.id;
                return (
                  <div
                    key={p.id}
                    onClick={() => setActivePtyId(p.id)}
                    className={cn(
                      'flex cursor-pointer items-center gap-1.5 rounded px-2 py-0.5 transition-colors',
                      isPrimary
                        ? 'bg-background font-medium text-foreground shadow-sm ring-1 ring-sky-500/40'
                        : isSecond
                          ? 'bg-background/60 text-foreground/90 ring-1 ring-border'
                          : 'text-muted-foreground hover:bg-muted',
                    )}
                  >
                    <span
                      className={cn(
                        'h-1.5 w-1.5 rounded-full',
                        st?.phase === 'ready'
                          ? 'bg-emerald-500'
                          : st?.phase === 'error'
                            ? 'bg-destructive'
                            : 'bg-amber-500',
                      )}
                    />
                    <span>{p.label}</span>
                    {ptys.length > 1 && (
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          closePtyTab(p.id);
                        }}
                        className="rounded p-0.5 hover:bg-muted"
                      >
                        <X className="h-2.5 w-2.5" />
                      </button>
                    )}
                  </div>
                );
              })}
              <button
                type="button"
                onClick={addPtyTab}
                className="rounded p-1 text-muted-foreground hover:bg-muted hover:text-foreground"
                title="新开独立 SSH 终端标签"
                aria-label="新开独立 SSH 终端标签"
                data-testid="ssh-new-tab"
              >
                <Plus className="h-3 w-3" />
              </button>
            </div>

            <div className="flex items-center gap-1 opacity-75 transition-opacity hover:opacity-100">
              <button
                type="button"
                onClick={() => toggleSplitLayout('split-h')}
                className={cn(
                  'rounded p-1 hover:bg-muted',
                  paneLayout === 'split-h' ? 'bg-accent text-foreground' : 'text-muted-foreground',
                )}
                title="终端内左右双分屏"
                aria-label="终端内左右双分屏"
              >
                <Columns2 className="h-3 w-3" />
              </button>
              <button
                type="button"
                onClick={() => toggleSplitLayout('split-v')}
                className={cn(
                  'rounded p-1 hover:bg-muted',
                  paneLayout === 'split-v' ? 'bg-accent text-foreground' : 'text-muted-foreground',
                )}
                title="终端内上下双分屏"
                aria-label="终端内上下双分屏"
              >
                <Rows2 className="h-3 w-3" />
              </button>

              <span className="mx-0.5 h-3 w-px bg-border" />

              <button
                type="button"
                onClick={() =>
                  setPrefs((p) => ({
                    ...p,
                    copyOnSelect: !p.copyOnSelect,
                    rightClickPaste: !p.copyOnSelect,
                  }))
                }
                className={cn(
                  'rounded px-1.5 py-0.5 text-[11px] transition-colors',
                  prefs.copyOnSelect
                    ? 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400'
                    : 'text-muted-foreground hover:bg-muted',
                )}
                title="选中自动复制 + 右键直接粘贴"
              >
                选复/右贴
              </button>

              <button
                type="button"
                onClick={() => setFontSize((s) => Math.max(10, s - 1))}
                className="rounded p-1 text-muted-foreground hover:bg-muted"
                title="缩小字号"
                aria-label="缩小终端字号"
              >
                <Minus className="h-3 w-3" />
              </button>
              <span className="font-mono text-[11px] text-muted-foreground">{fontSize}px</span>
              <button
                type="button"
                onClick={() => setFontSize((s) => Math.min(20, s + 1))}
                className="rounded p-1 text-muted-foreground hover:bg-muted"
                title="放大字号"
                aria-label="放大终端字号"
              >
                <Plus className="h-3 w-3" />
              </button>
              <button
                type="button"
                onClick={() => setClearSignal((c) => c + 1)}
                className="rounded px-1.5 py-0.5 text-[11px] text-muted-foreground hover:bg-muted"
              >
                清屏
              </button>
            </div>
          </div>

          {/* Disconnect Auto-Reconnect Banner */}
          {activeStatus?.phase === 'closed' && (
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-500/30 bg-amber-500/10 px-3 py-1.5 text-xs text-amber-700 dark:text-amber-300">
              <span className="truncate font-mono">
                会话已断开
                {reconnectCountdown !== null ? `（${reconnectCountdown}s 后自动重连…）` : ''}
              </span>
              <div className="flex items-center gap-1.5">
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 text-[11px]"
                  onClick={reconnectActivePty}
                >
                  立即重连
                </Button>
                {reconnectCountdown !== null && (
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 text-[11px]"
                    onClick={() => {
                      setAutoReconnectEnabled(false);
                      setReconnectCountdown(null);
                    }}
                  >
                    取消自动重连
                  </Button>
                )}
              </div>
            </div>
          )}

          {/* Error Banner */}
          {activeStatus?.phase === 'error' && (
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive">
              <span className="min-w-0 truncate font-mono">{activeStatus.message}</span>
              <div className="flex shrink-0 items-center gap-1.5">
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 text-[11px]"
                  onClick={() => setSettingsOpen(true)}
                >
                  检查连接设置
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 text-[11px]"
                  onClick={reconnectActivePty}
                >
                  重试
                </Button>
              </div>
            </div>
          )}

          {/* Terminal Scrollback Search Bar */}
          {termSearchOpen && (
            <div className="flex items-center gap-1.5 border-b bg-card px-2.5 py-1.5 text-xs">
              <Search className="h-3.5 w-3.5 text-muted-foreground" />
              <Input
                autoFocus
                value={termSearchQuery}
                onChange={(e) => setTermSearchQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    setTermSearchStep({ dir: e.shiftKey ? -1 : 1, nonce: Date.now() });
                  } else if (e.key === 'Escape') {
                    setTermSearchOpen(false);
                  }
                }}
                placeholder="搜索终端滚动输出（Enter 下一个，Shift+Enter 上一个）…"
                className="h-7 flex-1 font-mono text-xs"
              />
              <span className="shrink-0 font-mono text-[10.5px] text-muted-foreground">
                {termSearchStats.total > 0
                  ? `${termSearchStats.index}/${termSearchStats.total}`
                  : '0/0'}
              </span>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="h-6 w-6"
                disabled={termSearchStats.total === 0}
                onClick={() => setTermSearchStep({ dir: -1, nonce: Date.now() })}
              >
                <ChevronUp className="h-3.5 w-3.5" />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="h-6 w-6"
                disabled={termSearchStats.total === 0}
                onClick={() => setTermSearchStep({ dir: 1, nonce: Date.now() })}
              >
                <ChevronDown className="h-3.5 w-3.5" />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="h-6 w-6"
                onClick={() => setTermSearchOpen(false)}
              >
                <X className="h-3.5 w-3.5" />
              </Button>
            </div>
          )}

          {/* Xterm Container (supports single / horizontal split / vertical split) */}
          <div
            style={sshConfigured ? { backgroundColor: activeThemeBg } : undefined}
            className={cn(
              'relative min-h-0 flex-1 overflow-hidden bg-background',
              paneLayout === 'split-h'
                ? 'grid grid-cols-2 gap-px bg-border'
                : paneLayout === 'split-v'
                  ? 'grid grid-rows-2 gap-px bg-border'
                  : 'flex',
            )}
          >
            {configLoaded && sshConfigured ? (
              ptys.map((p) => {
                const paneVisible =
                  active &&
                  showTerminalPane &&
                  (activePtyId === p.id || effectiveSecondaryId === p.id);
                return (
                  <XtermPtyPane
                    key={p.id}
                    ptyId={p.id}
                    assetId={asset.id}
                    accessKey={accessKey}
                    reconnectKey={p.reconnectKey}
                    visible={paneVisible}
                    active={activePtyId === p.id}
                    onFocusPane={() => {
                      if (paneLayout !== 'single' && p.id === effectiveSecondaryId) {
                        setSecondaryPtyId(activePtyId);
                      }
                      setActivePtyId(p.id);
                    }}
                    themeId={themeId}
                    dark={dark}
                    fontSize={fontSize}
                    encoding={encoding}
                    copyOnSelect={prefs.copyOnSelect}
                    rightClickPaste={prefs.rightClickPaste}
                    highlightEnabled={prefs.highlightEnabled}
                    compiledHighlights={compiledHighlights}
                    triggersEnabled={prefs.triggersEnabled}
                    triggerRules={triggerRules}
                    recording={recording}
                    onRecordChunk={handleRecordChunk}
                    clearSignal={clearSignal}
                    searchQuery={activePtyId === p.id ? termSearchQuery : ''}
                    searchStep={activePtyId === p.id ? termSearchStep : null}
                    onSearchStats={activePtyId === p.id ? setTermSearchStats : undefined}
                    broadcastEnabled={broadcastEnabled}
                    onBroadcastInput={handleBroadcastInput}
                    onCwdChange={activePtyId === p.id ? handleTerminalCwdChange : undefined}
                    onTypedCd={activePtyId === p.id ? handleTypedCd : undefined}
                    onCopiedSelection={() => onNotify('已自动复制选中文本')}
                    onAuthChallenge={setPendingChallenge}
                    onStatusChange={(info) =>
                      setPtyStatuses((prev) => ({ ...prev, [p.id]: info }))
                    }
                    onBindSender={handleBindSender}
                  />
                );
              })
            ) : (
              <div className="flex h-full w-full flex-col items-center justify-center gap-3 p-6 text-center text-xs text-muted-foreground">
                <TerminalIcon className="h-8 w-8 text-muted-foreground/70" />
                <p>尚未配置此资产的 SSH 登录凭据（密码 / 私钥 / MFA/2FA / 凭据）</p>
                <Button
                  type="button"
                  size="sm"
                  className="h-8 text-xs"
                  onClick={() => setSettingsOpen(true)}
                >
                  <Settings2 className="h-3.5 w-3.5" />
                  配置 SSH 连接
                </Button>
              </div>
            )}
          </div>

          {/* Optional Virtual / Touch Control Key Bar */}
          {showVirtualKeys && <SshVirtualKeysBar onSendRawSeq={sendRawSeqToActivePty} />}

          {/* Cloud-Synced Parameterized Quick Snippets Bar & Modals */}
          <SshSnippetsAndExecPane
            accessKey={accessKey}
            collapsed={snippetsCollapsed}
            onToggleCollapsed={() => setSnippetsCollapsed((v) => !v)}
            onSendCommand={sendCommandToActivePty}
            onNotify={onNotify}
          />

          {/* Isolated 2.5s Live Sparkline Metrics Strip (does not trigger parent re-renders) */}
          <SshLiveMetricsStrip
            accessKey={accessKey}
            assetId={asset.id}
            enabled={active && configLoaded && sshConfigured && prefs.showMetricsStrip}
            onOpenMonitor={handleOpenMonitor}
          />
        </div>

        {/* Draggable Split Divider with visual grip affordance */}
        {viewMode === 'split' && (
          <div
            role="separator"
            aria-orientation="vertical"
            title="拖拽调整终端与 SFTP 宽度（双击恢复默认比例）"
            onMouseDown={(e) => {
              e.preventDefault();
              draggingSplitRef.current = true;
              document.body.style.cursor = 'col-resize';
              document.body.style.userSelect = 'none';
            }}
            onDoubleClick={() => setSplitPct(58)}
            className="group relative flex w-2 shrink-0 cursor-col-resize items-center justify-center border-x border-border/50 bg-muted/20 transition-colors hover:bg-primary/20"
          >
            <span className="h-10 w-[3px] rounded-full bg-border/80 transition-colors group-hover:bg-primary" />
          </div>
        )}

        {/* SFTP Side / Full Pane (kept mounted for cached listing & CWD follow) */}
        <SshSftpPane
          ref={sftpRef}
          accessKey={accessKey}
          assetId={asset.id}
          visible={showSftpPane}
          configLoaded={configLoaded}
          configured={sshConfigured}
          followCwd={prefs.followCwd}
          onToggleFollowCwd={handleToggleFollowCwd}
          onSendCommand={sendCommandToActivePty}
          onEnsureTerminalVisible={handleEnsureTerminalVisible}
          onNotify={onNotify}
        />

        {/* Live Metrics / Processes / Systemd / Docker / Exec Ops Panel (lazy keep-alive) */}
        {mountedOps && (
          <div className={viewMode === 'ops' ? 'flex min-h-0 min-w-0 flex-1 overflow-hidden' : 'hidden'}>
            <SshHostOpsPane
              accessKey={accessKey}
              assetId={asset.id}
              enabled={active && configLoaded && sshConfigured && viewMode === 'ops'}
              onRunInTerminal={handleRunOpsInTerminal}
              onNotify={onNotify}
            />
          </div>
        )}

        {/* SSH Tunnels View: -L Local Forward / -R Remote Forward / -D Dynamic SOCKS5 (lazy keep-alive) */}
        {mountedTunnels && (
          <div className={viewMode === 'tunnels' ? 'flex min-h-0 min-w-0 flex-1 overflow-hidden' : 'hidden'}>
            <SshTunnelsPane
              accessKey={accessKey}
              assetId={asset.id}
              configLoaded={configLoaded}
              configured={sshConfigured}
              onNotify={onNotify}
            />
          </div>
        )}
      </div>

      {/* ── DIALOGS ── */}
      <SshHighlightRulesDialog
        open={highlightDialogOpen}
        onOpenChange={setHighlightDialogOpen}
        highlightEnabled={prefs.highlightEnabled}
        onToggleHighlightEnabled={(enabled) =>
          setPrefs((p) => ({ ...p, highlightEnabled: enabled }))
        }
        highlightRules={highlightRules}
        onChangeHighlightRules={setHighlightRules}
      />

      <SshTriggerRulesDialog
        open={triggerDialogOpen}
        onOpenChange={setTriggerDialogOpen}
        triggersEnabled={prefs.triggersEnabled}
        onToggleTriggersEnabled={(enabled) =>
          setPrefs((p) => ({ ...p, triggersEnabled: enabled }))
        }
        triggerRules={triggerRules}
        onChangeTriggerRules={setTriggerRules}
      />

      <SshDeployKeyDialog
        open={deployKeyOpen}
        onOpenChange={setDeployKeyOpen}
        asset={asset}
        accessKey={accessKey}
        configView={configView}
        credentials={credentials}
        onLoadCredentials={loadCredentials}
        onNotify={onNotify}
        onSwitchedAuth={handleSwitchedAuth}
      />

      <SshMfaChallengeDialog assetName={asset.name} pendingChallenge={pendingChallenge} />

      <SshConfigDialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        asset={asset}
        allSshAssets={allSshAssets}
        accessKey={accessKey}
        configView={configView}
        credentials={credentials}
        onLoadCredentials={loadCredentials}
        onNotify={onNotify}
        onConfigSaved={handleConfigSaved}
        onOpenVault={onOpenVault}
      />
    </div>
  );
}
