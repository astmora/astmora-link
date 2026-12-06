import { Suspense, lazy, useEffect, useState, type ReactNode } from 'react';
import {
  ArrowLeftRight,
  Bot,
  Globe,
  KeyRound,
  Lock,
  Network,
  Radar,
  Shield,
  Wifi,
  Zap,
  type LucideIcon,
} from 'lucide-react';
import type { OpsCredentialView, PendingApprovalCard } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { ErrorBoundary } from '../ErrorBoundary';
import { KeysOnboardingView, TopologyGroupsView } from './KeysAndTopologyViews';
import { LazyPaneFallback } from './sharedUi';
import type {
  AiSubTabId,
  AndroidHostStatus,
  AssetGroupSummary,
  AssetSummary,
  DesktopNodeControlPayload,
  LocalNodeStatus,
  MintedKeyInfo,
  NetworkSubTabId,
  SecuritySubTabId,
  ServerHealth,
} from './types';

const ExitNetworkPanel = lazy(() =>
  import('../ExitNetworkPanel').then((m) => ({ default: m.ExitNetworkPanel })),
);
const PortForwardsPanel = lazy(() =>
  import('../PortForwardsPanel').then((m) => ({ default: m.PortForwardsPanel })),
);
const GatewayPanel = lazy(() =>
  import('../GatewayPanel').then((m) => ({ default: m.GatewayPanel })),
);
const NetcapPanel = lazy(() =>
  import('../NetcapPanel').then((m) => ({ default: m.NetcapPanel })),
);
const AcpManagePanel = lazy(() =>
  import('../AcpManagePanel').then((m) => ({ default: m.AcpManagePanel })),
);
const AgentSkillPanel = lazy(() =>
  import('../AgentSkillPanel').then((m) => ({ default: m.AgentSkillPanel })),
);
const CredentialVault = lazy(() =>
  import('../CredentialVault').then((m) => ({ default: m.CredentialVault })),
);
const OpsPolicyAuditPanel = lazy(() =>
  import('../OpsPolicyAuditPanel').then((m) => ({ default: m.OpsPolicyAuditPanel })),
);

interface HubTabItem<T extends string> {
  id: T;
  label: string;
  icon: LucideIcon;
  badge?: string;
  dot?: 'green' | 'amber';
}

interface HubSubTabBarProps<T extends string> {
  tabs: HubTabItem<T>[];
  activeId: T;
  onSelect: (id: T) => void;
  ariaLabel: string;
  rightContent?: ReactNode;
}

function HubSubTabBar<T extends string>({
  tabs,
  activeId,
  onSelect,
  ariaLabel,
  rightContent,
}: HubSubTabBarProps<T>) {
  return (
    <div
      role="tablist"
      aria-label={ariaLabel}
      className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border/75 bg-chrome/45 px-4"
    >
      <div className="no-scrollbar flex h-full min-w-0 items-center gap-1 overflow-x-auto">
        {tabs.map((tab) => {
          const Icon = tab.icon;
          const active = tab.id === activeId;
          return (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={active}
              onClick={() => onSelect(tab.id)}
              className={cn(
                'relative flex h-full shrink-0 items-center gap-1.5 px-2.5 text-xs transition-colors',
                active
                  ? 'font-medium text-foreground'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              {active && <span className="absolute inset-x-1.5 bottom-0 h-[2px] bg-primary" />}
              <Icon
                className={cn(
                  'h-3.5 w-3.5 shrink-0',
                  active ? 'text-primary' : 'text-muted-foreground/80',
                )}
              />
              <span>{tab.label}</span>
              {tab.dot === 'green' && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-500" />
              )}
              {tab.dot === 'amber' && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500" />
              )}
              {tab.badge && (
                <span className="rounded bg-muted px-1 py-0.5 font-mono text-[10px] leading-none tabular-nums text-muted-foreground">
                  {tab.badge}
                </span>
              )}
            </button>
          );
        })}
      </div>
      {rightContent && <div className="flex shrink-0 items-center gap-2">{rightContent}</div>}
    </div>
  );
}

