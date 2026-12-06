import * as React from 'react';
import {
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  Database,
  Eye,
  FolderOpen,
  Layers,
  Loader2,
  Lock,
  Plus,
  RefreshCw,
  Search,
  Tag,
  Terminal,
  Trash2,
  Wrench,
  ChevronDown,
  ChevronRight,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type EsIndexDetail,
  type EsIndexSummary,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { EsJsonViewer } from './EsJsonViewer';
import {
  formatBytes,
  formatNumber,
  groupIndices,
  healthBadgeClass,
  healthDotClass,
} from './types';

interface EsIndicesPaneProps {
  assetId: string;
  accessKey: string;
  indices: EsIndexSummary[];
  loading: boolean;
  readOnly: boolean;
  onRefresh: () => void;
  onBrowseIndex: (index: string) => void;
  onOpenInDevTool?: (requestText: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

interface FieldDraft {
  name: string;
  type: string;
  analyzer: string;
}

type HealthFilter = 'all' | 'green' | 'yellow' | 'red';
type SortKey = 'index' | 'health' | 'shards' | 'docs' | 'size';
type SortDir = 'asc' | 'desc';

const ES_FIELD_TYPES = [
  'keyword',
  'text',
  'long',
  'integer',
  'double',
  'float',
  'boolean',
  'date',
  'ip',
  'object',
  'nested',
];

const CREATE_PRESETS: {
  label: string;
  shards: string;
  replicas: string;
  fields: FieldDraft[];
}[] = [
  {
    label: '日志索引',
    shards: '3',
    replicas: '1',
    fields: [
      { name: '@timestamp', type: 'date', analyzer: '' },
      { name: 'level', type: 'keyword', analyzer: '' },
      { name: 'service', type: 'keyword', analyzer: '' },
      { name: 'trace_id', type: 'keyword', analyzer: '' },
      { name: 'message', type: 'text', analyzer: 'standard' },
    ],
  },
  {
    label: '业务实体',
    shards: '1',
    replicas: '1',
    fields: [
      { name: 'id', type: 'keyword', analyzer: '' },
      { name: 'status', type: 'keyword', analyzer: '' },
      { name: 'title', type: 'text', analyzer: 'standard' },
      { name: 'amount', type: 'double', analyzer: '' },
      { name: 'created_at', type: 'date', analyzer: '' },
    ],
  },
  {
    label: '空白模板',
    shards: '1',
    replicas: '1',
    fields: [],
  },
];

function healthRank(h: string): number {
  const low = (h || '').toLowerCase();
  if (low === 'red') return 3;
  if (low === 'yellow') return 2;
  if (low === 'green') return 1;
  return 0;
}

function compareIndexItems(a: EsIndexSummary, b: EsIndexSummary, key: SortKey, dir: SortDir): number {
  let cmp = 0;
  switch (key) {
    case 'index':
      cmp = a.index.localeCompare(b.index);
      break;
    case 'health':
      cmp = healthRank(a.health) - healthRank(b.health) || a.index.localeCompare(b.index);
      break;
    case 'shards':
      cmp = a.pri - b.pri || a.rep - b.rep || a.index.localeCompare(b.index);
      break;
    case 'docs':
      cmp = a.docsCount - b.docsCount || a.index.localeCompare(b.index);
      break;
    case 'size':
      cmp = a.storeSizeBytes - b.storeSizeBytes || a.index.localeCompare(b.index);
      break;
  }
  return dir === 'asc' ? cmp : -cmp;
}

function getNum(obj: Record<string, unknown> | undefined, key: string): number | undefined {
  if (!obj) return undefined;
  const v = obj[key];
  return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
}

export function EsIndicesPane({
  assetId,
  accessKey,
  indices,
  loading,
  readOnly,
  onRefresh,
  onBrowseIndex,
  onOpenInDevTool,
  onNotify,
}: EsIndicesPaneProps) {
  const [query, setQuery] = React.useState('');
  const [hideSystem, setHideSystem] = React.useState(true);
  const [healthFilter, setHealthFilter] = React.useState<HealthFilter>('all');
  const [groupView, setGroupView] = React.useState(true);
  const [expandedGroups, setExpandedGroups] = React.useState<Record<string, boolean>>({});
  const [sortKey, setSortKey] = React.useState<SortKey>('index');
  const [sortDir, setSortDir] = React.useState<SortDir>('asc');
  const [busyAction, setBusyAction] = React.useState<string | null>(null);

  // Detail modal
  const [detailTarget, setDetailTarget] = React.useState<string | null>(null);
  const [detailData, setDetailData] = React.useState<EsIndexDetail | null>(null);
  const [detailTab, setDetailTab] = React.useState<'mappings' | 'settings' | 'stats' | 'ops'>('mappings');
  const [loadingDetail, setLoadingDetail] = React.useState(false);

  // Online mapping append state
  const [appendMapMode, setAppendMapMode] = React.useState<'visual' | 'json'>('visual');
  const [mapFieldName, setMapFieldName] = React.useState('');
  const [mapFieldType, setMapFieldType] = React.useState('keyword');
  const [mapFieldAnalyzer, setMapFieldAnalyzer] = React.useState('');
  const [mapRawJson, setMapRawJson] = React.useState('{\n  "properties": {\n    "new_field": { "type": "keyword" }\n  }\n}');
  const [savingMap, setSavingMap] = React.useState(false);

  // Online dynamic settings edit state
  const [settingsMode, setSettingsMode] = React.useState<'visual' | 'json'>('visual');
  const [editReplicas, setEditReplicas] = React.useState('1');
  const [editRefreshInterval, setEditRefreshInterval] = React.useState('');
  const [settingsRawJson, setSettingsRawJson] = React.useState(
    '{\n  "index": {\n    "number_of_replicas": 1\n  }\n}',
  );
  const [savingSettings, setSavingSettings] = React.useState(false);

  // Alias modal
  const [aliasTarget, setAliasTarget] = React.useState<EsIndexSummary | null>(null);
  const [newAliasName, setNewAliasName] = React.useState('');
  const [aliasBusy, setAliasBusy] = React.useState(false);

  // Safe action confirm modal (close / forcemerge)
  const [actionConfirm, setActionConfirm] = React.useState<{
    index: string;
    action: 'close' | 'forcemerge';
    docsCount?: number;
  } | null>(null);

  // Delete confirm modal
  const [deleteTarget, setDeleteTarget] = React.useState<EsIndexSummary | null>(null);
  const [deleteConfirmText, setDeleteConfirmText] = React.useState('');

  // Create index modal
  const [createOpen, setCreateOpen] = React.useState(false);
  const [createMode, setCreateMode] = React.useState<'visual' | 'json'>('visual');
  const [newIndexName, setNewIndexName] = React.useState('');
  const [initialAlias, setInitialAlias] = React.useState('');
  const [shardsCount, setShardsCount] = React.useState('1');
  const [replicasCount, setReplicasCount] = React.useState('1');
  const [fieldDrafts, setFieldDrafts] = React.useState<FieldDraft[]>(CREATE_PRESETS[1].fields);
  const [rawCreateJson, setRawCreateJson] = React.useState(
    '{\n  "settings": {\n    "number_of_shards": 1,\n    "number_of_replicas": 1\n  },\n  "mappings": {\n    "properties": {}\n  }\n}',
  );

  const visibleBase = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return indices.filter((item) => {
      if (hideSystem && item.isSystem) return false;
      if (!q) return true;
      return (
        item.index.toLowerCase().includes(q) ||
        item.aliases.some((a) => a.toLowerCase().includes(q))
      );
    });
  }, [indices, hideSystem, query]);

  const healthCounts = React.useMemo(() => {
    let green = 0;
    let yellow = 0;
    let red = 0;
    for (const item of visibleBase) {
      const h = item.health.toLowerCase();
      if (h === 'green') green += 1;
      else if (h === 'yellow') yellow += 1;
      else if (h === 'red') red += 1;
    }
    return { all: visibleBase.length, green, yellow, red };
  }, [visibleBase]);

  const filteredAndSorted = React.useMemo(() => {
    const list =
      healthFilter === 'all'
        ? visibleBase
        : visibleBase.filter((item) => item.health.toLowerCase() === healthFilter);
    return [...list].sort((a, b) => compareIndexItems(a, b, sortKey, sortDir));
  }, [visibleBase, healthFilter, sortKey, sortDir]);

  const groups = React.useMemo(() => {
    const rawGroups = groupIndices(filteredAndSorted);
    const mult = sortDir === 'asc' ? 1 : -1;
    const sortedGroups = rawGroups.map((g) => ({
      ...g,
      indices: [...g.indices].sort((a, b) => compareIndexItems(a, b, sortKey, sortDir)),
    }));
    sortedGroups.sort((a, b) => {
      switch (sortKey) {
        case 'index':
          return mult * a.label.localeCompare(b.label);
        case 'health':
          return mult * (healthRank(a.worstHealth) - healthRank(b.worstHealth));
        case 'docs':
          return mult * (a.totalDocs - b.totalDocs);
        case 'size':
          return mult * (a.totalBytes - b.totalBytes);
        case 'shards':
          return (
            mult *
            ((a.indices[0]?.pri ?? 0) - (b.indices[0]?.pri ?? 0) ||
              a.label.localeCompare(b.label))
          );
      }
    });
    return sortedGroups;
  }, [filteredAndSorted, sortKey, sortDir]);

  const stats = React.useMemo(() => {
    let docs = 0;
    let bytes = 0;
    let green = 0;
    let yellow = 0;
    let red = 0;
    for (const item of filteredAndSorted) {
      docs += item.docsCount;
      bytes += item.storeSizeBytes;
      const h = item.health.toLowerCase();
      if (h === 'green') green += 1;
      else if (h === 'yellow') yellow += 1;
      else if (h === 'red') red += 1;
    }
    return { docs, bytes, green, yellow, red };
  }, [filteredAndSorted]);

  const visualCreatePayload = React.useMemo(() => {
    const properties: Record<string, Record<string, unknown>> = {};
    for (const f of fieldDrafts) {
      const name = f.name.trim();
      if (!name) continue;
      const spec: Record<string, unknown> = { type: f.type };
      if (f.type === 'text' && f.analyzer.trim()) {
        spec.analyzer = f.analyzer.trim();
      }
      properties[name] = spec;
    }
    const payload: {
      settings: Record<string, unknown>;
      mappings: Record<string, unknown>;
      aliases?: Record<string, unknown>;
    } = {
      settings: {
        number_of_shards: Math.max(1, Number.parseInt(shardsCount, 10) || 1),
        number_of_replicas: Math.max(0, Number.parseInt(replicasCount, 10) || 0),
      },
      mappings: { properties },
    };
    const aliasTrim = initialAlias.trim();
    if (aliasTrim) {
      payload.aliases = { [aliasTrim]: {} };
    }
    return payload;
  }, [fieldDrafts, shardsCount, replicasCount, initialAlias]);

  function toggleSort(key: SortKey) {
    if (sortKey === key) {
      setSortDir((d) => (d === 'asc' ? 'desc' : 'asc'));
    } else {
      setSortKey(key);
      setSortDir(key === 'index' ? 'asc' : 'desc');
    }
  }

  function SortHeaderIcon({ col }: { col: SortKey }) {
    if (sortKey !== col) return <ArrowUpDown className="ml-1 inline h-3 w-3 opacity-45" />;
    return sortDir === 'asc' ? (
      <ArrowUp className="ml-1 inline h-3 w-3 text-primary" />
    ) : (
      <ArrowDown className="ml-1 inline h-3 w-3 text-primary" />
    );
  }

  function hydrateDetailEditors(d: EsIndexDetail) {
    const idxSettings = (d.settings?.index ?? {}) as Record<string, unknown>;
    const rep = idxSettings.number_of_replicas;
    setEditReplicas(rep !== undefined && rep !== null ? String(rep) : '1');
    const ri = idxSettings.refresh_interval;
    setEditRefreshInterval(typeof ri === 'string' ? ri : '');
    setSettingsRawJson(
      JSON.stringify(
        {
          index: {
            number_of_replicas: rep !== undefined ? Number(rep) || 1 : 1,
            ...(typeof ri === 'string' ? { refresh_interval: ri } : {}),
          },
        },
        null,
        2,
      ),
    );
  }

  async function openDetail(index: string, preserveTab = false) {
    setDetailTarget(index);
    if (!preserveTab) {
      setDetailTab('mappings');
      setDetailData(null);
    }
    setLoadingDetail(true);
    try {
      const d = await opsApi.esGetIndexDetail(accessKey, assetId, index);
      setDetailData(d);
      hydrateDetailEditors(d);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setLoadingDetail(false);
    }
  }

  async function runIndexAction(
    index: string,
    action: 'open' | 'close' | 'refresh' | 'flush' | 'forcemerge',
  ) {
    if (readOnly) {
      onNotify('当前处于只读保护模式', 'error');
      return;
    }
    setBusyAction(`${index}:${action}`);
    try {
      await opsApi.esIndexAction(accessKey, assetId, index, action);
      onNotify(`索引 ${index} 已执行 ${action}`);
      setActionConfirm(null);
      onRefresh();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setBusyAction(null);
    }
  }

  async function handleAppendMapping(e: React.FormEvent) {
    e.preventDefault();
    if (!detailTarget || readOnly) return;
    setSavingMap(true);
    try {
      let body: Record<string, unknown>;
      if (appendMapMode === 'json') {
        body = JSON.parse(mapRawJson) as Record<string, unknown>;
      } else {
        const fname = mapFieldName.trim();
        if (!fname) {
          onNotify('请输入字段名称', 'error');
          setSavingMap(false);
          return;
        }
        const spec: Record<string, unknown> = { type: mapFieldType };
        if (mapFieldType === 'text' && mapFieldAnalyzer.trim()) {
          spec.analyzer = mapFieldAnalyzer.trim();
        }
        body = { properties: { [fname]: spec } };
      }
      await opsApi.esUpdateMapping(accessKey, assetId, detailTarget, body);
      onNotify(`索引 ${detailTarget} Mapping 更新成功`);
      setMapFieldName('');
      await openDetail(detailTarget, true);
      onRefresh();
    } catch (err) {
      onNotify(
        err instanceof SyntaxError ? `JSON 格式错误: ${err.message}` : formatOpsError(err),
        'error',
      );
    } finally {
      setSavingMap(false);
    }
  }

  async function handleSaveDynamicSettings(e: React.FormEvent) {
    e.preventDefault();
    if (!detailTarget || readOnly) return;
    setSavingSettings(true);
    try {
      let body: Record<string, unknown>;
      if (settingsMode === 'json') {
        body = JSON.parse(settingsRawJson) as Record<string, unknown>;
      } else {
        const indexPatch: Record<string, unknown> = {};
        const rep = Number.parseInt(editReplicas, 10);
        if (Number.isFinite(rep) && rep >= 0) {
          indexPatch.number_of_replicas = rep;
        }
        if (editRefreshInterval.trim()) {
          indexPatch.refresh_interval = editRefreshInterval.trim();
        }
        if (Object.keys(indexPatch).length === 0) {
          onNotify('请填写至少一项设置', 'error');
          setSavingSettings(false);
          return;
        }
        body = { index: indexPatch };
      }
      await opsApi.esUpdateSettings(accessKey, assetId, detailTarget, body);
      onNotify(`索引 ${detailTarget} 动态设置已更新`);
      await openDetail(detailTarget, true);
      onRefresh();
    } catch (err) {
      onNotify(
        err instanceof SyntaxError ? `JSON 格式错误: ${err.message}` : formatOpsError(err),
        'error',
      );
    } finally {
      setSavingSettings(false);
    }
  }

  async function handleAddAlias(e: React.FormEvent) {
    e.preventDefault();
    if (!aliasTarget || readOnly) return;
    const alias = newAliasName.trim();
    if (!alias) return;
    setAliasBusy(true);
    try {
      await opsApi.esManageAliases(accessKey, assetId, {
        actions: [{ add: { index: aliasTarget.index, alias } }],
      });
      setAliasTarget({
        ...aliasTarget,
        aliases: Array.from(new Set([...aliasTarget.aliases, alias])).sort(),
      });
      setNewAliasName('');
      onNotify(`已添加别名 ${alias}`);
      onRefresh();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setAliasBusy(false);
    }
  }

  async function handleRemoveAlias(alias: string) {
    if (!aliasTarget || readOnly) return;
    setAliasBusy(true);
    try {
      await opsApi.esManageAliases(accessKey, assetId, {
        actions: [{ remove: { index: aliasTarget.index, alias } }],
      });
      setAliasTarget({
        ...aliasTarget,
        aliases: aliasTarget.aliases.filter((a) => a !== alias),
      });
      onNotify(`已移除别名 ${alias}`);
      onRefresh();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setAliasBusy(false);
    }
  }

  async function handleCreateIndex(e: React.FormEvent) {
    e.preventDefault();
    if (readOnly) return;
    const name = newIndexName.trim();
    if (!name) {
      onNotify('请输入索引名称', 'error');
      return;
    }
    setBusyAction('create-index');
    try {
      if (createMode === 'json') {
        const parsed = JSON.parse(rawCreateJson) as Record<string, unknown>;
        await opsApi.esCreateIndex(accessKey, assetId, { index: name, body: parsed });
      } else {
        await opsApi.esCreateIndex(accessKey, assetId, {
          index: name,
          settings: visualCreatePayload.settings,
          mappings: visualCreatePayload.mappings,
          aliases: visualCreatePayload.aliases,
        });
      }
      onNotify(`索引 ${name} 创建成功`);
      setCreateOpen(false);
      setNewIndexName('');
      setInitialAlias('');
      onRefresh();
    } catch (err) {
      onNotify(err instanceof SyntaxError ? `JSON 格式错误: ${err.message}` : formatOpsError(err), 'error');
    } finally {
      setBusyAction(null);
    }
  }

  async function handleDeleteIndex() {
    if (!deleteTarget || readOnly) return;
    if (deleteConfirmText.trim() !== deleteTarget.index) return;
    setBusyAction(`delete:${deleteTarget.index}`);
    try {
      await opsApi.esDeleteIndex(accessKey, assetId, deleteTarget.index);
      onNotify(`索引 ${deleteTarget.index} 已删除`);
      setDeleteTarget(null);
      setDeleteConfirmText('');
      onRefresh();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setBusyAction(null);
    }
  }

  const openDevToolForIndex = (indexName: string) => {
    onOpenInDevTool?.(
      `POST /${indexName}/_search\n{\n  "size": 20,\n  "query": {\n    "match_all": {}\n  }\n}`,
    );
  };

  const detailIndexSummary = React.useMemo(
    () => (detailTarget ? indices.find((i) => i.index === detailTarget) ?? null : null),
    [detailTarget, indices],
  );

  const detailStatCards = React.useMemo(() => {
    if (!detailData?.stats || !detailTarget) return null;
    const raw = detailData.stats as Record<string, unknown>;
    const indicesObj = raw.indices as Record<string, unknown> | undefined;
    const idxEntry = (indicesObj?.[detailTarget] ?? raw._all ?? raw) as
      | Record<string, unknown>
      | undefined;
    const total = (idxEntry?.total ?? idxEntry) as Record<string, unknown> | undefined;
    if (!total || typeof total !== 'object') return null;

    const docs = total.docs as Record<string, unknown> | undefined;
    const store = total.store as Record<string, unknown> | undefined;
    const search = total.search as Record<string, unknown> | undefined;
    const indexing = total.indexing as Record<string, unknown> | undefined;
    return {
      docsCount: getNum(docs, 'count'),
      docsDeleted: getNum(docs, 'deleted'),
      storeBytes: getNum(store, 'size_in_bytes'),
      queryTotal: getNum(search, 'query_total'),
      queryTimeMs: getNum(search, 'query_time_in_millis'),
      indexTotal: getNum(indexing, 'index_total'),
      indexTimeMs: getNum(indexing, 'index_time_in_millis'),
    };
  }, [detailData, detailTarget]);

  const renderIndexRow = (item: EsIndexSummary, indented = false) => {
    const isClosed = item.status.toLowerCase() === 'close';
    return (
      <tr
        key={item.index}
        className="border-b border-border/50 text-xs transition-colors hover:bg-muted/35"
      >
        <td className={cn('px-3 py-2 font-mono font-medium', indented && 'pl-8')}>
          <div className="flex flex-wrap items-center gap-1.5">
            <span className={cn('h-2 w-2 shrink-0 rounded-full', healthDotClass(item.health))} />
            <button
              type="button"
              onClick={() => onBrowseIndex(item.index)}
              className="text-left text-foreground hover:text-primary hover:underline"
              title="点击浏览索引文档"
            >
              {item.index}
            </button>
            {isClosed && (
              <Badge variant="outline" className="h-4 px-1 text-[10px] text-amber-600">
                closed
              </Badge>
            )}
            {item.aliases.map((a) => (
              <Badge
                key={a}
                variant="outline"
                className="h-4 border-teal-500/30 bg-teal-500/10 px-1.5 text-[10px] text-teal-600 dark:text-teal-300"
              >
                {a}
              </Badge>
            ))}
          </div>
        </td>
        <td className="px-2.5 py-2">
          <Badge variant="outline" className={cn('h-5 px-1.5 text-[10px]', healthBadgeClass(item.health))}>
            {item.health || '-'}
          </Badge>
        </td>
        <td className="px-2.5 py-2 font-mono text-muted-foreground">
          {item.pri} / {item.rep}
        </td>
        <td className="px-2.5 py-2 text-right font-mono">{formatNumber(item.docsCount)}</td>
        <td className="px-2.5 py-2 text-right font-mono text-muted-foreground">
          {formatBytes(item.storeSizeBytes)}
        </td>
        <td className="px-3 py-2 text-right">
          <div className="inline-flex flex-wrap items-center justify-end gap-1">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              onClick={() => onBrowseIndex(item.index)}
              title="浏览数据"
            >
              <FolderOpen className="h-3 w-3" />
              浏览
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              onClick={() => void openDetail(item.index)}
              title="查看或编辑 Mapping / Settings / Stats"
            >
              <Eye className="h-3 w-3" />
              结构
            </Button>
            {onOpenInDevTool && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-2 text-[11px]"
                onClick={() => openDevToolForIndex(item.index)}
                title="在 DevTool 中查询"
              >
                <Terminal className="h-3 w-3" />
              </Button>
            )}
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              disabled={readOnly}
              onClick={() => {
                setAliasTarget(item);
                setNewAliasName('');
              }}
              title="别名管理"
            >
              <Tag className="h-3 w-3" />
              别名
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              disabled={readOnly || busyAction !== null}
              onClick={() => void runIndexAction(item.index, 'refresh')}
              title="Refresh 刷新分片"
            >
              刷新
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              disabled={readOnly || busyAction !== null}
              onClick={() =>
                isClosed
                  ? void runIndexAction(item.index, 'open')
                  : setActionConfirm({
                      index: item.index,
                      action: 'close',
                      docsCount: item.docsCount,
                    })
              }
            >
              {isClosed ? '打开' : '关闭'}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-1.5 text-[11px] text-destructive hover:bg-destructive/10 hover:text-destructive"
              disabled={readOnly || busyAction !== null}
              onClick={() => {
                setDeleteTarget(item);
                setDeleteConfirmText('');
              }}
              title="删除索引"
            >
              <Trash2 className="h-3 w-3" />
            </Button>
          </div>
        </td>
      </tr>
    );
  };

  return (
    <div className="flex h-full w-full flex-col gap-3 p-4">
      {/* Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <div className="relative w-60">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-muted-foreground" />
            <Input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="搜索索引名或别名…"
              className="h-8 pl-8 text-xs"
            />
          </div>

          {/* Health Filter Pills */}
          <div className="flex items-center rounded-md border border-border/70 bg-muted/25 p-0.5 text-[11px]">
            {(
              [
                { id: 'all', label: `全部 ${healthCounts.all}` },
                { id: 'green', label: `Green ${healthCounts.green}` },
                { id: 'yellow', label: `Yellow ${healthCounts.yellow}` },
                { id: 'red', label: `Red ${healthCounts.red}` },
              ] as const
            ).map((pill) => (
              <button
                key={pill.id}
                type="button"
                onClick={() => setHealthFilter(pill.id)}
                className={cn(
                  'rounded px-2 py-1 transition-colors',
                  healthFilter === pill.id
                    ? 'bg-background font-medium text-foreground shadow-sm'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {pill.label}
              </button>
            ))}
          </div>

          <label className="flex cursor-pointer items-center gap-1.5 rounded-md border border-border/70 bg-muted/30 px-2.5 py-1 text-xs text-muted-foreground hover:text-foreground">
            <input
              type="checkbox"
              checked={hideSystem}
              onChange={(e) => setHideSystem(e.target.checked)}
              className="h-3.5 w-3.5 accent-primary"
            />
            隐藏系统索引 (.*)
          </label>
          <Button
            type="button"
            size="sm"
            variant={groupView ? 'secondary' : 'outline'}
            className="h-8 text-xs"
            onClick={() => setGroupView((v) => !v)}
          >
            <Layers className="h-3.5 w-3.5" />
            {groupView ? '智能分组视图' : '平铺视图'}
          </Button>
        </div>

        <div className="flex items-center gap-2">
          <Button type="button" size="sm" variant="outline" className="h-8 text-xs" onClick={onRefresh}>
            {loading ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <RefreshCw className="h-3.5 w-3.5" />}
            刷新
          </Button>
          <Button
            type="button"
            size="sm"
            className="h-8 text-xs"
            disabled={readOnly}
            onClick={() => setCreateOpen(true)}
          >
            {readOnly ? <Lock className="h-3.5 w-3.5" /> : <Plus className="h-3.5 w-3.5" />}
            新建索引
          </Button>
        </div>
      </div>

      {/* KPI summary */}
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <div className="rounded-lg border border-border/70 bg-card px-3 py-2">
          <div className="text-[11px] text-muted-foreground">可见索引数</div>
          <div className="mt-0.5 text-base font-semibold">{formatNumber(filteredAndSorted.length)}</div>
        </div>
        <div className="rounded-lg border border-border/70 bg-card px-3 py-2">
          <div className="text-[11px] text-muted-foreground">文档总数</div>
          <div className="mt-0.5 font-mono text-base font-semibold">{formatNumber(stats.docs)}</div>
        </div>
        <div className="rounded-lg border border-border/70 bg-card px-3 py-2">
          <div className="text-[11px] text-muted-foreground">存储占用</div>
          <div className="mt-0.5 font-mono text-base font-semibold">{formatBytes(stats.bytes)}</div>
        </div>
        <div className="rounded-lg border border-border/70 bg-card px-3 py-2">
          <div className="text-[11px] text-muted-foreground">健康分布 (G / Y / R)</div>
          <div className="mt-0.5 flex items-center gap-2 font-mono text-sm font-semibold">
            <span className="text-emerald-600 dark:text-emerald-400">{stats.green}</span>
            <span className="text-muted-foreground">/</span>
            <span className="text-amber-600 dark:text-amber-400">{stats.yellow}</span>
            <span className="text-muted-foreground">/</span>
            <span className="text-rose-600 dark:text-rose-400">{stats.red}</span>
          </div>
        </div>
      </div>

      {/* Indices Table */}
      <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-border/75 bg-card">
        {filteredAndSorted.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
            <Database className="h-8 w-8 opacity-40" />
            <span>{loading ? '正在加载索引列表…' : '没有匹配的索引'}</span>
          </div>
        ) : (
          <table className="w-full border-collapse text-left">
            <thead className="sticky top-0 z-10 border-b border-border/80 bg-muted/85 text-[11px] font-medium text-muted-foreground backdrop-blur">
              <tr>
                <th className="px-3 py-2">
                  <button
                    type="button"
                    onClick={() => toggleSort('index')}
                    className="inline-flex items-center hover:text-foreground"
                  >
                    索引 / 别名
                    <SortHeaderIcon col="index" />
                  </button>
                </th>
                <th className="px-2.5 py-2">
                  <button
                    type="button"
                    onClick={() => toggleSort('health')}
                    className="inline-flex items-center hover:text-foreground"
                  >
                    健康
                    <SortHeaderIcon col="health" />
                  </button>
                </th>
                <th className="px-2.5 py-2">
                  <button
                    type="button"
                    onClick={() => toggleSort('shards')}
                    className="inline-flex items-center hover:text-foreground"
                  >
                    主 / 副分片
                    <SortHeaderIcon col="shards" />
                  </button>
                </th>
                <th className="px-2.5 py-2 text-right">
                  <button
                    type="button"
                    onClick={() => toggleSort('docs')}
                    className="inline-flex items-center justify-end hover:text-foreground"
                  >
                    文档数
                    <SortHeaderIcon col="docs" />
                  </button>
                </th>
                <th className="px-2.5 py-2 text-right">
                  <button
                    type="button"
                    onClick={() => toggleSort('size')}
                    className="inline-flex items-center justify-end hover:text-foreground"
                  >
                    存储大小
                    <SortHeaderIcon col="size" />
                  </button>
                </th>
                <th className="px-3 py-2 text-right">操作</th>
              </tr>
            </thead>
            <tbody>
              {!groupView
                ? filteredAndSorted.map((item) => renderIndexRow(item, false))
                : groups.map((grp) => {
                    if (grp.indices.length === 1) {
                      return renderIndexRow(grp.indices[0], false);
                    }
                    const expanded = expandedGroups[grp.key] ?? true;
                    return (
                      <React.Fragment key={grp.key}>
                        <tr
                          className="cursor-pointer border-b border-border/60 bg-muted/35 text-xs font-medium hover:bg-muted/55"
                          onClick={() =>
                            setExpandedGroups((prev) => ({
                              ...prev,
                              [grp.key]: !expanded,
                            }))
                          }
                        >
                          <td className="px-3 py-2 font-mono">
                            <div className="flex items-center gap-1.5">
                              {expanded ? (
                                <ChevronDown className="h-3.5 w-3.5 text-muted-foreground" />
                              ) : (
                                <ChevronRight className="h-3.5 w-3.5 text-muted-foreground" />
                              )}
                              <span
                                className={cn('h-2 w-2 rounded-full', healthDotClass(grp.worstHealth))}
                              />
                              <span>{grp.label}</span>
                              <Badge variant="outline" className="h-4 px-1.5 text-[10px]">
                                {grp.indices.length} 个索引
                              </Badge>
                            </div>
                          </td>
                          <td className="px-2.5 py-2">
                            <Badge
                              variant="outline"
                              className={cn('h-5 px-1.5 text-[10px]', healthBadgeClass(grp.worstHealth))}
                            >
                              {grp.worstHealth}
                            </Badge>
                          </td>
                          <td className="px-2.5 py-2 text-muted-foreground">-</td>
                          <td className="px-2.5 py-2 text-right font-mono">
                            {formatNumber(grp.totalDocs)}
                          </td>
                          <td className="px-2.5 py-2 text-right font-mono text-muted-foreground">
                            {formatBytes(grp.totalBytes)}
                          </td>
                          <td className="px-3 py-2 text-right text-[11px] text-muted-foreground">
                            点击{expanded ? '收起' : '展开'}
                          </td>
                        </tr>
                        {expanded && grp.indices.map((item) => renderIndexRow(item, true))}
                      </React.Fragment>
                    );
                  })}
            </tbody>
          </table>
        )}
      </div>

      {/* Index Structure & Online Config Modal */}
      <Dialog
        open={detailTarget !== null}
        onOpenChange={(v) => !v && setDetailTarget(null)}
        title={`索引结构与配置 · ${detailTarget ?? ''}`}
        className="max-w-4xl"
      >
        <div className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 pb-2">
            <div className="flex items-center gap-1">
              {(
                [
                  { id: 'mappings', label: 'Mappings' },
                  { id: 'settings', label: 'Settings' },
                  { id: 'stats', label: 'Stats' },
                  { id: 'ops', label: '维护操作' },
                ] as const
              ).map((t) => (
                <Button
                  key={t.id}
                  type="button"
                  size="sm"
                  variant={detailTab === t.id ? 'secondary' : 'ghost'}
                  className="h-7 text-xs"
                  onClick={() => setDetailTab(t.id)}
                >
                  {t.label}
                </Button>
              ))}
            </div>
            {detailTarget && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                onClick={() => void openDetail(detailTarget, true)}
                disabled={loadingDetail}
              >
                <RefreshCw className={cn('h-3 w-3', loadingDetail && 'animate-spin')} />
                刷新详情
              </Button>
            )}
          </div>

          {loadingDetail && !detailData ? (
            <div className="flex items-center justify-center py-10 text-xs text-muted-foreground">
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              正在加载索引详情…
            </div>
          ) : detailTab === 'mappings' ? (
            <div className="space-y-3">
              <EsJsonViewer
                value={detailData?.mappings ?? {}}
                onNotify={onNotify}
                contentClassName="max-h-[38vh]"
              />
              {!readOnly && (
                <details className="rounded-lg border border-border/75 bg-muted/20 p-3 text-xs">
                  <summary className="flex cursor-pointer items-center justify-between font-medium">
                    <span>在线追加 Mapping 字段（PUT _mapping）</span>
                    <span className="text-[11px] text-muted-foreground">仅支持新增字段或扩展属性</span>
                  </summary>
                  <form onSubmit={(e) => void handleAppendMapping(e)} className="mt-3 space-y-2.5">
                    <div className="flex items-center gap-1.5">
                      <Button
                        type="button"
                        size="sm"
                        variant={appendMapMode === 'visual' ? 'secondary' : 'outline'}
                        className="h-6 px-2 text-[11px]"
                        onClick={() => setAppendMapMode('visual')}
                      >
                        单字段向导
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant={appendMapMode === 'json' ? 'secondary' : 'outline'}
                        className="h-6 px-2 text-[11px]"
                        onClick={() => setAppendMapMode('json')}
                      >
                        JSON 编辑
                      </Button>
                    </div>
                    {appendMapMode === 'visual' ? (
                      <div className="grid grid-cols-12 gap-2">
                        <Input
                          value={mapFieldName}
                          onChange={(e) => setMapFieldName(e.target.value)}
                          placeholder="字段名 (如 trace_id)"
                          className="col-span-5 h-8 font-mono text-xs"
                        />
                        <Select
                          value={mapFieldType}
                          onChange={(e) => setMapFieldType(e.target.value)}
                          className="col-span-3 h-8 text-xs"
                        >
                          {ES_FIELD_TYPES.map((t) => (
                            <option key={t} value={t}>
                              {t}
                            </option>
                          ))}
                        </Select>
                        <Input
                          value={mapFieldAnalyzer}
                          disabled={mapFieldType !== 'text'}
                          onChange={(e) => setMapFieldAnalyzer(e.target.value)}
                          placeholder={mapFieldType === 'text' ? '分词器 (可选)' : '-'}
                          className="col-span-4 h-8 font-mono text-xs"
                        />
                      </div>
                    ) : (
                      <textarea
                        value={mapRawJson}
                        onChange={(e) => setMapRawJson(e.target.value)}
                        rows={5}
                        className="w-full rounded-md border border-border/80 bg-background p-2 font-mono text-xs focus:border-primary focus:outline-none"
                      />
                    )}
                    <div className="flex justify-end">
                      <Button type="submit" size="sm" className="h-7 text-xs" disabled={savingMap}>
                        {savingMap && <Loader2 className="mr-1.5 h-3 w-3 animate-spin" />}
                        提交 _mapping
                      </Button>
                    </div>
                  </form>
                </details>
              )}
            </div>
          ) : detailTab === 'settings' ? (
            <div className="space-y-3">
              <EsJsonViewer
                value={detailData?.settings ?? {}}
                onNotify={onNotify}
                contentClassName="max-h-[38vh]"
              />
              {!readOnly && (
                <details className="rounded-lg border border-border/75 bg-muted/20 p-3 text-xs">
                  <summary className="flex cursor-pointer items-center justify-between font-medium">
                    <span>修改动态索引设置（PUT _settings）</span>
                    <span className="text-[11px] text-muted-foreground">支持副本数、刷新间隔等动态参数</span>
                  </summary>
                  <form onSubmit={(e) => void handleSaveDynamicSettings(e)} className="mt-3 space-y-2.5">
                    <div className="flex items-center gap-1.5">
                      <Button
                        type="button"
                        size="sm"
                        variant={settingsMode === 'visual' ? 'secondary' : 'outline'}
                        className="h-6 px-2 text-[11px]"
                        onClick={() => setSettingsMode('visual')}
                      >
                        常用参数
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant={settingsMode === 'json' ? 'secondary' : 'outline'}
                        className="h-6 px-2 text-[11px]"
                        onClick={() => setSettingsMode('json')}
                      >
                        JSON 编辑
                      </Button>
                    </div>
                    {settingsMode === 'visual' ? (
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">index.number_of_replicas</Label>
                          <Input
                            type="number"
                            min={0}
                            value={editReplicas}
                            onChange={(e) => setEditReplicas(e.target.value)}
                            className="h-8 font-mono text-xs"
                          />
                        </div>
                        <div className="space-y-1">
                          <Label className="text-xs">index.refresh_interval (如 1s / 30s / -1)</Label>
                          <Input
                            value={editRefreshInterval}
                            onChange={(e) => setEditRefreshInterval(e.target.value)}
                            placeholder="1s"
                            className="h-8 font-mono text-xs"
                          />
                        </div>
                      </div>
                    ) : (
                      <textarea
                        value={settingsRawJson}
                        onChange={(e) => setSettingsRawJson(e.target.value)}
                        rows={5}
                        className="w-full rounded-md border border-border/80 bg-background p-2 font-mono text-xs focus:border-primary focus:outline-none"
                      />
                    )}
                    <div className="flex justify-end">
                      <Button type="submit" size="sm" className="h-7 text-xs" disabled={savingSettings}>
                        {savingSettings && <Loader2 className="mr-1.5 h-3 w-3 animate-spin" />}
                        更新 _settings
                      </Button>
                    </div>
                  </form>
                </details>
              )}
            </div>
          ) : detailTab === 'stats' ? (
            <div className="space-y-3">
              {detailStatCards && (
                <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                  <div className="rounded-md border border-border/70 bg-muted/25 p-2.5 text-xs">
                    <div className="text-[11px] text-muted-foreground">文档数 / 已标记删除</div>
                    <div className="mt-0.5 font-mono font-semibold">
                      {formatNumber(detailStatCards.docsCount)} /{' '}
                      {formatNumber(detailStatCards.docsDeleted)}
                    </div>
                  </div>
                  <div className="rounded-md border border-border/70 bg-muted/25 p-2.5 text-xs">
                    <div className="text-[11px] text-muted-foreground">索引存储大小</div>
                    <div className="mt-0.5 font-mono font-semibold">
                      {formatBytes(detailStatCards.storeBytes)}
                    </div>
                  </div>
                  <div className="rounded-md border border-border/70 bg-muted/25 p-2.5 text-xs">
                    <div className="text-[11px] text-muted-foreground">检索次数 / 耗时</div>
                    <div className="mt-0.5 font-mono font-semibold">
                      {formatNumber(detailStatCards.queryTotal)} ·{' '}
                      {formatNumber(detailStatCards.queryTimeMs)} ms
                    </div>
                  </div>
                  <div className="rounded-md border border-border/70 bg-muted/25 p-2.5 text-xs">
                    <div className="text-[11px] text-muted-foreground">写入次数 / 耗时</div>
                    <div className="mt-0.5 font-mono font-semibold">
                      {formatNumber(detailStatCards.indexTotal)} ·{' '}
                      {formatNumber(detailStatCards.indexTimeMs)} ms
                    </div>
                  </div>
                </div>
              )}
              <EsJsonViewer
                value={detailData?.stats ?? {}}
                onNotify={onNotify}
                contentClassName="max-h-[38vh]"
              />
            </div>
          ) : (
            <div className="space-y-3 text-xs">
              <div className="grid gap-2.5 sm:grid-cols-2">
                <div className="flex items-center justify-between rounded-lg border border-border/70 bg-muted/20 p-3">
                  <div>
                    <div className="font-medium">Refresh 刷新分片</div>
                    <div className="text-[11px] text-muted-foreground">立即使最近写入的文档可被检索</div>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={readOnly || busyAction !== null || !detailTarget}
                    onClick={() => detailTarget && void runIndexAction(detailTarget, 'refresh')}
                  >
                    执行 Refresh
                  </Button>
                </div>

                <div className="flex items-center justify-between rounded-lg border border-border/70 bg-muted/20 p-3">
                  <div>
                    <div className="font-medium">Flush 落盘提交</div>
                    <div className="text-[11px] text-muted-foreground">同步内存缓冲与 Translog 至磁盘</div>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={readOnly || busyAction !== null || !detailTarget}
                    onClick={() => detailTarget && void runIndexAction(detailTarget, 'flush')}
                  >
                    执行 Flush
                  </Button>
                </div>

                <div className="flex items-center justify-between rounded-lg border border-border/70 bg-muted/20 p-3">
                  <div>
                    <div className="font-medium">ForceMerge 合并段</div>
                    <div className="text-[11px] text-muted-foreground">合并 Lucene 段释放已删空间（高 I/O）</div>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={readOnly || busyAction !== null || !detailTarget}
                    onClick={() =>
                      detailTarget &&
                      setActionConfirm({
                        index: detailTarget,
                        action: 'forcemerge',
                        docsCount: detailIndexSummary?.docsCount,
                      })
                    }
                  >
                    <Wrench className="h-3.5 w-3.5" />
                    ForceMerge
                  </Button>
                </div>

                <div className="flex items-center justify-between rounded-lg border border-border/70 bg-muted/20 p-3">
                  <div>
                    <div className="font-medium">
                      {detailIndexSummary?.status.toLowerCase() === 'close'
                        ? '打开索引 (Open)'
                        : '关闭索引 (Close)'}
                    </div>
                    <div className="text-[11px] text-muted-foreground">
                      关闭后释放堆内存，索引将暂停读写
                    </div>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={readOnly || busyAction !== null || !detailTarget}
                    onClick={() => {
                      if (!detailTarget) return;
                      if (detailIndexSummary?.status.toLowerCase() === 'close') {
                        void runIndexAction(detailTarget, 'open');
                      } else {
                        setActionConfirm({
                          index: detailTarget,
                          action: 'close',
                          docsCount: detailIndexSummary?.docsCount,
                        });
                      }
                    }}
                  >
                    {detailIndexSummary?.status.toLowerCase() === 'close' ? 'Open' : 'Close'}
                  </Button>
                </div>
              </div>

              {onOpenInDevTool && detailTarget && (
                <div className="flex justify-end pt-1">
                  <Button
                    type="button"
                    size="sm"
                    variant="secondary"
                    onClick={() => {
                      const idx = detailTarget;
                      setDetailTarget(null);
                      openDevToolForIndex(idx);
                    }}
                  >
                    <Terminal className="mr-1.5 h-3.5 w-3.5" />
                    在 DevTool 中查询此索引
                  </Button>
                </div>
              )}
            </div>
          )}
        </div>
      </Dialog>

      {/* Safe Confirm Modal for Close / ForceMerge */}
      <Dialog
        open={actionConfirm !== null}
        onOpenChange={(v) => !v && setActionConfirm(null)}
        title={
          actionConfirm?.action === 'close'
            ? `确认关闭索引 · ${actionConfirm?.index ?? ''}`
            : `确认执行 ForceMerge · ${actionConfirm?.index ?? ''}`
        }
      >
        {actionConfirm && (
          <div className="space-y-3 text-xs">
            <div className="flex items-start gap-2 rounded-md border border-amber-500/45 bg-amber-500/12 p-3 text-amber-700 dark:text-amber-300">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
              <span>
                {actionConfirm.action === 'close' ? (
                  <>
                    关闭索引 <code className="font-mono font-semibold">{actionConfirm.index}</code> 后，所有读写与检索请求都会被拒绝，直到重新 Open。
                  </>
                ) : (
                  <>
                    对索引 <code className="font-mono font-semibold">{actionConfirm.index}</code> 执行{' '}
                    <code className="font-mono">_forcemerge</code> 会消耗较高磁盘与 CPU I/O，建议仅用于只读或低峰期索引。
                  </>
                )}
              </span>
            </div>
            <div className="flex justify-end gap-2">
              <Button type="button" size="sm" variant="outline" onClick={() => setActionConfirm(null)}>
                取消
              </Button>
              <Button
                type="button"
                size="sm"
                variant="destructive"
                disabled={busyAction !== null}
                onClick={() => void runIndexAction(actionConfirm.index, actionConfirm.action)}
              >
                {busyAction && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                确认执行
              </Button>
            </div>
          </div>
        )}
      </Dialog>

      {/* Alias Modal */}
      <Dialog
        open={aliasTarget !== null}
        onOpenChange={(v) => !v && setAliasTarget(null)}
        title={`别名管理 · ${aliasTarget?.index ?? ''}`}
      >
        {aliasTarget && (
          <div className="space-y-4">
            <div className="space-y-1.5">
              <Label className="text-xs">现有别名</Label>
              {aliasTarget.aliases.length === 0 ? (
                <div className="text-xs text-muted-foreground">暂无绑定别名</div>
              ) : (
                <div className="flex flex-wrap gap-1.5">
                  {aliasTarget.aliases.map((a) => (
                    <Badge
                      key={a}
                      variant="outline"
                      className="flex items-center gap-1.5 px-2 py-1 text-xs"
                    >
                      <span className="font-mono">{a}</span>
                      <button
                        type="button"
                        disabled={aliasBusy}
                        onClick={() => void handleRemoveAlias(a)}
                        className="text-muted-foreground hover:text-destructive"
                        title="移除别名"
                      >
                        ×
                      </button>
                    </Badge>
                  ))}
                </div>
              )}
            </div>
            <form onSubmit={(e) => void handleAddAlias(e)} className="flex gap-2">
              <Input
                value={newAliasName}
                onChange={(e) => setNewAliasName(e.target.value)}
                placeholder="输入新别名…"
                className="h-8 flex-1 font-mono text-xs"
              />
              <Button type="submit" size="sm" className="h-8 text-xs" disabled={aliasBusy}>
                添加别名
              </Button>
            </form>
          </div>
        )}
      </Dialog>

      {/* Delete Index Confirmation Modal */}
      <Dialog
        open={deleteTarget !== null}
        onOpenChange={(v) => !v && setDeleteTarget(null)}
        title="确认删除索引"
        description="此操作不可逆！请输入完整索引名称以确认删除。"
      >
        {deleteTarget && (
          <div className="space-y-3">
            <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
              即将永久删除索引 <code className="font-mono font-semibold">{deleteTarget.index}</code>
              （文档数：{formatNumber(deleteTarget.docsCount)}）
            </div>
            <Input
              value={deleteConfirmText}
              onChange={(e) => setDeleteConfirmText(e.target.value)}
              placeholder={`输入 ${deleteTarget.index} 确认`}
              className="h-8 font-mono text-xs"
            />
            <div className="flex justify-end gap-2">
              <Button type="button" size="sm" variant="outline" onClick={() => setDeleteTarget(null)}>
                取消
              </Button>
              <Button
                type="button"
                size="sm"
                variant="destructive"
                disabled={deleteConfirmText.trim() !== deleteTarget.index || busyAction !== null}
                onClick={() => void handleDeleteIndex()}
              >
                确认删除
              </Button>
            </div>
          </div>
        )}
      </Dialog>

      {/* Create Index Wizard Modal */}
      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title="新建索引（Visual Wizard）"
        className="max-w-2xl"
      >
        <form onSubmit={(e) => void handleCreateIndex(e)} className="space-y-3.5">
          {/* Quick Presets */}
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border/60 bg-muted/25 px-2.5 py-1.5 text-xs">
            <span className="text-[11px] text-muted-foreground">快速预设模板：</span>
            <div className="flex flex-wrap gap-1.5">
              {CREATE_PRESETS.map((p) => (
                <Button
                  key={p.label}
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 px-2 text-[11px]"
                  onClick={() => {
                    setShardsCount(p.shards);
                    setReplicasCount(p.replicas);
                    setFieldDrafts(p.fields.map((f) => ({ ...f })));
                    setCreateMode('visual');
                  }}
                >
                  {p.label}
                </Button>
              ))}
            </div>
          </div>

          <div className="grid gap-3 sm:grid-cols-3">
            <div className="space-y-1">
              <Label className="text-xs">索引名称 *</Label>
              <Input
                value={newIndexName}
                onChange={(e) => setNewIndexName(e.target.value)}
                placeholder="例如 app-logs-2026"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">初始别名（可选）</Label>
              <Input
                value={initialAlias}
                onChange={(e) => setInitialAlias(e.target.value)}
                placeholder="例如 app-logs-write"
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="flex items-end gap-1">
              <Button
                type="button"
                size="sm"
                variant={createMode === 'visual' ? 'secondary' : 'outline'}
                className="h-8 flex-1 text-xs"
                onClick={() => setCreateMode('visual')}
              >
                可视化向导
              </Button>
              <Button
                type="button"
                size="sm"
                variant={createMode === 'json' ? 'secondary' : 'outline'}
                className="h-8 flex-1 text-xs"
                onClick={() => {
                  setRawCreateJson(JSON.stringify(visualCreatePayload, null, 2));
                  setCreateMode('json');
                }}
              >
                JSON 编辑
              </Button>
            </div>
          </div>

          {createMode === 'visual' ? (
            <>
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <Label className="text-xs">主分片数 (number_of_shards)</Label>
                  <Input
                    type="number"
                    min={1}
                    value={shardsCount}
                    onChange={(e) => setShardsCount(e.target.value)}
                    className="h-8 text-xs"
                  />
                </div>
                <div className="space-y-1">
                  <Label className="text-xs">副本数 (number_of_replicas)</Label>
                  <Input
                    type="number"
                    min={0}
                    value={replicasCount}
                    onChange={(e) => setReplicasCount(e.target.value)}
                    className="h-8 text-xs"
                  />
                </div>
              </div>

              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <Label className="text-xs">Mapping 字段定义</Label>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() =>
                      setFieldDrafts((prev) => [
                        ...prev,
                        { name: '', type: 'keyword', analyzer: '' },
                      ])
                    }
                  >
                    <Plus className="h-3 w-3" />
                    添加字段
                  </Button>
                </div>
                <div className="space-y-1.5">
                  {fieldDrafts.map((f, idx) => (
                    <div key={idx} className="grid grid-cols-12 gap-2">
                      <Input
                        value={f.name}
                        onChange={(e) =>
                          setFieldDrafts((prev) =>
                            prev.map((row, i) => (i === idx ? { ...row, name: e.target.value } : row)),
                          )
                        }
                        placeholder="字段名"
                        className="col-span-5 h-8 font-mono text-xs"
                      />
                      <Select
                        value={f.type}
                        onChange={(e) =>
                          setFieldDrafts((prev) =>
                            prev.map((row, i) => (i === idx ? { ...row, type: e.target.value } : row)),
                          )
                        }
                        className="col-span-3 h-8 text-xs"
                      >
                        {ES_FIELD_TYPES.map((t) => (
                          <option key={t} value={t}>
                            {t}
                          </option>
                        ))}
                      </Select>
                      <Input
                        value={f.analyzer}
                        disabled={f.type !== 'text'}
                        onChange={(e) =>
                          setFieldDrafts((prev) =>
                            prev.map((row, i) =>
                              i === idx ? { ...row, analyzer: e.target.value } : row,
                            ),
                          )
                        }
                        placeholder={f.type === 'text' ? '分词器 (standard)' : '-'}
                        className="col-span-3 h-8 font-mono text-xs"
                      />
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="col-span-1 h-8 px-1 text-destructive"
                        onClick={() =>
                          setFieldDrafts((prev) => prev.filter((_, i) => i !== idx))
                        }
                      >
                        ×
                      </Button>
                    </div>
                  ))}
                </div>
              </div>
              <details className="rounded-md border border-border/60 bg-muted/25 p-2 text-xs">
                <summary className="cursor-pointer font-medium text-muted-foreground">
                  预览生成的创建 JSON
                </summary>
                <pre className="mt-2 max-h-40 overflow-auto font-mono text-[11px]">
                  {JSON.stringify(visualCreatePayload, null, 2)}
                </pre>
              </details>
            </>
          ) : (
            <div className="space-y-1">
              <Label className="text-xs">自定义 Settings & Mappings JSON</Label>
              <textarea
                value={rawCreateJson}
                onChange={(e) => setRawCreateJson(e.target.value)}
                rows={12}
                className="w-full rounded-md border border-border/80 bg-muted/40 p-2.5 font-mono text-xs focus:border-primary focus:outline-none"
              />
            </div>
          )}

          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" size="sm" variant="outline" onClick={() => setCreateOpen(false)}>
              取消
            </Button>
            <Button type="submit" size="sm" disabled={busyAction === 'create-index'}>
              {busyAction === 'create-index' && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
              创建索引
            </Button>
          </div>
        </form>
      </Dialog>
    </div>
  );
}
