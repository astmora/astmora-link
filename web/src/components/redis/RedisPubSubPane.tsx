import * as React from 'react';
import {
  Download,
  Eraser,
  Pause,
  Play,
  Plus,
  Radio,
  Search,
  Send,
  Unplug,
  X,
} from 'lucide-react';
import { buildRedisPubSubWsUrl, formatOpsError, opsApi } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Input, Select } from '../ui/input';

interface PubSubMessageRow {
  id: number;
  channel: string;
  pattern?: string | null;
  payload: string;
  timestamp: number;
}

interface RedisPubSubPaneProps {
  accessKey: string;
  assetId: string;
  db: number;
  active?: boolean;
  readOnly: boolean;
  onStatusChange?: (status: { connected: boolean; unread: number }) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function RedisPubSubPane({
  accessKey,
  assetId,
  db,
  active = true,
  readOnly,
  onStatusChange,
  onNotify,
}: RedisPubSubPaneProps) {
  const [connected, setConnected] = React.useState(false);
  const [connecting, setConnecting] = React.useState(false);
  const [paused, setPaused] = React.useState(false);
  const [droppedWhilePaused, setDroppedWhilePaused] = React.useState(0);
  const [unread, setUnread] = React.useState(0);
  const [subKind, setSubKind] = React.useState<'channel' | 'pattern'>('channel');
  const [subInput, setSubInput] = React.useState('');
  const [channels, setChannels] = React.useState<string[]>([]);
  const [patterns, setPatterns] = React.useState<string[]>([]);
  const [messages, setMessages] = React.useState<PubSubMessageRow[]>([]);
  const [filterText, setFilterText] = React.useState('');
  const [prettyIds, setPrettyIds] = React.useState<Set<number>>(() => new Set());

  const [pubChannel, setPubChannel] = React.useState('');
  const [pubPayload, setPubPayload] = React.useState('');
  const [publishing, setPublishing] = React.useState(false);

  const wsRef = React.useRef<WebSocket | null>(null);
  const pausedRef = React.useRef(false);
  const activeRef = React.useRef(active);
  const msgSeqRef = React.useRef(1);

  React.useEffect(() => {
    pausedRef.current = paused;
  }, [paused]);

  React.useEffect(() => {
    activeRef.current = active;
    if (active) {
      setUnread(0);
    }
  }, [active]);

  React.useEffect(() => {
    onStatusChange?.({ connected, unread });
  }, [connected, unread, onStatusChange]);

  const disconnect = React.useCallback(() => {
    if (wsRef.current) {
      wsRef.current.close();
      wsRef.current = null;
    }
    setConnected(false);
    setConnecting(false);
  }, []);

  React.useEffect(() => {
    return () => {
      if (wsRef.current) {
        wsRef.current.close();
        wsRef.current = null;
      }
    };
  }, []);

  const connectWs = React.useCallback(
    (initChannels?: string[], initPatterns?: string[]) => {
      if (wsRef.current) {
        wsRef.current.close();
      }
      setConnecting(true);
      const base = buildRedisPubSubWsUrl(accessKey, assetId, db);
      const url = new URL(base);
      const chList = initChannels ?? channels;
      const patList = initPatterns ?? patterns;
      if (chList.length > 0) url.searchParams.set('channels', chList.join(','));
      if (patList.length > 0) url.searchParams.set('patterns', patList.join(','));

      const ws = new WebSocket(url.toString());
      wsRef.current = ws;

      ws.onmessage = (ev) => {
        try {
          const data = JSON.parse(String(ev.data)) as {
            type?: string;
            channel?: string;
            pattern?: string | null;
            payload?: string;
            timestamp?: number;
            message?: string;
          };
          if (data.type === 'ready') {
            setConnected(true);
            setConnecting(false);
          } else if (data.type === 'error') {
            onNotify(data.message || 'Pub/Sub 错误', 'error');
            setConnecting(false);
          } else if (data.type === 'message') {
            if (pausedRef.current) {
              setDroppedWhilePaused((n) => n + 1);
              return;
            }
            if (!activeRef.current) {
              setUnread((n) => n + 1);
            }
            const id = msgSeqRef.current++;
            setMessages((prev) =>
              [
                {
                  id,
                  channel: data.channel || '',
                  pattern: data.pattern ?? null,
                  payload: data.payload ?? '',
                  timestamp: data.timestamp || Date.now(),
                },
                ...prev,
              ].slice(0, 500),
            );
          }
        } catch {
          // ignore malformed frame
        }
      };

      ws.onerror = () => {
        setConnecting(false);
        onNotify('Pub/Sub WebSocket 连接异常', 'error');
      };

      ws.onclose = () => {
        if (wsRef.current === ws) {
          wsRef.current = null;
        }
        setConnected(false);
        setConnecting(false);
      };
    },
    [accessKey, assetId, channels, db, onNotify, patterns],
  );

  const handleAddSub = (e: React.FormEvent) => {
    e.preventDefault();
    const target = subInput.trim();
    if (!target) return;

    if (subKind === 'channel') {
      const nextCh = channels.includes(target) ? channels : [...channels, target];
      setChannels(nextCh);
      setSubInput('');
      if (wsRef.current?.readyState === WebSocket.OPEN) {
        wsRef.current.send(JSON.stringify({ action: 'subscribe', channels: [target] }));
      } else {
        connectWs(nextCh, patterns);
      }
    } else {
      const nextPat = patterns.includes(target) ? patterns : [...patterns, target];
      setPatterns(nextPat);
      setSubInput('');
      if (wsRef.current?.readyState === WebSocket.OPEN) {
        wsRef.current.send(JSON.stringify({ action: 'psubscribe', channels: [target] }));
      } else {
        connectWs(channels, nextPat);
      }
    }
  };

  const handleRemoveSub = (kind: 'channel' | 'pattern', name: string) => {
    if (kind === 'channel') {
      setChannels((prev) => prev.filter((c) => c !== name));
      if (wsRef.current?.readyState === WebSocket.OPEN) {
        wsRef.current.send(JSON.stringify({ action: 'unsubscribe', channels: [name] }));
      }
    } else {
      setPatterns((prev) => prev.filter((p) => p !== name));
      if (wsRef.current?.readyState === WebSocket.OPEN) {
        wsRef.current.send(JSON.stringify({ action: 'punsubscribe', channels: [name] }));
      }
    }
  };

  const handlePublish = async (e: React.FormEvent) => {
    e.preventDefault();
    if (readOnly || !pubChannel.trim()) return;
    setPublishing(true);
    try {
      const res = await opsApi.redisPublish(accessKey, assetId, {
        db,
        channel: pubChannel.trim(),
        message: pubPayload,
      });
      onNotify(`已发布到 ${pubChannel.trim()}（${res.receivers} 个订阅者接收）`);
    } catch (err) {
      onNotify(`发布失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setPublishing(false);
    }
  };

  const filteredMessages = React.useMemo(() => {
    const q = filterText.trim().toLowerCase();
    if (!q) return messages;
    return messages.filter(
      (m) =>
        m.channel.toLowerCase().includes(q) ||
        m.payload.toLowerCase().includes(q) ||
        (m.pattern || '').toLowerCase().includes(q),
    );
  }, [messages, filterText]);

  const handleExportMessages = () => {
    const blob = new Blob([JSON.stringify(filteredMessages, null, 2)], {
      type: 'application/json',
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `redis-pubsub-${Date.now()}.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const tryFormatPayload = (raw: string) => {
    try {
      return JSON.stringify(JSON.parse(raw), null, 2);
    } catch {
      return raw;
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 p-4">
      {/* Subscription Controls */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border bg-card p-2.5">
        <form onSubmit={handleAddSub} className="flex flex-wrap items-center gap-1.5">
          <Select
            value={subKind}
            onChange={(e) => setSubKind(e.target.value as 'channel' | 'pattern')}
            className="h-7 w-28 font-mono text-xs"
          >
            <option value="channel">SUBSCRIBE</option>
            <option value="pattern">PSUBSCRIBE</option>
          </Select>
          <Input
            value={subInput}
            onChange={(e) => setSubInput(e.target.value)}
            placeholder={subKind === 'channel' ? '频道名，如 events:order' : '通配模式，如 events:*'}
            className="h-7 w-56 font-mono text-xs"
          />
          <Button type="submit" size="sm" className="h-7 text-xs">
            <Plus className="h-3 w-3" />
            添加订阅
          </Button>
        </form>

        <div className="flex flex-wrap items-center gap-1.5">
          <Badge
            variant={connected ? 'default' : 'outline'}
            className={cn(
              'font-mono text-[10.5px]',
              connected && 'bg-emerald-600 text-white hover:bg-emerald-600',
            )}
          >
            {connecting ? '连接中…' : connected ? '已连接订阅流' : '未连接'}
          </Badge>
          {connected ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 text-xs"
              onClick={disconnect}
            >
              <Unplug className="h-3 w-3" />
              断开
            </Button>
          ) : (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 text-xs"
              disabled={connecting}
              onClick={() => connectWs()}
            >
              <Radio className="h-3 w-3" />
              开始订阅
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-7 text-xs"
            onClick={() =>
              setPaused((v) => {
                if (v) setDroppedWhilePaused(0);
                return !v;
              })
            }
          >
            {paused ? <Play className="h-3 w-3" /> : <Pause className="h-3 w-3" />}
            {paused ? '继续' : '暂停'}
          </Button>
          {paused && droppedWhilePaused > 0 && (
            <Badge
              variant="outline"
              className="border-amber-500/40 bg-amber-500/10 font-mono text-[10px] text-amber-600 dark:text-amber-400"
            >
              已暂停 · 忽略 {droppedWhilePaused} 条
            </Badge>
          )}
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-7 text-xs"
            disabled={filteredMessages.length === 0}
            onClick={handleExportMessages}
          >
            <Download className="h-3 w-3" />
            导出
          </Button>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-7 text-xs"
            disabled={messages.length === 0}
            onClick={() => setMessages([])}
          >
            <Eraser className="h-3 w-3" />
            清空
          </Button>
        </div>
      </div>

      {/* Active Channels + Filter */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5 text-xs">
          {channels.length === 0 && patterns.length === 0 ? (
            <span className="text-muted-foreground">尚未添加订阅频道或模式</span>
          ) : (
            <>
              {channels.map((ch) => (
                <Badge key={`c:${ch}`} variant="secondary" className="gap-1 font-mono text-[11px]">
                  <button
                    type="button"
                    onClick={() => setPubChannel(ch)}
                    className="hover:underline"
                    title="点击填入下方 PUBLISH 频道"
                  >
                    CH: {ch}
                  </button>
                  <button
                    type="button"
                    onClick={() => handleRemoveSub('channel', ch)}
                    className="hover:text-destructive"
                    title="取消订阅"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </Badge>
              ))}
              {patterns.map((pat) => (
                <Badge key={`p:${pat}`} variant="outline" className="gap-1 font-mono text-[11px]">
                  <span>PAT: {pat}</span>
                  <button
                    type="button"
                    onClick={() => handleRemoveSub('pattern', pat)}
                    className="hover:text-destructive"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </Badge>
              ))}
            </>
          )}
        </div>
        <div className="relative">
          <Search className="pointer-events-none absolute left-2 top-2 h-3 w-3 text-muted-foreground" />
          <Input
            value={filterText}
            onChange={(e) => setFilterText(e.target.value)}
            placeholder="过滤频道/消息体…"
            className="h-7 w-52 pl-7 font-mono text-xs"
          />
        </div>
      </div>

      {/* Message Stream */}
      <div className="min-h-0 flex-1 space-y-1.5 overflow-y-auto rounded-lg border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-xs text-foreground">
        {filteredMessages.length === 0 ? (
          <div className="py-10 text-center text-muted-foreground">
            {connected
              ? paused
                ? '已暂停接收新消息'
                : '等待订阅频道推送消息…'
              : '输入频道或模式后点击「添加订阅」即可通过独立连接实时接收 Pub/Sub 消息'}
          </div>
        ) : (
          filteredMessages.map((msg) => {
            const isPretty = prettyIds.has(msg.id);
            return (
              <div
                key={msg.id}
                onClick={() =>
                  setPrettyIds((prev) => {
                    const next = new Set(prev);
                    if (next.has(msg.id)) next.delete(msg.id);
                    else next.add(msg.id);
                    return next;
                  })
                }
                className="cursor-pointer space-y-1 rounded-md border border-border/80 bg-card p-2.5 shadow-sm transition-colors hover:border-primary/40"
              >
                <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                  <div className="flex items-center gap-2">
                    <span className="font-semibold text-sky-600 dark:text-sky-400">{msg.channel}</span>
                    {msg.pattern && (
                      <span className="rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300">
                        pattern: {msg.pattern}
                      </span>
                    )}
                  </div>
                  <span className="text-muted-foreground">
                    {new Date(msg.timestamp).toLocaleTimeString('zh-CN', { hour12: false })}
                  </span>
                </div>
                <pre className="whitespace-pre-wrap break-all text-emerald-700 dark:text-emerald-300">
                  {isPretty ? tryFormatPayload(msg.payload) : msg.payload}
                </pre>
              </div>
            );
          })
        )}
      </div>

      {/* Bottom Publish Bar */}
      <form
        onSubmit={(e) => void handlePublish(e)}
        className="flex flex-wrap items-center gap-2 rounded-lg border bg-card p-2"
      >
        <Input
          value={pubChannel}
          onChange={(e) => setPubChannel(e.target.value)}
          disabled={readOnly}
          placeholder="发布目标 Channel"
          className="h-8 w-48 font-mono text-xs"
        />
        <Input
          value={pubPayload}
          onChange={(e) => setPubPayload(e.target.value)}
          disabled={readOnly}
          placeholder="消息 Payload（文本或 JSON）"
          className="h-8 flex-1 font-mono text-xs"
        />
        <Button
          type="submit"
          size="sm"
          className="h-8 text-xs"
          disabled={readOnly || publishing || !pubChannel.trim()}
        >
          <Send className="h-3.5 w-3.5" />
          PUBLISH
        </Button>
      </form>
    </div>
  );
}