interface NetworkCenterViewProps {
  active?: boolean;
  subTab: NetworkSubTabId;
  onSubTabChange: (tab: NetworkSubTabId) => void;
  isServerConsole: boolean;
  isDesktopUnified: boolean;
  clientIsLocal: boolean;
  isLanRemoteMode?: boolean;
  isLocalMobileMode: boolean;
  accessKey: string;
  localToken: string;
  desktopLocalToken: string;
  health: ServerHealth | null;
  assets: AssetSummary[];
  groups: AssetGroupSummary[];
  localNodeStatus: LocalNodeStatus | null;
  localMobileNodeId: string;
  localMobileVip: string;
  localMobileVpnActive: boolean;
  androidHostStatus: AndroidHostStatus | null;
  desktopNodeBusy: boolean;
  hasHarmonyBridge: boolean;
  onDesktopNodeControl: (payload: DesktopNodeControlPayload) => void;
  onOpenLanWebModal: () => void;
  onRefreshGroupsAndAssets: () => Promise<void> | void;
  onRefreshStatusAll: () => void;
  onOpenAssetTab: (asset: AssetSummary) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function NetworkCenterView({
  active = true,
  subTab,
  onSubTabChange,
  isServerConsole,
  isDesktopUnified,
  clientIsLocal,
  isLanRemoteMode = false,
  isLocalMobileMode,
  accessKey,
  localToken,
  desktopLocalToken,
  health,
  assets,
  groups,
  localNodeStatus,
  localMobileNodeId,
  localMobileVip,
  localMobileVpnActive,
  androidHostStatus,
  desktopNodeBusy,
  hasHarmonyBridge,
  onDesktopNodeControl,
  onOpenLanWebModal,
  onRefreshGroupsAndAssets,
  onRefreshStatusAll,
  onOpenAssetTab,
  onNotify,
}: NetworkCenterViewProps) {
  const effectiveSubTab: NetworkSubTabId =
    isServerConsole && subTab !== 'gateway' && subTab !== 'topology' ? 'gateway' : subTab;
  const [mountedSubTabs, setMountedSubTabs] = useState<Set<NetworkSubTabId>>(
    () => new Set([effectiveSubTab]),
  );
  useEffect(() => {
    setMountedSubTabs((prev) => {
      if (prev.has(effectiveSubTab)) return prev;
      const next = new Set(prev);
      next.add(effectiveSubTab);
      return next;
    });
  }, [effectiveSubTab]);

  const activeVip =
    localMobileVip || androidHostStatus?.tun_vip || localNodeStatus?.self_virtual_ip || null;
  const tunOrExitActive = Boolean(
    localNodeStatus?.tun_enabled ||
      localNodeStatus?.exit_tun_active ||
      localNodeStatus?.exit_proxy_active ||
      localNodeStatus?.exit_advertise ||
      androidHostStatus?.tun_active ||
      localMobileVpnActive,
  );

  const tabs: HubTabItem<NetworkSubTabId>[] = isServerConsole
    ? [
        { id: 'gateway', label: '轻网关', icon: Zap, dot: 'green' },
        { id: 'topology', label: '网络拓扑', icon: Network },
      ]
    : [
        {
          id: 'exit',
          label: '组网与出口',
          icon: Globe,
          dot: tunOrExitActive ? 'green' : undefined,
        },
        { id: 'topology', label: '网络拓扑', icon: Network },
        { id: 'forwards', label: '端口映射', icon: ArrowLeftRight },
        { id: 'gateway', label: '轻网关', icon: Zap },
        { id: 'capture', label: '网络抓包', icon: Radar },
      ];

  const rightContent = (
    <>
      {!isServerConsole && (activeVip || localNodeStatus?.exit_active_node_name) && (
        <span className="hidden items-center gap-1.5 rounded-md border border-border/70 bg-background/70 px-2 py-1 font-mono text-[10.5px] text-muted-foreground sm:inline-flex">
          <span
            className={cn(
              'h-1.5 w-1.5 rounded-full',
              tunOrExitActive ? 'bg-emerald-500' : 'bg-muted-foreground/50',
            )}
          />
          {activeVip && <span>{activeVip}</span>}
          {localNodeStatus?.exit_active_node_name && (
            <span className="text-foreground">· 出口 {localNodeStatus.exit_active_node_name}</span>
          )}
        </span>
      )}
      {isDesktopUnified && (
        <button
          type="button"
          onClick={onOpenLanWebModal}
          className={cn(
            'inline-flex h-7 items-center gap-1.5 rounded-md border px-2 font-mono text-[11px] transition-colors',
            localNodeStatus?.lan_web?.running
              ? 'border-emerald-500/40 bg-emerald-500/[0.12] text-emerald-600 hover:bg-emerald-500/20 dark:text-emerald-400'
              : 'border-border/70 bg-background/70 text-muted-foreground hover:bg-accent hover:text-foreground',
          )}
          title="配置局域网 Web 访问开关与密码"
        >
          <Wifi className="h-3 w-3 shrink-0" />
          <span>
            {localNodeStatus?.lan_web?.running
              ? `LAN :${localNodeStatus.lan_web.port}`
              : '局域网 Web'}
          </span>
        </button>
      )}
    </>
  );

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      <HubSubTabBar
        tabs={tabs}
        activeId={effectiveSubTab}
        onSelect={onSubTabChange}
        ariaLabel="网络中心功能切换"
        rightContent={rightContent}
      />
      <div className="min-h-0 flex-1 overflow-y-auto">
        {mountedSubTabs.has('exit') && (
          <div className={effectiveSubTab === 'exit' ? '' : 'hidden'}>
            <ErrorBoundary compact title="组网与出口面板异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <ExitNetworkPanel
                  clientIsLocal={clientIsLocal || isLocalMobileMode}
                  localToken={isLocalMobileMode ? localToken : desktopLocalToken}
                  active={active && effectiveSubTab === 'exit'}
                  isAndroid={
                    typeof window !== 'undefined' &&
                    Boolean(window.MoraLinkAndroid || window.MoraLinkHarmony)
                  }
                  isHarmony={hasHarmonyBridge}
                  androidVpnActive={Boolean(androidHostStatus?.tun_active || localMobileVpnActive)}
                  androidTunExitNode={androidHostStatus?.tun_exit_node || ''}
                  androidTunError={androidHostStatus?.tun_error || ''}
                  selfVirtualIp={activeVip}
                  tunRequested={localNodeStatus?.tun_requested}
                  tunError={localNodeStatus?.tun_error}
                  nodeBusy={desktopNodeBusy}
                  onToggleTun={
                    isDesktopUnified
                      ? (enabled) => onDesktopNodeControl({ action: 'set_tun', enabled })
                      : undefined
                  }
                  onStatusChanged={onRefreshStatusAll}
                  onNotify={onNotify}
                />
              </Suspense>
            </ErrorBoundary>
          </div>
        )}

        {mountedSubTabs.has('topology') && (
          <div className={effectiveSubTab === 'topology' ? '' : 'hidden'}>
            <TopologyGroupsView
              accessKey={accessKey}
              localToken={isLocalMobileMode ? localToken : desktopLocalToken}
              isLocalMobileMode={isLocalMobileMode}
              clientIsLocal={clientIsLocal || isLocalMobileMode}
              selfNodeId={localMobileNodeId || localNodeStatus?.self_node_id || ''}
              domainId={health?.domain_id || 'personal.astmora.local'}
              relayAddrs={health?.relay_addrs || []}
              assets={assets}
              groups={groups}
              onRefreshGroupsAndAssets={onRefreshGroupsAndAssets}
              onOpenAssetTab={onOpenAssetTab}
              onNotify={onNotify}
            />
          </div>
        )}

        {mountedSubTabs.has('forwards') && (
          <div className={effectiveSubTab === 'forwards' ? '' : 'hidden'}>
            <ErrorBoundary compact title="端口映射面板异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <PortForwardsPanel
                  assets={assets}
                  clientIsLocal={clientIsLocal}
                  localToken={desktopLocalToken}
                  active={active && effectiveSubTab === 'forwards'}
                  selfNodeId={localNodeStatus?.self_node_id}
                  proxyAddr={localNodeStatus?.proxy_addr}
                  onNotify={onNotify}
                />
              </Suspense>
            </ErrorBoundary>
          </div>
        )}

        {mountedSubTabs.has('gateway') && (
          <div className={effectiveSubTab === 'gateway' ? 'h-full' : 'hidden'}>
            <ErrorBoundary compact title="轻网关面板异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <GatewayPanel accessKey={accessKey} assets={assets} onNotify={onNotify} />
              </Suspense>
            </ErrorBoundary>
          </div>
        )}

        {mountedSubTabs.has('capture') && (
          <div className={effectiveSubTab === 'capture' ? 'h-full' : 'hidden'}>
            <ErrorBoundary compact title="网络抓包面板异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <NetcapPanel
                  clientIsLocal={clientIsLocal || isLocalMobileMode}
                  isLanRemoteMode={isLanRemoteMode}
                  localToken={isLocalMobileMode ? localToken : desktopLocalToken}
                  active={active && effectiveSubTab === 'capture'}
                  accessKey={accessKey}
                  assets={assets}
                  selfNodeId={localMobileNodeId || localNodeStatus?.self_node_id || ''}
                  androidHostStatus={androidHostStatus}
                  onRefreshHostStatus={onRefreshStatusAll}
                  onNotify={onNotify}
                />
              </Suspense>
            </ErrorBoundary>
          </div>
        )}
      </div>
    </div>
  );
}

