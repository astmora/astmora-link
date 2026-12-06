import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ArrowLeftRight,
  Check,
  Copy,
  Globe,
  Pause,
  Play,
  Plus,
  RefreshCw,
  ShieldCheck,
  Terminal,
  Trash2,
  Wifi,
  Zap,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from './ui/card';
import { Input, Label, Select } from './ui/input';
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from './ui/table';
import { cn } from '../lib/utils';

export interface PortForwardAsset {
  id: string;
  kind: string;
  name: string;
  alias: string;
  host_node_id?: string;
  is_primary_node: boolean;
  online: boolean;
  virtual_ip?: string;
  target_host?: string;
  target_port?: number;
  target_proto: string;
}

export interface PortForwardView {
  id: string;
  name: string;
  asset_id?: string | null;
  asset_name: string;
  dst_node_id: string;
  proto: 'tcp' | 'udp';
  listen_addr: string;
  bound_addr?: string | null;
  remote_host: string;
  remote_port: number;
  persist: boolean;
  enabled: boolean;
  status: string;
  path_kind?: string | null;
  rtt_ms?: number | null;
  active_conns: number;
  total_conns: number;
  bytes_tx: number;
  bytes_rx: number;
  last_error?: string | null;
  created_at: number;
}

interface PortForwardsPanelProps {
  assets: PortForwardAsset[];
  clientIsLocal: boolean;
  localToken: string;
  active?: boolean;
  selfNodeId?: string;
  proxyAddr?: string | null;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const PORT_PRESETS: { label: string; proto: 'tcp' | 'udp'; port: string }[] = [
  { label: 'SSH :22', proto: 'tcp', port: '22' },
  { label: 'RDP :3389', proto: 'tcp', port: '3389' },
  { label: 'MySQL :3306', proto: 'tcp', port: '3306' },
  { label: 'Postgres :5432', proto: 'tcp', port: '5432' },
  { label: 'Redis :6379', proto: 'tcp', port: '6379' },
  { label: 'HTTP :80', proto: 'tcp', port: '80' },
  { label: 'Web :8080', proto: 'tcp', port: '8080' },
  { label: 'WG UDP :51820', proto: 'udp', port: '51820' },
  { label: 'DNS UDP :53', proto: 'udp', port: '53' },
  { label: '串流 UDP :16890', proto: 'udp', port: '16890' },
];

function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function PortForwardsPanel({
  assets,
  clientIsLocal,
  localToken,
  active = true,
  selfNodeId,
  proxyAddr,
  onNotify,
}: PortForwardsPanelProps) {
  const selectableAssets = useMemo(
    () =>
      assets.filter(
        (a) => Boolean(a.host_node_id) && (!selfNodeId || a.host_node_id !== selfNodeId),
      ),
    [assets, selfNodeId],
  );

  const [forwards, setForwards] = useState<PortForwardView[]>([]);
  const [loading, setLoading] = useState(false);
  const [creating, setCreating] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  // Form state
  const [selectedAssetId, setSelectedAssetId] = useState<string>('');
  const [proto, setProto] = useState<'tcp' | 'udp'>('tcp');
  const [localPort, setLocalPort] = useState<string>('0');
  const [remoteHost, setRemoteHost] = useState<string>('127.0.0.1');
  const [remotePort, setRemotePort] = useState<string>('22');
  const [ruleName, setRuleName] = useState<string>('');
  const [exposeLan, setExposeLan] = useState<boolean>(false);
  const [persist, setPersist] = useState<boolean>(true);
  const [formError, setFormError] = useState<string>('');

  const canManageLocal = clientIsLocal && localToken.length > 0;

  useEffect(() => {
    if (!selectedAssetId && selectableAssets.length > 0) {
      const first = selectableAssets[0];
      setSelectedAssetId(first.id);
      if (first.target_host) setRemoteHost(first.target_host);
      if (first.target_port) setRemotePort(String(first.target_port));
      if (first.target_proto === 'udp') setProto('udp');
    }
  }, [selectableAssets, selectedAssetId]);

  const fetchForwards = useCallback(
    async (silent = false) => {
      if (!canManageLocal) return;
      if (!silent) setLoading(true);
      try {
        const res = await fetch('/api/local/forwards', {
          headers: { Authorization: `Bearer ${localToken}` },
        });
        const data = await res.json();
        if (res.ok && data?.ok && Array.isArray(data.forwards)) {
          setForwards(data.forwards as PortForwardView[]);
        }
      } catch {
        // Ignore transient poll errors
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [canManageLocal, localToken],
  );

  useEffect(() => {
    if (!canManageLocal || !active) return;
    void fetchForwards(false);
    const timer = window.setInterval(() => {
      void fetchForwards(true);
    }, 3000);
    return () => window.clearInterval(timer);
  }, [canManageLocal, active, fetchForwards]);

  function handleSelectAsset(assetId: string) {
    setSelectedAssetId(assetId);
    const found = selectableAssets.find((a) => a.id === assetId);
    if (!found) return;
    setRemoteHost(found.target_host || '127.0.0.1');
    if (found.target_port) {
      setRemotePort(String(found.target_port));
    } else if (found.kind === 'desktop') {
      setRemotePort('3389');
    } else {
      setRemotePort('22');
    }
    setProto(found.target_proto === 'udp' ? 'udp' : 'tcp');
  }

  async function handleCreate(e: React.FormEvent) {
    e.preventDefault();
    if (!canManageLocal) return;
    setFormError('');
    const parsedRemotePort = Number(remotePort.trim());
    if (!Number.isInteger(parsedRemotePort) || parsedRemotePort < 1 || parsedRemotePort > 65535) {
      setFormError('请输入有效的远端目标端口 (1-65535)');
      return;
    }
    const parsedLocalPort = localPort.trim() === '' ? 0 : Number(localPort.trim());
    if (!Number.isInteger(parsedLocalPort) || parsedLocalPort < 0 || parsedLocalPort > 65535) {
      setFormError('本地监听端口必须为 0（自动分配）或 1-65535');
      return;
    }
    if (!selectedAssetId) {
      setFormError('请选择一个目标设备或服务资产');
      return;
    }

    setCreating(true);
    try {
      const res = await fetch('/api/local/forwards', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${localToken}`,
        },
        body: JSON.stringify({
          name: ruleName.trim() || undefined,
          asset_id: selectedAssetId,
          proto,
          local_port: parsedLocalPort,
          expose_lan: exposeLan,
          remote_host: remoteHost.trim() || '127.0.0.1',
          remote_port: parsedRemotePort,
          persist,
        }),
      });
      const data = await res.json();
      if (!res.ok || !data?.ok) {
        const msg = data?.error || '创建端口映射失败';
        setFormError(msg);
        onNotify(msg, 'error');
        return;
      }
      const created = data.forward as PortForwardView;
      setForwards((prev) => [...prev, created]);
      setRuleName('');
      setLocalPort('0');
      onNotify(
        `已开启 ${created.proto.toUpperCase()} 映射 ${created.bound_addr || created.listen_addr} → ${created.remote_host}:${created.remote_port}`,
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : '网络异常';
      setFormError(msg);
      onNotify(msg, 'error');
    } finally {
      setCreating(false);
    }
  }

  async function handleToggle(fwd: PortForwardView) {
    if (!canManageLocal) return;
    setBusyId(fwd.id);
    try {
      const res = await fetch(`/api/local/forwards/${encodeURIComponent(fwd.id)}/toggle`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${localToken}`,
        },
        body: JSON.stringify({ enabled: !fwd.enabled }),
      });
      const data = await res.json();
      if (!res.ok || !data?.ok) {
        onNotify(data?.error || '切换映射状态失败', 'error');
        return;
      }
      const updated = data.forward as PortForwardView;
      setForwards((prev) => prev.map((x) => (x.id === updated.id ? updated : x)));
      onNotify(updated.enabled ? `已恢复映射：${updated.name}` : `已暂停映射：${updated.name}`);
    } catch {
      onNotify('切换映射状态失败', 'error');
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(fwd: PortForwardView) {
    if (!canManageLocal) return;
    setBusyId(fwd.id);
    try {
      const res = await fetch(`/api/local/forwards/${encodeURIComponent(fwd.id)}`, {
        method: 'DELETE',
        headers: { Authorization: `Bearer ${localToken}` },
      });
      const data = await res.json();
      if (!res.ok || !data?.ok) {
        onNotify(data?.error || '删除映射失败', 'error');
        return;
      }
      setForwards((prev) => prev.filter((x) => x.id !== fwd.id));
      onNotify(`已移除端口映射：${fwd.name}`);
    } catch {
      onNotify('删除映射失败', 'error');
    } finally {
      setBusyId(null);
    }
  }

  async function copyAddr(id: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedId(id);
      onNotify(`已复制 ${value}`);
      window.setTimeout(() => setCopiedId(null), 1500);
    } catch {
      onNotify('请手动复制地址', 'error');
    }
  }

  const activeCount = forwards.filter((f) => f.enabled).length;
  const totalTx = forwards.reduce((acc, f) => acc + (f.bytes_tx || 0), 0);
  const totalRx = forwards.reduce((acc, f) => acc + (f.bytes_rx || 0), 0);

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-4">
        <div>
          <div className="flex items-center gap-2">
            <ArrowLeftRight className="h-4 w-4 text-primary" />
            <h1 className="text-base font-semibold tracking-tight">端口映射与加密隧道</h1>
            <Badge variant="outline" className="text-[10px]">
              无 TUN 零信任
            </Badge>
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            TCP 走 PeerLink Ch2 加密多路复用流，UDP 走 PeerLink Ch1 零队头阻塞数据报；支持 P2P
            直连热升级与 Relay 自动故障转移。
          </p>
        </div>
        <div className="flex items-center gap-2">
          {proxyAddr && (
            <Badge variant="secondary" className="gap-1 font-mono text-[11px]">
              <Globe className="h-3 w-3" />
              SOCKS5/HTTP {proxyAddr}
            </Badge>
          )}
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            disabled={!canManageLocal || loading}
            onClick={() => void fetchForwards(false)}
          >
            <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
            刷新
          </Button>
        </div>
      </div>

      {/* Non-local browser mode notice */}
      {!canManageLocal ? (
        <Card className="border-amber-500/30 bg-amber-500/5">
          <CardHeader className="pb-2">
            <CardTitle className="flex items-center gap-2 text-sm">
              <Terminal className="h-4 w-4 text-amber-500" />
              端口映射需要在本机 astmora-node 控制台管理
            </CardTitle>
            <CardDescription className="text-xs">
              你当前打开的是远端控制面页面，浏览器无法直接绑定本机 TCP/UDP 监听端口。请在本地运行{' '}
              <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px]">
                astmora-node run
              </code>{' '}
              并打开本机控制台（默认{' '}
              <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px]">
                http://127.0.0.1:16889
              </code>
              ），或直接使用命令行快速映射：
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-2 text-xs">
            <pre className="overflow-x-auto rounded-md border bg-background/80 p-3 font-mono text-[11px] leading-relaxed">
              {`# 启动节点时自动映射 TCP / UDP 端口（无需 TUN）
astmora-node run -L 13306:home-mysql:3306 -L udp:15182:home-pc:51820

# 或使用 linkctl CLI 临时直连 / 动态管理本地映射
linkctl connect home-mysql --listen 127.0.0.1:13306
linkctl connect home-pc --proto udp --port 51820 --listen 127.0.0.1:15182
linkctl forward add 13306:home-mysql:3306 --persist`}
            </pre>
          </CardContent>
        </Card>
      ) : (
        <>
          {/* Summary strip */}
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
            <div className="rounded-md border bg-card px-3.5 py-2.5">
              <div className="text-[11px] text-muted-foreground">运行中映射</div>
              <div className="mt-1 flex items-baseline gap-1.5 font-mono text-lg font-semibold">
                <span>{activeCount}</span>
                <span className="text-xs font-normal text-muted-foreground">
                  / {forwards.length}
                </span>
              </div>
            </div>
            <div className="rounded-md border bg-card px-3.5 py-2.5">
              <div className="text-[11px] text-muted-foreground">活跃连接 / 隧道</div>
              <div className="mt-1 font-mono text-lg font-semibold">
                {forwards.reduce((s, f) => s + (f.active_conns || 0), 0)}
              </div>
            </div>
            <div className="rounded-md border bg-card px-3.5 py-2.5">
              <div className="text-[11px] text-muted-foreground">累计上行 (TX)</div>
              <div className="mt-1 font-mono text-lg font-semibold">{formatBytes(totalTx)}</div>
            </div>
            <div className="rounded-md border bg-card px-3.5 py-2.5">
              <div className="text-[11px] text-muted-foreground">累计下行 (RX)</div>
              <div className="mt-1 font-mono text-lg font-semibold">{formatBytes(totalRx)}</div>
            </div>
          </div>

          {/* Create form */}
          <Card>
            <CardHeader className="pb-3">
              <CardTitle className="flex items-center gap-2 text-sm">
                <Plus className="h-4 w-4 text-primary" />
                新建本地端口映射
              </CardTitle>
              <CardDescription className="text-xs">
                将远端设备或内网服务安全映射到本地端口，按需自动建立 Noise 加密 P2P 通道并支持断线自愈。
              </CardDescription>
            </CardHeader>
            <CardContent>
              <form onSubmit={handleCreate} className="space-y-4">
                {/* Quick service presets */}
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="text-[11px] text-muted-foreground">快捷端口：</span>
                  {PORT_PRESETS.map((p) => (
                    <button
                      key={p.label}
                      type="button"
                      onClick={() => {
                        setProto(p.proto);
                        setRemotePort(p.port);
                      }}
                      className={cn(
                        'rounded border px-2 py-0.5 text-[11px] transition-colors',
                        proto === p.proto && remotePort === p.port
                          ? 'border-primary bg-primary/10 text-primary'
                          : 'border-border/70 bg-background text-muted-foreground hover:border-border hover:text-foreground',
                      )}
                    >
                      {p.label}
                    </button>
                  ))}
                </div>

                <div className="grid grid-cols-1 gap-3 sm:grid-cols-12">
                  <div className="sm:col-span-4">
                    <Label className="text-xs">目标设备 / 资产</Label>
                    <Select
                      value={selectedAssetId}
                      onChange={(e) => handleSelectAsset(e.target.value)}
                      className="mt-1 h-8 text-xs"
                    >
                      {selectableAssets.length === 0 ? (
                        <option value="">暂无可用远端节点或服务资产</option>
                      ) : (
                        selectableAssets.map((a) => (
                          <option key={a.id} value={a.id}>
                            {a.online ? '● ' : '○ '}
                            {a.name}
                            {a.target_port
                              ? ` (${a.target_host || '127.0.0.1'}:${a.target_port})`
                              : a.virtual_ip
                                ? ` (${a.virtual_ip})`
                                : ''}
                          </option>
                        ))
                      )}
                    </Select>
                  </div>

                  <div className="sm:col-span-2">
                    <Label className="text-xs">协议通道</Label>
                    <Select
                      value={proto}
                      onChange={(e) => setProto(e.target.value === 'udp' ? 'udp' : 'tcp')}
                      className="mt-1 h-8 text-xs"
                    >
                      <option value="tcp">TCP (Ch2)</option>
                      <option value="udp">UDP (Ch1)</option>
                    </Select>
                  </div>

                  <div className="sm:col-span-2">
                    <Label className="text-xs">本地端口 (0=自动)</Label>
                    <Input
                      type="number"
                      min={0}
                      max={65535}
                      value={localPort}
                      onChange={(e) => setLocalPort(e.target.value)}
                      placeholder="0 或 13306"
                      className="mt-1 h-8 font-mono text-xs"
                    />
                  </div>

                  <div className="sm:col-span-2">
                    <Label className="text-xs">远端主机</Label>
                    <Input
                      value={remoteHost}
                      onChange={(e) => setRemoteHost(e.target.value)}
                      placeholder="127.0.0.1"
                      className="mt-1 h-8 font-mono text-xs"
                    />
                  </div>

                  <div className="sm:col-span-2">
                    <Label className="text-xs">远端端口</Label>
                    <Input
                      type="number"
                      min={1}
                      max={65535}
                      value={remotePort}
                      onChange={(e) => setRemotePort(e.target.value)}
                      placeholder="3306"
                      className="mt-1 h-8 font-mono text-xs"
                    />
                  </div>
                </div>

                <div className="flex flex-wrap items-center justify-between gap-3 pt-1">
                  <div className="flex flex-wrap items-center gap-4">
                    <Input
                      value={ruleName}
                      onChange={(e) => setRuleName(e.target.value)}
                      placeholder="备注名称（可选，如：家里 MySQL）"
                      className="h-8 w-52 text-xs"
                    />
                    <label className="flex cursor-pointer items-center gap-1.5 text-xs text-muted-foreground">
                      <input
                        type="checkbox"
                        checked={exposeLan}
                        onChange={(e) => setExposeLan(e.target.checked)}
                        className="h-3.5 w-3.5 rounded border-border"
                      />
                      局域网可见 (0.0.0.0)
                    </label>
                    <label className="flex cursor-pointer items-center gap-1.5 text-xs text-muted-foreground">
                      <input
                        type="checkbox"
                        checked={persist}
                        onChange={(e) => setPersist(e.target.checked)}
                        className="h-3.5 w-3.5 rounded border-border"
                      />
                      持久化（重启自动恢复）
                    </label>
                  </div>

                  <Button
                    type="submit"
                    size="sm"
                    disabled={creating || selectableAssets.length === 0}
                    className="h-8 text-xs"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    {creating ? '正在绑定…' : '创建端口映射'}
                  </Button>
                </div>

                {formError && <p className="text-xs text-destructive">{formError}</p>}
              </form>
            </CardContent>
          </Card>

          {/* Active rules table */}
          <div className="rounded-md border bg-card">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead className="w-[22%]">规则 / 资产</TableHead>
                  <TableHead className="w-[8%]">协议</TableHead>
                  <TableHead className="w-[20%]">本地监听地址</TableHead>
                  <TableHead className="w-[16%]">远端目标</TableHead>
                  <TableHead className="w-[14%]">通道路径</TableHead>
                  <TableHead className="w-[12%]">连接 / 流量</TableHead>
                  <TableHead className="w-[8%] text-right">操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {forwards.length === 0 ? (
                  <TableRow>
                    <TableCell colSpan={7} className="py-10 text-center text-xs text-muted-foreground">
                      暂无端口映射规则。可在上方选择目标设备或数据库/服务一键创建，或用{' '}
                      <code className="rounded bg-muted px-1 py-0.5 font-mono">
                        astmora-node run -L 13306:home-mysql:3306
                      </code>{' '}
                      启动。
                    </TableCell>
                  </TableRow>
                ) : (
                  forwards.map((f) => {
                    const addr = f.bound_addr || f.listen_addr;
                    const isBusy = busyId === f.id;
                    const statusColor =
                      f.status === 'active'
                        ? 'bg-emerald-500'
                        : f.status === 'listening'
                          ? 'bg-sky-500'
                          : f.status === 'error'
                            ? 'bg-rose-500'
                            : 'bg-muted-foreground/40';
                    return (
                      <TableRow key={f.id}>
                        <TableCell>
                          <div className="flex items-start gap-2">
                            <span
                              className={cn('mt-1.5 h-2 w-2 shrink-0 rounded-full', statusColor)}
                              title={f.status}
                            />
                            <div className="min-w-0">
                              <div className="flex items-center gap-1.5">
                                <span className="truncate text-xs font-medium">{f.name}</span>
                                {f.persist && (
                                  <Badge variant="outline" className="px-1 py-0 text-[10px]">
                                    持久化
                                  </Badge>
                                )}
                              </div>
                              <div className="truncate text-[11px] text-muted-foreground">
                                {f.asset_name}
                              </div>
                              {f.last_error && (
                                <div className="mt-0.5 truncate text-[11px] text-destructive">
                                  {f.last_error}
                                </div>
                              )}
                            </div>
                          </div>
                        </TableCell>

                        <TableCell>
                          <Badge
                            variant={f.proto === 'udp' ? 'secondary' : 'outline'}
                            className="font-mono text-[10px] uppercase"
                          >
                            {f.proto}
                          </Badge>
                        </TableCell>

                        <TableCell>
                          <div className="flex items-center gap-1.5">
                            <code className="rounded bg-muted/60 px-1.5 py-0.5 font-mono text-[11px]">
                              {addr}
                            </code>
                            <button
                              type="button"
                              title="复制本地连接地址"
                              onClick={() => void copyAddr(f.id, addr)}
                              className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            >
                              {copiedId === f.id ? (
                                <Check className="h-3 w-3 text-emerald-500" />
                              ) : (
                                <Copy className="h-3 w-3" />
                              )}
                            </button>
                          </div>
                        </TableCell>

                        <TableCell className="font-mono text-[11px] text-muted-foreground">
                          {f.remote_host}:{f.remote_port}
                        </TableCell>

                        <TableCell>
                          {!f.enabled ? (
                            <span className="text-[11px] text-muted-foreground">已暂停</span>
                          ) : f.path_kind === 'direct' ? (
                            <Badge
                              variant="outline"
                              className="gap-1 border-emerald-500/40 bg-emerald-500/10 text-[10px] text-emerald-600 dark:text-emerald-400"
                            >
                              <Zap className="h-2.5 w-2.5" />
                              P2P 直连{f.rtt_ms != null ? ` · ${f.rtt_ms}ms` : ''}
                            </Badge>
                          ) : f.path_kind === 'relay' ? (
                            <Badge
                              variant="outline"
                              className="gap-1 border-amber-500/40 bg-amber-500/10 text-[10px] text-amber-600 dark:text-amber-400"
                            >
                              <Wifi className="h-2.5 w-2.5" />
                              Relay{f.rtt_ms != null ? ` · ${f.rtt_ms}ms` : ''}
                            </Badge>
                          ) : (
                            <Badge variant="outline" className="gap-1 text-[10px] text-muted-foreground">
                              <ShieldCheck className="h-2.5 w-2.5" />
                              待命监听
                            </Badge>
                          )}
                        </TableCell>

                        <TableCell>
                          <div className="font-mono text-[11px]">
                            <span>
                              {f.active_conns} / {f.total_conns}
                            </span>
                            <div className="text-[10px] text-muted-foreground">
                              ↑{formatBytes(f.bytes_tx)} ↓{formatBytes(f.bytes_rx)}
                            </div>
                          </div>
                        </TableCell>

                        <TableCell className="text-right">
                          <div className="flex items-center justify-end gap-1">
                            <Button
                              type="button"
                              size="sm"
                              variant="ghost"
                              disabled={isBusy}
                              title={f.enabled ? '暂停监听' : '恢复监听'}
                              className="h-7 w-7 p-0"
                              onClick={() => void handleToggle(f)}
                            >
                              {f.enabled ? (
                                <Pause className="h-3.5 w-3.5" />
                              ) : (
                                <Play className="h-3.5 w-3.5 text-emerald-500" />
                              )}
                            </Button>
                            <Button
                              type="button"
                              size="sm"
                              variant="ghost"
                              disabled={isBusy}
                              title="删除映射"
                              className="h-7 w-7 p-0 text-muted-foreground hover:text-destructive"
                              onClick={() => void handleDelete(f)}
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </Button>
                          </div>
                        </TableCell>
                      </TableRow>
                    );
                  })
                )}
              </TableBody>
            </Table>
          </div>
        </>
      )}
    </div>
  );
}
