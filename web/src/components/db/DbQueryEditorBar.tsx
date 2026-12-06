import * as React from 'react';
import { History, Loader2, Play, Plus, Wand2, X } from 'lucide-react';
import { cn } from '../../lib/utils';
import { SqlCodeEditor } from '../SqlCodeEditor';
import { Button } from '../ui/button';
import { Select } from '../ui/input';
import { formatSqlQuery, type QuerySubTab, type SqlHistoryEntry } from './types';

export interface DbQueryEditorBarProps {
  queryTabs: QuerySubTab[];
  activeQueryTab: QuerySubTab;
  maxRows: number;
  runningSql: boolean;
  history: SqlHistoryEntry[];
  editorCompletionTables: Array<{ name: string; columns: string[] }>;
  onSelectTab: (id: string) => void;
  onCloseTab: (id: string) => void;
  onAddTab: () => void;
  onChangeMaxRows: (limit: number) => void;
  onUpdateActiveSql: (sql: string) => void;
  onExecuteSql: (sql: string) => void;
}

export const DbQueryEditorBar = React.memo(function DbQueryEditorBar({
  queryTabs,
  activeQueryTab,
  maxRows,
  runningSql,
  history,
  editorCompletionTables,
  onSelectTab,
  onCloseTab,
  onAddTab,
  onChangeMaxRows,
  onUpdateActiveSql,
  onExecuteSql,
}: DbQueryEditorBarProps) {
  const [historyOpen, setHistoryOpen] = React.useState(false);

  return (
    <>
      {/* Query Sub-tabs & Run Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted/25 px-2.5 py-1 text-xs">
        <div className="flex items-center gap-1 overflow-x-auto">
          {queryTabs.map((qt) => (
            <div
              key={qt.id}
              onClick={() => onSelectTab(qt.id)}
              className={cn(
                'flex cursor-pointer items-center gap-1.5 rounded px-2 py-0.5 text-[11px]',
                qt.id === activeQueryTab.id
                  ? 'bg-background font-medium text-foreground shadow-sm'
                  : 'text-muted-foreground hover:bg-muted',
              )}
            >
              <span>{qt.title}</span>
              {queryTabs.length > 1 && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    onCloseTab(qt.id);
                  }}
                  className="rounded p-0.5 hover:bg-muted"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </div>
          ))}
          <button
            type="button"
            onClick={onAddTab}
            className="rounded p-1 text-muted-foreground hover:bg-muted hover:text-foreground"
            title="新建查询标签"
          >
            <Plus className="h-3 w-3" />
          </button>
        </div>

        <div className="flex items-center gap-1.5">
          <Select
            value={String(maxRows)}
            onChange={(e) => onChangeMaxRows(Number(e.target.value))}
            className="h-7 w-24 text-[11px]"
          >
            <option value="100">Limit 100</option>
            <option value="500">Limit 500</option>
            <option value="1000">Limit 1000</option>
            <option value="2000">Limit 2000</option>
          </Select>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            onClick={() => onUpdateActiveSql(formatSqlQuery(activeQueryTab.sql))}
          >
            <Wand2 className="h-3 w-3" />
            格式化
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            onClick={() => setHistoryOpen((v) => !v)}
          >
            <History className="h-3 w-3" />
            历史 ({history.length})
          </Button>
          <Button
            type="button"
            size="sm"
            className="h-7 text-xs"
            disabled={runningSql}
            onClick={() => onExecuteSql(activeQueryTab.sql)}
          >
            {runningSql ? (
              <Loader2 className="h-3 w-3 animate-spin" />
            ) : (
              <Play className="h-3 w-3" />
            )}
            执行 (Ctrl+Enter)
          </Button>
        </div>
      </div>

      {/* History Drawer (inline collapsible) */}
      {historyOpen && (
        <div className="max-h-36 overflow-y-auto border-b bg-muted/20 px-3 py-2 text-[11px]">
          {history.length === 0 ? (
            <div className="text-muted-foreground">暂无本次会话 SQL 执行历史</div>
          ) : (
            <div className="space-y-1">
              {history.map((h, i) => (
                <button
                  key={`${h.at}-${i}`}
                  type="button"
                  onClick={() => {
                    onUpdateActiveSql(h.sql);
                    setHistoryOpen(false);
                  }}
                  className="flex w-full items-center justify-between gap-2 rounded px-2 py-1 text-left hover:bg-accent"
                >
                  <span className="truncate font-mono">{h.sql}</span>
                  <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                    {h.ok ? `${h.elapsedMs}ms` : 'ERR'} · {h.at}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {/* SQL Code Editor */}
      <div className="h-44 shrink-0 border-b">
        <SqlCodeEditor
          value={activeQueryTab.sql}
          onChange={onUpdateActiveSql}
          onExecute={onExecuteSql}
          tables={editorCompletionTables}
        />
      </div>
    </>
  );
});
