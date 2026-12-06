import * as React from 'react';
import {
  Activity,
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  Cpu,
  Download,
  Grid,
  Loader2,
  RefreshCw,
  Server,
  Sparkles,
  Stethoscope,
  Terminal,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type EsAnalyzeToken,
  type EsClusterOverview,
  type EsIndexSummary,
  type EsNodeSummary,
  type EsRawResponse,
  type EsShardSummary,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { EsJsonViewer } from './EsJsonViewer';
import {
  exportJsonFile,
  exportRowsAsCsv,
  extractMappingFields,
  formatBytes,
  formatNumber,
  healthBadgeClass,
  type EsFlatField,
} from './types';

interface EsDashboardPaneProps {
  assetId: string;
  accessKey: string;
  overview: EsClusterOverview | null;
  indices: EsIndexSummary[];
  onRefreshOverview: () => void;
  onOpenInDevTool?: (requestText: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

type DashSubTab = 'info' | 'nodes' | 'shards' | 'cat' | 'analysis';

const CAT_ENDPOINTS = [
  'indices',
  'nodes',
  'shards',
  'allocation',
  'aliases',
  'health',
  'master',
  'recovery',
  'thread_pool',
  'tasks',
  'pending_tasks',
  'plugins',
  'segments',
  'templates',
  'count',
] as const;

const ANALYZERS = [
  'standard',
  'ik_max_word',
  'ik_smart',
  'whitespace',
  'keyword',
  'english',
  'cjk',
] as const;

const TOKEN_TINT_CLASSES = [
  'bg-teal-500/20 text-teal-800 dark:text-teal-200',
  'bg-sky-500/20 text-sky-800 dark:text-sky-200',
  'bg-amber-500/20 text-amber-800 dark:text-amber-200',
  'bg-violet-500/20 text-violet-800 dark:text-violet-200',
];

function meterBarClass(pct: number): string {
  if (pct >= 85) return 'bg-rose-500';
  if (pct >= 75) return 'bg-amber-500';
  return 'bg-emerald-500';
}

function getNestedRecord(root: unknown, path: string[]): Record<string, unknown> | undefined {
  let cur: unknown = root;
  for (const key of path) {
    if (!cur || typeof cur !== 'object' || Array.isArray(cur)) return undefined;
    cur = (cur as Record<string, unknown>)[key];
  }
  return cur && typeof cur === 'object' && !Array.isArray(cur)
    ? (cur as Record<string, unknown>)
    : undefined;
}

function getNum(obj: Record<string, unknown> | undefined, key: string): number | undefined {
  if (!obj) return undefined;
  const val = obj[key];
  return typeof val === 'number' && Number.isFinite(val) ? val : undefined;
}

interface TextSegment {
  text: string;
  tintIdx: number | null;
  hovered: boolean;
}

function buildAnalyzePreviewSegments(
  source: string,
  tokens: EsAnalyzeToken[],
  hoveredIdx: number | null,
): TextSegment[] {
  if (!source || tokens.length === 0) {
    return source ? [{ text: source, tintIdx: null, hovered: false }] : [];
  }

  // Compute per-character tint using first non-overlapping token covering each offset
  const charTint = new Array<number | null>(source.length).fill(null);
  let cursor = 0;
  tokens.forEach((t, idx) => {
    const start = Math.max(0, Math.min(source.length, t.startOffset));
    const end = Math.max(start, Math.min(source.length, t.endOffset));
    if (start >= cursor && end > start) {
      for (let i = start; i < end; i += 1) {
        charTint[i] = idx % TOKEN_TINT_CLASSES.length;
      }
      cursor = end;
    }
  });

  const hoveredTok = hoveredIdx !== null ? tokens[hoveredIdx] ?? null : null;
  const hStart = hoveredTok ? Math.max(0, Math.min(source.length, hoveredTok.startOffset)) : -1;
  const hEnd = hoveredTok ? Math.max(hStart, Math.min(source.length, hoveredTok.endOffset)) : -1;

  const segments: TextSegment[] = [];
  for (let i = 0; i < source.length; i += 1) {
    const tintIdx = charTint[i];
    const hovered = hoveredTok !== null && i >= hStart && i < hEnd;
    const prev = segments[segments.length - 1];
    if (prev && prev.tintIdx === tintIdx && prev.hovered === hovered) {
      prev.text += source[i];
    } else {
      segments.push({ text: source[i], tintIdx, hovered });
    }
  }
  return segments;
}

export function EsDashboardPane({
  assetId,
  accessKey,
  overview,
  indices,
  onRefreshOverview,
  onOpenInDevTool,
  onNotify,
}: EsDashboardPaneProps) {
  const [subTab, setSubTab] = React.useState<DashSubTab>('info');

  // Nodes state
  const [nodes, setNodes] = React.useState<EsNodeSummary[]>([]);
  const [nodesLoading, setNodesLoading] = React.useState(false);

  // Shards state
  const [shards, setShards] = React.useState<EsShardSummary[]>([]);
  const [shardsLoading, setShardsLoading] = React.useState(false);
  const [shardIndexFilter, setShardIndexFilter] = React.useState('');
  const [onlyUnassigned, setOnlyUnassigned] = React.useState(false);
  const [shardView, setShardView] = React.useState<'by_index' | 'matrix'>('by_index');
  const [selectedShard, setSelectedShard] = React.useState<EsShardSummary | null>(null);
  const [explainLoading, setExplainLoading] = React.useState(false);
  const [explainResp, setExplainResp] = React.useState<EsRawResponse | null>(null);

  // Cat state
  const [catEndpoint, setCatEndpoint] = React.useState<string>('indices');
  const [catRows, setCatRows] = React.useState<Record<string, unknown>[]>([]);
  const [catFilter, setCatFilter] = React.useState('');
  const [catSortCol, setCatSortCol] = React.useState('');
  const [catSortDir, setCatSortDir] = React.useState<'asc' | 'desc'>('desc');
  const [catLoading, setCatLoading] = React.useState(false);

  // Analyze state
  const [analyzeMode, setAnalyzeMode] = React.useState<'analyzer' | 'field'>('analyzer');
  const [analyzeIndex, setAnalyzeIndex] = React.useState('');
  const [analyzeFields, setAnalyzeFields] = React.useState<EsFlatField[]>([]);
  const [analyzeField, setAnalyzeField] = React.useState('');
  const [analyzer, setAnalyzer] = React.useState('standard');
  const [customAnalyzer, setCustomAnalyzer] = React.useState('');
  const [analyzeText, setAnalyzeText] = React.useState(
    'MoraLink Elasticsearch 全文检索与分词诊断',
  );
  const [tokens, setTokens] = React.useState<EsAnalyzeToken[]>([]);
  const [hoveredTokenIdx, setHoveredTokenIdx] = React.useState<number | null>(null);
  const [analyzing, setAnalyzing] = React.useState(false);

  const loadNodes = React.useCallback(async () => {
    setNodesLoading(true);
    try {
      const list = await opsApi.esNodes(accessKey, assetId);
      setNodes(list);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setNodesLoading(false);
    }
  }, [accessKey, assetId, onNotify]);

  const loadShards = React.useCallback(async () => {
    setShardsLoading(true);
    try {
      const list = await opsApi.esListShards(
        accessKey,
        assetId,
        shardIndexFilter.trim() || undefined,
      );
      setShards(list);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setShardsLoading(false);
    }
  }, [accessKey, assetId, onNotify, shardIndexFilter]);

  const loadCat = React.useCallback(
    async (ep: string) => {
      setCatEndpoint(ep);
      setCatSortCol('');
      setCatLoading(true);
      try {
        const res = await opsApi.esCat(accessKey, assetId, ep);
        setCatRows(Array.isArray(res) ? (res as Record<string, unknown>[]) : []);
      } catch (err) {
        onNotify(formatOpsError(err), 'error');
        setCatRows([]);
      } finally {
        setCatLoading(false);
      }
    },
    [accessKey, assetId, onNotify],
  );

  React.useEffect(() => {
    if (subTab === 'nodes' && nodes.length === 0) void loadNodes();
    if (subTab === 'shards' && shards.length === 0) void loadShards();
    if (subTab === 'cat' && catRows.length === 0) void loadCat(catEndpoint);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [subTab]);

  React.useEffect(() => {
    const clean = analyzeIndex.trim();
    if (!clean) {
      setAnalyzeFields([]);
      setAnalyzeField('');
      return;
    }
    let cancelled = false;
    void opsApi
      .esGetIndexDetail(accessKey, assetId, clean)
      .then((d) => {
        if (cancelled) return;
        const fields = extractMappingFields(d.mappings);
        setAnalyzeFields(fields);
        if (fields.length > 0) {
          const textFirst = (fields.find((f) => f.type === 'text') ?? fields[0]).path;
          setAnalyzeField((cur) =>
            fields.some((f) => f.path === cur) ? cur : textFirst,
          );
        } else {
          setAnalyzeField('');
        }
      })
      .catch(() => {
        if (!cancelled) setAnalyzeFields([]);
      });
    return () => {
      cancelled = true;
    };
  }, [accessKey, assetId, analyzeIndex]);

  async function handleRunAnalyze(e: React.FormEvent) {
    e.preventDefault();
    if (!analyzeText.trim()) return;
    if (analyzeMode === 'field' && (!analyzeIndex.trim() || !analyzeField.trim())) {
      onNotify('按字段分词模式需要先选择目标索引和字段', 'error');
      return;
    }
    setAnalyzing(true);
    setHoveredTokenIdx(null);
    try {
      const effAnalyzer = customAnalyzer.trim() || analyzer;
      const list = await opsApi.esAnalyze(accessKey, assetId, {
        index: analyzeIndex.trim() || undefined,
        analyzer: analyzeMode === 'analyzer' ? effAnalyzer : undefined,
        field: analyzeMode === 'field' ? analyzeField.trim() : undefined,
        text: analyzeText,
      });
      setTokens(list);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setAnalyzing(false);
    }
  }

  async function runAllocationExplain(s: EsShardSummary) {
    setExplainLoading(true);
    setExplainResp(null);
    try {
      const resp = await opsApi.esRawRequest(accessKey, assetId, {
        method: 'POST',
        path: '/_cluster/allocation/explain',
        body: JSON.stringify({
          index: s.index,
          shard: Number.parseInt(s.shard, 10) || 0,
          primary: s.prirep === 'p',
        }),
      });
      setExplainResp(resp);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setExplainLoading(false);
    }
  }

  // Overview derived stats
  const shardDistribution = React.useMemo(() => {
    if (!overview) return null;
    const activeReplica = Math.max(0, overview.activeShards - overview.activePrimaryShards);
    const total = Math.max(
      1,
      overview.activePrimaryShards +
        activeReplica +
        overview.relocatingShards +
        overview.initializingShards +
        overview.unassignedShards,
    );
    return {
      total,
      primary: overview.activePrimaryShards,
      replica: activeReplica,
      relocating: overview.relocatingShards,
      initializing: overview.initializingShards,
      unassigned: overview.unassignedShards,
    };
  }, [overview]);

  const topIndicesByStorage = React.useMemo(() => {
    const nonSys = indices.filter((i) => !i.isSystem);
    const pool = nonSys.length > 0 ? nonSys : indices;
    const sorted = [...pool].sort((a, b) => b.storeSizeBytes - a.storeSizeBytes).slice(0, 6);
    const maxBytes = Math.max(1, ...sorted.map((i) => i.storeSizeBytes));
    return { items: sorted, maxBytes };
  }, [indices]);

  const clusterStatHighlights = React.useMemo(() => {
    if (!overview?.clusterStats) return null;
    const cs = overview.clusterStats;
    const jvmMem = getNestedRecord(cs, ['nodes', 'jvm', 'mem']);
    const osMem = getNestedRecord(cs, ['nodes', 'os', 'mem']);
    const fielddata = getNestedRecord(cs, ['indices', 'fielddata']);
    const queryCache = getNestedRecord(cs, ['indices', 'query_cache']);
    const segments = getNestedRecord(cs, ['indices', 'segments']);
    return {
      heapUsed: getNum(jvmMem, 'heap_used_in_bytes'),
      heapMax: getNum(jvmMem, 'heap_max_in_bytes'),
      osUsed: getNum(osMem, 'used_in_bytes'),
      osTotal: getNum(osMem, 'total_in_bytes'),
      fielddataBytes: getNum(fielddata, 'memory_size_in_bytes'),
      queryCacheBytes: getNum(queryCache, 'memory_size_in_bytes'),
      segmentsCount: getNum(segments, 'count'),
    };
  }, [overview]);

  // Shards filtered + grouped + matrix
  const filteredShards = React.useMemo(() => {
    const q = shardIndexFilter.trim().toLowerCase();
    return shards.filter((s) => {
      if (onlyUnassigned && s.state === 'STARTED') return false;
      if (q && !s.index.toLowerCase().includes(q) && !(s.node || '').toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
  }, [shards, onlyUnassigned, shardIndexFilter]);

  const shardMatrix = React.useMemo(() => {
    const map = new Map<string, EsShardSummary[]>();
    for (const s of filteredShards) {
      const arr = map.get(s.index) ?? [];
      arr.push(s);
      map.set(s.index, arr);
    }
    return Array.from(map.entries()).sort(([a], [b]) => a.localeCompare(b));
  }, [filteredShards]);

  const matrixNodes = React.useMemo(() => {
    const nodeSet = new Set<string>();
    let hasUnassigned = false;
    for (const s of filteredShards) {
      if (s.node) nodeSet.add(s.node);
      else hasUnassigned = true;
    }
    const sorted = Array.from(nodeSet).sort((a, b) => a.localeCompare(b));
    if (hasUnassigned) sorted.push('UNASSIGNED');
    return sorted;
  }, [filteredShards]);

  const catColumns = React.useMemo(() => {
    const set = new Set<string>();
    for (const r of catRows) {
      Object.keys(r).forEach((k) => set.add(k));
    }
    return Array.from(set);
  }, [catRows]);

  const sortedCatRows = React.useMemo(() => {
    const q = catFilter.trim().toLowerCase();
    const filtered = !q
      ? catRows
      : catRows.filter((r) => JSON.stringify(r).toLowerCase().includes(q));
    if (!catSortCol) return filtered;
    const mult = catSortDir === 'asc' ? 1 : -1;
    return [...filtered].sort((a, b) => {
      const av = a[catSortCol];
      const bv = b[catSortCol];
      const as = av === undefined || av === null ? '' : String(av);
      const bs = bv === undefined || bv === null ? '' : String(bv);
      const an = Number(as);
      const bn = Number(bs);
      if (as !== '' && bs !== '' && Number.isFinite(an) && Number.isFinite(bn)) {
        return mult * (an - bn);
      }
      return mult * as.localeCompare(bs);
    });
  }, [catRows, catFilter, catSortCol, catSortDir]);

  const analyzePreviewSegments = React.useMemo(
    () => buildAnalyzePreviewSegments(analyzeText, tokens, hoveredTokenIdx),
    [analyzeText, tokens, hoveredTokenIdx],
  );

  const renderShardChip = (s: EsShardSummary, key: string) => {
    const cls =
      s.state === 'STARTED'
        ? s.prirep === 'p'
          ? 'border-emerald-500/45 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
          : 'border-sky-500/45 bg-sky-500/15 text-sky-700 dark:text-sky-300'
        : s.state === 'INITIALIZING' || s.state === 'RELOCATING'
          ? 'border-amber-500/45 bg-amber-500/15 text-amber-700 dark:text-amber-300'
          : 'border-rose-500/45 bg-rose-500/15 text-rose-700 dark:text-rose-300';
    return (
      <button
        key={key}
        type="button"
        onClick={() => {
          setSelectedShard(s);
          setExplainResp(null);
        }}
        title={`节点: ${s.node || '-'}\n状态: ${s.state}\n文档: ${formatNumber(s.docs)}\n大小: ${formatBytes(s.storeBytes)}${s.unassignedReason ? `\n未分配原因: ${s.unassignedReason}` : ''}\n点击查看详情或诊断`}
        className={cn(
          'rounded border px-2 py-0.5 font-mono text-[11px] transition-opacity hover:opacity-80',
          cls,
        )}
      >
        {s.prirep.toUpperCase()}
        {s.shard} · {shardView === 'matrix' ? s.state : s.node || s.state}
      </button>
    );
  };

  return (
    <div className="flex h-full min-h-0 w-full flex-col gap-3 p-4">
      {/* Sub-tabs */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 pb-2.5">
        <div className="flex flex-wrap items-center gap-1.5">
          {(
            [
              { id: 'info', label: '集群概览', icon: Activity },
              { id: 'nodes', label: '节点监控', icon: Server },
              { id: 'shards', label: '分片矩阵', icon: Grid },
              { id: 'cat', label: '_cat 速查', icon: Terminal },
              { id: 'analysis', label: '分词测试', icon: Sparkles },
            ] as const
          ).map((t) => {
            const Icon = t.icon;
            return (
              <Button
                key={t.id}
                type="button"
                size="sm"
                variant={subTab === t.id ? 'secondary' : 'ghost'}
                className="h-8 text-xs"
                onClick={() => setSubTab(t.id)}
              >
                <Icon className="h-3.5 w-3.5" />
                {t.label}
              </Button>
            );
          })}
        </div>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="h-8 text-xs"
          onClick={() => {
            onRefreshOverview();
            if (subTab === 'nodes') void loadNodes();
            if (subTab === 'shards') void loadShards();
            if (subTab === 'cat') void loadCat(catEndpoint);
          }}
        >
          <RefreshCw className="h-3.5 w-3.5" />
          刷新
        </Button>
      </div>

      {/* 1. Cluster Overview */}
      {subTab === 'info' && (
        <div className="min-h-0 flex-1 space-y-3 overflow-y-auto">
          {!overview ? (
            <div className="flex items-center justify-center py-12 text-xs text-muted-foreground">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              加载集群概览中…
            </div>
          ) : (
            <>
              {overview.unassignedShards > 0 && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/45 bg-amber-500/12 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
                  <div className="flex items-center gap-2">
                    <AlertTriangle className="h-4 w-4 shrink-0" />
                    <span>
                      告警：当前有 <strong>{overview.unassignedShards}</strong> 个未分配分片（Unassigned Shards），可能存在副本无法分配或磁盘水位限制。
                    </span>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 border-amber-500/50 text-xs"
                    onClick={() => {
                      setOnlyUnassigned(true);
                      setSubTab('shards');
                      void loadShards();
                    }}
                  >
                    <Stethoscope className="mr-1 h-3.5 w-3.5" />
                    立即排查未分配分片 →
                  </Button>
                </div>
              )}

              <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
                <div className="rounded-lg border border-border/75 bg-card p-3">
                  <div className="text-[11px] text-muted-foreground">集群健康状态</div>
                  <div className="mt-1 flex items-center gap-2">
                    <Badge
                      variant="outline"
                      className={cn('px-2 py-0.5 text-xs uppercase', healthBadgeClass(overview.status))}
                    >
                      {overview.status}
                    </Badge>
                    <span className="truncate font-mono text-xs">{overview.clusterName}</span>
                  </div>
                  <div className="mt-1 text-[11px] text-muted-foreground">
                    {overview.distribution} {overview.version}
                  </div>
                </div>

                <div className="rounded-lg border border-border/75 bg-card p-3">
                  <div className="text-[11px] text-muted-foreground">节点与分片</div>
                  <div className="mt-1 font-mono text-base font-semibold">
                    {overview.numberOfNodes} 节点 ({overview.numberOfDataNodes} data)
                  </div>
                  <div className="mt-1 text-[11px] text-muted-foreground">
                    主分片 {overview.activePrimaryShards} · 活跃分片 {overview.activeShards}
                  </div>
                </div>

                <div className="rounded-lg border border-border/75 bg-card p-3">
                  <div className="text-[11px] text-muted-foreground">索引与文档总量</div>
                  <div className="mt-1 font-mono text-base font-semibold">
                    {formatNumber(overview.docsCount)} docs
                  </div>
                  <div className="mt-1 text-[11px] text-muted-foreground">
                    共 {formatNumber(overview.indicesCount || indices.length)} 个索引
                  </div>
                </div>

                <div className="rounded-lg border border-border/75 bg-card p-3">
                  <div className="text-[11px] text-muted-foreground">总存储大小</div>
                  <div className="mt-1 font-mono text-base font-semibold">
                    {formatBytes(overview.storeSizeBytes)}
                  </div>
                  <div className="mt-1 text-[11px] text-muted-foreground">
                    迁移中 {overview.relocatingShards} · 初始化 {overview.initializingShards}
                  </div>
                </div>
              </div>

              {/* Shard Distribution + Top 6 Storage Indices */}
              <div className="grid gap-3 lg:grid-cols-2">
                {shardDistribution && (
                  <div className="space-y-2.5 rounded-lg border border-border/75 bg-card p-3 text-xs">
                    <div className="flex items-center justify-between">
                      <span className="font-semibold">分片健康分布</span>
                      <span className="font-mono text-[11px] text-muted-foreground">
                        共 {formatNumber(shardDistribution.total)} shards
                      </span>
                    </div>
                    <div className="flex h-3 w-full overflow-hidden rounded-full bg-muted">
                      {shardDistribution.primary > 0 && (
                        <div
                          className="bg-emerald-500"
                          style={{ width: `${(shardDistribution.primary / shardDistribution.total) * 100}%` }}
                          title={`主分片: ${shardDistribution.primary}`}
                        />
                      )}
                      {shardDistribution.replica > 0 && (
                        <div
                          className="bg-sky-500"
                          style={{ width: `${(shardDistribution.replica / shardDistribution.total) * 100}%` }}
                          title={`副本分片: ${shardDistribution.replica}`}
                        />
                      )}
                      {shardDistribution.relocating > 0 && (
                        <div
                          className="bg-amber-400"
                          style={{ width: `${(shardDistribution.relocating / shardDistribution.total) * 100}%` }}
                          title={`迁移中: ${shardDistribution.relocating}`}
                        />
                      )}
                      {shardDistribution.initializing > 0 && (
                        <div
                          className="bg-orange-500"
                          style={{ width: `${(shardDistribution.initializing / shardDistribution.total) * 100}%` }}
                          title={`初始化: ${shardDistribution.initializing}`}
                        />
                      )}
                      {shardDistribution.unassigned > 0 && (
                        <div
                          className="bg-rose-500"
                          style={{ width: `${(shardDistribution.unassigned / shardDistribution.total) * 100}%` }}
                          title={`未分配: ${shardDistribution.unassigned}`}
                        />
                      )}
                    </div>
                    <div className="flex flex-wrap gap-3 text-[11px] text-muted-foreground">
                      <span className="inline-flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-emerald-500" /> 主分片 {shardDistribution.primary}
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-sky-500" /> 副本 {shardDistribution.replica}
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-amber-400" /> 迁移 {shardDistribution.relocating}
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-orange-500" /> 初始化 {shardDistribution.initializing}
                      </span>
                      <span className="inline-flex items-center gap-1">
                        <span className="h-2 w-2 rounded-full bg-rose-500" /> 未分配 {shardDistribution.unassigned}
                      </span>
                    </div>

                    {clusterStatHighlights && (
                      <div className="grid grid-cols-3 gap-2 border-t border-border/50 pt-2.5 font-mono text-[11px]">
                        <div className="rounded bg-muted/35 p-2">
                          <div className="text-[10px] text-muted-foreground">集群 JVM Heap</div>
                          <div className="mt-0.5 font-semibold">
                            {formatBytes(clusterStatHighlights.heapUsed)} /{' '}
                            {formatBytes(clusterStatHighlights.heapMax)}
                          </div>
                        </div>
                        <div className="rounded bg-muted/35 p-2">
                          <div className="text-[10px] text-muted-foreground">系统内存</div>
                          <div className="mt-0.5 font-semibold">
                            {formatBytes(clusterStatHighlights.osUsed)} /{' '}
                            {formatBytes(clusterStatHighlights.osTotal)}
                          </div>
                        </div>
                        <div className="rounded bg-muted/35 p-2">
                          <div className="text-[10px] text-muted-foreground">Fielddata / Cache</div>
                          <div className="mt-0.5 font-semibold">
                            {formatBytes(clusterStatHighlights.fielddataBytes)} ·{' '}
                            {formatBytes(clusterStatHighlights.queryCacheBytes)}
                          </div>
                        </div>
                      </div>
                    )}
                  </div>
                )}

                <div className="space-y-2 rounded-lg border border-border/75 bg-card p-3 text-xs">
                  <div className="flex items-center justify-between">
                    <span className="font-semibold">索引存储占用 Top {topIndicesByStorage.items.length}</span>
                    <span className="text-[11px] text-muted-foreground">按总存储倒序</span>
                  </div>
                  {topIndicesByStorage.items.length === 0 ? (
                    <div className="py-4 text-center text-muted-foreground">暂无索引数据</div>
                  ) : (
                    <div className="space-y-2">
                      {topIndicesByStorage.items.map((idx) => (
                        <div key={idx.index} className="space-y-0.5">
                          <div className="flex items-center justify-between gap-2 font-mono text-[11px]">
                            <span className="truncate font-medium">{idx.index}</span>
                            <span className="shrink-0 text-muted-foreground">
                              {formatBytes(idx.storeSizeBytes)} · {formatNumber(idx.docsCount)} docs
                            </span>
                          </div>
                          <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                            <div
                              className="h-full rounded-full bg-teal-500"
                              style={{
                                width: `${Math.max(3, (idx.storeSizeBytes / topIndicesByStorage.maxBytes) * 100)}%`,
                              }}
                            />
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </div>

              {overview.clusterStats && (
                <details className="rounded-lg border border-border/75 bg-card p-3 text-xs">
                  <summary className="cursor-pointer font-semibold">
                    Cluster Stats 原始明细 JSON
                  </summary>
                  <div className="mt-2.5">
                    <EsJsonViewer
                      value={overview.clusterStats}
                      onNotify={onNotify}
                      contentClassName="max-h-96"
                    />
                  </div>
                </details>
              )}
            </>
          )}
        </div>
      )}

      {/* 2. Nodes Monitoring */}
      {subTab === 'nodes' && (
        <div className="min-h-0 flex-1 overflow-y-auto">
          {nodesLoading ? (
            <div className="flex items-center justify-center py-12 text-xs text-muted-foreground">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              正在加载节点监控…
            </div>
          ) : (
            <div className="grid gap-3 md:grid-cols-2">
              {nodes.map((n) => {
                const heapPct = n.heapPercent ?? 0;
                const ramPct = n.ramPercent ?? 0;
                const diskPct = n.diskUsedPercent ?? 0;
                return (
                  <div key={n.id || n.name} className="space-y-2.5 rounded-lg border border-border/75 bg-card p-3.5 text-xs">
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        <Cpu className="h-4 w-4 text-primary" />
                        <span className="font-mono font-semibold">{n.name}</span>
                        {n.isMaster && (
                          <Badge variant="outline" className="h-4 border-amber-500/40 bg-amber-500/10 px-1.5 text-[10px] text-amber-600">
                            master *
                          </Badge>
                        )}
                      </div>
                      <span className="font-mono text-[11px] text-muted-foreground">{n.ip}</span>
                    </div>
                    <div className="flex flex-wrap gap-1.5 text-[11px] text-muted-foreground">
                      <Badge variant="outline" className="font-mono text-[10.5px]">roles: {n.roles || '-'}</Badge>
                      <Badge variant="outline" className="font-mono text-[10.5px]">v{n.version || '-'}</Badge>
                      <Badge variant="outline" className="font-mono text-[10.5px]">uptime: {n.uptime || '-'}</Badge>
                    </div>
                    <div className="grid grid-cols-3 gap-2 font-mono text-[11px]">
                      <div className="space-y-1 rounded bg-muted/40 p-2">
                        <div className="text-muted-foreground">JVM Heap</div>
                        <div className="font-semibold">{n.heapPercent ?? '-'}%</div>
                        <div className="h-1 w-full overflow-hidden rounded-full bg-muted">
                          <div
                            className={cn('h-full rounded-full transition-all', meterBarClass(heapPct))}
                            style={{ width: `${Math.min(100, Math.max(0, heapPct))}%` }}
                          />
                        </div>
                        <div className="text-[10px] text-muted-foreground">
                          {formatBytes(n.heapCurrentBytes)} / {formatBytes(n.heapMaxBytes)}
                        </div>
                      </div>
                      <div className="space-y-1 rounded bg-muted/40 p-2">
                        <div className="text-muted-foreground">RAM</div>
                        <div className="font-semibold">{n.ramPercent ?? '-'}%</div>
                        <div className="h-1 w-full overflow-hidden rounded-full bg-muted">
                          <div
                            className={cn('h-full rounded-full transition-all', meterBarClass(ramPct))}
                            style={{ width: `${Math.min(100, Math.max(0, ramPct))}%` }}
                          />
                        </div>
                        <div className="text-[10px] text-muted-foreground">
                          {formatBytes(n.ramCurrentBytes)} / {formatBytes(n.ramMaxBytes)}
                        </div>
                      </div>
                      <div className="space-y-1 rounded bg-muted/40 p-2">
                        <div className="text-muted-foreground">CPU / Load</div>
                        <div className="font-semibold">{n.cpuPercent ?? '-'}%</div>
                        <div className="text-[10px] text-muted-foreground">1m: {n.load1m ?? '-'}</div>
                      </div>
                    </div>
                    <div className="space-y-1">
                      <div className="flex justify-between text-[11px]">
                        <span className="text-muted-foreground">磁盘使用率</span>
                        <span className="font-mono">
                          {n.diskUsedPercent ?? '-'}% ({formatBytes(n.diskUsedBytes)} / {formatBytes(n.diskTotalBytes)})
                        </span>
                      </div>
                      <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                        <div
                          className={cn('h-full rounded-full transition-all', meterBarClass(diskPct))}
                          style={{ width: `${Math.min(100, Math.max(0, diskPct))}%` }}
                        />
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* 3. Shards Matrix */}
      {subTab === 'shards' && (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <Input
                value={shardIndexFilter}
                onChange={(e) => setShardIndexFilter(e.target.value)}
                placeholder="按索引名或节点过滤分片…"
                className="h-8 w-64 font-mono text-xs"
              />
              <label className="flex cursor-pointer items-center gap-1.5 text-xs text-muted-foreground">
                <input
                  type="checkbox"
                  checked={onlyUnassigned}
                  onChange={(e) => setOnlyUnassigned(e.target.checked)}
                  className="h-3.5 w-3.5 accent-primary"
                />
                仅看未分配 / 非 STARTED 分片
              </label>
            </div>
            <div className="flex items-center gap-1">
              <Button
                type="button"
                size="sm"
                variant={shardView === 'by_index' ? 'secondary' : 'outline'}
                className="h-7 px-2.5 text-xs"
                onClick={() => setShardView('by_index')}
              >
                按索引视图
              </Button>
              <Button
                type="button"
                size="sm"
                variant={shardView === 'matrix' ? 'secondary' : 'outline'}
                className="h-7 px-2.5 text-xs"
                onClick={() => setShardView('matrix')}
              >
                Node × Index 矩阵
              </Button>
            </div>
          </div>

          <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-border/75 bg-card p-3">
            {shardsLoading ? (
              <div className="flex items-center justify-center py-10 text-xs text-muted-foreground">
                <Loader2 className="mr-2 h-4 w-4 animate-spin" />
                正在加载分片分布…
              </div>
            ) : shardMatrix.length === 0 ? (
              <div className="py-10 text-center text-xs text-muted-foreground">无匹配分片记录</div>
            ) : shardView === 'matrix' ? (
              <table className="w-full border-collapse text-left text-xs">
                <thead className="sticky top-0 z-10 border-b border-border/80 bg-muted/85 text-[11px] text-muted-foreground">
                  <tr>
                    <th className="px-2.5 py-2 font-mono">索引</th>
                    {matrixNodes.map((nName) => (
                      <th
                        key={nName}
                        className={cn(
                          'px-2.5 py-2 font-mono',
                          nName === 'UNASSIGNED' && 'text-rose-500',
                        )}
                      >
                        {nName}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {shardMatrix.map(([idxName, list]) => (
                    <tr key={idxName} className="border-b border-border/50 hover:bg-muted/30">
                      <td className="px-2.5 py-2 font-mono font-semibold">{idxName}</td>
                      {matrixNodes.map((nName) => {
                        const cellShards = list.filter((s) =>
                          nName === 'UNASSIGNED' ? !s.node : s.node === nName,
                        );
                        return (
                          <td key={nName} className="px-2.5 py-2">
                            <div className="flex flex-wrap gap-1">
                              {cellShards.map((s, i) =>
                                renderShardChip(s, `${idxName}-${nName}-${s.shard}-${s.prirep}-${i}`),
                              )}
                            </div>
                          </td>
                        );
                      })}
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <div className="space-y-2.5">
                {shardMatrix.map(([idxName, list]) => (
                  <div key={idxName} className="rounded-md border border-border/60 p-2.5">
                    <div className="mb-2 font-mono text-xs font-semibold">{idxName}</div>
                    <div className="flex flex-wrap gap-1.5">
                      {list.map((s, i) =>
                        renderShardChip(s, `${idxName}-${s.shard}-${s.prirep}-${i}`),
                      )}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      )}

      {/* 4. _cat Quick Browser */}
      {subTab === 'cat' && (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap gap-1">
              {CAT_ENDPOINTS.map((ep) => (
                <Button
                  key={ep}
                  type="button"
                  size="sm"
                  variant={catEndpoint === ep ? 'secondary' : 'outline'}
                  className="h-7 px-2 font-mono text-[11px]"
                  onClick={() => void loadCat(ep)}
                >
                  {ep}
                </Button>
              ))}
            </div>
            <div className="flex items-center gap-1.5">
              <Input
                value={catFilter}
                onChange={(e) => setCatFilter(e.target.value)}
                placeholder="过滤行…"
                className="h-7 w-40 text-xs"
              />
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2 text-xs"
                disabled={sortedCatRows.length === 0}
                onClick={() =>
                  exportRowsAsCsv(`es-cat-${catEndpoint}`, catColumns, sortedCatRows)
                }
              >
                <Download className="h-3 w-3" />
                CSV
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2 text-xs"
                disabled={sortedCatRows.length === 0}
                onClick={() => exportJsonFile(`es-cat-${catEndpoint}`, sortedCatRows)}
              >
                JSON
              </Button>
            </div>
          </div>
          <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-border/75 bg-card">
            {catLoading ? (
              <div className="flex items-center justify-center py-10 text-xs text-muted-foreground">
                <Loader2 className="mr-2 h-4 w-4 animate-spin" />
                正在查询 /_cat/{catEndpoint}…
              </div>
            ) : sortedCatRows.length === 0 ? (
              <div className="py-10 text-center text-xs text-muted-foreground">暂无数据</div>
            ) : (
              <table className="w-full border-collapse text-left font-mono text-[11.5px]">
                <thead className="sticky top-0 z-10 border-b border-border/80 bg-muted/85 text-[11px] text-muted-foreground">
                  <tr>
                    {catColumns.map((c) => (
                      <th key={c} className="px-2.5 py-1.5">
                        <button
                          type="button"
                          onClick={() => {
                            if (catSortCol === c) {
                              setCatSortDir((d) => (d === 'asc' ? 'desc' : 'asc'));
                            } else {
                              setCatSortCol(c);
                              setCatSortDir('desc');
                            }
                          }}
                          className="inline-flex items-center gap-1 hover:text-foreground"
                        >
                          <span>{c}</span>
                          {catSortCol !== c ? (
                            <ArrowUpDown className="h-2.5 w-2.5 opacity-40" />
                          ) : catSortDir === 'asc' ? (
                            <ArrowUp className="h-2.5 w-2.5 text-primary" />
                          ) : (
                            <ArrowDown className="h-2.5 w-2.5 text-primary" />
                          )}
                        </button>
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {sortedCatRows.map((row, idx) => (
                    <tr key={idx} className="border-b border-border/45 hover:bg-muted/35">
                      {catColumns.map((c) => (
                        <td key={c} className="max-w-[260px] truncate px-2.5 py-1.5">
                          {row[c] != null ? String(row[c]) : '-'}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </div>
      )}

      {/* 5. Analyzer Tester */}
      {subTab === 'analysis' && (
        <div className="min-h-0 flex-1 space-y-3 overflow-y-auto">
          <form onSubmit={(e) => void handleRunAnalyze(e)} className="space-y-3 rounded-lg border border-border/75 bg-card p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 text-xs">
                <Button
                  type="button"
                  size="sm"
                  variant={analyzeMode === 'analyzer' ? 'secondary' : 'outline'}
                  className="h-7 px-2.5 text-xs"
                  onClick={() => setAnalyzeMode('analyzer')}
                >
                  按分词器 (analyzer)
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={analyzeMode === 'field' ? 'secondary' : 'outline'}
                  className="h-7 px-2.5 text-xs"
                  onClick={() => setAnalyzeMode('field')}
                >
                  按索引字段 (field)
                </Button>
              </div>
              <span className="text-[11px] text-muted-foreground">
                按字段测试将直接使用目标索引真实 Mapping 中的字段分词策略
              </span>
            </div>

            <div className="grid gap-3 sm:grid-cols-3">
              <div className="space-y-1">
                <Label className="text-xs">
                  目标索引{analyzeMode === 'field' ? ' *' : '（可选）'}
                </Label>
                <Select
                  value={analyzeIndex}
                  onChange={(e) => setAnalyzeIndex(e.target.value)}
                  className="h-8 text-xs"
                >
                  <option value="">
                    {analyzeMode === 'field' ? '请选择索引…' : '全局 /_analyze'}
                  </option>
                  {indices
                    .filter((i) => !i.isSystem)
                    .map((i) => (
                      <option key={i.index} value={i.index}>
                        {i.index}
                      </option>
                    ))}
                </Select>
              </div>

              {analyzeMode === 'field' ? (
                <div className="space-y-1 sm:col-span-2">
                  <Label className="text-xs">目标字段 (field)</Label>
                  {analyzeFields.length > 0 ? (
                    <Select
                      value={analyzeField}
                      onChange={(e) => setAnalyzeField(e.target.value)}
                      className="h-8 font-mono text-xs"
                    >
                      {analyzeFields.map((f) => (
                        <option key={f.path} value={f.path}>
                          {f.path} ({f.type})
                        </option>
                      ))}
                    </Select>
                  ) : (
                    <Input
                      value={analyzeField}
                      onChange={(e) => setAnalyzeField(e.target.value)}
                      placeholder="输入字段名 (如 title / message)"
                      className="h-8 font-mono text-xs"
                    />
                  )}
                </div>
              ) : (
                <>
                  <div className="space-y-1">
                    <Label className="text-xs">预设分词器</Label>
                    <Select
                      value={analyzer}
                      onChange={(e) => setAnalyzer(e.target.value)}
                      className="h-8 text-xs"
                    >
                      {ANALYZERS.map((a) => (
                        <option key={a} value={a}>
                          {a}
                        </option>
                      ))}
                    </Select>
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">自定义分词器名称（覆盖预设）</Label>
                    <Input
                      value={customAnalyzer}
                      onChange={(e) => setCustomAnalyzer(e.target.value)}
                      placeholder="可选，如 my_custom_analyzer"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                </>
              )}
            </div>
            <div className="space-y-1">
              <Label className="text-xs">待分词文本</Label>
              <textarea
                value={analyzeText}
                onChange={(e) => setAnalyzeText(e.target.value)}
                rows={3}
                className="w-full rounded-md border border-border/80 bg-muted/40 p-2 text-xs focus:border-primary focus:outline-none"
              />
            </div>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={analyzing}>
              {analyzing && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
              执行分词 (_analyze)
            </Button>
          </form>

          {tokens.length > 0 && (
            <div className="space-y-3 rounded-lg border border-border/75 bg-card p-3.5">
              {/* Highlighted Offset Preview Bar */}
              <div className="space-y-1.5">
                <div className="flex items-center justify-between text-xs">
                  <span className="font-semibold">原文切分高亮预览</span>
                  <span className="text-[11px] text-muted-foreground">
                    悬停下方词元可定位原文对应区间
                  </span>
                </div>
                <div className="rounded-md border border-border/70 bg-muted/30 p-2.5 font-mono text-xs leading-6">
                  {analyzePreviewSegments.map((seg, i) => (
                    <span
                      key={i}
                      className={cn(
                        'rounded-sm px-0.5 transition-all',
                        seg.tintIdx !== null && TOKEN_TINT_CLASSES[seg.tintIdx],
                        seg.hovered && 'bg-primary/30 font-semibold text-foreground ring-2 ring-primary',
                      )}
                    >
                      {seg.text}
                    </span>
                  ))}
                </div>
              </div>

              <div className="space-y-2">
                <div className="text-xs font-semibold">分词结果 ({tokens.length} tokens)</div>
                <div className="flex flex-wrap gap-2">
                  {tokens.map((t, i) => {
                    const hovered = hoveredTokenIdx === i;
                    return (
                      <div
                        key={`${t.token}-${t.position}-${i}`}
                        onMouseEnter={() => setHoveredTokenIdx(i)}
                        onMouseLeave={() => setHoveredTokenIdx(null)}
                        className={cn(
                          'cursor-default rounded-md border px-2.5 py-1.5 text-xs transition-all',
                          hovered
                            ? 'border-primary bg-primary/15 shadow-sm'
                            : 'border-teal-500/35 bg-teal-500/10',
                        )}
                      >
                        <div className="font-mono font-semibold text-teal-700 dark:text-teal-300">
                          {t.token}
                        </div>
                        <div className="mt-0.5 font-mono text-[10px] text-muted-foreground">
                          pos={t.position} · [{t.startOffset}..{t.endOffset}] · {t.type}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            </div>
          )}
        </div>
      )}

      {/* Shard Detail & Allocation Explain Dialog */}
      <Dialog
        open={selectedShard !== null}
        onOpenChange={(v) => {
          if (!v) {
            setSelectedShard(null);
            setExplainResp(null);
          }
        }}
        title={`分片详情 · ${selectedShard?.index ?? ''} [${selectedShard?.prirep.toUpperCase() ?? ''}${selectedShard?.shard ?? ''}]`}
        className="max-w-3xl"
      >
        {selectedShard && (
          <div className="space-y-3 text-xs">
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
              <div className="rounded-md border border-border/70 bg-muted/25 p-2">
                <div className="text-[11px] text-muted-foreground">分片角色 / 编号</div>
                <div className="mt-0.5 font-mono font-semibold">
                  {selectedShard.prirep === 'p' ? 'Primary 主分片' : 'Replica 副本分片'} #{selectedShard.shard}
                </div>
              </div>
              <div className="rounded-md border border-border/70 bg-muted/25 p-2">
                <div className="text-[11px] text-muted-foreground">状态</div>
                <div className="mt-0.5 font-mono font-semibold">{selectedShard.state}</div>
              </div>
              <div className="rounded-md border border-border/70 bg-muted/25 p-2">
                <div className="text-[11px] text-muted-foreground">所在节点 / IP</div>
                <div className="mt-0.5 font-mono font-semibold">
                  {selectedShard.node || '-'} {selectedShard.ip ? `(${selectedShard.ip})` : ''}
                </div>
              </div>
              <div className="rounded-md border border-border/70 bg-muted/25 p-2">
                <div className="text-[11px] text-muted-foreground">文档数</div>
                <div className="mt-0.5 font-mono font-semibold">
                  {formatNumber(selectedShard.docs)}
                </div>
              </div>
              <div className="rounded-md border border-border/70 bg-muted/25 p-2">
                <div className="text-[11px] text-muted-foreground">占用大小</div>
                <div className="mt-0.5 font-mono font-semibold">
                  {formatBytes(selectedShard.storeBytes)}
                </div>
              </div>
              <div className="rounded-md border border-border/70 bg-muted/25 p-2">
                <div className="text-[11px] text-muted-foreground">未分配原因</div>
                <div className="mt-0.5 font-mono font-semibold">
                  {selectedShard.unassignedReason || '-'}
                </div>
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2">
              {selectedShard.state !== 'STARTED' ? (
                <Button
                  type="button"
                  size="sm"
                  className="h-8 text-xs"
                  disabled={explainLoading}
                  onClick={() => void runAllocationExplain(selectedShard)}
                >
                  {explainLoading ? (
                    <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Stethoscope className="mr-1.5 h-3.5 w-3.5" />
                  )}
                  诊断未分配原因 (_cluster/allocation/explain)
                </Button>
              ) : (
                <span className="text-[11px] text-muted-foreground">当前分片运行正常 (STARTED)</span>
              )}
              {onOpenInDevTool && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-8 text-xs"
                  onClick={() => {
                    const s = selectedShard;
                    setSelectedShard(null);
                    onOpenInDevTool(
                      s.state !== 'STARTED'
                        ? `POST /_cluster/allocation/explain\n${JSON.stringify(
                            {
                              index: s.index,
                              shard: Number.parseInt(s.shard, 10) || 0,
                              primary: s.prirep === 'p',
                            },
                            null,
                            2,
                          )}`
                        : `GET /_cat/shards/${s.index}?v`,
                    );
                  }}
                >
                  <Terminal className="mr-1.5 h-3.5 w-3.5" />
                  在 DevTool 中打开
                </Button>
              )}
            </div>

            {explainResp && (
              <div className="space-y-1.5">
                <div className="font-semibold">Allocation Explain 诊断结果</div>
                {explainResp.bodyJson ? (
                  <EsJsonViewer
                    value={explainResp.bodyJson}
                    onNotify={onNotify}
                    contentClassName="max-h-72"
                  />
                ) : (
                  <pre className="max-h-72 overflow-auto rounded border border-border bg-muted/35 p-2.5 font-mono text-xs">
                    {explainResp.bodyText}
                  </pre>
                )}
              </div>
            )}
          </div>
        )}
      </Dialog>
    </div>
  );
}
