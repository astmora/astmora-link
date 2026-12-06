import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ArrowUpRight,
  ExternalLink,
  Globe,
  Layers,
  MonitorPlay,
  PictureInPicture2,
  Power,
  RefreshCw,
  Search,
  Smartphone,
  X,
  Zap,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Input } from './ui/input';

export interface AndroidAppsAsset {
  id: string;
  name: string;
  kind: string;
  online: boolean;
  virtual_ip?: string;
  host_node_id?: string;
}

export interface AndroidAppEntry {
  pkg: string;
  label: string;
  system: boolean;
  component?: string;
}

export interface AndroidVirtualSession {
  pkg: string;
  label: string;
  displayId: number;
  port: number;
  width: number;
  height: number;
  agentManaged?: boolean;
}

interface Props {
  open: boolean;
  asset: AndroidAppsAsset | null;
  accessKey: string;
  localToken?: string;
  nativeSupported: boolean;
  onClose: () => void;
  onOpenWebApp: (asset: AndroidAppsAsset, port: number, label: string, newTab?: boolean) => void;
  onOpenNativeApp?: (asset: AndroidAppsAsset, port: number, label: string) => Promise<void> | void;
  onNotice: (msg: string, tone?: 'default' | 'error') => void;
}

export function AndroidAppsModal({
  open,
  asset,
  accessKey,
  localToken,
  nativeSupported,
  onClose,
  onOpenWebApp,
  onOpenNativeApp,
  onNotice,
}: Props) {
  const [apps, setApps] = useState<AndroidAppEntry[]>([]);
  const [sessions, setSessions] = useState<AndroidVirtualSession[]>([]);
  const [screenBlanked, setScreenBlanked] = useState(false);
  const [shellPrivileged, setShellPrivileged] = useState<boolean | null>(null);
  const [boosting, setBoosting] = useState(false);
  const [loading, setLoading] = useState(false);
  const [openingKey, setOpeningKey] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [showSystem, setShowSystem] = useState(false);
  const [launchMode, setLaunchMode] = useState<'native' | 'web' | 'tab'>(
    nativeSupported ? 'native' : 'web',
  );

  useEffect(() => {
    setLaunchMode(nativeSupported ? 'native' : 'web');
  }, [nativeSupported]);

  const invokeAndroid = useCallback(
    async (action: string, params: Record<string, unknown> = {}) => {
      if (!asset) throw new Error('未选择手机资产');
      const resp = await fetch(`/api/v1/assets/${encodeURIComponent(asset.id)}/invoke`, {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${accessKey}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({ action, params }),
      });
      const res = (await resp.json()) as {
        ok?: boolean;
        result?: Record<string, unknown>;
        error?: string;
      };
      if (!resp.ok || !res.ok) {
        throw new Error(res.error || `调用 ${action} 失败 (${resp.status})`);
      }
      return res.result ?? {};
    },
    [asset, accessKey],
  );

  const loadData = useCallback(async () => {
    if (!asset) return;
    setLoading(true);
    setErr(null);
    try {
      const [appsRes, virtRes, statusRes] = await Promise.allSettled([
        invokeAndroid('android.apps'),
        invokeAndroid('android.virtual.list'),
        invokeAndroid('android.shell.status'),
      ]);

      if (appsRes.status === 'fulfilled') {
        const list = Array.isArray(appsRes.value.apps)
          ? (appsRes.value.apps as AndroidAppEntry[])
          : [];
        setApps(list);
      } else {
        setApps([]);
        setErr(appsRes.reason instanceof Error ? appsRes.reason.message : String(appsRes.reason));
      }

      if (virtRes.status === 'fulfilled') {
        const sess = Array.isArray(virtRes.value.sessions)
          ? (virtRes.value.sessions as AndroidVirtualSession[])
          : [];
        setSessions(sess);
      } else {
        setSessions([]);
      }

      if (statusRes.status === 'fulfilled') {
        setScreenBlanked(Boolean(statusRes.value.screenBlanked));
        setShellPrivileged(Boolean(statusRes.value.shellPrivileged ?? true));
      } else {
        setShellPrivileged(false);
      }
    } finally {
      setLoading(false);
    }
  }, [asset, invokeAndroid]);

  const handleBoostShell = useCallback(async () => {
    if (!asset) return;
    setBoosting(true);
    setErr(null);
    try {
      if (localToken) {
        const resp = await fetch('/api/local/android/boost', {
          method: 'POST',
          headers: {
            Authorization: `Bearer ${localToken}`,
            'Content-Type': 'application/json',
          },
          body: JSON.stringify({
            asset_id: asset.id,
            dst_node_id: asset.host_node_id || null,
            name: asset.name,
            virtual_ip: asset.virtual_ip || null,
            control_access_key: accessKey.trim() || null,
            force: true,
          }),
        });
        const data = (await resp.json()) as {
          ok?: boolean;
          running?: boolean;
          detail?: string;
          error?: string;
        };
        if (resp.ok && (data.ok || data.running)) {
          onNotice(data.detail || '已成功唤醒手机免弹窗特权引擎');
          await loadData();
          return;
        }
        const msg = data.detail || data.error || '未能自动唤醒手机特权引擎';
        setErr(msg);
        onNotice(msg, 'error');
        return;
      }
      const res = await invokeAndroid('android.shell.boost');
      if (res.running || res.ok) {
        onNotice(String(res.message || '手机端已自动启动免弹窗特权引擎'));
        await loadData();
      } else {
        const msg = String(res.error || res.message || '手机端未检测到已授权的 Shizuku 或 Root');
        setErr(msg);
        onNotice(msg, 'error');
      }
    } catch (e) {
      const msg = e instanceof Error ? e.message : '自动唤醒特权引擎失败';
      setErr(msg);
      onNotice(msg, 'error');
    } finally {
      setBoosting(false);
    }
  }, [accessKey, asset, invokeAndroid, loadData, localToken, onNotice]);

  useEffect(() => {
    if (!open || !asset) return;
    setQuery('');
    setShowSystem(false);
    setApps([]);
    setSessions([]);
    setShellPrivileged(null);
    setErr(null);
    void loadData();
  }, [open, asset, loadData]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return apps.filter((a) => {
      if (!showSystem && a.system) return false;
      if (!q) return true;
      return a.label.toLowerCase().includes(q) || a.pkg.toLowerCase().includes(q);
    });
  }, [apps, query, showSystem]);

  const openStreamWindow = useCallback(
    async (port: number, label: string, overrideMode?: 'native' | 'web' | 'tab') => {
      if (!asset) return;
      const mode = overrideMode ?? launchMode;
      if (mode === 'native' && nativeSupported && onOpenNativeApp) {
        await onOpenNativeApp(asset, port, label);
        return;
      }
      onClose();
      onOpenWebApp(asset, port, label, mode === 'tab');
    },
    [asset, launchMode, nativeSupported, onClose, onOpenNativeApp, onOpenWebApp],
  );

  const launchApp = useCallback(
    async (opts: { pkg?: string; label?: string; detachTop?: boolean }) => {
      if (!asset) return;
      const key = opts.detachTop ? '__detach_top__' : opts.pkg || '';
      setOpeningKey(key);
      setErr(null);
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
        onNotice(
          `已为「${label}」创建独立虚拟屏小窗 (UDP :${port}${res.reused ? ' · 已复用' : ''})`,
        );
        await openStreamWindow(port, label);
      } catch (e) {
        const msg = e instanceof Error ? e.message : '打开独立应用小窗失败';
        setErr(msg);
        onNotice(msg, 'error');
      } finally {
        setOpeningKey(null);
      }
    },
    [asset, invokeAndroid, onNotice, openStreamWindow],
  );

  const handleSessionAction = useCallback(
    async (
      session: AndroidVirtualSession,
      action: 'show' | 'close' | 'pip_toggle' | 'pip_dock',
    ) => {
      setOpeningKey(`sess:${session.displayId}:${action}`);
      try {
        if (action === 'show') {
          await invokeAndroid('android.virtual.show', {
            displayId: session.displayId,
            pkg: session.pkg,
          });
          onNotice(`已将「${session.label}」切回手机物理主屏`);
        } else if (action === 'close') {
          await invokeAndroid('android.virtual.close', {
            displayId: session.displayId,
            pkg: session.pkg,
          });
          onNotice(`已关闭「${session.label}」独立虚拟屏`);
        } else if (action === 'pip_toggle') {
          await invokeAndroid('android.pip', {
            action: 'toggle',
            displayId: session.displayId,
            port: session.port,
            pkg: session.pkg,
            label: session.label,
            width: session.width,
            height: session.height,
          });
          onNotice(`已切换手机端「${session.label}」悬浮小窗`);
        } else if (action === 'pip_dock') {
          await invokeAndroid('android.pip', { action: 'dock' });
          onNotice('已将手机悬浮小窗贴边收起');
        }
        await loadData();
      } catch (e) {
        onNotice(e instanceof Error ? e.message : '操作虚拟屏会话失败', 'error');
      } finally {
        setOpeningKey(null);
      }
    },
    [invokeAndroid, loadData, onNotice],
  );

  const toggleDisplayPower = useCallback(async () => {
    setOpeningKey('display_power');
    try {
      const nextOn = screenBlanked;
      const res = await invokeAndroid('android.display.power', { on: nextOn });
      setScreenBlanked(Boolean(res.screenBlanked));
      onNotice(nextOn ? '已恢复手机物理屏亮屏' : '已关闭手机物理屏（息屏省电控机）');
    } catch (e) {
      onNotice(e instanceof Error ? e.message : '切换息屏状态失败', 'error');
    } finally {
      setOpeningKey(null);
    }
  }, [invokeAndroid, onNotice, screenBlanked]);

  if (!open || !asset) return null;

  const sysCount = apps.filter((a) => a.system).length;
  const userCount = apps.length - sysCount;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="flex max-h-[88vh] w-full max-w-2xl flex-col rounded-2xl border border-border/90 bg-card shadow-2xl">
        {/* Header */}
        <div className="flex items-center justify-between border-b border-border/70 px-5 py-4">
          <div className="flex items-center gap-3">
            <div className="flex h-9 w-9 items-center justify-center rounded-xl border border-sky-500/35 bg-sky-500/15 text-sky-500">
              <Smartphone className="h-4 w-4" />
            </div>
            <div>
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-sm font-semibold">
                  {asset.name} · 平行虚拟屏应用小窗
                </h3>
                {shellPrivileged === true && (
                  <Badge className="border-emerald-500/35 bg-emerald-500/15 px-1.5 py-0 text-[10px] font-medium text-emerald-600 dark:text-emerald-300">
                    UID 2000 免录屏特权在线
                  </Badge>
                )}
                {shellPrivileged === false && (
                  <Badge className="border-amber-500/35 bg-amber-500/15 px-1.5 py-0 text-[10px] font-medium text-amber-600 dark:text-amber-300">
                    特权引擎未启动
                  </Badge>
                )}
              </div>
              <p className="text-[11px] text-muted-foreground">
                每个应用独占独立 VirtualDisplay 与触控焦点，多窗并排互不打断手机主屏
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-muted-foreground hover:bg-secondary hover:text-foreground"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Action Strip */}
        <div className="space-y-3 border-b border-border/60 px-5 py-3.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                size="sm"
                disabled={openingKey !== null}
                onClick={() => void launchApp({ detachTop: true })}
                className="h-8 bg-sky-600 text-xs text-white hover:bg-sky-500"
              >
                <ArrowUpRight className="h-3.5 w-3.5" />
                {openingKey === '__detach_top__'
                  ? '正在抽取前台应用…'
                  : '将当前前台应用独立成窗'}
              </Button>
              <Button
                type="button"
                size="sm"
                variant={screenBlanked ? 'secondary' : 'outline'}
                disabled={openingKey !== null}
                onClick={() => void toggleDisplayPower()}
                className="h-8 text-xs"
                title="关闭/点亮手机物理屏幕，串流与虚拟屏保持运行"
              >
                <Power className="h-3.5 w-3.5" />
                {screenBlanked ? '恢复亮屏' : '息屏控机'}
              </Button>
            </div>

            <div className="flex items-center gap-2">
              {/* Launch Target Mode */}
              <div className="inline-flex rounded-lg border border-border/70 bg-background/60 p-0.5 text-[11px]">
                {nativeSupported && (
                  <button
                    type="button"
                    onClick={() => setLaunchMode('native')}
                    className={`inline-flex items-center gap-1 rounded-md px-2 py-1 font-medium transition-colors ${
                      launchMode === 'native'
                        ? 'bg-primary text-primary-foreground'
                        : 'text-muted-foreground hover:text-foreground'
                    }`}
                  >
                    <MonitorPlay className="h-3 w-3" />
                    原生窗
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => setLaunchMode('web')}
                  className={`inline-flex items-center gap-1 rounded-md px-2 py-1 font-medium transition-colors ${
                    launchMode === 'web'
                      ? 'bg-primary text-primary-foreground'
                      : 'text-muted-foreground hover:text-foreground'
                  }`}
                >
                  <Globe className="h-3 w-3" />
                  页内
                </button>
                <button
                  type="button"
                  onClick={() => setLaunchMode('tab')}
                  className={`inline-flex items-center gap-1 rounded-md px-2 py-1 font-medium transition-colors ${
                    launchMode === 'tab'
                      ? 'bg-primary text-primary-foreground'
                      : 'text-muted-foreground hover:text-foreground'
                  }`}
                  title="在新浏览器标签页独立打开，便于多窗并排"
                >
                  <ExternalLink className="h-3 w-3" />
                  新标签
                </button>
              </div>

              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="h-8 w-8"
                onClick={() => void loadData()}
                disabled={loading}
                title="刷新应用列表与虚拟屏会话"
              >
                <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
              </Button>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <div className="relative min-w-[200px] flex-1">
              <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
              <Input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="搜索应用名称或包名（如 微信、设置、com.tencent...）"
                className="h-8 pl-8 text-xs"
              />
            </div>
            <div className="inline-flex rounded-lg border border-border/70 bg-background/60 p-0.5 text-[11px]">
              <button
                type="button"
                onClick={() => setShowSystem(false)}
                className={`rounded-md px-2.5 py-1 font-medium transition-colors ${
                  !showSystem
                    ? 'bg-primary text-primary-foreground'
                    : 'text-muted-foreground hover:text-foreground'
                }`}
              >
                第三方 ({userCount})
              </button>
              <button
                type="button"
                onClick={() => setShowSystem(true)}
                className={`rounded-md px-2.5 py-1 font-medium transition-colors ${
                  showSystem
                    ? 'bg-primary text-primary-foreground'
                    : 'text-muted-foreground hover:text-foreground'
                }`}
              >
                全部 ({apps.length})
              </button>
            </div>
          </div>
        </div>

        {/* Body */}
        <div className="min-h-[260px] flex-1 space-y-4 overflow-y-auto p-5">
          {(err || shellPrivileged === false) && (
            <div className="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-800 dark:bg-amber-950/40 dark:text-amber-200">
              <span className="min-w-0 flex-1">
                {err || '当前手机免弹窗特权引擎（ShellHostMain）未运行，直接连屏会弹出系统录屏提示。'}
              </span>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={boosting || loading}
                onClick={() => void handleBoostShell()}
                className="h-7 shrink-0 border-amber-500/50 bg-background/80 text-[11px] hover:bg-amber-500/20"
              >
                <Zap className={`h-3 w-3 ${boosting ? 'animate-pulse' : ''}`} />
                {boosting ? '唤醒中…' : '自动唤醒特权引擎'}
              </Button>
            </div>
          )}

          {/* Active Parallel VirtualDisplay Sessions */}
          {sessions.length > 0 && (
            <div className="space-y-2">
              <div className="flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground">
                <Layers className="h-3.5 w-3.5 text-sky-500" />
                <span>运行中的虚拟屏小窗 ({sessions.length})</span>
              </div>
              <div className="space-y-1.5">
                {sessions.map((s) => (
                  <div
                    key={s.displayId}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-sky-500/30 bg-sky-500/5 px-3 py-2"
                  >
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5 text-xs font-medium">
                        <span className="truncate">{s.label || s.pkg}</span>
                        <Badge variant="outline" className="px-1.5 py-0 font-mono text-[10px]">
                          Display #{s.displayId} · :{s.port}
                        </Badge>
                      </div>
                      <div className="truncate font-mono text-[10px] text-muted-foreground">
                        {s.pkg} · {s.width}×{s.height}
                      </div>
                    </div>
                    <div className="flex flex-wrap items-center gap-1">
                      <Button
                        type="button"
                        size="sm"
                        className="h-7 px-2 text-[11px]"
                        onClick={() => void openStreamWindow(s.port, s.label || s.pkg)}
                      >
                        打开画面
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 px-2 text-[11px]"
                        disabled={openingKey !== null}
                        onClick={() => void handleSessionAction(s, 'pip_toggle')}
                        title="在手机屏幕上显示/隐藏无边界悬浮小窗（VirtualDisplayPipOverlay）"
                      >
                        <PictureInPicture2 className="h-3 w-3" />
                        手机悬浮窗
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 px-2 text-[11px]"
                        disabled={openingKey !== null}
                        onClick={() => void handleSessionAction(s, 'show')}
                      >
                        切回主屏
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-7 px-2 text-[11px] text-destructive hover:text-destructive"
                        disabled={openingKey !== null}
                        onClick={() => void handleSessionAction(s, 'close')}
                      >
                        关闭
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}

          {loading ? (
            <div className="flex h-44 items-center justify-center text-xs text-muted-foreground">
              <RefreshCw className="mr-2 h-4 w-4 animate-spin text-primary" />
              正在通过 Link 加密通道读取手机已安装应用…
            </div>
          ) : filtered.length === 0 ? (
            <div className="flex h-44 flex-col items-center justify-center gap-3 text-center text-xs text-muted-foreground">
              <p className="max-w-md">
                {apps.length === 0
                  ? '未获取到应用列表，请点击下方尝试通过本机 ADB / 手机 Shizuku / Root 自动唤醒免弹窗特权引擎，或手动执行 ./scripts/android-shell-host.sh start'
                  : '当前筛选条件下无匹配应用，可切换「全部」或清空搜索框'}
              </p>
              {apps.length === 0 && (
                <Button
                  type="button"
                  size="sm"
                  disabled={boosting || loading}
                  onClick={() => void handleBoostShell()}
                  className="h-8 text-xs"
                >
                  <Zap className="h-3.5 w-3.5" />
                  {boosting ? '正在自动唤醒特权引擎…' : '自动唤醒特权引擎 (ADB / Shizuku / Root)'}
                </Button>
              )}
            </div>
          ) : (
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              {filtered.map((app) => {
                const isOpening = openingKey === app.pkg;
                return (
                  <button
                    key={app.pkg}
                    type="button"
                    disabled={openingKey !== null}
                    onClick={() => void launchApp({ pkg: app.pkg, label: app.label })}
                    className="group flex items-center justify-between gap-2.5 rounded-xl border border-border/65 bg-background/45 px-3.5 py-2.5 text-left transition-all hover:border-sky-400/60 hover:bg-sky-500/10 disabled:opacity-50"
                  >
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-xs font-medium text-foreground group-hover:text-sky-600 dark:group-hover:text-sky-300">
                          {app.label}
                        </span>
                        {app.system && (
                          <Badge
                            variant="outline"
                            className="shrink-0 px-1 py-0 text-[9px] text-muted-foreground"
                          >
                            系统
                          </Badge>
                        )}
                      </div>
                      <div className="mt-0.5 truncate font-mono text-[10px] text-muted-foreground">
                        {app.pkg}
                      </div>
                    </div>
                    <span className="shrink-0 rounded-lg bg-secondary/80 px-2 py-1 text-[10px] font-medium text-muted-foreground group-hover:bg-sky-500/20 group-hover:text-sky-700 dark:group-hover:text-sky-300">
                      {isOpening ? '打开中…' : '独立打开'}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
