import * as React from 'react';
import {
  ArrowRight,
  CheckCircle2,
  Copy,
  FileCode2,
  GitCompare,
  Loader2,
  Play,
  PlusCircle,
  TriangleAlert,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type MysqlSchemaDiffResult,
  type MysqlTableDdl,
  type OpsAssetRef,
} from '../../lib/opsApi';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Select } from '../ui/input';
import { SYSTEM_DATABASES } from './types';

export interface DbDdlViewProps {
  ddlData: MysqlTableDdl | null;
  ddlLoading: boolean;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export const DbDdlView = React.memo(function DbDdlView({
  ddlData,
  ddlLoading,
  onNotify,
}: DbDdlViewProps) {
  return (
    <div className="min-w-0 flex-1 overflow-y-auto p-4">
      {ddlLoading ? (
        <div className="flex items-center justify-center py-12 text-xs text-muted-foreground">
          <Loader2 className="mr-2 h-4 w-4 animate-spin" />
          正在读取表结构 DDL…
        </div>
      ) : !ddlData ? (
        <div className="flex h-full flex-col items-center justify-center gap-2 text-xs text-muted-foreground">
          <FileCode2 className="h-7 w-7 opacity-40" />
          <p>在左侧表树悬浮任意数据表，点击 DDL 图标即可查看建表语句与索引</p>
        </div>
      ) : (
        <div className="mx-auto max-w-4xl space-y-4">
          <div className="flex items-center justify-between">
            <div className="font-mono text-sm font-semibold">
              {ddlData.database}.{ddlData.table}
            </div>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 text-xs"
              onClick={() => {
                navigator.clipboard?.writeText(ddlData.createSql).catch(() => {});
                onNotify('已复制建表 DDL');
              }}
            >
              <Copy className="h-3 w-3" />
              复制 DDL
            </Button>
          </div>

          <pre className="overflow-x-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3.5 font-mono text-xs leading-relaxed text-foreground">
            {ddlData.createSql}
          </pre>

          <div className="rounded-md border bg-card">
            <div className="border-b px-3 py-2 text-xs font-semibold">
              索引列表 ({ddlData.indexes.length})
            </div>
            <table className="w-full text-left font-mono text-xs">
              <thead className="border-b bg-muted/40 text-muted-foreground">
                <tr>
                  <th className="px-3 py-1.5">索引名</th>
                  <th className="px-3 py-1.5">字段</th>
                  <th className="px-3 py-1.5">唯一性</th>
                  <th className="px-3 py-1.5">类型</th>
                </tr>
              </thead>
              <tbody className="divide-y">
                {ddlData.indexes.map((idx, i) => (
                  <tr key={`${idx.keyName}-${idx.columnName}-${i}`}>
                    <td className="px-3 py-1.5 font-medium">{idx.keyName}</td>
                    <td className="px-3 py-1.5">{idx.columnName}</td>
                    <td className="px-3 py-1.5">
                      {idx.nonUnique === 0 ? 'UNIQUE' : 'NON-UNIQUE'}
                    </td>
                    <td className="px-3 py-1.5 text-muted-foreground">{idx.indexType}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
});

export interface DbSchemaDiffViewProps {
  asset: OpsAssetRef;
  allMysqlAssets: OpsAssetRef[];
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function DbSchemaDiffView({
  asset,
  allMysqlAssets,
  accessKey,
  onNotify,
}: DbSchemaDiffViewProps) {
  const [diffSourceAssetId, setDiffSourceAssetId] = React.useState(asset.id);
  const [diffTargetAssetId, setDiffTargetAssetId] = React.useState(
    () => allMysqlAssets.find((a) => a.id !== asset.id)?.id ?? asset.id,
  );
  const [diffSourceDbs, setDiffSourceDbs] = React.useState<string[]>([]);
  const [diffTargetDbs, setDiffTargetDbs] = React.useState<string[]>([]);
  const [diffSourceDb, setDiffSourceDb] = React.useState('');
  const [diffTargetDb, setDiffTargetDb] = React.useState('');
  const [diffLoading, setDiffLoading] = React.useState(false);
  const [diffResult, setDiffResult] = React.useState<MysqlSchemaDiffResult | null>(null);
  const [syncConfirmOpen, setSyncConfirmOpen] = React.useState(false);
  const [applyingSync, setApplyingSync] = React.useState(false);

  React.useEffect(() => {
    if (!diffSourceAssetId) return;
    let cancelled = false;
    void opsApi
      .mysqlDatabases(accessKey, diffSourceAssetId)
      .then((list) => {
        if (cancelled) return;
        setDiffSourceDbs(list);
        const nonSys = list.find((d) => !SYSTEM_DATABASES.has(d.toLowerCase()));
        setDiffSourceDb((prev) => (prev && list.includes(prev) ? prev : nonSys ?? list[0] ?? ''));
      })
      .catch(() => {
        if (cancelled) return;
        setDiffSourceDbs([]);
        setDiffSourceDb('');
      });
    return () => {
      cancelled = true;
    };
  }, [diffSourceAssetId, accessKey]);

  React.useEffect(() => {
    if (!diffTargetAssetId) return;
    let cancelled = false;
    void opsApi
      .mysqlDatabases(accessKey, diffTargetAssetId)
      .then((list) => {
        if (cancelled) return;
        setDiffTargetDbs(list);
        const nonSys = list.find((d) => !SYSTEM_DATABASES.has(d.toLowerCase()));
        setDiffTargetDb((prev) => (prev && list.includes(prev) ? prev : nonSys ?? list[0] ?? ''));
      })
      .catch(() => {
        if (cancelled) return;
        setDiffTargetDbs([]);
        setDiffTargetDb('');
      });
    return () => {
      cancelled = true;
    };
  }, [diffTargetAssetId, accessKey]);

  const runSchemaDiff = async () => {
    if (!diffSourceAssetId || !diffTargetAssetId || !diffSourceDb || !diffTargetDb) {
      onNotify('请先选择源与目标 MySQL 实例及数据库', 'error');
      return;
    }
    setDiffLoading(true);
    try {
      const res = await opsApi.mysqlSchemaDiff(accessKey, {
        sourceAssetId: diffSourceAssetId,
        sourceDatabase: diffSourceDb,
        targetAssetId: diffTargetAssetId,
        targetDatabase: diffTargetDb,
      });
      setDiffResult(res);
    } catch (err) {
      onNotify(`Schema 对比失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setDiffLoading(false);
    }
  };

  const applyDiffMigration = async () => {
    if (!diffResult || !diffTargetAssetId || !diffTargetDb) return;
    if (diffResult.diffs.every((d) => d.status === 'matched')) return;
    setApplyingSync(true);
    try {
      await opsApi.mysqlQuery(accessKey, diffTargetAssetId, {
        database: diffTargetDb,
        sql: diffResult.migrationSql,
      });
      setSyncConfirmOpen(false);
      onNotify(`已同步表结构至 ${diffTargetDb}`);
      await runSchemaDiff();
    } catch (err) {
      onNotify(`执行迁移 DDL 失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setApplyingSync(false);
    }
  };

  const pendingDiffCount = diffResult
    ? diffResult.diffs.filter((d) => d.status !== 'matched').length
    : 0;
  const targetAssetName =
    allMysqlAssets.find((a) => a.id === diffTargetAssetId)?.name ?? diffTargetAssetId;

  return (
    <div className="flex min-w-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-card p-2.5 text-xs">
        <div className="flex flex-wrap items-center gap-2">
          <span className="inline-flex items-center gap-1.5 font-medium">
            <GitCompare className="h-3.5 w-3.5 text-muted-foreground" />
            Schema 对比
          </span>

          <Select
            value={diffSourceAssetId}
            onChange={(e) => setDiffSourceAssetId(e.target.value)}
            className="h-8 w-36 text-xs"
          >
            {allMysqlAssets.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name}
              </option>
            ))}
          </Select>
          <Select
            value={diffSourceDb}
            onChange={(e) => setDiffSourceDb(e.target.value)}
            className="h-8 w-36 font-mono text-xs"
          >
            {diffSourceDbs.length === 0 ? (
              <option value="">(未连通)</option>
            ) : (
              diffSourceDbs.map((db) => (
                <option key={db} value={db}>
                  {db}
                </option>
              ))
            )}
          </Select>

          <ArrowRight className="h-3.5 w-3.5 text-muted-foreground" />

          <Select
            value={diffTargetAssetId}
            onChange={(e) => setDiffTargetAssetId(e.target.value)}
            className="h-8 w-36 text-xs"
          >
            {allMysqlAssets.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name}
              </option>
            ))}
          </Select>
          <Select
            value={diffTargetDb}
            onChange={(e) => setDiffTargetDb(e.target.value)}
            className="h-8 w-36 font-mono text-xs"
          >
            {diffTargetDbs.length === 0 ? (
              <option value="">(未连通)</option>
            ) : (
              diffTargetDbs.map((db) => (
                <option key={db} value={db}>
                  {db}
                </option>
              ))
            )}
          </Select>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={diffLoading}
            onClick={() => void runSchemaDiff()}
          >
            {diffLoading ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <GitCompare className="h-3.5 w-3.5" />
            )}
            开始对比
          </Button>
          {diffResult && (
            <>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => {
                  navigator.clipboard?.writeText(diffResult.migrationSql).catch(() => {});
                  onNotify('已复制迁移 DDL');
                }}
              >
                <Copy className="h-3.5 w-3.5" />
                复制 DDL
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-8 text-xs"
                disabled={pendingDiffCount === 0}
                onClick={() => setSyncConfirmOpen(true)}
              >
                <Play className="h-3.5 w-3.5" />
                执行同步 DDL ({pendingDiffCount})
              </Button>
            </>
          )}
        </div>
      </div>

      {!diffResult ? (
        <div className="flex flex-1 items-center justify-center rounded-lg border border-dashed text-xs text-muted-foreground">
          选择源库与目标库后点击「开始对比」即可生成增量同步 DDL
        </div>
      ) : (
        <>
          <div className="overflow-hidden rounded-lg border">
            <table className="w-full text-left text-xs">
              <thead className="border-b bg-muted/50 text-muted-foreground">
                <tr>
                  <th className="px-3 py-2 font-medium">表 / 列名</th>
                  <th className="px-3 py-2 font-medium">源定义 ({diffResult.sourceDatabase})</th>
                  <th className="px-3 py-2 font-medium">目标定义 ({diffResult.targetDatabase})</th>
                  <th className="px-3 py-2 font-medium">状态</th>
                </tr>
              </thead>
              <tbody className="divide-y">
                {diffResult.diffs.map((item, idx) => (
                  <tr key={`${item.table}.${item.column}.${idx}`} className="hover:bg-muted/30">
                    <td className="px-3 py-2 font-mono">
                      <span className="text-muted-foreground">{item.table}.</span>
                      <span className="font-semibold">{item.column}</span>
                    </td>
                    <td className="px-3 py-2 font-mono text-emerald-600 dark:text-emerald-400">
                      {item.sourceDef}
                    </td>
                    <td className="px-3 py-2 font-mono text-muted-foreground">
                      {item.targetDef}
                    </td>
                    <td className="px-3 py-2">
                      {item.status === 'missing_in_target' ? (
                        <Badge variant="success" className="text-[10px]">
                          <PlusCircle className="mr-1 h-2.5 w-2.5" />
                          目标缺失
                        </Badge>
                      ) : item.status === 'type_mismatch' ? (
                        <Badge variant="warning" className="text-[10px]">
                          <TriangleAlert className="mr-1 h-2.5 w-2.5" />
                          类型/空值差异
                        </Badge>
                      ) : (
                        <Badge variant="outline" className="text-[10px]">
                          <CheckCircle2 className="mr-1 h-2.5 w-2.5 text-emerald-500" />
                          一致
                        </Badge>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          <div className="rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 text-foreground">
            <div className="mb-1.5 flex items-center justify-between text-[11px] text-muted-foreground">
              <span>增量迁移 SQL</span>
              <span className="font-mono">{pendingDiffCount} 项待同步变更</span>
            </div>
            <pre className="overflow-x-auto font-mono text-[11px] leading-relaxed text-foreground">
              {diffResult.migrationSql}
            </pre>
          </div>
        </>
      )}

      <Dialog
        open={syncConfirmOpen}
        onOpenChange={setSyncConfirmOpen}
        title="确认执行 Schema 同步 DDL"
        description={`将在目标实例「${targetAssetName}」的数据库 \`${diffTargetDb}\` 上执行 ${pendingDiffCount} 项表结构变更，请仔细核对迁移 SQL。`}
        className="max-w-2xl"
      >
        {diffResult && (
          <div className="space-y-3 text-xs">
            <pre className="max-h-64 overflow-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-[11px] leading-relaxed text-foreground">
              {diffResult.migrationSql}
            </pre>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                disabled={applyingSync}
                onClick={() => setSyncConfirmOpen(false)}
              >
                取消
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-8 text-xs"
                disabled={applyingSync}
                onClick={() => void applyDiffMigration()}
              >
                {applyingSync ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Play className="h-3.5 w-3.5" />
                )}
                确认同步 ({pendingDiffCount})
              </Button>
            </div>
          </div>
        )}
      </Dialog>
    </div>
  );
}
