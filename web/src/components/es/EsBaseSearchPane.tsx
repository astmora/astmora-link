import * as React from 'react';
import {
  Activity,
  Clock,
  Code2,
  Copy,
  Download,
  FileJson,
  Loader2,
  Play,
  Plus,
  RotateCcw,
  Table2,
  Terminal,
  Trash2,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type EsDocHit,
  type EsIndexSummary,
  type EsSearchResult,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { EsJsonViewer } from './EsJsonViewer';
import {
  buildEsCurlCommand,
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

interface EsBaseSearchPaneProps {
  assetId: string;
  endpointUrl: string;
  accessKey: string;
  indices: EsIndexSummary[];
  defaultIndex: string;
  onOpenInDevTool: (requestText: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

type BoolClause = 'must' | 'should' | 'must_not' | 'filter';
type QueryOp =
  | 'term'
  | 'terms'
  | 'match'
  | 'match_phrase'
  | 'wildcard'
  | 'prefix'
  | 'range_gte'
  | 'range_lte'
  | 'range_between'
  | 'exists';

interface BoolConditionRow {
  id: string;
  clause: BoolClause;
  field: string;
  op: QueryOp;
  value: string;
  valueTo?: string;
}

interface SortRow {
  id: string;
  field: string;
  order: 'desc' | 'asc';
}

interface ProfileBarRow {
  shardId: string;
  type: string;
  description: string;
  timeMs: number;
}

const TIME_PRESETS = [
  { label: '不限', value: '' },
  { label: '近15分钟', value: 'now-15m' },
  { label: '近1小时', value: 'now-1h' },
  { label: '近24小时', value: 'now-24h' },
  { label: '近7天', value: 'now-7d' },
  { label: '近30天', value: 'now-30d' },
] as const;

function buildConditionClause(
  row: BoolConditionRow,
  fieldTypes: Map<string, string>,
): Record<string, unknown> | null {
  const field = row.field.trim();
  const val = row.value.trim();
  const valTo = (row.valueTo || '').trim();
  if (!field) return null;
  if (row.op === 'exists') {
    return { exists: { field } };
  }
  const fType = fieldTypes.get(field);
  if (row.op === 'range_between') {
    if (!val && !valTo) return null;
    const rangeObj: Record<string, unknown> = {};
    if (val) rangeObj.gte = coerceEsFieldValue(val, fType);
    if (valTo) rangeObj.lte = coerceEsFieldValue(valTo, fType);
    return { range: { [field]: rangeObj } };
  }
  if (!val) return null;
  switch (row.op) {
    case 'term':
      return { term: { [field]: coerceEsFieldValue(val, fType) } };
    case 'terms': {
      const items = val
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
        .map((s) => coerceEsFieldValue(s, fType));
      return items.length > 0 ? { terms: { [field]: items } } : null;
    }
    case 'match':
      return { match: { [field]: val } };
    case 'match_phrase':
      return { match_phrase: { [field]: val } };
    case 'wildcard':
      return { wildcard: { [field]: { value: val } } };
    case 'prefix':
      return { prefix: { [field]: val } };
    case 'range_gte':
      return { range: { [field]: { gte: coerceEsFieldValue(val, fType) } } };
    case 'range_lte':
      return { range: { [field]: { lte: coerceEsFieldValue(val, fType) } } };
  }
}

function extractProfileBars(profile: Record<string, unknown> | null | undefined): ProfileBarRow[] {
  if (!profile || typeof profile !== 'object') return [];
  const shards = profile.shards;
  if (!Array.isArray(shards)) return [];
  const out: ProfileBarRow[] = [];
  for (const s of shards) {
    if (!s || typeof s !== 'object') continue;
    const shardObj = s as Record<string, unknown>;
    const shardId = typeof shardObj.id === 'string' ? shardObj.id : 'shard';
    const searches = shardObj.searches;
    if (!Array.isArray(searches)) continue;
    for (const sr of searches) {
      if (!sr || typeof sr !== 'object') continue;
      const queries = (sr as Record<string, unknown>).query;
      if (!Array.isArray(queries)) continue;
      for (const q of queries) {
        if (!q || typeof q !== 'object') continue;
        const qObj = q as Record<string, unknown>;
        const nanos = typeof qObj.time_in_nanos === 'number' ? qObj.time_in_nanos : 0;
        out.push({
          shardId,
          type: typeof qObj.type === 'string' ? qObj.type : 'Query',
          description: typeof qObj.description === 'string' ? qObj.description : '',
          timeMs: nanos / 1_000_000,
        });
      }
    }
  }
  out.sort((a, b) => b.timeMs - a.timeMs);
  return out;
}

export function EsBaseSearchPane({
  assetId,
  endpointUrl,
  accessKey,
  indices,
  defaultIndex,
  onOpenInDevTool,
  onNotify,
}: EsBaseSearchPaneProps) {
  const [targetIndex, setTargetIndex] = React.useState(defaultIndex || '_all');
  const [mappingFields, setMappingFields] = React.useState<EsFlatField[]>([]);
  const [rows, setRows] = React.useState<BoolConditionRow[]>([
    { id: '1', clause: 'must', field: '', op: 'match', value: '' },
  ]);
  const [sorts, setSorts] = React.useState<SortRow[]>([]);
  const [timeField, setTimeField] = React.useState('@timestamp');
  const [timePreset, setTimePreset] = React.useState('');
  const [sourceFieldsInput, setSourceFieldsInput] = React.useState('');
  const [minShouldMatch, setMinShouldMatch] = React.useState('');
  const [from, setFrom] = React.useState('0');
  const [size, setSize] = React.useState('20');
  const [includeProfile, setIncludeProfile] = React.useState(false);
  const [includeExplain, setIncludeExplain] = React.useState(false);

  const [loading, setLoading] = React.useState(false);
  const [result, setResult] = React.useState<EsSearchResult | null>(null);
  const [resTab, setResTab] = React.useState<'table' | 'json' | 'diag'>('table');
  const [inspectHit, setInspectHit] = React.useState<EsDocHit | null>(null);

  const nonSystemIndices = React.useMemo(
    () => indices.filter((i) => !i.isSystem),
    [indices],
  );

  const fieldTypeMap = React.useMemo(() => {
    const map = new Map<string, string>();
    for (const f of mappingFields) {
      map.set(f.path, f.type);
    }
    return map;
  }, [mappingFields]);

  React.useEffect(() => {
    if (!targetIndex && defaultIndex) {
      setTargetIndex(defaultIndex);
    }
  }, [defaultIndex, targetIndex]);

  React.useEffect(() => {
    const clean = targetIndex.trim();
    if (!clean || clean.includes('*') || clean.includes(',') || clean === '_all') {
      setMappingFields([]);
      return;
    }
    let cancelled = false;
    void opsApi
      .esGetIndexDetail(accessKey, assetId, clean)
      .then((d) => {
        if (cancelled) return;
        const fields = extractMappingFields(d.mappings);
        setMappingFields(fields);
        const firstDate = fields.find((f) => f.type === 'date');
        if (firstDate) {
          setTimeField(firstDate.path);
        }
      })
      .catch(() => {
        if (!cancelled) setMappingFields([]);
      });
    return () => {
      cancelled = true;
    };
  }, [accessKey, assetId, targetIndex]);

  const hasShouldClause = React.useMemo(
    () =>
      rows.some(
        (r) => r.clause === 'should' && r.field.trim() && (r.op === 'exists' || r.value.trim() || (r.valueTo || '').trim()),
      ),
    [rows],
  );

  const generatedDsl = React.useMemo(() => {
    const boolObj: Record<BoolClause, Record<string, unknown>[]> = {
      must: [],
      should: [],
      must_not: [],
      filter: [],
    };
    for (const row of rows) {
      const built = buildConditionClause(row, fieldTypeMap);
      if (built) boolObj[row.clause].push(built);
    }
    if (timePreset && timeField.trim()) {
      boolObj.filter.push({
        range: { [timeField.trim()]: { gte: timePreset } },
      });
    }

    const activeBool: Record<string, unknown> = {};
    (Object.keys(boolObj) as BoolClause[]).forEach((k) => {
      if (boolObj[k].length > 0) activeBool[k] = boolObj[k];
    });
    if (boolObj.should.length > 0 && minShouldMatch.trim()) {
      const num = Number.parseInt(minShouldMatch.trim(), 10);
      activeBool.minimum_should_match =
        String(num) === minShouldMatch.trim() ? num : minShouldMatch.trim();
    }

    const dsl: Record<string, unknown> = {
      from: Math.max(0, Number.parseInt(from, 10) || 0),
      size: Math.max(1, Math.min(1000, Number.parseInt(size, 10) || 20)),
      query: Object.keys(activeBool).length === 0 ? { match_all: {} } : { bool: activeBool },
    };

    const sourceCols = sourceFieldsInput
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    if (sourceCols.length > 0) {
      dsl._source = sourceCols;
    }

    const validSorts = sorts
      .filter((s) => s.field.trim())
      .map((s) => ({ [s.field.trim()]: { order: s.order } }));
    if (validSorts.length > 0) dsl.sort = validSorts;
    if (includeExplain) dsl.explain = true;
    if (includeProfile) dsl.profile = true;
    return dsl;
  }, [
    rows,
    fieldTypeMap,
    timePreset,
    timeField,
    minShouldMatch,
    from,
    size,
    sourceFieldsInput,
    sorts,
    includeExplain,
    includeProfile,
  ]);

  const effectivePath = React.useMemo(() => {
    const clean = targetIndex.trim();
    if (!clean || clean === '_all') return '/_search';
    return `/${clean}/_search`;
  }, [targetIndex]);

  async function handleRunSearch() {
    setLoading(true);
    try {
      const cleanIdx = targetIndex.trim();
      const res = await opsApi.esSearch(accessKey, assetId, {
        index: cleanIdx && cleanIdx !== '_all' ? cleanIdx : undefined,
        body: generatedDsl,
        explain: includeExplain,
        profile: includeProfile,
      });
      setResult(res);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setLoading(false);
    }
  }

  function handleResetBuilder() {
    setRows([{ id: `${Date.now()}`, clause: 'must', field: '', op: 'match', value: '' }]);
    setSorts([]);
    setTimePreset('');
    setSourceFieldsInput('');
    setMinShouldMatch('');
    setFrom('0');
    setSize('20');
    setIncludeExplain(false);
    setIncludeProfile(false);
    setResult(null);
  }

  function handleCopyDsl() {
    void navigator.clipboard.writeText(JSON.stringify(generatedDsl, null, 2));
    onNotify('DSL 已复制到剪贴板');
  }

  function handleCopyCurl() {
    const curl = buildEsCurlCommand(endpointUrl, {
      method: 'POST',
      path: effectivePath,
      body: JSON.stringify(generatedDsl, null, 2),
    });
    void navigator.clipboard.writeText(curl);
    onNotify('cURL 命令已复制');
  }

  function handleSendToDevTool() {
    onOpenInDevTool(`POST ${effectivePath}\n${JSON.stringify(generatedDsl, null, 2)}`);
  }

  const columns = React.useMemo(
    () => (result ? flattenSourceColumns(result.hits) : []),
    [result],
  );

  const profileBars = React.useMemo(
    () => extractProfileBars(result?.profile),
    [result],
  );
  const maxProfileMs = React.useMemo(
    () => Math.max(0.001, ...profileBars.map((b) => b.timeMs)),
    [profileBars],
  );

  return (
    <div className="flex h-full min-h-0 w-full flex-col gap-3 overflow-y-auto p-4">
      <datalist id={`es-fields-${assetId}`}>
        {mappingFields.map((f) => (
          <option key={f.path} value={f.path} />
        ))}
      </datalist>
      <datalist id={`es-indices-${assetId}`}>
        <option value="_all" />
        {nonSystemIndices.map((idx) => (
          <option key={idx.index} value={idx.index} />
        ))}
      </datalist>

      {/* Builder Card */}
      <div
        className="space-y-3 rounded-lg border border-border/75 bg-card p-3.5"
        onKeyDown={(e) => {
          if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
            e.preventDefault();
            void handleRunSearch();
          }
        }}
      >
        <div className="flex flex-wrap items-end gap-3">
          <div className="min-w-[200px] flex-1 space-y-1">
            <Label className="text-xs">目标索引 / 模式（支持通配符 logs-*）</Label>
            <Input
              list={`es-indices-${assetId}`}
              value={targetIndex}
              onChange={(e) => setTargetIndex(e.target.value)}
              placeholder="_all 或 logs-*"
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="w-20 space-y-1">
            <Label className="text-xs">from</Label>
            <Input
              type="number"
              min={0}
              value={from}
              onChange={(e) => setFrom(e.target.value)}
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="w-20 space-y-1">
            <Label className="text-xs">size</Label>
            <Input
              type="number"
              min={1}
              max={1000}
              value={size}
              onChange={(e) => setSize(e.target.value)}
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="flex items-center gap-3 pb-1.5 text-xs text-muted-foreground">
            <label className="flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={includeExplain}
                onChange={(e) => setIncludeExplain(e.target.checked)}
                className="h-3.5 w-3.5 accent-primary"
              />
              explain
            </label>
            <label className="flex cursor-pointer items-center gap-1.5">
              <input
                type="checkbox"
                checked={includeProfile}
                onChange={(e) => setIncludeProfile(e.target.checked)}
                className="h-3.5 w-3.5 accent-primary"
              />
              profile
            </label>
          </div>
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={handleResetBuilder}
              title="重置全部查询条件"
            >
              <RotateCcw className="h-3.5 w-3.5" />
              重置
            </Button>
            <Button
              type="button"
              size="sm"
              className="h-8 text-xs"
              disabled={loading}
              onClick={() => void handleRunSearch()}
              title="快捷键 Ctrl/Cmd + Enter"
            >
              {loading ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Play className="h-3.5 w-3.5" />}
              执行查询
            </Button>
          </div>
        </div>

        {/* Quick Time Range Strip & _source Filter */}
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border/60 bg-muted/20 px-2.5 py-1.5 text-xs">
          <div className="flex flex-wrap items-center gap-1.5">
            <Clock className="h-3.5 w-3.5 text-muted-foreground" />
            <span className="text-[11px] text-muted-foreground">时间字段:</span>
            <Input
              list={`es-fields-${assetId}`}
              value={timeField}
              onChange={(e) => setTimeField(e.target.value)}
              placeholder="@timestamp"
              className="h-6 w-36 font-mono text-[11px]"
            />
            <div className="flex flex-wrap gap-1">
              {TIME_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  onClick={() => setTimePreset(p.value)}
                  className={cn(
                    'rounded border px-1.5 py-0.5 text-[11px] transition-colors',
                    timePreset === p.value
                      ? 'border-primary bg-primary/15 font-medium text-foreground'
                      : 'border-border/70 bg-background text-muted-foreground hover:text-foreground',
                  )}
                >
                  {p.label}
                </button>
              ))}
            </div>
          </div>

          <div className="flex items-center gap-1.5">
            <span className="text-[11px] text-muted-foreground">_source:</span>
            <Input
              value={sourceFieldsInput}
              onChange={(e) => setSourceFieldsInput(e.target.value)}
              placeholder="返回字段 (逗号分隔，留空全部)"
              className="h-6 w-52 font-mono text-[11px]"
            />
          </div>
        </div>

        {/* Bool condition rows */}
        <div className="space-y-1.5">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-3">
              <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                Bool 查询条件
              </span>
              {hasShouldClause && (
                <div className="flex items-center gap-1 text-[11px] text-muted-foreground">
                  <span>minimum_should_match:</span>
                  <Input
                    value={minShouldMatch}
                    onChange={(e) => setMinShouldMatch(e.target.value)}
                    placeholder="1 或 75%"
                    className="h-6 w-20 font-mono text-[11px]"
                  />
                </div>
              )}
            </div>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2 text-xs"
              onClick={() =>
                setRows((prev) => [
                  ...prev,
                  { id: `${Date.now()}`, clause: 'must', field: '', op: 'term', value: '' },
                ])
              }
            >
              <Plus className="h-3 w-3" />
              添加条件
            </Button>
          </div>

          {rows.map((r) => (
            <div key={r.id} className="grid grid-cols-12 gap-2">
              <Select
                value={r.clause}
                onChange={(e) =>
                  setRows((prev) =>
                    prev.map((x) =>
                      x.id === r.id ? { ...x, clause: e.target.value as BoolClause } : x,
                    ),
                  )
                }
                className="col-span-2 h-8 text-xs"
              >
                <option value="must">must</option>
                <option value="filter">filter</option>
                <option value="should">should</option>
                <option value="must_not">must_not</option>
              </Select>
              <Input
                list={`es-fields-${assetId}`}
                value={r.field}
                onChange={(e) =>
                  setRows((prev) =>
                    prev.map((x) => (x.id === r.id ? { ...x, field: e.target.value } : x)),
                  )
                }
                placeholder="字段名 (如 status)"
                className="col-span-4 h-8 font-mono text-xs"
              />
              <Select
                value={r.op}
                onChange={(e) =>
                  setRows((prev) =>
                    prev.map((x) =>
                      x.id === r.id ? { ...x, op: e.target.value as QueryOp } : x,
                    ),
                  )
                }
                className="col-span-2 h-8 text-xs"
              >
                <option value="term">term</option>
                <option value="terms">terms (逗号)</option>
                <option value="match">match</option>
                <option value="match_phrase">match_phrase</option>
                <option value="wildcard">wildcard</option>
                <option value="prefix">prefix</option>
                <option value="range_gte">range &gt;=</option>
                <option value="range_lte">range &lt;=</option>
                <option value="range_between">range 区间</option>
                <option value="exists">exists</option>
              </Select>
              {r.op === 'range_between' ? (
                <div className="col-span-3 flex items-center gap-1">
                  <Input
                    value={r.value}
                    onChange={(e) =>
                      setRows((prev) =>
                        prev.map((x) => (x.id === r.id ? { ...x, value: e.target.value } : x)),
                      )
                    }
                    placeholder="gte"
                    className="h-8 font-mono text-xs"
                  />
                  <Input
                    value={r.valueTo || ''}
                    onChange={(e) =>
                      setRows((prev) =>
                        prev.map((x) => (x.id === r.id ? { ...x, valueTo: e.target.value } : x)),
                      )
                    }
                    placeholder="lte"
                    className="h-8 font-mono text-xs"
                  />
                </div>
              ) : (
                <Input
                  value={r.value}
                  disabled={r.op === 'exists'}
                  onChange={(e) =>
                    setRows((prev) =>
                      prev.map((x) => (x.id === r.id ? { ...x, value: e.target.value } : x)),
                    )
                  }
                  placeholder={r.op === 'exists' ? '无需填写值' : '匹配值…'}
                  className="col-span-3 h-8 font-mono text-xs"
                />
              )}
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="col-span-1 h-8 px-1 text-destructive"
                onClick={() => setRows((prev) => prev.filter((x) => x.id !== r.id))}
              >
                <Trash2 className="h-3.5 w-3.5" />
              </Button>
            </div>
          ))}
        </div>

        {/* Sort rows */}
        <div className="space-y-1.5 border-t border-border/50 pt-2">
          <div className="flex items-center justify-between">
            <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
              排序字段 (Sort)
            </span>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              onClick={() =>
                setSorts((prev) => [
                  ...prev,
                  { id: `${Date.now()}`, field: '', order: 'desc' },
                ])
              }
            >
              <Plus className="h-3 w-3" />
              添加排序
            </Button>
          </div>
          {sorts.map((s) => (
            <div key={s.id} className="grid grid-cols-12 gap-2">
              <Input
                list={`es-fields-${assetId}`}
                value={s.field}
                onChange={(e) =>
                  setSorts((prev) =>
                    prev.map((x) => (x.id === s.id ? { ...x, field: e.target.value } : x)),
                  )
                }
                placeholder="排序字段 (如 @timestamp)"
                className="col-span-8 h-7 font-mono text-xs"
              />
              <Select
                value={s.order}
                onChange={(e) =>
                  setSorts((prev) =>
                    prev.map((x) =>
                      x.id === s.id ? { ...x, order: e.target.value as 'asc' | 'desc' } : x,
                    ),
                  )
                }
                className="col-span-3 h-7 text-xs"
              >
                <option value="desc">DESC</option>
                <option value="asc">ASC</option>
              </Select>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="col-span-1 h-7 px-1 text-destructive"
                onClick={() => setSorts((prev) => prev.filter((x) => x.id !== s.id))}
              >
                ×
              </Button>
            </div>
          ))}
        </div>

        {/* Generated DSL Preview + Actions */}
        <details className="rounded-md border border-border/60 bg-muted/25 p-2.5 text-xs">
          <summary className="flex cursor-pointer items-center justify-between font-medium text-muted-foreground">
            <span className="inline-flex items-center gap-1.5">
              <Code2 className="h-3.5 w-3.5" />
              生成的 ES DSL 预览 ({effectivePath})
            </span>
          </summary>
          <div className="mt-2 flex flex-wrap gap-1.5">
            <Button type="button" size="sm" variant="outline" className="h-7 text-xs" onClick={handleSendToDevTool}>
              <Terminal className="h-3 w-3" />
              在 DevTool 中打开
            </Button>
            <Button type="button" size="sm" variant="outline" className="h-7 text-xs" onClick={handleCopyDsl}>
              <Copy className="h-3 w-3" />
              复制 DSL
            </Button>
            <Button type="button" size="sm" variant="outline" className="h-7 text-xs" onClick={handleCopyCurl}>
              <Copy className="h-3 w-3" />
              复制 cURL
            </Button>
          </div>
          <pre className="mt-2 max-h-48 overflow-auto font-mono text-[11.5px]">
            {JSON.stringify(generatedDsl, null, 2)}
          </pre>
        </details>
      </div>

      {/* Results Panel */}
      {result && (
        <div className="flex min-h-[260px] flex-1 flex-col rounded-lg border border-border/75 bg-card">
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 px-3 py-2 text-xs">
            <div className="flex items-center gap-2">
              <Badge variant="outline" className="font-mono text-[11px]">
                命中 {formatNumber(result.total)} ({result.totalRelation})
              </Badge>
              <Badge variant="outline" className="font-mono text-[11px]">
                {result.tookMs} ms
              </Badge>
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                variant={resTab === 'table' ? 'secondary' : 'ghost'}
                className="h-7 px-2 text-xs"
                onClick={() => setResTab('table')}
              >
                <Table2 className="h-3.5 w-3.5" />
                表格
              </Button>
              <Button
                type="button"
                size="sm"
                variant={resTab === 'json' ? 'secondary' : 'ghost'}
                className="h-7 px-2 text-xs"
                onClick={() => setResTab('json')}
              >
                <FileJson className="h-3.5 w-3.5" />
                JSON
              </Button>
              <Button
                type="button"
                size="sm"
                variant={resTab === 'diag' ? 'secondary' : 'ghost'}
                className="h-7 px-2 text-xs"
                onClick={() => setResTab('diag')}
              >
                <Activity className="h-3.5 w-3.5" />
                Profile &amp; Explain
              </Button>
              <div className="mx-0.5 h-4 w-px bg-border/70" />
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2 text-xs"
                disabled={result.hits.length === 0}
                onClick={() =>
                  exportDocsAsCsv(targetIndex || 'es-search', result.hits, columns)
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
                disabled={result.hits.length === 0}
                onClick={() => exportDocsAsJson(targetIndex || 'es-search', result.hits)}
              >
                JSON
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2 text-xs"
                disabled={result.hits.length === 0}
                onClick={() => exportDocsAsNdjson(targetIndex || 'es-search', result.hits)}
              >
                NDJSON
              </Button>
            </div>
          </div>

          <div className="min-h-0 flex-1 overflow-auto">
            {resTab === 'json' ? (
              <EsJsonViewer
                value={result.raw}
                onNotify={onNotify}
                className="h-full border-0"
              />
            ) : resTab === 'diag' ? (
              <div className="space-y-3 p-3">
                {profileBars.length > 0 && (
                  <div className="space-y-2 rounded-lg border border-border/75 bg-muted/20 p-3 text-xs">
                    <div className="font-semibold">分片查询耗时分布 (Profile)</div>
                    <div className="space-y-1.5">
                      {profileBars.slice(0, 24).map((bar, idx) => (
                        <div key={`${bar.shardId}-${idx}`} className="space-y-0.5">
                          <div className="flex items-center justify-between gap-2 font-mono text-[11px]">
                            <div className="flex min-w-0 items-center gap-1.5">
                              <Badge variant="outline" className="h-4 px-1 text-[10px]">
                                {bar.type}
                              </Badge>
                              <span className="truncate text-muted-foreground" title={bar.description}>
                                {bar.shardId} · {bar.description}
                              </span>
                            </div>
                            <span className="shrink-0 font-semibold text-amber-600 dark:text-amber-400">
                              {bar.timeMs.toFixed(2)} ms
                            </span>
                          </div>
                          <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                            <div
                              className="h-full rounded-full bg-teal-500"
                              style={{
                                width: `${Math.max(2, (bar.timeMs / maxProfileMs) * 100)}%`,
                              }}
                            />
                          </div>
                        </div>
                      ))}
                    </div>
                  </div>
                )}
                <EsJsonViewer
                  value={{
                    profile: result.profile ?? null,
                    explanations: result.hits
                      .filter((h) => h._explanation)
                      .map((h) => ({ _id: h._id, _score: h._score, _explanation: h._explanation })),
                  }}
                  onNotify={onNotify}
                />
              </div>
            ) : (
              <table className="w-full border-collapse text-left text-xs">
                <thead className="sticky top-0 z-10 border-b border-border/80 bg-muted/85 text-[11px] font-medium text-muted-foreground backdrop-blur">
                  <tr>
                    <th className="px-2.5 py-2 font-mono">_index</th>
                    <th className="px-2.5 py-2 font-mono">_id</th>
                    <th className="px-2 py-2 font-mono">_score</th>
                    {columns.map((col) => (
                      <th key={col} className="max-w-[200px] truncate px-2.5 py-2 font-mono">
                        {col}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {result.hits.map((hit) => (
                    <tr
                      key={`${hit._index}:${hit._id}`}
                      onClick={() => setInspectHit(hit)}
                      className="cursor-pointer border-b border-border/50 hover:bg-muted/35"
                    >
                      <td className="px-2.5 py-1.5 font-mono text-muted-foreground">{hit._index}</td>
                      <td className="px-2.5 py-1.5 font-mono text-primary">{hit._id}</td>
                      <td className="px-2.5 py-1.5 font-mono text-muted-foreground">
                        {hit._score != null ? hit._score.toFixed(2) : '-'}
                      </td>
                      {columns.map((col) => (
                        <td
                          key={col}
                          className="max-w-[220px] truncate px-2.5 py-1.5 font-mono text-[11.5px]"
                        >
                          {formatCellPreview(getNestedValue(hit._source, col))}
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

      {/* Inspect Hit Dialog */}
      <Dialog
        open={inspectHit !== null}
        onOpenChange={(v) => !v && setInspectHit(null)}
        title={`文档详情 · ${inspectHit?._index ?? ''} / ${inspectHit?._id ?? ''}`}
        className="max-w-3xl"
      >
        {inspectHit && (
          <EsJsonViewer
            value={inspectHit}
            onNotify={onNotify}
            contentClassName="max-h-[60vh]"
          />
        )}
      </Dialog>
    </div>
  );
}
