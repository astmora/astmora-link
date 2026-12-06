import * as React from 'react';
import {
  Activity,
  Box,
  Cpu,
  HardDrive,
  Loader2,
  Play,
  RefreshCw,
  RotateCw,
  ScrollText,
  Search,
  ServerCog,
  Skull,
  Square,
  Terminal as TerminalIcon,
  Trash2,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type SshDockerContainer,
  type SshExecResult,
  type SshHostTelemetry,
  type SshLiveMetrics,
  type SshProcessDetail,
  type SshSystemdUnit,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Input } from './ui/input';

export interface MetricsPoint {
  cpuPct: number;
  memPct: number;
  netRxKBs: number;
  netTxKBs: number;
  diskReadKBs: number;
  diskWriteKBs: number;
  load1: number;
  memUsedBytes: number;
  memTotalBytes: number;
}

function formatBytes(bytes: number): string {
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

function formatRate(kbs: number): string {
  if (!Number.isFinite(kbs) || kbs < 0.05) return '0 KB/s';
  if (kbs >= 1024) return `${(kbs / 1024).toFixed(1)} MB/s`;
  return `${kbs >= 10 ? kbs.toFixed(0) : kbs.toFixed(1)} KB/s`;
}

function formatUptime(secs: number): string {
  if (secs <= 0) return '0m';
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d}d ${h}h ${m}m`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

export function MiniSparkline({
  values,
  maxOverride,
  color,
  width = 76,
  height = 20,
}: {
  values: number[];
  maxOverride?: number;
  color: string;
  width?: number;
  height?: number;
}) {
  const safeVals = values.length > 0 ? values : [0];
  const max = Math.max(maxOverride ?? 0, ...safeVals, 1);
  const step = safeVals.length > 1 ? width / (safeVals.length - 1) : width;
  const points = safeVals.map((v, i) => {
    const x = i * step;
    const y = height - Math.min(1, Math.max(0, v / max)) * (height - 2) - 1;
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const area = `0,${height} ${points.join(' ')} ${width},${height}`;
  return (
    <svg width={width} height={height} className="shrink-0 overflow-visible">
      <polygon points={area} fill={color} fillOpacity={0.16} />
      <polyline
        fill="none"
        stroke={color}
        strokeWidth={1.5}
        strokeLinejoin="round"
        strokeLinecap="round"
        points={points.join(' ')}
      />
    </svg>
  );
}

/**
 * Custom hook polling lightweight `/api/v1/ops/ssh/{id}/metrics` every 2.5s
 * and maintaining a 30-point sliding history of exact delta rates.
 */
export function useSshLiveMetrics(accessKey: string, assetId: string, enabled: boolean) {
  const [history, setHistory] = React.useState<MetricsPoint[]>([]);
  const [error, setError] = React.useState('');
  const prevRawRef = React.useRef<SshLiveMetrics | null>(null);

  React.useEffect(() => {
    prevRawRef.current = null;
    setHistory([]);
    setError('');
  }, [assetId]);

  React.useEffect(() => {
    if (!enabled || !accessKey.trim()) return;
    let cancelled = false;
    let inflight = false;

    const tick = async () => {
      if (inflight || cancelled) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      inflight = true;
      try {
        const cur = await opsApi.sshMetrics(accessKey, assetId);
        if (cancelled) return;
        const prev = prevRawRef.current;
        prevRawRef.current = cur;

        let cpuPct = 0;
        let netRxKBs = 0;
        let netTxKBs = 0;
        let diskReadKBs = 0;
        let diskWriteKBs = 0;

        if (prev && cur.timestampMs > prev.timestampMs) {
          const dtSecs = Math.max(0.2, (cur.timestampMs - prev.timestampMs) / 1000);
          const dTotal = Math.max(0, cur.cpuTotal - prev.cpuTotal);
          const dIdle = Math.max(0, cur.cpuIdle - prev.cpuIdle);
          if (dTotal > 0) {
            cpuPct = Math.min(100, Math.max(0, ((dTotal - dIdle) / dTotal) * 100));
          }
          netRxKBs = Math.max(0, cur.netRxBytes - prev.netRxBytes) / 1024 / dtSecs;
          netTxKBs = Math.max(0, cur.netTxBytes - prev.netTxBytes) / 1024 / dtSecs;
          diskReadKBs = Math.max(0, cur.diskReadBytes - prev.diskReadBytes) / 1024 / dtSecs;
          diskWriteKBs = Math.max(0, cur.diskWriteBytes - prev.diskWriteBytes) / 1024 / dtSecs;
        }

        const pt: MetricsPoint = {
          cpuPct: Math.round(cpuPct * 10) / 10,
          memPct: cur.memPercent,
          netRxKBs,
          netTxKBs,
          diskReadKBs,
          diskWriteKBs,
          load1: cur.load1,
          memUsedBytes: cur.memUsedBytes,
          memTotalBytes: cur.memTotalBytes,
        };
        setHistory((old) => [...old.slice(-29), pt]);
        setError('');
      } catch (err) {
        if (!cancelled) setError(formatOpsError(err));
      } finally {
        inflight = false;
      }
    };

    void tick();
    const id = window.setInterval(() => void tick(), 2500);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
  }, [accessKey, assetId, enabled]);

  const latest = history[history.length - 1] ?? null;
  return { history, latest, error };
}

export function LiveMetricsStrip({
  history,
  latest,
  onOpenMonitor,
}: {
  history: MetricsPoint[];
  latest: MetricsPoint | null;
  onOpenMonitor: () => void;
}) {
  if (!latest) {
    return (
      <div className="flex items-center justify-between border-t bg-card/80 px-2.5 py-1 text-[10.5px] text-muted-foreground">
        <span className="flex items-center gap-1.5">
          <Activity className="h-3 w-3 animate-pulse text-emerald-500" />
          实时指标采样中…
        </span>
        <button
          type="button"
          onClick={onOpenMonitor}
          className="hover:text-foreground"
        >
          打开资源与服务面板 →
        </button>
      </div>
    );
  }

  return (
    <div
      onClick={onOpenMonitor}
      title="点击打开完整监控、进程、Systemd 与 Docker 管理面板"
      className="flex cursor-pointer flex-wrap items-center gap-x-4 gap-y-1 border-t bg-card/90 px-2.5 py-1 text-[10.5px] transition-colors hover:bg-muted/40"
    >
      <div className="flex items-center gap-1.5">
        <span className="text-muted-foreground">CPU</span>
        <span className="w-10 font-mono font-medium text-sky-500">{latest.cpuPct.toFixed(1)}%</span>
        <MiniSparkline values={history.map((h) => h.cpuPct)} maxOverride={100} color="#0ea5e9" width={54} height={16} />
      </div>
      <div className="flex items-center gap-1.5">
        <span className="text-muted-foreground">内存</span>
        <span className="w-10 font-mono font-medium text-emerald-500">{latest.memPct.toFixed(1)}%</span>
        <MiniSparkline values={history.map((h) => h.memPct)} maxOverride={100} color="#10b981" width={54} height={16} />
      </div>
      <div className="flex items-center gap-1.5">
        <span className="text-muted-foreground">网络</span>
        <span className="font-mono text-amber-500">
          ↓{formatRate(latest.netRxKBs)} ↑{formatRate(latest.netTxKBs)}
        </span>
        <MiniSparkline
          values={history.map((h) => h.netRxKBs + h.netTxKBs)}
          color="#f59e0b"
          width={54}
          height={16}
        />
      </div>
      <div className="flex items-center gap-1.5">
        <span className="text-muted-foreground">磁盘IO</span>
        <span className="font-mono text-violet-400">
          {formatRate(latest.diskReadKBs + latest.diskWriteKBs)}
        </span>
      </div>
      <span className="ml-auto font-mono text-muted-foreground">Load {latest.load1.toFixed(2)}</span>
    </div>
  );
}

interface HostOpsPanelProps {
  accessKey: string;
  assetId: string;
  history: MetricsPoint[];
  latest: MetricsPoint | null;
  onRunInTerminal: (cmd: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

type OpsSubTab = 'overview' | 'processes' | 'services' | 'docker' | 'exec';

export function HostOpsPanel({
  accessKey,
  assetId,
  history,
  latest,
  onRunInTerminal,
  onNotify,
}: HostOpsPanelProps) {
  const [subTab, setSubTab] = React.useState<OpsSubTab>('overview');

  // Overview telemetry
  const [telemetry, setTelemetry] = React.useState<SshHostTelemetry | null>(null);
  const [telemetryLoading, setTelemetryLoading] = React.useState(false);
  const [telemetryError, setTelemetryError] = React.useState('');

  // Processes
  const [procs, setProcs] = React.useState<SshProcessDetail[]>([]);
  const [procsLoading, setProcsLoading] = React.useState(false);
  const [procFilter, setProcFilter] = React.useState('');
  const [procSort, setProcSort] = React.useState<'cpu' | 'mem' | 'rss'>('cpu');
  const [killingPid, setKillingPid] = React.useState<number | null>(null);

  // Systemd services
  const [svcAvailable, setSvcAvailable] = React.useState(true);
  const [svcMsg, setSvcMsg] = React.useState('');
  const [services, setServices] = React.useState<SshSystemdUnit[]>([]);
  const [svcLoading, setSvcLoading] = React.useState(false);
  const [svcFilter, setSvcFilter] = React.useState('');
  const [svcStateFilter, setSvcStateFilter] = React.useState<'all' | 'active' | 'failed'>('all');
  const [svcBusy, setSvcBusy] = React.useState<string | null>(null);

  // Docker containers
  const [dockerAvailable, setDockerAvailable] = React.useState(true);
  const [dockerMsg, setDockerMsg] = React.useState('');
  const [containers, setContainers] = React.useState<SshDockerContainer[]>([]);
  const [dockerLoading, setDockerLoading] = React.useState(false);
  const [dockerFilter, setDockerFilter] = React.useState('');
  const [dockerBusy, setDockerBusy] = React.useState<string | null>(null);

  // Inline SSH Exec
  const [execInput, setExecInput] = React.useState('uname -a && uptime');
  const [execRunning, setExecRunning] = React.useState(false);
  const [execResult, setExecResult] = React.useState<SshExecResult | null>(null);

  const loadTelemetry = React.useCallback(async () => {
    setTelemetryLoading(true);
    setTelemetryError('');
    try {
      const data = await opsApi.sshTelemetry(accessKey, assetId);
      setTelemetry(data);
    } catch (err) {
      setTelemetryError(formatOpsError(err));
    } finally {
      setTelemetryLoading(false);
    }
  }, [accessKey, assetId]);

  const loadProcesses = React.useCallback(async () => {
    setProcsLoading(true);
    try {
      const data = await opsApi.sshProcesses(accessKey, assetId);
      setProcs(data);
    } catch (err) {
      onNotify(`读取进程列表失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setProcsLoading(false);
    }
  }, [accessKey, assetId, onNotify]);

  const loadServices = React.useCallback(async () => {
    setSvcLoading(true);
    try {
      const res = await opsApi.sshServices(accessKey, assetId);
      setSvcAvailable(res.available);
      setSvcMsg(res.message || '');
      setServices(res.units);
    } catch (err) {
      onNotify(`读取 Systemd 服务失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSvcLoading(false);
    }
  }, [accessKey, assetId, onNotify]);

  const loadDocker = React.useCallback(async () => {
    setDockerLoading(true);
    try {
      const res = await opsApi.sshDockerContainers(accessKey, assetId);
      setDockerAvailable(res.available);
      setDockerMsg(res.message || '');
      setContainers(res.containers);
    } catch (err) {
      onNotify(`读取 Docker 容器失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setDockerLoading(false);
    }
  }, [accessKey, assetId, onNotify]);

  React.useEffect(() => {
    if (subTab === 'overview' && !telemetry && !telemetryLoading) {
      void loadTelemetry();
    } else if (subTab === 'processes' && procs.length === 0 && !procsLoading) {
      void loadProcesses();
    } else if (subTab === 'services' && services.length === 0 && !svcLoading && svcAvailable) {
      void loadServices();
    } else if (subTab === 'docker' && containers.length === 0 && !dockerLoading && dockerAvailable) {
      void loadDocker();
    }
  }, [subTab]);

  const handleKill = async (pid: number, signal: 'TERM' | 'KILL') => {
    if (signal === 'KILL' && !window.confirm(`确定向进程 PID=${pid} 发送强制 SIGKILL (-9)？`)) {
      return;
    }
    setKillingPid(pid);
    try {
      const r = await opsApi.sshKillProcess(accessKey, assetId, pid, signal);
      onNotify(r.message);
      await loadProcesses();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setKillingPid(null);
    }
  };

  const handleServiceAction = async (
    unit: string,
    action: 'start' | 'stop' | 'restart' | 'reload' | 'enable' | 'disable',
  ) => {
    setSvcBusy(`${unit}:${action}`);
    try {
      const r = await opsApi.sshServiceAction(accessKey, assetId, unit, action);
      onNotify(r.message);
      await loadServices();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setSvcBusy(null);
    }
  };

  const handleDockerAction = async (
    c: SshDockerContainer,
    action: 'start' | 'stop' | 'restart' | 'rm',
  ) => {
    if (action === 'rm' && !window.confirm(`确定强制删除容器 ${c.name} (${c.id})？`)) {
      return;
    }
    setDockerBusy(`${c.id}:${action}`);
    try {
      const r = await opsApi.sshDockerAction(accessKey, assetId, c.id, action);
      onNotify(r.message);
      await loadDocker();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setDockerBusy(null);
    }
  };

  const handleRunExec = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!execInput.trim()) return;
    setExecRunning(true);
    try {
      const res = await opsApi.sshExec(accessKey, assetId, execInput.trim(), 30);
      setExecResult(res);
    } catch (err) {
      onNotify(`命令执行失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setExecRunning(false);
    }
  };

  const filteredProcs = React.useMemo(() => {
    const q = procFilter.trim().toLowerCase();
    const list = q
      ? procs.filter(
          (p) =>
            String(p.pid).includes(q) ||
            p.user.toLowerCase().includes(q) ||
            p.command.toLowerCase().includes(q),
        )
      : [...procs];
    list.sort((a, b) =>
      procSort === 'mem'
        ? b.memPercent - a.memPercent
        : procSort === 'rss'
          ? b.rssKb - a.rssKb
          : b.cpuPercent - a.cpuPercent,
    );
    return list;
  }, [procs, procFilter, procSort]);

  const filteredServices = React.useMemo(() => {
    const q = svcFilter.trim().toLowerCase();
    return services.filter((s) => {
      if (svcStateFilter === 'active' && s.active !== 'active') return false;
      if (svcStateFilter === 'failed' && s.active !== 'failed') return false;
      if (!q) return true;
      return s.unit.toLowerCase().includes(q) || s.description.toLowerCase().includes(q);
    });
  }, [services, svcFilter, svcStateFilter]);

  const filteredContainers = React.useMemo(() => {
    const q = dockerFilter.trim().toLowerCase();
    if (!q) return containers;
    return containers.filter(
      (c) =>
        c.name.toLowerCase().includes(q) ||
        c.image.toLowerCase().includes(q) ||
        c.id.toLowerCase().includes(q),
    );
  }, [containers, dockerFilter]);

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* Sub-navigation tabs */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card/50 px-3 py-1.5 text-xs">
        <div className="flex items-center gap-1">
          {(
            [
              { id: 'overview', label: '实时监控', icon: Activity },
              { id: 'processes', label: '进程管理', icon: Cpu },
              { id: 'services', label: 'Systemd 服务', icon: ServerCog },
              { id: 'docker', label: 'Docker 容器', icon: Box },
              { id: 'exec', label: '单次 Exec', icon: TerminalIcon },
            ] as const
          ).map((t) => {
            const Icon = t.icon;
            return (
              <button
                key={t.id}
                type="button"
                onClick={() => setSubTab(t.id)}
                className={cn(
                  'flex items-center gap-1 rounded-md px-2.5 py-1 text-xs transition-colors',
                  subTab === t.id
                    ? 'bg-accent font-medium text-foreground shadow-sm'
                    : 'text-muted-foreground hover:bg-muted/60 hover:text-foreground',
                )}
              >
                <Icon className="h-3.5 w-3.5" />
                {t.label}
              </button>
            );
          })}
        </div>

        <Button
          type="button"
          size="sm"
          variant="outline"
          className="h-7 text-xs"
          onClick={() => {
            if (subTab === 'overview') void loadTelemetry();
            else if (subTab === 'processes') void loadProcesses();
            else if (subTab === 'services') void loadServices();
            else if (subTab === 'docker') void loadDocker();
          }}
        >
          <RefreshCw
            className={cn(
              'h-3 w-3',
              (telemetryLoading || procsLoading || svcLoading || dockerLoading) && 'animate-spin',
            )}
          />
          刷新
        </Button>
      </div>

      {/* Sub-tab body */}
      <div className="min-h-0 flex-1 overflow-y-auto p-3 text-xs">
        {/* 1. Overview & Live Sparklines */}
        {subTab === 'overview' && (
          <div className="space-y-3">
            {/* 4 Live Sparkline Cards */}
            <div className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-4">
              <div className="rounded-lg border bg-card p-3">
                <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                  <span>CPU 实时使用率</span>
                  <span className="font-mono font-semibold text-sky-500">
                    {latest ? `${latest.cpuPct.toFixed(1)}%` : '-'}
                  </span>
                </div>
                <div className="mt-2">
                  <MiniSparkline
                    values={history.map((h) => h.cpuPct)}
                    maxOverride={100}
                    color="#0ea5e9"
                    width={180}
                    height={38}
                  />
                </div>
              </div>
              <div className="rounded-lg border bg-card p-3">
                <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                  <span>内存使用率</span>
                  <span className="font-mono font-semibold text-emerald-500">
                    {latest ? `${latest.memPct.toFixed(1)}%` : '-'}
                  </span>
                </div>
                <div className="mt-2">
                  <MiniSparkline
                    values={history.map((h) => h.memPct)}
                    maxOverride={100}
                    color="#10b981"
                    width={180}
                    height={38}
                  />
                </div>
              </div>
              <div className="rounded-lg border bg-card p-3">
                <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                  <span>网络实时速率</span>
                  <span className="font-mono text-[10.5px] font-semibold text-amber-500">
                    {latest ? `↓${formatRate(latest.netRxKBs)} ↑${formatRate(latest.netTxKBs)}` : '-'}
                  </span>
                </div>
                <div className="mt-2">
                  <MiniSparkline
                    values={history.map((h) => h.netRxKBs + h.netTxKBs)}
                    color="#f59e0b"
                    width={180}
                    height={38}
                  />
                </div>
              </div>
              <div className="rounded-lg border bg-card p-3">
                <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                  <span>磁盘实时 IO</span>
                  <span className="font-mono text-[10.5px] font-semibold text-violet-400">
                    {latest
                      ? `R ${formatRate(latest.diskReadKBs)} / W ${formatRate(latest.diskWriteKBs)}`
                      : '-'}
                  </span>
                </div>
                <div className="mt-2">
                  <MiniSparkline
                    values={history.map((h) => h.diskReadKBs + h.diskWriteKBs)}
                    color="#a78bfa"
                    width={180}
                    height={38}
                  />
                </div>
              </div>
            </div>

            {telemetryError && (
              <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-destructive">
                {telemetryError}
              </div>
            )}

            {telemetry && (
              <>
                <div className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-4">
                  <div className="rounded-lg border bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">主机 / 系统</div>
                    <div className="mt-1 truncate font-semibold">{telemetry.hostname}</div>
                    <div className="truncate text-[11px] text-muted-foreground">
                      {telemetry.osName} ({telemetry.arch})
                    </div>
                  </div>
                  <div className="rounded-lg border bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">CPU / 负载</div>
                    <div className="mt-1 font-mono font-semibold">
                      {telemetry.cpuCores} 核 · {telemetry.load1.toFixed(2)} /{' '}
                      {telemetry.load5.toFixed(2)} / {telemetry.load15.toFixed(2)}
                    </div>
                    <div className="text-[11px] text-muted-foreground">
                      运行 {formatUptime(telemetry.uptimeSeconds)}
                    </div>
                  </div>
                  <div className="rounded-lg border bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">物理内存</div>
                    <div className="mt-1 font-mono font-semibold">
                      {formatBytes(telemetry.memUsedBytes)} / {formatBytes(telemetry.memTotalBytes)}
                    </div>
                    <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-muted">
                      <div
                        className="h-full bg-emerald-500"
                        style={{
                          width: `${telemetry.memTotalBytes > 0 ? Math.min(100, Math.round((telemetry.memUsedBytes / telemetry.memTotalBytes) * 100)) : 0}%`,
                        }}
                      />
                    </div>
                  </div>
                  <div className="rounded-lg border bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">内核 & 主机指纹</div>
                    <div className="mt-1 truncate font-mono text-[11px]">{telemetry.kernel}</div>
                    <div className="truncate font-mono text-[10px] text-muted-foreground">
                      {telemetry.fingerprint || '-'}
                    </div>
                  </div>
                </div>

                {telemetry.disks.length > 0 && (
                  <div className="rounded-lg border bg-card p-3">
                    <div className="mb-2 flex items-center gap-1.5 font-medium">
                      <HardDrive className="h-3.5 w-3.5 text-muted-foreground" />
                      磁盘挂载点
                    </div>
                    <div className="space-y-2">
                      {telemetry.disks.map((d) => (
                        <div key={d.mountPoint} className="space-y-1">
                          <div className="flex items-center justify-between font-mono text-[11px]">
                            <span>
                              {d.mountPoint}{' '}
                              <span className="text-muted-foreground">({d.filesystem})</span>
                            </span>
                            <span>
                              {formatBytes(d.usedBytes)} / {formatBytes(d.totalBytes)} ({d.usePercent}%)
                            </span>
                          </div>
                          <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                            <div
                              className={cn(
                                'h-full',
                                d.usePercent >= 85 ? 'bg-destructive' : 'bg-sky-500',
                              )}
                              style={{ width: `${Math.min(100, d.usePercent)}%` }}
                            />
                          </div>
                        </div>
                      ))}
                    </div>
                  </div>
                )}

                {telemetry.listenPorts.length > 0 && (
                  <div className="rounded-lg border bg-card p-3">
                    <div className="mb-2 font-medium">TCP 监听端口</div>
                    <div className="flex flex-wrap gap-1.5">
                      {telemetry.listenPorts.map((lp, idx) => (
                        <Badge
                          key={`${lp.localAddr}:${lp.port}:${idx}`}
                          variant="outline"
                          className="font-mono text-[10.5px]"
                        >
                          {lp.localAddr}:{lp.port}
                        </Badge>
                      ))}
                    </div>
                  </div>
                )}
              </>
            )}
          </div>
        )}

        {/* 2. Process Manager */}
        {subTab === 'processes' && (
          <div className="space-y-2.5">
            <div className="flex flex-wrap items-center gap-2">
              <div className="relative flex-1 min-w-[180px]">
                <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
                <Input
                  value={procFilter}
                  onChange={(e) => setProcFilter(e.target.value)}
                  placeholder="按 PID、用户或命令关键词筛选进程…"
                  className="h-7 pl-7 text-xs"
                />
              </div>
              <div className="flex items-center rounded-md bg-muted/60 p-0.5 text-[11px]">
                {(
                  [
                    { id: 'cpu', label: '按 CPU' },
                    { id: 'mem', label: '按内存' },
                    { id: 'rss', label: '按 RSS' },
                  ] as const
                ).map((s) => (
                  <button
                    key={s.id}
                    type="button"
                    onClick={() => setProcSort(s.id)}
                    className={cn(
                      'rounded px-2 py-0.5',
                      procSort === s.id
                        ? 'bg-background font-medium text-foreground shadow-sm'
                        : 'text-muted-foreground',
                    )}
                  >
                    {s.label}
                  </button>
                ))}
              </div>
              <span className="text-[11px] text-muted-foreground">共 {filteredProcs.length} 条</span>
            </div>

            {procsLoading && procs.length === 0 ? (
              <div className="flex items-center gap-2 py-8 justify-center text-muted-foreground">
                <Loader2 className="h-4 w-4 animate-spin" />
                正在加载进程列表…
              </div>
            ) : (
              <div className="overflow-x-auto rounded-lg border bg-card">
                <table className="w-full text-left text-[11px]">
                  <thead className="border-b bg-muted/40 text-muted-foreground">
                    <tr>
                      <th className="px-2.5 py-1.5 font-medium">PID</th>
                      <th className="px-2.5 py-1.5 font-medium">用户</th>
                      <th className="px-2.5 py-1.5 font-medium">CPU%</th>
                      <th className="px-2.5 py-1.5 font-medium">MEM%</th>
                      <th className="px-2.5 py-1.5 font-medium">RSS</th>
                      <th className="px-2.5 py-1.5 font-medium">状态</th>
                      <th className="px-2.5 py-1.5 font-medium">命令</th>
                      <th className="px-2.5 py-1.5 text-right font-medium">操作</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y font-mono">
                    {filteredProcs.map((p) => (
                      <tr key={p.pid} className="hover:bg-muted/30">
                        <td className="px-2.5 py-1.5 font-medium">{p.pid}</td>
                        <td className="px-2.5 py-1.5 text-muted-foreground">{p.user}</td>
                        <td className={cn('px-2.5 py-1.5', p.cpuPercent >= 50 && 'font-semibold text-amber-500')}>
                          {p.cpuPercent.toFixed(1)}%
                        </td>
                        <td className="px-2.5 py-1.5">{p.memPercent.toFixed(1)}%</td>
                        <td className="px-2.5 py-1.5 text-muted-foreground">
                          {formatBytes(p.rssKb * 1024)}
                        </td>
                        <td className="px-2.5 py-1.5 text-muted-foreground">{p.stat}</td>
                        <td className="max-w-[320px] truncate px-2.5 py-1.5" title={p.command}>
                          {p.command}
                        </td>
                        <td className="px-2.5 py-1.5 text-right">
                          <div className="inline-flex items-center gap-1">
                            <Button
                              type="button"
                              size="sm"
                              variant="ghost"
                              className="h-6 px-1.5 text-[10.5px]"
                              disabled={killingPid === p.pid || p.pid <= 1}
                              onClick={() => void handleKill(p.pid, 'TERM')}
                              title="温和终止 (SIGTERM)"
                            >
                              TERM
                            </Button>
                            <Button
                              type="button"
                              size="sm"
                              variant="ghost"
                              className="h-6 px-1.5 text-[10.5px] text-destructive hover:text-destructive"
                              disabled={killingPid === p.pid || p.pid <= 1}
                              onClick={() => void handleKill(p.pid, 'KILL')}
                              title="强制杀死 (SIGKILL -9)"
                            >
                              <Skull className="h-3 w-3" />
                              -9
                            </Button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        )}

        {/* 3. Systemd Service Manager */}
        {subTab === 'services' && (
          <div className="space-y-2.5">
            {!svcAvailable ? (
              <div className="rounded-lg border border-dashed bg-card p-6 text-center text-muted-foreground">
                {svcMsg || '目标主机不支持 systemd 服务管理'}
              </div>
            ) : (
              <>
                <div className="flex flex-wrap items-center gap-2">
                  <div className="relative flex-1 min-w-[180px]">
                    <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
                    <Input
                      value={svcFilter}
                      onChange={(e) => setSvcFilter(e.target.value)}
                      placeholder="搜索服务名或描述（如 nginx / docker / sshd）…"
                      className="h-7 pl-7 text-xs"
                    />
                  </div>
                  <div className="flex items-center rounded-md bg-muted/60 p-0.5 text-[11px]">
                    {(
                      [
                        { id: 'all', label: `全部 (${services.length})` },
                        {
                          id: 'active',
                          label: `运行中 (${services.filter((s) => s.active === 'active').length})`,
                        },
                        {
                          id: 'failed',
                          label: `异常 (${services.filter((s) => s.active === 'failed').length})`,
                        },
                      ] as const
                    ).map((f) => (
                      <button
                        key={f.id}
                        type="button"
                        onClick={() => setSvcStateFilter(f.id)}
                        className={cn(
                          'rounded px-2 py-0.5',
                          svcStateFilter === f.id
                            ? 'bg-background font-medium text-foreground shadow-sm'
                            : 'text-muted-foreground',
                        )}
                      >
                        {f.label}
                      </button>
                    ))}
                  </div>
                </div>

                {svcLoading && services.length === 0 ? (
                  <div className="flex items-center justify-center gap-2 py-8 text-muted-foreground">
                    <Loader2 className="h-4 w-4 animate-spin" />
                    正在查询 systemd 服务单元…
                  </div>
                ) : (
                  <div className="overflow-x-auto rounded-lg border bg-card">
                    <table className="w-full text-left text-[11px]">
                      <thead className="border-b bg-muted/40 text-muted-foreground">
                        <tr>
                          <th className="px-2.5 py-1.5 font-medium">服务单元</th>
                          <th className="px-2.5 py-1.5 font-medium">状态</th>
                          <th className="px-2.5 py-1.5 font-medium">描述</th>
                          <th className="px-2.5 py-1.5 text-right font-medium">操作</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y">
                        {filteredServices.map((s) => (
                          <tr key={s.unit} className="hover:bg-muted/30">
                            <td className="px-2.5 py-1.5 font-mono font-medium">{s.unit}</td>
                            <td className="px-2.5 py-1.5">
                              <Badge
                                variant={
                                  s.active === 'active'
                                    ? 'success'
                                    : s.active === 'failed'
                                      ? 'destructive'
                                      : 'secondary'
                                }
                                className="font-mono text-[10px]"
                              >
                                {s.active}/{s.sub}
                              </Badge>
                            </td>
                            <td className="max-w-[280px] truncate px-2.5 py-1.5 text-muted-foreground">
                              {s.description}
                            </td>
                            <td className="px-2.5 py-1.5 text-right">
                              <div className="inline-flex items-center gap-1">
                                <Button
                                  type="button"
                                  size="sm"
                                  variant="ghost"
                                  className="h-6 px-1.5 text-[10.5px]"
                                  disabled={Boolean(svcBusy)}
                                  onClick={() => void handleServiceAction(s.unit, 'start')}
                                  title="启动"
                                >
                                  <Play className="h-3 w-3 text-emerald-500" />
                                </Button>
                                <Button
                                  type="button"
                                  size="sm"
                                  variant="ghost"
                                  className="h-6 px-1.5 text-[10.5px]"
                                  disabled={Boolean(svcBusy)}
                                  onClick={() => void handleServiceAction(s.unit, 'restart')}
                                  title="重启"
                                >
                                  <RotateCw className="h-3 w-3 text-sky-500" />
                                </Button>
                                <Button
                                  type="button"
                                  size="sm"
                                  variant="ghost"
                                  className="h-6 px-1.5 text-[10.5px]"
                                  disabled={Boolean(svcBusy)}
                                  onClick={() => void handleServiceAction(s.unit, 'stop')}
                                  title="停止"
                                >
                                  <Square className="h-3 w-3 text-amber-500" />
                                </Button>
                                <Button
                                  type="button"
                                  size="sm"
                                  variant="outline"
                                  className="h-6 px-1.5 text-[10.5px]"
                                  onClick={() =>
                                    onRunInTerminal(
                                      `journalctl -u '${s.unit.replace(/'/g, "'\\''")}' -n 100 -f`,
                                    )
                                  }
                                  title="在终端查看实时日志"
                                >
                                  <ScrollText className="h-3 w-3" />
                                  日志
                                </Button>
                              </div>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </>
            )}
          </div>
        )}

        {/* 4. Docker Container Manager */}
        {subTab === 'docker' && (
          <div className="space-y-2.5">
            {!dockerAvailable ? (
              <div className="rounded-lg border border-dashed bg-card p-6 text-center text-muted-foreground">
                {dockerMsg || '目标主机未安装 Docker 或守护进程未运行'}
              </div>
            ) : (
              <>
                <div className="flex items-center gap-2">
                  <div className="relative flex-1">
                    <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
                    <Input
                      value={dockerFilter}
                      onChange={(e) => setDockerFilter(e.target.value)}
                      placeholder="按容器名、镜像或 ID 过滤…"
                      className="h-7 pl-7 text-xs"
                    />
                  </div>
                  <span className="text-[11px] text-muted-foreground">
                    共 {filteredContainers.length} 个容器
                  </span>
                </div>

                {dockerLoading && containers.length === 0 ? (
                  <div className="flex items-center justify-center gap-2 py-8 text-muted-foreground">
                    <Loader2 className="h-4 w-4 animate-spin" />
                    正在读取 Docker 容器…
                  </div>
                ) : filteredContainers.length === 0 ? (
                  <div className="rounded-lg border border-dashed bg-card p-6 text-center text-muted-foreground">
                    暂无 Docker 容器
                  </div>
                ) : (
                  <div className="space-y-2">
                    {filteredContainers.map((c) => (
                      <div
                        key={c.id}
                        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border bg-card p-2.5"
                      >
                        <div className="min-w-0 flex-1 space-y-0.5">
                          <div className="flex items-center gap-2">
                            <span className="truncate font-mono font-semibold">{c.name}</span>
                            <Badge
                              variant={c.state === 'running' ? 'success' : 'secondary'}
                              className="text-[10px]"
                            >
                              {c.state}
                            </Badge>
                            <span className="font-mono text-[10.5px] text-muted-foreground">
                              {c.id}
                            </span>
                          </div>
                          <div className="truncate font-mono text-[10.5px] text-muted-foreground">
                            {c.image} · {c.status}
                            {c.ports ? ` · ${c.ports}` : ''}
                          </div>
                        </div>

                        <div className="flex flex-wrap items-center gap-1">
                          {c.state !== 'running' ? (
                            <Button
                              type="button"
                              size="sm"
                              variant="outline"
                              className="h-6 px-2 text-[10.5px]"
                              disabled={Boolean(dockerBusy)}
                              onClick={() => void handleDockerAction(c, 'start')}
                            >
                              <Play className="h-3 w-3 text-emerald-500" />
                              启动
                            </Button>
                          ) : (
                            <>
                              <Button
                                type="button"
                                size="sm"
                                variant="outline"
                                className="h-6 px-2 text-[10.5px]"
                                onClick={() =>
                                  onRunInTerminal(
                                    `docker exec -it '${c.name.replace(/'/g, "'\\''")}' sh -c 'command -v bash >/dev/null && exec bash || exec sh'`,
                                  )
                                }
                              >
                                <TerminalIcon className="h-3 w-3 text-emerald-500" />
                                Shell
                              </Button>
                              <Button
                                type="button"
                                size="sm"
                                variant="outline"
                                className="h-6 px-2 text-[10.5px]"
                                disabled={Boolean(dockerBusy)}
                                onClick={() => void handleDockerAction(c, 'restart')}
                              >
                                <RotateCw className="h-3 w-3" />
                                重启
                              </Button>
                              <Button
                                type="button"
                                size="sm"
                                variant="outline"
                                className="h-6 px-2 text-[10.5px]"
                                disabled={Boolean(dockerBusy)}
                                onClick={() => void handleDockerAction(c, 'stop')}
                              >
                                <Square className="h-3 w-3 text-amber-500" />
                                停止
                              </Button>
                            </>
                          )}
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            className="h-6 px-2 text-[10.5px]"
                            onClick={() =>
                              onRunInTerminal(
                                `docker logs -n 100 -f '${c.name.replace(/'/g, "'\\''")}'`,
                              )
                            }
                          >
                            <ScrollText className="h-3 w-3" />
                            日志
                          </Button>
                          <Button
                            type="button"
                            size="icon"
                            variant="ghost"
                            className="h-6 w-6 text-destructive hover:text-destructive"
                            disabled={Boolean(dockerBusy)}
                            onClick={() => void handleDockerAction(c, 'rm')}
                            title="强制删除容器"
                          >
                            <Trash2 className="h-3 w-3" />
                          </Button>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </>
            )}
          </div>
        )}

        {/* 5. One-shot SSH Exec */}
        {subTab === 'exec' && (
          <div className="space-y-3 rounded-lg border bg-card p-3">
            <div className="font-medium">单次命令执行（复用会话，不打断交互式终端）</div>
            <form onSubmit={handleRunExec} className="flex gap-2">
              <Input
                value={execInput}
                onChange={(e) => setExecInput(e.target.value)}
                placeholder="输入 Shell 命令，如 ss -tlnp | head -n 30"
                className="h-8 flex-1 font-mono text-xs"
              />
              <Button type="submit" size="sm" className="h-8 text-xs" disabled={execRunning}>
                {execRunning ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Play className="h-3.5 w-3.5" />
                )}
                执行
              </Button>
            </form>
            {execResult && (
              <div className="space-y-1.5">
                <div className="flex items-center gap-2 text-[11px] text-muted-foreground">
                  <Badge
                    variant={execResult.exitCode === 0 ? 'success' : 'destructive'}
                    className="font-mono text-[10px]"
                  >
                    exit {execResult.exitCode}
                  </Badge>
                  <span>耗时 {execResult.elapsedMs}ms</span>
                </div>
                <pre className="max-h-72 overflow-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-2.5 font-mono text-[11px] text-foreground">
                  {execResult.stdout || execResult.stderr || '(无输出)'}
                </pre>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
