import * as React from 'react';
import {
  AlertTriangle,
  Bookmark,
  Check,
  Copy,
  Download,
  Edit3,
  FileJson,
  History,
  Loader2,
  Lock,
  Play,
  RotateCcw,
  Sparkles,
  Table2,
  Trash2,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type EsDocHit,
  type EsIndexSummary,
  type EsRawResponse,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Select } from '../ui/input';
import { EsDevToolEditor } from './EsDevToolEditor';
import { EsJsonViewer } from './EsJsonViewer';
import {
  buildEsCurlCommand,
  exportDocsAsCsv,
  exportDocsAsJson,
  findActiveBlock,
  flattenSourceColumns,
  formatCellPreview,
  getNestedValue,
  parseDevToolBlocks,
  type DevToolBlock,
} from './types';

interface EsDevToolPaneProps {
  assetId: string;
  accessKey: string;
  readOnly: boolean;
  indices?: EsIndexSummary[];
  endpointUrl?: string;
  initialRequest?: string | null;
  onConsumeInitialRequest?: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

interface SavedDevRequest {
  id: string;
  label: string;
  content: string;
  ts: number;
}

const SPLIT_STORAGE_KEY = 'moralink.es.devtool.split';

const DEFAULT_DEVTOOL_SCRIPT = `# 使用 Ctrl/Cmd + Enter 运行光标所在的请求块（或点击行号旁 ▶）
GET /_cluster/health

GET /_cat/indices?v&s=store.size:desc

POST /_search
{
  "size": 10,
  "query": {
    "match_all": {}
  }
}`;

const PRESET_TEMPLATES: { label: string; snippet: string }[] = [
  { label: '集群健康状态', snippet: 'GET /_cluster/health' },
  { label: '节点列表', snippet: 'GET /_cat/nodes?v' },
  { label: '索引列表', snippet: 'GET /_cat/indices?v&s=store.size:desc' },
  {
    label: 'match_all 查询',
    snippet: 'POST /_search\n{\n  "size": 10,\n  "query": {\n    "match_all": {}\n  }\n}',
  },
  {
    label: 'Terms 聚合统计',
    snippet:
      'POST /_search\n{\n  "size": 0,\n  "aggs": {\n    "by_field": {\n      "terms": {\n        "field": "status.keyword",\n        "size": 10\n      }\n    }\n  }\n}',
  },
  {
    label: 'ES SQL 查询',
    snippet: 'POST /_sql?format=json\n{\n  "query": "SHOW TABLES"\n}',
  },
  {
    label: '分词测试 (_analyze)',
    snippet: 'POST /_analyze\n{\n  "analyzer": "standard",\n  "text": "MoraLink Elasticsearch"\n}',
  },
];

function loadSavedList(key: string): SavedDevRequest[] {
  try {
    const raw = window.localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as SavedDevRequest[]) : [];
  } catch {
    return [];
  }
}

