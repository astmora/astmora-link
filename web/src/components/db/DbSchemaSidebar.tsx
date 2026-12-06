import * as React from 'react';
import {
  ArrowDownWideNarrow,
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Copy,
  ExternalLink,
  Eye,
  FileCode2,
  Filter,
  Hash,
  KeyRound,
  Layers,
  Loader2,
  MoreHorizontal,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Table2,
  Trash2,
  Wand2,
  X,
} from 'lucide-react';
import type { MysqlColumnInfo, MysqlTableInfo } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { AssetContextMenu, type ContextMenuEntry } from '../desktop/AssetContextMenu';
import {
  PAGE_SIZE,
  buildTableDeleteSql,
  buildTableInsertSql,
  buildTableSelectSql,
  buildTableUpdateSql,
  escapeIdent,
  formatCompactRowCount,
  formatCompactSqlType,
  formatQualifiedTable,
  type SqlDriverId,
  type SqlTypeCategory,
} from './types';

export interface DbSchemaSidebarProps {
  tables: MysqlTableInfo[];
  configLoaded: boolean;
  loadingSchema: boolean;
  selectedDb: string;
  browsedTable: string | null;
  driverId: SqlDriverId;
  quoteChar: string;
  onBrowseTable: (tableName: string, page?: number) => void;
  onBrowseTableInNewTab: (tableName: string) => void;
  onOpenTableDdl: (tableName: string) => void;
  onRunSql: (
    sql: string,
    opts?: { title?: string; newTab?: boolean; tableContext?: string | null },
  ) => void;
  onInsertSql: (
    sql: string,
    opts?: { replace?: boolean; newTab?: boolean; title?: string },
  ) => void;
  onCopyTableDdl: (tableName: string) => void;
  onRefreshSchema: () => void;
  onAddQueryTab: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const SIDEBAR_WIDTH_KEY = 'moralink.db.sidebarWidth';
const DEFAULT_SIDEBAR_WIDTH = 288;
const MIN_SIDEBAR_WIDTH = 220;
const MAX_SIDEBAR_WIDTH = 520;

const TYPE_COLOR_MAP: Record<SqlTypeCategory, string> = {
  num: 'bg-emerald-500/10 text-emerald-600/90 dark:text-emerald-400/85',
  str: 'bg-sky-500/10 text-sky-600/90 dark:text-sky-400/85',
  date: 'bg-violet-500/10 text-violet-600/90 dark:text-violet-400/85',
  bool: 'bg-amber-500/10 text-amber-600/90 dark:text-amber-400/85',
  json: 'bg-pink-500/10 text-pink-600/90 dark:text-pink-400/85',
  bin: 'bg-muted/60 text-muted-foreground/80',
  other: 'bg-muted/50 text-muted-foreground/80',
};

type SchemaContextTarget =
  | { x: number; y: number; kind: 'table'; table: MysqlTableInfo }
  | { x: number; y: number; kind: 'column'; table: MysqlTableInfo; column: MysqlColumnInfo }
  | { x: number; y: number; kind: 'blank' };

function clampWidth(w: number): number {
  if (!Number.isFinite(w)) return DEFAULT_SIDEBAR_WIDTH;
  return Math.max(MIN_SIDEBAR_WIDTH, Math.min(MAX_SIDEBAR_WIDTH, Math.round(w)));
}

function loadInitialWidth(): number {
  try {
    const raw = window.localStorage.getItem(SIDEBAR_WIDTH_KEY);
    if (!raw) return DEFAULT_SIDEBAR_WIDTH;
    return clampWidth(Number.parseInt(raw, 10));
  } catch {
    return DEFAULT_SIDEBAR_WIDTH;
  }
}

function renderHighlighted(text: string, queryLower: string): React.ReactNode {
  if (!queryLower) return text;
  const lower = text.toLowerCase();
  const idx = lower.indexOf(queryLower);
  if (idx < 0) return text;
  const end = idx + queryLower.length;
  return (
    <>
      {text.slice(0, idx)}
      <mark className="rounded-sm bg-sky-500/25 px-0.5 text-sky-600 dark:text-sky-300">
        {text.slice(idx, end)}
      </mark>
      {text.slice(end)}
    </>
  );
}

export const DbSchemaSidebar = React.memo(function DbSchemaSidebar({
  tables,
  configLoaded,
  loadingSchema,
  selectedDb,
  browsedTable,
  driverId,
  quoteChar,
  onBrowseTable,
  onBrowseTableInNewTab,
  onOpenTableDdl,
  onRunSql,
  onInsertSql,
  onCopyTableDdl,
  onRefreshSchema,
  onAddQueryTab,
  onNotify,
}: DbSchemaSidebarProps) {
  const [tableFilter, setTableFilter] = React.useState('');
  const [expandedTables, setExpandedTables] = React.useState<Record<string, boolean>>({});
  const [searchCollapseOverrides, setSearchCollapseOverrides] = React.useState<
    Record<string, boolean>
  >({});
  const [sidebarWidth, setSidebarWidth] = React.useState<number>(loadInitialWidth);
  const [resizing, setResizing] = React.useState(false);
  const [ctxMenu, setCtxMenu] = React.useState<SchemaContextTarget | null>(null);
  const widthRef = React.useRef(sidebarWidth);
  widthRef.current = sidebarWidth;

  const queryLower = tableFilter.trim().toLowerCase();

  React.useEffect(() => {
    setSearchCollapseOverrides({});
  }, [queryLower]);

  const filteredItems = React.useMemo(() => {
    if (!queryLower) {
      return tables.map((table) => ({
        table,
        nameMatched: false,
        matchedColCount: 0,
      }));
    }
    const result: Array<{
      table: MysqlTableInfo;
      nameMatched: boolean;
      matchedColCount: number;
    }> = [];
    for (const table of tables) {
      const nameMatched =
        table.name.toLowerCase().includes(queryLower) ||
        table.comment.toLowerCase().includes(queryLower);
      const matchedColCount = table.columns.reduce((acc, col) => {
        if (
          col.name.toLowerCase().includes(queryLower) ||
          col.comment.toLowerCase().includes(queryLower)
        ) {
          return acc + 1;
        }
        return acc;
      }, 0);
      if (nameMatched || matchedColCount > 0) {
        result.push({ table, nameMatched, matchedColCount });
      }
    }
    return result;
  }, [tables, queryLower]);

  const isTableExpanded = React.useCallback(
    (tableName: string, nameMatched: boolean, matchedColCount: number): boolean => {
      if (Object.prototype.hasOwnProperty.call(searchCollapseOverrides, tableName)) {
        return searchCollapseOverrides[tableName];
      }
      if (queryLower && !nameMatched && matchedColCount > 0) {
        return true;
      }
      return Boolean(expandedTables[tableName]);
    },
    [expandedTables, queryLower, searchCollapseOverrides],
  );

  const hasAnyExpanded = React.useMemo(
    () =>
      filteredItems.some((item) =>
        isTableExpanded(item.table.name, item.nameMatched, item.matchedColCount),
      ),
    [filteredItems, isTableExpanded],
  );

  const toggleTableExpanded = React.useCallback(
    (tableName: string, currentExpanded: boolean) => {
      if (queryLower) {
        setSearchCollapseOverrides((prev) => ({
          ...prev,
          [tableName]: !currentExpanded,
        }));
      }
      setExpandedTables((prev) => ({
        ...prev,
        [tableName]: !currentExpanded,
      }));
    },
    [queryLower],
  );

  const copyText = React.useCallback(
    async (text: string, successLabel: string) => {
      try {
        await navigator.clipboard.writeText(text);
        onNotify(successLabel);
      } catch (err) {
        onNotify(`复制失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
      }
    },
    [onNotify],
  );

  const startResize = React.useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = widthRef.current;
    setResizing(true);
    const prevCursor = document.body.style.cursor;
    document.body.style.cursor = 'col-resize';

    const onMouseMove = (moveEv: MouseEvent) => {
      const next = clampWidth(startW + (moveEv.clientX - startX));
      setSidebarWidth(next);
    };
    const onMouseUp = () => {
      window.removeEventListener('mousemove', onMouseMove);
      window.removeEventListener('mouseup', onMouseUp);
      document.body.style.cursor = prevCursor;
      setResizing(false);
      try {
        window.localStorage.setItem(SIDEBAR_WIDTH_KEY, String(widthRef.current));
      } catch {
        // ignore storage failures
      }
    };
    window.addEventListener('mousemove', onMouseMove);
    window.addEventListener('mouseup', onMouseUp);
  }, []);

  const resetWidth = React.useCallback(() => {
    setSidebarWidth(DEFAULT_SIDEBAR_WIDTH);
    try {
      window.localStorage.setItem(SIDEBAR_WIDTH_KEY, String(DEFAULT_SIDEBAR_WIDTH));
    } catch {
      // ignore storage failures
    }
  }, []);

  const contextEntries = React.useMemo<ContextMenuEntry[]>(() => {
    if (!ctxMenu) return [];

    if (ctxMenu.kind === 'table') {
      const tbl = ctxMenu.table;
      const qualified = formatQualifiedTable(driverId, selectedDb, tbl.name, quoteChar);
      const itemMeta = filteredItems.find((i) => i.table.name === tbl.name);
      const expanded = isTableExpanded(
        tbl.name,
        itemMeta?.nameMatched ?? false,
        itemMeta?.matchedColCount ?? 0,
      );
      const rowLabel = `~${formatCompactRowCount(tbl.rowEstimate)} 行`;

      return [
        {
          type: 'header',
          label: tbl.name,
          subtitle: `${tbl.engine || driverId} · ${rowLabel} · ${tbl.columns.length} 列`,
        },
        { type: 'separator' },
        {
          type: 'item',
          id: 'browse',
          label: `查看表数据 (LIMIT ${PAGE_SIZE})`,
          icon: <Eye className="h-3.5 w-3.5" />,
          onSelect: () => onBrowseTable(tbl.name, 0),
        },
        {
          type: 'item',
          id: 'browse-new-tab',
          label: '在新标签页查看数据',
          icon: <ExternalLink className="h-3.5 w-3.5" />,
          onSelect: () => onBrowseTableInNewTab(tbl.name),
        },
        {
          type: 'item',
          id: 'count',
          label: '统计总行数 (COUNT)',
          icon: <Hash className="h-3.5 w-3.5" />,
          onSelect: () =>
            onRunSql(`SELECT COUNT(*) AS total FROM ${qualified};`, {
              title: `COUNT ${tbl.name}`,
              tableContext: null,
            }),
        },
        {
          type: 'item',
          id: 'ddl',
          label: '查看表结构 / DDL',
          icon: <FileCode2 className="h-3.5 w-3.5" />,
          onSelect: () => onOpenTableDdl(tbl.name),
        },
        {
          type: 'item',
          id: 'toggle-expand',
          label: expanded ? '折叠字段' : '展开字段',
          icon: expanded ? (
            <ChevronDown className="h-3.5 w-3.5" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5" />
          ),
          onSelect: () => toggleTableExpanded(tbl.name, expanded),
        },
        { type: 'separator' },
        {
          type: 'submenu',
          id: 'sql-templates',
          label: '生成 SQL 模板',
          icon: <Wand2 className="h-3.5 w-3.5" />,
          items: [
            {
              type: 'item',
              id: 'tpl-select',
              label: 'SELECT 全部列',
              onSelect: () =>
                onInsertSql(buildTableSelectSql(driverId, selectedDb, tbl, quoteChar), {
                  replace: true,
                }),
            },
            {
              type: 'item',
              id: 'tpl-insert',
              label: 'INSERT INTO 模板',
              onSelect: () =>
                onInsertSql(buildTableInsertSql(driverId, selectedDb, tbl, quoteChar), {
                  replace: true,
                }),
            },
            {
              type: 'item',
              id: 'tpl-update',
              label: 'UPDATE 模板',
              onSelect: () =>
                onInsertSql(buildTableUpdateSql(driverId, selectedDb, tbl, quoteChar), {
                  replace: true,
                }),
            },
            {
              type: 'item',
              id: 'tpl-delete',
              label: 'DELETE 模板',
              onSelect: () =>
                onInsertSql(buildTableDeleteSql(driverId, selectedDb, tbl, quoteChar), {
                  replace: true,
                }),
            },
          ],
        },
        {
          type: 'submenu',
          id: 'copy',
          label: '复制',
          icon: <Copy className="h-3.5 w-3.5" />,
          items: [
            {
              type: 'item',
              id: 'copy-name',
              label: '复制表名',
              onSelect: () => void copyText(tbl.name, `已复制表名 ${tbl.name}`),
            },
            {
              type: 'item',
              id: 'copy-qualified',
              label: '复制完整表名',
              onSelect: () => void copyText(qualified, `已复制 ${qualified}`),
            },
            {
              type: 'item',
              id: 'copy-cols',
              label: `复制全部列名 (${tbl.columns.length})`,
              disabled: tbl.columns.length === 0,
              onSelect: () =>
                void copyText(
                  tbl.columns.map((c) => c.name).join(', '),
                  `已复制 ${tbl.columns.length} 个列名`,
                ),
            },
            {
              type: 'item',
              id: 'copy-ddl',
              label: '复制建表语句 (DDL)',
              onSelect: () => onCopyTableDdl(tbl.name),
            },
          ],
        },
        { type: 'separator' },
        {
          type: 'item',
          id: 'gen-truncate',
          label: '生成清空表 SQL (TRUNCATE)',
          icon: <Trash2 className="h-3.5 w-3.5" />,
          danger: true,
          onSelect: () =>
            onInsertSql(`TRUNCATE TABLE ${qualified};`, {
              newTab: true,
              title: `TRUNCATE ${tbl.name}`,
            }),
        },
        {
          type: 'item',
          id: 'gen-drop',
          label: '生成删除表 SQL (DROP TABLE)',
          icon: <Trash2 className="h-3.5 w-3.5" />,
          danger: true,
          onSelect: () =>
            onInsertSql(`DROP TABLE ${qualified};`, {
              newTab: true,
              title: `DROP ${tbl.name}`,
            }),
        },
        { type: 'separator' },
        {
          type: 'item',
          id: 'refresh-schema',
          label: '刷新表结构',
          icon: <RefreshCw className="h-3.5 w-3.5" />,
          onSelect: onRefreshSchema,
        },
      ];
    }

    if (ctxMenu.kind === 'column') {
      const { table: tbl, column: col } = ctxMenu;
      const qualified = formatQualifiedTable(driverId, selectedDb, tbl.name, quoteChar);
      const qCol = escapeIdent(col.name, quoteChar);
      const colDef = `${col.name} ${col.columnType}${col.nullable ? '' : ' NOT NULL'}${
        col.comment ? ` COMMENT '${col.comment.replaceAll("'", "''")}'` : ''
      }`;
      return [
        {
          type: 'header',
          label: `${tbl.name}.${col.name}`,
          subtitle: `${col.columnType}${col.nullable ? ' · NULL' : ' · NOT NULL'}${
            col.comment ? ` · ${col.comment}` : ''
          }`,
        },
        { type: 'separator' },
        {
          type: 'item',
          id: 'col-insert',
          label: '插入列名到编辑器',
          icon: <Plus className="h-3.5 w-3.5" />,
          hint: '双击',
          onSelect: () => {
            onInsertSql(qCol, { replace: false });
            onNotify(`已插入列名 ${qCol}`);
          },
        },
        {
          type: 'item',
          id: 'col-where',
          label: '按此列筛选 (WHERE)',
          icon: <Filter className="h-3.5 w-3.5" />,
          onSelect: () =>
            onInsertSql(`SELECT * FROM ${qualified} WHERE ${qCol} = '' LIMIT ${PAGE_SIZE};`, {
              replace: true,
            }),
        },
        {
          type: 'item',
          id: 'col-group',
          label: '按此列分组统计 (GROUP BY)',
          icon: <Layers className="h-3.5 w-3.5" />,
          onSelect: () =>
            onRunSql(
              `SELECT ${qCol}, COUNT(*) AS cnt FROM ${qualified} GROUP BY ${qCol} ORDER BY cnt DESC LIMIT ${PAGE_SIZE};`,
              { title: `GROUP ${col.name}`, tableContext: null },
            ),
        },
        {
          type: 'item',
          id: 'col-desc',
          label: '按此列降序查看 (ORDER BY DESC)',
          icon: <ArrowDownWideNarrow className="h-3.5 w-3.5" />,
          onSelect: () =>
            onRunSql(`SELECT * FROM ${qualified} ORDER BY ${qCol} DESC LIMIT ${PAGE_SIZE};`, {
              tableContext: tbl.name,
            }),
        },
        {
          type: 'item',
          id: 'col-distinct',
          label: '按此列去重查看 (DISTINCT)',
          icon: <Sparkles className="h-3.5 w-3.5" />,
          onSelect: () =>
            onRunSql(`SELECT DISTINCT ${qCol} FROM ${qualified} LIMIT ${PAGE_SIZE};`, {
              title: `DISTINCT ${col.name}`,
              tableContext: null,
            }),
        },
        { type: 'separator' },
        {
          type: 'item',
          id: 'col-copy-name',
          label: '复制列名',
          icon: <Copy className="h-3.5 w-3.5" />,
          onSelect: () => void copyText(col.name, `已复制列名 ${col.name}`),
        },
        {
          type: 'item',
          id: 'col-copy-qualified',
          label: '复制 表.列名',
          icon: <Copy className="h-3.5 w-3.5" />,
          onSelect: () =>
            void copyText(`${tbl.name}.${col.name}`, `已复制 ${tbl.name}.${col.name}`),
        },
        {
          type: 'item',
          id: 'col-copy-def',
          label: '复制列定义',
          icon: <Copy className="h-3.5 w-3.5" />,
          onSelect: () => void copyText(colDef, `已复制列定义 ${col.name}`),
        },
      ];
    }

    // Blank area context menu
    return [
      {
        type: 'header',
        label: selectedDb || 'Schema 导航',
        subtitle: `${tables.length} 张表${queryLower ? ` · 已筛选 ${filteredItems.length} 项` : ''}`,
      },
      { type: 'separator' },
      {
        type: 'item',
        id: 'blank-refresh',
        label: '刷新表结构',
        icon: <RefreshCw className="h-3.5 w-3.5" />,
        onSelect: onRefreshSchema,
      },
      {
        type: 'item',
        id: 'blank-expand-all',
        label: `展开当前列表全部表${filteredItems.length > 80 ? ' (前 80 张)' : ''}`,
        icon: <ChevronsUpDown className="h-3.5 w-3.5" />,
        disabled: filteredItems.length === 0,
        onSelect: () => {
          const next: Record<string, boolean> = {};
          const overrides: Record<string, boolean> = {};
          filteredItems.slice(0, 80).forEach((item) => {
            next[item.table.name] = true;
            overrides[item.table.name] = true;
          });
          setExpandedTables((prev) => ({ ...prev, ...next }));
          if (queryLower) {
            setSearchCollapseOverrides((prev) => ({ ...prev, ...overrides }));
          }
        },
      },
      {
        type: 'item',
        id: 'blank-collapse-all',
        label: '折叠全部表',
        icon: <ChevronsDownUp className="h-3.5 w-3.5" />,
        disabled: !hasAnyExpanded,
        onSelect: () => {
          setExpandedTables({});
          setSearchCollapseOverrides({});
        },
      },
      { type: 'separator' },
      {
        type: 'item',
        id: 'blank-new-tab',
        label: '新建查询标签',
        icon: <Plus className="h-3.5 w-3.5" />,
        onSelect: onAddQueryTab,
      },
      {
        type: 'item',
        id: 'blank-copy-names',
        label: `复制当前筛选表名 (${filteredItems.length})`,
        icon: <Copy className="h-3.5 w-3.5" />,
        disabled: filteredItems.length === 0,
        onSelect: () =>
          void copyText(
            filteredItems.map((i) => i.table.name).join('\n'),
            `已复制 ${filteredItems.length} 个表名`,
          ),
      },
    ];
  }, [
    ctxMenu,
    driverId,
    selectedDb,
    quoteChar,
    filteredItems,
    isTableExpanded,
    onBrowseTable,
    onBrowseTableInNewTab,
    onRunSql,
    onOpenTableDdl,
    toggleTableExpanded,
    onInsertSql,
    copyText,
    onCopyTableDdl,
    onRefreshSchema,
    onNotify,
    tables.length,
    queryLower,
    hasAnyExpanded,
    onAddQueryTab,
  ]);

  return (
    <aside
      style={{ width: sidebarWidth }}
      className="relative flex shrink-0 flex-col border-r bg-card/40 select-none"
    >
      {/* Search + Quick Actions Header */}
      <div className="flex items-center gap-1 border-b px-2 py-1.5">
        <Search className="h-3.5 w-3.5 shrink-0 text-muted-foreground/80" />
        <input
          value={tableFilter}
          onChange={(e) => setTableFilter(e.target.value)}
          placeholder={`筛选表 / 列名 (${tables.length})…`}
          className="min-w-0 flex-1 bg-transparent text-xs outline-none placeholder:text-muted-foreground/65"
        />
        {tableFilter && (
          <button
            type="button"
            onClick={() => setTableFilter('')}
            className="rounded p-0.5 text-muted-foreground hover:bg-muted hover:text-foreground"
            title="清空筛选"
          >
            <X className="h-3 w-3" />
          </button>
        )}
        <span className="shrink-0 rounded bg-muted/70 px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-muted-foreground">
          {queryLower ? `${filteredItems.length}/${tables.length}` : `${tables.length} 表`}
        </span>
        <button
          type="button"
          disabled={!hasAnyExpanded}
          onClick={() => {
            setExpandedTables({});
            setSearchCollapseOverrides({});
          }}
          className="rounded p-1 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
          title="折叠全部表"
        >
          <ChevronsDownUp className="h-3 w-3" />
        </button>
        <button
          type="button"
          disabled={loadingSchema}
          onClick={onRefreshSchema}
          className="rounded p-1 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-50"
          title="刷新表结构"
        >
          <RefreshCw className={cn('h-3 w-3', loadingSchema && 'animate-spin')} />
        </button>
      </div>

      {/* Schema Tree */}
      <div
        onContextMenu={(e) => {
          e.preventDefault();
          setCtxMenu({ x: e.clientX, y: e.clientY, kind: 'blank' });
        }}
        className="min-h-0 flex-1 overflow-y-auto p-1.5 text-xs"
      >
        {!configLoaded || loadingSchema ? (
          <div className="flex items-center justify-center py-8 text-muted-foreground">
            <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            加载表结构…
          </div>
        ) : filteredItems.length === 0 ? (
          <div className="px-2 py-8 text-center text-[11px] text-muted-foreground">
            {selectedDb ? '该库下暂无匹配的数据表或字段' : '请先连接并选择数据库'}
          </div>
        ) : (
          <div className="space-y-0.5">
            {filteredItems.map(({ table: tbl, nameMatched, matchedColCount }) => {
              const expanded = isTableExpanded(tbl.name, nameMatched, matchedColCount);
              const isActive = browsedTable === tbl.name;
              const isCtxTarget =
                ctxMenu?.kind === 'table' && ctxMenu.table.name === tbl.name;
              const tableTooltip = `${tbl.name} · ${tbl.engine || driverId} · ~${formatCompactRowCount(tbl.rowEstimate)} 行 · ${tbl.columns.length} 列${
                tbl.comment ? `\n${tbl.comment}` : ''
              }`;

              return (
                <div key={tbl.name}>
                  <div
                    onContextMenu={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      setCtxMenu({ x: e.clientX, y: e.clientY, kind: 'table', table: tbl });
                    }}
                    className={cn(
                      'group flex items-center gap-1 rounded-r border-l-2 py-1 pl-1 pr-1 transition-colors',
                      isActive
                        ? 'border-sky-500 bg-sky-500/12 text-foreground'
                        : 'border-transparent hover:bg-accent/55',
                      isCtxTarget && 'bg-accent/80 ring-1 ring-primary/40',
                    )}
                  >
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        toggleTableExpanded(tbl.name, expanded);
                      }}
                      className="shrink-0 rounded p-0.5 text-muted-foreground hover:text-foreground"
                      title={expanded ? '折叠字段' : '展开字段'}
                    >
                      {expanded ? (
                        <ChevronDown className="h-3 w-3" />
                      ) : (
                        <ChevronRight className="h-3 w-3" />
                      )}
                    </button>

                    <button
                      type="button"
                      onClick={() => onBrowseTable(tbl.name, 0)}
                      className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                      title={tableTooltip}
                    >
                      <Table2 className="h-3.5 w-3.5 shrink-0 text-sky-500/85" />
                      <span className="truncate font-mono text-[12px] font-medium text-foreground">
                        {renderHighlighted(tbl.name, queryLower)}
                      </span>
                      {queryLower && !nameMatched && matchedColCount > 0 && (
                        <span className="shrink-0 rounded bg-sky-500/15 px-1 py-px text-[9.5px] font-medium text-sky-600 dark:text-sky-400">
                          命中 {matchedColCount} 列
                        </span>
                      )}
                    </button>

                    <span className="shrink-0 font-mono text-[10px] tabular-nums text-muted-foreground/60 group-hover:hidden">
                      ~{formatCompactRowCount(tbl.rowEstimate)}
                    </span>

                    <div className="hidden shrink-0 items-center gap-0.5 group-hover:inline-flex">
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          onOpenTableDdl(tbl.name);
                        }}
                        className="rounded p-0.5 text-muted-foreground hover:bg-background hover:text-foreground"
                        title="查看 DDL 与索引"
                      >
                        <FileCode2 className="h-3 w-3" />
                      </button>
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          const rect = e.currentTarget.getBoundingClientRect();
                          setCtxMenu({
                            x: rect.right,
                            y: rect.bottom + 2,
                            kind: 'table',
                            table: tbl,
                          });
                        }}
                        className="rounded p-0.5 text-muted-foreground hover:bg-background hover:text-foreground"
                        title="更多操作 (右键)"
                      >
                        <MoreHorizontal className="h-3 w-3" />
                      </button>
                    </div>
                  </div>

                  {expanded && (
                    <div className="ml-[13px] space-y-px border-l border-border/50 py-0.5 pl-2">
                      {tbl.columns.map((col) => {
                        const { short, category } = formatCompactSqlType(col.columnType);
                        const isColCtx =
                          ctxMenu?.kind === 'column' &&
                          ctxMenu.table.name === tbl.name &&
                          ctxMenu.column.name === col.name;
                        const colTooltip = `${col.name} · ${col.columnType}${
                          col.isPrimaryKey ? ' · PRIMARY KEY' : ''
                        }${col.nullable ? ' · NULL' : ' · NOT NULL'}${
                          col.defaultValue != null ? ` · DEFAULT ${col.defaultValue}` : ''
                        }${col.extra ? ` · ${col.extra}` : ''}${
                          col.comment ? `\n备注: ${col.comment}` : ''
                        }`;

                        return (
                          <div
                            key={col.name}
                            onDoubleClick={() => {
                              const qCol = escapeIdent(col.name, quoteChar);
                              onInsertSql(qCol, { replace: false });
                              onNotify(`已插入列名 ${qCol}`);
                            }}
                            onContextMenu={(e) => {
                              e.preventDefault();
                              e.stopPropagation();
                              setCtxMenu({
                                x: e.clientX,
                                y: e.clientY,
                                kind: 'column',
                                table: tbl,
                                column: col,
                              });
                            }}
                            className={cn(
                              'group/col flex cursor-pointer items-center justify-between gap-2 rounded px-1.5 py-[3px] font-mono text-[11px] transition-colors hover:bg-accent/55',
                              isColCtx && 'bg-accent/80 ring-1 ring-primary/40',
                            )}
                            title={colTooltip}
                          >
                            <span className="flex min-w-0 flex-1 items-center gap-1.5">
                              {col.isPrimaryKey ? (
                                <KeyRound className="h-2.5 w-2.5 shrink-0 text-amber-400" />
                              ) : (
                                <span
                                  className={cn(
                                    'h-1.5 w-1.5 shrink-0 rounded-full',
                                    col.nullable
                                      ? 'border border-muted-foreground/45'
                                      : 'bg-muted-foreground/45',
                                  )}
                                />
                              )}
                              <span className="truncate font-normal text-foreground/78 group-hover/col:text-foreground">
                                {renderHighlighted(col.name, queryLower)}
                              </span>
                            </span>

                            <span
                              className={cn(
                                'max-w-[42%] shrink-0 truncate rounded px-1 py-px text-[9.5px] leading-tight',
                                TYPE_COLOR_MAP[category],
                              )}
                            >
                              {short}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Right-edge Resize Handle */}
      <div
        role="separator"
        aria-orientation="vertical"
        title="拖拽调整侧栏宽度（双击恢复默认）"
        onMouseDown={startResize}
        onDoubleClick={resetWidth}
        className={cn(
          'absolute top-0 right-0 z-10 h-full w-1 cursor-col-resize transition-colors',
          resizing ? 'bg-primary/70' : 'hover:bg-primary/45',
        )}
      />

      <AssetContextMenu
        open={Boolean(ctxMenu)}
        x={ctxMenu?.x ?? 0}
        y={ctxMenu?.y ?? 0}
        entries={contextEntries}
        compact
        onClose={() => setCtxMenu(null)}
      />
    </aside>
  );
});
