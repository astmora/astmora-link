import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUpRight,
  Bell,
  Check,
  Clipboard,
  Copy,
  ExternalLink,
  Grid2x2,
  Keyboard,
  Layers,
  Moon,
  Power,
  RefreshCw,
  RotateCcw,
  RotateCw,
  Search,
  Send,
  Settings,
  SlidersHorizontal,
  Smartphone,
  Sun,
  Volume1,
  Volume2,
  VolumeX,
  X,
} from 'lucide-react';
import type { ActiveDecoderBackend, DecoderPreference } from '../lib/webVideoPlayer';
import {
  buildStandaloneStreamUrl,
  type AudioMode,
  type DisplayFitMode,
  type StreamAssetTarget,
} from './WebStreamViewer';

export type PhoneWorkbenchTab = 'apps' | 'input' | 'settings';

interface AndroidAppEntry {
  pkg: string;
  label: string;
  system: boolean;
}

interface AndroidVirtualSession {
  pkg: string;
  label: string;
  displayId: number;
  port: number;
  width: number;
  height: number;
}

interface Props {
  open: boolean;
  activeTab: PhoneWorkbenchTab;
  onTabChange: (tab: PhoneWorkbenchTab) => void;
  onClose: () => void;
  target: StreamAssetTarget;
  accessKey: string;
  phase: 'connecting' | 'live' | 'error' | 'closed';
  routeLabel: string;
  screenOff: boolean;
  onToggleScreenOff: () => void;
  onSendPhoneControl: (action: string) => void;
  onSendImeCommit: (text: string) => void;
  onSendClipboard: (text: string, pasteAfter: boolean) => void;
  remoteClip: string;
  onCopyRemoteClip: () => void;
  clipCopied: boolean;
  liveFps: number;
  onSetLiveFps: (fps: number) => void;
  liveBitrateMbps: number;
  onSetLiveBitrate: (mbps: number) => void;
  audioMode: AudioMode;
  onSetAudioMode: (mode: AudioMode) => void;
  localMuted: boolean;
  onToggleLocalMute: () => void;
  fitMode: DisplayFitMode;
  onSelectFitMode: (mode: DisplayFitMode) => void;
  decoderPref: DecoderPreference;
  activeBackend: ActiveDecoderBackend;
  webCodecsCapable: boolean;
  onChangeDecoder: (pref: DecoderPreference) => void;
  onRefreshIdr: () => void;
  onResetInputs: () => void;
  onReconnect: () => void;
  onOpenNativeAppsModal?: () => void;
  onFallbackLite?: () => void;
  onNotice: (msg: string) => void;
}

const APP_BADGE_GRADIENTS = [
  'from-sky-500/85 to-blue-600/85 text-white',
  'from-emerald-500/85 to-teal-600/85 text-white',
  'from-violet-500/85 to-indigo-600/85 text-white',
  'from-amber-500/85 to-orange-600/85 text-white',
  'from-rose-500/85 to-pink-600/85 text-white',
  'from-cyan-500/85 to-sky-600/85 text-white',
];

function badgeGradientFor(pkg: string): string {
  let hash = 0;
  for (let i = 0; i < pkg.length; i++) {
    hash = (hash * 31 + pkg.charCodeAt(i)) | 0;
  }
  return APP_BADGE_GRADIENTS[Math.abs(hash) % APP_BADGE_GRADIENTS.length];
}

function appInitial(label: string, pkg: string): string {
  const clean = (label || pkg || '?').trim();
  const ch = Array.from(clean)[0];
  return ch ? ch.toUpperCase() : '?';
}

