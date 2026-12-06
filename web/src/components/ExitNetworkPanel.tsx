import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Copy,
  Globe,
  Network,
  Plus,
  Power,
  RefreshCw,
  Router,
  Save,
  Share2,
  ShieldCheck,
  Sparkles,
  Wifi,
  WifiOff,
  X,
  Zap,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from './ui/card';
import { Label } from './ui/input';
import { LatencyChip } from './LatencyChip';
import { PlatformBadge } from './PlatformIcons';
import { cn } from '../lib/utils';

export type ExitMode = 'off' | 'proxy' | 'tun' | 'both';

export interface ActiveSubnetRoute {
  cidr: string;
  node_id: string;
  node_name: string;
  active: boolean;
  skipped_local_conflict: boolean;
}

export interface ExitNetworkConfig {
  advertise_exit: boolean;
  advertise_routes?: string[];
  accept_routes?: boolean;
  mode: ExitMode;
  exit_node_id?: string | null;
  exit_nodes: string[];
  auto_select_exit: boolean;
  bypass_lan: boolean;
  bypass_china_ips: boolean;
  exclude_routes: string[];
  exclude_apps?: string[];
}

const ANDROID_COMMON_BYPASS_APPS: { pkg: string; label: string }[] = [
  { pkg: 'com.tencent.mm', label: '微信' },
  { pkg: 'com.eg.android.AlipayGphone', label: '支付宝' },
  { pkg: 'com.sankuai.meituan', label: '美团' },
  { pkg: 'com.sankuai.meituan.takeoutnew', label: '美团外卖' },
  { pkg: 'com.taobao.taobao', label: '淘宝' },
  { pkg: 'com.jingdong.app.mall', label: '京东' },
  { pkg: 'com.autonavi.minimap', label: '高德地图' },
  { pkg: 'com.ss.android.ugc.aweme', label: '抖音' },
  { pkg: 'com.xingin.xhs', label: '小红书' },
  { pkg: 'com.xunmeng.pinduoduo', label: '拼多多' },
  { pkg: 'com.MobileTicket', label: '铁路12306' },
  { pkg: 'com.sdu.didi.psnger', label: '滴滴出行' },
];

export interface ExitNodeCandidate {
  asset_id: string;
  node_id: string;
  name: string;
  alias: string;
  platform?: string | null;
  virtual_ip?: string | null;
  online: boolean;
  advertise_exit: boolean;
  selected: boolean;
  active: boolean;
  /** Latency from this node, once a link to the exit has been measured. */
  rtt_ms?: number | null;
  path_kind?: string | null;
  latency_state?: 'ok' | 'probing' | 'denied' | 'unreachable' | null;
}

export interface ExitNetworkStatus {
  ok: boolean;
  config: ExitNetworkConfig;
  effective_exit_node_id?: string | null;
  effective_exit_node_name?: string | null;
  effective_exit_virtual_ip?: string | null;
  proxy_enabled: boolean;
  proxy_addr?: string | null;
  tun_available: boolean;
  tun_ifname?: string | null;
  tun_exit_active: boolean;
  nat_active: boolean;
  userspace_nat_active?: boolean;
  forward_policy_active: boolean;
  bypass_route_count: number;
  subnet_route_count?: number;
  physical_dev?: string | null;
  physical_gw?: string | null;
  last_error?: string | null;
  available_exit_nodes: ExitNodeCandidate[];
  active_subnet_routes?: ActiveSubnetRoute[];
  local_physical_subnets?: string[];
  subnet_routes_sync_needed?: boolean;
}

