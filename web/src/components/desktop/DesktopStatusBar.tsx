import { Check, Command, Copy, Download, Globe, Radar, Radio } from 'lucide-react';
import { IS_MAC, MOD_KEY_LABEL } from '../../lib/clipboard';
import { cn } from '../../lib/utils';
import type {
  DesktopLocalNodeStatus,
  DesktopServerHealth,
  DesktopSystemViewId,
} from './types';

interface DesktopStatusBarProps {
  health: DesktopServerHealth | null;
  onlineNodesCount: number;
  totalNodesCount: number;
  localNodeStatus: DesktopLocalNodeStatus | null;
  tabsCount: number;
  copiedId: string | null;
  isServerConsole?: boolean;
  acpAvailableCount?: number;
  acpTabActive?: boolean;
  onToggleAcpTab?: () => void;
  onCopyText: (id: string, value: string) => void;
  onOpenSystemTab: (id: DesktopSystemViewId) => void;
  onOpenPalette: () => void;
}

export function DesktopStatusBar({
  health,
  onlineNodesCount,
  totalNodesCount,
  localNodeStatus,
  tabsCount,
  copiedId,
  isServerConsole,
  acpAvailableCount,
  acpTabActive,
  onToggleAcpTab,
  onCopyText,
  onOpenSystemTab,
  onOpenPalette,
}: DesktopStatusBarProps) {
  const exitLabel = localNodeStatus?.exit_tun_active
    ? `Exit TUN · ${localNodeStatus.exit_active_node_name || '已开启'}`
    : localNodeStatus?.exit_proxy_active
      ? `Exit Proxy · ${localNodeStatus.exit_active_node_name || '已开启'}`
      : localNodeStatus?.exit_advertise
        ? '出口节点已广播'
        : null;

  return (
    <footer className="desktop-chrome flex h-6 shrink-0 items-center justify-between gap-3 border-t border-border/80 bg-statusbar px-2.5 text-[11px] tabular-nums text-muted-foreground">
      {/* Left: Control Plane + Mesh + Local Node Telemetry */}
      <div className="flex min-w-0 items-center gap-2.5">
        <button
          type="button"
          onClick={() => onOpenSystemTab('topology')}
          className="flex items-center gap-1.5 rounded px-1 py-0.5 transition-colors hover:bg-accent hover:text-foreground"
          title="查看零信任拓扑与传输状态"
        >
          <span
            className={cn(
              'h-1.5 w-1.5 rounded-full',
              health?.ok ? 'bg-emerald-500' : 'bg-destructive',
            )}
          />
          <span className="truncate font-mono text-[10.5px]">
            {health?.domain_id || 'personal.astmora.local'}
          </span>
        </button>

        <span className="h-3 w-px bg-border/80" />

        <span className="hidden font-mono text-[10.5px] sm:inline">
          在线 {onlineNodesCount}/{totalNodesCount}
        </span>

        {health?.cluster_servers && health.cluster_servers.length > 1 && (
          <>
            <span className="hidden h-3 w-px bg-border/80 sm:inline" />
            <span
              className="hidden font-mono text-[10.5px] text-emerald-600 dark:text-emerald-400 sm:inline"
              title={health.cluster_servers
                .map((s) => `${s.url} (${s.reachable ? s.role : 'offline'})`)
                .join('\n')}
            >
              Server 集群 {health.cluster_servers.filter((s) => s.reachable).length}/
              {health.cluster_servers.length}
            </span>
          </>
        )}

        {localNodeStatus?.self_virtual_ip && (
          <>
            <span className="hidden h-3 w-px bg-border/80 md:inline" />
            <button
              type="button"
              onClick={() => onCopyText('sb-vip', localNodeStatus.self_virtual_ip || '')}
              className="hidden items-center gap-1 rounded px-1 py-0.5 font-mono text-[10.5px] transition-colors hover:bg-accent hover:text-foreground md:inline-flex"
              title="复制本机 Mesh 虚拟 IP"
            >
              <span>VIP {localNodeStatus.self_virtual_ip}</span>
              {copiedId === 'sb-vip' ? (
                <Check className="h-2.5 w-2.5 text-emerald-500" />
              ) : (
                <Copy className="h-2.5 w-2.5 opacity-60" />
              )}
            </button>
          </>
        )}

        {localNodeStatus?.stream_host_running && (
          <span className="hidden items-center gap-1 font-mono text-[10.5px] text-emerald-600 dark:text-emerald-400 lg:inline-flex">
            <Radio className="h-2.5 w-2.5" />
            <span>远控 :{localNodeStatus.stream_port}</span>
          </span>
        )}

        {exitLabel && (
          <>
            <span className="hidden h-3 w-px bg-border/80 lg:inline" />
            <button
              type="button"
              onClick={() => onOpenSystemTab('exit')}
              className="hidden items-center gap-1 rounded bg-emerald-500/[0.12] px-1.5 py-0.5 font-mono text-[10px] text-emerald-600 transition-colors hover:bg-emerald-500/20 dark:text-emerald-400 lg:inline-flex"
            >
              <Globe className="h-2.5 w-2.5" />
              <span>{exitLabel}</span>
            </button>
          </>
        )}
      </div>

      {/* Right: Protocol + Quick Shortcuts */}
      <div className="flex shrink-0 items-center gap-2">
        {localNodeStatus?.update_available_version ? (
          <button
            type="button"
            onClick={() => onOpenSystemTab('settings')}
            className="inline-flex items-center gap-1 rounded bg-primary/15 px-1.5 py-0.5 font-mono text-[10px] font-medium text-primary transition-colors hover:bg-primary/25"
            title={`发现新版本 v${localNodeStatus.update_available_version}，点击打开设置立即更新`}
          >
            <Download className="h-2.5 w-2.5" />
            <span>新版本 v{localNodeStatus.update_available_version}</span>
          </button>
        ) : (localNodeStatus?.app_version_name || health?.app_version_name) ? (
          <button
            type="button"
            onClick={() => onOpenSystemTab('settings')}
            className="hidden items-center gap-1 rounded px-1 py-0.5 font-mono text-[10px] text-muted-foreground/85 transition-colors hover:bg-accent hover:text-foreground lg:inline-flex"
            title="查看版本与检查更新"
          >
            <span>v{localNodeStatus?.app_version_name || health?.app_version_name}</span>
          </button>
        ) : null}
        <span className="hidden font-mono text-[10.5px] text-muted-foreground/80 xl:inline">
          Noise IK · {tabsCount} 标签
        </span>
        {!isServerConsole && onToggleAcpTab && (
          <button
            type="button"
            onClick={onToggleAcpTab}
            className={cn(
              'inline-flex items-center gap-1 rounded px-1.5 py-0.5 transition-colors',
              acpTabActive
                ? 'bg-primary/15 text-primary'
                : 'hover:bg-accent hover:text-foreground',
            )}
            title={`打开 ACP 管理面板 — 查看本机与其他机器的 ACP (${MOD_KEY_LABEL}Shift+A)`}
          >
            <Radar className="h-2.5 w-2.5" />
            <span className="font-mono text-[10px]">
              ACP{(acpAvailableCount ?? 0) > 0 ? ` · ${acpAvailableCount}` : ' 管理'}
            </span>
          </button>
        )}
        <button
          type="button"
          onClick={onOpenPalette}
          className="inline-flex items-center gap-1 rounded px-1 py-0.5 transition-colors hover:bg-accent hover:text-foreground"
          title={`打开命令面板 (${MOD_KEY_LABEL}K)`}
        >
          <Command className="h-2.5 w-2.5" />
          <span className="font-mono text-[10px]">{IS_MAC ? '⌘K' : 'Ctrl+K'}</span>
        </button>
      </div>
    </footer>
  );
}