interface AiCenterViewProps {
  subTab: AiSubTabId;
  onSubTabChange: (tab: AiSubTabId) => void;
  localAcpSupported: boolean;
  accessKey: string;
  localToken: string;
  desktopLocalToken: string;
  clientIsLocal: boolean;
  isLanRemoteMode: boolean;
  isLocalMobileMode: boolean;
  lanHostName: string;
  localNodeStatus: LocalNodeStatus | null;
  assets: AssetSummary[];
  acpTargetMachineKey: string | null;
  acpAvailableCount?: number;
  onClearAcpTargetMachine: () => void;
  onRefreshAssets: () => Promise<boolean> | void;
  onLocalAcpCountChange: (count: number) => void;
  onFleetAcpCountChange?: (count: number) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function AiCenterView({
  subTab,
  onSubTabChange,
  localAcpSupported,
  accessKey,
  localToken,
  desktopLocalToken,
  clientIsLocal,
  isLanRemoteMode,
  isLocalMobileMode,
  lanHostName,
  localNodeStatus,
  assets,
  acpTargetMachineKey,
  acpAvailableCount,
  onClearAcpTargetMachine,
  onRefreshAssets,
  onLocalAcpCountChange,
  onFleetAcpCountChange,
  onNotify,
}: AiCenterViewProps) {
  const count = acpAvailableCount ?? localNodeStatus?.acp_available_count ?? 0;
  const [mountedSkills, setMountedSkills] = useState(() => subTab === 'skills');
  useEffect(() => {
    if (subTab === 'skills') setMountedSkills(true);
  }, [subTab]);
  const tabs: HubTabItem<AiSubTabId>[] = [
    {
      id: 'acp',
      label: 'ACP 管理',
      icon: Radar,
      badge: count > 0 ? String(count) : undefined,
      dot: count > 0 ? 'green' : undefined,
    },
    { id: 'skills', label: 'AI Skill 与动作', icon: Bot },
  ];

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      <HubSubTabBar
        tabs={tabs}
        activeId={subTab}
        onSelect={onSubTabChange}
        ariaLabel="AI 中心功能切换"
      />
      {/* Keep AcpManagePanel mounted across sub-tab switches so active ACP chat state survives */}
      <div className={subTab === 'acp' ? 'min-h-0 flex-1 overflow-hidden' : 'hidden'}>
        <ErrorBoundary compact title="ACP 管理面板异常">
          <Suspense fallback={<LazyPaneFallback />}>
            <AcpManagePanel
              localAcpSupported={localAcpSupported}
              accessKey={accessKey}
              localToken={desktopLocalToken}
              isLanRemote={isLanRemoteMode}
              isLocalMobileMode={isLocalMobileMode}
              lanHostName={lanHostName}
              localNodeStatus={localNodeStatus}
              assets={assets}
              initialMachineKey={acpTargetMachineKey}
              onClearInitialMachine={onClearAcpTargetMachine}
              onRefreshAssets={onRefreshAssets}
              onOpenSkillPanel={() => onSubTabChange('skills')}
              onNotify={onNotify}
              onLocalAcpCountChange={onLocalAcpCountChange}
              onFleetAcpCountChange={onFleetAcpCountChange}
            />
          </Suspense>
        </ErrorBoundary>
      </div>
      {mountedSkills && (
        <div className={subTab === 'skills' ? 'min-h-0 flex-1 overflow-y-auto' : 'hidden'}>
          <ErrorBoundary compact title="AI Skill 面板异常">
            <Suspense fallback={<LazyPaneFallback />}>
              <AgentSkillPanel
                accessKey={accessKey}
                clientIsLocal={clientIsLocal}
                localToken={desktopLocalToken || localToken}
                assets={assets}
                onNotify={onNotify}
              />
            </Suspense>
          </ErrorBoundary>
        </div>
      )}
    </div>
  );
}