interface ExitNetworkPanelProps {
  clientIsLocal: boolean;
  localToken: string;
  active?: boolean;
  isAndroid?: boolean;
  isHarmony?: boolean;
  androidVpnActive?: boolean;
  androidTunExitNode?: string;
  androidTunError?: string;
  selfVirtualIp?: string | null;
  tunRequested?: boolean;
  tunError?: string | null;
  onToggleTun?: (enabled: boolean) => void;
  nodeBusy?: boolean;
  onStatusChanged?: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const MODE_OPTIONS: {
  id: ExitMode;
  label: string;
  sub: string;
}[] = [
  { id: 'off', label: '关闭出口', sub: '仅保留内网组网 · 不代理公网' },
  { id: 'proxy', label: '仅本地代理', sub: 'SOCKS5/HTTP 出网 · 不改系统路由' },
  { id: 'tun', label: 'TUN 透明出网', sub: '经内网 TUN 接管公网（自动分流）' },
  { id: 'both', label: '代理 + TUN 出网', sub: '本地代理与 TUN 出网同时启用' },
];

export function ExitNetworkPanel({
  clientIsLocal,
  localToken,
  active = true,
  isAndroid = false,
  isHarmony = false,
  androidVpnActive = false,
  androidTunExitNode = '',
  androidTunError = '',
  selfVirtualIp = null,
  tunRequested = false,
  tunError = null,
  onToggleTun,
  nodeBusy = false,
  onStatusChanged,
  onNotify,
}: ExitNetworkPanelProps) {
  const [status, setStatus] = useState<ExitNetworkStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  // Local draft for custom bypass rules textarea so typing doesn't jump while polling.
  const [excludeText, setExcludeText] = useState('');
  const [excludeDirty, setExcludeDirty] = useState(false);
  const [customAppPkg, setCustomAppPkg] = useState('');
  const [subnetInput, setSubnetInput] = useState('');

  const authHeaders = useMemo(
    () => ({
      Authorization: `Bearer ${localToken}`,
      'Content-Type': 'application/json',
    }),
    [localToken],
  );

  const onNotifyRef = useRef(onNotify);
  onNotifyRef.current = onNotify;
  const excludeDirtyRef = useRef(excludeDirty);
  excludeDirtyRef.current = excludeDirty;

  const fetchStatus = useCallback(
    async (silent = false) => {
      if (!clientIsLocal || !localToken) return;
      if (silent && typeof document !== 'undefined' && document.hidden) return;
      if (!silent) setLoading(true);
      try {
        const res = await fetch('/api/local/exit', {
          headers: { Authorization: `Bearer ${localToken}` },
          cache: 'no-store',
        });
        const data = (await res.json()) as ExitNetworkStatus & { error?: string };
        if (!res.ok || !data.ok) {
          if (!silent) onNotifyRef.current(data.error || '读取出口网络状态失败', 'error');
          return;
        }
        setStatus(data);
        if (!excludeDirtyRef.current) {
          setExcludeText((data.config.exclude_routes || []).join('\n'));
        }
      } catch (e) {
        if (!silent) onNotifyRef.current(`读取出口网络状态失败: ${String(e)}`, 'error');
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [clientIsLocal, localToken],
  );

  useEffect(() => {
    if (!active) return;
    void fetchStatus(false);
    const timer = window.setInterval(() => void fetchStatus(true), 4000);
    return () => window.clearInterval(timer);
  }, [fetchStatus, active]);

  const isMobileNative = isAndroid || isHarmony;

  function syncAndroidVpn(
    data: ExitNetworkStatus,
    patch?: Record<string, unknown>,
    explicitSync = false,
  ) {
    const bridge =
      typeof window !== 'undefined' ? window.MoraLinkAndroid || window.MoraLinkHarmony : undefined;
    if (!isMobileNative || !bridge) return;

    const touchedMode = Boolean(patch && 'mode' in patch);
    const touchedAcceptRoutes = Boolean(patch && 'accept_routes' in patch);
    const touchedVpnRouting = Boolean(
      patch &&
        ('mode' in patch ||
          'exit_node_id' in patch ||
          'exit_nodes' in patch ||
          'auto_select_exit' in patch ||
          'accept_routes' in patch ||
          'bypass_lan' in patch ||
          'bypass_china_ips' in patch ||
          'exclude_routes' in patch ||
          'exclude_apps' in patch),
    );
    if (!explicitSync && !touchedVpnRouting) {
      return;
    }

    const acceptRoutes = data.config.accept_routes ?? true;
    const activeSubnets = acceptRoutes
      ? (data.active_subnet_routes || [])
          .filter((r) => r.active)
          .map((r) => ({ cidr: r.cidr, node_id: r.node_id }))
      : [];
    const subnetCidrs = activeSubnets.map((r) => r.cidr);

    const wantsTunExit =
      (data.config.mode === 'tun' || data.config.mode === 'both') &&
      Boolean(data.effective_exit_node_id);

    if (wantsTunExit) {
      // Do not auto-start VPN when it is currently off unless the user explicitly switched mode
      // to `tun`/`both` or tapped the explicit sync button.
      if (!explicitSync && !androidVpnActive && !touchedMode) {
        return;
      }
      const payload = JSON.stringify({
        local_vip: selfVirtualIp || '',
        exit_node: data.effective_exit_node_id || '',
        exit_name: data.effective_exit_node_name || '',
        bypass_lan: data.config.bypass_lan,
        bypass_china_ips: data.config.bypass_china_ips,
        exclude_routes: data.config.exclude_routes || [],
        exclude_apps: isHarmony ? [] : data.config.exclude_apps || [],
        accept_routes: acceptRoutes,
        subnet_routes: activeSubnets,
        subnet_cidrs: subnetCidrs,
      });
      if (bridge.startTunWithConfig) {
        bridge.startTunWithConfig(payload);
      } else {
        bridge.startTun?.(selfVirtualIp || '', data.effective_exit_node_id || '');
      }
      window.setTimeout(() => void fetchStatus(true), 1100);
      window.setTimeout(() => onStatusChanged?.(), 1300);
    } else {
      // Re-sync pure-mesh VPN (with accepted subnet routes) when downgrading from exit mode,
      // toggling `accept_routes`, or tapping the explicit sync button while VPN is active.
      const vpnWasInExitMode =
        Boolean(androidTunExitNode && androidTunExitNode.trim()) ||
        Boolean(status?.tun_exit_active);
      if (androidVpnActive && (vpnWasInExitMode || touchedAcceptRoutes || explicitSync)) {
        if (bridge.startTunWithConfig) {
          bridge.startTunWithConfig(
            JSON.stringify({
              local_vip: selfVirtualIp || '',
              exit_node: '',
              exit_name: '',
              bypass_lan: true,
              bypass_china_ips: true,
              exclude_routes: [],
              exclude_apps: isHarmony ? [] : data.config.exclude_apps || [],
              accept_routes: acceptRoutes,
              subnet_routes: activeSubnets,
              subnet_cidrs: subnetCidrs,
            }),
          );
        } else {
          bridge.startTun?.(selfVirtualIp || '', '');
        }
        window.setTimeout(() => void fetchStatus(true), 1100);
        window.setTimeout(() => onStatusChanged?.(), 1300);
      }
    }
  }

  async function applyPatch(
    patch: Record<string, unknown>,
    successMsg: string,
    clearDirty = false,
  ) {
    if (!clientIsLocal || !localToken) return;
    setSaving(true);
    try {
      const res = await fetch('/api/local/exit', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify(patch),
      });
      const data = (await res.json()) as ExitNetworkStatus & { error?: string };
      if (!res.ok || !data.ok) {
        onNotify(data.error || '更新出口配置失败', 'error');
        return;
      }
      setStatus(data);
      if (clearDirty) {
        setExcludeDirty(false);
        setExcludeText((data.config.exclude_routes || []).join('\n'));
      }
      syncAndroidVpn(data, patch, false);
      onNotify(successMsg);
      onStatusChanged?.();
    } catch (e) {
      onNotify(`更新出口配置失败: ${String(e)}`, 'error');
    } finally {
      setSaving(false);
    }
  }

  async function copyValue(id: string, value: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedId(id);
      onNotify('已复制到剪贴板');
      window.setTimeout(() => setCopiedId(null), 1500);
    } catch {
      onNotify('请手动选中复制', 'error');
    }
  }

  if (!clientIsLocal) {
    return (
      <div className="max-w-3xl px-5 py-6">
        <Card>
          <CardHeader>
            <CardTitle className="flex items-center gap-2 text-base">
              <Globe className="h-4 w-4 text-primary" />
              出口网络（Exit Node）
            </CardTitle>
            <CardDescription>
              出口网络路由与本机 SOCKS5 / TUN 出口需要由本机 MoraLink 客户端（
              <code className="font-mono text-xs">http://127.0.0.1:16889</code>）管理。
            </CardDescription>
          </CardHeader>
          <CardContent className="text-xs text-muted-foreground">
            请在本机打开桌面端 MoraLink 控制台，或访问本机节点控制台地址进行配置。
          </CardContent>
        </Card>
      </div>
    );
  }

  const cfg = status?.config;
  const proxyAddr = status?.proxy_addr || '127.0.0.1:10808';
  const socksUrl = `socks5h://${proxyAddr}`;
  const httpUrl = `http://${proxyAddr}`;
  const onlineExits = (status?.available_exit_nodes || []).filter(
    (n) => n.online && n.advertise_exit,
  );
  const acceptRoutes = cfg?.accept_routes ?? true;
  const advertisedRoutes = cfg?.advertise_routes || [];
  const discoveredSubnets = status?.active_subnet_routes || [];
  const activeRemoteSubnets = discoveredSubnets.filter((r) => r.active);
  const detectedLocalSubnets = status?.local_physical_subnets || [];
  const showProxyUrls = Boolean(
    status?.proxy_addr && (status.proxy_enabled || activeRemoteSubnets.length > 0),
  );

  function handleAddAdvertiseSubnet(raw: string) {
    const trimmed = raw.trim();
    if (!trimmed) return;
    if (!/^\d{1,3}(\.\d{1,3}){3}\/\d{1,2}$/.test(trimmed)) {
      onNotify('请输入标准 IPv4 CIDR 格式，例如 192.168.31.0/24', 'error');
      return;
    }
    if (advertisedRoutes.includes(trimmed)) {
      onNotify(`子网 ${trimmed} 已在宣告列表中`);
      setSubnetInput('');
      return;
    }
    const next = [...advertisedRoutes, trimmed];
    setSubnetInput('');
    void applyPatch(
      { advertise_routes: next },
      `已宣告本地子网 ${trimmed} 并通告全网`,
    );
  }

  function handleRemoveAdvertiseSubnet(cidr: string) {
    const next = advertisedRoutes.filter((r) => r !== cidr);
    void applyPatch({ advertise_routes: next }, `已停止宣告子网 ${cidr}`);
  }

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-4">
        <div>
          <h1 className="flex items-center gap-2 text-base font-semibold tracking-tight">
            <Globe className="h-4 w-4 text-primary" />
            出口网络与子网代理（Exit &amp; Subnet Router）
          </h1>
          <p className="mt-0.5 text-xs text-muted-foreground">
            支持 SD-WAN 局域网子网路由/代理（与公网出口解耦）、免管理员 SOCKS5 / HTTP 代理与系统级 L3 TUN 全局出网及大陆分流。
          </p>
        </div>
        <Button
          size="sm"
          variant="outline"
          disabled={loading || saving}
          onClick={() => void fetchStatus(false)}
        >
          <RefreshCw className={cn('mr-1.5 h-3.5 w-3.5', loading && 'animate-spin')} />
          刷新状态
        </Button>
      </div>

      {/* Live Status Summary Banner */}
      <Card
        className={cn(
          'border',
          status?.proxy_enabled || status?.tun_exit_active
            ? 'border-emerald-500/40 bg-emerald-500/5'
            : 'border-border/70',
        )}
      >
        <CardContent className="flex flex-wrap items-center justify-between gap-4 p-4">
          <div className="flex flex-wrap items-center gap-3">
            <div
              className={cn(
                'flex h-10 w-10 items-center justify-center rounded-lg border',
                status?.proxy_enabled || status?.tun_exit_active
                  ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-500'
                  : 'border-border bg-muted/50 text-muted-foreground',
              )}
            >
              <Router className="h-5 w-5" />
            </div>
            <div>
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm font-semibold">
                  {status?.effective_exit_node_name
                    ? status.proxy_enabled || status.tun_exit_active
                      ? `当前公网出口：${status.effective_exit_node_name}`
                      : `已选择出口：${status.effective_exit_node_name}（未生效）`
                    : cfg?.mode && cfg.mode !== 'off'
                      ? '公网出口已开启（等待可用出口节点）'
                      : '公网出口未启用（纯内网组网）'}
                </span>
                {status?.tun_available && !status?.tun_exit_active && (
                  <Badge variant="success" className="text-[11px]">
                    内网 TUN 组网正常
                  </Badge>
                )}
                {status?.effective_exit_virtual_ip && (
                  <Badge variant="outline" className="font-mono text-[11px]">
                    {status.effective_exit_virtual_ip}
                  </Badge>
                )}
                {status?.proxy_enabled && (
                  <Badge className="bg-emerald-600/90 text-[11px] text-white">
                    代理出口在线
                  </Badge>
                )}
                {status?.tun_exit_active && (
                  <Badge className="bg-sky-600/90 text-[11px] text-white">
                    TUN 全局生效 · {status.bypass_route_count} 条旁路
                  </Badge>
                )}
                {cfg?.advertise_exit && (
                  <Badge variant="secondary" className="text-[11px]">
                    本机正在提供出口
                  </Badge>
                )}
                {activeRemoteSubnets.length > 0 && (
                  <Badge
                    variant="outline"
                    className="border-emerald-500/40 bg-emerald-500/10 text-[11px] text-emerald-700 dark:text-emerald-300"
                  >
                    已接入 {activeRemoteSubnets.length} 条远端子网
                  </Badge>
                )}
                {advertisedRoutes.length > 0 && (
                  <Badge variant="secondary" className="text-[11px]">
                    本机宣告 {advertisedRoutes.length} 条子网
                  </Badge>
                )}
              </div>
              <div className="mt-1 flex flex-wrap items-center gap-3 text-[11px] text-muted-foreground">
                <span className="inline-flex flex-wrap items-center gap-1.5">
                  <span>
                    内网组网 TUN 网卡：
                    {status?.tun_available ? (
                      <span className="font-mono text-foreground">
                        {status.tun_ifname || 'moralink0'}（已挂载 · 与公网出口独立）
                      </span>
                    ) : tunRequested ? (
                      '正在挂载 TUN / 需管理员权限'
                    ) : (
                      '未挂载（仅影响内网 L3 组网与 TUN 透明出网）'
                    )}
                  </span>
                  {onToggleTun && !isMobileNative && (
                    <Button
                      type="button"
                      size="sm"
                      variant={tunRequested || status?.tun_available ? 'secondary' : 'outline'}
                      className="h-5 px-2 text-[10.5px]"
                      disabled={saving || nodeBusy}
                      onClick={() => onToggleTun(!(tunRequested || status?.tun_available))}
                    >
                      {tunRequested || status?.tun_available ? '关闭 TUN 网卡' : '启用 TUN 网卡'}
                    </Button>
                  )}
                </span>
                {status?.physical_dev && (
                  <span>
                    物理出口：
                    <span className="font-mono text-foreground">
                      {status.physical_dev}
                      {status.physical_gw ? ` via ${status.physical_gw}` : ''}
                    </span>
                  </span>
                )}
                {status?.nat_active ? (
                  <span className="text-emerald-600 dark:text-emerald-400">
                    Linux 内核 NAT/MASQUERADE + 防环路策略已激活
                  </span>
                ) : status?.userspace_nat_active ? (
                  <span className="text-emerald-600 dark:text-emerald-400">
                    用户态 L3 TUN 出口 NAT 已激活（TCP/UDP）
                  </span>
                ) : null}
              </div>
            </div>
          </div>

          {/* Quick copy proxy URLs (shown for exit proxy OR TUN-less subnet proxy access) */}
          {showProxyUrls && (
            <div className="flex flex-wrap items-center gap-2">
              {!status?.proxy_enabled && activeRemoteSubnets.length > 0 && (
                <span className="text-[10.5px] text-muted-foreground">免 TUN 子网代理：</span>
              )}
              <Button
                size="sm"
                variant="outline"
                className="h-7 gap-1.5 font-mono text-[11px]"
                onClick={() => void copyValue('socks', socksUrl)}
              >
                {copiedId === 'socks' ? (
                  <Check className="h-3 w-3 text-emerald-500" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                {socksUrl}
              </Button>
              <Button
                size="sm"
                variant="outline"
                className="h-7 gap-1.5 font-mono text-[11px]"
                onClick={() => void copyValue('http', httpUrl)}
              >
                {copiedId === 'http' ? (
                  <Check className="h-3 w-3 text-emerald-500" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                {httpUrl}
              </Button>
            </div>
          )}
        </CardContent>
      </Card>

      {(status?.last_error || tunError || (isAndroid && androidTunError)) && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-700 dark:text-amber-300">
          <div className="flex items-start gap-2">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
            <span>
              {isAndroid && androidTunError
                ? `系统 VPN 启动提示：${androidTunError}${status?.last_error ? `（${status.last_error}）` : ''}`
                : [tunError, status?.last_error].filter(Boolean).join(' · ')}
            </span>
          </div>
          {isMobileNative &&
            (cfg?.mode === 'tun' || cfg?.mode === 'both') &&
            status?.effective_exit_node_id && (
              <Button
                size="sm"
                variant="default"
                className="h-7 text-xs"
                onClick={() => syncAndroidVpn(status, undefined, true)}
              >
                同步并开启系统 VPN
              </Button>
            )}
        </div>
      )}

      {/* Card 0: SD-WAN Subnet Routing & Subnet Proxy (Independent from Public Exit) */}
      <Card>
        <CardHeader className="pb-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <CardTitle className="flex items-center gap-2 text-sm">
                <Share2 className="h-4 w-4 text-primary" />
                子网代理与内网路由（SD-WAN Subnet Router）
                {activeRemoteSubnets.length > 0 && (
                  <Badge variant="success" className="text-[10px]">
                    {activeRemoteSubnets.length} 条已生效
                  </Badge>
                )}
              </CardTitle>
              <CardDescription className="mt-1 text-xs">
                无需在路由器、NAS、打印机等设备上安装客户端：由局域网内一台节点宣告网段，其余设备通过 L3 TUN 直连或本地 SOCKS5/HTTP 代理即可安全访问（与公网出口完全解耦）。
              </CardDescription>
            </div>
            <Button
              size="sm"
              variant={acceptRoutes ? 'default' : 'outline'}
              disabled={saving || !cfg}
              onClick={() =>
                void applyPatch(
                  { accept_routes: !acceptRoutes },
                  !acceptRoutes
                    ? '已开启接受远端子网路由（自动防同网段冲突）'
                    : '已关闭接受远端子网路由',
                )
              }
            >
              {acceptRoutes ? '接受远端子网：已开启' : '接受远端子网：已关闭'}
            </Button>
          </div>
        </CardHeader>
        <CardContent className="space-y-4">
          {isMobileNative && status?.subnet_routes_sync_needed && (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-sky-500/40 bg-sky-500/10 px-3.5 py-2.5 text-xs text-sky-700 dark:text-sky-300">
              <div className="flex items-center gap-2">
                <Network className="h-4 w-4 shrink-0" />
                <span>
                  检测到远端子网列表已更新，点击同步将最新子网路由写入系统 VPN 虚拟网卡。
                </span>
              </div>
              <Button
                size="sm"
                className="h-7 text-xs"
                disabled={saving}
                onClick={() => syncAndroidVpn(status, undefined, true)}
              >
                同步子网路由到 VPN
              </Button>
            </div>
          )}

          {/* Discovered remote subnet routes */}
          <div className="space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <Label className="text-xs font-medium">
                已发现的远端子网路由（{discoveredSubnets.length}）
              </Label>
              <span className="text-[11px] text-muted-foreground">
                {status?.tun_available
                  ? 'L3 TUN 透明直连与本地代理双通道就绪'
                  : status?.proxy_addr
                    ? `未挂载 TUN 时，可通过本地代理 ${status.proxy_addr} 访问远端子网`
                    : isMobileNative
                      ? '开启系统 VPN 虚拟网卡后可直接访问以下远端内网网段'
                      : '开启内网 TUN 网卡或本地代理后即可访问'}
              </span>
            </div>

            {discoveredSubnets.length === 0 ? (
              <div className="rounded-lg border border-dashed border-border/80 px-4 py-4 text-center text-xs text-muted-foreground">
                暂无其他在线节点宣告局域网子网。在目标局域网主机（如家用 Linux / 软路由 / 办公电脑）下方添加宣告网段后，几秒内会自动出现在这里。
              </div>
            ) : (
              <div className="grid gap-2 sm:grid-cols-2">
                {discoveredSubnets.map((route) => (
                  <div
                    key={`${route.cidr}-${route.node_id}`}
                    className={cn(
                      'flex items-center justify-between gap-2 rounded-lg border px-3 py-2 text-xs',
                      route.active
                        ? 'border-emerald-500/40 bg-emerald-500/[0.06]'
                        : route.skipped_local_conflict
                          ? 'border-amber-500/40 bg-amber-500/[0.06]'
                          : 'border-border/70 bg-muted/25',
                    )}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="font-mono font-semibold text-foreground">
                          {route.cidr}
                        </span>
                        <button
                          type="button"
                          onClick={() => void copyValue(`subnet-${route.cidr}`, route.cidr)}
                          className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                          title="复制子网 CIDR"
                        >
                          {copiedId === `subnet-${route.cidr}` ? (
                            <Check className="h-3 w-3 text-emerald-500" />
                          ) : (
                            <Copy className="h-3 w-3" />
                          )}
                        </button>
                      </div>
                      <div className="mt-0.5 truncate text-[11px] text-muted-foreground">
                        网关节点：<span className="text-foreground/90">{route.node_name}</span>
                      </div>
                    </div>
                    <div className="shrink-0">
                      {route.active ? (
                        <Badge className="bg-emerald-600/90 text-[10px] text-white">
                          {status?.tun_available ? '已生效' : '代理生效'}
                        </Badge>
                      ) : route.skipped_local_conflict ? (
                        <Badge
                          variant="outline"
                          className="border-amber-500/50 text-[10px] text-amber-700 dark:text-amber-300"
                          title="该网段与本机物理局域网重叠，已自动跳过以防劫持本地局域网"
                        >
                          同网段已跳过
                        </Badge>
                      ) : (
                        <Badge variant="secondary" className="text-[10px]">
                          未接受
                        </Badge>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* Advertise local LAN subnets (Desktop / Server Linux / Windows / macOS) */}
          {!isMobileNative && (
            <div className="space-y-2.5 border-t border-border/60 pt-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <div className="text-xs font-medium">
                    本机宣告局域网子网（Subnet Router · 最多 16 条）
                  </div>
                  <div className="text-[11px] text-muted-foreground">
                    将本机所在物理局域网网段共享给同账号其他设备。Linux 支持完整 L3 TUN NAT + 代理转发；Windows 自动支持免管理员代理转发。
                  </div>
                </div>
                {advertisedRoutes.length > 0 && (
                  <Button
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px] text-muted-foreground hover:text-destructive"
                    disabled={saving}
                    onClick={() =>
                      void applyPatch({ advertise_routes: [] }, '已清空本机宣告的所有子网路由')
                    }
                  >
                    清空宣告
                  </Button>
                )}
              </div>

              {/* One-click detected local physical LAN subnets */}
              {detectedLocalSubnets.length > 0 && (
                <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                  <span className="text-muted-foreground">检测到本机物理网段：</span>
                  {detectedLocalSubnets.map((cidr) => {
                    const already = advertisedRoutes.includes(cidr);
                    return (
                      <button
                        key={cidr}
                        type="button"
                        disabled={saving || !cfg}
                        onClick={() =>
                          already
                            ? handleRemoveAdvertiseSubnet(cidr)
                            : handleAddAdvertiseSubnet(cidr)
                        }
                        className={cn(
                          'inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 font-mono text-[11px] transition-colors',
                          already
                            ? 'border-emerald-500/60 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                            : 'border-dashed border-primary/50 bg-primary/5 text-primary hover:bg-primary/15',
                        )}
                        title={already ? '点击取消宣告该网段' : '一键宣告该局域网网段'}
                      >
                        {already ? (
                          <Check className="h-3 w-3" />
                        ) : (
                          <Plus className="h-3 w-3" />
                        )}
                        <span>{cidr}</span>
                      </button>
                    );
                  })}
                </div>
              )}

              {/* Currently advertised CIDRs chips */}
              {advertisedRoutes.length > 0 && (
                <div className="flex flex-wrap gap-1.5">
                  {advertisedRoutes.map((cidr) => (
                    <span
                      key={cidr}
                      className="inline-flex items-center gap-1.5 rounded-md border border-primary/40 bg-primary/10 px-2.5 py-1 font-mono text-[11px] font-medium text-foreground"
                    >
                      <span>{cidr}</span>
                      <button
                        type="button"
                        disabled={saving}
                        onClick={() => handleRemoveAdvertiseSubnet(cidr)}
                        className="rounded text-muted-foreground hover:text-destructive"
                        aria-label={`停止宣告 ${cidr}`}
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </span>
                  ))}
                </div>
              )}

              {/* Manual CIDR input */}
              <div className="flex gap-2">
                <input
                  type="text"
                  value={subnetInput}
                  onChange={(e) => setSubnetInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      handleAddAdvertiseSubnet(subnetInput);
                    }
                  }}
                  placeholder="手动输入 IPv4 网段，例如 192.168.31.0/24 或 10.20.0.0/16"
                  className="h-8 flex-1 rounded-md border border-input bg-background px-2.5 font-mono text-xs placeholder:text-muted-foreground/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                />
                <Button
                  size="sm"
                  variant="outline"
                  className="h-8 text-xs"
                  disabled={saving || !cfg || !subnetInput.trim()}
                  onClick={() => handleAddAdvertiseSubnet(subnetInput)}
                >
                  <Plus className="mr-1 h-3.5 w-3.5" />
                  宣告网段
                </Button>
              </div>

              {advertisedRoutes.length > 0 && (
                <div className="flex flex-wrap gap-2 pt-0.5 text-[11px] text-muted-foreground">
                  <Badge variant="outline" className="gap-1">
                    <CheckCircle2 className="h-3 w-3 text-emerald-500" />
                    子网代理转发已就绪（TCP / UDP）
                  </Badge>
                  <Badge variant="outline" className="gap-1">
                    <CheckCircle2
                      className={cn(
                        'h-3 w-3',
                        status?.nat_active || status?.userspace_nat_active
                          ? 'text-emerald-500'
                          : 'text-amber-500',
                      )}
                    />
                    {status?.nat_active
                      ? 'Linux L3 内核 NAT/MASQUERADE 已激活（全协议直连）'
                      : 'L3 TUN 用户态子网 NAT 已就绪（TCP / UDP 免管理员透明直连）'}
                  </Badge>
                </div>
              )}
            </div>
          )}
        </CardContent>
      </Card>

      {/* Card 1: Advertise THIS node as an exit node */}
      <Card>
        <CardHeader className="pb-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <CardTitle className="flex items-center gap-2 text-sm">
                <ShieldCheck className="h-4 w-4 text-primary" />
                本机作为出口节点（Exit Server）
              </CardTitle>
              <CardDescription className="mt-1 text-xs">
                开启后，同一账号且同属互联分组的其他设备可以通过本机加密隧道访问公网（支持代理转发、Linux 内核 NAT 以及 Windows/macOS 用户态 L3 TUN 透明出口）。
              </CardDescription>
            </div>
            <Button
              size="sm"
              disabled={saving || !cfg}
              variant={cfg?.advertise_exit ? 'default' : 'outline'}
              onClick={() =>
                void applyPatch(
                  { advertise_exit: !cfg?.advertise_exit },
                  !cfg?.advertise_exit ? '已开启本机出口服务并向全网通告' : '已关闭本机出口服务',
                )
              }
            >
              <Power className="mr-1.5 h-3.5 w-3.5" />
              {cfg?.advertise_exit ? '已开启（点击关闭）' : '开启本机作为出口'}
            </Button>
          </div>
        </CardHeader>
        {cfg?.advertise_exit && (
          <CardContent className="pt-0">
            <div className="flex flex-wrap gap-2 text-[11px] text-muted-foreground">
              <Badge variant="outline" className="gap-1">
                <CheckCircle2 className="h-3 w-3 text-emerald-500" />
                Ch2 代理出口转发已就绪（自动防护 SSRF 内网探测）
              </Badge>
              <Badge variant="outline" className="gap-1">
                <CheckCircle2
                  className={cn(
                    'h-3 w-3',
                    status?.nat_active || status?.userspace_nat_active
                      ? 'text-emerald-500'
                      : 'text-amber-500',
                  )}
                />
                {status?.nat_active
                  ? 'L3 TUN 内核 NAT (MASQUERADE) 已生效'
                  : 'L3 TUN 用户态 NAT 已就绪（TCP / UDP 免管理员透明出网）'}
              </Badge>
              {status?.forward_policy_active && (
                <Badge variant="outline" className="gap-1">
                  <Sparkles className="h-3 w-3 text-sky-500" />
                  防环路策略表 #23191 已启用（可同时作为出口客户端）
                </Badge>
              )}
            </div>
          </CardContent>
        )}
      </Card>

      {/* Card 2: Client Exit Mode & Exit Node Selection */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="flex items-center gap-2 text-sm">
            <Zap className="h-4 w-4 text-primary" />
            出口模式与目标节点
          </CardTitle>
          <CardDescription className="text-xs">
            选择本机如何通过远端出口节点访问公网，并指定首选出口节点（支持自动故障切换）。
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {/* Mode selector */}
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
            {MODE_OPTIONS.map((opt) => {
              const selected = cfg?.mode === opt.id;
              const disabled =
                saving ||
                !cfg ||
                (!isMobileNative && opt.id === 'tun' && !status?.tun_available && !selected);
              return (
                <button
                  key={opt.id}
                  type="button"
                  disabled={disabled}
                  onClick={() =>
                    void applyPatch({ mode: opt.id }, `出口模式已切换为「${opt.label}」`)
                  }
                  className={cn(
                    'flex flex-col items-start rounded-lg border px-3 py-2.5 text-left transition-all',
                    selected
                      ? 'border-primary bg-primary/10 text-foreground ring-1 ring-primary/40'
                      : 'border-border/70 bg-card hover:border-primary/40 hover:bg-accent/40',
                    disabled && 'cursor-not-allowed opacity-50',
                  )}
                >
                  <span className="text-xs font-semibold">{opt.label}</span>
                  <span className="mt-0.5 text-[11px] text-muted-foreground">{opt.sub}</span>
                </button>
              );
            })}
          </div>

          {/* Auto failover switch */}
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/70 bg-muted/30 px-3.5 py-2.5">
            <div>
              <div className="text-xs font-medium">自动选择与故障切换（Auto Failover）</div>
              <div className="text-[11px] text-muted-foreground">
                当前首选出口节点离线或关闭出口时，自动无缝切换至其他在线出口节点。
              </div>
            </div>
            <Button
              size="sm"
              variant={cfg?.auto_select_exit ? 'default' : 'outline'}
              disabled={saving || !cfg}
              onClick={() =>
                void applyPatch(
                  { auto_select_exit: !cfg?.auto_select_exit },
                  !cfg?.auto_select_exit ? '已开启自动故障切换' : '已关闭自动故障切换（严格固定所选节点）',
                )
              }
            >
              {cfg?.auto_select_exit ? '已开启' : '已关闭'}
            </Button>
          </div>

          {/* Candidate exit nodes list */}
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <Label className="text-xs font-medium">
                可用出口节点（在线 {onlineExits.length} / 总计 {status?.available_exit_nodes.length || 0}）
              </Label>
              {cfg?.exit_node_id && (
                <Button
                  size="sm"
                  variant="ghost"
                  className="h-6 px-2 text-[11px]"
                  disabled={saving}
                  onClick={() =>
                    void applyPatch({ exit_node_id: null }, '已清除固定首选出口，改为自动选择')
                  }
                >
                  清除固定节点
                </Button>
              )}
            </div>

            {!status || status.available_exit_nodes.length === 0 ? (
              <div className="rounded-lg border border-dashed border-border/80 px-4 py-6 text-center text-xs text-muted-foreground">
                暂无其他设备开启「本机作为出口节点」。请在你的海外/家用主机上打开本页并启用上方「开启本机作为出口」，几秒内会自动出现在这里。
              </div>
            ) : (
              <div className="grid gap-2 sm:grid-cols-2">
                {status.available_exit_nodes.map((node) => {
                  const isPrimarySelected = cfg?.exit_node_id === node.node_id;
                  return (
                    <button
                      key={node.node_id}
                      type="button"
                      disabled={saving}
                      onClick={() =>
                        void applyPatch(
                          {
                            exit_node_id: node.node_id,
                          },
                          cfg?.mode === 'off'
                            ? `已设为首选出口：${node.alias || node.name}（公网出口当前未启用）`
                            : `已切换公网出口：${node.alias || node.name}`,
                        )
                      }
                      className={cn(
                        'flex items-center justify-between gap-3 rounded-lg border px-3.5 py-2.5 text-left transition-all',
                        node.active
                          ? 'border-emerald-500/60 bg-emerald-500/10 ring-1 ring-emerald-500/30'
                          : isPrimarySelected
                            ? 'border-primary/60 bg-primary/5'
                            : 'border-border/70 bg-card hover:border-primary/40 hover:bg-accent/40',
                      )}
                    >
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5">
                          {node.online ? (
                            <Wifi className="h-3.5 w-3.5 shrink-0 text-emerald-500" />
                          ) : (
                            <WifiOff className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                          )}
                          <span className="truncate text-xs font-semibold">
                            {node.alias || node.name}
                          </span>
                          {node.platform && (
                            <PlatformBadge platform={node.platform} isPrimaryNode compact />
                          )}
                        </div>
                        <div className="mt-1 flex items-center gap-2 font-mono text-[11px] text-muted-foreground">
                          <span>{node.virtual_ip || '无 VIP'}</span>
                          <span>·</span>
                          <span>{node.advertise_exit ? '出口就绪' : '未开启出口'}</span>
                          {node.online && node.latency_state && (
                            <>
                              <span>·</span>
                              <LatencyChip
                                reading={{
                                  state: node.latency_state,
                                  rtt_ms: node.rtt_ms,
                                  path_kind: node.path_kind,
                                }}
                              />
                            </>
                          )}
                        </div>
                      </div>
                      <div className="flex shrink-0 flex-col items-end gap-1">
                        {node.active && (
                          <Badge className="bg-emerald-600 text-[10px] text-white">使用中</Badge>
                        )}
                        {!node.active && isPrimarySelected && (
                          <Badge variant="secondary" className="text-[10px]">
                            首选
                          </Badge>
                        )}
                      </div>
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        </CardContent>
      </Card>

      {/* Card 3: Split Routing & Bypass Rules */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="flex items-center gap-2 text-sm">
            <Network className="h-4 w-4 text-primary" />
            分流与直连绕行策略（Bypass Policy）
          </CardTitle>
          <CardDescription className="text-xs">
            与原版 link 一致的分流规则：局域网、中国大陆 IP 及自定义排除规则自动直连，海外流量走出口节点。
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="flex items-center justify-between gap-3 rounded-lg border border-border/70 px-3.5 py-2.5">
              <div>
                <div className="text-xs font-medium">绕行局域网与私网地址</div>
                <div className="text-[11px] text-muted-foreground">
                  192.168.0.0/16、10.0.0.0/8、172.16.0.0/12 等始终本地直连
                </div>
              </div>
              <Button
                size="sm"
                variant={cfg?.bypass_lan ? 'default' : 'outline'}
                disabled={saving || !cfg}
                onClick={() =>
                  void applyPatch(
                    { bypass_lan: !cfg?.bypass_lan },
                    !cfg?.bypass_lan ? '已开启局域网直连绕行' : '已关闭局域网绕行',
                  )
                }
              >
                {cfg?.bypass_lan ? '已开启' : '已关闭'}
              </Button>
            </div>

            <div className="flex items-center justify-between gap-3 rounded-lg border border-border/70 px-3.5 py-2.5">
              <div>
                <div className="text-xs font-medium">绕行中国大陆 IP（geoip:cn）</div>
                <div className="text-[11px] text-muted-foreground">
                  国内网站与 IP 本地直连，海外域名自动交由出口节点远端解析防污染
                </div>
              </div>
              <Button
                size="sm"
                variant={cfg?.bypass_china_ips ? 'default' : 'outline'}
                disabled={saving || !cfg}
                onClick={() =>
                  void applyPatch(
                    { bypass_china_ips: !cfg?.bypass_china_ips },
                    !cfg?.bypass_china_ips ? '已开启中国大陆 IP 直连分流' : '已关闭中国大陆 IP 分流（全部流量走出口）',
                  )
                }
              >
                {cfg?.bypass_china_ips ? '已开启' : '已关闭'}
              </Button>
            </div>
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <Label htmlFor="exit-exclude-routes" className="text-xs font-medium">
                自定义直连排除规则（每行一条）
              </Label>
              <span className="text-[11px] text-muted-foreground">
                支持 CIDR、Clash <code className="font-mono">IP-CIDR,x,DIRECT</code>、V2Ray{' '}
                <code className="font-mono">ip:x</code> 及代理模式域名后缀
              </span>
            </div>
            <textarea
              id="exit-exclude-routes"
              rows={5}
              value={excludeText}
              onChange={(e) => {
                setExcludeText(e.target.value);
                setExcludeDirty(true);
              }}
              placeholder={
                '# 示例（# 开头为注释）：\n203.0.114.0/24\nIP-CIDR,198.51.101.0/24,DIRECT\nip:198.51.102.5\nDOMAIN-SUFFIX,corp.example.com,DIRECT'
              }
              className="w-full rounded-md border border-input bg-background px-3 py-2 font-mono text-xs ring-offset-background placeholder:text-muted-foreground/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-[11px] text-muted-foreground">
                {excludeDirty ? '有未保存的排除规则修改' : '当前排除规则已与本机实时同步'}
              </span>
              <Button
                size="sm"
                disabled={saving || !excludeDirty}
                onClick={() => {
                  const lines = excludeText
                    .split(/\r?\n/)
                    .map((s) => s.trim())
                    .filter((s) => s.length > 0);
                  void applyPatch({ exclude_routes: lines }, '自定义排除规则已保存并实时生效', true);
                }}
              >
                <Save className="mr-1.5 h-3.5 w-3.5" />
                保存并应用规则
              </Button>
            </div>
          </div>

          {isAndroid && !isHarmony && (
            <div className="space-y-2.5 border-t border-border/60 pt-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <div className="text-xs font-medium">应用分流（绕行系统 VPN）</div>
                  <div className="text-[11px] text-muted-foreground">
                    选中的国内 App（含微信小程序、银行/支付类）将完全不经 VPN 虚拟网卡，始终直连物理 Wi-Fi / 5G，彻底免疫 VPN 检测与风控。
                  </div>
                </div>
                {(cfg?.exclude_apps?.length || 0) > 0 && (
                  <Button
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    disabled={saving}
                    onClick={() =>
                      void applyPatch({ exclude_apps: [] }, '已清空绕行应用列表并同步 VPN')
                    }
                  >
                    全部恢复走分流
                  </Button>
                )}
              </div>

              <div className="flex flex-wrap gap-1.5">
                {ANDROID_COMMON_BYPASS_APPS.map((app) => {
                  const active = (cfg?.exclude_apps || []).includes(app.pkg);
                  return (
                    <button
                      key={app.pkg}
                      type="button"
                      disabled={saving || !cfg}
                      onClick={() => {
                        const prev = cfg?.exclude_apps || [];
                        const next = active
                          ? prev.filter((p) => p !== app.pkg)
                          : [...prev, app.pkg];
                        void applyPatch(
                          { exclude_apps: next },
                          active
                            ? `已取消「${app.label}」绕行并同步 VPN`
                            : `已将「${app.label}」设为完全直连（绕行 VPN）`,
                        );
                      }}
                      className={cn(
                        'inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-[11px] font-medium transition-colors',
                        active
                          ? 'border-emerald-500/60 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                          : 'border-border/70 bg-card text-muted-foreground hover:border-primary/40 hover:text-foreground',
                      )}
                    >
                      {active && <Check className="h-3 w-3" />}
                      {app.label}
                    </button>
                  );
                })}
                {(cfg?.exclude_apps || [])
                  .filter((pkg) => !ANDROID_COMMON_BYPASS_APPS.some((a) => a.pkg === pkg))
                  .map((pkg) => (
                    <button
                      key={pkg}
                      type="button"
                      disabled={saving}
                      onClick={() => {
                        const next = (cfg?.exclude_apps || []).filter((p) => p !== pkg);
                        void applyPatch({ exclude_apps: next }, `已移除自定义绕行包名 ${pkg}`);
                      }}
                      className="inline-flex items-center gap-1 rounded-full border border-emerald-500/60 bg-emerald-500/15 px-2.5 py-1 font-mono text-[11px] text-emerald-700 dark:text-emerald-300"
                    >
                      <Check className="h-3 w-3" />
                      {pkg} ×
                    </button>
                  ))}
              </div>

              <div className="flex gap-2">
                <input
                  type="text"
                  value={customAppPkg}
                  onChange={(e) => setCustomAppPkg(e.target.value)}
                  placeholder="自定义包名，例如 com.icbc / cn.gov.tax.its"
                  className="h-8 flex-1 rounded-md border border-input bg-background px-2.5 font-mono text-xs placeholder:text-muted-foreground/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                />
                <Button
                  size="sm"
                  variant="outline"
                  className="h-8 text-xs"
                  disabled={saving || !customAppPkg.trim()}
                  onClick={() => {
                    const pkg = customAppPkg.trim();
                    if (!pkg) return;
                    const prev = cfg?.exclude_apps || [];
                    const next = prev.includes(pkg) ? prev : [...prev, pkg];
                    setCustomAppPkg('');
                    void applyPatch({ exclude_apps: next }, `已添加应用绕行 ${pkg} 并同步 VPN`);
                  }}
                >
                  添加绕行
                </Button>
              </div>
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
