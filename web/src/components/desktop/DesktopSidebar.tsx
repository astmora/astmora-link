import { useEffect, useRef, useState } from 'react';
import {
  Laptop,
  LayoutGrid,
  LogOut,
  Network,
  Power,
  Radar,
  Settings,
  Settings2,
  Shield,
  User,
  Wifi,
  Zap,
} from 'lucide-react';
import { BrandLogo } from '../ui/brand-logo';
import { Button } from '../ui/button';
import { Select } from '../ui/input';
import { cn } from '../../lib/utils';
import type {
  DesktopAssetSummary,
  DesktopLocalNodeStatus,
  DesktopServerHealth,
  DesktopSystemViewId,
} from './types';

interface DesktopSidebarProps {
  activeTabId: string;
  assets: DesktopAssetSummary[];
  terminalNodes?: DesktopAssetSummary[];
  credentialsCount: number;
  acpAvailableCount?: number;
  pendingApprovalsCount?: number;
  health: DesktopServerHealth | null;
  isDesktopUnified: boolean;
  isLanRemote?: boolean;
  clientIsLocal: boolean;
  isServerConsole: boolean;
  serverConsoleUrl?: string;
  localNodeStatus: DesktopLocalNodeStatus | null;
  desktopNodeBusy: boolean;
  copiedId?: string | null;
  hideBrandHeader?: boolean;
  onCollapse?: () => void;
  onOpenSystemTab: (id: DesktopSystemViewId) => void;
  onOpenLanWebSettings?: () => void;
  onCopyText?: (id: string, value: string) => void;
  onDesktopNodeControl: (payload: {
    action: 'start' | 'stop' | 'set_inbound' | 'set_autostart' | 'set_tun' | 'unjoin';
    inbound_mode?: string;
    enabled?: boolean;
  }) => void;
  onLogout: () => void;
}

const MIN_WIDTH = 196;
const MAX_WIDTH = 320;
const DEFAULT_WIDTH = 220;

function shortPeerHost(url: string): string {
  try {
    const u = new URL(url);
    const parts = u.hostname.split('.');
    return parts.length === 4 ? `.${parts[3]}` : u.hostname;
  } catch {
    return url;
  }
}

