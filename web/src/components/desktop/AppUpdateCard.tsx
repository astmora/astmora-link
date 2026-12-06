import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  CheckCircle2,
  Download,
  ExternalLink,
  RefreshCw,
  ShieldCheck,
  Sparkles,
} from 'lucide-react';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../ui/card';
import { Input } from '../ui/input';
import { cn } from '../../lib/utils';
import type { LocalNodeStatus, ServerHealth } from '../app/types';

const DEFAULT_RELEASES_URL = '';
const RELEASES_URL_PLACEHOLDER = 'https://releases.example.com';

export interface LatestReleaseManifest {
  app?: string;
  app_name?: string;
  channel?: string;
  version_code: number;
  version_name: string;
  platform: string;
  has_update: boolean;
  force_update?: boolean;
  min_required_code?: number;
  notes?: string;
  download_url: string;
  filename?: string;
  sha256?: string;
  signature?: string;
  signing_pubkey?: string;
  size_bytes?: number;
  published_at?: number;
}

export interface LocalUpdateStatusSnapshot {
  ok?: boolean;
  app_slug: string;
  platform: string;
  channel: string;
  current_version_code: number;
  current_version_name: string;
  releases_base_url: string;
  supports_auto_apply: boolean;
  state:
    | 'idle'
    | 'checking'
    | 'up_to_date'
    | 'available'
    | 'downloading'
    | 'verifying'
    | 'installing'
    | 'installer_launched'
    | 'restarting'
    | 'error'
    | string;
  progress: number;
  downloaded_bytes: number;
  total_bytes: number;
  message: string;
  error?: string | null;
  last_checked_at: number;
  latest?: LatestReleaseManifest | null;
}

interface ReleaseHubArtifact {
  platform: string;
  filename: string;
  size_bytes: number;
  sha256: string;
  download_url: string;
}

interface ReleaseHubRelease {
  version_code: number;
  version_name: string;
  channel: string;
  notes: string;
  published_at: number;
  artifacts: ReleaseHubArtifact[];
}

interface ReleaseHubAppSummary {
  slug?: string;
  name?: string;
  releases?: ReleaseHubRelease[];
}

