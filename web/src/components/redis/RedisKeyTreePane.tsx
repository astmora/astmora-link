import * as React from 'react';
import {
  CheckSquare,
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  Equal,
  Filter,
  Folder,
  FolderOpen,
  KeyRound,
  List,
  Loader2,
  Network,
  Plus,
  Search,
  Square,
  Tag,
  Timer,
  Trash2,
  X,
} from 'lucide-react';
import type { RedisKeySummary } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import { Input, Select } from '../ui/input';
import {
  buildKeyTree,
  collectFolderIds,
  collectLeafKeys,
  keyTypeBadgeClass,
  REDIS_TYPE_OPTIONS,
  type KeyTreeNode,
} from './types';

interface RedisKeyTreePaneProps {
  keys: RedisKeySummary[];
  knownTypes: Record<string, string>;
  totalDbKeys: number;
  nextCursor: string;
  scanVersion: number;
  scanning: boolean;
  selectedKey: string | null;
  pattern: string;
  typeFilter: string;
  exactMatch: boolean;
  fetchMeta: boolean;
  separator: string;
  readOnly: boolean;
  style?: React.CSSProperties;
  className?: string;
  onPatternChange: (val: string) => void;
  onTypeFilterChange: (val: string) => void;
  onExactMatchChange: (val: boolean) => void;
  onFetchMetaChange: (val: boolean) => void;
  onScan: (
    cursor?: number,
    append?: boolean,
    overridePattern?: string,
    overrideType?: string,
    overrideExact?: boolean,
  ) => void;
  onScanBatchMore: () => void;
  onSelectKey: (key: string) => void;
  onNewKeyWithPrefix: (prefix: string) => void;
  onRenameKeyRequest: (key: string) => void;
  onDeleteKey: (key: string) => void;
  onDeletePattern: (pattern: string) => void;
  onBatchDeleteKeys: (keys: string[]) => void;
  onBatchTtlKeys: (keys: string[]) => void;
  onExportKeys: (keys: string[]) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function RedisKeyTreePane({
  keys,
  knownTypes,
  totalDbKeys,
  nextCursor,
  scanVersion,
  scanning,
  selectedKey,
  pattern,
  typeFilter,
  exactMatch,
  fetchMeta,
  separator,
  readOnly,
  style,
  className,
  onPatternChange,
  onTypeFilterChange,
  onExactMatchChange,
  onFetchMetaChange,
  onScan,
  onScanBatchMore,
  onSelectKey,
  onNewKeyWithPrefix,
  onRenameKeyRequest,
  onDeleteKey,
  onDeletePattern,
  onBatchDeleteKeys,
  onBatchTtlKeys,
  onExportKeys,
  onNotify,
}: RedisKeyTreePaneProps) {
  const [viewMode, setViewMode] = React.useState<'tree' | 'flat'>('tree');
  const [expanded, setExpanded] = React.useState<Set<string>>(() => new Set());
  const [checkMode, setCheckMode] = React.useState(false);
  const [checkedKeys, setCheckedKeys] = React.useState<Set<string>>(() => new Set());
  const [contextMenu, setContextMenu] = React.useState<{
    x: number;
    y: number;
    node: KeyTreeNode;
  } | null>(null);
  const listContainerRef = React.useRef<HTMLDivElement | null>(null);

  const treeNodes = React.useMemo(() => buildKeyTree(keys, separator), [keys, separator]);

  // Auto-expand initial folders cleanly on fresh scans (cursor=0) without overriding manual collapse on load-more
  React.useEffect(() => {
    if (keys.length === 0) {
      setExpanded(new Set());
      return;
    }
    if (keys.length <= 30) {
      setExpanded(new Set(collectFolderIds(treeNodes)));
      return;
    }
    const topFolders = treeNodes.filter((n) => n.kind === 'folder').map((n) => n.id);
    if (topFolders.length >= 1 && topFolders.length <= 10) {
      setExpanded(new Set(topFolders));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scanVersion]);

  // Prune checked keys if list refreshes
  React.useEffect(() => {
    if (keys.length === 0) {
      setCheckedKeys(new Set());
      return;
    }
    setCheckedKeys((prev) => {
      if (prev.size === 0) return prev;
      const valid = new Set(keys.map((k) => k.key));
      const next = new Set<string>();
      for (const k of prev) {
        if (valid.has(k)) next.add(k);
      }
      return next;
    });
  }, [keys]);

  React.useEffect(() => {
    if (!contextMenu) return;
    const close = () => setContextMenu(null);
    window.addEventListener('click', close);
    window.addEventListener('blur', close);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('blur', close);
    };
  }, [contextMenu]);

  const visibleLeafKeys = React.useMemo(() => {
    if (viewMode === 'flat') return keys.map((k) => k.key);
    const out: string[] = [];
    const walk = (nodes: KeyTreeNode[]) => {
      for (const n of nodes) {
        if (n.kind === 'key') {
          out.push(n.fullKey);
        } else if (expanded.has(n.id)) {
          walk(n.children);
        }
      }
    };
    walk(treeNodes);
    return out;
  }, [expanded, keys, treeNodes, viewMode]);

  const toggleExpand = (id: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const toggleCheckKey = (key: string) => {
    setCheckedKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const toggleCheckFolder = (node: KeyTreeNode) => {
    const leaves = collectLeafKeys(node);
    if (leaves.length === 0) return;
    setCheckedKeys((prev) => {
      const next = new Set(prev);
      const allSelected = leaves.every((k) => next.has(k));
      for (const k of leaves) {
        if (allSelected) next.delete(k);
        else next.add(k);
      }
      return next;
    });
  };

  const allFolderIds = React.useMemo(() => collectFolderIds(treeNodes), [treeNodes]);
  const allExpanded = allFolderIds.length > 0 && allFolderIds.every((id) => expanded.has(id));

  const handleToggleExpandAll = () => {
    if (allExpanded) {
      setExpanded(new Set());
    } else {
      setExpanded(new Set(allFolderIds));
    }
  };

  const copyText = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      onNotify(`已复制${label}`);
    } catch {
      onNotify('复制失败', 'error');
    }
  };

  const scrollKeyIntoView = (keyName: string) => {
    window.requestAnimationFrame(() => {
      const container = listContainerRef.current;
      if (!container) return;
      const nodes = container.querySelectorAll<HTMLElement>('[data-redis-key]');
      for (const el of nodes) {
        if (el.dataset.redisKey === keyName) {
          el.scrollIntoView({ block: 'nearest' });
          break;
        }
      }
    });
  };

  const handleTreeKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (visibleLeafKeys.length === 0) return;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      const idx = selectedKey ? visibleLeafKeys.indexOf(selectedKey) : -1;
      const nextKey = visibleLeafKeys[Math.min(visibleLeafKeys.length - 1, idx + 1)];
      if (nextKey) {
        onSelectKey(nextKey);
        scrollKeyIntoView(nextKey);
      }
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      const idx = selectedKey ? visibleLeafKeys.indexOf(selectedKey) : visibleLeafKeys.length;
      const nextKey = visibleLeafKeys[Math.max(0, idx - 1)];
      if (nextKey) {
        onSelectKey(nextKey);
        scrollKeyIntoView(nextKey);
      }
    } else if (e.key === 'F2' && selectedKey && !readOnly) {
      e.preventDefault();
      onRenameKeyRequest(selectedKey);
    } else if (e.key === 'Delete' && selectedKey && !readOnly) {
      e.preventDefault();
      onDeleteKey(selectedKey);
    }
  };

  const progressPct =
    totalDbKeys > 0 ? Math.min(100, Math.round((keys.length / totalDbKeys) * 100)) : 100;

  const checkedList = Array.from(checkedKeys);

  const renderTypeBadge = (key: string, summary?: RedisKeySummary) => {
    const t = summary?.keyType || knownTypes[key] || '';
    if (!t) return null;
    return (
      <span
        className={cn(
          'shrink-0 rounded border px-1 py-0.2 font-mono text-[9.5px] uppercase leading-tight',
          keyTypeBadgeClass(t),
        )}
      >
        {t}
      </span>
    );
  };

  const renderTreeNode = (node: KeyTreeNode, depth: number): React.ReactNode => {
    if (node.kind === 'folder') {
      const isOpen = expanded.has(node.id);
      const leaves = checkMode ? collectLeafKeys(node) : [];
      const allChecked =
        checkMode && leaves.length > 0 && leaves.every((k) => checkedKeys.has(k));
      const someChecked =
        checkMode && !allChecked && leaves.some((k) => checkedKeys.has(k));
      const prefixWithSep = `${node.fullKey}${separator || ':'}`;

      return (
        <div key={node.id}>
          <div
            onClick={() => toggleExpand(node.id)}
            onContextMenu={(e) => {
              e.preventDefault();
              setContextMenu({ x: e.clientX, y: e.clientY, node });
            }}
            style={{ paddingLeft: `${depth * 14 + 6}px` }}
            className="group flex cursor-pointer items-center justify-between gap-1 rounded px-1.5 py-1 text-xs hover:bg-accent/60"
          >
            <div className="flex min-w-0 items-center gap-1">
              {checkMode && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    toggleCheckFolder(node);
                  }}
                  className="shrink-0 text-muted-foreground hover:text-primary"
                >
                  {allChecked ? (
                    <CheckSquare className="h-3.5 w-3.5 text-primary" />
                  ) : someChecked ? (
                    <CheckSquare className="h-3.5 w-3.5 text-primary/50" />
                  ) : (
                    <Square className="h-3.5 w-3.5" />
                  )}
                </button>
              )}
              {isOpen ? (
                <ChevronDown className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              ) : (
                <ChevronRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              )}
              {isOpen ? (
                <FolderOpen className="h-3.5 w-3.5 shrink-0 text-amber-500/85" />
              ) : (
                <Folder className="h-3.5 w-3.5 shrink-0 text-amber-500/85" />
              )}
              <span className="truncate font-mono font-medium text-foreground/90">
                {node.label}
              </span>
            </div>

            <div className="flex shrink-0 items-center gap-1">
              <div className="hidden items-center gap-0.5 group-hover:flex">
                {!readOnly && (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      onNewKeyWithPrefix(prefixWithSep);
                    }}
                    className="rounded p-0.5 text-muted-foreground hover:bg-background hover:text-foreground"
                    title={`在 ${prefixWithSep} 下新建键`}
                  >
                    <Plus className="h-3 w-3" />
                  </button>
                )}
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    const p = `${prefixWithSep}*`;
                    onPatternChange(p);
                    onExactMatchChange(false);
                    onScan(0, false, p, typeFilter, false);
                  }}
                  className="rounded p-0.5 text-muted-foreground hover:bg-background hover:text-foreground"
                  title={`仅扫描 ${prefixWithSep}*`}
                >
                  <Filter className="h-3 w-3" />
                </button>
              </div>
              <span className="rounded bg-muted/80 px-1.5 py-0.2 font-mono text-[10px] text-muted-foreground">
                {node.keyCount}
              </span>
            </div>
          </div>

          {isOpen && node.children.map((child) => renderTreeNode(child, depth + 1))}
        </div>
      );
    }

    const active = selectedKey === node.fullKey;
    const isChecked = checkMode && checkedKeys.has(node.fullKey);
    return (
      <div
        key={node.id}
        data-redis-key={node.fullKey}
        onClick={() => {
          if (checkMode) {
            toggleCheckKey(node.fullKey);
          } else {
            onSelectKey(node.fullKey);
          }
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          setContextMenu({ x: e.clientX, y: e.clientY, node });
        }}
        style={{ paddingLeft: `${depth * 14 + 10}px` }}
        className={cn(
          'group flex cursor-pointer items-center justify-between gap-1.5 rounded px-1.5 py-1 text-xs transition-colors',
          active
            ? 'bg-primary/14 font-medium text-foreground'
            : 'text-foreground/85 hover:bg-accent/60',
        )}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          {checkMode ? (
            <span className="shrink-0 text-muted-foreground">
              {isChecked ? (
                <CheckSquare className="h-3.5 w-3.5 text-primary" />
              ) : (
                <Square className="h-3.5 w-3.5" />
              )}
            </span>
          ) : (
            <KeyRound className="h-3 w-3 shrink-0 text-muted-foreground/70" />
          )}
          <span className="truncate font-mono" title={node.fullKey}>
            {node.label}
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {!checkMode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                void copyText(node.fullKey, 'Key 名');
              }}
              className="hidden rounded p-0.5 text-muted-foreground hover:bg-background hover:text-foreground group-hover:inline-flex"
              title="复制 Key 名"
            >
              <Copy className="h-2.5 w-2.5" />
            </button>
          )}
          {renderTypeBadge(node.fullKey, node.keySummary)}
        </div>
      </div>
    );
  };

  return (
    <div
      style={style}
      className={cn('relative flex shrink-0 flex-col border-r bg-card/50', className)}
    >
      {/* Search + Type Filter */}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          onScan(0, false);
        }}
        className="space-y-1.5 border-b p-2"
      >
        <div className="flex items-center gap-1">
          <div className="relative flex-1">
            <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
            <Input
              value={pattern}
              onChange={(e) => onPatternChange(e.target.value)}
              placeholder={exactMatch ? '精确 Key 名' : 'SCAN 模式，如 user:*'}
              className="h-7 pl-7 pr-7 font-mono text-xs"
            />
            {pattern && pattern !== '*' && (
              <button
                type="button"
                onClick={() => {
                  onPatternChange('*');
                  onExactMatchChange(false);
                  onScan(0, false, '*', typeFilter, false);
                }}
                className="absolute right-1.5 top-1.5 rounded p-0.5 text-muted-foreground hover:text-foreground"
                title="清空过滤"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
          <Button
            type="button"
            size="icon"
            variant={exactMatch ? 'default' : 'outline'}
            className="h-7 w-7 shrink-0"
            onClick={() => {
              const next = !exactMatch;
              onExactMatchChange(next);
              if (pattern.trim() && pattern.trim() !== '*') {
                onScan(0, false, pattern, typeFilter, next);
              }
            }}
            title="精确匹配 (EXISTS O(1) 秒查)"
          >
            <Equal className="h-3.5 w-3.5" />
          </Button>
          <Button
            type="submit"
            size="sm"
            variant="secondary"
            className="h-7 px-2 text-xs"
            disabled={scanning}
          >
            扫描
          </Button>
        </div>

        <div className="flex items-center justify-between gap-1.5">
          <Select
            value={typeFilter}
            onChange={(e) => {
              const next = e.target.value;
              onTypeFilterChange(next);
              onScan(0, false, pattern, next, exactMatch);
            }}
            className="h-6 flex-1 font-mono text-[11px]"
          >
            {REDIS_TYPE_OPTIONS.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </Select>

          <div className="flex items-center gap-0.5">
            <Button
              type="button"
              size="icon"
              variant={fetchMeta ? 'secondary' : 'ghost'}
              className="h-6 w-6"
              onClick={() => onFetchMetaChange(!fetchMeta)}
              title={
                fetchMeta
                  ? '已开启扫描时预查 TYPE 标签（大库略慢）'
                  : '大库默认懒加载类型，点击强制预查 TYPE 标签'
              }
            >
              <Tag className={cn('h-3 w-3', fetchMeta && 'text-primary')} />
            </Button>
            <Button
              type="button"
              size="icon"
              variant={viewMode === 'tree' ? 'secondary' : 'ghost'}
              className="h-6 w-6"
              onClick={() => setViewMode('tree')}
              title="命名空间树视图"
            >
              <Network className="h-3 w-3" />
            </Button>
            <Button
              type="button"
              size="icon"
              variant={viewMode === 'flat' ? 'secondary' : 'ghost'}
              className="h-6 w-6"
              onClick={() => setViewMode('flat')}
              title="扁平列表视图"
            >
              <List className="h-3 w-3" />
            </Button>
            {viewMode === 'tree' && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-1.5 text-[10.5px] text-muted-foreground"
                onClick={handleToggleExpandAll}
                title={allExpanded ? '折叠全部' : '展开全部'}
              >
                {allExpanded ? '折叠' : '展开'}
              </Button>
            )}
            <Button
              type="button"
              size="icon"
              variant={checkMode ? 'default' : 'ghost'}
              className="h-6 w-6"
              onClick={() => {
                setCheckMode((v) => !v);
                setCheckedKeys(new Set());
              }}
              title="多选批量操作"
            >
              <CheckSquare className="h-3 w-3" />
            </Button>
          </div>
        </div>
      </form>

      {/* Progress / Loaded Stats */}
      <div className="border-b bg-muted/20 px-2.5 py-1">
        <div className="flex items-center justify-between font-mono text-[10.5px] text-muted-foreground">
          <span className="inline-flex items-center gap-1.5">
            {scanning && <Loader2 className="h-2.5 w-2.5 animate-spin text-primary" />}
            已加载 {keys.length}
            {totalDbKeys > 0 && pattern === '*' && !typeFilter ? ` / ${totalDbKeys}` : ''}
          </span>
          <span>{nextCursor === '0' ? '已扫完' : `cursor:${nextCursor}`}</span>
        </div>
        {totalDbKeys > 0 && pattern === '*' && !typeFilter && (
          <div className="mt-1 h-1 w-full overflow-hidden rounded-full bg-muted">
            <div
              className="h-full bg-primary/70 transition-all"
              style={{ width: `${progressPct}%` }}
            />
          </div>
        )}
      </div>

      {/* Batch Multi-Select Action Bar */}
      {checkMode && (
        <div className="flex flex-wrap items-center justify-between gap-1 border-b bg-primary/5 px-2 py-1.5 text-[11px]">
          <div className="flex items-center gap-1.5">
            <span className="font-mono font-medium">已选 {checkedList.length}</span>
            <button
              type="button"
              className="text-primary hover:underline"
              onClick={() => setCheckedKeys(new Set(keys.map((k) => k.key)))}
            >
              全选
            </button>
            <button
              type="button"
              className="text-muted-foreground hover:underline"
              onClick={() => setCheckedKeys(new Set())}
            >
              清空
            </button>
          </div>
          <div className="flex items-center gap-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-6 px-1.5 text-[10.5px]"
              disabled={checkedList.length === 0}
              onClick={() => onExportKeys(checkedList)}
              title="导出为 JSON"
            >
              <Download className="h-3 w-3" />
              导出
            </Button>
            {!readOnly && (
              <>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 px-1.5 text-[10.5px]"
                  disabled={checkedList.length === 0}
                  onClick={() => onBatchTtlKeys(checkedList)}
                  title="批量设置 TTL"
                >
                  <Timer className="h-3 w-3" />
                  TTL
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="destructive"
                  className="h-6 px-1.5 text-[10.5px]"
                  disabled={checkedList.length === 0}
                  onClick={() => onBatchDeleteKeys(checkedList)}
                  title="批量 UNLINK 删除"
                >
                  <Trash2 className="h-3 w-3" />
                  删除
                </Button>
              </>
            )}
          </div>
        </div>
      )}

      {/* Key Tree / Flat List (supports ↑/↓/F2/Delete keyboard navigation) */}
      <div
        ref={listContainerRef}
        tabIndex={0}
        onKeyDown={handleTreeKeyDown}
        className="flex-1 overflow-y-auto p-1.5 outline-none focus-visible:ring-1 focus-visible:ring-primary/40"
      >
        {keys.length === 0 ? (
          <div className="py-10 text-center text-xs text-muted-foreground">
            {scanning ? '正在 SCAN 键空间…' : '当前条件未匹配到任何键'}
          </div>
        ) : viewMode === 'tree' ? (
          <div className="space-y-0.5">{treeNodes.map((n) => renderTreeNode(n, 0))}</div>
        ) : (
          <div className="space-y-0.5">
            {keys.map((item) => {
              const active = selectedKey === item.key;
              const isChecked = checkMode && checkedKeys.has(item.key);
              return (
                <div
                  key={item.key}
                  data-redis-key={item.key}
                  onClick={() => (checkMode ? toggleCheckKey(item.key) : onSelectKey(item.key))}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    setContextMenu({
                      x: e.clientX,
                      y: e.clientY,
                      node: {
                        id: `key:${item.key}`,
                        kind: 'key',
                        label: item.key,
                        fullKey: item.key,
                        keySummary: item,
                        keyCount: 1,
                        children: [],
                      },
                    });
                  }}
                  className={cn(
                    'group flex cursor-pointer items-center justify-between gap-2 rounded px-2 py-1 text-xs transition-colors',
                    active
                      ? 'bg-primary/14 font-medium text-foreground'
                      : 'text-foreground/85 hover:bg-accent/60',
                  )}
                >
                  <div className="flex min-w-0 items-center gap-1.5">
                    {checkMode && (
                      <span className="shrink-0">
                        {isChecked ? (
                          <CheckSquare className="h-3.5 w-3.5 text-primary" />
                        ) : (
                          <Square className="h-3.5 w-3.5 text-muted-foreground" />
                        )}
                      </span>
                    )}
                    <span className="truncate font-mono" title={item.key}>
                      {item.key}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    {!checkMode && (
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          void copyText(item.key, 'Key 名');
                        }}
                        className="hidden rounded p-0.5 text-muted-foreground hover:bg-background hover:text-foreground group-hover:inline-flex"
                        title="复制 Key 名"
                      >
                        <Copy className="h-2.5 w-2.5" />
                      </button>
                    )}
                    {renderTypeBadge(item.key, item)}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Pagination Footer */}
      {nextCursor !== '0' && (
        <div className="flex items-center gap-1 border-t bg-card p-1.5">
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-7 flex-1 text-xs text-muted-foreground"
            disabled={scanning}
            onClick={() => onScan(Number(nextCursor) || 0, true)}
          >
            加载下一批
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            disabled={scanning}
            onClick={onScanBatchMore}
            title="继续多轮扫描（单次上限 2000 键）"
          >
            +2000
          </Button>
        </div>
      )}

      {/* Context Menu */}
      {contextMenu && (
        <div
          style={{
            left: Math.min(contextMenu.x, window.innerWidth - 210),
            top: Math.min(contextMenu.y, window.innerHeight - 190),
          }}
          onClick={(e) => e.stopPropagation()}
          className="fixed z-50 w-48 rounded-md border bg-popover p-1 text-xs text-popover-foreground shadow-lg"
        >
          {contextMenu.node.kind === 'folder' ? (
            <>
              {!readOnly && (
                <button
                  type="button"
                  className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-accent"
                  onClick={() => {
                    onNewKeyWithPrefix(`${contextMenu.node.fullKey}${separator || ':'}`);
                    setContextMenu(null);
                  }}
                >
                  <Plus className="h-3.5 w-3.5" />
                  在此前缀下新建键
                </button>
              )}
              <button
                type="button"
                className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-accent"
                onClick={() => {
                  const p = `${contextMenu.node.fullKey}${separator || ':'}*`;
                  onPatternChange(p);
                  onExactMatchChange(false);
                  onScan(0, false, p, typeFilter, false);
                  setContextMenu(null);
                }}
              >
                <Filter className="h-3.5 w-3.5" />
                仅筛选该前缀
              </button>
              <button
                type="button"
                className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-accent"
                onClick={() => {
                  void copyText(contextMenu.node.fullKey, '前缀');
                  setContextMenu(null);
                }}
              >
                <Copy className="h-3.5 w-3.5" />
                复制前缀
              </button>
              {!readOnly && (
                <button
                  type="button"
                  className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-destructive hover:bg-destructive/10"
                  onClick={() => {
                    onDeletePattern(`${contextMenu.node.fullKey}${separator || ':'}*`);
                    setContextMenu(null);
                  }}
                >
                  <Trash2 className="h-3.5 w-3.5" />
                  按前缀批量删除
                </button>
              )}
            </>
          ) : (
            <>
              <button
                type="button"
                className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-accent"
                onClick={() => {
                  void copyText(contextMenu.node.fullKey, '键名');
                  setContextMenu(null);
                }}
              >
                <Copy className="h-3.5 w-3.5" />
                复制 Key 名
              </button>
              <button
                type="button"
                className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-accent"
                onClick={() => {
                  onExportKeys([contextMenu.node.fullKey]);
                  setContextMenu(null);
                }}
              >
                <Download className="h-3.5 w-3.5" />
                导出此键
              </button>
              {!readOnly && (
                <>
                  <button
                    type="button"
                    className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left hover:bg-accent"
                    onClick={() => {
                      onRenameKeyRequest(contextMenu.node.fullKey);
                      setContextMenu(null);
                    }}
                  >
                    <KeyRound className="h-3.5 w-3.5" />
                    重命名 Key (F2)
                  </button>
                  <button
                    type="button"
                    className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-destructive hover:bg-destructive/10"
                    onClick={() => {
                      onDeleteKey(contextMenu.node.fullKey);
                      setContextMenu(null);
                    }}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                    删除 Key (Del)
                  </button>
                </>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