export function DesktopSidebar({
  activeTabId,
  assets,
  credentialsCount,
  acpAvailableCount,
  pendingApprovalsCount = 0,
  health,
  isDesktopUnified,
  isLanRemote,
  clientIsLocal,
  isServerConsole,
  serverConsoleUrl,
  localNodeStatus,
  desktopNodeBusy,
  hideBrandHeader = false,
  onOpenSystemTab,
  onOpenLanWebSettings,
  onDesktopNodeControl,
  onLogout,
}: DesktopSidebarProps) {
  const [width, setWidth] = useState<number>(() => {
    try {
      const saved = Number(localStorage.getItem('moralink.sidebarWidth'));
      if (Number.isFinite(saved) && saved >= MIN_WIDTH && saved <= MAX_WIDTH) return saved;
    } catch {
      /* ignore */
    }
    return DEFAULT_WIDTH;
  });
  const [dragging, setDragging] = useState(false);
  const [nodeMenuOpen, setNodeMenuOpen] = useState(false);
  const nodeMenuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!nodeMenuOpen) return;
    const onDocClick = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest?.('[data-native-select-menu="true"]')) return;
      if (nodeMenuRef.current && !nodeMenuRef.current.contains(target)) {
        setNodeMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setNodeMenuOpen(false);
    };
    document.addEventListener('mousedown', onDocClick);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [nodeMenuOpen]);

  const resetWidth = () => {
    setWidth(DEFAULT_WIDTH);
    try {
      localStorage.setItem('moralink.sidebarWidth', String(DEFAULT_WIDTH));
    } catch {
      /* ignore */
    }
  };

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    setDragging(true);
    document.body.style.cursor = 'col-resize';
    document.body.style.userSelect = 'none';
    const startX = e.clientX;
    const startW = width;
    let latestW = startW;

    const onMove = (ev: MouseEvent) => {
      latestW = Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, startW + (ev.clientX - startX)));
      setWidth(latestW);
    };
    const onUp = () => {
      setDragging(false);
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
      try {
        localStorage.setItem('moralink.sidebarWidth', String(Math.round(latestW)));
      } catch {
        /* ignore */
      }
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  };

  const onlineAssets = assets.filter((a) => a.online).length;
  const networkActive = Boolean(
    localNodeStatus?.exit_tun_active ||
      localNodeStatus?.exit_proxy_active ||
      localNodeStatus?.exit_advertise ||
      localNodeStatus?.tun_enabled ||
      localNodeStatus?.lan_web?.running,
  );
  const effectiveAcpCount = acpAvailableCount ?? localNodeStatus?.acp_available_count ?? 0;

  type NavGroup = {
    label: string;
    items: {
      id: DesktopSystemViewId;
      label: string;
      icon: typeof Laptop;
      badge?: string;
      dot?: 'green' | 'amber';
    }[];
  };

  const navGroups: NavGroup[] = isServerConsole
    ? [
        {
          label: '工作台',
          items: [
            {
              id: 'welcome',
              label: '全部资产',
              icon: Laptop,
              badge: `${onlineAssets}/${assets.length}`,
            },
          ],
        },
        {
          label: '系统中心',
          items: [
            { id: 'network', label: '网络中心', icon: Network, dot: 'green' },
            {
              id: 'security',
              label: '安全与凭据',
              icon: Shield,
              badge:
                pendingApprovalsCount > 0
                  ? `待审 ${pendingApprovalsCount}`
                  : credentialsCount > 0
                    ? String(credentialsCount)
                    : undefined,
              dot: pendingApprovalsCount > 0 ? 'amber' : undefined,
            },
            {
              id: 'settings',
              label: '设置与更新',
              icon: Settings,
              badge: health?.app_version_name ? `v${health.app_version_name}` : undefined,
            },
          ],
        },
      ]
    : [
        {
          label: '工作台',
          items: [
            {
              id: 'welcome',
              label: '全部资产',
              icon: Laptop,
              badge: `${onlineAssets}/${assets.length}`,
            },
            { id: 'cluster', label: 'SSH 集群', icon: LayoutGrid },
          ],
        },
        {
          label: '系统中心',
          items: [
            {
              id: 'network',
              label: '网络中心',
              icon: Network,
              dot: networkActive ? 'green' : undefined,
            },
            {
              id: 'ai',
              label: 'AI 中心',
              icon: Radar,
              badge: effectiveAcpCount > 0 ? String(effectiveAcpCount) : undefined,
              dot: effectiveAcpCount > 0 ? 'green' : undefined,
            },
            {
              id: 'security',
              label: '安全与凭据',
              icon: Shield,
              badge:
                pendingApprovalsCount > 0
                  ? `待审 ${pendingApprovalsCount}`
                  : credentialsCount > 0
                    ? String(credentialsCount)
                    : undefined,
              dot: pendingApprovalsCount > 0 ? 'amber' : undefined,
            },
            {
              id: 'settings',
              label: '设置',
              icon: Settings,
              badge: localNodeStatus?.update_available_version
                ? `v${localNodeStatus.update_available_version}`
                : undefined,
              dot: localNodeStatus?.update_available_version ? 'amber' : undefined,
            },
          ],
        },
      ];

  const clusterPeers = health?.cluster_servers || [];
  const reachablePeers = clusterPeers.filter((p) => p.reachable).length;

  return (
    <aside
      style={{ width }}
      className="desktop-chrome relative flex h-full shrink-0 flex-col border-r border-border/80 bg-sidebar text-foreground"
    >
      {/* Top Brand Header in Web mode (omitted inside desktop app windows that have a title bar) */}
      {!hideBrandHeader && (
        <div className="flex h-[38px] shrink-0 items-center justify-between gap-2 border-b border-border/70 px-3">
          <button
            type="button"
            aria-label="MoraLink 品牌与全部资产"
            data-testid="sidebar-brand"
            onClick={() => onOpenSystemTab('welcome')}
            className="flex min-w-0 items-center gap-2 text-left"
          >
            <BrandLogo size={20} />
            <span className="truncate text-[13px] font-semibold tracking-tight text-foreground">
              MoraLink
            </span>
            <span
              className={cn(
                'rounded border px-1.5 py-0.5 font-mono text-[9.5px] font-medium',
                isServerConsole
                  ? 'border-primary/40 bg-primary/10 text-primary'
                  : 'border-border/70 bg-background/60 text-muted-foreground',
              )}
            >
              {isDesktopUnified
                ? 'Desktop'
                : isLanRemote
                  ? 'LAN'
                  : clientIsLocal
                    ? 'Local'
                    : 'Server'}
            </span>
          </button>
        </div>
      )}

      {/* Primary Role-Scoped Navigation */}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-3">
        <nav aria-label="主导航" className="space-y-3.5">
          {navGroups.map((group) => (
            <div key={group.label} className="space-y-0.5">
              <div className="px-2 pb-1 text-[10.5px] font-medium tracking-wide text-muted-foreground/75">
                {group.label}
              </div>
              {group.items.map((item) => {
                const Icon = item.icon;
                const active = activeTabId === item.id;
                return (
                <button
                    key={item.id}
                    type="button"
                    aria-label={item.label}
                    title={item.label}
                    data-testid={`nav-${item.id}`}
                    aria-current={active ? 'page' : undefined}
                    onClick={() => onOpenSystemTab(item.id)}
                    className={cn(
                      'group relative flex h-8 w-full cursor-default select-none items-center gap-2 rounded-[6px] pl-2.5 pr-2 text-[12.5px] transition-[background-color,color,transform] duration-100 active:scale-[0.99]',
                      active
                        ? 'bg-accent/90 font-medium text-foreground shadow-[inset_0_1px_0_rgba(255,255,255,0.04)]'
                        : 'text-muted-foreground hover:bg-accent/50 hover:text-foreground',
                    )}
                  >
                    {active && (
                      <span className="absolute left-[2px] top-1/2 h-4 w-[3px] -translate-y-1/2 rounded-full bg-primary" />
                    )}
                    <Icon
                      className={cn(
                        'h-3.5 w-3.5 shrink-0',
                        active
                          ? 'text-primary'
                          : 'text-muted-foreground/80 group-hover:text-foreground',
                      )}
                    />
                    <span className="min-w-0 flex-1 truncate text-left">{item.label}</span>
                    {item.dot === 'green' && (
                      <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-500" />
                    )}
                    {item.dot === 'amber' && (
                      <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500 shadow-[0_0_6px_rgba(245,158,11,0.7)]" />
                    )}
                    {item.badge && (
                      <span className="font-mono text-[10.5px] tabular-nums text-muted-foreground/80">
                        {item.badge}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          ))}
        </nav>

      </div>

      {/* Unified Bottom Dock: Local Node + Account (Desktop) / HA Cluster + Account (Server) / Account (Web) */}
      <div ref={nodeMenuRef} className="relative shrink-0 border-t border-border/60 p-2">
        {isServerConsole && health ? (
          <div className="rounded-[8px] border border-border/65 bg-card/85 p-2 shadow-[inset_0_1px_0_rgba(255,255,255,0.04)]">
            <div className="flex items-center justify-between gap-1.5">
              <div className="flex min-w-0 items-center gap-1.5">
                <span
                  className={cn(
                    'h-2 w-2 shrink-0 rounded-full',
                    health.role === 'standby'
                      ? 'bg-amber-500'
                      : health.ok
                        ? 'bg-emerald-500 shadow-[0_0_6px_rgba(16,185,129,0.7)]'
                        : 'bg-destructive',
                  )}
                />
                <span className="truncate text-[11.5px] font-semibold text-foreground">
                  {health.role === 'standby' ? 'HA Standby' : 'HA Active'}
                </span>
              </div>
              <div className="flex shrink-0 items-center gap-1">
                {clusterPeers.length > 0 && (
                  <span className="font-mono text-[10px] tabular-nums text-emerald-600 dark:text-emerald-400">
                    {reachablePeers}/{clusterPeers.length}
                  </span>
                )}
                <button
                  type="button"
                  onClick={onLogout}
                  title="退出登录"
                  aria-label="退出登录"
                  data-testid="sidebar-logout"
                  className="flex h-5 w-5 cursor-default items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                >
                  <LogOut className="h-3 w-3" />
                </button>
              </div>
            </div>
            {clusterPeers.length > 0 && (
              <div className="mt-1.5 flex flex-wrap gap-1">
                {clusterPeers.map((p) => (
                  <span
                    key={p.url}
                    title={`${p.url} (${p.reachable ? `${p.role}${p.rtt_ms != null ? ` · ${p.rtt_ms}ms` : ''}` : '离线'})`}
                    className={cn(
                      'inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[9.5px] tabular-nums',
                      p.reachable
                        ? p.role === 'active'
                          ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                          : 'border-border/70 bg-background/70 text-muted-foreground'
                        : 'border-destructive/40 bg-destructive/10 text-destructive',
                    )}
                  >
                    <span
                      className={cn(
                        'h-1.5 w-1.5 rounded-full',
                        p.reachable ? 'bg-emerald-500' : 'bg-destructive',
                      )}
                    />
                    {shortPeerHost(p.url)}
                  </span>
                ))}
              </div>
            )}
          </div>
        ) : isDesktopUnified && localNodeStatus ? (
          <>
            <div
              role={localNodeStatus.joined ? 'button' : undefined}
              tabIndex={localNodeStatus.joined ? 0 : undefined}
              onClick={() => {
                if (localNodeStatus.joined) setNodeMenuOpen((v) => !v);
              }}
              onKeyDown={(e) => {
                if (localNodeStatus.joined && (e.key === 'Enter' || e.key === ' ')) {
                  e.preventDefault();
                  setNodeMenuOpen((v) => !v);
                }
              }}
              className={cn(
                'rounded-[8px] border border-border/65 bg-card/85 px-2.5 py-2 shadow-[inset_0_1px_0_rgba(255,255,255,0.04)] transition-colors',
                localNodeStatus.joined && 'cursor-default hover:border-border hover:bg-card',
                nodeMenuOpen && 'border-primary/45 bg-card',
              )}
            >
              <div className="flex items-center justify-between gap-1.5">
                <div className="flex min-w-0 items-center gap-1.5">
                  <span
                    className={cn(
                      'h-2 w-2 shrink-0 rounded-full',
                      localNodeStatus.node_running
                        ? 'bg-emerald-500 shadow-[0_0_6px_rgba(16,185,129,0.7)]'
                        : localNodeStatus.node_connecting
                          ? 'animate-pulse bg-amber-500'
                          : 'bg-muted-foreground/40',
                    )}
                  />
                  <span className="truncate text-[12px] font-semibold tracking-tight text-foreground">
                    {localNodeStatus.self_node_name || '本机节点'}
                  </span>
                </div>
                <div className="flex shrink-0 items-center gap-0.5">
                  {localNodeStatus.joined ? (
                    <>
                      <button
                        type="button"
                        disabled={desktopNodeBusy}
                        title={localNodeStatus.node_enabled ? '暂停本机被控节点' : '启动本机节点'}
                        aria-label={localNodeStatus.node_enabled ? '暂停本机被控节点' : '启动本机节点'}
                        data-testid="sidebar-node-power"
                        onClick={(e) => {
                          e.stopPropagation();
                          onDesktopNodeControl({
                            action: localNodeStatus.node_enabled ? 'stop' : 'start',
                          });
                        }}
                        className={cn(
                          'flex h-5 w-5 cursor-default items-center justify-center rounded transition-colors',
                          localNodeStatus.node_enabled
                            ? 'text-emerald-500 hover:bg-accent'
                            : 'text-muted-foreground hover:bg-accent hover:text-foreground',
                        )}
                      >
                        <Power className="h-3 w-3" />
                      </button>
                      <button
                        type="button"
                        title="本机节点与账号设置"
                        aria-label="本机节点与账号设置"
                        data-testid="sidebar-node-settings"
                        onClick={(e) => {
                          e.stopPropagation();
                          setNodeMenuOpen((v) => !v);
                        }}
                        className={cn(
                          'flex h-5 w-5 cursor-default items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground',
                          nodeMenuOpen && 'bg-accent text-foreground',
                        )}
                      >
                        <Settings2 className="h-3 w-3" />
                      </button>
                    </>
                  ) : (
                    <>
                      <button
                        type="button"
                        onClick={() => onOpenSystemTab('welcome')}
                        aria-label="入网"
                        data-testid="sidebar-node-join"
                        className="inline-flex h-5 cursor-default items-center gap-1 rounded bg-primary/15 px-1.5 text-[10px] font-medium text-primary hover:bg-primary/25"
                      >
                        <Zap className="h-2.5 w-2.5" />
                        入网
                      </button>
                      <button
                        type="button"
                        onClick={onLogout}
                        title="退出登录"
                        aria-label="退出登录"
                        data-testid="sidebar-logout"
                        className="flex h-5 w-5 cursor-default items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                      >
                        <LogOut className="h-3 w-3" />
                      </button>
                    </>
                  )}
                </div>
              </div>

              <div className="mt-1 flex items-center justify-between gap-1.5 text-[10.5px] text-muted-foreground">
                <div className="flex min-w-0 items-center gap-1">
                  {localNodeStatus.username && (
                    <>
                      <span className="shrink-0 font-mono text-foreground/75">
                        {localNodeStatus.username}
                      </span>
                      <span className="shrink-0 opacity-40">·</span>
                    </>
                  )}
                  <span className="truncate">
                    {localNodeStatus.node_running
                      ? localNodeStatus.inbound_mode === 'confirm'
                        ? '连接需确认'
                        : localNodeStatus.inbound_mode === 'controller-only'
                          ? '仅主控'
                          : '无人值守被控'
                      : localNodeStatus.node_connecting
                        ? '连接中…'
                        : localNodeStatus.joined
                          ? '已暂停'
                          : '仅主控 · 未入网'}
                  </span>
                </div>
                {localNodeStatus.lan_web?.running && (
                    <button
                      type="button"
                      onClick={(e) => {
                      e.stopPropagation();
                      if (onOpenLanWebSettings) {
                        setNodeMenuOpen(false);
                        onOpenLanWebSettings();
                      }
                    }}
                      title="点击配置局域网 Web 访问"
                      aria-label="点击配置局域网 Web 访问"
                      data-testid="sidebar-lan-web"
                    className="shrink-0 cursor-default rounded bg-emerald-500/[0.12] px-1.5 py-0.5 font-mono text-[9.5px] tabular-nums text-emerald-600 transition-colors hover:bg-emerald-500/20 dark:text-emerald-400"
                  >
                    LAN :{localNodeStatus.lan_web.port}
                  </button>
                )}
              </div>
            </div>

            {/* Unified Popover for Local Node + Account Controls */}
            {nodeMenuOpen && localNodeStatus.joined && (
              <div className="absolute bottom-[calc(100%+6px)] left-2 right-2 z-50 space-y-2.5 rounded-[10px] border border-border/90 bg-popover p-3 text-xs text-popover-foreground shadow-[0_16px_40px_-8px_rgba(0,0,0,0.58)] ring-1 ring-white/[0.08] animate-native-menu">
                <div className="flex items-start justify-between gap-2 border-b border-border/60 pb-2">
                  <div className="min-w-0">
                    <div className="truncate font-semibold text-foreground">
                      {localNodeStatus.self_node_name || '本机节点'}
                    </div>
                    <div className="mt-0.5 flex items-center gap-1.5 font-mono text-[10px] text-muted-foreground">
                      <span>{localNodeStatus.username || 'admin'}</span>
                      <span className="opacity-45">·</span>
                      <span>:{localNodeStatus.stream_port || 16890}</span>
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => {
                      setNodeMenuOpen(false);
                      onLogout();
                    }}
                    title="退出当前账号登录"
                    className="inline-flex h-6 shrink-0 cursor-default items-center gap-1 rounded-md border border-border/70 bg-muted/40 px-2 text-[10.5px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                  >
                    <LogOut className="h-3 w-3" />
                    退出
                  </button>
                </div>
                <div className="space-y-1">
                  <div className="text-[11px] text-muted-foreground">入站主权策略</div>
                  <Select
                    value={localNodeStatus.inbound_mode || 'unattended'}
                    onChange={(e) =>
                      onDesktopNodeControl({
                        action: 'set_inbound',
                        inbound_mode: e.target.value,
                      })
                    }
                    disabled={desktopNodeBusy}
                    className="h-7 text-[11.5px]"
                  >
                    <option value="unattended">无人值守被控</option>
                    <option value="confirm">连接需确认</option>
                    <option value="controller-only">仅主控 (禁入站)</option>
                  </Select>
                </div>
                {onOpenLanWebSettings && (
                  <div className="flex items-center justify-between pt-0.5">
                    <span className="flex items-center gap-1 text-[11px] text-muted-foreground">
                      <Wifi className="h-3 w-3" />
                      局域网 Web 访问
                    </span>
                    <Button
                      type="button"
                      size="sm"
                      variant={localNodeStatus.lan_web?.running ? 'default' : 'outline'}
                      className="h-6 px-2 text-[10.5px]"
                      onClick={() => {
                        setNodeMenuOpen(false);
                        onOpenLanWebSettings();
                      }}
                    >
                      {localNodeStatus.lan_web?.running
                        ? `:${localNodeStatus.lan_web.port}`
                        : '配置'}
                    </Button>
                  </div>
                )}
                {localNodeStatus.autostart_supported && (
                  <div className="flex items-center justify-between pt-0.5">
                    <span className="text-[11px] text-muted-foreground">开机静默自启</span>
                    <Button
                      type="button"
                      size="sm"
                      variant={localNodeStatus.autostart_enabled ? 'default' : 'outline'}
                      className="h-6 px-2 text-[10.5px]"
                      disabled={desktopNodeBusy}
                      onClick={() =>
                        onDesktopNodeControl({
                          action: 'set_autostart',
                          enabled: !localNodeStatus.autostart_enabled,
                        })
                      }
                    >
                      {localNodeStatus.autostart_enabled ? '已开启' : '已关闭'}
                    </Button>
                  </div>
                )}
                <div className="flex items-center justify-between gap-2 border-t border-border/60 pt-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-6 flex-1 text-[11px]"
                    disabled={desktopNodeBusy}
                    onClick={() =>
                      onDesktopNodeControl({
                        action: localNodeStatus.node_enabled ? 'stop' : 'start',
                      })
                    }
                  >
                    {localNodeStatus.node_enabled ? '暂停被控' : '启动节点'}
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px] text-destructive hover:bg-destructive/10 hover:text-destructive"
                    disabled={desktopNodeBusy}
                    onClick={() => {
                      setNodeMenuOpen(false);
                      onDesktopNodeControl({ action: 'unjoin' });
                    }}
                  >
                    解绑
                  </Button>
                </div>
              </div>
            )}
          </>
        ) : (
          <div className="flex items-center justify-between gap-2 rounded-[8px] border border-border/65 bg-card/75 px-2.5 py-1.5">
            <div className="flex min-w-0 items-center gap-1.5">
              <User className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span className="truncate font-mono text-[11px] text-foreground/85">
                {localNodeStatus?.username || (isLanRemote ? 'LAN 控制台' : 'admin')}
              </span>
            </div>
            <button
              type="button"
              onClick={onLogout}
              title="退出登录"
              className="flex h-6 cursor-default items-center gap-1 rounded px-1.5 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
            >
              <LogOut className="h-3 w-3" />
            </button>
          </div>
        )}
      </div>

      {/* Resizable Right Sash (Native Desktop Split Handle) */}
      <div
        role="separator"
        aria-orientation="vertical"
        onMouseDown={startResize}
        onDoubleClick={resetWidth}
        title="拖动调整侧边栏宽度（双击恢复默认）"
        className={cn(
          'absolute -right-[2px] top-0 bottom-0 z-20 w-[5px] cursor-col-resize transition-colors',
          dragging ? 'bg-primary/65' : 'hover:bg-primary/35',
        )}
      />
    </aside>
  );
}
