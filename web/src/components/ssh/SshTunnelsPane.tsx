import * as React from 'react';
import { Cable, Copy, Link, Loader2, RefreshCw } from 'lucide-react';
import { formatOpsError, opsApi, type SshTunnelSummary } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Input, Label } from '../ui/input';
import { formatBytes } from './types';

export interface SshTunnelsPaneProps {
  accessKey: string;
  assetId: string;
  configLoaded: boolean;
  configured: boolean;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function SshTunnelsPane({
  accessKey,
  assetId,
  configLoaded,
  configured,
  onNotify,
}: SshTunnelsPaneProps) {
  const [tunnels, setTunnels] = React.useState<SshTunnelSummary[]>([]);
  const [tunnelsLoading, setTunnelsLoading] = React.useState(false);
  const [tunnelMode, setTunnelMode] = React.useState<'local' | 'remote' | 'socks5'>('local');
  const [tunnelLocalHost, setTunnelLocalHost] = React.useState('127.0.0.1');
  const [tunnelLocalPort, setTunnelLocalPort] = React.useState('13306');
  const [tunnelRemoteHost, setTunnelRemoteHost] = React.useState('127.0.0.1');
  const [tunnelRemotePort, setTunnelRemotePort] = React.useState('3306');
  const [tunnelBusy, setTunnelBusy] = React.useState(false);

  const loadTunnels = React.useCallback(async () => {
    setTunnelsLoading(true);
    try {
      const list = await opsApi.sshListTunnels(accessKey, assetId);
      setTunnels(list);
    } catch {
      // ignore
    } finally {
      setTunnelsLoading(false);
    }
  }, [accessKey, assetId]);

  React.useEffect(() => {
    if (configLoaded && configured) {
      void loadTunnels();
    }
  }, [configLoaded, configured, loadTunnels]);

  const handleCreateTunnel = async (opts: {
    mode: 'local' | 'remote' | 'socks5';
    localHost?: string;
    localPort: number;
    remoteHost?: string;
    remotePort?: number;
  }) => {
    setTunnelBusy(true);
    try {
      const created = await opsApi.sshCreateTunnel(accessKey, assetId, opts);
      setTunnels((prev) => [...prev, created]);
      const desc =
        created.mode === 'socks5'
          ? `SOCKS5 代理已启动：socks5h://127.0.0.1:${created.localPort}`
          : created.mode === 'remote'
            ? `远程转发 (-R) 已启动：远端 ${created.remoteHost}:${created.remotePort} → ${created.localHost}:${created.localPort}`
            : `本地转发 (-L) 已启动：127.0.0.1:${created.localPort} → ${created.remoteHost}:${created.remotePort}`;
      onNotify(desc);
    } catch (err) {
      onNotify(`启动隧道失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setTunnelBusy(false);
    }
  };

  const handleStopTunnel = async (tunnelId: string) => {
    try {
      await opsApi.sshStopTunnel(accessKey, assetId, tunnelId);
      setTunnels((prev) => prev.filter((t) => t.id !== tunnelId));
      onNotify('SSH 隧道已关闭');
    } catch (err) {
      onNotify(`关闭隧道失败: ${formatOpsError(err)}`, 'error');
    }
  };

  return (
    <div className="flex-1 overflow-y-auto p-4">
      <div className="mx-auto max-w-4xl space-y-4">
        <div>
          <h3 className="flex items-center gap-2 text-sm font-semibold">
            <Cable className="h-4 w-4 text-primary" />
            SSH 端口转发与动态代理（-L 本地转发 / -R 远程转发 / -D SOCKS5）
          </h3>
          <p className="mt-0.5 text-xs text-muted-foreground">
            一条加密 SSH 通道支持内网服务映射、反向穿透暴露本机服务，以及一键开启 SOCKS5 动态代理。
          </p>
        </div>

        <div className="space-y-3 rounded-md border bg-card p-4 text-xs">
          {/* 3-Mode Pill Switcher */}
          <div className="flex flex-wrap items-center gap-2">
            {(
              [
                { id: 'local', label: '-L 本地转发（访问远端内网）' },
                { id: 'remote', label: '-R 远程转发（暴露本机到远端）' },
                { id: 'socks5', label: '-D SOCKS5 动态代理' },
              ] as const
            ).map((m) => (
              <button
                key={m.id}
                type="button"
                onClick={() => {
                  setTunnelMode(m.id);
                  if (m.id === 'socks5') setTunnelLocalPort('10809');
                  else if (m.id === 'remote') {
                    setTunnelLocalHost('127.0.0.1');
                    setTunnelLocalPort('8080');
                    setTunnelRemoteHost('127.0.0.1');
                    setTunnelRemotePort('18080');
                  } else {
                    setTunnelLocalPort('13306');
                    setTunnelRemoteHost('127.0.0.1');
                    setTunnelRemotePort('3306');
                  }
                }}
                className={cn(
                  'rounded-full px-3 py-1 text-xs font-medium transition-all',
                  tunnelMode === m.id
                    ? 'bg-blue-500/15 text-blue-600 ring-1 ring-blue-500/45 dark:bg-blue-500/25 dark:text-blue-300'
                    : 'bg-muted/80 text-muted-foreground hover:text-foreground',
                )}
              >
                {m.label}
              </button>
            ))}
          </div>

          {tunnelMode === 'local' && (
            <div className="grid gap-3 sm:grid-cols-4">
              <div className="space-y-1">
                <Label className="text-xs">本地监听端口 (0 自动)</Label>
                <Input
                  type="number"
                  value={tunnelLocalPort}
                  onChange={(e) => setTunnelLocalPort(e.target.value)}
                  placeholder="13306"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1 sm:col-span-2">
                <Label className="text-xs">远端目标主机 (Remote Host)</Label>
                <Input
                  value={tunnelRemoteHost}
                  onChange={(e) => setTunnelRemoteHost(e.target.value)}
                  placeholder="127.0.0.1 或远端内网 IP"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">远端端口</Label>
                <Input
                  type="number"
                  value={tunnelRemotePort}
                  onChange={(e) => setTunnelRemotePort(e.target.value)}
                  placeholder="3306"
                  className="h-8 font-mono text-xs"
                />
              </div>
            </div>
          )}

          {tunnelMode === 'remote' && (
            <div className="grid gap-3 sm:grid-cols-4">
              <div className="space-y-1">
                <Label className="text-xs">远端绑定地址</Label>
                <Input
                  value={tunnelRemoteHost}
                  onChange={(e) => setTunnelRemoteHost(e.target.value)}
                  placeholder="127.0.0.1 或 0.0.0.0"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">远端监听端口</Label>
                <Input
                  type="number"
                  value={tunnelRemotePort}
                  onChange={(e) => setTunnelRemotePort(e.target.value)}
                  placeholder="18080"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">转发到本机主机</Label>
                <Input
                  value={tunnelLocalHost}
                  onChange={(e) => setTunnelLocalHost(e.target.value)}
                  placeholder="127.0.0.1"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">转发到本机端口</Label>
                <Input
                  type="number"
                  value={tunnelLocalPort}
                  onChange={(e) => setTunnelLocalPort(e.target.value)}
                  placeholder="8080"
                  className="h-8 font-mono text-xs"
                />
              </div>
            </div>
          )}

          {tunnelMode === 'socks5' && (
            <div className="grid gap-3 sm:grid-cols-3">
              <div className="space-y-1">
                <Label className="text-xs">本地 SOCKS5 监听端口 (0 自动)</Label>
                <Input
                  type="number"
                  value={tunnelLocalPort}
                  onChange={(e) => setTunnelLocalPort(e.target.value)}
                  placeholder="10809"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="flex items-end pb-1.5 text-[11px] text-muted-foreground sm:col-span-2">
                启动后在浏览器或 curl 配置{' '}
                <code className="mx-1 font-mono text-foreground">
                  socks5h://127.0.0.1:{tunnelLocalPort || '10809'}
                </code>{' '}
                即可经当前服务器出口访问目标内网（避开本机节点默认 10808 端口）。
              </div>
            </div>
          )}

          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-[11px]"
                disabled={tunnelBusy}
                onClick={() =>
                  void handleCreateTunnel({
                    mode: 'local',
                    localPort: 13306,
                    remoteHost: '127.0.0.1',
                    remotePort: 3306,
                  })
                }
              >
                -L MySQL :13306
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-[11px]"
                disabled={tunnelBusy}
                onClick={() =>
                  void handleCreateTunnel({
                    mode: 'local',
                    localPort: 16379,
                    remoteHost: '127.0.0.1',
                    remotePort: 6379,
                  })
                }
              >
                -L Redis :16379
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-[11px]"
                disabled={tunnelBusy}
                onClick={() =>
                  void handleCreateTunnel({
                    mode: 'socks5',
                    localPort: 10809,
                  })
                }
              >
                -D SOCKS5 :10809
              </Button>
            </div>
            <Button
              type="button"
              size="sm"
              className="h-7 text-xs"
              disabled={tunnelBusy}
              onClick={() =>
                void handleCreateTunnel({
                  mode: tunnelMode,
                  localHost: tunnelLocalHost,
                  localPort: Number.parseInt(tunnelLocalPort || '0', 10) || 0,
                  remoteHost: tunnelRemoteHost,
                  remotePort: Number.parseInt(tunnelRemotePort || '0', 10) || 0,
                })
              }
            >
              {tunnelBusy ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Link className="h-3.5 w-3.5" />
              )}
              启动隧道
            </Button>
          </div>
        </div>

        <div className="rounded-md border bg-card p-4 text-xs">
          <div className="mb-3 flex items-center justify-between">
            <span className="font-semibold">活跃隧道 ({tunnels.length})</span>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 text-[11px]"
              disabled={tunnelsLoading}
              onClick={() => void loadTunnels()}
            >
              <RefreshCw className={cn('h-3 w-3', tunnelsLoading && 'animate-spin')} />
              刷新
            </Button>
          </div>
          {tunnels.length === 0 ? (
            <div className="py-8 text-center text-muted-foreground">
              当前主机暂无活跃端口转发或 SOCKS5 隧道
            </div>
          ) : (
            <div className="space-y-2">
              {tunnels.map((t) => (
                <div
                  key={t.id}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-md border px-3 py-2"
                >
                  <div className="space-y-0.5 font-mono">
                    <div className="flex items-center gap-2 font-semibold">
                      <Badge variant="secondary" className="text-[10px]">
                        {t.mode === 'socks5'
                          ? '-D SOCKS5'
                          : t.mode === 'remote'
                            ? '-R 远程'
                            : '-L 本地'}
                      </Badge>
                      {t.mode === 'socks5' ? (
                        <span>socks5h://{t.localHost}:{t.localPort}</span>
                      ) : t.mode === 'remote' ? (
                        <span>
                          远端 {t.remoteHost}:{t.remotePort} → {t.localHost}:{t.localPort}
                        </span>
                      ) : (
                        <span>
                          {t.localHost}:{t.localPort} → {t.remoteHost}:{t.remotePort}
                        </span>
                      )}
                    </div>
                    <div className="text-[10.5px] text-muted-foreground">
                      活跃连接: {t.activeConnections} · 已传输: {formatBytes(t.bytesTransferred)}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    {t.mode === 'socks5' && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-[11px]"
                        onClick={() => {
                          const cmd = `curl --socks5-hostname 127.0.0.1:${t.localPort} https://ifconfig.me`;
                          void navigator.clipboard?.writeText(cmd);
                          onNotify('已复制 SOCKS5 测试命令');
                        }}
                      >
                        <Copy className="h-3 w-3" />
                        复制测试命令
                      </Button>
                    )}
                    <Button
                      type="button"
                      size="sm"
                      variant="destructive"
                      className="h-7 text-[11px]"
                      onClick={() => void handleStopTunnel(t.id)}
                    >
                      关闭隧道
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
