import * as React from 'react';
import {
  Ban,
  Braces,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  Copy,
  Download,
  FilePlus2,
  Filter,
  KeyRound,
  Loader2,
  Pencil,
  RotateCcw,
  Save,
} from 'lucide-react';
import type { MysqlQueryResult } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { AssetContextMenu, type ContextMenuEntry } from '../desktop/AssetContextMenu';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import {
  PAGE_SIZE,
  buildRowInsertSql,
  cellToDisplay,
  escapeIdent,
  formatSqlLiteral,
  triggerDownload,
  type EditingCellState,
  type SqlDriverId,
} from './types';

export interface DbResultGridProps {
  queryResult: MysqlQueryResult | null;
  queryError: string;
  maxRows: number;
  runningSql: boolean;
  selectedDb: string;
  browsedTable: string | null;
  browsePage: number;
  canInlineEdit: boolean;
  primaryKeyCols: string[];
  pendingEdits: Record<string, string | null>;
  editingCell: EditingCellState | null;
  committingEdits: boolean;
  driverId?: SqlDriverId;
  quoteChar?: string;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  onBrowsePage: (tableName: string, page: number) => void;
  onSetPendingEdits: React.Dispatch<React.SetStateAction<Record<string, string | null>>>;
  onSetEditingCell: React.Dispatch<React.SetStateAction<EditingCellState | null>>;
  onCommitEdits: () => void;
}

const VIRTUALIZE_THRESHOLD = 120;
const ESTIMATED_ROW_HEIGHT = 29;
const OVERSCAN_ROWS = 20;

