import * as React from 'react';
import { Copy, Eraser, Loader2, Lock, Send, Terminal } from 'lucide-react';
import { formatOpsError, opsApi } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { REDIS_COMMAND_CATALOG, type RedisCommandCatalogItem } from './types';

interface CliHistoryRow {
  command: string;
  output: string;
  ok: boolean;
  at: string;
  durationMs: number;
}

interface RedisCliPaneProps {
  accessKey: string;
  assetId: string;
  db: number;
  readOnly: boolean;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const QUICK_COMMANDS = [
  'INFO server',
  'DBSIZE',
  'SLOWLOG GET 10',
  'CLIENT LIST',
  'MEMORY STATS',
  'CONFIG GET databases',
];

export function RedisCliPane({
  accessKey,
  assetId,
  db,
  readOnly,
  onNotify,
}: RedisCliPaneProps) {
  const storageKey = `astmora_redis_cli_hist:${assetId}`;
  const [cliInput, setCliInput] = React.useState('');
  const [cliRunning, setCliRunning] = React.useState(false);
  const [cliHistory, setCliHistory] = React.useState<CliHistoryRow[]>([]);
  const [cmdHistory, setCmdHistory] = React.useState<string[]>(() => {
    try {
      const raw = window.localStorage.getItem(storageKey);
      const parsed = raw ? JSON.parse(raw) : [];
      return Array.isArray(parsed) ? parsed.filter((s) => typeof s === 'string').slice(0, 100) : [];
    } catch {
      return [];
    }
  });
  const [histIdx, setHistIdx] = React.useState<number>(-1);
  const [acOpen, setAcOpen] = React.useState(false);
  const [acIdx, setAcIdx] = React.useState(0);
  const inputRef = React.useRef<HTMLInputElement | null>(null);

  React.useEffect(() => {
    try {
      const raw = window.localStorage.getItem(storageKey);
      const parsed = raw ? JSON.parse(raw) : [];
      setCmdHistory(
        Array.isArray(parsed) ? parsed.filter((s) => typeof s === 'string').slice(0, 100) : [],
      );
    } catch {
      setCmdHistory([]);
    }
    setHistIdx(-1);
  }, [storageKey]);

  const firstToken = React.useMemo(() => {
    const trimmed = cliInput.trimStart();
    if (!trimmed) return '';
    return trimmed.split(/\s+/)[0].toUpperCase();
  }, [cliInput]);

  const exactMatchCmd = React.useMemo(
    () => REDIS_COMMAND_CATALOG.find((c) => c.cmd === firstToken) ?? null,
    [firstToken],
  );

  const suggestions = React.useMemo<RedisCommandCatalogItem[]>(() => {
    const trimmed = cliInput.trimStart();
    if (!trimmed || /\s/.test(trimmed)) return [];
    const upper = trimmed.toUpperCase();
    return REDIS_COMMAND_CATALOG.filter((c) => c.cmd.startsWith(upper) && c.cmd !== upper).slice(
      0,
      8,
    );
  }, [cliInput]);

  React.useEffect(() => {
    setAcOpen(suggestions.length > 0);
    setAcIdx(0);
  }, [suggestions.length, cliInput]);

  const applySuggestion = (item: RedisCommandCatalogItem) => {
    setCliInput(`${item.cmd} `);
    setAcOpen(false);
    inputRef.current?.focus();
  };

  const runCommand = async (rawCmd: string) => {
    const cmd = rawCmd.trim();
    if (!cmd) return;
    setCliRunning(true);
    setAcOpen(false);
    const at = new Date().toLocaleTimeString('zh-CN', { hour12: false });

    const nextHist = [cmd, ...cmdHistory.filter((c) => c !== cmd)].slice(0, 100);
    setCmdHistory(nextHist);
    setHistIdx(-1);
    try {
      window.localStorage.setItem(storageKey, JSON.stringify(nextHist));
    } catch {
      // ignore storage quota errors
    }

    const started = performance.now();
    try {
      const res = await opsApi.redisExec(accessKey, assetId, cmd, db);
      const durationMs = Math.max(1, Math.round(performance.now() - started));
      setCliHistory((prev) => [
        { command: res.command, output: res.text, ok: true, at, durationMs },
        ...prev,
      ]);
      setCliInput('');
    } catch (err) {
      const durationMs = Math.max(1, Math.round(performance.now() - started));
      setCliHistory((prev) => [
        { command: cmd, output: formatOpsError(err), ok: false, at, durationMs },
        ...prev,
      ]);
    } finally {
      setCliRunning(false);
      window.requestAnimationFrame(() => inputRef.current?.focus());
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (acOpen && suggestions.length > 0) {
      if (e.key === 'Tab') {
        e.preventDefault();
        applySuggestion(suggestions[acIdx] ?? suggestions[0]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setAcOpen(false);
        return;
      }
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setAcIdx((i) => (i + 1) % suggestions.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setAcIdx((i) => (i - 1 + suggestions.length) % suggestions.length);
        return;
      }
    }

    if (e.key === 'ArrowUp' && cmdHistory.length > 0) {
      e.preventDefault();
      const next = Math.min(cmdHistory.length - 1, histIdx + 1);
      setHistIdx(next);
      setCliInput(cmdHistory[next] ?? '');
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (histIdx <= 0) {
        setHistIdx(-1);
        setCliInput('');
      } else {
        const next = histIdx - 1;
        setHistIdx(next);
        setCliInput(cmdHistory[next] ?? '');
      }
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2.5 p-4">
      {/* Quick Presets & Policy Pill */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5">
          {readOnly && (
            <Badge
              variant="outline"
              className="gap-1 border-amber-500/40 bg-amber-500/10 text-[10.5px] text-amber-600 dark:text-amber-400"
            >
              <Lock className="h-3 w-3" />
              只读保护中
            </Badge>
          )}
          {QUICK_COMMANDS.map((q) => (
            <button
              key={q}
              type="button"
              onClick={() => void runCommand(q)}
              className="rounded border bg-muted/40 px-2 py-0.5 font-mono text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
            >
              {q}
            </button>
          ))}
        </div>
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="h-7 px-2 text-xs text-muted-foreground"
          disabled={cliHistory.length === 0}
          onClick={() => setCliHistory([])}
        >
          <Eraser className="h-3.5 w-3.5" />
          清屏
        </Button>
      </div>

      {/* Input + Autocomplete */}
      <div className="relative">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void runCommand(cliInput);
          }}
          className="flex items-center gap-2"
        >
          <div className="flex flex-1 items-center gap-2 rounded-md border bg-card px-2.5">
            <Terminal className="h-3.5 w-3.5 text-rose-500" />
            <span className="font-mono text-[11px] text-muted-foreground">db{db}&gt;</span>
            <input
              ref={inputRef}
              value={cliInput}
              onChange={(e) => setCliInput(e.target.value)}
              onKeyDown={handleKeyDown}
              placeholder="输入 Redis 命令（↑/↓ 历史记录 · Tab 命令补全 · 硬护栏拦截 FLUSHALL/SHUTDOWN）"
              className="h-8 flex-1 bg-transparent font-mono text-xs outline-none"
            />
          </div>
          <Button type="submit" size="sm" className="h-8 text-xs" disabled={cliRunning}>
            {cliRunning ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Send className="h-3.5 w-3.5" />
            )}
            执行
          </Button>
        </form>

        {acOpen && suggestions.length > 0 && (
          <div className="absolute left-0 right-20 top-9 z-30 max-h-56 overflow-y-auto rounded-md border bg-popover p-1 shadow-lg">
            {suggestions.map((item, idx) => (
              <button
                key={item.cmd}
                type="button"
                onMouseDown={(e) => {
                  e.preventDefault();
                  applySuggestion(item);
                }}
                className={cn(
                  'flex w-full items-center justify-between gap-3 rounded px-2.5 py-1.5 text-left text-xs',
                  idx === acIdx ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/50',
                )}
              >
                <div className="flex items-center gap-2 font-mono">
                  <span className="font-semibold text-primary">{item.cmd}</span>
                  <span className="text-[11px] text-muted-foreground">{item.syntax}</span>
                </div>
                <span className="shrink-0 text-[11px] text-muted-foreground">{item.summary}</span>
              </button>
            ))}
          </div>
        )}
      </div>

      {/* Syntax Hint */}
      {exactMatchCmd && (
        <div className="flex items-center justify-between gap-2 rounded border bg-muted/30 px-2.5 py-1 font-mono text-[11px] text-muted-foreground">
          <span>
            <strong className="text-foreground">{exactMatchCmd.syntax}</strong> —{' '}
            {exactMatchCmd.summary}
          </span>
          <span className="shrink-0 text-[10px]">
            {exactMatchCmd.readonly ? '只读' : '写入'} · {exactMatchCmd.group}
          </span>
        </div>
      )}

      {/* Output Log */}
      <div className="flex-1 space-y-2 overflow-y-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-xs text-foreground">
        {cliHistory.length === 0 ? (
          <div className="text-muted-foreground">
            Redis 安全控制台（复用长连接 MultiplexedConnection · 策略护栏与全量审计 · ↑/↓ 切换历史）
          </div>
        ) : (
          cliHistory.map((row, idx) => (
            <div key={idx} className="space-y-1 border-b border-border/60 pb-2 last:border-0">
              <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                <button
                  type="button"
                  onClick={() => {
                    setCliInput(row.command);
                    inputRef.current?.focus();
                  }}
                  className="text-left hover:text-foreground"
                  title="点击填入输入框"
                >
                  <span className="font-semibold text-rose-600 dark:text-rose-400">redis[db{db}]&gt;</span> {row.command}
                </button>
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    onClick={() => {
                      void navigator.clipboard
                        .writeText(row.output)
                        .then(() => onNotify('已复制命令输出'))
                        .catch(() => onNotify('复制失败', 'error'));
                    }}
                    className="text-muted-foreground hover:text-foreground"
                    title="复制输出"
                  >
                    <Copy className="h-3 w-3" />
                  </button>
                  <span className="text-muted-foreground">{row.durationMs}ms</span>
                  <span>{row.at}</span>
                </div>
              </div>
              <pre
                className={cn(
                  'whitespace-pre-wrap break-all',
                  row.ok ? 'text-emerald-700 dark:text-emerald-300' : 'text-rose-600 dark:text-rose-400',
                )}
              >
                {row.output}
              </pre>
            </div>
          ))
        )}
      </div>
    </div>
  );
}