export interface AppUpdateCardProps {
  clientIsLocal: boolean;
  isLanRemote?: boolean;
  isServerConsole: boolean;
  localToken: string;
  localNodeStatus: LocalNodeStatus | null;
  health: ServerHealth | null;
  onRefreshStatusAll: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const PLATFORM_LABELS: Record<string, string> = {
  'windows-x64': 'Windows (x64)',
  'windows-arm64': 'Windows (ARM64)',
  'linux-x64': 'Linux (x64)',
  'linux-arm64': 'Linux (ARM64)',
  'macos-arm64': 'macOS (Apple Silicon)',
  'macos-x64': 'macOS (Intel)',
  'android-full': 'Android 完整版 (APK)',
  'android-console': 'Android 主控版 (APK)',
  'android-node': 'Android 被控节点版 (APK)',
  'android-controller': 'Android 主控版 (APK)',
  'harmonyos-arm64': 'HarmonyOS NEXT (HAP)',
};

function formatBytes(bytes?: number): string {
  if (!bytes || bytes <= 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function resolveArtifactUrl(baseUrl: string, raw: string): string {
  const clean = (raw || '').trim();
  if (!clean) return '';
  if (clean.startsWith('http://') || clean.startsWith('https://')) return clean;
  const base = baseUrl.trim().replace(/\/+$/, '');
  return clean.startsWith('/') ? `${base}${clean}` : `${base}/${clean}`;
}

export function AppUpdateCard({
  clientIsLocal,
  isLanRemote,
  isServerConsole,
  localToken,
  localNodeStatus,
  health,
  onRefreshStatusAll,
  onNotify,
}: AppUpdateCardProps) {
  const canUseLocalApi = clientIsLocal && Boolean(localToken);
  const [localSnap, setLocalSnap] = useState<LocalUpdateStatusSnapshot | null>(null);
  const [checking, setChecking] = useState(false);
  const [applying, setApplying] = useState(false);
  const [showCustomUrl, setShowCustomUrl] = useState(false);
  const [customUrl, setCustomUrl] = useState('');

  // Remote / Server Console release hub state
  const [hubRelease, setHubRelease] = useState<ReleaseHubRelease | null>(null);
  const [hubError, setHubError] = useState('');
  const [hubLoading, setHubLoading] = useState(false);

  const onNotifyRef = useRef(onNotify);
  onNotifyRef.current = onNotify;
  const onRefreshRef = useRef(onRefreshStatusAll);
  onRefreshRef.current = onRefreshStatusAll;
  const initialBootIdRef = useRef<string | null>(localNodeStatus?.boot_id || null);

  useEffect(() => {
    if (!initialBootIdRef.current && localNodeStatus?.boot_id) {
      initialBootIdRef.current = localNodeStatus.boot_id;
    }
  }, [localNodeStatus?.boot_id]);

  // Capture initial boot_id on mount so self-update restart probe never reloads into the old binary.
  useEffect(() => {
    if (!canUseLocalApi) return;
    let cancelled = false;
    void (async () => {
      try {
        const res = await fetch('/api/local/ping', { cache: 'no-store' });
        if (!res.ok || cancelled) return;
        const data = (await res.json().catch(() => null)) as { boot_id?: string } | null;
        if (!cancelled && typeof data?.boot_id === 'string' && data.boot_id) {
          initialBootIdRef.current = data.boot_id;
        }
      } catch {
        // ignore transient ping error
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [canUseLocalApi]);

  const effectiveReleasesBase = useMemo(() => {
    const raw =
      localSnap?.releases_base_url ||
      localNodeStatus?.releases_base_url ||
      health?.releases_base_url ||
      DEFAULT_RELEASES_URL;
    return raw.trim().replace(/\/+$/, '');
  }, [localSnap?.releases_base_url, localNodeStatus?.releases_base_url, health?.releases_base_url]);

  const fetchRemoteHubSummary = useCallback(
    async (silent = false) => {
      if (!silent) setHubLoading(true);
      setHubError('');
      try {
        let res = await fetch('/api/v1/releases/summary', {
          cache: 'no-store',
        });
        if (res.status === 404) {
          if (!effectiveReleasesBase) {
            throw new Error('尚未配置更新中心地址');
          }
          res = await fetch(`${effectiveReleasesBase}/api/v1/apps/moralink`, {
            cache: 'no-store',
          });
        }
        if (!res.ok) {
          throw new Error(`HTTP ${res.status}`);
        }
        const data = (await res.json()) as ReleaseHubAppSummary & {
          summary?: ReleaseHubAppSummary;
        };
        const allReleases = Array.isArray(data.releases)
          ? data.releases
          : Array.isArray(data.summary?.releases)
            ? data.summary.releases
            : [];
        const stableReleases = allReleases.filter((r) => r.channel === 'stable');
        const candidates = stableReleases.length > 0 ? stableReleases : allReleases;
        const latest = candidates.reduce<ReleaseHubRelease | null>(
          (best, cur) => (!best || cur.version_code > best.version_code ? cur : best),
          null,
        );
        setHubRelease(latest);
        if (!silent && latest) {
          onNotifyRef.current(`已同步更新中心最新版本 v${latest.version_name}`);
        }
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        setHubError(`连接更新中心失败: ${msg}`);
        if (!silent) onNotifyRef.current(`检查更新中心失败: ${msg}`, 'error');
      } finally {
        if (!silent) setHubLoading(false);
      }
    },
    [effectiveReleasesBase],
  );

  const fetchLocalUpdateStatus = useCallback(
    async (interactive = false) => {
      if (!canUseLocalApi && !isLanRemote) return;
      if (interactive) setChecking(true);
      try {
        const headers: Record<string, string> = {};
        if (localToken) headers.Authorization = `Bearer ${localToken}`;
        const res = await fetch('/api/local/update', { headers, cache: 'no-store' });
        if (!res.ok) {
          if (res.status === 404) {
            void fetchRemoteHubSummary(!interactive);
            return;
          }
          if (interactive) onNotifyRef.current(`获取宿主机更新状态失败 (HTTP ${res.status})`, 'error');
          return;
        }
        const data = (await res.json()) as LocalUpdateStatusSnapshot;
        if (data && data.current_version_name) {
          setLocalSnap(data);
          setCustomUrl((prev) => prev || data.releases_base_url || DEFAULT_RELEASES_URL);
          if (interactive) {
            onRefreshRef.current();
            if (data.latest?.has_update) {
              onNotifyRef.current(
                `宿主机检测到新版本 MoraLink v${data.latest.version_name} (Build ${data.latest.version_code})`,
              );
            } else {
              onNotifyRef.current(`宿主机当前为 v${data.current_version_name}`);
            }
          }
        }
      } catch (e) {
        // Ignore transient errors (e.g. while restarting after update).
        if (interactive) {
          onNotifyRef.current(`获取宿主机更新状态失败: ${String(e)}`, 'error');
        }
      } finally {
        if (interactive) setChecking(false);
      }
    },
    [canUseLocalApi, isLanRemote, localToken, fetchRemoteHubSummary],
  );

  useEffect(() => {
    if (canUseLocalApi || isLanRemote) {
      void fetchLocalUpdateStatus(false);
    } else {
      void fetchRemoteHubSummary(true);
    }
  }, [canUseLocalApi, isLanRemote, fetchLocalUpdateStatus, fetchRemoteHubSummary]);

  const isBusyState =
    localSnap?.state === 'checking' ||
    localSnap?.state === 'downloading' ||
    localSnap?.state === 'verifying' ||
    localSnap?.state === 'installing' ||
    localSnap?.state === 'installer_launched' ||
    localSnap?.state === 'restarting';

  // Fast poll while download / verification / install / interactive wizard / restart is in progress.
  useEffect(() => {
    if (!canUseLocalApi || !isBusyState) return;
    const timer = window.setInterval(() => {
      void fetchLocalUpdateStatus(false);
    }, 600);
    return () => window.clearInterval(timer);
  }, [canUseLocalApi, isBusyState, fetchLocalUpdateStatus]);

  // When restarting (or waiting for interactive Windows installer to finish & relaunch), probe
  // `/api/local/ping` with overlap guard and ONLY reload once `/api/local/ping` returns a different
  // `boot_id` (or fails and subsequently recovers).
  useEffect(() => {
    const waitingRestart =
      localSnap?.state === 'restarting' || localSnap?.state === 'installer_launched';
    if (!canUseLocalApi || !waitingRestart) return;
    let cancelled = false;
    let inFlight = false;
    let sawFailure = false;
    let baselineBootId = initialBootIdRef.current || localNodeStatus?.boot_id || null;

    const probe = async () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      try {
        const res = await fetch('/api/local/ping', { cache: 'no-store' });
        if (cancelled) return;
        if (!res.ok) {
          sawFailure = true;
          return;
        }
        const data = (await res.json().catch(() => null)) as {
          ok?: boolean;
          boot_id?: string;
        } | null;
        if (cancelled) return;
        const nextBootId =
          typeof data?.boot_id === 'string' && data.boot_id.trim() ? data.boot_id.trim() : null;
        if (baselineBootId && nextBootId) {
          if (nextBootId !== baselineBootId) {
            window.clearInterval(probeTimer);
            window.location.reload();
          }
          // Same boot_id means the old binary hasn't exited yet; wait for the upgraded process.
        } else if (sawFailure) {
          window.clearInterval(probeTimer);
          window.location.reload();
        } else if (!baselineBootId && nextBootId) {
          baselineBootId = nextBootId;
          initialBootIdRef.current = nextBootId;
        }
      } catch {
        // Expected briefly while old binary exits and upgraded binary binds 16889.
        sawFailure = true;
      } finally {
        inFlight = false;
      }
    };

    const probeTimer = window.setInterval(() => {
      void probe();
    }, 1200);
    return () => {
      cancelled = true;
      window.clearInterval(probeTimer);
    };
  }, [canUseLocalApi, localSnap?.state, localNodeStatus?.boot_id]);

  async function handleLocalCheck(overrideUrl?: string) {
    if (!canUseLocalApi) return;
    setChecking(true);
    try {
      const body: Record<string, string> = {};
      if (overrideUrl && overrideUrl.trim()) {
        body.releases_base_url = overrideUrl.trim();
      }
      const res = await fetch('/api/local/update/check', {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${localToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify(body),
      });
      const data = (await res.json()) as LocalUpdateStatusSnapshot & {
        error?: string;
        status?: LocalUpdateStatusSnapshot;
      };
      if (!res.ok || data.ok === false) {
        if (res.status === 404) {
          await fetchRemoteHubSummary(false);
          return;
        }
        if (data.status) setLocalSnap(data.status);
        onNotify(data.error || '检查更新失败', 'error');
        return;
      }
      setLocalSnap(data);
      onRefreshRef.current();
      if (data.latest?.has_update) {
        onNotify(`发现新版本 MoraLink v${data.latest.version_name} (Build ${data.latest.version_code})`);
      } else {
        onNotify(`当前已是最新版本 (v${data.current_version_name})`);
      }
    } catch (e) {
      onNotify(`检查更新失败: ${String(e)}`, 'error');
    } finally {
      setChecking(false);
    }
  }

  async function handleLocalApply(force = false) {
    if (!canUseLocalApi) return;
    setApplying(true);
    try {
      const res = await fetch('/api/local/update/apply', {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${localToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({ force }),
      });
      const data = (await res.json()) as LocalUpdateStatusSnapshot & {
        error?: string;
        status?: LocalUpdateStatusSnapshot;
      };
      if (!res.ok || data.ok === false) {
        if (data.status) setLocalSnap(data.status);
        onNotify(data.error || '启动应用内更新失败', 'error');
        return;
      }
      setLocalSnap(data);
      onNotify('已开始在后台下载并校验更新包…');
    } catch (e) {
      onNotify(`启动应用内更新失败: ${String(e)}`, 'error');
    } finally {
      setApplying(false);
    }
  }

  const currentVerName =
    localSnap?.current_version_name ||
    localNodeStatus?.app_version_name ||
    health?.app_version_name ||
    '';
  const currentVerCode =
    localSnap?.current_version_code ||
    localNodeStatus?.app_version_code ||
    health?.app_version_code ||
    0;
  const hasLocalUpdate = Boolean(localSnap?.latest?.has_update);
  const remoteHubHasNewer = Boolean(
    !canUseLocalApi &&
      !isLanRemote &&
      hubRelease &&
      currentVerCode > 0 &&
      hubRelease.version_code > currentVerCode,
  );
  const hubWebUrl = `${effectiveReleasesBase}/apps/moralink`;

  return (
    <Card className={cn((hasLocalUpdate || remoteHubHasNewer) && 'border-primary/45')}>
      <CardHeader className="pb-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <CardTitle className="flex items-center gap-2 text-sm">
              <Sparkles className="h-4 w-4 text-primary" />
              应用版本与更新
              {(hasLocalUpdate || remoteHubHasNewer) && (
                <Badge className="bg-primary text-[10px] text-primary-foreground">
                  发现新版本 v
                  {localSnap?.latest?.version_name || hubRelease?.version_name}
                </Badge>
              )}
            </CardTitle>
            <CardDescription className="mt-1 text-xs">
              {canUseLocalApi
                ? '直连自建发布中心检查更新，支持 SHA-256 与 Ed25519 签名校验及一键自动安装重启'
                : isLanRemote
                  ? '局域网远端只读视图：可查看宿主机版本与更新详情或手动下载，自动安装请在宿主机桌面端执行'
                  : isServerConsole
                    ? '查看当前服务端版本，并直接获取 Windows / Linux / Android / 鸿蒙 全端安装包'
                    : '查看当前版本与多端发布包'}
            </CardDescription>
          </div>
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 gap-1.5 text-xs"
              disabled={checking || hubLoading || isBusyState}
              onClick={() => {
                if (canUseLocalApi) {
                  void handleLocalCheck();
                } else if (isLanRemote) {
                  void fetchLocalUpdateStatus(true);
                } else {
                  void fetchRemoteHubSummary(false);
                }
              }}
            >
              <RefreshCw
                className={cn('h-3.5 w-3.5', (checking || hubLoading) && 'animate-spin')}
              />
              {checking || hubLoading ? '检查中…' : '检查更新'}
            </Button>
            <a
              href={hubWebUrl}
              target="_blank"
              rel="noreferrer"
              className="inline-flex h-7 items-center gap-1 rounded-md border border-border/70 bg-background px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
            >
              全端下载页
              <ExternalLink className="h-3 w-3" />
            </a>
          </div>
        </div>
      </CardHeader>

      <CardContent className="space-y-3">
        {/* Version Summary Banner */}
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border/70 bg-muted/25 px-3.5 py-2.5">
          <div className="min-w-0 space-y-0.5">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <span className="font-semibold text-foreground">
                MoraLink {currentVerName ? `v${currentVerName}` : '—'}
              </span>
              <Badge variant="secondary" className="font-mono text-[10px]">
                Build {currentVerCode > 0 ? currentVerCode : '—'}
              </Badge>
              {localSnap?.platform && (
                <Badge variant="outline" className="font-mono text-[10px]">
                  {PLATFORM_LABELS[localSnap.platform] || localSnap.platform}
                </Badge>
              )}
              {localSnap?.state === 'up_to_date' && (
                <span className="inline-flex items-center gap-1 text-[11px] text-emerald-600 dark:text-emerald-400">
                  <CheckCircle2 className="h-3.5 w-3.5" />
                  已是最新
                </span>
              )}
            </div>
            <div className="text-[11px] text-muted-foreground">
              {localSnap?.message ||
                (isServerConsole
                  ? `服务端运行版本 · 更新中心 ${effectiveReleasesBase || '未配置'}`
                  : `更新中心：${effectiveReleasesBase || '未配置（点击右侧自定义更新源）'}`)}
            </div>
          </div>

          {canUseLocalApi && (
            <button
              type="button"
              onClick={() => setShowCustomUrl((v) => !v)}
              className="text-[11px] text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
            >
              {showCustomUrl ? '收起更新源设置' : '自定义更新源'}
            </button>
          )}
        </div>

        {/* Custom Release Center URL (Local Desktop / Node) */}
        {canUseLocalApi && showCustomUrl && (
          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-border/70 bg-background/60 p-2.5">
            <Input
              value={customUrl}
              onChange={(e) => setCustomUrl(e.target.value)}
              placeholder={RELEASES_URL_PLACEHOLDER}
              className="h-8 min-w-[220px] flex-1 font-mono text-xs"
            />
            <Button
              type="button"
              size="sm"
              variant="secondary"
              className="h-8 text-xs"
              disabled={checking || isBusyState}
              onClick={() => void handleLocalCheck(customUrl)}
            >
              保存并检查
            </Button>
          </div>
        )}

        {/* Active Update Progress Bar */}
        {canUseLocalApi &&
          (localSnap?.state === 'downloading' ||
            localSnap?.state === 'verifying' ||
            localSnap?.state === 'installing' ||
            localSnap?.state === 'installer_launched' ||
            localSnap?.state === 'restarting') && (
            <div className="space-y-1.5 rounded-lg border border-primary/35 bg-primary/[0.06] px-3.5 py-3">
              <div className="flex items-center justify-between gap-2 text-xs">
                <span className="font-medium text-foreground">
                  {localSnap.message || '正在处理更新…'}
                </span>
                <span className="font-mono text-primary">
                  {localSnap.state === 'downloading'
                    ? `${localSnap.progress}%`
                    : localSnap.state === 'verifying'
                      ? '校验中'
                      : localSnap.state === 'installing'
                        ? '安装中'
                        : localSnap.state === 'installer_launched'
                          ? '安装向导已启动'
                          : '重启中'}
                </span>
              </div>
              <div className="h-2 w-full overflow-hidden rounded-full bg-secondary">
                <div
                  className="h-full rounded-full bg-primary transition-all duration-200"
                  style={{
                    width: `${
                      localSnap.state === 'downloading'
                        ? Math.max(4, Math.min(100, localSnap.progress))
                        : 100
                    }%`,
                  }}
                />
              </div>
              {localSnap.state === 'installer_launched' && (
                <div className="text-[11px] text-muted-foreground">
                  已在桌面弹出 Windows 安装向导，请按向导点击完成安装（取消后可随时重试，安装完成后本页面会自动刷新）…
                </div>
              )}
              {localSnap.state === 'restarting' && (
                <div className="text-[11px] text-muted-foreground">
                  新版 MoraLink 正在后台完成替换并重启，页面将在服务就绪后自动刷新…
                </div>
              )}
            </div>
          )}

        {/* Error Display */}
        {(localSnap?.error || hubError) && (
          <div className="flex items-start gap-2 rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            <span>{localSnap?.error || hubError}</span>
          </div>
        )}

        {/* Local Desktop / Node or LAN Remote Available Release Details */}
        {(canUseLocalApi || isLanRemote) && localSnap?.latest?.has_update && (
          <div className="space-y-3 rounded-lg border border-primary/35 bg-primary/[0.04] p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2 text-xs">
                <span className="font-semibold text-foreground">
                  新版本 v{localSnap.latest.version_name}
                </span>
                <Badge variant="outline" className="font-mono text-[10px]">
                  Build {localSnap.latest.version_code}
                </Badge>
                <span className="font-mono text-[11px] text-muted-foreground">
                  {formatBytes(localSnap.latest.size_bytes)}
                </span>
                {localSnap.latest.force_update && (
                  <Badge variant="destructive" className="text-[10px]">
                    建议立即更新
                  </Badge>
                )}
              </div>
              <span className="inline-flex items-center gap-1 text-[11px] text-emerald-600 dark:text-emerald-400">
                <ShieldCheck className="h-3.5 w-3.5" />
                SHA-256 + Ed25519 验签
              </span>
            </div>

            {localSnap.latest.notes && (
              <div className="whitespace-pre-wrap rounded-md border border-border/60 bg-background/80 px-3 py-2 text-xs leading-relaxed text-muted-foreground">
                {localSnap.latest.notes}
              </div>
            )}

            <div className="flex flex-wrap items-center gap-2">
              {canUseLocalApi && localSnap.supports_auto_apply && (
                <Button
                  type="button"
                  size="sm"
                  className="h-8 gap-1.5 text-xs"
                  disabled={applying || isBusyState}
                  onClick={() => void handleLocalApply(false)}
                >
                  <Download className="h-3.5 w-3.5" />
                  {isBusyState
                    ? '正在更新…'
                    : `立即下载并更新 v${localSnap.latest.version_name}`}
                </Button>
              )}
              {localSnap.latest.download_url && (
                <a
                  href={resolveArtifactUrl(effectiveReleasesBase, localSnap.latest.download_url)}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border/70 bg-background px-3 text-xs font-medium text-foreground transition-colors hover:bg-accent"
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  手动下载安装包
                </a>
              )}
              {!canUseLocalApi && isLanRemote && (
                <span className="text-[11px] text-muted-foreground">
                  局域网远端模式为只读，请在宿主机本机桌面端执行自动安装重启
                </span>
              )}
            </div>
          </div>
        )}

        {/* Remote / Server Console (or older-client 404 fallback) Multi-Platform Release Artifacts */}
        {!localSnap && hubRelease && (
          <div className="space-y-2.5 rounded-lg border border-border/70 bg-background/60 p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
              <div className="flex items-center gap-2">
                <span className="font-semibold">
                  发布中心最新版本：v{hubRelease.version_name}
                </span>
                <Badge variant="outline" className="font-mono text-[10px]">
                  Build {hubRelease.version_code}
                </Badge>
              </div>
              <span className="text-[11px] text-muted-foreground">
                {hubRelease.artifacts?.length || 0} 个平台构建包
              </span>
            </div>

            {hubRelease.notes && (
              <div className="whitespace-pre-wrap rounded-md border border-border/50 bg-muted/30 px-3 py-2 text-xs leading-relaxed text-muted-foreground">
                {hubRelease.notes}
              </div>
            )}

            {hubRelease.artifacts && hubRelease.artifacts.length > 0 && (
              <div className="grid gap-2 sm:grid-cols-2">
                {hubRelease.artifacts.map((art) => (
                  <a
                    key={art.platform}
                    href={resolveArtifactUrl(effectiveReleasesBase, art.download_url)}
                    target="_blank"
                    rel="noreferrer"
                    className="flex items-center justify-between gap-2 rounded-md border border-border/70 bg-card px-3 py-2 text-xs transition-colors hover:border-primary/50 hover:bg-accent/40"
                  >
                    <div className="min-w-0">
                      <div className="truncate font-medium text-foreground">
                        {PLATFORM_LABELS[art.platform] || art.platform}
                      </div>
                      <div className="truncate font-mono text-[10.5px] text-muted-foreground">
                        {formatBytes(art.size_bytes)} · {art.filename}
                      </div>
                    </div>
                    <Download className="h-3.5 w-3.5 shrink-0 text-primary" />
                  </a>
                ))}
              </div>
            )}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
