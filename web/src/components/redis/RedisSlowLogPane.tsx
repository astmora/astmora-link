import * as React from 'react';
import { ArrowUpDown, Clock, Copy, RefreshCw, Search } from 'lucide-react';
import { formatOpsError, opsApi, type RedisSlowLogEntry } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import { Input, Select } from '../ui/input';
import { formatDurationUs } from './types';

interface RedisSlowLogPaneProps {
  accessKey: string;
  assetId: string;
  db: number;
  active?: boolean;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function RedisSlowLogPane({
  accessKey,
  assetId,
  db,
  active = true,
  onNotify,
}: RedisSlowLogPaneProps) {
  const [logs, setLogs] = React.useState<RedisSlowLogEntry[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [count, setCount] = React.useState(50);
  const [sortBy, setSortBy] = React.useState<'time' | 'duration'>('time');
  const [keyword, setKeyword] = React.useState('');
  const [clientFilter, setClientFilter] = React.useState('');
  const [autoSec, setAutoSec] = React.useState(0);

  const loadSlowLogs = React.useCallback(async () => {
    setLoading(true);
    try {
      const list = await opsApi.redisSlowLog(accessKey, assetId, { db, count });
      setLogs(list);
    } catch (err) {
      onNotify(`读取 SLOWLOG 失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setLoading(false);
    }
  }, [accessKey, assetId, count, db, onNotify]);

  React.useEffect(() => {
    void loadSlowLogs();
  }, [loadSlowLogs]);

  React.useEffect(() => {
    if (!active || autoSec <= 0) return;
    const timer = window.setInterval(() => {
      void loadSlowLogs();
    }, autoSec * 1000);
    return () => window.clearInterval(timer);
  }, [active, autoSec, loadSlowLogs]);

  const rows = React.useMemo(() => {
    const kw = keyword.trim().toLowerCase();
    const cl = clientFilter.trim().toLowerCase();
    const filtered = logs.filter((row) => {
      if (kw && !row.command.toLowerCase().includes(kw)) return false;
      if (
        cl &&
        !row.clientAddr.toLowerCase().includes(cl) &&
        !row.clientName.toLowerCase().includes(cl)
      ) {
        return false;
      }
      return true;
    });
    if (sortBy === 'duration') {
      return [...filtered].sort((a, b) => b.durationUs - a.durationUs);
    }
    return [...filtered].sort((a, b) => b.timestamp - a.timestamp || b.id - a.id);
  }, [logs, keyword, clientFilter, sortBy]);

  const durationClass = (us: number) => {
    if (us >= 50_000) return 'border-rose-500/40 bg-rose-500/10 text-rose-600 dark:text-rose-400';
    if (us >= 10_000)
      return 'border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400';
    return 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400';
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <Clock className="h-4 w-4 text-amber-500" />
          <span className="text-xs font-semibold">Redis 慢日志 (SLOWLOG GET)</span>
          <div className="relative">
            <Search className="pointer-events-none absolute left-2 top-2 h-3 w-3 text-muted-foreground" />
            <Input
              value={keyword}
              onChange={(e) => setKeyword(e.target.value)}
              placeholder="筛选命令关键词…"
              className="h-7 w-48 pl-7 font-mono text-xs"
            />
          </div>
          <Input
            value={clientFilter}
            onChange={(e) => setClientFilter(e.target.value)}
            placeholder="筛选客户端 IP/名称…"
            className="h-7 w-40 font-mono text-xs"
          />
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            onClick={() => setSortBy((s) => (s === 'time' ? 'duration' : 'time'))}
          >
            <ArrowUpDown className="h-3 w-3" />
            {sortBy === 'time' ? '按时间倒序' : '按耗时降序'}
          </Button>
          <Select
            value={String(count)}
            onChange={(e) => setCount(Number(e.target.value))}
            className="h-7 w-24 text-xs"
          >
            <option value="20">最近 20</option>
            <option value="50">最近 50</option>
            <option value="100">最近 100</option>
            <option value="200">最近 200</option>
          </Select>
          <Select
            value={String(autoSec)}
            onChange={(e) => setAutoSec(Number(e.target.value))}
            className="h-7 w-28 text-xs"
          >
            <option value="0">刷新: 手动</option>
            <option value="5">每 5s 刷新</option>
            <option value="15">每 15s 刷新</option>
          </Select>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            disabled={loading}
            onClick={() => void loadSlowLogs()}
          >
            <RefreshCw className={cn('h-3 w-3', loading && 'animate-spin')} />
            刷新
          </Button>
        </div>
      </div>

      <div className="min-h-0 flex-1 overflow-auto rounded-lg border bg-card">
        <table className="w-full text-left text-xs">
          <thead className="sticky top-0 border-b bg-muted/80 text-muted-foreground backdrop-blur">
            <tr>
              <th className="w-16 px-3 py-2 font-medium">ID</th>
              <th className="w-40 px-3 py-2 font-medium">执行时间</th>
              <th className="w-28 px-3 py-2 font-medium">耗时</th>
              <th className="w-44 px-3 py-2 font-medium">客户端</th>
              <th className="px-3 py-2 font-medium">命令</th>
              <th className="w-14 px-3 py-2 text-right font-medium">复制</th>
            </tr>
          </thead>
          <tbody className="divide-y font-mono">
            {rows.length === 0 ? (
              <tr>
                <td colSpan={6} className="py-10 text-center text-muted-foreground">
                  {loading ? '正在查询 SLOWLOG…' : '暂无慢日志记录'}
                </td>
              </tr>
            ) : (
              rows.map((row) => (
                <tr key={row.id} className="hover:bg-muted/25">
                  <td className="px-3 py-2 text-muted-foreground">#{row.id}</td>
                  <td className="px-3 py-2 text-muted-foreground">
                    {new Date(row.timestamp * 1000).toLocaleString('zh-CN', { hour12: false })}
                  </td>
                  <td className="px-3 py-2">
                    <span
                      className={cn(
                        'inline-block rounded border px-1.5 py-0.5 text-[11px] font-semibold',
                        durationClass(row.durationUs),
                      )}
                    >
                      {formatDurationUs(row.durationUs)}
                    </span>
                  </td>
                  <td className="px-3 py-2 text-muted-foreground">
                    {row.clientAddr || '-'}
                    {row.clientName ? ` (${row.clientName})` : ''}
                  </td>
                  <td className="break-all px-3 py-2 text-foreground">{row.command}</td>
                  <td className="px-3 py-2 text-right">
                    <button
                      type="button"
                      className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                      title="复制完整命令"
                      onClick={() => {
                        void navigator.clipboard
                          .writeText(row.command)
                          .then(() => onNotify('已复制慢日志命令'))
                          .catch(() => onNotify('复制失败', 'error'));
                      }}
                    >
                      <Copy className="h-3.5 w-3.5" />
                    </button>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
