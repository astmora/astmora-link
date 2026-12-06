import * as React from 'react';
import {
  AlertTriangle,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  Database,
  Download,
  FileJson,
  Filter,
  Loader2,
  Lock,
  Minus,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Sparkles,
  Table2,
  Trash2,
  X,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type EsDocHit,
  type EsIndexSummary,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { EsJsonViewer } from './EsJsonViewer';
import {
  coerceEsFieldValue,
  exportDocsAsCsv,
  exportDocsAsJson,
  exportDocsAsNdjson,
  extractMappingFields,
  flattenSourceColumns,
  formatCellPreview,
  formatNumber,
  getNestedValue,
  type EsFlatField,
} from './types';

interface EsDataBrowsePaneProps {
  assetId: string;
  accessKey: string;
  indices: EsIndexSummary[];
  selectedIndex: string;
  onSelectIndex: (index: string) => void;
  readOnly: boolean;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

interface FilterChip {
  id: string;
  clause: 'must' | 'must_not';
  field: string;
  value: string;
}

const BROWSE_SIDEBAR_W_KEY = 'moralink.es.browse.sidebar_w';

export function EsDataBrowsePane({
  assetId,
  accessKey,
  indices,
  selectedIndex,
  onSelectIndex,
  readOnly,
  onNotify,
}: EsDataBrowsePaneProps) {
  const [sidebarOpen, setSidebarOpen] = React.useState(true);
  const [sidebarWidth, setSidebarWidth] = React.useState<number>(() => {
    try {
      const saved = Number(window.localStorage.getItem(BROWSE_SIDEBAR_W_KEY));
      if (Number.isFinite(saved) && saved >= 200 && saved <= 440) return saved;
    } catch {
      // ignore
    }
    return 264;
  });

  const [indexFilter, setIndexFilter] = React.useState('');
  const [showSystemIndices, setShowSystemIndices] = React.useState(false);
  const [mappingFields, setMappingFields] = React.useState<EsFlatField[]>([]);
  const [fieldFilter, setFieldFilter] = React.useState('');
  const [hiddenCols, setHiddenCols] = React.useState<Record<string, boolean>>({});
  const [extraCols, setExtraCols] = React.useState<string[]>([]);

  // Query state
  const [searchText, setSearchText] = React.useState('');
  const [chips, setChips] = React.useState<FilterChip[]>([]);
  const [newChipClause, setNewChipClause] = React.useState<'must' | 'must_not'>('must');
  const [newChipField, setNewChipField] = React.useState('');
  const [newChipValue, setNewChipValue] = React.useState('');
  const [sortField, setSortField] = React.useState('');
  const [sortOrder, setSortOrder] = React.useState<'desc' | 'asc'>('desc');
  const [page, setPage] = React.useState(0);
  const [pageSize, setPageSize] = React.useState(20);
  const [jumpPageInput, setJumpPageInput] = React.useState('');

  // Results
  const [loading, setLoading] = React.useState(false);
  const [hits, setHits] = React.useState<EsDocHit[]>([]);
  const [total, setTotal] = React.useState(0);
  const [tookMs, setTookMs] = React.useState<number | null>(null);
  const [viewMode, setViewMode] = React.useState<'table' | 'json'>('table');

  // Doc Inspector / Editor modal + Delete confirmation modal
  const [docModalMode, setDocModalMode] = React.useState<'edit' | 'create' | null>(null);
  const [activeDoc, setActiveDoc] = React.useState<EsDocHit | null>(null);
  const [docIdInput, setDocIdInput] = React.useState('');
  const [docJsonText, setDocJsonText] = React.useState('{}');
  const [docBusy, setDocBusy] = React.useState(false);
  const [deleteDocConfirm, setDeleteDocConfirm] = React.useState<EsDocHit | null>(null);

  const fieldTypeMap = React.useMemo(() => {
    const map = new Map<string, string>();
    for (const f of mappingFields) {
      map.set(f.path, f.type);
    }
    return map;
  }, [mappingFields]);

  const visibleIndices = React.useMemo(() => {
    const q = indexFilter.trim().toLowerCase();
    return indices.filter((i) => {
      if (!showSystemIndices && i.isSystem) return false;
      if (!q) return true;
      return (
        i.index.toLowerCase().includes(q) ||
        i.aliases.some((a) => a.toLowerCase().includes(q))
      );
    });
  }, [indices, indexFilter, showSystemIndices]);

  const loadMapping = React.useCallback(
    async (idx: string) => {
      if (!idx) {
        setMappingFields([]);
        return;
      }
      try {
        const detail = await opsApi.esGetIndexDetail(accessKey, assetId, idx);
        setMappingFields(extractMappingFields(detail.mappings));
      } catch {
        setMappingFields([]);
      }
    },
    [accessKey, assetId],
  );

  const runBrowseQuery = React.useCallback(
    async (opts?: {
      page?: number;
      pageSize?: number;
      chips?: FilterChip[];
      sortField?: string;
      sortOrder?: 'asc' | 'desc';
      searchText?: string;
      index?: string;
    }) => {
      const effIndex = opts?.index ?? selectedIndex;
      if (!effIndex) return;
      const effPage = opts?.page ?? page;
      const effPageSize = opts?.pageSize ?? pageSize;
      const effChips = opts?.chips ?? chips;
      const effSortField = opts?.sortField ?? sortField;
      const effSortOrder = opts?.sortOrder ?? sortOrder;
      const effSearchText = opts?.searchText ?? searchText;

      setLoading(true);
      try {
        const must: Record<string, unknown>[] = [];
        const mustNot: Record<string, unknown>[] = [];

        const qTrim = effSearchText.trim();
        if (qTrim) {
          must.push({
            query_string: {
              query: qTrim,
              default_operator: 'AND',
            },
          });
        }
        for (const c of effChips) {
          const coerced =
            c.field === '_id'
              ? c.value
              : coerceEsFieldValue(c.value, fieldTypeMap.get(c.field));
          const cond =
            c.field === '_id'
              ? { ids: { values: [c.value] } }
              : { term: { [c.field]: coerced } };
          if (c.clause === 'must') must.push(cond);
          else mustNot.push(cond);
        }

        const body: Record<string, unknown> = {
          from: effPage * effPageSize,
          size: effPageSize,
          query:
            must.length === 0 && mustNot.length === 0
              ? { match_all: {} }
              : { bool: { must, must_not: mustNot } },
        };
        if (effSortField.trim()) {
          body.sort = [{ [effSortField.trim()]: { order: effSortOrder, unmapped_type: 'keyword' } }];
        }

        const res = await opsApi.esSearch(accessKey, assetId, {
          index: effIndex,
          body,
        });
        setHits(res.hits);
        setTotal(res.total);
        setTookMs(res.tookMs);
      } catch (err) {
        onNotify(formatOpsError(err), 'error');
      } finally {
        setLoading(false);
      }
    },
    [
      accessKey,
      assetId,
      chips,
      fieldTypeMap,
      onNotify,
      page,
      pageSize,
      searchText,
      selectedIndex,
      sortField,
      sortOrder,
    ],
  );

  React.useEffect(() => {
    if (!selectedIndex && visibleIndices.length > 0) {
      onSelectIndex(visibleIndices[0].index);
    }
  }, [selectedIndex, visibleIndices, onSelectIndex]);

  React.useEffect(() => {
    if (!selectedIndex) return;
    setPage(0);
    setHiddenCols({});
    setExtraCols([]);
    void loadMapping(selectedIndex);
    void runBrowseQuery({ page: 0, index: selectedIndex });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedIndex]);

  const topLevelColumns = React.useMemo(() => flattenSourceColumns(hits), [hits]);

  const visibleColumns = React.useMemo(() => {
    const base = topLevelColumns.filter((c) => !hiddenCols[c]);
    const extras = extraCols.filter((c) => !topLevelColumns.includes(c));
    return [...base, ...extras];
  }, [topLevelColumns, hiddenCols, extraCols]);

  const displayedFields = React.useMemo(() => {
    const all =
      mappingFields.length > 0
        ? mappingFields
        : topLevelColumns.map((c) => ({ path: c, type: 'auto' }));
    const q = fieldFilter.trim().toLowerCase();
    if (!q) return all;
    return all.filter((f) => f.path.toLowerCase().includes(q));
  }, [mappingFields, topLevelColumns, fieldFilter]);

  function startSidebarResize(e: React.MouseEvent) {
    e.preventDefault();
    const startX = e.clientX;
    const startW = sidebarWidth;
    let latestW = startW;

    const onMove = (ev: MouseEvent) => {
      latestW = Math.max(200, Math.min(440, startW + (ev.clientX - startX)));
      setSidebarWidth(latestW);
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      try {
        window.localStorage.setItem(BROWSE_SIDEBAR_W_KEY, String(latestW));
      } catch {
        // ignore
      }
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  }

  function addFilterChip(clause: 'must' | 'must_not', field: string, value: string) {
    const f = field.trim();
    const v = value.trim();
    if (!f || !v) return;
    const nextChips: FilterChip[] = [
      ...chips,
      { id: `${Date.now()}-${Math.random()}`, clause, field: f, value: v },
    ];
    setChips(nextChips);
    setNewChipField('');
    setNewChipValue('');
    setPage(0);
    void runBrowseQuery({ page: 0, chips: nextChips });
  }

  function removeFilterChip(chipId: string) {
    const nextChips = chips.filter((x) => x.id !== chipId);
    setChips(nextChips);
    setPage(0);
    void runBrowseQuery({ page: 0, chips: nextChips });
  }

  function clearAllFilters() {
    setSearchText('');
    setChips([]);
    setPage(0);
    void runBrowseQuery({ page: 0, searchText: '', chips: [] });
  }

  function isFieldColumnChecked(path: string): boolean {
    if (topLevelColumns.includes(path)) {
      return !hiddenCols[path];
    }
    return extraCols.includes(path);
  }

  function toggleFieldColumn(path: string) {
    if (topLevelColumns.includes(path)) {
      setHiddenCols((prev) => ({ ...prev, [path]: !prev[path] }));
    } else {
      setExtraCols((prev) =>
        prev.includes(path) ? prev.filter((x) => x !== path) : [...prev, path],
      );
    }
  }

  function openEditDoc(hit: EsDocHit) {
    setActiveDoc(hit);
    setDocIdInput(hit._id);
    setDocJsonText(JSON.stringify(hit._source ?? {}, null, 2));
    setDocModalMode('edit');
  }

  function openCreateDoc(templateSource?: Record<string, unknown>) {
    setActiveDoc(null);
    setDocIdInput('');
    setDocJsonText(JSON.stringify(templateSource ?? {}, null, 2));
    setDocModalMode('create');
  }

  const docSyntaxError = React.useMemo(() => {
    if (docModalMode === null) return null;
    try {
      const parsed = JSON.parse(docJsonText);
      if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
        return '文档根节点必须是 JSON 对象 {...}';
      }
      return null;
    } catch (err) {
      return err instanceof Error ? err.message : '无效 JSON';
    }
  }, [docJsonText, docModalMode]);

  function handleFormatDocJson() {
    try {
      const parsed = JSON.parse(docJsonText);
      setDocJsonText(JSON.stringify(parsed, null, 2));
    } catch (err) {
      onNotify(
        err instanceof SyntaxError ? `JSON 语法错误: ${err.message}` : '无法格式化 JSON',
        'error',
      );
    }
  }

  async function handleSaveDoc(e: React.FormEvent) {
    e.preventDefault();
    if (readOnly || !selectedIndex || docSyntaxError) return;
    setDocBusy(true);
    try {
      const parsed = JSON.parse(docJsonText) as Record<string, unknown>;
      await opsApi.esIndexDoc(accessKey, assetId, {
        index: selectedIndex,
        id: docIdInput.trim() || undefined,
        source: parsed,
        refresh: 'wait_for',
      });
      onNotify(docModalMode === 'create' ? '文档已写入' : `文档 ${docIdInput} 已更新`);
      setDocModalMode(null);
      await runBrowseQuery({ page });
    } catch (err) {
      onNotify(
        err instanceof SyntaxError ? `JSON 语法错误: ${err.message}` : formatOpsError(err),
        'error',
      );
    } finally {
      setDocBusy(false);
    }
  }

  async function executeDeleteDoc() {
    const target = deleteDocConfirm;
    if (!target || readOnly) return;
    setDocBusy(true);
    try {
      await opsApi.esDeleteDoc(
        accessKey,
        assetId,
        target._index || selectedIndex,
        target._id,
        'wait_for',
      );
      onNotify(`文档 ${target._id} 已删除`);
      setDeleteDocConfirm(null);
      if (docModalMode === 'edit' && activeDoc?._id === target._id) {
        setDocModalMode(null);
      }
      await runBrowseQuery({ page });
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setDocBusy(false);
    }
  }

  const renderCellWithQuickActions = (
    field: string,
    rawVal: unknown,
    textClassName?: string,
  ) => {
    const preview = formatCellPreview(rawVal);
    const canFilter =
      rawVal !== undefined &&
      rawVal !== null &&
      (typeof rawVal === 'string' ||
        typeof rawVal === 'number' ||
        typeof rawVal === 'boolean');
    const filterVal = canFilter ? String(rawVal) : '';

    return (
      <div className="group/cell relative flex items-center justify-between gap-1">
        <span className={cn('truncate', textClassName)} title={preview}>
          {preview}
        </span>
        {preview !== '' && (
          <div
            onClick={(e) => e.stopPropagation()}
            className="hidden shrink-0 items-center gap-0.5 rounded border border-border/70 bg-popover/95 px-0.5 shadow-sm group-hover/cell:flex"
          >
            <button
              type="button"
              onClick={() => {
                void navigator.clipboard.writeText(preview);
                onNotify('已复制单元格值');
              }}
              className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
              title="复制值"
            >
              <Copy className="h-2.5 w-2.5" />
            </button>
            {canFilter && filterVal && (
              <>
                <button
                  type="button"
                  onClick={() => addFilterChip('must', field, filterVal)}
                  className="rounded p-0.5 text-emerald-600 hover:bg-emerald-500/15 dark:text-emerald-400"
                  title={`筛选 ${field}=${filterVal}`}
                >
                  <Plus className="h-2.5 w-2.5" />
                </button>
                <button
                  type="button"
                  onClick={() => addFilterChip('must_not', field, filterVal)}
                  className="rounded p-0.5 text-rose-600 hover:bg-rose-500/15 dark:text-rose-400"
                  title={`排除 ${field}=${filterVal}`}
                >
                  <Minus className="h-2.5 w-2.5" />
                </button>
              </>
            )}
          </div>
        )}
      </div>
    );
  };

  const totalPages = Math.max(1, Math.ceil(total / pageSize));
  const hasFilters = chips.length > 0 || searchText.trim() !== '';

  return (
    <div className="flex h-full min-h-0 w-full overflow-hidden">
      {/* Left Sidebar: Collapsible & Drag-Resizable Index Selector + Mapping Fields */}
      {sidebarOpen && (
        <>
          <div
            style={{ width: `${sidebarWidth}px` }}
            className="flex shrink-0 flex-col border-r border-border/75 bg-card/60"
          >
            <div className="space-y-1.5 border-b border-border/60 p-2.5">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                  选择索引
                </span>
                <label className="flex cursor-pointer items-center gap-1 text-[10.5px] text-muted-foreground hover:text-foreground">
                  <input
                    type="checkbox"
                    checked={showSystemIndices}
                    onChange={(e) => setShowSystemIndices(e.target.checked)}
                    className="h-3 w-3 accent-primary"
                  />
                  系统 (.*)
                </label>
              </div>
              <Input
                value={indexFilter}
                onChange={(e) => setIndexFilter(e.target.value)}
                placeholder="过滤索引或别名…"
                className="h-7 text-xs"
              />
            </div>
            <div className="max-h-52 overflow-y-auto border-b border-border/60 p-1.5">
              {visibleIndices.map((idx) => (
                <button
                  key={idx.index}
                  type="button"
                  onClick={() => onSelectIndex(idx.index)}
                  className={cn(
                    'flex w-full flex-col gap-0.5 rounded px-2 py-1 text-left text-xs transition-colors',
                    selectedIndex === idx.index
                      ? 'bg-primary/15 font-medium text-foreground'
                      : 'text-muted-foreground hover:bg-muted/60 hover:text-foreground',
                  )}
                >
                  <div className="flex w-full items-center justify-between gap-2">
                    <span className="truncate font-mono">{idx.index}</span>
                    <span className="shrink-0 font-mono text-[10.5px] opacity-75">
                      {formatNumber(idx.docsCount)}
                    </span>
                  </div>
                  {idx.aliases.length > 0 && (
                    <div className="flex flex-wrap gap-1">
                      {idx.aliases.slice(0, 3).map((a) => (
                        <span
                          key={a}
                          className="rounded bg-teal-500/12 px-1 font-mono text-[9.5px] text-teal-600 dark:text-teal-300"
                        >
                          {a}
                        </span>
                      ))}
                    </div>
                  )}
                </button>
              ))}
            </div>

            {/* Field list from Mapping */}
            <div className="space-y-1.5 border-b border-border/60 px-2.5 py-2">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                  字段列 ({mappingFields.length || topLevelColumns.length})
                </span>
                <div className="flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() => setHiddenCols({})}
                    className="rounded px-1 text-[10.5px] text-muted-foreground hover:bg-muted hover:text-foreground"
                  >
                    全选
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setHiddenCols({});
                      setExtraCols([]);
                    }}
                    className="rounded px-1 text-[10.5px] text-muted-foreground hover:bg-muted hover:text-foreground"
                  >
                    重置
                  </button>
                </div>
              </div>
              <Input
                value={fieldFilter}
                onChange={(e) => setFieldFilter(e.target.value)}
                placeholder="搜索字段名…"
                className="h-6.5 text-[11px]"
              />
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto p-1.5 text-xs">
              {displayedFields.map((f) => {
                const checked = isFieldColumnChecked(f.path);
                return (
                  <div
                    key={f.path}
                    className="flex items-center justify-between gap-1 rounded px-1.5 py-1 hover:bg-muted/50"
                  >
                    <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5">
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => toggleFieldColumn(f.path)}
                        className="h-3 w-3 accent-primary"
                      />
                      <span className="truncate font-mono text-[11px]" title={f.path}>
                        {f.path}
                      </span>
                    </label>
                    <Badge variant="outline" className="h-4 shrink-0 px-1 text-[9.5px] text-muted-foreground">
                      {f.type}
                    </Badge>
                    <button
                      type="button"
                      onClick={() => setNewChipField(f.path)}
                      className="shrink-0 rounded px-1 text-[11px] text-primary hover:bg-primary/15"
                      title="添加到过滤条件"
                    >
                      +
                    </button>
                  </div>
                );
              })}
            </div>
          </div>

          {/* Drag Resize Handle */}
          <div
            onMouseDown={startSidebarResize}
            className="w-1 shrink-0 cursor-col-resize bg-transparent transition-colors hover:bg-primary/40 active:bg-primary"
            title="拖拽调整侧栏宽度"
          />
        </>
      )}

      {/* Main Content */}
      <div className="flex min-w-0 flex-1 flex-col gap-2.5 p-3">
        {/* Query Toolbar */}
        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            size="icon"
            variant="outline"
            className="h-8 w-8 shrink-0"
            onClick={() => setSidebarOpen((v) => !v)}
            title={sidebarOpen ? '折叠索引与字段侧栏' : '展开索引与字段侧栏'}
          >
            {sidebarOpen ? (
              <PanelLeftClose className="h-3.5 w-3.5" />
            ) : (
              <PanelLeftOpen className="h-3.5 w-3.5" />
            )}
          </Button>
          <div className="relative min-w-[200px] flex-1">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-muted-foreground" />
            <Input
              value={searchText}
              onChange={(e) => setSearchText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  setPage(0);
                  void runBrowseQuery({ page: 0 });
                }
              }}
              placeholder="Lucene query_string（如 status:paid AND amount:>100）"
              className="h-8 pl-8 font-mono text-xs"
            />
          </div>
          <Select
            value={sortField}
            onChange={(e) => {
              const nextSort = e.target.value;
              setSortField(nextSort);
              setPage(0);
              void runBrowseQuery({ page: 0, sortField: nextSort });
            }}
            className="h-8 w-40 text-xs"
          >
            <option value="">默认相关度排序</option>
            <option value="_doc">_doc</option>
            {mappingFields.map((f) => (
              <option key={f.path} value={f.path}>
                {f.path}
              </option>
            ))}
          </Select>
          <Select
            value={sortOrder}
            onChange={(e) => {
              const nextOrder = e.target.value as 'asc' | 'desc';
              setSortOrder(nextOrder);
              setPage(0);
              void runBrowseQuery({ page: 0, sortOrder: nextOrder });
            }}
            className="h-8 w-24 text-xs"
          >
            <option value="desc">DESC</option>
            <option value="asc">ASC</option>
          </Select>
          <Button
            type="button"
            size="sm"
            className="h-8 text-xs"
            disabled={!selectedIndex || loading}
            onClick={() => {
              setPage(0);
              void runBrowseQuery({ page: 0 });
            }}
          >
            {loading ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <RefreshCw className="h-3.5 w-3.5" />}
            查询
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={!selectedIndex || readOnly}
            onClick={() => openCreateDoc()}
          >
            {readOnly ? <Lock className="h-3.5 w-3.5" /> : <Plus className="h-3.5 w-3.5" />}
            新增文档
          </Button>
        </div>

        {/* Quick filter chip builder */}
        <div className="flex flex-wrap items-center gap-1.5 text-xs">
          <Filter className="h-3.5 w-3.5 text-muted-foreground" />
          <Select
            value={newChipClause}
            onChange={(e) => setNewChipClause(e.target.value as 'must' | 'must_not')}
            className="h-7 w-24 text-[11px]"
          >
            <option value="must">MUST</option>
            <option value="must_not">MUST NOT</option>
          </Select>
          <Input
            value={newChipField}
            onChange={(e) => setNewChipField(e.target.value)}
            placeholder="字段名 (如 status / _id)"
            className="h-7 w-40 font-mono text-[11px]"
          />
          <Input
            value={newChipValue}
            onChange={(e) => setNewChipValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                addFilterChip(newChipClause, newChipField, newChipValue);
              }
            }}
            placeholder="精确值…"
            className="h-7 w-36 font-mono text-[11px]"
          />
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 px-2 text-[11px]"
            onClick={() => addFilterChip(newChipClause, newChipField, newChipValue)}
          >
            + 条件
          </Button>
          {chips.map((c) => (
            <Badge
              key={c.id}
              variant="outline"
              className={cn(
                'flex items-center gap-1 px-2 py-0.5 font-mono text-[11px]',
                c.clause === 'must'
                  ? 'border-emerald-500/35 bg-emerald-500/10'
                  : 'border-rose-500/35 bg-rose-500/10',
              )}
            >
              <span>{c.clause === 'must' ? '+' : '-'}</span>
              <span>
                {c.field}={c.value}
              </span>
              <button
                type="button"
                onClick={() => removeFilterChip(c.id)}
                className="ml-0.5 hover:text-destructive"
              >
                ×
              </button>
            </Badge>
          ))}
          {hasFilters && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px] text-muted-foreground"
              onClick={clearAllFilters}
            >
              <RotateCcw className="h-3 w-3" />
              清除筛选
            </Button>
          )}
        </div>

        {/* Status + View Switch + Export */}
        <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
          <div className="flex flex-wrap items-center gap-2 text-muted-foreground">
            <span>
              索引 <code className="font-mono font-semibold text-foreground">{selectedIndex || '-'}</code>
            </span>
            <span>·</span>
            <span>命中 {formatNumber(total)} 条</span>
            {tookMs !== null && (
              <>
                <span>·</span>
                <span>耗时 {tookMs}ms</span>
              </>
            )}
            {total >= 10000 && (
              <span className="inline-flex items-center gap-1 rounded bg-amber-500/12 px-1.5 py-0.5 text-[10.5px] text-amber-600 dark:text-amber-300">
                深度翻页受 ES max_result_window=10000 限制
              </span>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant={viewMode === 'table' ? 'secondary' : 'ghost'}
              className="h-7 px-2 text-xs"
              onClick={() => setViewMode('table')}
            >
              <Table2 className="h-3.5 w-3.5" />
              表格
            </Button>
            <Button
              type="button"
              size="sm"
              variant={viewMode === 'json' ? 'secondary' : 'ghost'}
              className="h-7 px-2 text-xs"
              onClick={() => setViewMode('json')}
            >
              <FileJson className="h-3.5 w-3.5" />
              JSON
            </Button>
            <span className="ml-1 text-[11px] text-muted-foreground">导出当前页:</span>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2 text-xs"
              disabled={hits.length === 0}
              onClick={() => exportDocsAsCsv(selectedIndex || 'es-export', hits, visibleColumns)}
            >
              <Download className="h-3 w-3" />
              CSV
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2 text-xs"
              disabled={hits.length === 0}
              onClick={() => exportDocsAsJson(selectedIndex || 'es-export', hits)}
            >
              JSON
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2 text-xs"
              disabled={hits.length === 0}
              onClick={() => exportDocsAsNdjson(selectedIndex || 'es-export', hits)}
            >
              NDJSON
            </Button>
          </div>
        </div>

        {/* Data Area */}
        <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-border/75 bg-card">
          {hits.length === 0 ? (
            <div className="flex h-full flex-col items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
              <Database className="h-8 w-8 opacity-40" />
              <span>{loading ? '正在检索文档…' : '暂无命中文档'}</span>
            </div>
          ) : viewMode === 'json' ? (
            <EsJsonViewer
              value={hits}
              onNotify={onNotify}
              className="h-full border-0"
            />
          ) : (
            <table className="w-full border-collapse text-left text-xs">
              <thead className="sticky top-0 z-10 border-b border-border/80 bg-muted/85 text-[11px] font-medium text-muted-foreground backdrop-blur">
                <tr>
                  <th className="px-2.5 py-2 font-mono">_id</th>
                  <th className="px-2 py-2 font-mono">_score</th>
                  {visibleColumns.map((col) => (
                    <th key={col} className="max-w-[220px] truncate px-2.5 py-2 font-mono">
                      {col}
                    </th>
                  ))}
                  <th className="px-2.5 py-2 text-right">操作</th>
                </tr>
              </thead>
              <tbody>
                {hits.map((hit) => (
                  <tr
                    key={`${hit._index}:${hit._id}`}
                    onClick={() => openEditDoc(hit)}
                    className="cursor-pointer border-b border-border/50 transition-colors hover:bg-muted/35"
                  >
                    <td className="max-w-[180px] px-2.5 py-1.5 font-mono text-primary">
                      {renderCellWithQuickActions('_id', hit._id)}
                    </td>
                    <td className="px-2 py-1.5 font-mono text-muted-foreground">
                      {hit._score != null ? hit._score.toFixed(2) : '-'}
                    </td>
                    {visibleColumns.map((col) => (
                      <td
                        key={col}
                        className="max-w-[240px] px-2.5 py-1.5 font-mono text-[11.5px]"
                      >
                        {renderCellWithQuickActions(col, getNestedValue(hit._source, col))}
                      </td>
                    ))}
                    <td
                      className="px-2.5 py-1.5 text-right"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-6 px-1.5 text-destructive hover:bg-destructive/10"
                        disabled={readOnly || docBusy}
                        onClick={() => setDeleteDocConfirm(hit)}
                        title="删除文档"
                      >
                        <Trash2 className="h-3 w-3" />
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>

        {/* Pagination */}
        <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
          <div className="flex items-center gap-2">
            <span>每页</span>
            <Select
              value={String(pageSize)}
              onChange={(e) => {
                const next = Number(e.target.value) || 20;
                setPageSize(next);
                setPage(0);
                void runBrowseQuery({ page: 0, pageSize: next });
              }}
              className="h-7 w-20 text-xs"
            >
              {[20, 50, 100, 200].map((s) => (
                <option key={s} value={String(s)}>
                  {s}
                </option>
              ))}
            </Select>
            <span>
              第 {page + 1} / {totalPages} 页
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            <form
              onSubmit={(e) => {
                e.preventDefault();
                const targetOne = Number.parseInt(jumpPageInput, 10);
                if (!Number.isFinite(targetOne) || targetOne < 1 || targetOne > totalPages) return;
                const nextZero = targetOne - 1;
                setPage(nextZero);
                setJumpPageInput('');
                void runBrowseQuery({ page: nextZero });
              }}
              className="flex items-center gap-1"
            >
              <Input
                value={jumpPageInput}
                onChange={(e) => setJumpPageInput(e.target.value)}
                placeholder="页码"
                className="h-7 w-14 text-center font-mono text-xs"
              />
              <Button type="submit" size="sm" variant="outline" className="h-7 px-2 text-xs">
                跳转
              </Button>
            </form>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2 text-xs"
              disabled={page <= 0 || loading}
              onClick={() => {
                const next = Math.max(0, page - 1);
                setPage(next);
                void runBrowseQuery({ page: next });
              }}
            >
              <ChevronLeft className="h-3.5 w-3.5" />
              上一页
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2 text-xs"
              disabled={page + 1 >= totalPages || loading}
              onClick={() => {
                const next = page + 1;
                setPage(next);
                void runBrowseQuery({ page: next });
              }}
            >
              下一页
              <ChevronRight className="h-3.5 w-3.5" />
            </Button>
          </div>
        </div>
      </div>

      {/* Document Inspector / Editor Dialog */}
      <Dialog
        open={docModalMode !== null}
        onOpenChange={(v) => !v && setDocModalMode(null)}
        title={
          docModalMode === 'create'
            ? `新增文档 · ${selectedIndex}`
            : `文档详情 · ${activeDoc?._id ?? ''}`
        }
        className="max-w-2xl"
      >
        <form onSubmit={(e) => void handleSaveDoc(e)} className="space-y-3">
          <div className="space-y-1">
            <Label className="text-xs">文档 _id（留空自动生成）</Label>
            <Input
              value={docIdInput}
              disabled={docModalMode === 'edit' || readOnly}
              onChange={(e) => setDocIdInput(e.target.value)}
              placeholder="留空自动生成 _id"
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="space-y-1">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Label className="text-xs">_source JSON</Label>
                {docSyntaxError ? (
                  <span className="inline-flex items-center gap-1 text-[11px] text-destructive">
                    <X className="h-3 w-3" /> {docSyntaxError}
                  </span>
                ) : (
                  <span className="inline-flex items-center gap-1 text-[11px] text-emerald-600 dark:text-emerald-400">
                    <Check className="h-3 w-3" /> JSON 有效
                  </span>
                )}
              </div>
              <div className="flex items-center gap-1">
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-6 px-2 text-[11px]"
                  onClick={handleFormatDocJson}
                >
                  <Sparkles className="mr-1 h-3 w-3" />
                  格式化
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-6 px-2 text-[11px]"
                  onClick={() => {
                    void navigator.clipboard.writeText(docJsonText);
                    onNotify('已复制 _source JSON');
                  }}
                >
                  <Copy className="mr-1 h-3 w-3" />
                  复制
                </Button>
                {docModalMode === 'edit' && activeDoc && (
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => openCreateDoc(activeDoc._source)}
                  >
                    <Copy className="mr-1 h-3 w-3" />
                    克隆为新文档
                  </Button>
                )}
              </div>
            </div>
            <textarea
              value={docJsonText}
              onChange={(e) => setDocJsonText(e.target.value)}
              readOnly={readOnly}
              rows={14}
              spellCheck={false}
              className={cn(
                'w-full rounded-md border bg-muted/40 p-2.5 font-mono text-xs focus:outline-none',
                docSyntaxError
                  ? 'border-destructive/60 focus:border-destructive'
                  : 'border-border/80 focus:border-primary',
              )}
            />
          </div>
          <div className="flex items-center justify-between pt-1">
            <div>
              {docModalMode === 'edit' && activeDoc && (
                <Button
                  type="button"
                  size="sm"
                  variant="destructive"
                  disabled={readOnly || docBusy}
                  onClick={() => setDeleteDocConfirm(activeDoc)}
                >
                  <Trash2 className="mr-1 h-3.5 w-3.5" />
                  删除文档
                </Button>
              )}
            </div>
            <div className="flex gap-2">
              <Button type="button" size="sm" variant="outline" onClick={() => setDocModalMode(null)}>
                关闭
              </Button>
              {!readOnly && (
                <Button type="submit" size="sm" disabled={docBusy || docSyntaxError !== null}>
                  {docBusy && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                  保存文档
                </Button>
              )}
            </div>
          </div>
        </form>
      </Dialog>

      {/* Safe Document Delete Confirmation Dialog */}
      <Dialog
        open={deleteDocConfirm !== null}
        onOpenChange={(v) => !v && setDeleteDocConfirm(null)}
        title="确认删除文档"
      >
        {deleteDocConfirm && (
          <div className="space-y-3 text-xs">
            <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/10 p-3 text-destructive">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
              <span>
                即将永久删除索引{' '}
                <code className="font-mono font-semibold">
                  {deleteDocConfirm._index || selectedIndex}
                </code>{' '}
                中的文档 <code className="font-mono font-semibold">{deleteDocConfirm._id}</code>，此操作不可撤销。
              </span>
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={() => setDeleteDocConfirm(null)}
              >
                取消
              </Button>
              <Button
                type="button"
                size="sm"
                variant="destructive"
                disabled={docBusy}
                onClick={() => void executeDeleteDoc()}
              >
                {docBusy && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                确认删除
              </Button>
            </div>
          </div>
        )}
      </Dialog>
    </div>
  );
}