export function AndroidPhoneWorkbench({
  open,
  activeTab,
  onTabChange,
  onClose,
  target,
  accessKey,
  phase,
  routeLabel,
  screenOff,
  onToggleScreenOff,
  onSendPhoneControl,
  onSendImeCommit,
  onSendClipboard,
  remoteClip,
  onCopyRemoteClip,
  clipCopied,
  liveFps,
  onSetLiveFps,
  liveBitrateMbps,
  onSetLiveBitrate,
  audioMode,
  onSetAudioMode,
  localMuted,
  onToggleLocalMute,
  fitMode,
  onSelectFitMode,
  decoderPref,
  activeBackend,
  webCodecsCapable,
  onChangeDecoder,
  onRefreshIdr,
  onResetInputs,
  onReconnect,
  onOpenNativeAppsModal,
  onFallbackLite,
  onNotice,
}: Props) {
  const [apps, setApps] = useState<AndroidAppEntry[]>([]);
  const [sessions, setSessions] = useState<AndroidVirtualSession[]>([]);
  const [appsLoading, setAppsLoading] = useState(false);
  const [appsError, setAppsError] = useState<string | null>(null);
  const [appsLoadedOnce, setAppsLoadedOnce] = useState(false);
  const [launchingKey, setLaunchingKey] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [showSystem, setShowSystem] = useState(false);
  const [launchTarget, setLaunchTarget] = useState<'popup' | 'tab'>('popup');

  const [quickText, setQuickText] = useState('');
  const [clipDraft, setClipDraft] = useState('');
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  const invokeAndroid = useCallback(
    async (action: string, params: Record<string, unknown> = {}) => {
      const headers: Record<string, string> = { 'Content-Type': 'application/json' };
      if (accessKey) {
        headers.Authorization = `Bearer ${accessKey}`;
      }
      const resp = await fetch(`/api/v1/assets/${encodeURIComponent(target.assetId)}/invoke`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ action, params }),
      });
      const data = (await resp.json()) as {
        ok?: boolean;
        result?: Record<string, unknown>;
        error?: string;
      };
      if (!resp.ok || !data.ok) {
        throw new Error(data.error || `调用 ${action} 失败 (${resp.status})`);
      }
      return data.result ?? {};
    },
    [accessKey, target.assetId],
  );

  const loadAppsAndSessions = useCallback(async () => {
    setAppsLoading(true);
    setAppsError(null);
    try {
      const [appsRes, sessRes] = await Promise.allSettled([
        invokeAndroid('android.apps'),
        invokeAndroid('android.virtual.list'),
      ]);
      if (appsRes.status === 'fulfilled') {
        const list = Array.isArray(appsRes.value.apps)
          ? (appsRes.value.apps as AndroidAppEntry[])
          : [];
        setApps(list);
      } else {
        setAppsError(
          appsRes.reason instanceof Error ? appsRes.reason.message : String(appsRes.reason),
        );
      }
      if (sessRes.status === 'fulfilled') {
        const list = Array.isArray(sessRes.value.sessions)
          ? (sessRes.value.sessions as AndroidVirtualSession[])
          : [];
        setSessions(list);
      }
      setAppsLoadedOnce(true);
    } finally {
      setAppsLoading(false);
    }
  }, [invokeAndroid]);

  useEffect(() => {
    if (open && activeTab === 'apps' && !appsLoadedOnce && !appsLoading) {
      void loadAppsAndSessions();
    }
  }, [activeTab, appsLoadedOnce, appsLoading, loadAppsAndSessions, open]);

  const openAppWindowUrl = useCallback(
    (port: number, label: string) => {
      const url = buildStandaloneStreamUrl({
        ...target,
        streamPort: port,
        title: `${label} · ${target.title}`,
        isAndroid: true,
      });
      const features =
        launchTarget === 'popup'
          ? 'width=440,height=860,menubar=no,toolbar=no,location=no,status=no,resizable=yes'
          : undefined;
      const win = window.open(url, '_blank', features);
      if (!win) {
        onNotice('浏览器拦截了应用小窗，请在地址栏允许弹出窗口后重试');
      }
    },
    [launchTarget, onNotice, target],
  );

  const launchApp = useCallback(
    async (opts: { pkg?: string; label?: string; detachTop?: boolean }) => {
      const key = opts.detachTop ? '__detach_top__' : opts.pkg || '';
      if (!key || launchingKey) return;
      setLaunchingKey(key);
      setAppsError(null);
      try {
        const res = await invokeAndroid(
          'android.open_app',
          opts.detachTop ? { detach_top: true } : { pkg: opts.pkg },
        );
        const port = Number(res.port || 0);
        if (!port) {
          throw new Error('手机未能分配有效应用小窗端口');
        }
        const label = String(res.label || opts.label || res.pkg || '应用');
        onNotice(`已小窗打开「${label}」(UDP :${port}${res.reused ? ' · 复用' : ''})`);
        openAppWindowUrl(port, label);
        void loadAppsAndSessions();
      } catch (e) {
        const msg = e instanceof Error ? e.message : '启动应用小窗失败';
        setAppsError(msg);
        onNotice(msg);
      } finally {
        setLaunchingKey(null);
      }
    },
    [invokeAndroid, launchingKey, loadAppsAndSessions, onNotice, openAppWindowUrl],
  );

  const handleSessionAction = useCallback(
    async (sess: AndroidVirtualSession, action: 'show' | 'close') => {
      const key = `sess:${sess.displayId}:${action}`;
      setLaunchingKey(key);
      try {
        if (action === 'show') {
          await invokeAndroid('android.virtual.show', {
            displayId: sess.displayId,
            pkg: sess.pkg,
          });
          onNotice(`已将「${sess.label}」切回手机主屏`);
        } else {
          await invokeAndroid('android.virtual.close', {
            displayId: sess.displayId,
            pkg: sess.pkg,
          });
          onNotice(`已关闭「${sess.label}」虚拟小窗`);
        }
        await loadAppsAndSessions();
      } catch (e) {
        onNotice(e instanceof Error ? e.message : '操作虚拟小窗失败');
      } finally {
        setLaunchingKey(null);
      }
    },
    [invokeAndroid, loadAppsAndSessions, onNotice],
  );

  const filteredApps = useMemo(() => {
    const q = query.trim().toLowerCase();
    return apps.filter((a) => {
      if (!showSystem && a.system) return false;
      if (!q) return true;
      return a.label.toLowerCase().includes(q) || a.pkg.toLowerCase().includes(q);
    });
  }, [apps, query, showSystem]);

  const userAppCount = useMemo(() => apps.filter((a) => !a.system).length, [apps]);

  const submitQuickText = useCallback(() => {
    const text = quickText;
    if (!text) return;
    onSendImeCommit(text);
    setQuickText('');
    onNotice('文本已发送到手机当前输入框');
  }, [onNotice, onSendImeCommit, quickText]);

  if (!open) return null;

  return (
    <>
      {/* Mobile / narrow viewport backdrop */}
      <div
        className="fixed inset-0 z-30 bg-black/45 backdrop-blur-[2px] lg:hidden"
        onClick={onClose}
      />

      <aside
        onPointerDown={(e) => e.stopPropagation()}
        className="fixed inset-y-11 right-0 z-40 flex w-[min(340px,92vw)] flex-col border-l border-white/10 bg-[#0b101b]/95 text-slate-100 shadow-2xl backdrop-blur-xl lg:static lg:inset-auto lg:z-20 lg:w-[332px] lg:shrink-0 lg:shadow-none"
      >
        {/* Tab Header */}
        <div className="flex items-center justify-between gap-2 border-b border-white/10 px-3 py-2.5">
          <div className="grid flex-1 grid-cols-3 gap-1 rounded-xl border border-white/10 bg-white/[0.04] p-0.5">
            {(
              [
                { id: 'apps', label: '应用', icon: Grid2x2 },
                { id: 'input', label: '输入', icon: Keyboard },
                { id: 'settings', label: '设置', icon: Settings },
              ] as const
            ).map(({ id, label, icon: Icon }) => {
              const active = activeTab === id;
              return (
                <button
                  key={id}
                  type="button"
                  onClick={() => onTabChange(id)}
                  className={`inline-flex h-7 items-center justify-center gap-1.5 rounded-lg text-[11px] font-medium transition-all ${
                    active
                      ? 'bg-sky-500/20 text-sky-200 shadow-sm ring-1 ring-sky-400/40'
                      : 'text-slate-400 hover:bg-white/5 hover:text-slate-200'
                  }`}
                >
                  <Icon className="h-3.5 w-3.5" />
                  <span>{label}</span>
                </button>
              );
            })}
          </div>
          <button
            type="button"
            onClick={onClose}
            className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg border border-white/10 bg-white/[0.04] text-slate-400 hover:bg-white/10 hover:text-white"
            title="收起侧边工作台"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>

        {/* ── TAB 1: APPS LAUNCHER ─────────────────────────────────────────── */}
        {activeTab === 'apps' && (
          <div className="flex min-h-0 flex-1 flex-col">
            <div className="space-y-2.5 border-b border-white/10 p-3">
              {/* Primary quick actions */}
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={launchingKey !== null}
                  onClick={() => void launchApp({ detachTop: true })}
                  className="inline-flex h-8 flex-1 items-center justify-center gap-1.5 rounded-xl bg-sky-500/20 px-2.5 text-[11px] font-medium text-sky-200 ring-1 ring-sky-400/35 transition hover:bg-sky-500/30 disabled:opacity-50"
                >
                  <ArrowUpRight className="h-3.5 w-3.5" />
                  <span>
                    {launchingKey === '__detach_top__' ? '抽取中…' : '前台应用独立成窗'}
                  </span>
                </button>
                <button
                  type="button"
                  disabled={appsLoading}
                  onClick={() => void loadAppsAndSessions()}
                  className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-xl border border-white/10 bg-white/5 text-slate-300 transition hover:bg-white/10 hover:text-white disabled:opacity-50"
                  title="刷新手机应用与虚拟小窗"
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${appsLoading ? 'animate-spin' : ''}`} />
                </button>
              </div>

              {/* Search + filter */}
              <div className="flex items-center gap-1.5">
                <div className="relative flex-1">
                  <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-slate-500" />
                  <input
                    ref={searchInputRef}
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && filteredApps.length > 0) {
                        e.preventDefault();
                        const first = filteredApps[0];
                        void launchApp({ pkg: first.pkg, label: first.label });
                      } else if (e.key === 'Escape' && query) {
                        e.preventDefault();
                        setQuery('');
                      }
                    }}
                    placeholder="搜索应用名称或包名…"
                    className="h-8 w-full rounded-xl border border-white/10 bg-black/35 pl-8 pr-7 text-xs text-white placeholder:text-slate-500 focus:border-sky-400/60 focus:outline-none"
                  />
                  {query && (
                    <button
                      type="button"
                      onClick={() => setQuery('')}
                      className="absolute right-2 top-1/2 -translate-y-1/2 text-slate-400 hover:text-white"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  )}
                </div>
                <button
                  type="button"
                  onClick={() => setShowSystem((v) => !v)}
                  className={`h-8 shrink-0 rounded-xl border px-2.5 text-[11px] font-medium transition ${
                    showSystem
                      ? 'border-sky-400/40 bg-sky-500/15 text-sky-200'
                      : 'border-white/10 bg-white/5 text-slate-300 hover:bg-white/10'
                  }`}
                  title="切换仅显示第三方应用或包含系统应用"
                >
                  {showSystem ? `全部 ${apps.length}` : `第三方 ${userAppCount}`}
                </button>
              </div>

              {/* Open mode & native shortcut */}
              <div className="flex items-center justify-between gap-2 text-[10px] text-slate-400">
                <div className="inline-flex items-center gap-1 rounded-lg border border-white/10 bg-black/25 p-0.5">
                  <button
                    type="button"
                    onClick={() => setLaunchTarget('popup')}
                    className={`rounded-md px-2 py-0.5 font-medium transition ${
                      launchTarget === 'popup'
                        ? 'bg-white/15 text-white'
                        : 'text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    独立小窗
                  </button>
                  <button
                    type="button"
                    onClick={() => setLaunchTarget('tab')}
                    className={`rounded-md px-2 py-0.5 font-medium transition ${
                      launchTarget === 'tab'
                        ? 'bg-white/15 text-white'
                        : 'text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    新标签页
                  </button>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={launchingKey !== null}
                    onClick={() =>
                      void launchApp({ pkg: 'com.android.settings', label: '手机设置' })
                    }
                    className="inline-flex items-center gap-1 rounded-md border border-white/10 bg-white/5 px-2 py-0.5 text-[10px] text-slate-300 hover:bg-white/10 hover:text-white"
                  >
                    <Settings className="h-3 w-3" />
                    手机设置
                  </button>
                  {onOpenNativeAppsModal && (
                    <button
                      type="button"
                      onClick={onOpenNativeAppsModal}
                      className="inline-flex items-center gap-1 rounded-md border border-sky-400/30 bg-sky-500/10 px-2 py-0.5 text-[10px] text-sky-300 hover:bg-sky-500/20"
                      title="打开完整平行虚拟屏管理（支持原生 GPU 浮窗）"
                    >
                      <Layers className="h-3 w-3" />
                      完整管理
                    </button>
                  )}
                </div>
              </div>
            </div>

            <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-3">
              {appsError && (
                <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[11px] leading-relaxed text-amber-200">
                  {appsError}
                </div>
              )}

              {/* Running virtual display sessions */}
              {sessions.length > 0 && (
                <div className="space-y-1.5">
                  <div className="flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-emerald-300/90">
                    <span>运行中的平行小窗 ({sessions.length})</span>
                  </div>
                  <div className="space-y-1.5">
                    {sessions.map((s) => (
                      <div
                        key={`${s.displayId}-${s.pkg}`}
                        className="flex items-center justify-between gap-2 rounded-xl border border-emerald-400/25 bg-emerald-500/[0.08] px-2.5 py-2"
                      >
                        <button
                          type="button"
                          onClick={() => openAppWindowUrl(s.port, s.label)}
                          className="flex min-w-0 flex-1 items-center gap-2 text-left"
                          title="点击打开该应用独立小窗"
                        >
                          <span className="h-2 w-2 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.8)]" />
                          <div className="min-w-0">
                            <div className="truncate text-xs font-medium text-white">
                              {s.label}
                            </div>
                            <div className="truncate font-mono text-[10px] text-emerald-300/80">
                              Display #{s.displayId} · :{s.port}
                            </div>
                          </div>
                        </button>
                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            onClick={() => openAppWindowUrl(s.port, s.label)}
                            className="inline-flex h-6 w-6 items-center justify-center rounded-lg bg-white/10 text-slate-200 hover:bg-sky-500/30 hover:text-white"
                            title="打开小窗"
                          >
                            <ExternalLink className="h-3 w-3" />
                          </button>
                          <button
                            type="button"
                            disabled={launchingKey !== null}
                            onClick={() => void handleSessionAction(s, 'show')}
                            className="inline-flex h-6 items-center rounded-lg bg-white/10 px-1.5 text-[10px] text-slate-200 hover:bg-white/20"
                            title="切回手机主屏"
                          >
                            主屏
                          </button>
                          <button
                            type="button"
                            disabled={launchingKey !== null}
                            onClick={() => void handleSessionAction(s, 'close')}
                            className="inline-flex h-6 w-6 items-center justify-center rounded-lg bg-red-500/15 text-red-300 hover:bg-red-500/30"
                            title="关闭虚拟小窗"
                          >
                            <X className="h-3 w-3" />
                          </button>
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              {/* App grid */}
              {appsLoading && apps.length === 0 ? (
                <div className="flex flex-col items-center justify-center gap-2 py-12 text-xs text-slate-400">
                  <RefreshCw className="h-4 w-4 animate-spin text-sky-400" />
                  <span>正在读取手机应用列表…</span>
                </div>
              ) : filteredApps.length === 0 ? (
                <div className="flex flex-col items-center justify-center gap-1.5 py-12 text-center text-xs text-slate-400">
                  <Smartphone className="h-5 w-5 text-slate-500" />
                  <span>{query ? '没有匹配的应用' : '暂无可启动的应用列表'}</span>
                </div>
              ) : (
                <div className="grid grid-cols-2 gap-1.5">
                  {filteredApps.map((app) => {
                    const isLaunching = launchingKey === app.pkg;
                    return (
                      <button
                        key={app.pkg}
                        type="button"
                        disabled={launchingKey !== null}
                        onClick={() => void launchApp({ pkg: app.pkg, label: app.label })}
                        className={`group flex items-center gap-2 rounded-xl border px-2 py-2 text-left transition-all ${
                          isLaunching
                            ? 'border-sky-400/60 bg-sky-500/20'
                            : 'border-white/[0.07] bg-white/[0.03] hover:border-sky-400/40 hover:bg-white/[0.08]'
                        } disabled:opacity-60`}
                        title={`点击小窗启动 ${app.label} (${app.pkg})`}
                      >
                        <span
                          className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-gradient-to-br text-xs font-semibold shadow-sm ${badgeGradientFor(app.pkg)}`}
                        >
                          {isLaunching ? (
                            <RefreshCw className="h-3.5 w-3.5 animate-spin" />
                          ) : (
                            appInitial(app.label, app.pkg)
                          )}
                        </span>
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[11px] font-medium text-slate-100 group-hover:text-white">
                            {app.label}
                          </div>
                          <div className="truncate font-mono text-[9px] text-slate-500">
                            {isLaunching ? '正在启动小窗…' : app.pkg}
                          </div>
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        )}

        {/* ── TAB 2: INPUT & CLIPBOARD & HARDWARE CONTROLS ─────────────────── */}
        {activeTab === 'input' && (
          <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-3.5">
            {/* Direct Chinese / Text Input */}
            <section className="space-y-2 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="flex items-center justify-between">
                <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-white">
                  <Keyboard className="h-3.5 w-3.5 text-sky-400" />
                  中文 / 长文本直输
                </span>
                <span className="font-mono text-[10px] text-slate-500">Enter 发送</span>
              </div>
              <textarea
                rows={3}
                value={quickText}
                onChange={(e) => setQuickText(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                    e.preventDefault();
                    submitQuickText();
                  }
                }}
                placeholder="输入中文或文本，回车直接上屏到手机当前焦点输入框…"
                className="w-full resize-none rounded-xl border border-white/10 bg-black/40 p-2.5 text-xs text-white placeholder:text-slate-500 focus:border-sky-400/60 focus:outline-none"
              />
              <div className="flex items-center justify-end gap-1.5">
                {quickText && (
                  <button
                    type="button"
                    onClick={() => setQuickText('')}
                    className="h-7 rounded-lg px-2 text-[11px] text-slate-400 hover:bg-white/10 hover:text-white"
                  >
                    清空
                  </button>
                )}
                <button
                  type="button"
                  disabled={!quickText || phase !== 'live'}
                  onClick={submitQuickText}
                  className="inline-flex h-7 items-center gap-1 rounded-lg bg-sky-600 px-3 text-[11px] font-medium text-white hover:bg-sky-500 disabled:opacity-40"
                >
                  <Send className="h-3 w-3" />
                  发送到手机
                </button>
              </div>
            </section>

            {/* Hardware & System Quick Controls */}
            <section className="space-y-2 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="text-xs font-semibold text-white">硬件与系统快捷操作</div>
              <div className="grid grid-cols-2 gap-1.5">
                <button
                  type="button"
                  onClick={onToggleScreenOff}
                  className={`flex items-center gap-2 rounded-xl border px-2.5 py-2 text-left text-[11px] font-medium transition ${
                    screenOff
                      ? 'border-amber-400/50 bg-amber-500/20 text-amber-200'
                      : 'border-white/10 bg-white/[0.04] text-slate-200 hover:bg-white/10'
                  }`}
                >
                  {screenOff ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />}
                  <span>{screenOff ? '点亮手机屏' : '息屏控机'}</span>
                </button>
                <button
                  type="button"
                  onClick={() => onSendPhoneControl('rotate')}
                  className="flex items-center gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-left text-[11px] font-medium text-slate-200 hover:bg-white/10"
                >
                  <RotateCw className="h-3.5 w-3.5 text-sky-400" />
                  <span>旋转屏幕</span>
                </button>
                <button
                  type="button"
                  onClick={() => onSendPhoneControl('notifications')}
                  className="flex items-center gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-left text-[11px] font-medium text-slate-200 hover:bg-white/10"
                >
                  <Bell className="h-3.5 w-3.5 text-emerald-400" />
                  <span>下拉通知栏</span>
                </button>
                <button
                  type="button"
                  onClick={() => onSendPhoneControl('quick_settings')}
                  className="flex items-center gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-left text-[11px] font-medium text-slate-200 hover:bg-white/10"
                >
                  <SlidersHorizontal className="h-3.5 w-3.5 text-violet-400" />
                  <span>控制中心</span>
                </button>
                <button
                  type="button"
                  onClick={() => onSendPhoneControl('volume_up')}
                  className="flex items-center gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-left text-[11px] font-medium text-slate-200 hover:bg-white/10"
                >
                  <Volume2 className="h-3.5 w-3.5 text-slate-300" />
                  <span>音量 +</span>
                </button>
                <button
                  type="button"
                  onClick={() => onSendPhoneControl('volume_down')}
                  className="flex items-center gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-left text-[11px] font-medium text-slate-200 hover:bg-white/10"
                >
                  <Volume1 className="h-3.5 w-3.5 text-slate-300" />
                  <span>音量 −</span>
                </button>
                <button
                  type="button"
                  onClick={() => onSendPhoneControl('power')}
                  className="col-span-2 flex items-center justify-center gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-[11px] font-medium text-slate-200 hover:bg-white/10"
                >
                  <Power className="h-3.5 w-3.5 text-rose-400" />
                  <span>电源键（锁屏 / 唤醒）</span>
                </button>
              </div>
            </section>

            {/* Two-way Clipboard */}
            <section className="space-y-2 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="flex items-center justify-between">
                <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-white">
                  <Clipboard className="h-3.5 w-3.5 text-emerald-400" />
                  双向剪贴板
                </span>
              </div>
              <textarea
                rows={2}
                value={clipDraft}
                onChange={(e) => setClipDraft(e.target.value)}
                placeholder="粘贴内容写入手机剪贴板…"
                className="w-full resize-none rounded-xl border border-white/10 bg-black/40 p-2 text-xs text-white placeholder:text-slate-500 focus:border-emerald-400/60 focus:outline-none"
              />
              <div className="flex items-center justify-end gap-1.5">
                <button
                  type="button"
                  disabled={!clipDraft}
                  onClick={() => {
                    onSendClipboard(clipDraft, false);
                  }}
                  className="h-7 rounded-lg border border-white/10 bg-white/5 px-2.5 text-[11px] text-slate-200 hover:bg-white/15 disabled:opacity-40"
                >
                  仅写入
                </button>
                <button
                  type="button"
                  disabled={!clipDraft}
                  onClick={() => {
                    onSendClipboard(clipDraft, true);
                    setClipDraft('');
                  }}
                  className="inline-flex h-7 items-center gap-1 rounded-lg bg-emerald-600 px-2.5 text-[11px] font-medium text-white hover:bg-emerald-500 disabled:opacity-40"
                >
                  <Send className="h-3 w-3" />
                  写入并粘贴
                </button>
              </div>
              <div className="border-t border-white/10 pt-2">
                <div className="mb-1 flex items-center justify-between text-[10px] text-slate-400">
                  <span>来自手机的剪贴板</span>
                  <button
                    type="button"
                    disabled={!remoteClip}
                    onClick={onCopyRemoteClip}
                    className="inline-flex items-center gap-1 text-emerald-400 hover:underline disabled:opacity-40"
                  >
                    {clipCopied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                    {clipCopied ? '已复制' : '复制'}
                  </button>
                </div>
                <div className="max-h-20 overflow-y-auto break-all rounded-xl bg-black/35 p-2 font-mono text-[11px] text-slate-300">
                  {remoteClip || '尚无来自手机的剪贴板内容'}
                </div>
              </div>
            </section>
          </div>
        )}

        {/* ── TAB 3: STREAM QUALITY & SETTINGS ─────────────────────────────── */}
        {activeTab === 'settings' && (
          <div className="min-h-0 flex-1 space-y-3.5 overflow-y-auto p-3.5 text-xs">
            {/* Link status card */}
            <div className="rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-medium text-slate-300">当前链路</span>
                <span className="rounded-md bg-white/10 px-1.5 py-0.5 font-mono text-[10px] uppercase text-sky-300">
                  {activeBackend === 'webcodecs'
                    ? 'WebCodecs 硬解'
                    : activeBackend === 'mse'
                      ? 'MSE'
                      : '待命'}
                </span>
              </div>
              <div className="mt-1 truncate font-mono text-[11px] text-slate-400">
                {routeLabel}
              </div>
            </div>

            {/* Live FPS */}
            <div className="space-y-1.5 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="flex items-center justify-between text-[11px]">
                <span className="font-medium text-slate-200">目标帧率</span>
                <span className="text-[10px] text-slate-500">免重连实时生效</span>
              </div>
              <div className="grid grid-cols-5 gap-1">
                {[30, 60, 90, 120, 144].map((fps) => (
                  <button
                    key={fps}
                    type="button"
                    onClick={() => onSetLiveFps(fps)}
                    className={`rounded-lg py-1.5 text-[11px] font-medium transition ${
                      liveFps === fps
                        ? 'bg-emerald-500/25 text-emerald-200 ring-1 ring-emerald-400/50'
                        : 'bg-white/5 text-slate-300 hover:bg-white/15'
                    }`}
                  >
                    {fps}
                  </button>
                ))}
              </div>
            </div>

            {/* Live Bitrate */}
            <div className="space-y-1.5 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="flex items-center justify-between text-[11px]">
                <span className="font-medium text-slate-200">码率上限</span>
                <span className="text-[10px] text-slate-500">Mbps</span>
              </div>
              <div className="grid grid-cols-3 gap-1">
                {[4, 8, 12, 20, 32, 50].map((mbps) => (
                  <button
                    key={mbps}
                    type="button"
                    onClick={() => onSetLiveBitrate(mbps)}
                    className={`rounded-lg py-1.5 text-[11px] font-medium transition ${
                      liveBitrateMbps === mbps
                        ? 'bg-emerald-500/25 text-emerald-200 ring-1 ring-emerald-400/50'
                        : 'bg-white/5 text-slate-300 hover:bg-white/15'
                    }`}
                  >
                    {mbps}M
                  </button>
                ))}
              </div>
            </div>

            {/* Audio Route */}
            <div className="space-y-1.5 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="flex items-center justify-between text-[11px]">
                <span className="font-medium text-slate-200">声音输出</span>
                <button
                  type="button"
                  onClick={onToggleLocalMute}
                  className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] ${
                    localMuted
                      ? 'bg-amber-500/20 text-amber-300'
                      : 'bg-white/5 text-slate-300 hover:bg-white/10'
                  }`}
                >
                  {localMuted ? (
                    <VolumeX className="h-3 w-3" />
                  ) : (
                    <Volume2 className="h-3 w-3" />
                  )}
                  {localMuted ? '浏览器已静音' : '浏览器有声'}
                </button>
              </div>
              <div className="grid grid-cols-3 gap-1">
                {(
                  [
                    ['viewer', '本机出声'],
                    ['host', '手机出声'],
                    ['both', '双端出声'],
                  ] as const
                ).map(([mode, label]) => (
                  <button
                    key={mode}
                    type="button"
                    onClick={() => onSetAudioMode(mode)}
                    className={`rounded-lg py-1.5 text-[11px] font-medium transition ${
                      audioMode === mode
                        ? 'bg-sky-500/25 text-sky-200 ring-1 ring-sky-400/50'
                        : 'bg-white/5 text-slate-300 hover:bg-white/15'
                    }`}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>

            {/* Fit Mode & Decoder */}
            <div className="space-y-2.5 rounded-2xl border border-white/10 bg-white/[0.03] p-3">
              <div className="space-y-1.5">
                <div className="flex items-center justify-between text-[11px]">
                  <span className="font-medium text-slate-200">画面填充</span>
                  <span className="font-mono text-[10px] text-slate-500">Ctrl+Alt+F</span>
                </div>
                <div className="grid grid-cols-3 gap-1">
                  {(
                    [
                      ['contain', '完整适应'],
                      ['cover', '裁边满屏'],
                      ['stretch', '拉伸铺满'],
                    ] as const
                  ).map(([mode, label]) => (
                    <button
                      key={mode}
                      type="button"
                      onClick={() => onSelectFitMode(mode)}
                      className={`rounded-lg py-1.5 text-[11px] font-medium transition ${
                        fitMode === mode
                          ? 'bg-sky-500/25 text-sky-200 ring-1 ring-sky-400/50'
                          : 'bg-white/5 text-slate-300 hover:bg-white/15'
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="space-y-1.5 border-t border-white/10 pt-2.5">
                <div className="text-[11px] font-medium text-slate-200">浏览器解码器</div>
                <div className="grid grid-cols-3 gap-1">
                  {(['auto', 'webcodecs', 'mse'] as const).map((pref) => (
                    <button
                      key={pref}
                      type="button"
                      disabled={pref === 'webcodecs' && !webCodecsCapable}
                      onClick={() => onChangeDecoder(pref)}
                      className={`rounded-lg py-1.5 text-[11px] font-medium transition disabled:opacity-40 ${
                        decoderPref === pref
                          ? 'bg-emerald-500/25 text-emerald-200 ring-1 ring-emerald-400/50'
                          : 'bg-white/5 text-slate-300 hover:bg-white/15'
                      }`}
                    >
                      {pref === 'auto' ? '自动' : pref === 'webcodecs' ? 'WebCodecs' : 'MSE'}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            {/* Maintenance actions */}
            <div className="grid grid-cols-2 gap-1.5 pt-0.5">
              <button
                type="button"
                onClick={onRefreshIdr}
                className="inline-flex h-8 items-center justify-center gap-1.5 rounded-xl border border-white/10 bg-white/5 text-[11px] text-slate-200 hover:bg-white/10"
              >
                <RefreshCw className="h-3.5 w-3.5" />
                刷新画面帧
              </button>
              <button
                type="button"
                onClick={onResetInputs}
                className="inline-flex h-8 items-center justify-center gap-1.5 rounded-xl border border-white/10 bg-white/5 text-[11px] text-slate-200 hover:bg-white/10"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                重置键鼠
              </button>
              <button
                type="button"
                onClick={onReconnect}
                className="inline-flex h-8 items-center justify-center gap-1.5 rounded-xl border border-white/10 bg-white/5 text-[11px] text-slate-200 hover:bg-white/10"
              >
                <RefreshCw className="h-3.5 w-3.5 text-sky-400" />
                重新连接
              </button>
              {onFallbackLite && (
                <button
                  type="button"
                  onClick={onFallbackLite}
                  className="inline-flex h-8 items-center justify-center gap-1.5 rounded-xl border border-white/10 bg-white/5 text-[11px] text-slate-200 hover:bg-white/10"
                >
                  <span>轻量截屏点控</span>
                </button>
              )}
            </div>
          </div>
        )}
      </aside>
    </>
  );
}
