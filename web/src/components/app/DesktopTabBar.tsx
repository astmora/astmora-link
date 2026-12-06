import { useRef, useState } from 'react';
import {
  ArrowLeft,
  ArrowLeftRight,
  ArrowRight,
  ArrowRightToLine,
  Bot,
  FileUp,
  Globe,
  KeyRound,
  Laptop,
  LayoutGrid,
  Loader2,
  Lock,
  MoreHorizontal,
  Network,
  PanelLeft,
  PanelRight,
  Plus,
  Radar,
  RefreshCw,
  Search,
  Settings,
  Shield,
  ShieldAlert,
  SunMoon,
  Wifi,
  X,
} from 'lucide-react';
import { ThemeCustomizer, type useShadcnTheme } from '../ThemeCustomizer';
import { AssetContextMenu, type ContextMenuEntry } from '../desktop/AssetContextMenu';
import { NativeWindowControls } from '../desktop/NativeWindowChrome';
import { BrandLogo } from '../ui/brand-logo';
import { Button } from '../ui/button';
import { IS_MAC, MOD_KEY_LABEL } from '../../lib/clipboard';
import { cn } from '../../lib/utils';
import { handleTitleBarMouseDown, useNativeWindowState } from '../../lib/windowChrome';
import { renderKindIcon } from './sharedUi';
import type { ActiveTab, AssetSummary, LocalNodeStatus, SystemViewId } from './types';

interface MobileSubPageHeaderProps {
  title: string;
  loading: boolean;
  onBack: () => void;
  onRefresh: () => void;
}

export function MobileSubPageHeader({
  title,
  loading,
  onBack,
  onRefresh,
}: MobileSubPageHeaderProps) {
  return (
    <header className="flex h-14 shrink-0 items-center justify-between gap-2 border-b border-border/60 bg-card/95 px-2 backdrop-blur-md">
      <div className="flex min-w-0 items-center gap-1">
        <button
          type="button"
          onClick={onBack}
          className="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl text-foreground active:bg-accent"
          aria-label="返回"
        >
          <ArrowLeft className="h-5 w-5" />
        </button>
        <span className="truncate text-[16px] font-semibold tracking-tight text-foreground">
          {title}
        </span>
      </div>
      <button
        type="button"
        onClick={onRefresh}
        className="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl text-muted-foreground active:bg-accent"
        aria-label="刷新"
      >
        <RefreshCw className={cn('h-4 w-4', loading && 'animate-spin')} />
      </button>
    </header>
  );
}

interface DesktopTabBarProps {
  sidebarOpen: boolean;
  tabs: ActiveTab[];
  activeTabId: string;
  activeTab: ActiveTab | undefined;
  assets: AssetSummary[];
  acpAvailableCount?: number;
  pendingApprovalsCount?: number;
  isServerConsole?: boolean;
  isDesktopUnified?: boolean;
  isLanRemoteMode: boolean;
  lanSameHost: boolean;
  lanHostName: string;
  localNodeStatus?: LocalNodeStatus | null;
  loading: boolean;
  theme: ReturnType<typeof useShadcnTheme>;
  canGoBack?: boolean;
  canGoForward?: boolean;
  onGoBack?: () => void;
  onGoForward?: () => void;
  onExpandSidebar?: () => void;
  onToggleSidebar?: () => void;
  inspectorOpen?: boolean;
  showInspectorToggle?: boolean;
  onToggleInspector?: () => void;
  onSelectTab: (id: string) => void;
  onCloseTab: (id: string) => void;
  onCloseOtherTabs?: (id: string) => void;
  onCloseRightTabs?: (id: string) => void;
  onCloseAllTabs?: () => void;
  onOpenSystemTab?: (id: SystemViewId) => void;
  onQuickAdd?: () => void;
  onOpenSshImport?: () => void;
  onToggleAcpTab?: () => void;
  onOpenLanWebModal?: () => void;
  onOpenPalette: () => void;
  onRefresh: () => void;
}

