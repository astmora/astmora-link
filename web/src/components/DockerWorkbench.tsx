import * as React from 'react';
import {
  Activity,
  Boxes,
  Copy,
  FileText,
  Info,
  Loader2,
  Play,
  RefreshCw,
  RotateCw,
  Search,
  Settings2,
  Square,
  Trash2,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type DockerContainerStats,
  type DockerContainerSummary,
  type DockerImageSummary,
  type DockerSystemInfo,
  type DriverTestResult,
  type OpsAssetRef,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';

interface DockerWorkbenchProps {
  asset: OpsAssetRef;
  allSshAssets: OpsAssetRef[];
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onBackToOverview?: () => void;
}

type DockerViewTab = 'containers' | 'images';

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export function DockerWorkbench({
  asset,
  allSshAssets,
  accessKey,
  onNotify,
  onBackToOverview,
}: DockerWorkbenchProps) {
  const [tab, setTab] = React.useState<DockerViewTab>('containers');
  const [configView, setConfigView] = React.useState<AssetOpsConfigView | null>(null);
  const [info, setInfo] = React.useState<DockerSystemInfo | null>(null);
  const [containers, setContainers] = React.useState<DockerContainerSummary[]>([]);
  const [images, setImages] = React.useState<DockerImageSummary[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [connError, setConnError] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [stateFilter, setStateFilter] = React.useState<'all' | 'running' | 'stopped'>('all');
  const [busyCid, setBusyCid] = React.useState<string | null>(null);

  // Logs drawer/dialog
  const [logsTarget, setLogsTarget] = React.useState<DockerContainerSummary | null>(null);
  const [logsTail, setLogsTail] = React.useState(200);
  const [logsText, setLogsText] = React.useState('');
  const [logsLoading, setLogsLoading] = React.useState(false);

  // Inspect / Stats dialog
  const [inspectTitle, setInspectTitle] = React.useState('');
  const [inspectJson, setInspectJson] = React.useState<string | null>(null);
  const [statsTarget, setStatsTarget] = React.useState<string | null>(null);
  const [statsData, setStatsData] = React.useState<DockerContainerStats | null>(null);

  // Settings Dialog
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [formEndpoint, setFormEndpoint] = React.useState('unix:///var/run/docker.sock');
  const [formSshAssetId, setFormSshAssetId] = React.useState('');
  const [testingConn, setTestingConn] = React.useState(false);
  const [testResult, setTestResult] = React.useState<DriverTestResult | null>(null);
  const [savingConfig, setSavingConfig] = React.useState(false);

  const loadAll = React.useCallback(async () => {
    setLoading(true);
    setConnError('');
    try {
      const [sysInfo, ctrList, imgList] = await Promise.all([
        opsApi.dockerInfo(accessKey, asset.id),
        opsApi.dockerContainers(accessKey, asset.id),
        opsApi.dockerImages(accessKey, asset.id),
      ]);
      setInfo(sysInfo);
      setContainers(ctrList);
      setImages(imgList);
    } catch (err) {
      setConnError(formatOpsError(err));
    } finally {
      setLoading(false);
    }
  }, [accessKey, asset.id]);

  const loadConfig = React.useCallback(async () => {
    try {
      const cfg = await opsApi.getConfig(accessKey, asset.id);
      setConfigView(cfg);
      setFormEndpoint(cfg.docker?.endpoint || 'unix:///var/run/docker.sock');
      setFormSshAssetId(cfg.docker?.sshAssetId || '');
      void loadAll();
    } catch (err) {
      onNotify(`读取 Docker 配置失败: ${formatOpsError(err)}`, 'error');
    }
  }, [accessKey, asset.id, loadAll, onNotify]);

  React.useEffect(() => {
    void loadConfig();
  }, [loadConfig]);

  const handleAction = async (ctr: DockerContainerSummary, action: string) => {
    if (action === 'remove' && !window.confirm(`确认强制删除容器 ${ctr.names[0] || ctr.shortId}？`)) {
      return;
    }
    setBusyCid(ctr.id);
    try {
      await opsApi.dockerContainerAction(accessKey, asset.id, ctr.id, action);
      onNotify(`容器 ${ctr.names[0] || ctr.shortId} 已执行 ${action}`);
      await loadAll();
    } catch (err) {
      onNotify(`操作失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setBusyCid(null);
    }
  };

  const openLogs = async (ctr: DockerContainerSummary, tail = logsTail) => {
    setLogsTarget(ctr);
    setLogsLoading(true);
    try {
      const res = await opsApi.dockerContainerLogs(accessKey, asset.id, ctr.id, tail);
      setLogsText(res.logs || '(无日志输出)');
    } catch (err) {
      setLogsText(`读取日志失败: ${formatOpsError(err)}`);
    } finally {
      setLogsLoading(false);
    }
  };

  const openInspect = async (ctr: DockerContainerSummary) => {
    setInspectTitle(ctr.names[0] || ctr.shortId);
    setInspectJson('加载中…');
    try {
      const res = await opsApi.dockerContainerInspect(accessKey, asset.id, ctr.id);
      setInspectJson(JSON.stringify(res, null, 2));
    } catch (err) {
      setInspectJson(`读取详情失败: ${formatOpsError(err)}`);
    }
  };

  const openStats = async (ctr: DockerContainerSummary) => {
    setStatsTarget(ctr.names[0] || ctr.shortId);
    setStatsData(null);
    try {
      const res = await opsApi.dockerContainerStats(accessKey, asset.id, ctr.id);
      setStatsData(res);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
      setStatsTarget(null);
    }
  };

  const handleDeleteImage = async (img: DockerImageSummary) => {
    const label = img.repoTags[0] || img.id.slice(0, 19);
    if (!window.confirm(`确认删除镜像 ${label}？`)) return;
    try {
      await opsApi.dockerRemoveImage(accessKey, asset.id, img.id);
      onNotify(`已删除镜像 ${label}`);
      await loadAll();
    } catch (err) {
      onNotify(`删除镜像失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const handleTest = async () => {
    setTestingConn(true);
    setTestResult(null);
    try {
      const res = await opsApi.testConnection(accessKey, asset.id, {
        kind: 'docker',
        docker: { endpoint: formEndpoint.trim(), sshAssetId: formSshAssetId.trim() },
      });
      setTestResult(res);
      onNotify(res.message);
    } catch (err) {
      const msg = formatOpsError(err);
      setTestResult({ ok: false, latencyMs: 0, message: msg, viaTunnel: false });
      onNotify(msg, 'error');
    } finally {
      setTestingConn(false);
    }
  };

  const handleSaveConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingConfig(true);
    try {
      const updated = await opsApi.saveConfig(accessKey, asset.id, {
        docker: { endpoint: formEndpoint.trim(), sshAssetId: formSshAssetId.trim() },
      });
      setConfigView(updated);
      setSettingsOpen(false);
      onNotify('Docker 连接配置已保存');
      await loadAll();
    } catch (err) {
      onNotify(`保存配置失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingConfig(false);
    }
  };

  const filteredContainers = React.useMemo(() => {
    const q = search.trim().toLowerCase();
    return containers.filter((c) => {
      if (stateFilter === 'running' && c.state !== 'running') return false;
      if (stateFilter === 'stopped' && c.state === 'running') return false;
      if (!q) return true;
      return (
        c.shortId.toLowerCase().includes(q) ||
        c.image.toLowerCase().includes(q) ||
        c.names.some((n) => n.toLowerCase().includes(q))
      );
    });
  }, [containers, search, stateFilter]);

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-background">
      {/* Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-2">
          {onBackToOverview && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
              onClick={onBackToOverview}
              title="查看资产概览（保持当前工作台在线）"
            >
              <Info className="h-3.5 w-3.5" />
              概览
            </Button>
          )}
          <Boxes className="h-3.5 w-3.5 text-blue-500" />
          <span className="font-semibold">{asset.name}</span>
          <Badge variant="outline" className="font-mono text-[10px]">
            {configView?.docker?.sshAssetId
              ? `SSH 代理 · ${allSshAssets.find((a) => a.id === configView.docker?.sshAssetId)?.name || configView.docker.sshAssetId}`
              : configView?.docker?.endpoint || 'unix:///var/run/docker.sock'}
          </Badge>
          {info && (
            <Badge variant="secondary" className="font-mono text-[10px]">
              Docker {info.version} · {info.containersRunning}/{info.containers} running · {info.images} images
            </Badge>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          <div className="flex items-center rounded-md bg-muted/60 p-0.5 text-[11px]">
            {(
              [
                { id: 'containers', label: `容器 (${containers.length})` },
                { id: 'images', label: `镜像 (${images.length})` },
              ] as const
            ).map((m) => (
              <button
                key={m.id}
                type="button"
                onClick={() => setTab(m.id)}
                className={cn(
                  'rounded px-2 py-0.5 transition-colors',
                  tab === m.id
                    ? 'bg-background font-medium text-foreground shadow-sm'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {m.label}
              </button>
            ))}
          </div>
          <Button type="button" size="icon" variant="ghost" className="h-7 w-7" aria-label="刷新容器与镜像列表" data-testid="docker-refresh" disabled={loading} onClick={() => void loadAll()}>
            <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            aria-label="打开 Docker 连接设置"
            data-testid="conn-settings"
            onClick={() => setSettingsOpen(true)}
          >
            <Settings2 className="h-3 w-3" />
            连接设置
          </Button>
        </div>
      </div>

      {connError && (
        <div
          data-testid="conn-error"
          role="alert"
          className="flex items-center justify-between gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive"
        >
          <span className="truncate">{connError}</span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 text-[11px]"
            aria-label="打开连接设置配置 Endpoint 或 SSH 代理"
            data-testid="conn-error-settings"
            onClick={() => setSettingsOpen(true)}
          >
            配置 Endpoint / SSH 代理
          </Button>
        </div>
      )}

      {/* Main Body */}
      <div className="flex-1 overflow-y-auto p-4">
        {info && (
          <div className="mb-4 grid gap-2 sm:grid-cols-4">
            <div className="rounded-md border bg-card px-3 py-2 text-xs">
              <div className="text-[11px] text-muted-foreground">运行中 / 总容器</div>
              <div className="mt-0.5 font-mono text-sm font-semibold text-emerald-600 dark:text-emerald-400">
                {info.containersRunning} / {info.containers}
              </div>
            </div>
            <div className="rounded-md border bg-card px-3 py-2 text-xs">
              <div className="text-[11px] text-muted-foreground">镜像总数</div>
              <div className="mt-0.5 font-mono text-sm font-semibold">{info.images}</div>
            </div>
            <div className="rounded-md border bg-card px-3 py-2 text-xs">
              <div className="text-[11px] text-muted-foreground">宿主机资源</div>
              <div className="mt-0.5 font-mono text-sm font-semibold">
                {info.ncpu} vCPU · {formatBytes(info.memTotal)}
              </div>
            </div>
            <div className="rounded-md border bg-card px-3 py-2 text-xs">
              <div className="text-[11px] text-muted-foreground">系统 / 架构</div>
              <div className="mt-0.5 truncate font-mono text-xs font-medium">
                {info.os || '-'} ({info.arch || '-'})
              </div>
            </div>
          </div>
        )}

        {tab === 'containers' ? (
          <div className="space-y-3">
            <div className="flex flex-wrap items-center gap-2">
              <div className="relative w-64">
                <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
                <Input
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  placeholder="按名称、镜像或 ID 过滤…"
                  className="h-7 pl-7 text-xs"
                />
              </div>
              <div className="flex items-center gap-1 text-[11px]">
                {(
                  [
                    { id: 'all', label: '全部' },
                    { id: 'running', label: '运行中' },
                    { id: 'stopped', label: '已停止' },
                  ] as const
                ).map((f) => (
                  <button
                    key={f.id}
                    type="button"
                    onClick={() => setStateFilter(f.id)}
                    className={cn(
                      'rounded-full px-2.5 py-0.5 transition-colors',
                      stateFilter === f.id
                        ? 'bg-primary text-primary-foreground'
                        : 'bg-muted text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {f.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="overflow-x-auto rounded-md border bg-card">
              <table className="w-full text-left text-xs">
                <thead className="border-b bg-muted/40 text-muted-foreground">
                  <tr>
                    <th className="px-3 py-2 font-medium">容器名称 / ID</th>
                    <th className="px-3 py-2 font-medium">镜像</th>
                    <th className="px-3 py-2 font-medium">状态</th>
                    <th className="px-3 py-2 font-medium">端口映射</th>
                    <th className="px-3 py-2 text-right font-medium">操作</th>
                  </tr>
                </thead>
                <tbody className="divide-y">
                  {filteredContainers.length === 0 ? (
                    <tr>
                      <td colSpan={5} className="py-10 text-center text-muted-foreground">
                        <span data-testid="docker-containers-empty">
                          {loading ? '正在加载容器列表…' : '暂无匹配容器'}
                        </span>
                      </td>
                    </tr>
                  ) : (
                    filteredContainers.map((c) => {
                      const running = c.state === 'running';
                      const busy = busyCid === c.id;
                      return (
                        <tr key={c.id} className="hover:bg-muted/20">
                          <td className="px-3 py-2">
                            <div className="font-medium">{c.names[0] || c.shortId}</div>
                            <div className="font-mono text-[10.5px] text-muted-foreground">{c.shortId}</div>
                          </td>
                          <td className="max-w-[220px] truncate px-3 py-2 font-mono text-[11px]">{c.image}</td>
                          <td className="px-3 py-2">
                            <Badge variant={running ? 'success' : 'secondary'} className="text-[10px]">
                              {c.state}
                            </Badge>
                            <div className="mt-0.5 text-[10.5px] text-muted-foreground">{c.status}</div>
                          </td>
                          <td className="px-3 py-2 font-mono text-[10.5px] text-muted-foreground">
                            {c.ports.length === 0
                              ? '-'
                              : c.ports
                                  .slice(0, 3)
                                  .map((p) =>
                                    p.publicPort ? `${p.publicPort}->${p.privatePort}/${p.protocol}` : `${p.privatePort}/${p.protocol}`,
                                  )
                                  .join(', ')}
                          </td>
                          <td className="px-3 py-2 text-right">
                            <div className="inline-flex items-center gap-1">
                              {running ? (
                                <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`停止容器 ${c.names[0] || c.shortId}`} data-testid={`docker-stop-${c.shortId}`} title="停止" disabled={busy} onClick={() => void handleAction(c, 'stop')}>
                                  <Square className="h-3 w-3 text-amber-500" />
                                </Button>
                              ) : (
                                <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`启动容器 ${c.names[0] || c.shortId}`} data-testid={`docker-start-${c.shortId}`} title="启动" disabled={busy} onClick={() => void handleAction(c, 'start')}>
                                  <Play className="h-3 w-3 text-emerald-500" />
                                </Button>
                              )}
                              <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`重启容器 ${c.names[0] || c.shortId}`} data-testid={`docker-restart-${c.shortId}`} title="重启" disabled={busy} onClick={() => void handleAction(c, 'restart')}>
                                <RotateCw className="h-3 w-3" />
                              </Button>
                              <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`查看容器 ${c.names[0] || c.shortId} 日志`} data-testid={`docker-logs-${c.shortId}`} title="查看日志" onClick={() => void openLogs(c)}>
                                <FileText className="h-3 w-3 text-sky-500" />
                              </Button>
                              {!configView?.docker?.sshAssetId && running && (
                                <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`查看容器 ${c.names[0] || c.shortId} 资源统计`} data-testid={`docker-stats-${c.shortId}`} title="资源统计" onClick={() => void openStats(c)}>
                                  <Activity className="h-3 w-3 text-emerald-500" />
                                </Button>
                              )}
                              <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`查看容器 ${c.names[0] || c.shortId} Inspect JSON`} data-testid={`docker-inspect-${c.shortId}`} title="Inspect JSON" onClick={() => void openInspect(c)}>
                                <Info className="h-3 w-3" />
                              </Button>
                              <Button type="button" size="icon" variant="ghost" className="h-6 w-6" aria-label={`删除容器 ${c.names[0] || c.shortId}`} data-testid={`docker-remove-${c.shortId}`} title="删除容器" disabled={busy} onClick={() => void handleAction(c, 'remove')}>
                                <Trash2 className="h-3 w-3 text-destructive" />
                              </Button>
                            </div>
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </div>
        ) : (
          <div className="overflow-x-auto rounded-md border bg-card">
            <table className="w-full text-left text-xs">
              <thead className="border-b bg-muted/40 text-muted-foreground">
                <tr>
                  <th className="px-3 py-2 font-medium">Tags</th>
                  <th className="px-3 py-2 font-medium">Image ID</th>
                  <th className="px-3 py-2 font-medium">体积</th>
                  <th className="px-3 py-2 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {images.length === 0 ? (
                  <tr>
                    <td colSpan={4} className="py-10 text-center font-sans text-muted-foreground">
                      <span data-testid="docker-images-empty">暂无镜像</span>
                    </td>
                  </tr>
                ) : (
                  images.map((img) => (
                    <tr key={img.id} className="hover:bg-muted/20">
                      <td className="px-3 py-2">{img.repoTags.join(', ') || '<none>'}</td>
                      <td className="px-3 py-2 text-muted-foreground">
                        {img.id.replace('sha256:', '').slice(0, 12)}
                      </td>
                      <td className="px-3 py-2 text-muted-foreground">
                        {img.size > 0 ? formatBytes(img.size) : '-'}
                      </td>
                      <td className="px-3 py-2 text-right">
                        <Button type="button" size="icon" variant="ghost" className="h-6 w-6" onClick={() => void handleDeleteImage(img)}>
                          <Trash2 className="h-3 w-3 text-destructive" />
                        </Button>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {/* Container Logs Dialog */}
      <Dialog
        open={Boolean(logsTarget)}
        onOpenChange={(open) => !open && setLogsTarget(null)}
        title={`容器日志 · ${logsTarget?.names[0] || logsTarget?.shortId || ''}`}
        className="max-w-3xl"
      >
        <div className="space-y-2">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2 text-xs">
              <span className="text-muted-foreground">Tail 行数:</span>
              <Select
                value={String(logsTail)}
                onChange={(e) => {
                  const n = Number(e.target.value);
                  setLogsTail(n);
                  if (logsTarget) void openLogs(logsTarget, n);
                }}
                className="h-7 w-24 font-mono text-xs"
              >
                <option value="100">100</option>
                <option value="200">200</option>
                <option value="500">500</option>
                <option value="1000">1000</option>
              </Select>
            </div>
            <div className="flex gap-1.5">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                onClick={() => {
                  void navigator.clipboard.writeText(logsText);
                  onNotify('已复制日志');
                }}
              >
                <Copy className="h-3 w-3" />
                复制
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                disabled={logsLoading}
                onClick={() => logsTarget && void openLogs(logsTarget, logsTail)}
              >
                <RefreshCw className={cn('h-3 w-3', logsLoading && 'animate-spin')} />
                刷新
              </Button>
            </div>
          </div>
          <pre className="max-h-[60vh] overflow-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-[11px] leading-relaxed text-foreground">
            {logsLoading ? '读取日志中…' : logsText}
          </pre>
        </div>
      </Dialog>

      {/* Inspect Dialog */}
      <Dialog
        open={inspectJson !== null}
        onOpenChange={(open) => !open && setInspectJson(null)}
        title={`Docker Inspect · ${inspectTitle}`}
        className="max-w-3xl"
      >
        <pre className="max-h-[65vh] overflow-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-[11px] text-foreground">
          {inspectJson}
        </pre>
      </Dialog>

      {/* Stats Dialog */}
      <Dialog
        open={Boolean(statsTarget)}
        onOpenChange={(open) => !open && setStatsTarget(null)}
        title={`容器实时资源 · ${statsTarget || ''}`}
        className="max-w-md"
      >
        {!statsData ? (
          <div className="flex items-center justify-center gap-2 py-8 text-xs text-muted-foreground">
            <Loader2 className="h-4 w-4 animate-spin" />
            正在采集容器资源快照…
          </div>
        ) : (
          <div className="grid grid-cols-2 gap-3 text-xs">
            <div className="rounded border p-2.5">
              <div className="text-muted-foreground">CPU 使用率</div>
              <div className="mt-1 font-mono text-base font-semibold">{statsData.cpuPercent.toFixed(2)}%</div>
            </div>
            <div className="rounded border p-2.5">
              <div className="text-muted-foreground">内存使用</div>
              <div className="mt-1 font-mono text-sm font-semibold">
                {formatBytes(statsData.memUsageBytes)} ({statsData.memPercent.toFixed(1)}%)
              </div>
            </div>
            <div className="rounded border p-2.5">
              <div className="text-muted-foreground">网络 RX / TX</div>
              <div className="mt-1 font-mono text-xs">
                {formatBytes(statsData.netRxBytes)} / {formatBytes(statsData.netTxBytes)}
              </div>
            </div>
            <div className="rounded border p-2.5">
              <div className="text-muted-foreground">进程数 (PIDs)</div>
              <div className="mt-1 font-mono text-base font-semibold">{statsData.pids}</div>
            </div>
          </div>
        )}
      </Dialog>

      {/* Connection Settings Dialog */}
      <Dialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        title={`Docker 连接配置 · ${asset.name}`}
        description="支持直连 Unix Socket / TCP（经 PeerLink 隧道），或选择已有 SSH 资产作为代理主机"
        className="max-w-md"
      >
        <form onSubmit={handleSaveConfig} className="space-y-3">
          <div className="space-y-1">
            <Label className="text-xs">Docker Endpoint（直连模式）</Label>
            <Input
              value={formEndpoint}
              onChange={(e) => setFormEndpoint(e.target.value)}
              placeholder="unix:///var/run/docker.sock 或 tcp://127.0.0.1:2375"
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="space-y-1">
            <Label className="text-xs">SSH 代理主机（可选，优先于直连 Endpoint）</Label>
            <Select value={formSshAssetId} onChange={(e) => setFormSshAssetId(e.target.value)} className="h-8 text-xs">
              <option value="">不使用 SSH 代理（直接连接 Endpoint）</option>
              {allSshAssets.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name} ({a.target_host || a.id})
                </option>
              ))}
            </Select>
          </div>
          {testResult && (
            <div
              className={cn(
                'rounded-md border px-3 py-2 text-xs',
                testResult.ok
                  ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                  : 'border-destructive/40 bg-destructive/10 text-destructive',
              )}
            >
              {testResult.message}
              {testResult.ok ? ` (${testResult.latencyMs}ms)` : ''}
            </div>
          )}
          <div className="flex items-center justify-between pt-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              disabled={testingConn}
              aria-label={`测试 ${asset.name} 连接`}
              data-testid="conn-test"
              onClick={() => void handleTest()}
            >
              {testingConn ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
              测试连接
            </Button>
            <div className="flex gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                data-testid="conn-cancel"
                onClick={() => setSettingsOpen(false)}
              >
                取消
              </Button>
              <Button
                type="submit"
                size="sm"
                className="h-8 text-xs"
                data-testid="conn-save"
                disabled={savingConfig}
              >
                保存并连接
              </Button>
            </div>
          </div>
        </form>
      </Dialog>
    </div>
  );
}