export function EsDevToolPane({
  assetId,
  accessKey,
  readOnly,
  indices = [],
  endpointUrl = '',
  initialRequest,
  onConsumeInitialRequest,
  onNotify,
}: EsDevToolPaneProps) {
  const draftKey = `moralink.es.devtool.draft.${assetId}`;
  const historyKey = `moralink.es.devtool.history.${assetId}`;
  const favKey = `moralink.es.devtool.favorites.${assetId}`;

  const splitContainerRef = React.useRef<HTMLDivElement | null>(null);
  const [splitPct, setSplitPct] = React.useState<number>(() => {
    try {
      const n = Number(window.localStorage.getItem(SPLIT_STORAGE_KEY));
      if (Number.isFinite(n) && n >= 25 && n <= 75) return n;
    } catch {
      // ignore
    }
    return 50;
  });

  const [editorText, setEditorText] = React.useState(() => {
    try {
      const saved = window.localStorage.getItem(draftKey);
      return saved ?? DEFAULT_DEVTOOL_SCRIPT;
    } catch {
      return DEFAULT_DEVTOOL_SCRIPT;
    }
  });
  const [cursorOffset, setCursorOffset] = React.useState(0);
  const [running, setRunning] = React.useState(false);
  const [response, setResponse] = React.useState<EsRawResponse | null>(null);
  const [resView, setResView] = React.useState<'json' | 'table'>('json');
  const [inspectHit, setInspectHit] = React.useState<EsDocHit | null>(null);

  // Guard state for dangerous requests (DELETE / _delete_by_query / _update_by_query)
  const [pendingDangerBlock, setPendingDangerBlock] = React.useState<DevToolBlock | null>(null);
  const [dangerCountPreview, setDangerCountPreview] = React.useState<string | null>(null);
  const [drawerOpen, setDrawerOpen] = React.useState<'history' | 'favorites' | null>(null);

  const [history, setHistory] = React.useState<SavedDevRequest[]>(() => loadSavedList(historyKey));
  const [favorites, setFavorites] = React.useState<SavedDevRequest[]>(() => loadSavedList(favKey));
  const [editingFavId, setEditingFavId] = React.useState<string | null>(null);
  const [editingFavLabel, setEditingFavLabel] = React.useState('');

  React.useEffect(() => {
    try {
      const saved = window.localStorage.getItem(draftKey);
      setEditorText(saved ?? DEFAULT_DEVTOOL_SCRIPT);
    } catch {
      setEditorText(DEFAULT_DEVTOOL_SCRIPT);
    }
    setCursorOffset(0);
    setResponse(null);
    setHistory(loadSavedList(historyKey));
    setFavorites(loadSavedList(favKey));
  }, [assetId, draftKey, historyKey, favKey]);

  React.useEffect(() => {
    try {
      window.localStorage.setItem(draftKey, editorText);
    } catch {
      // ignore storage quota
    }
  }, [draftKey, editorText]);

  React.useEffect(() => {
    if (!initialRequest) return;
    setEditorText((prev) => `${initialRequest}\n\n${prev}`);
    setCursorOffset(0);
    onConsumeInitialRequest?.();
  }, [initialRequest, onConsumeInitialRequest]);

  const nonSystemIndices = React.useMemo(
    () => indices.filter((i) => !i.isSystem),
    [indices],
  );

  const blocks = React.useMemo(() => parseDevToolBlocks(editorText), [editorText]);
  const activeBlock = React.useMemo(
    () => findActiveBlock(blocks, cursorOffset),
    [blocks, cursorOffset],
  );

  function startSplitResize(e: React.MouseEvent) {
    e.preventDefault();
    const container = splitContainerRef.current;
    if (!container) return;
    const rect = container.getBoundingClientRect();
    if (rect.width <= 0) return;

    let latestPct = splitPct;
    const onMove = (ev: MouseEvent) => {
      const rawPct = ((ev.clientX - rect.left) / rect.width) * 100;
      latestPct = Math.max(25, Math.min(75, Math.round(rawPct * 10) / 10));
      setSplitPct(latestPct);
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      try {
        window.localStorage.setItem(SPLIT_STORAGE_KEY, String(latestPct));
      } catch {
        // ignore
      }
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  }

  function saveToHistory(block: DevToolBlock) {
    const snippet = block.body
      ? `${block.method} ${block.path}\n${block.body}`
      : `${block.method} ${block.path}`;
    const next: SavedDevRequest[] = [
      {
        id: `${Date.now()}`,
        label: `${block.method} ${block.path}`,
        content: snippet,
        ts: Date.now(),
      },
      ...history.filter((h) => h.content !== snippet),
    ].slice(0, 30);
    setHistory(next);
    try {
      window.localStorage.setItem(historyKey, JSON.stringify(next));
    } catch {
      // ignore storage quota
    }
  }

  function removeHistoryItem(id: string) {
    const next = history.filter((h) => h.id !== id);
    setHistory(next);
    try {
      window.localStorage.setItem(historyKey, JSON.stringify(next));
    } catch {
      // ignore
    }
  }

  function clearAllHistory() {
    setHistory([]);
    try {
      window.localStorage.removeItem(historyKey);
    } catch {
      // ignore
    }
  }

  function handleSaveFavorite() {
    if (!activeBlock) return;
    const snippet = activeBlock.body
      ? `${activeBlock.method} ${activeBlock.path}\n${activeBlock.body}`
      : `${activeBlock.method} ${activeBlock.path}`;
    const existing = favorites.find((f) => f.content === snippet);
    const id = existing?.id ?? `${Date.now()}`;
    const next: SavedDevRequest[] = [
      {
        id,
        label: existing?.label ?? `${activeBlock.method} ${activeBlock.path}`,
        content: snippet,
        ts: Date.now(),
      },
      ...favorites.filter((f) => f.content !== snippet),
    ].slice(0, 40);
    setFavorites(next);
    try {
      window.localStorage.setItem(favKey, JSON.stringify(next));
    } catch {
      // ignore
    }
    onNotify('已收藏当前请求块');
  }

  function removeFavoriteItem(id: string) {
    const next = favorites.filter((f) => f.id !== id);
    setFavorites(next);
    try {
      window.localStorage.setItem(favKey, JSON.stringify(next));
    } catch {
      // ignore
    }
  }

  function commitFavoriteRename(id: string) {
    const trimmed = editingFavLabel.trim();
    if (!trimmed) {
      setEditingFavId(null);
      return;
    }
    const next = favorites.map((f) => (f.id === id ? { ...f, label: trimmed } : f));
    setFavorites(next);
    setEditingFavId(null);
    try {
      window.localStorage.setItem(favKey, JSON.stringify(next));
    } catch {
      // ignore
    }
  }

  function isDangerousBlock(block: DevToolBlock): boolean {
    const p = block.path.split('?')[0].toLowerCase();
    return (
      block.method === 'DELETE' ||
      p.includes('_delete_by_query') ||
      p.includes('_update_by_query')
    );
  }

  async function executeBlock(block: DevToolBlock, bypassDangerCheck = false) {
    if (readOnly && !['GET', 'HEAD', 'OPTIONS'].includes(block.method)) {
      const p = block.path.split('?')[0].toLowerCase();
      const isReadonlyPost =
        block.method === 'POST' &&
        (p.endsWith('/_search') ||
          p.endsWith('/_msearch') ||
          p.endsWith('/_count') ||
          p.endsWith('/_explain') ||
          p.endsWith('/_sql') ||
          p.endsWith('/_analyze') ||
          p.endsWith('/_mget'));
      if (!isReadonlyPost) {
        onNotify('当前处于只读保护模式，禁止执行写入/删除请求', 'error');
        return;
      }
    }

    if (!bypassDangerCheck && isDangerousBlock(block)) {
      setPendingDangerBlock(block);
      setDangerCountPreview(null);
      return;
    }

    setPendingDangerBlock(null);
    setRunning(true);
    try {
      const resp = await opsApi.esRawRequest(accessKey, assetId, {
        method: block.method,
        path: block.path,
        body: block.body || undefined,
      });
      setResponse(resp);
      saveToHistory(block);
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setRunning(false);
    }
  }

  async function previewDeleteByQueryCount() {
    if (!pendingDangerBlock) return;
    const p = pendingDangerBlock.path.split('?')[0];
    const countPath = p
      .replace(/_delete_by_query$/i, '_count')
      .replace(/_update_by_query$/i, '_count');
    try {
      let countBody: string | undefined;
      if (pendingDangerBlock.body) {
        const parsed = JSON.parse(pendingDangerBlock.body) as Record<string, unknown>;
        countBody = parsed.query ? JSON.stringify({ query: parsed.query }) : pendingDangerBlock.body;
      }
      const res = await opsApi.esRawRequest(accessKey, assetId, {
        method: 'POST',
        path: countPath,
        body: countBody,
      });
      const jsonObj = res.bodyJson as Record<string, unknown> | undefined;
      const cnt = jsonObj && typeof jsonObj.count === 'number' ? jsonObj.count : null;
      setDangerCountPreview(cnt !== null ? `预计影响文档数：${cnt}` : res.bodyText);
    } catch (err) {
      setDangerCountPreview(`影响预览失败: ${formatOpsError(err)}`);
    }
  }

  function handleFormatJson() {
    if (!activeBlock || !activeBlock.body) return;
    try {
      const parsed = JSON.parse(activeBlock.body);
      const formatted = JSON.stringify(parsed, null, 2);
      const lines = editorText.split('\n');
      const nextLines = [
        ...lines.slice(0, activeBlock.startLine + 1),
        formatted,
        ...lines.slice(activeBlock.endLine + 1),
      ];
      setEditorText(nextLines.join('\n'));
    } catch (err) {
      onNotify(
        err instanceof SyntaxError ? `JSON 格式错误: ${err.message}` : '无法格式化请求体',
        'error',
      );
    }
  }

  function handleCopyCurl() {
    if (!activeBlock) return;
    const curl = buildEsCurlCommand(endpointUrl, activeBlock);
    void navigator.clipboard.writeText(curl);
    onNotify('已复制当前请求块的 cURL 命令');
  }

  const responseHits: EsDocHit[] = React.useMemo(() => {
    const bj = response?.bodyJson as Record<string, unknown> | undefined;
    const hitsObj = bj?.hits as Record<string, unknown> | undefined;
    const arr = hitsObj?.hits;
    return Array.isArray(arr) ? (arr as EsDocHit[]) : [];
  }, [response]);

  const hitColumns = React.useMemo(
    () => flattenSourceColumns(responseHits),
    [responseHits],
  );

  return (
    <div className="flex h-full min-h-0 w-full flex-col gap-2.5 p-3">
      {/* Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5">
          <Button
            type="button"
            size="sm"
            className="h-8 text-xs"
            disabled={!activeBlock || running}
            onClick={() => activeBlock && void executeBlock(activeBlock)}
          >
            {running ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Play className="h-3.5 w-3.5" />}
            运行当前块 {activeBlock ? `(${activeBlock.method} ${activeBlock.path})` : ''}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={!activeBlock?.body}
            onClick={handleFormatJson}
            title="格式化 JSON (Ctrl/Cmd + Shift + F)"
          >
            <Sparkles className="h-3.5 w-3.5" />
            格式化
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={!activeBlock}
            onClick={handleCopyCurl}
            title="复制为 cURL 命令"
          >
            <Copy className="h-3.5 w-3.5" />
            cURL
          </Button>
          <Select
            value=""
            onChange={(e) => {
              const picked = PRESET_TEMPLATES.find((t) => t.label === e.target.value);
              if (picked) {
                setEditorText((prev) => `${picked.snippet}\n\n${prev}`);
                setCursorOffset(0);
              }
            }}
            className="h-8 w-36 text-xs"
          >
            <option value="">插入模板…</option>
            {PRESET_TEMPLATES.map((t) => (
              <option key={t.label} value={t.label}>
                {t.label}
              </option>
            ))}
          </Select>
          {nonSystemIndices.length > 0 && (
            <Select
              value=""
              onChange={(e) => {
                const idx = e.target.value;
                if (!idx) return;
                const snippet = `POST /${idx}/_search\n{\n  "size": 20,\n  "query": {\n    "match_all": {}\n  }\n}`;
                setEditorText((prev) => `${snippet}\n\n${prev}`);
                setCursorOffset(0);
              }}
              className="h-8 w-40 font-mono text-xs"
            >
              <option value="">按索引插入查询…</option>
              {nonSystemIndices.map((idx) => (
                <option key={idx.index} value={idx.index}>
                  {idx.index}
                </option>
              ))}
            </Select>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-8 px-2 text-xs text-muted-foreground"
            onClick={() => {
              setEditorText(DEFAULT_DEVTOOL_SCRIPT);
              setCursorOffset(0);
            }}
            title="重置脚本为默认示例"
          >
            <RotateCcw className="h-3.5 w-3.5" />
            示例
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={!activeBlock}
            onClick={handleSaveFavorite}
          >
            <Bookmark className="h-3.5 w-3.5" />
            收藏
          </Button>
          <Button
            type="button"
            size="sm"
            variant={drawerOpen === 'favorites' ? 'secondary' : 'outline'}
            className="h-8 text-xs"
            onClick={() => setDrawerOpen((d) => (d === 'favorites' ? null : 'favorites'))}
          >
            收藏夹 ({favorites.length})
          </Button>
          <Button
            type="button"
            size="sm"
            variant={drawerOpen === 'history' ? 'secondary' : 'outline'}
            className="h-8 text-xs"
            onClick={() => setDrawerOpen((d) => (d === 'history' ? null : 'history'))}
          >
            <History className="h-3.5 w-3.5" />
            历史 ({history.length})
          </Button>
        </div>
      </div>

      {/* Danger confirmation bar */}
      {pendingDangerBlock && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/50 bg-amber-500/12 px-3 py-2 text-xs">
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 shrink-0 text-amber-500" />
            <span>
              高危变更确认：即将执行{' '}
              <code className="font-mono font-semibold">
                {pendingDangerBlock.method} {pendingDangerBlock.path}
              </code>
              {dangerCountPreview && (
                <strong className="ml-2 text-amber-700 dark:text-amber-300">
                  {dangerCountPreview}
                </strong>
              )}
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            {(pendingDangerBlock.path.toLowerCase().includes('_delete_by_query') ||
              pendingDangerBlock.path.toLowerCase().includes('_update_by_query')) && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                onClick={() => void previewDeleteByQueryCount()}
              >
                预览影响数 (_count)
              </Button>
            )}
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 text-xs"
              onClick={() => setPendingDangerBlock(null)}
            >
              取消
            </Button>
            <Button
              type="button"
              size="sm"
              variant="destructive"
              className="h-7 text-xs"
              onClick={() => void executeBlock(pendingDangerBlock, true)}
            >
              确认执行
            </Button>
          </div>
        </div>
      )}

      {/* History / Favorites drawer */}
      {drawerOpen && (
        <div className="max-h-48 overflow-y-auto rounded-lg border border-border/75 bg-muted/30 p-2 text-xs">
          <div className="mb-1.5 flex items-center justify-between px-1">
            <span className="text-[11px] font-medium text-muted-foreground">
              {drawerOpen === 'favorites' ? '已收藏请求块（点击插入顶部）' : '最近执行历史'}
            </span>
            {drawerOpen === 'history' && history.length > 0 && (
              <button
                type="button"
                onClick={clearAllHistory}
                className="inline-flex items-center gap-1 text-[11px] text-destructive hover:underline"
              >
                <Trash2 className="h-3 w-3" />
                清空历史
              </button>
            )}
          </div>

          {(drawerOpen === 'history' ? history : favorites).length === 0 ? (
            <div className="py-4 text-center text-muted-foreground">暂无记录</div>
          ) : (
            <div className="space-y-1">
              {(drawerOpen === 'history' ? history : favorites).map((item) => (
                <div
                  key={item.id}
                  className="flex items-center justify-between gap-2 rounded px-2 py-1 hover:bg-muted/60"
                >
                  {drawerOpen === 'favorites' && editingFavId === item.id ? (
                    <form
                      onSubmit={(e) => {
                        e.preventDefault();
                        commitFavoriteRename(item.id);
                      }}
                      className="flex flex-1 items-center gap-1"
                    >
                      <Input
                        value={editingFavLabel}
                        onChange={(e) => setEditingFavLabel(e.target.value)}
                        className="h-6 flex-1 text-xs"
                        autoFocus
                      />
                      <Button type="submit" size="sm" variant="ghost" className="h-6 px-1.5">
                        <Check className="h-3 w-3 text-emerald-500" />
                      </Button>
                    </form>
                  ) : (
                    <button
                      type="button"
                      className="min-w-0 flex-1 truncate text-left font-mono hover:text-primary"
                      onClick={() => {
                        setEditorText((prev) => `${item.content}\n\n${prev}`);
                        setCursorOffset(0);
                        setDrawerOpen(null);
                      }}
                    >
                      {item.label}
                    </button>
                  )}

                  <div className="flex shrink-0 items-center gap-1.5">
                    <span className="text-[10.5px] text-muted-foreground">
                      {new Date(item.ts).toLocaleTimeString('zh-CN', { hour12: false })}
                    </span>
                    {drawerOpen === 'favorites' && editingFavId !== item.id && (
                      <button
                        type="button"
                        onClick={() => {
                          setEditingFavId(item.id);
                          setEditingFavLabel(item.label);
                        }}
                        className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                        title="重命名收藏"
                      >
                        <Edit3 className="h-3 w-3" />
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() =>
                        drawerOpen === 'history'
                          ? removeHistoryItem(item.id)
                          : removeFavoriteItem(item.id)
                      }
                      className="rounded px-1 text-muted-foreground hover:bg-destructive/15 hover:text-destructive"
                      title="删除此记录"
                    >
                      ×
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {/* Resizable Split Editor + Response */}
      <div
        ref={splitContainerRef}
        style={{ '--es-devtool-left': `${splitPct}%` } as React.CSSProperties}
        className="flex min-h-0 flex-1 flex-col gap-3 lg:flex-row lg:gap-0"
      >
        {/* Left Editor */}
        <div className="flex min-h-[220px] flex-1 flex-col overflow-hidden rounded-lg border border-border/75 bg-card lg:min-h-0 lg:flex-none lg:w-[var(--es-devtool-left)]">
          <div className="flex items-center justify-between border-b border-border/60 bg-muted/40 px-3 py-1.5 text-[11px] text-muted-foreground">
            <span>
              REST 控制台（Ctrl/Cmd+Enter 运行 · Tab 缩进 · {blocks.length} 个请求块）
            </span>
            {readOnly && (
              <span className="inline-flex items-center gap-1 text-amber-600 dark:text-amber-400">
                <Lock className="h-3 w-3" /> 只读保护
              </span>
            )}
          </div>
          <EsDevToolEditor
            value={editorText}
            onChange={setEditorText}
            onCursorChange={setCursorOffset}
            blocks={blocks}
            activeBlock={activeBlock}
            onExecuteBlock={(b) => void executeBlock(b)}
            onFormatActiveBlock={handleFormatJson}
            disabled={running}
          />
        </div>

        {/* Drag Resizer Handle (desktop lg+) */}
        <div
          onMouseDown={startSplitResize}
          className="mx-1 hidden w-1.5 shrink-0 cursor-col-resize rounded transition-colors hover:bg-primary/40 active:bg-primary lg:block"
          title="拖拽调整编辑器/响应面板比例"
        />

        {/* Right Response */}
        <div className="flex min-h-[220px] min-w-0 flex-1 flex-col overflow-hidden rounded-lg border border-border/75 bg-card lg:min-h-0">
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 bg-muted/40 px-3 py-1.5 text-xs">
            <div className="flex items-center gap-1.5">
              {response ? (
                <>
                  <Badge
                    variant="outline"
                    className={cn(
                      'font-mono text-[11px]',
                      response.statusCode < 300
                        ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-600'
                        : response.statusCode < 400
                          ? 'border-amber-500/35 bg-amber-500/10 text-amber-600'
                          : 'border-rose-500/35 bg-rose-500/10 text-rose-600',
                    )}
                  >
                    HTTP {response.statusCode}
                  </Badge>
                  <Badge variant="outline" className="font-mono text-[11px]">
                    {response.elapsedMs} ms
                  </Badge>
                  {response.viaTunnel && (
                    <Badge variant="outline" className="text-[11px]">
                      隧道
                    </Badge>
                  )}
                  {response.truncated && (
                    <Badge variant="outline" className="text-[11px] text-amber-600">
                      已截断 (4MiB)
                    </Badge>
                  )}
                </>
              ) : (
                <span className="text-[11px] text-muted-foreground">等待执行请求…</span>
              )}
            </div>
            <div className="flex items-center gap-1">
              {responseHits.length > 0 && (
                <>
                  <Button
                    type="button"
                    size="sm"
                    variant={resView === 'json' ? 'secondary' : 'ghost'}
                    className="h-6 px-2 text-[11px]"
                    onClick={() => setResView('json')}
                  >
                    <FileJson className="h-3 w-3" />
                    JSON
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant={resView === 'table' ? 'secondary' : 'ghost'}
                    className="h-6 px-2 text-[11px]"
                    onClick={() => setResView('table')}
                  >
                    <Table2 className="h-3 w-3" />
                    Hits ({responseHits.length})
                  </Button>
                  {resView === 'table' && (
                    <>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-6 px-1.5 text-[11px]"
                        onClick={() =>
                          exportDocsAsCsv('devtool-hits', responseHits, hitColumns)
                        }
                        title="导出 Hits 为 CSV"
                      >
                        CSV
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-6 px-1.5 text-[11px]"
                        onClick={() => exportDocsAsJson('devtool-hits', responseHits)}
                        title="导出 Hits 为 JSON"
                      >
                        JSON
                      </Button>
                    </>
                  )}
                </>
              )}
              {response && (
                <>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => {
                      void navigator.clipboard.writeText(
                        response.bodyJson !== undefined && response.bodyJson !== null
                          ? JSON.stringify(response.bodyJson, null, 2)
                          : response.bodyText,
                      );
                      onNotify('响应已复制');
                    }}
                    title="复制响应正文"
                  >
                    <Copy className="h-3 w-3" />
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => {
                      const content =
                        response.bodyJson !== undefined && response.bodyJson !== null
                          ? JSON.stringify(response.bodyJson, null, 2)
                          : response.bodyText;
                      const blob = new Blob([content], { type: 'application/json;charset=utf-8' });
                      const url = URL.createObjectURL(blob);
                      const a = document.createElement('a');
                      a.href = url;
                      a.download = `es-response-${Date.now()}.json`;
                      document.body.appendChild(a);
                      a.click();
                      document.body.removeChild(a);
                      URL.revokeObjectURL(url);
                    }}
                    title="下载响应文件"
                  >
                    <Download className="h-3 w-3" />
                  </Button>
                </>
              )}
            </div>
          </div>

          <div className="min-h-0 flex-1 overflow-auto">
            {!response ? (
              <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
                在左侧输入 REST 请求后按 Ctrl/Cmd + Enter 或点击行号旁 ▶ 执行
              </div>
            ) : resView === 'table' && responseHits.length > 0 ? (
              <table className="w-full border-collapse text-left text-xs">
                <thead className="sticky top-0 z-10 border-b border-border/80 bg-muted/85 text-[11px] font-medium text-muted-foreground">
                  <tr>
                    <th className="px-2.5 py-2 font-mono">_index</th>
                    <th className="px-2.5 py-2 font-mono">_id</th>
                    {hitColumns.map((col) => (
                      <th key={col} className="max-w-[200px] truncate px-2.5 py-2 font-mono">
                        {col}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {responseHits.map((h) => (
                    <tr
                      key={`${h._index}:${h._id}`}
                      onClick={() => setInspectHit(h)}
                      className="cursor-pointer border-b border-border/50 hover:bg-muted/35"
                    >
                      <td className="px-2.5 py-1.5 font-mono text-muted-foreground">{h._index}</td>
                      <td className="px-2.5 py-1.5 font-mono text-primary">{h._id}</td>
                      {hitColumns.map((col) => (
                        <td
                          key={col}
                          className="max-w-[200px] truncate px-2.5 py-1.5 font-mono text-[11.5px]"
                        >
                          {formatCellPreview(getNestedValue(h._source, col))}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : response.bodyJson !== undefined && response.bodyJson !== null ? (
              <EsJsonViewer
                value={response.bodyJson}
                onNotify={onNotify}
                className="h-full border-0"
              />
            ) : (
              <pre className="p-3 font-mono text-xs leading-relaxed">
                {response.bodyText}
              </pre>
            )}
          </div>
        </div>
      </div>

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