export function DesktopTabBar({
  sidebarOpen,
  tabs,
  activeTabId,
  assets,
  pendingApprovalsCount = 0,
  isServerConsole = false,
  isDesktopUnified = false,
  isLanRemoteMode,
  lanSameHost,
  lanHostName,
  loading,
  theme,
  canGoBack = false,
  canGoForward = false,
  onGoBack,
  onGoForward,
  onExpandSidebar,
  onToggleSidebar,
  inspectorOpen = false,
  showInspectorToggle = false,
  onToggleInspector,
  onSelectTab,
  onCloseTab,
  onCloseOtherTabs,
  onCloseRightTabs,
  onCloseAllTabs,
  onOpenSystemTab,
  onQuickAdd,
  onOpenSshImport,
  onOpenLanWebModal,
  onOpenPalette,
  onRefresh,
}: DesktopTabBarProps) {
  const { frameless, focused } = useNativeWindowState();
  const [tabMenu, setTabMenu] = useState<{ x: number; y: number; tab: ActiveTab } | null>(null);
  const [appMenuPos, setAppMenuPos] = useState<{ x: number; y: number } | null>(null);
  const moreBtnRef = useRef<HTMLButtonElement | null>(null);

  const navigateSystem = (id: SystemViewId) => {
    if (onOpenSystemTab) {
      onOpenSystemTab(id);
    } else {
      onSelectTab(id);
    }
  };

  const tabMenuEntries: ContextMenuEntry[] = (() => {
    if (!tabMenu) return [];
    const tabIdx = tabs.findIndex((t) => t.id === tabMenu.tab.id);
    const hasOtherClosable = tabs.some((t) => t.id !== 'welcome' && t.id !== tabMenu.tab.id);
    const hasRightClosable =
      tabIdx >= 0 && tabs.slice(tabIdx + 1).some((t) => t.id !== 'welcome');
    const hasAnyClosable = tabs.some((t) => t.id !== 'welcome');
    return [
      {
        type: 'item',
        id: 'tab-close',
        label: '关闭标签页',
        icon: <X className="h-3.5 w-3.5" />,
        hint: '中键',
        disabled: tabMenu.tab.id === 'welcome',
        onSelect: () => onCloseTab(tabMenu.tab.id),
      },
      {
        type: 'item',
        id: 'tab-close-others',
        label: '关闭其他标签页',
        disabled: !hasOtherClosable || !onCloseOtherTabs,
        onSelect: () => onCloseOtherTabs?.(tabMenu.tab.id),
      },
      {
        type: 'item',
        id: 'tab-close-right',
        label: '关闭右侧标签页',
        icon: <ArrowRightToLine className="h-3.5 w-3.5" />,
        disabled: !hasRightClosable || !onCloseRightTabs,
        onSelect: () => onCloseRightTabs?.(tabMenu.tab.id),
      },
      {
        type: 'item',
        id: 'tab-close-all',
        label: '关闭全部标签页',
        danger: true,
        disabled: !hasAnyClosable || !onCloseAllTabs,
        onSelect: () => onCloseAllTabs?.(),
      },
      { type: 'separator', id: 'tab-sep' },
      {
        type: 'item',
        id: 'tab-refresh',
        label: '刷新状态',
        icon: <RefreshCw className="h-3.5 w-3.5" />,
        onSelect: () => onRefresh(),
      },
    ];
  })();

  const appMenuEntries: ContextMenuEntry[] = (() => {
    if (!appMenuPos) return [];
    const entries: ContextMenuEntry[] = [
      {
        type: 'item',
        id: 'app-palette',
        label: '命令面板…',
        icon: <Search className="h-3.5 w-3.5" />,
        hint: `${MOD_KEY_LABEL}K`,
        onSelect: () => onOpenPalette(),
      },
    ];
    if (onQuickAdd) {
      entries.push({
        type: 'item',
        id: 'app-new-asset',
        label: '新建外部资产…',
        icon: <Plus className="h-3.5 w-3.5" />,
        onSelect: () => onQuickAdd(),
      });
    }
    if (onOpenSshImport && !isServerConsole) {
      entries.push({
        type: 'item',
        id: 'app-ssh-import',
        label: '导入 SSH Config…',
        icon: <FileUp className="h-3.5 w-3.5" />,
        onSelect: () => onOpenSshImport(),
      });
    }
    entries.push(
      { type: 'separator', id: 'app-sep-nav' },
      {
        type: 'item',
        id: 'app-nav-welcome',
        label: '全部资产',
        icon: <Laptop className="h-3.5 w-3.5" />,
        onSelect: () => navigateSystem('welcome'),
      },
      {
        type: 'item',
        id: 'app-nav-network',
        label: '网络中心',
        icon: <Network className="h-3.5 w-3.5" />,
        onSelect: () => navigateSystem('network'),
      },
      ...(!isServerConsole
        ? [
            {
              type: 'item' as const,
              id: 'app-nav-ai',
              label: 'AI 中心',
              icon: <Radar className="h-3.5 w-3.5" />,
              onSelect: () => navigateSystem('ai'),
            },
          ]
        : []),
      {
        type: 'item',
        id: 'app-nav-security',
        label: '安全与凭据',
        icon: <Shield className="h-3.5 w-3.5" />,
        onSelect: () => navigateSystem('security'),
      },
      {
        type: 'item',
        id: 'app-nav-settings',
        label: isServerConsole ? '设置与更新' : '设置',
        icon: <Settings className="h-3.5 w-3.5" />,
        onSelect: () => navigateSystem('settings'),
      },
      { type: 'separator', id: 'app-sep-tools' },
    );
    if (isDesktopUnified && onOpenLanWebModal) {
      entries.push({
        type: 'item',
        id: 'app-lan-web',
        label: '局域网 Web 设置…',
        icon: <Wifi className="h-3.5 w-3.5" />,
        onSelect: () => onOpenLanWebModal(),
      });
    }
    entries.push(
      {
        type: 'item',
        id: 'app-refresh',
        label: '刷新全部状态',
        icon: <RefreshCw className="h-3.5 w-3.5" />,
        onSelect: () => onRefresh(),
      },
      {
        type: 'item',
        id: 'app-theme-mode',
        label: theme.mode === 'dark' ? '切换浅色外观' : '切换深色外观',
        icon: <SunMoon className="h-3.5 w-3.5" />,
        onSelect: () => theme.setMode(theme.mode === 'dark' ? 'light' : 'dark'),
      },
    );
    return entries;
  })();

  const renderTabIcon = (t: ActiveTab, active: boolean) => {
    if (active && loading) {
      return <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-amber-500" />;
    }
    if (t.type === 'asset') {
      const tabAsset = assets.find((a) => a.id === t.assetId);
      return renderKindIcon(
        tabAsset?.kind || 'server',
        'h-3.5 w-3.5 shrink-0',
        tabAsset?.host_platform,
        tabAsset?.is_primary_node ?? true,
      );
    }
    switch (t.id) {
      case 'welcome':
        return <Laptop className="h-3.5 w-3.5 shrink-0 text-primary" />;
      case 'network':
        return <Network className="h-3.5 w-3.5 shrink-0 text-primary" />;
      case 'ai':
      case 'acp':
      case 'capture':
        return <Radar className="h-3.5 w-3.5 shrink-0 text-primary" />;
      case 'security':
        return <Shield className="h-3.5 w-3.5 shrink-0 text-primary" />;
      case 'gateway':
        return <Globe className="h-3.5 w-3.5 shrink-0 text-primary" />;
      case 'exit':
        return <Globe className="h-3.5 w-3.5 shrink-0" />;
      case 'forwards':
        return <ArrowLeftRight className="h-3.5 w-3.5 shrink-0" />;
      case 'cluster':
        return <LayoutGrid className="h-3.5 w-3.5 shrink-0" />;
      case 'credentials':
        return <Lock className="h-3.5 w-3.5 shrink-0" />;
      case 'skills':
        return <Bot className="h-3.5 w-3.5 shrink-0" />;
      case 'keys':
        return <KeyRound className="h-3.5 w-3.5 shrink-0" />;
      case 'topology':
        return <Network className="h-3.5 w-3.5 shrink-0" />;
      case 'audit':
        return <Shield className="h-3.5 w-3.5 shrink-0" />;
      case 'settings':
        return <Settings className="h-3.5 w-3.5 shrink-0" />;
      default:
        return <Laptop className="h-3.5 w-3.5 shrink-0" />;
    }
  };

  return (
    <header
      onMouseDown={handleTitleBarMouseDown}
      className={cn(
        'desktop-chrome relative z-20 flex h-[38px] shrink-0 select-none items-center justify-between border-b border-border/80 bg-chrome pl-2.5',
        frameless ? 'pr-0' : 'pr-2',
      )}
    >
      {/* Left Brand + App Menu + Sidebar Toggle + Navigation History */}
      <div
        className={cn(
          'flex h-full shrink-0 items-center gap-0.5 pr-1.5 transition-opacity duration-150',
          frameless && !focused && 'opacity-70',
        )}
      >
        <button
          type="button"
          onClick={() => navigateSystem('welcome')}
          title="MoraLink · 返回全部资产"
          aria-label="MoraLink 首页"
          className="flex h-7 w-7 shrink-0 cursor-default items-center justify-center rounded-[5px] transition-colors hover:bg-accent/65"
        >
          <BrandLogo size={18} />
        </button>

        <Button
          ref={moreBtnRef}
          type="button"
          size="icon"
          variant="ghost"
          className="h-7 w-7 shrink-0 text-muted-foreground hover:bg-accent/65 hover:text-foreground"
          onClick={() => {
            if (appMenuPos) {
              setAppMenuPos(null);
              return;
            }
            const rect = moreBtnRef.current?.getBoundingClientRect();
            setAppMenuPos(rect ? { x: rect.left, y: rect.bottom + 4 } : { x: 40, y: 38 });
          }}
          title="主菜单"
          aria-label="主菜单"
        >
          <MoreHorizontal className="h-4 w-4" />
        </Button>

        <Button
          type="button"
          size="icon"
          variant="ghost"
          className={cn(
            'h-7 w-7 shrink-0 transition-colors',
            sidebarOpen
              ? 'bg-accent/70 text-foreground hover:bg-accent'
              : 'text-muted-foreground hover:bg-accent/65 hover:text-foreground',
          )}
          onClick={() => (onToggleSidebar ? onToggleSidebar() : onExpandSidebar?.())}
          title={sidebarOpen ? `收起左侧栏 (${MOD_KEY_LABEL}B)` : `展开左侧栏 (${MOD_KEY_LABEL}B)`}
          aria-label={sidebarOpen ? '收起左侧栏' : '展开左侧栏'}
        >
          <PanelLeft className="h-4 w-4" />
        </Button>

        <span className="mx-1 h-4 w-px shrink-0 bg-border/65" />

        <Button
          type="button"
          size="icon"
          variant="ghost"
          disabled={!canGoBack}
          onClick={() => onGoBack?.()}
          className="h-7 w-7 shrink-0 text-muted-foreground hover:bg-accent/65 hover:text-foreground disabled:pointer-events-none disabled:opacity-30"
          title="后退 (Alt+←)"
          aria-label="后退"
        >
          <ArrowLeft className="h-3.5 w-3.5" />
        </Button>
        <Button
          type="button"
          size="icon"
          variant="ghost"
          disabled={!canGoForward}
          onClick={() => onGoForward?.()}
          className="h-7 w-7 shrink-0 text-muted-foreground hover:bg-accent/65 hover:text-foreground disabled:pointer-events-none disabled:opacity-30"
          title="前进 (Alt+→)"
          aria-label="前进"
        >
          <ArrowRight className="h-3.5 w-3.5" />
        </Button>
      </div>

      {/* Center Integrated Window Tabs + Quick New Trigger + Draggable Blank Track */}
      <div className="flex h-full min-w-0 flex-1 items-end">
        <div className="no-scrollbar -mb-px flex h-[34px] min-w-0 items-stretch overflow-x-auto">
          {tabs.map((t, idx) => {
            const active = t.id === activeTabId;
            const prevActive = idx > 0 && tabs[idx - 1]?.id === activeTabId;
            return (
              <div
                key={t.id}
                onClick={() => onSelectTab(t.id)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  setTabMenu({ x: e.clientX, y: e.clientY, tab: t });
                }}
                onAuxClick={(e) => {
                  if (e.button === 1 && t.id !== 'welcome') {
                    e.preventDefault();
                    onCloseTab(t.id);
                  }
                }}
                role="tab"
                aria-selected={active}
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') onSelectTab(t.id);
                }}
                className={cn(
                  'group relative flex h-[34px] shrink-0 cursor-default select-none items-center gap-1.5 px-3 text-[12px] transition-colors duration-100',
                  active
                    ? 'z-10 rounded-t-[6px] border-x border-t border-b border-border/80 border-b-background bg-background font-medium text-foreground shadow-[inset_0_1px_0_rgba(255,255,255,0.06)]'
                    : cn(
                        'rounded-t-[6px] border-b border-transparent text-muted-foreground hover:bg-accent/45 hover:text-foreground',
                        !prevActive && idx > 0 && 'before:absolute before:left-0 before:top-2 before:bottom-2 before:w-px before:bg-border/50',
                      ),
                )}
              >
                {renderTabIcon(t, active)}
                <span className="max-w-[168px] truncate">
                  {t.id === 'welcome' ? '全部资产' : t.title}
                </span>
                {t.id !== 'welcome' && (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      onCloseTab(t.id);
                    }}
                    className={cn(
                      'cursor-default rounded p-0.5 text-muted-foreground transition-opacity hover:bg-muted hover:text-foreground hover:!opacity-100',
                      active ? 'opacity-70' : 'opacity-0 group-hover:opacity-70',
                    )}
                    aria-label={`关闭 ${t.title}`}
                  >
                    <X className="h-3 w-3" />
                  </button>
                )}
              </div>
            );
          })}
        </div>

        <button
          type="button"
          onClick={onOpenPalette}
          title={`打开或切换标签页 (${MOD_KEY_LABEL}K)`}
          aria-label="打开或切换标签页"
          className="ml-1 mb-[5px] flex h-7 w-7 shrink-0 cursor-default items-center justify-center rounded-[5px] text-muted-foreground transition-colors hover:bg-accent/65 hover:text-foreground"
        >
          <Plus className="h-3.5 w-3.5" />
        </button>

        {/* Remaining blank titlebar space intentionally draggable */}
        <div className="h-full min-w-[32px] flex-1" />
      </div>

      {/* Right Controls + Native Window Buttons (frameless WebView only) */}
      <div className="flex h-full shrink-0 items-center gap-0.5 pl-1.5">
        {pendingApprovalsCount > 0 && (
          <button
            type="button"
            onClick={() => window.dispatchEvent(new Event('moralink:open-approval-overlay'))}
            title="查看实时人工审核弹窗"
            className="mr-1 inline-flex h-[24px] cursor-default items-center gap-1.5 rounded-[5px] border border-amber-500/50 bg-amber-500/15 px-2 text-[11px] font-semibold text-amber-600 transition-colors hover:bg-amber-500/25 dark:text-amber-300"
          >
            <span className="relative flex h-2 w-2 shrink-0">
              <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-amber-400 opacity-75" />
              <span className="relative inline-flex h-2 w-2 rounded-full bg-amber-500" />
            </span>
            <ShieldAlert className="h-3 w-3 shrink-0" />
            <span>待审核 ({pendingApprovalsCount})</span>
          </button>
        )}
        {isLanRemoteMode && (
          <span
            className={cn(
              'mr-1 inline-flex h-[24px] items-center gap-1 rounded-[5px] border px-2 font-mono text-[10.5px]',
              lanSameHost
                ? 'border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400'
                : 'border-emerald-500/40 bg-emerald-500/[0.12] text-emerald-600 dark:text-emerald-400',
            )}
            title={
              lanSameHost
                ? '当前浏览器与宿主机为同一台电脑，已启用防自控循环保护'
                : `已通过局域网接入宿主机 ${lanHostName}`
            }
          >
            <Wifi className="h-3 w-3 shrink-0" />
            <span className="max-w-[112px] truncate">
              {lanSameHost ? '本机防循环' : `LAN · ${lanHostName}`}
            </span>
          </span>
        )}

        <button
          type="button"
          onClick={onOpenPalette}
          title={`命令面板 (${IS_MAC ? '⌘K' : 'Ctrl+K'})`}
          className="mr-0.5 hidden h-[24px] cursor-default select-none items-center justify-between gap-2 rounded-[5px] border border-border/65 bg-background/40 px-2 text-[11px] text-muted-foreground transition-colors hover:border-border hover:bg-muted/70 hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.04] dark:hover:bg-white/[0.08] xl:flex xl:w-44"
        >
          <span className="flex items-center gap-1.5 truncate">
            <Search className="h-3 w-3 shrink-0 opacity-70" />
            <span className="truncate">命令面板…</span>
          </span>
          <kbd className="rounded border border-border/70 bg-muted/60 px-1 py-0 font-mono text-[9.5px] text-muted-foreground">
            {IS_MAC ? '⌘K' : 'Ctrl+K'}
          </kbd>
        </button>

        <Button
          type="button"
          size="icon"
          variant="ghost"
          className="h-7 w-7 text-muted-foreground hover:bg-accent/65 hover:text-foreground xl:hidden"
          onClick={onOpenPalette}
          title={`命令面板 (${IS_MAC ? '⌘K' : 'Ctrl+K'})`}
          aria-label="命令面板"
        >
          <Search className="h-3.5 w-3.5" />
        </Button>

        <Button
          type="button"
          size="icon"
          variant="ghost"
          className="h-7 w-7 text-muted-foreground hover:bg-accent/65 hover:text-foreground"
          onClick={onRefresh}
          title="刷新状态"
          aria-label="刷新状态"
        >
          <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
        </Button>

        <ThemeCustomizer {...theme} compact />

        {showInspectorToggle && onToggleInspector && (
          <>
            <span className="mx-0.5 h-3.5 w-px bg-border/70" />
            <Button
              type="button"
              size="icon"
              variant="ghost"
              className={cn(
                'hidden h-7 w-7 transition-colors lg:inline-flex',
                inspectorOpen
                  ? 'bg-accent/70 text-foreground hover:bg-accent'
                  : 'text-muted-foreground hover:bg-accent/65 hover:text-foreground',
              )}
              onClick={onToggleInspector}
              title={inspectorOpen ? '隐藏右侧检查器' : '展开右侧检查器'}
              aria-label={inspectorOpen ? '隐藏右侧检查器' : '展开右侧检查器'}
            >
              <PanelRight className="h-3.5 w-3.5" />
            </Button>
          </>
        )}

        {frameless && <span className="ml-1 h-4 w-px shrink-0 bg-border/65" />}
        <NativeWindowControls />
      </div>

      <AssetContextMenu
        open={Boolean(tabMenu)}
        x={tabMenu?.x ?? 0}
        y={tabMenu?.y ?? 0}
        entries={tabMenuEntries}
        compact
        onClose={() => setTabMenu(null)}
      />
      <AssetContextMenu
        open={Boolean(appMenuPos)}
        x={appMenuPos?.x ?? 0}
        y={appMenuPos?.y ?? 0}
        entries={appMenuEntries}
        compact
        onClose={() => setAppMenuPos(null)}
      />
    </header>
  );
}
