import * as React from 'react';
import { Activity, RefreshCw, Search, Server, Users } from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type RedisClientEntry,
  type RedisServerInfo,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Input, Select } from '../ui/input';
import { formatBytes, formatUptime } from './types';

interface RedisServerStatusPaneProps {
  accessKey: string;
  assetId: string;
  db: number;
  active?: boolean;
  serverInfo: RedisServerInfo | null;
  onServerInfoUpdate: (info: RedisServerInfo) => void;
  onJumpToDb: (dbIndex: number) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

interface MetricSample {
  label: string;
  qps: number;
  memBytes: number;
  clients: number;
  inKbps: number;
  outKbps: number;
}

interface SparklineSeries {
  name: string;
  color: string;
  values: number[];
}

function SparklineCard({
  title,
  currentLabel,
  subLabel,
  series,
  labels,
  formatValue = (v: number) => String(Math.round(v * 100) / 100),
}: {
  title: string;
  currentLabel: string;
  subLabel?: string;
  series: SparklineSeries[];
  labels: string[];
  formatValue?: (v: number) => string;
}) {
  const rawId = React.useId();
  const gradId = `spark-grad-${rawId.replace(/[^a-zA-Z0-9_-]/g, '')}`;
  const [hoverIdx, setHoverIdx] = React.useState<number | null>(null);

  const width = 300;
  const height = 78;
  const padX = 4;
  const padY = 6;
  const allVals = series.flatMap((s) => s.values);
  const maxVal = Math.max(1, ...allVals);
  const minVal = Math.min(0, ...allVals);
  const span = Math.max(1e-6, maxVal - minVal);
  const count = Math.max(1, ...series.map((s) => s.values.length));

  const coordsFor = (vals: number[]) => {
    if (vals.length === 0) return [];
    if (vals.length === 1) {
      const y = height - padY - ((vals[0] - minVal) / span) * (height - padY * 2);
      return [
        { x: padX, y },
        { x: width - padX, y },
      ];
    }
    return vals.map((v, idx) => {
      const x = padX + (idx / (vals.length - 1)) * (width - padX * 2);
      const y = height - padY - ((v - minVal) / span) * (height - padY * 2);
      return { x, y };
    });
  };

  const toPolyline = (pts: { x: number; y: number }[]) =>
    pts.map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');

  const primaryPts = coordsFor(series[0]?.values ?? []);
  const areaPath =
    primaryPts.length >= 2
      ? `M ${primaryPts[0].x.toFixed(1)},${(height - padY).toFixed(1)} ` +
        primaryPts.map((p) => `L ${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ') +
        ` L ${primaryPts[primaryPts.length - 1].x.toFixed(1)},${(height - padY).toFixed(1)} Z`
      : '';

  const handleMouseMove = (e: React.MouseEvent<SVGSVGElement>) => {
    if (count <= 0) return;
    const rect = e.currentTarget.getBoundingClientRect();
    if (rect.width <= 0) return;
    const normX = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const idx = count === 1 ? 0 : Math.round(normX * (count - 1));
    setHoverIdx(idx);
  };

  const safeHoverIdx =
    hoverIdx !== null && hoverIdx >= 0 && hoverIdx < count ? hoverIdx : null;
  const hoverX =
    safeHoverIdx !== null
      ? count === 1
        ? width / 2
        : padX + (safeHoverIdx / (count - 1)) * (width - padX * 2)
      : null;

  return (
    <div className="relative flex flex-col gap-1.5 rounded-lg border bg-card p-3">
      <div className="flex items-baseline justify-between gap-2">
        <span className="text-[11px] font-medium text-muted-foreground">{title}</span>
        <span className="font-mono text-sm font-semibold text-foreground">{currentLabel}</span>
      </div>
      <div className="relative">
        <svg
          viewBox={`0 0 ${width} ${height}`}
          className="h-16 w-full cursor-crosshair overflow-visible rounded bg-muted/20"
          preserveAspectRatio="none"
          onMouseMove={handleMouseMove}
          onMouseLeave={() => setHoverIdx(null)}
        >
          <defs>
            <linearGradient id={gradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor={series[0]?.color || '#3b82f6'} stopOpacity={0.28} />
              <stop offset="100%" stopColor={series[0]?.color || '#3b82f6'} stopOpacity={0.02} />
            </linearGradient>
          </defs>
          <line
            x1={0}
            y1={height / 2}
            x2={width}
            y2={height / 2}
            stroke="currentColor"
            strokeOpacity={0.08}
            strokeDasharray="3 3"
          />
          {areaPath && <path d={areaPath} fill={`url(#${gradId})`} />}
          {series.map((s) => {
            const pts = coordsFor(s.values);
            if (pts.length === 0) return null;
            return (
              <polyline
                key={s.name}
                fill="none"
                stroke={s.color}
                strokeWidth={2}
                strokeLinejoin="round"
                strokeLinecap="round"
                points={toPolyline(pts)}
              />
            );
          })}
          {hoverX !== null && (
            <line
              x1={hoverX}
              y1={padY}
              x2={hoverX}
              y2={height - padY}
              stroke="currentColor"
              strokeOpacity={0.3}
              strokeWidth={1}
              strokeDasharray="2 2"
            />
          )}
          {safeHoverIdx !== null &&
            series.map((s) => {
              const v = s.values[safeHoverIdx];
              if (v === undefined) return null;
              const y = height - padY - ((v - minVal) / span) * (height - padY * 2);
              const x =
                s.values.length === 1
                  ? width / 2
                  : padX + (safeHoverIdx / (s.values.length - 1)) * (width - padX * 2);
              return (
                <circle
                  key={s.name}
                  cx={x}
                  cy={y}
                  r={3.2}
                  fill={s.color}
                  className="stroke-card"
                  strokeWidth={1.2}
                />
              );
            })}
        </svg>
        <div className="pointer-events-none absolute right-1.5 top-0.5 font-mono text-[9px] text-muted-foreground/75">
          {formatValue(maxVal)}
        </div>
        <div className="pointer-events-none absolute bottom-0.5 right-1.5 font-mono text-[9px] text-muted-foreground/75">
          {formatValue(minVal)}
        </div>

        {safeHoverIdx !== null && (
          <div className="pointer-events-none absolute left-2 top-1 z-20 rounded border bg-popover/95 px-2 py-1 font-mono text-[10px] text-popover-foreground shadow">
            <div className="text-muted-foreground">{labels[safeHoverIdx] || ''}</div>
            {series.map((s) => (
              <div key={s.name} className="flex items-center gap-1.5">
                <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: s.color }} />
                <span>
                  {s.name}: {formatValue(s.values[safeHoverIdx] ?? 0)}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>
      <div className="flex items-center justify-between text-[10px] text-muted-foreground">
        <div className="flex items-center gap-2">
          {series.map((s) => (
            <span key={s.name} className="inline-flex items-center gap-1">
              <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: s.color }} />
              {s.name}
            </span>
          ))}
        </div>
        <span>{subLabel || labels[labels.length - 1] || ''}</span>
      </div>
    </div>
  );
}

export function RedisServerStatusPane({
  accessKey,
  assetId,
  db,
  active = true,
  serverInfo,
  onServerInfoUpdate,
  onJumpToDb,
  onNotify,
}: RedisServerStatusPaneProps) {
  const [samples, setSamples] = React.useState<MetricSample[]>([]);
  const [autoSec, setAutoSec] = React.useState(5);
  const [loading, setLoading] = React.useState(false);
  const [subView, setSubView] = React.useState<'keyspace' | 'info' | 'clients'>('keyspace');
  const [activeSection, setActiveSection] = React.useState<string>('ALL');
  const [infoFilter, setInfoFilter] = React.useState('');
  const [clients, setClients] = React.useState<RedisClientEntry[]>([]);
  const [clientsLoading, setClientsLoading] = React.useState(false);
  const [clientFilter, setClientFilter] = React.useState('');

  const pushSample = React.useCallback((info: RedisServerInfo) => {
    const label = new Date().toLocaleTimeString('zh-CN', { hour12: false });
    const next: MetricSample = {
      label,
      qps: info.instantaneousOpsPerSec ?? 0,
      memBytes: info.usedMemory ?? 0,
      clients: info.connectedClients ?? 0,
      inKbps: info.instantaneousInputKbps ?? 0,
      outKbps: info.instantaneousOutputKbps ?? 0,
    };
    setSamples((prev) => [...prev.slice(-29), next]);
  }, []);

  const refresh = React.useCallback(async () => {
    setLoading(true);
    try {
      const info = await opsApi.redisInfo(accessKey, assetId, db);
      onServerInfoUpdate(info);
      pushSample(info);
    } catch (err) {
      onNotify(`刷新状态失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setLoading(false);
    }
  }, [accessKey, assetId, db, onNotify, onServerInfoUpdate, pushSample]);

  const loadClients = React.useCallback(async () => {
    setClientsLoading(true);
    try {
      const list = await opsApi.redisClients(accessKey, assetId, db);
      setClients(list);
    } catch (err) {
      onNotify(`读取 CLIENT LIST 失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setClientsLoading(false);
    }
  }, [accessKey, assetId, db, onNotify]);

  // Seed initial sample from prop
  React.useEffect(() => {
    if (serverInfo && samples.length === 0) {
      pushSample(serverInfo);
    }
  }, [serverInfo, samples.length, pushSample]);

  React.useEffect(() => {
    if (!active || autoSec <= 0) return;
    const timer = window.setInterval(() => {
      void refresh();
    }, autoSec * 1000);
    return () => window.clearInterval(timer);
  }, [active, autoSec, refresh]);

  React.useEffect(() => {
    if (subView === 'clients' && clients.length === 0) {
      void loadClients();
    }
  }, [subView, clients.length, loadClients]);

  const labels = samples.map((s) => s.label);
  const hits = serverInfo?.keyspaceHits ?? 0;
  const misses = serverInfo?.keyspaceMisses ?? 0;
  const hitRate = hits + misses > 0 ? ((hits / (hits + misses)) * 100).toFixed(1) : '-';
  const totalKeys = serverInfo
    ? Object.values(serverInfo.keyspace || {}).reduce((acc, n) => acc + n, 0)
    : 0;

  const sectionNames = React.useMemo(
    () => Object.keys(serverInfo?.sections || {}),
    [serverInfo?.sections],
  );

  const infoRows = React.useMemo(() => {
    if (!serverInfo?.sections) return [];
    const needle = infoFilter.trim().toLowerCase();
    const rows: { section: string; key: string; value: string }[] = [];
    for (const [sec, kv] of Object.entries(serverInfo.sections)) {
      if (activeSection !== 'ALL' && sec !== activeSection) continue;
      for (const [k, v] of Object.entries(kv)) {
        if (
          needle &&
          !k.toLowerCase().includes(needle) &&
          !v.toLowerCase().includes(needle) &&
          !sec.toLowerCase().includes(needle)
        ) {
          continue;
        }
        rows.push({ section: sec, key: k, value: v });
      }
    }
    return rows;
  }, [serverInfo?.sections, activeSection, infoFilter]);

  const filteredClients = React.useMemo(() => {
    const needle = clientFilter.trim().toLowerCase();
    if (!needle) return clients;
    return clients.filter(
      (c) =>
        c.addr.toLowerCase().includes(needle) ||
        c.name.toLowerCase().includes(needle) ||
        c.cmd.toLowerCase().includes(needle) ||
        c.id.includes(needle),
    );
  }, [clients, clientFilter]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
      {/* Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-xs">
          <Server className="h-4 w-4 text-rose-500" />
          <span className="font-semibold">Redis 实例运行态势</span>
          {serverInfo && (
            <>
              <Badge variant="outline" className="font-mono text-[10px]">
                v{serverInfo.version} · {serverInfo.redisMode || serverInfo.role}
              </Badge>
              <Badge variant="secondary" className="font-mono text-[10px]">
                运行 {formatUptime(serverInfo.uptimeInSeconds)}
              </Badge>
            </>
          )}
        </div>
        <div className="flex items-center gap-1.5">
          <Select
            value={String(autoSec)}
            onChange={(e) => setAutoSec(Number(e.target.value))}
            className="h-7 w-28 text-xs"
          >
            <option value="0">采集: 手动</option>
            <option value="3">每 3s 采集</option>
            <option value="5">每 5s 采集</option>
            <option value="10">每 10s 采集</option>
          </Select>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            disabled={loading}
            onClick={() => void refresh()}
          >
            <RefreshCw className={cn('h-3 w-3', loading && 'animate-spin')} />
            刷新指标
          </Button>
        </div>
      </div>

      {/* KPI Cards */}
      <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-6">
        <div className="rounded-lg border bg-card p-2.5">
          <div className="text-[11px] text-muted-foreground">瞬时 QPS</div>
          <div className="mt-1 font-mono text-base font-semibold">
            {serverInfo?.instantaneousOpsPerSec ?? 0}
          </div>
        </div>
        <div className="rounded-lg border bg-card p-2.5">
          <div className="text-[11px] text-muted-foreground">已用内存 / 峰值</div>
          <div className="mt-1 font-mono text-base font-semibold">
            {serverInfo?.usedMemoryHuman || '-'}
            <span className="ml-1 text-[10.5px] font-normal text-muted-foreground">
              / {serverInfo?.usedMemoryPeakHuman || '-'}
            </span>
          </div>
        </div>
        <div className="rounded-lg border bg-card p-2.5">
          <div className="text-[11px] text-muted-foreground">活跃 / 阻塞连接</div>
          <div className="mt-1 font-mono text-base font-semibold">
            {serverInfo?.connectedClients ?? 0}
            <span className="ml-1 text-[10.5px] font-normal text-muted-foreground">
              / {serverInfo?.blockedClients ?? 0}
            </span>
          </div>
        </div>
        <div className="rounded-lg border bg-card p-2.5">
          <div className="text-[11px] text-muted-foreground">全库键总数</div>
          <div className="mt-1 font-mono text-base font-semibold">{totalKeys}</div>
        </div>
        <div className="rounded-lg border bg-card p-2.5">
          <div className="text-[11px] text-muted-foreground">缓存命中率</div>
          <div className="mt-1 font-mono text-base font-semibold">
            {hitRate === '-' ? '-' : `${hitRate}%`}
          </div>
        </div>
        <div className="rounded-lg border bg-card p-2.5">
          <div className="text-[11px] text-muted-foreground">累计处理命令</div>
          <div className="mt-1 font-mono text-base font-semibold">
            {(serverInfo?.totalCommandsProcessed ?? 0).toLocaleString()}
          </div>
        </div>
      </div>

      {/* 4 Live SVG Sparklines */}
      <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
        <SparklineCard
          title="命令吞吐 (ops/s)"
          currentLabel={`${serverInfo?.instantaneousOpsPerSec ?? 0}/s`}
          series={[{ name: 'QPS', color: '#f43f5e', values: samples.map((s) => s.qps) }]}
          labels={labels}
          formatValue={(v) => `${Math.round(v)}/s`}
        />
        <SparklineCard
          title="内存使用"
          currentLabel={serverInfo?.usedMemoryHuman || formatBytes(serverInfo?.usedMemory)}
          series={[
            {
              name: 'Memory',
              color: '#3b82f6',
              values: samples.map((s) => Number((s.memBytes / (1024 * 1024)).toFixed(2))),
            },
          ]}
          labels={labels}
          formatValue={(v) => `${v.toFixed(1)} MB`}
        />
        <SparklineCard
          title="客户端连接数"
          currentLabel={String(serverInfo?.connectedClients ?? 0)}
          series={[{ name: 'Clients', color: '#10b981', values: samples.map((s) => s.clients) }]}
          labels={labels}
          formatValue={(v) => `${Math.round(v)}`}
        />
        <SparklineCard
          title="网络带宽 (KB/s)"
          currentLabel={`${(serverInfo?.instantaneousInputKbps ?? 0).toFixed(1)} / ${(serverInfo?.instantaneousOutputKbps ?? 0).toFixed(1)}`}
          series={[
            { name: 'In', color: '#06b6d4', values: samples.map((s) => s.inKbps) },
            { name: 'Out', color: '#f59e0b', values: samples.map((s) => s.outKbps) },
          ]}
          labels={labels}
          formatValue={(v) => `${v.toFixed(1)} KB/s`}
        />
      </div>

      {/* Bottom Detail Tabs */}
      <div className="flex min-h-[260px] flex-1 flex-col overflow-hidden rounded-lg border bg-card">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted/30 px-3 py-1.5">
          <div className="flex items-center gap-1 rounded bg-muted/60 p-0.5 text-[11px]">
            {(
              [
                { id: 'keyspace', label: 'Keyspace 分库统计', icon: Activity },
                { id: 'info', label: 'INFO 全量参数', icon: Server },
                { id: 'clients', label: 'CLIENT LIST 连接列表', icon: Users },
              ] as const
            ).map((item) => (
              <button
                key={item.id}
                type="button"
                onClick={() => setSubView(item.id)}
                className={cn(
                  'inline-flex items-center gap-1 rounded px-2 py-0.5 transition-colors',
                  subView === item.id
                    ? 'bg-background font-medium text-foreground shadow-sm'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                <item.icon className="h-3 w-3" />
                {item.label}
              </button>
            ))}
          </div>

          {subView === 'info' && (
            <div className="flex items-center gap-1.5">
              <Select
                value={activeSection}
                onChange={(e) => setActiveSection(e.target.value)}
                className="h-6 w-32 text-[11px]"
              >
                <option value="ALL">全部分组</option>
                {sectionNames.map((sec) => (
                  <option key={sec} value={sec}>
                    {sec}
                  </option>
                ))}
              </Select>
              <div className="relative">
                <Search className="pointer-events-none absolute left-2 top-1.5 h-3 w-3 text-muted-foreground" />
                <Input
                  value={infoFilter}
                  onChange={(e) => setInfoFilter(e.target.value)}
                  placeholder="过滤指标名/值…"
                  className="h-6 w-44 pl-6 font-mono text-[11px]"
                />
              </div>
            </div>
          )}

          {subView === 'clients' && (
            <div className="flex items-center gap-1.5">
              <Input
                value={clientFilter}
                onChange={(e) => setClientFilter(e.target.value)}
                placeholder="筛选 addr / name / cmd…"
                className="h-6 w-44 font-mono text-[11px]"
              />
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 px-2 text-[11px]"
                disabled={clientsLoading}
                onClick={() => void loadClients()}
              >
                <RefreshCw className={cn('h-3 w-3', clientsLoading && 'animate-spin')} />
                刷新
              </Button>
            </div>
          )}
        </div>

        <div className="min-h-0 flex-1 overflow-auto">
          {subView === 'keyspace' && (
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/60 text-muted-foreground">
                <tr>
                  <th className="px-3 py-1.5 font-medium">Database</th>
                  <th className="px-3 py-1.5 font-medium">Keys</th>
                  <th className="px-3 py-1.5 font-medium">Expires</th>
                  <th className="px-3 py-1.5 font-medium">Avg TTL</th>
                  <th className="px-3 py-1.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {Object.entries(serverInfo?.keyspaceDetail || {}).length === 0 ? (
                  <tr>
                    <td colSpan={5} className="py-8 text-center text-muted-foreground">
                      当前所有 DB 均为空
                    </td>
                  </tr>
                ) : (
                  Object.entries(serverInfo?.keyspaceDetail || {}).map(([dbName, stat]) => {
                    const idx = Number(dbName.replace('db', ''));
                    return (
                      <tr key={dbName} className="hover:bg-muted/20">
                        <td className="px-3 py-1.5 font-semibold">{dbName}</td>
                        <td className="px-3 py-1.5">{stat.keys.toLocaleString()}</td>
                        <td className="px-3 py-1.5 text-muted-foreground">
                          {stat.expires.toLocaleString()}
                        </td>
                        <td className="px-3 py-1.5 text-muted-foreground">
                          {stat.avgTtl > 0 ? `${Math.round(stat.avgTtl / 1000)}s` : '-'}
                        </td>
                        <td className="px-3 py-1.5 text-right">
                          <button
                            type="button"
                            className="text-primary hover:underline"
                            onClick={() => {
                              if (Number.isFinite(idx)) onJumpToDb(idx);
                            }}
                          >
                            打开键浏览器
                          </button>
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          )}

          {subView === 'info' && (
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/60 text-muted-foreground">
                <tr>
                  <th className="w-36 px-3 py-1.5 font-medium">分组</th>
                  <th className="w-64 px-3 py-1.5 font-medium">指标名</th>
                  <th className="px-3 py-1.5 font-medium">值</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {infoRows.map((row) => (
                  <tr key={`${row.section}:${row.key}`} className="hover:bg-muted/20">
                    <td className="px-3 py-1 text-muted-foreground">{row.section}</td>
                    <td className="px-3 py-1 font-medium">{row.key}</td>
                    <td className="break-all px-3 py-1 text-muted-foreground">{row.value}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}

          {subView === 'clients' && (
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/60 text-muted-foreground">
                <tr>
                  <th className="px-2.5 py-1.5 font-medium">ID</th>
                  <th className="px-2.5 py-1.5 font-medium">Client Addr</th>
                  <th className="px-2.5 py-1.5 font-medium">Name</th>
                  <th className="px-2.5 py-1.5 font-medium">DB</th>
                  <th className="px-2.5 py-1.5 font-medium">Flags</th>
                  <th className="px-2.5 py-1.5 font-medium">Age / Idle</th>
                  <th className="px-2.5 py-1.5 font-medium">Last Cmd</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {filteredClients.length === 0 ? (
                  <tr>
                    <td colSpan={7} className="py-8 text-center text-muted-foreground">
                      {clientsLoading ? '正在加载连接列表…' : '无匹配客户端'}
                    </td>
                  </tr>
                ) : (
                  filteredClients.map((c) => (
                    <tr key={`${c.id}:${c.addr}`} className="hover:bg-muted/20">
                      <td className="px-2.5 py-1 text-muted-foreground">{c.id}</td>
                      <td className="px-2.5 py-1">{c.addr}</td>
                      <td className="px-2.5 py-1 text-muted-foreground">{c.name || '-'}</td>
                      <td className="px-2.5 py-1">db{c.db}</td>
                      <td className="px-2.5 py-1 text-muted-foreground">{c.flags}</td>
                      <td className="px-2.5 py-1 text-muted-foreground">
                        {c.age}s / {c.idle}s
                      </td>
                      <td className="px-2.5 py-1 font-medium text-sky-600 dark:text-sky-400">
                        {c.cmd}
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          )}
        </div>
      </div>
    </div>
  );
}
