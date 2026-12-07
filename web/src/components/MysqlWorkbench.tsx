import * as React from 'react';
import {
  Database,
  Info,
  Lock,
  PanelLeftClose,
  PanelLeftOpen,
  RefreshCw,
  Settings2,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type CredentialScope,
  type DriverDescriptor,
  type MysqlQueryResult,
  type MysqlRowEdit,
  type MysqlTableDdl,
  type MysqlTableInfo,
  type OpsCredentialView,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { DbConfigDialog } from './db/DbConfigDialog';
import { DbDdlView, DbSchemaDiffView } from './db/DbDdlAndDiffModal';
import { DbQueryEditorBar } from './db/DbQueryEditorBar';
import { DbResultGrid } from './db/DbResultGrid';
import { DbSchemaSidebar } from './db/DbSchemaSidebar';
import {
  PAGE_SIZE,
  defaultQueryForDriver,
  formatQualifiedTable,
  loadLastSelectedDb,
  pickDefaultDatabase,
  resolveSqlDriverId,
  saveLastSelectedDb,
  type EditingCellState,
  type MysqlViewMode,
  type MysqlWorkbenchProps,
  type QuerySubTab,
  type SqlHistoryEntry,
} from './db/types';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Select } from './ui/input';

export function MysqlWorkbench({
  asset,
  allMysqlAssets,
  accessKey,
  onNotify,
  onBackToOverview,
  onOpenVault,
}: MysqlWorkbenchProps) {
  const driverId = resolveSqlDriverId(asset.kind);
  const [descriptor, setDescriptor] = React.useState<DriverDescriptor | null>(null);
  const driverLabel =
    descriptor?.label ||
    (driverId === 'postgres'
      ? 'PostgreSQL'
      : driverId === 'sqlite'
        ? 'SQLite'
        : 'MySQL');
  const quoteChar = descriptor?.quoteIdentifier || (driverId === 'mysql' ? '`' : '"');
  const defaultPort = descriptor?.defaultPort ?? (driverId === 'postgres' ? 5432 : 3306);
  const defaultUser = driverId === 'postgres' ? 'postgres' : 'root';
  const supportsRemoteRefresh =
    descriptor?.capabilities.supportsRemoteRefresh ?? driverId === 'sqlite';
  const supportsSchemaDiff = driverId === 'mysql';
  const credScope: CredentialScope = driverId === 'postgres' ? 'postgres' : 'mysql';

  const [viewMode, setViewMode] = React.useState<MysqlViewMode>('query');
  const [mountedDdl, setMountedDdl] = React.useState(false);
  const [mountedDiff, setMountedDiff] = React.useState(false);
  React.useEffect(() => {
    if (viewMode === 'ddl') setMountedDdl(true);
    else if (viewMode === 'diff') setMountedDiff(true);
  }, [viewMode]);
  const [schemaSidebarOpen, setSchemaSidebarOpen] = React.useState(true);
  const [configView, setConfigView] = React.useState<AssetOpsConfigView | null>(null);
  const [configLoaded, setConfigLoaded] = React.useState(false);
  const [settingsOpen, setSettingsOpen] = React.useState(false);

  // Credentials
  const [credentials, setCredentials] = React.useState<OpsCredentialView[]>([]);
  const [credsLoading, setCredsLoading] = React.useState(false);

  // Databases & Schema
  const [databases, setDatabases] = React.useState<string[]>([]);
  const [selectedDb, setSelectedDb] = React.useState('');
  const [tables, setTables] = React.useState<MysqlTableInfo[]>([]);
  const [loadingDbs, setLoadingDbs] = React.useState(false);
  const [loadingSchema, setLoadingSchema] = React.useState(false);
  const [connError, setConnError] = React.useState('');

  // Query Tabs & Execution
  const [queryTabs, setQueryTabs] = React.useState<QuerySubTab[]>(() => [
    { id: 'q-1', title: 'Query 1', sql: defaultQueryForDriver(resolveSqlDriverId(asset.kind)) },
  ]);
  const [activeQueryId, setActiveQueryId] = React.useState('q-1');
  const [maxRows, setMaxRows] = React.useState(500);
  const [runningSql, setRunningSql] = React.useState(false);
  const [queryResult, setQueryResult] = React.useState<MysqlQueryResult | null>(null);
  const [queryError, setQueryError] = React.useState('');
  const [history, setHistory] = React.useState<SqlHistoryEntry[]>([]);

  // Active browsed table + browsedDb safety guard + pagination + inline cell editing
  const [browsedTable, setBrowsedTable] = React.useState<string | null>(null);
  const [browsedDb, setBrowsedDb] = React.useState<string>('');
  const [browsePage, setBrowsePage] = React.useState(0);
  const [pendingEdits, setPendingEdits] = React.useState<Record<string, string | null>>({});
  const [editingCell, setEditingCell] = React.useState<EditingCellState | null>(null);
  const [committingEdits, setCommittingEdits] = React.useState(false);

  // DDL View
  const [ddlData, setDdlData] = React.useState<MysqlTableDdl | null>(null);
  const [ddlLoading, setDdlLoading] = React.useState(false);

  const activeQueryTab = queryTabs.find((t) => t.id === activeQueryId) ?? queryTabs[0];

  const activeDbConfigView =
    driverId === 'postgres' ? configView?.postgres ?? configView?.mysql : configView?.mysql;
  const activeConfigured =
    driverId === 'sqlite'
      ? Boolean(configView?.sqlite?.configured)
      : Boolean(activeDbConfigView?.configured);

  const boundCred = React.useMemo(
    () => credentials.find((c) => c.id === activeDbConfigView?.credentialId) ?? null,
    [credentials, activeDbConfigView?.credentialId],
  );

  const loadDatabases = React.useCallback(
    async (preferredDb?: string, fallbackDb?: string) => {
      setLoadingDbs(true);
      setConnError('');
      try {
        const dbs = await opsApi.dbDatabases(accessKey, asset.id, driverId);
        setDatabases(dbs);
        setSelectedDb((prev) => pickDefaultDatabase(dbs, preferredDb, prev, fallbackDb));
      } catch (err) {
        setConnError(formatOpsError(err));
      } finally {
        setLoadingDbs(false);
      }
    },
    [accessKey, asset.id, driverId],
  );

  const loadCredentials = React.useCallback(async () => {
    if (!accessKey.trim()) return;
    setCredsLoading(true);
    try {
      const list = await opsApi.listCredentials(accessKey);
      setCredentials(list);
    } catch {
      // ignore
    } finally {
      setCredsLoading(false);
    }
  }, [accessKey]);

  const loadConfig = React.useCallback(async () => {
    try {
      const cfg = await opsApi.getConfig(accessKey, asset.id);
      setConfigView(cfg);
      setConfigLoaded(true);
      const rememberedDb = loadLastSelectedDb(asset.id);
      if (driverId === 'sqlite') {
        const sq = cfg.sqlite;
        if (sq?.configured && sq.path) {
          void loadDatabases(rememberedDb || undefined);
        } else {
          setSettingsOpen(true);
        }
      } else {
        const sub = driverId === 'postgres' ? cfg.postgres ?? cfg.mysql : cfg.mysql;
        if (sub.configured || sub.host) {
          void loadDatabases(rememberedDb || sub.database, sub.database);
        } else {
          setSettingsOpen(true);
        }
      }
    } catch (err) {
      setConfigLoaded(true);
      onNotify(`读取 ${driverLabel} 配置失败: ${formatOpsError(err)}`, 'error');
    }
  }, [accessKey, asset.id, driverId, driverLabel, loadDatabases, onNotify]);

  React.useEffect(() => {
    setSelectedDb('');
    setDatabases([]);
    setTables([]);
    setBrowsedTable(null);
    setBrowsedDb('');
    setQueryResult(null);
    setQueryError('');
    setPendingEdits({});
    setEditingCell(null);
    setDdlData(null);
    void loadConfig();
    void loadCredentials();
    void opsApi
      .listDrivers(accessKey)
      .then((list) => {
        const found = list.find((d) => d.id === driverId) ?? null;
        setDescriptor(found);
      })
      .catch(() => {
        // fallback defaults remain active
      });
  }, [accessKey, asset.id, driverId, loadConfig, loadCredentials]);

  const loadSchema = React.useCallback(
    async (dbName: string) => {
      if (!dbName && driverId !== 'sqlite') {
        setTables([]);
        return;
      }
      setLoadingSchema(true);
      try {
        const overview = await opsApi.dbSchema(accessKey, asset.id, dbName || undefined, driverId);
        setTables(overview.tables);
      } catch (err) {
        onNotify(`加载表结构失败: ${formatOpsError(err)}`, 'error');
      } finally {
        setLoadingSchema(false);
      }
    },
    [accessKey, asset.id, driverId, onNotify],
  );

  React.useEffect(() => {
    if (selectedDb) {
      void loadSchema(selectedDb);
    }
  }, [selectedDb, loadSchema]);

  // Safety guard: clear browsed context & pending edits if selectedDb drifts away from browsedDb
  React.useEffect(() => {
    if (browsedDb && selectedDb !== browsedDb) {
      setBrowsedTable(null);
      setBrowsedDb('');
      setPendingEdits({});
      setEditingCell(null);
    }
  }, [selectedDb, browsedDb]);

  const updateActiveSql = React.useCallback(
    (nextSql: string) => {
      setQueryTabs((prev) =>
        prev.map((t) => (t.id === activeQueryTab.id ? { ...t, sql: nextSql } : t)),
      );
    },
    [activeQueryTab.id],
  );

  const handleCloseQueryTab = React.useCallback((id: string) => {
    setQueryTabs((prev) => {
      const next = prev.filter((x) => x.id !== id);
      setActiveQueryId((cur) => (cur === id && next[0] ? next[0].id : cur));
      return next;
    });
  }, []);

  const handleAddQueryTab = React.useCallback(() => {
    const id = `q-${Date.now()}`;
    setQueryTabs((prev) => [...prev, { id, title: `Query ${prev.length + 1}`, sql: '' }]);
    setActiveQueryId(id);
  }, []);

  const runSql = React.useCallback(
    async (sqlToRun: string, tableContext: string | null = null) => {
      const trimmed = sqlToRun.trim();
      if (!trimmed) return;
      setRunningSql(true);
      setQueryError('');
      setPendingEdits({});
      setEditingCell(null);
      setBrowsedTable(tableContext);
      setBrowsedDb(tableContext ? selectedDb : '');
      try {
        const res = await opsApi.dbQuery(accessKey, asset.id, {
          database: selectedDb || undefined,
          sql: trimmed,
          maxRows,
          driver: driverId,
        });
        setQueryResult(res);
        setHistory((prev) => [
          {
            sql: trimmed,
            at: new Date().toLocaleTimeString('zh-CN', { hour12: false }),
            elapsedMs: res.elapsedMs,
            ok: true,
          },
          ...prev.slice(0, 29),
        ]);
      } catch (err) {
        const msg = formatOpsError(err);
        setQueryError(msg);
        setHistory((prev) => [
          {
            sql: trimmed,
            at: new Date().toLocaleTimeString('zh-CN', { hour12: false }),
            elapsedMs: 0,
            ok: false,
          },
          ...prev.slice(0, 29),
        ]);
      } finally {
        setRunningSql(false);
      }
    },
    [accessKey, asset.id, selectedDb, maxRows, driverId],
  );

  const handleExecuteEditorSql = React.useCallback(
    (sqlToRun: string) => {
      void runSql(sqlToRun, null);
    },
    [runSql],
  );

  const browseTable = React.useCallback(
    (tableName: string, page = 0) => {
      if (!selectedDb && driverId !== 'sqlite') return;
      const offset = page * PAGE_SIZE;
      const qualified = formatQualifiedTable(driverId, selectedDb, tableName, quoteChar);
      const sql = `SELECT * FROM ${qualified} LIMIT ${PAGE_SIZE}${offset > 0 ? ` OFFSET ${offset}` : ''};`;
      setViewMode('query');
      setBrowsePage(page);
      updateActiveSql(sql);
      void runSql(sql, tableName);
    },
    [selectedDb, driverId, quoteChar, runSql, updateActiveSql],
  );

  const openTableDdl = React.useCallback(
    async (tableName: string) => {
      if (!selectedDb && driverId !== 'sqlite') return;
      setViewMode('ddl');
      setDdlLoading(true);
      try {
        const ddl = await opsApi.dbDdl(
          accessKey,
          asset.id,
          tableName,
          selectedDb || undefined,
          driverId,
        );
        setDdlData(ddl);
      } catch (err) {
        onNotify(`读取 DDL 失败: ${formatOpsError(err)}`, 'error');
      } finally {
        setDdlLoading(false);
      }
    },
    [accessKey, asset.id, selectedDb, driverId, onNotify],
  );

  const browseTableInNewTab = React.useCallback(
    (tableName: string) => {
      if (!selectedDb && driverId !== 'sqlite') return;
      const id = `q-${Date.now()}`;
      const qualified = formatQualifiedTable(driverId, selectedDb, tableName, quoteChar);
      const sql = `SELECT * FROM ${qualified} LIMIT ${PAGE_SIZE};`;
      setQueryTabs((prev) => [...prev, { id, title: tableName, sql }]);
      setActiveQueryId(id);
      setViewMode('query');
      setBrowsePage(0);
      void runSql(sql, tableName);
    },
    [selectedDb, driverId, quoteChar, runSql],
  );

  const runSqlFromSidebar = React.useCallback(
    (
      sql: string,
      opts?: { title?: string; newTab?: boolean; tableContext?: string | null },
    ) => {
      setViewMode('query');
      if (opts?.newTab) {
        const id = `q-${Date.now()}`;
        setQueryTabs((prev) => [
          ...prev,
          { id, title: opts.title || `Query ${prev.length + 1}`, sql },
        ]);
        setActiveQueryId(id);
      } else {
        updateActiveSql(sql);
      }
      void runSql(sql, opts?.tableContext ?? null);
    },
    [runSql, updateActiveSql],
  );

  const insertSqlFromSidebar = React.useCallback(
    (sql: string, opts?: { replace?: boolean; newTab?: boolean; title?: string }) => {
      setViewMode('query');
      if (opts?.newTab) {
        const id = `q-${Date.now()}`;
        setQueryTabs((prev) => [
          ...prev,
          { id, title: opts.title || `Query ${prev.length + 1}`, sql },
        ]);
        setActiveQueryId(id);
      } else if (opts?.replace) {
        updateActiveSql(sql);
      } else {
        setQueryTabs((prev) =>
          prev.map((t) => {
            if (t.id !== activeQueryTab.id) return t;
            const cur = t.sql;
            const joined =
              cur.trim().length > 0
                ? `${cur}${cur.endsWith(' ') || cur.endsWith('\n') ? '' : ' '}${sql}`
                : sql;
            return { ...t, sql: joined };
          }),
        );
      }
    },
    [activeQueryTab.id, updateActiveSql],
  );

  const copyTableDdl = React.useCallback(
    async (tableName: string) => {
      if (!selectedDb && driverId !== 'sqlite') return;
      try {
        const ddl = await opsApi.dbDdl(
          accessKey,
          asset.id,
          tableName,
          selectedDb || undefined,
          driverId,
        );
        await navigator.clipboard.writeText(ddl.createSql);
        onNotify(`已复制 ${tableName} 建表语句 (DDL)`);
      } catch (err) {
        onNotify(`复制 DDL 失败: ${formatOpsError(err)}`, 'error');
      }
    },
    [accessKey, asset.id, selectedDb, driverId, onNotify],
  );

  const refreshSchema = React.useCallback(async () => {
    if (supportsRemoteRefresh) {
      await opsApi.dbRefresh(accessKey, asset.id).catch(() => {});
    }
    const targetDb = selectedDb || loadLastSelectedDb(asset.id);
    await loadDatabases(targetDb, selectedDb || undefined);
    if (selectedDb) await loadSchema(selectedDb);
  }, [supportsRemoteRefresh, accessKey, asset.id, selectedDb, loadDatabases, loadSchema]);

  const activeTableMeta = React.useMemo(
    () => (browsedTable ? tables.find((t) => t.name === browsedTable) ?? null : null),
    [browsedTable, tables],
  );

  const primaryKeyCols = React.useMemo(
    () =>
      activeTableMeta
        ? activeTableMeta.columns.filter((c) => c.isPrimaryKey).map((c) => c.name)
        : [],
    [activeTableMeta],
  );

  const canInlineEdit = Boolean(
    browsedTable && browsedDb && browsedDb === selectedDb && primaryKeyCols.length > 0,
  );

  const commitInlineEdits = React.useCallback(async () => {
    const pendingEditCount = Object.keys(pendingEdits).length;
    if (
      !canInlineEdit ||
      !browsedTable ||
      !browsedDb ||
      browsedDb !== selectedDb ||
      !queryResult ||
      pendingEditCount === 0
    ) {
      return;
    }
    const colIndexByName = new Map<string, number>();
    queryResult.columns.forEach((c, idx) => colIndexByName.set(c.name, idx));

    const editsByRow = new Map<number, Record<string, unknown>>();
    for (const [key, val] of Object.entries(pendingEdits)) {
      const sep = key.indexOf(':');
      if (sep <= 0) continue;
      const rowIdx = Number(key.slice(0, sep));
      const colName = key.slice(sep + 1);
      const cur = editsByRow.get(rowIdx) ?? {};
      cur[colName] = val;
      editsByRow.set(rowIdx, cur);
    }

    const edits: MysqlRowEdit[] = [];
    for (const [rowIdx, changes] of editsByRow.entries()) {
      const row = queryResult.rows[rowIdx];
      if (!row) continue;
      const primaryKeys: Record<string, unknown> = {};
      for (const pk of primaryKeyCols) {
        const idx = colIndexByName.get(pk);
        if (idx === undefined) {
          onNotify(`结果集中缺少主键列 \`${pk}\`，无法提交写回`, 'error');
          return;
        }
        primaryKeys[pk] = row[idx];
      }
      edits.push({ primaryKeys, changes });
    }

    setCommittingEdits(true);
    try {
      const res = await opsApi.dbCommitRows(accessKey, asset.id, {
        database: browsedDb,
        table: browsedTable,
        edits,
        driver: driverId,
      });
      onNotify(`已事务提交 ${res.rowsAffected} 行修改`);
      setPendingEdits({});
      setEditingCell(null);
      browseTable(browsedTable, browsePage);
    } catch (err) {
      onNotify(`提交修改失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setCommittingEdits(false);
    }
  }, [
    canInlineEdit,
    browsedTable,
    browsedDb,
    selectedDb,
    queryResult,
    pendingEdits,
    primaryKeyCols,
    accessKey,
    asset.id,
    driverId,
    onNotify,
    browseTable,
    browsePage,
  ]);

  const editorCompletionTables = React.useMemo(
    () => tables.map((t) => ({ name: t.name, columns: t.columns.map((c) => c.name) })),
    [tables],
  );

  const handleConfigSaved = React.useCallback(
    (updated: AssetOpsConfigView, nextDb?: string) => {
      setConfigView(updated);
      const nextTrimmed = nextDb?.trim();
      if (nextTrimmed) {
        saveLastSelectedDb(asset.id, nextTrimmed);
      }
      void loadDatabases(nextTrimmed || loadLastSelectedDb(asset.id), nextTrimmed);
    },
    [asset.id, loadDatabases],
  );

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-background">
      {/* Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-2">
          {onBackToOverview && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
              aria-label="查看资产概览"
              data-testid="db-back-overview"
              onClick={onBackToOverview}
              title="查看资产概览（保持当前工作台在线）"
            >
              <Info className="h-3.5 w-3.5" />
              概览
            </Button>
          )}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7 text-muted-foreground"
            onClick={() => setSchemaSidebarOpen((v) => !v)}
            title="折叠/展开数据表树"
          >
            {schemaSidebarOpen ? (
              <PanelLeftClose className="h-3.5 w-3.5" />
            ) : (
              <PanelLeftOpen className="h-3.5 w-3.5" />
            )}
          </Button>
          <Database className="h-3.5 w-3.5 text-sky-500" />
          <span className="font-semibold">{asset.name}</span>
          <Badge variant="outline" className="font-mono text-[10px]">
            {driverId === 'sqlite'
              ? configView?.sqlite?.path || 'SQLite'
              : activeDbConfigView
                ? `${boundCred?.username || activeDbConfigView.username}@${activeDbConfigView.host || '-'}:${activeDbConfigView.port}`
                : driverLabel}
          </Badge>
          {driverId === 'sqlite' && configView?.sqlite?.isRemote && (
            <Badge variant="secondary" className="text-[10px]">
              SSH 远端同步
            </Badge>
          )}
          {driverId !== 'sqlite' && activeDbConfigView?.credentialId && (
            <Badge
              variant="secondary"
              className="gap-1 text-[10px] text-amber-600 dark:text-amber-400"
            >
              <Lock className="h-2.5 w-2.5" />
              凭据: {boundCred?.name || activeDbConfigView.credentialId}
            </Badge>
          )}
          {asset.host_node_id && (
            <Badge variant="secondary" className="text-[10px]">
              PeerLink 隧道
            </Badge>
          )}

          <Select
            value={selectedDb}
            onChange={(e) => {
              const nextDb = e.target.value;
              setSelectedDb(nextDb);
              saveLastSelectedDb(asset.id, nextDb);
              setBrowsedTable(null);
              setBrowsedDb('');
              setPendingEdits({});
              setEditingCell(null);
            }}
            className="h-7 w-40 font-mono text-xs"
            disabled={databases.length === 0}
          >
            {databases.length === 0 ? (
              <option value="">{loadingDbs ? '加载中…' : '(未连接数据库)'}</option>
            ) : (
              databases.map((db) => (
                <option key={db} value={db}>
                  {db}
                </option>
              ))
            )}
          </Select>

          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7"
            aria-label={supportsRemoteRefresh ? '重新拉取并刷新库与表结构' : '刷新库与表结构'}
            data-testid="db-refresh-schema"
            disabled={loadingDbs || loadingSchema}
            onClick={() => void refreshSchema()}
            title={supportsRemoteRefresh ? '重新拉取并刷新库与表结构' : '刷新库与表结构'}
          >
            <RefreshCw
              className={cn('h-3.5 w-3.5', (loadingDbs || loadingSchema) && 'animate-spin')}
            />
          </Button>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <div className="flex items-center rounded-md bg-muted/60 p-0.5 text-[11px]">
            {(
              [
                { id: 'query', label: 'SQL 工作台' },
                { id: 'ddl', label: '表结构 DDL' },
                ...(supportsSchemaDiff ? [{ id: 'diff' as const, label: 'Schema 对比' }] : []),
              ] as const
            ).map((m) => (
              <button
                key={m.id}
                type="button"
                onClick={() => setViewMode(m.id)}
                className={cn(
                  'rounded px-2 py-0.5 transition-colors',
                  viewMode === m.id
                    ? 'bg-background font-medium text-foreground shadow-sm'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {m.label}
              </button>
            ))}
          </div>

          <Button
            type="button"
            size="sm"
            variant={activeConfigured ? 'outline' : 'default'}
            className="h-7 text-xs"
            aria-label="打开数据库连接设置"
            data-testid="conn-settings"
            onClick={() => {
              void loadCredentials();
              setSettingsOpen(true);
            }}
          >
            <Settings2 className="h-3 w-3" />
            连接设置
          </Button>
        </div>
      </div>

      {connError && (
        <div
          data-testid="conn-error"
          role="alert"
          className="flex items-center justify-between gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive"
        >
          <span className="truncate">{connError}</span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 shrink-0 text-[11px]"
            aria-label="打开连接设置检查配置"
            data-testid="conn-error-settings"
            onClick={() => setSettingsOpen(true)}
          >
            检查连接配置
          </Button>
        </div>
      )}

      {/* Main Split Workspace */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Left Schema Tree */}
        {schemaSidebarOpen && viewMode !== 'diff' && (
          <DbSchemaSidebar
            tables={tables}
            configLoaded={configLoaded}
            loadingSchema={loadingSchema}
            selectedDb={selectedDb}
            browsedTable={browsedTable}
            driverId={driverId}
            quoteChar={quoteChar}
            onBrowseTable={browseTable}
            onBrowseTableInNewTab={browseTableInNewTab}
            onOpenTableDdl={(tbl) => void openTableDdl(tbl)}
            onRunSql={runSqlFromSidebar}
            onInsertSql={insertSqlFromSidebar}
            onCopyTableDdl={(tbl) => void copyTableDdl(tbl)}
            onRefreshSchema={() => void refreshSchema()}
            onAddQueryTab={handleAddQueryTab}
            onNotify={onNotify}
          />
        )}

        {/* Right Workspace: Query Mode (always kept mounted so SQL undo/cursor & result grid survive) */}
        <div
          className={
            viewMode === 'query' ? 'flex min-w-0 flex-1 flex-col overflow-hidden' : 'hidden'
          }
        >
          <DbQueryEditorBar
            queryTabs={queryTabs}
            activeQueryTab={activeQueryTab}
            maxRows={maxRows}
            runningSql={runningSql}
            history={history}
            editorCompletionTables={editorCompletionTables}
            onSelectTab={setActiveQueryId}
            onCloseTab={handleCloseQueryTab}
            onAddTab={handleAddQueryTab}
            onChangeMaxRows={setMaxRows}
            onUpdateActiveSql={updateActiveSql}
            onExecuteSql={handleExecuteEditorSql}
          />

          <DbResultGrid
            queryResult={queryResult}
            queryError={queryError}
            maxRows={maxRows}
            runningSql={runningSql}
            selectedDb={selectedDb}
            browsedTable={browsedTable}
            browsePage={browsePage}
            canInlineEdit={canInlineEdit}
            primaryKeyCols={primaryKeyCols}
            pendingEdits={pendingEdits}
            editingCell={editingCell}
            committingEdits={committingEdits}
            driverId={driverId}
            quoteChar={quoteChar}
            onNotify={onNotify}
            onBrowsePage={browseTable}
            onSetPendingEdits={setPendingEdits}
            onSetEditingCell={setEditingCell}
            onCommitEdits={() => void commitInlineEdits()}
          />
        </div>

        {/* Right Workspace: DDL View (lazy keep-alive) */}
        {mountedDdl && (
          <div className={viewMode === 'ddl' ? 'flex min-h-0 min-w-0 flex-1 overflow-hidden' : 'hidden'}>
            <DbDdlView ddlData={ddlData} ddlLoading={ddlLoading} onNotify={onNotify} />
          </div>
        )}

        {/* Right Workspace: Schema Diff View (lazy keep-alive) */}
        {mountedDiff && (
          <div className={viewMode === 'diff' ? 'flex min-h-0 min-w-0 flex-1 overflow-hidden' : 'hidden'}>
            <DbSchemaDiffView
              asset={asset}
              allMysqlAssets={allMysqlAssets}
              accessKey={accessKey}
              onNotify={onNotify}
            />
          </div>
        )}
      </div>

      {/* Descriptor-Driven SQL Connection Settings Dialog */}
      <DbConfigDialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        asset={asset}
        accessKey={accessKey}
        driverId={driverId}
        driverLabel={driverLabel}
        defaultPort={defaultPort}
        defaultUser={defaultUser}
        credScope={credScope}
        configView={configView}
        credentials={credentials}
        credsLoading={credsLoading}
        onLoadCredentials={loadCredentials}
        onOpenVault={onOpenVault}
        onNotify={onNotify}
        onSaved={handleConfigSaved}
      />
    </div>
  );
}

/** Descriptor-driven SQL Database Workbench alias supporting MySQL, PostgreSQL, and SQLite. */
export const DatabaseWorkbench = MysqlWorkbench;