interface SecurityCenterViewProps {
  subTab: SecuritySubTabId;
  onSubTabChange: (tab: SecuritySubTabId) => void;
  accessKey: string;
  effectiveServerUrl: string;
  assets: AssetSummary[];
  groups: AssetGroupSummary[];
  vaultCredentials: OpsCredentialView[];
  mintedKey: MintedKeyInfo | null;
  copiedId: string | null;
  pendingApprovals?: PendingApprovalCard[];
  onMintedKeyChange: (key: MintedKeyInfo | null) => void;
  onCredentialsChanged: () => void;
  onCopyText: (id: string, value: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function SecurityCenterView({
  subTab,
  onSubTabChange,
  accessKey,
  effectiveServerUrl,
  assets,
  groups,
  vaultCredentials,
  mintedKey,
  copiedId,
  pendingApprovals = [],
  onMintedKeyChange,
  onCredentialsChanged,
  onCopyText,
  onNotify,
}: SecurityCenterViewProps) {
  const [mountedSubTabs, setMountedSubTabs] = useState<Set<SecuritySubTabId>>(
    () => new Set([subTab]),
  );
  useEffect(() => {
    setMountedSubTabs((prev) => {
      if (prev.has(subTab)) return prev;
      const next = new Set(prev);
      next.add(subTab);
      return next;
    });
  }, [subTab]);
  const tabs: HubTabItem<SecuritySubTabId>[] = [
    {
      id: 'credentials',
      label: '凭据库',
      icon: Lock,
      badge: vaultCredentials.length > 0 ? String(vaultCredentials.length) : undefined,
    },
    { id: 'keys', label: '入网访问码', icon: KeyRound },
    {
      id: 'audit',
      label: '策略与审计',
      icon: Shield,
      dot: pendingApprovals.length > 0 ? 'amber' : undefined,
      badge: pendingApprovals.length > 0 ? `待审 ${pendingApprovals.length}` : undefined,
    },
  ];

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      <HubSubTabBar
        tabs={tabs}
        activeId={subTab}
        onSelect={onSubTabChange}
        ariaLabel="安全与凭据功能切换"
      />
      <div className="min-h-0 flex-1 overflow-y-auto">
        {mountedSubTabs.has('credentials') && (
          <div className={subTab === 'credentials' ? '' : 'hidden'}>
            <ErrorBoundary compact title="凭据库面板异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <CredentialVault
                  accessKey={accessKey}
                  credentials={vaultCredentials}
                  onCredentialsChanged={onCredentialsChanged}
                  onNotify={onNotify}
                />
              </Suspense>
            </ErrorBoundary>
          </div>
        )}

        {mountedSubTabs.has('keys') && (
          <div className={subTab === 'keys' ? '' : 'hidden'}>
            <KeysOnboardingView
              accessKey={accessKey}
              effectiveServerUrl={effectiveServerUrl}
              mintedKey={mintedKey}
              copiedId={copiedId}
              onMintedKeyChange={onMintedKeyChange}
              onCopyText={onCopyText}
              onNotify={onNotify}
            />
          </div>
        )}

        {mountedSubTabs.has('audit') && (
          <div className={subTab === 'audit' ? '' : 'hidden'}>
            <ErrorBoundary compact title="策略与审计面板异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <OpsPolicyAuditPanel
                  accessKey={accessKey}
                  assets={assets}
                  groups={groups}
                  pendingApprovals={pendingApprovals}
                  onNotify={onNotify}
                />
              </Suspense>
            </ErrorBoundary>
          </div>
        )}
      </div>
    </div>
  );
}