export const DbResultGrid = React.memo(function DbResultGrid({
  queryResult,
  queryError,
  maxRows,
  runningSql,
  selectedDb,
  browsedTable,
  browsePage,
  canInlineEdit,
  primaryKeyCols,
  pendingEdits,
  editingCell,
  committingEdits,
  driverId = 'mysql',
  quoteChar = '`',
  onNotify,
  onBrowsePage,
  onSetPendingEdits,
  onSetEditingCell,
  onCommitEdits,
}: DbResultGridProps) {
  const scrollContainerRef = React.useRef<HTMLDivElement | null>(null);
  const [scrollTop, setScrollTop] = React.useState(0);
  const [viewportHeight, setViewportHeight] = React.useState(480);
  const [cellCtx, setCellCtx] = React.useState<{
    x: number;
    y: number;
    rowIdx: number;
    colIdx: number;
  } | null>(null);

  const pendingEditCount = Object.keys(pendingEdits).length;
  const pkSet = React.useMemo(() => new Set(primaryKeyCols), [primaryKeyCols]);

  // Reset scroll position when a new result arrives
  React.useEffect(() => {
    setScrollTop(0);
    if (scrollContainerRef.current) {
      scrollContainerRef.current.scrollTop = 0;
    }
  }, [queryResult]);

  // Track viewport height for virtualized row slicing
  React.useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el) return;
    setViewportHeight(el.clientHeight || 480);
    const ro = new ResizeObserver(() => {
      if (el.clientHeight > 0) setViewportHeight(el.clientHeight);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const exportCsv = React.useCallback(() => {
    if (!queryResult || queryResult.columns.length === 0) return;
    const esc = (v: unknown) => {
      const s = v === null || v === undefined ? '' : cellToDisplay(v);
      return /[",\n\r]/.test(s) ? `"${s.replaceAll('"', '""')}"` : s;
    };
    const header = queryResult.columns.map((c) => esc(c.name)).join(',');
    const body = queryResult.rows.map((r) => r.map(esc).join(',')).join('\n');
    triggerDownload(
      `${browsedTable || selectedDb || 'query'}.csv`,
      'text/csv;charset=utf-8',
      `\uFEFF${header}\n${body}`,
    );
  }, [queryResult, browsedTable, selectedDb]);

  const exportJson = React.useCallback(() => {
    if (!queryResult || queryResult.columns.length === 0) return;
    const records = queryResult.rows.map((r) => {
      const obj: Record<string, unknown> = {};
      queryResult.columns.forEach((c, idx) => {
        obj[c.name] = r[idx];
      });
      return obj;
    });
    triggerDownload(
      `${browsedTable || selectedDb || 'query'}.json`,
      'application/json;charset=utf-8',
      JSON.stringify(records, null, 2),
    );
  }, [queryResult, browsedTable, selectedDb]);

  const copyCellText = React.useCallback(
    async (text: string, label: string) => {
      try {
        await navigator.clipboard.writeText(text);
        onNotify?.(label);
      } catch (err) {
        onNotify?.(`复制失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
      }
    },
    [onNotify],
  );

  const cellCtxEntries = React.useMemo<ContextMenuEntry[]>(() => {
    if (!cellCtx || !queryResult) return [];
    const row = queryResult.rows[cellCtx.rowIdx];
    const col = queryResult.columns[cellCtx.colIdx];
    if (!row || !col) return [];
    const editKey = `${cellCtx.rowIdx}:${col.name}`;
    const hasEdit = Object.prototype.hasOwnProperty.call(pendingEdits, editKey);
    const cellVal = hasEdit ? pendingEdits[editKey] : row[cellCtx.colIdx];
    const isNull = cellVal === null || cellVal === undefined;
    const displayStr = isNull ? 'NULL' : cellToDisplay(cellVal);
    const isPk = pkSet.has(col.name);
    const colNames = queryResult.columns.map((c) => c.name);
    const effectiveRow = queryResult.columns.map((c, idx) => {
      const k = `${cellCtx.rowIdx}:${c.name}`;
      return Object.prototype.hasOwnProperty.call(pendingEdits, k) ? pendingEdits[k] : row[idx];
    });
    const rowJsonObj: Record<string, unknown> = {};
    colNames.forEach((name, idx) => {
      rowJsonObj[name] = effectiveRow[idx];
    });
    const whereClause = `${escapeIdent(col.name, quoteChar)} ${
      isNull ? 'IS NULL' : `= ${formatSqlLiteral(cellVal)}`
    }`;

    const items: ContextMenuEntry[] = [
      {
        type: 'header',
        label: `第 ${browsePage * PAGE_SIZE + cellCtx.rowIdx + 1} 行 · ${col.name}`,
        subtitle: col.typeName || undefined,
      },
      { type: 'separator' },
      {
        type: 'item',
        id: 'cell-copy-val',
        label: '复制单元格值',
        icon: <Copy className="h-3.5 w-3.5" />,
        onSelect: () => void copyCellText(displayStr, `已复制 ${col.name} 的值`),
      },
      {
        type: 'item',
        id: 'cell-copy-where',
        label: '复制为 WHERE 条件',
        icon: <Filter className="h-3.5 w-3.5" />,
        onSelect: () => void copyCellText(whereClause, '已复制 WHERE 条件'),
      },
      {
        type: 'item',
        id: 'row-copy-json',
        label: '复制整行为 JSON',
        icon: <Braces className="h-3.5 w-3.5" />,
        onSelect: () =>
          void copyCellText(JSON.stringify(rowJsonObj, null, 2), '已复制整行 JSON'),
      },
    ];

    if (browsedTable) {
      items.push({
        type: 'item',
        id: 'row-copy-insert',
        label: '复制整行为 INSERT SQL',
        icon: <FilePlus2 className="h-3.5 w-3.5" />,
        onSelect: () =>
          void copyCellText(
            buildRowInsertSql(driverId, selectedDb, browsedTable, colNames, effectiveRow, quoteChar),
            `已复制 ${browsedTable} INSERT SQL`,
          ),
      });
    }

    if (canInlineEdit && !isPk) {
      items.push(
        { type: 'separator' },
        {
          type: 'item',
          id: 'cell-edit',
          label: '编辑单元格',
          icon: <Pencil className="h-3.5 w-3.5" />,
          onSelect: () =>
            onSetEditingCell({
              rowIdx: cellCtx.rowIdx,
              colName: col.name,
              draft: isNull ? '' : displayStr,
              isNull,
            }),
        },
        {
          type: 'item',
          id: 'cell-set-null',
          label: '设为 NULL',
          icon: <Ban className="h-3.5 w-3.5" />,
          disabled: isNull,
          onSelect: () => {
            onSetEditingCell(null);
            onSetPendingEdits((prev) => ({
              ...prev,
              [editKey]: null,
            }));
          },
        },
      );
    }

    return items;
  }, [
    cellCtx,
    queryResult,
    pendingEdits,
    pkSet,
    quoteChar,
    browsePage,
    browsedTable,
    driverId,
    selectedDb,
    canInlineEdit,
    copyCellText,
    onSetEditingCell,
    onSetPendingEdits,
  ]);

  const totalRows = queryResult?.rows.length ?? 0;
  const shouldVirtualize = totalRows > VIRTUALIZE_THRESHOLD;

  const { startIdx, endIdx, topSpacerHeight, bottomSpacerHeight } = React.useMemo(() => {
    if (!shouldVirtualize) {
      return {
        startIdx: 0,
        endIdx: totalRows,
        topSpacerHeight: 0,
        bottomSpacerHeight: 0,
      };
    }
    const visibleCount = Math.ceil(viewportHeight / ESTIMATED_ROW_HEIGHT);
    const rawStart = Math.floor(scrollTop / ESTIMATED_ROW_HEIGHT) - OVERSCAN_ROWS;
    const s = Math.max(0, rawStart);
    const e = Math.min(totalRows, s + visibleCount + OVERSCAN_ROWS * 2);
    return {
      startIdx: s,
      endIdx: e,
      topSpacerHeight: s * ESTIMATED_ROW_HEIGHT,
      bottomSpacerHeight: Math.max(0, (totalRows - e) * ESTIMATED_ROW_HEIGHT),
    };
  }, [shouldVirtualize, totalRows, scrollTop, viewportHeight]);

  const handleScroll = React.useCallback(
    (e: React.UIEvent<HTMLDivElement>) => {
      if (!shouldVirtualize) return;
      setScrollTop(e.currentTarget.scrollTop);
    },
    [shouldVirtualize],
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card px-3 py-1.5 text-[11px]">
        <div className="flex flex-wrap items-center gap-2 text-muted-foreground">
          {queryResult ? (
            <>
              <span className="font-mono text-foreground">{queryResult.rows.length} 行</span>
              <span>·</span>
              <span className="font-mono">{queryResult.elapsedMs} ms</span>
              {queryResult.rowsAffected > 0 && (
                <>
                  <span>·</span>
                  <span className="font-mono text-emerald-600 dark:text-emerald-400">
                    影响 {queryResult.rowsAffected} 行
                  </span>
                </>
              )}
              {queryResult.truncated && (
                <Badge variant="warning" className="text-[10px]">
                  结果已截断 (上限 {maxRows} 行)
                </Badge>
              )}
              {canInlineEdit && (
                <span className="text-[10.5px] text-sky-600 dark:text-sky-400">
                  · 双击单元格可直接编辑（主键表 `{browsedTable}`）
                </span>
              )}
            </>
          ) : (
            <span>点击左侧数据表或在上方输入 SQL 按 Ctrl+Enter 执行</span>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          {browsedTable && (
            <div className="flex items-center gap-1">
              <Button
                type="button"
                size="icon"
                variant="outline"
                className="h-6 w-6"
                disabled={browsePage === 0 || runningSql}
                onClick={() => onBrowsePage(browsedTable, Math.max(0, browsePage - 1))}
                title="上一页"
              >
                <ChevronLeft className="h-3 w-3" />
              </Button>
              <span className="font-mono text-[10.5px] text-muted-foreground">
                P{browsePage + 1}
              </span>
              <Button
                type="button"
                size="icon"
                variant="outline"
                className="h-6 w-6"
                disabled={!queryResult || queryResult.rows.length < PAGE_SIZE || runningSql}
                onClick={() => onBrowsePage(browsedTable, browsePage + 1)}
                title="下一页"
              >
                <ChevronRight className="h-3 w-3" />
              </Button>
            </div>
          )}

          {pendingEditCount > 0 && (
            <>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 text-[11px]"
                onClick={() => {
                  onSetPendingEdits({});
                  onSetEditingCell(null);
                }}
              >
                <RotateCcw className="h-3 w-3" />
                撤销
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-6 text-[11px]"
                disabled={committingEdits}
                onClick={onCommitEdits}
              >
                {committingEdits ? (
                  <Loader2 className="h-3 w-3 animate-spin" />
                ) : (
                  <Save className="h-3 w-3" />
                )}
                提交修改 ({pendingEditCount})
              </Button>
            </>
          )}

          {queryResult && queryResult.columns.length > 0 && (
            <>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 text-[11px]"
                onClick={exportCsv}
              >
                <Download className="h-3 w-3" />
                CSV
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 text-[11px]"
                onClick={exportJson}
              >
                <Download className="h-3 w-3" />
                JSON
              </Button>
            </>
          )}
        </div>
      </div>

      {queryError && (
        <div className="m-3 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 font-mono text-xs text-destructive">
          {queryError}
        </div>
      )}

      <div
        ref={scrollContainerRef}
        onScroll={handleScroll}
        className="min-h-0 flex-1 overflow-auto"
      >
        {queryResult && queryResult.columns.length > 0 ? (
          <table className="w-full border-collapse text-left font-mono text-[11.5px]">
            <thead className="sticky top-0 z-10 border-b bg-muted/80 text-muted-foreground">
              <tr>
                <th className="w-10 border-r px-2 py-1.5 text-center text-[10px]">#</th>
                {queryResult.columns.map((col, colIdx) => {
                  const isPk = pkSet.has(col.name);
                  return (
                    <th
                      key={`${colIdx}:${col.name}`}
                      className="whitespace-nowrap border-r px-2.5 py-1.5 font-medium"
                      title={col.typeName}
                    >
                      <span className="inline-flex items-center gap-1">
                        {isPk && <KeyRound className="h-2.5 w-2.5 text-amber-500" />}
                        <span className="text-foreground">{col.name}</span>
                        <span className="text-[9.5px] opacity-60">{col.typeName}</span>
                      </span>
                    </th>
                  );
                })}
              </tr>
            </thead>
            <tbody className="divide-y divide-border/60">
              {topSpacerHeight > 0 && (
                <tr aria-hidden="true">
                  <td
                    colSpan={queryResult.columns.length + 1}
                    style={{ height: topSpacerHeight, padding: 0, border: 0 }}
                  />
                </tr>
              )}
              {queryResult.rows.slice(startIdx, endIdx).map((row, sliceIdx) => {
                const rowIdx = startIdx + sliceIdx;
                return (
                  <tr key={rowIdx} className="hover:bg-muted/35">
                    <td className="border-r bg-muted/20 px-2 py-1 text-center text-[10px] text-muted-foreground">
                      {browsePage * PAGE_SIZE + rowIdx + 1}
                    </td>
                    {queryResult.columns.map((col, colIdx) => {
                      const editKey = `${rowIdx}:${col.name}`;
                      const hasEdit = Object.prototype.hasOwnProperty.call(
                        pendingEdits,
                        editKey,
                      );
                      const cellVal = hasEdit ? pendingEdits[editKey] : row[colIdx];
                      const isNull = cellVal === null || cellVal === undefined;
                      const displayStr = isNull ? '' : cellToDisplay(cellVal);
                      const isEditing =
                        editingCell?.rowIdx === rowIdx && editingCell?.colName === col.name;
                      const isPk = pkSet.has(col.name);
                      const isCtxCell =
                        cellCtx?.rowIdx === rowIdx && cellCtx?.colIdx === colIdx;

                      return (
                        <td
                          key={`${colIdx}:${col.name}`}
                          onContextMenu={(e) => {
                            e.preventDefault();
                            e.stopPropagation();
                            setCellCtx({ x: e.clientX, y: e.clientY, rowIdx, colIdx });
                          }}
                          onDoubleClick={() => {
                            if (!canInlineEdit || isPk) return;
                            onSetEditingCell({
                              rowIdx,
                              colName: col.name,
                              draft: displayStr,
                              isNull,
                            });
                          }}
                          className={cn(
                            'max-w-[320px] truncate border-r px-2.5 py-1',
                            hasEdit && 'bg-amber-500/15',
                            isNull && 'italic text-muted-foreground/60',
                            canInlineEdit && !isPk && 'cursor-text',
                            isCtxCell && 'bg-primary/10 ring-1 ring-inset ring-primary/60',
                          )}
                          title={
                            isNull
                              ? 'NULL'
                              : displayStr.length > 240
                                ? `${displayStr.slice(0, 240)}…`
                                : displayStr
                          }
                        >
                          {isEditing ? (
                            <div className="flex items-center gap-1">
                              <input
                                autoFocus
                                value={editingCell.isNull ? '' : editingCell.draft}
                                disabled={editingCell.isNull}
                                onChange={(e) =>
                                  onSetEditingCell((prev) =>
                                    prev
                                      ? { ...prev, draft: e.target.value, isNull: false }
                                      : null,
                                  )
                                }
                                onKeyDown={(e) => {
                                  if (e.key === 'Enter') {
                                    onSetPendingEdits((prev) => ({
                                      ...prev,
                                      [editKey]: editingCell.isNull ? null : editingCell.draft,
                                    }));
                                    onSetEditingCell(null);
                                  } else if (e.key === 'Escape') {
                                    onSetEditingCell(null);
                                  }
                                }}
                                className="h-6 min-w-[100px] flex-1 rounded border bg-background px-1.5 text-[11px] text-foreground outline-none"
                              />
                              <button
                                type="button"
                                onClick={() =>
                                  onSetEditingCell((prev) =>
                                    prev ? { ...prev, isNull: !prev.isNull } : null,
                                  )
                                }
                                className={cn(
                                  'rounded border px-1 py-0.5 text-[9.5px]',
                                  editingCell.isNull
                                    ? 'border-amber-500 bg-amber-500/20 text-amber-600'
                                    : 'text-muted-foreground',
                                )}
                              >
                                NULL
                              </button>
                              <button
                                type="button"
                                onClick={() => {
                                  onSetPendingEdits((prev) => ({
                                    ...prev,
                                    [editKey]: editingCell.isNull ? null : editingCell.draft,
                                  }));
                                  onSetEditingCell(null);
                                }}
                                className="rounded bg-primary px-1.5 py-0.5 text-[9.5px] text-primary-foreground"
                              >
                                确定
                              </button>
                            </div>
                          ) : isNull ? (
                            'NULL'
                          ) : (
                            displayStr
                          )}
                        </td>
                      );
                    })}
                  </tr>
                );
              })}
              {bottomSpacerHeight > 0 && (
                <tr aria-hidden="true">
                  <td
                    colSpan={queryResult.columns.length + 1}
                    style={{ height: bottomSpacerHeight, padding: 0, border: 0 }}
                  />
                </tr>
              )}
            </tbody>
          </table>
        ) : queryResult ? (
          <div className="flex h-full flex-col items-center justify-center gap-1 p-6 text-xs text-muted-foreground">
            <CheckCircle2 className="h-6 w-6 text-emerald-500" />
            <p>
              语句执行成功 · 影响行数 {queryResult.rowsAffected} · 耗时{' '}
              {queryResult.elapsedMs} ms
            </p>
          </div>
        ) : (
          <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
            选择左侧数据表浏览数据，或直接编写 SQL 执行
          </div>
        )}
      </div>

      <AssetContextMenu
        open={Boolean(cellCtx)}
        x={cellCtx?.x ?? 0}
        y={cellCtx?.y ?? 0}
        entries={cellCtxEntries}
        compact
        onClose={() => setCellCtx(null)}
      />
    </div>
  );
});
