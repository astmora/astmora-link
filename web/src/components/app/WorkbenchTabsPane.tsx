import { Suspense, lazy } from 'react';
import { ErrorBoundary } from '../ErrorBoundary';
import { DesktopAssetsWorkspace } from '../desktop/DesktopAssetsWorkspace';
import type { OpsCredentialView, PendingApprovalCard } from '../../lib/opsApi';
import type {
  AudioMode,
  StreamAssetTarget,
  VirtualDisplayMode,
} from '../../lib/consoleHelpers';
import { AssetOverviewPane } from './AssetOverviewPane';
import { AiCenterView, NetworkCenterView, SecurityCenterView } from './HubCenterViews';
import { LazyPaneFallback } from './sharedUi';
import type { useShadcnTheme } from '../ThemeCustomizer';
import type { StreamPreferencesState } from './useStreamPreferences';
import {
  assetEndpointSummary,
  formatNodeCode,
  hasHarmonyNativeBridge,
  supportsSshWorkbench,
  type ActiveTab,
  type AiSubTabId,
  type AndroidHostStatus,
  type AssetGroupSummary,
  type AssetOpsLaunchMode,
  type AssetOpsPaneMode,
  type AssetSummary,
  type DesktopNodeControlPayload,
  type KindFilterId,
  type LocalNodeStatus,
  type MintedKeyInfo,
  type NetworkSubTabId,
  type SecuritySubTabId,
  type ServerHealth,
  type SystemViewId,
} from './types';

const RemoteControl = lazy(() =>
  import('../RemoteControl').then((m) => ({ default: m.RemoteControl })),
);
const SshClusterWorkbench = lazy(() =>
  import('../SshClusterWorkbench').then((m) => ({ default: m.SshClusterWorkbench })),
);
const SshWorkbench = lazy(() =>
  import('../SshWorkbench').then((m) => ({ default: m.SshWorkbench })),
);
const MysqlWorkbench = lazy(() =>
  import('../MysqlWorkbench').then((m) => ({ default: m.MysqlWorkbench })),
);
const RedisWorkbench = lazy(() =>
  import('../RedisWorkbench').then((m) => ({ default: m.RedisWorkbench })),
);
const DockerWorkbench = lazy(() =>
  import('../DockerWorkbench').then((m) => ({ default: m.DockerWorkbench })),
);
const S3Workbench = lazy(() =>
  import('../S3Workbench').then((m) => ({ default: m.S3Workbench })),
);
const ElasticsearchWorkbench = lazy(() =>
  import('../ElasticsearchWorkbench').then((m) => ({ default: m.ElasticsearchWorkbench })),
);
const DesktopSettingsPanel = lazy(() =>
  import('../desktop/DesktopSettingsPanel').then((m) => ({ default: m.DesktopSettingsPanel })),
);

interface WorkbenchTabsPaneProps {
  tabs: ActiveTab[];
  activeTab: ActiveTab | undefined;
  inspectedAsset: AssetSummary | null;
  activeOpsPane: AssetOpsPaneMode;
  assets: AssetSummary[];
  groups: AssetGroupSummary[];
  groupFilter: string;
  onGroupFilterChange: (next: string) => void;
  onRefreshGroupsAndAssets: () => Promise<void> | void;
  welcomeVisibleAssets: AssetSummary[];
  sshAssets: AssetSummary[];
  mysqlAssets: AssetSummary[];
  vaultCredentials: OpsCredentialView[];
  kindFilter: KindFilterId;
  onKindFilterChange: (f: KindFilterId) => void;
  health: ServerHealth | null;
  effectiveServerUrl: string;
  accessKey: string;
  localToken: string;
  desktopLocalToken: string;
  isDesktopUnified: boolean;
  isServerConsole: boolean;
  serverConsoleUrl?: string;
  isLanRemoteMode: boolean;
  lanHostName: string;
  isLocalMobileMode: boolean;
  clientIsLocal: boolean;
  localAcpSupported: boolean;
  acpTargetMachineKey: string | null;
  darkTheme: boolean;
  theme: ReturnType<typeof useShadcnTheme>;
  localNodeStatus: LocalNodeStatus | null;
  localMobileNodeId: string;
  localMobileVip: string;
  localMobileVpnActive: boolean;
  androidHostStatus: AndroidHostStatus | null;
  desktopJoinName: string;
  onDesktopJoinNameChange: (v: string) => void;
  desktopJoinKey: string;
  onDesktopJoinKeyChange: (v: string) => void;
  desktopNodeBusy: boolean;
  onDesktopUnifiedJoin: () => void;
  onDesktopNodeControl: (payload: DesktopNodeControlPayload) => void;
  virtualDisplayMode: VirtualDisplayMode;
  onVirtualDisplayModeChange: (m: VirtualDisplayMode) => void;
  virtualDisplays: number;
  onVirtualDisplaysChange: (n: number) => void;
  autoResolution: boolean;
  onAutoResolutionChange: (v: boolean) => void;
  streamAudioMode: AudioMode;
  onStreamAudioModeChange: (m: AudioMode) => void;
  streamPrefs: StreamPreferencesState;
  preferWebControl: boolean;
  hasNativeStream: boolean;
  hasNativeRdp: boolean;
  launchingNativeId: string | null;
  copiedId: string | null;
  controlAssets: Record<string, boolean>;
  mountedOpsPanes: Record<string, AssetOpsLaunchMode[]>;
  mintedKey: MintedKeyInfo | null;
  onMintedKeyChange: (key: MintedKeyInfo | null) => void;
  effectiveAssetViewMode: (asset: AssetSummary) => AssetOpsPaneMode;
  isLanHostAsset: (asset: AssetSummary) => boolean;
  isSelfLoopAsset: (asset: AssetSummary) => boolean;
  hasBuiltinStream: (asset: AssetSummary) => boolean;
  isAndroidPhoneAsset: (asset: AssetSummary) => boolean;
  supportsRdp: (asset: AssetSummary) => boolean;
  buildStreamTarget: (asset: AssetSummary) => StreamAssetTarget;
  onOpenAssetTab: (asset: AssetSummary) => void;
  onOpenAssetOps: (asset: AssetSummary, mode: AssetOpsLaunchMode) => void;
  onBackToOverview: (assetId: string) => void;
  onCloseAssetControl: (assetId: string) => void;
  onOpenAssetControl: (asset: AssetSummary) => void;
  onOpenWebStream: (asset: AssetSummary, opts?: { newTab?: boolean }) => void;
  onOpenSmartWebControl: (asset: AssetSummary) => void;
  onLaunchNativeRemote: (asset: AssetSummary, mode: 'moralink' | 'rdp') => void;
  onOpenRdpModal: (asset: AssetSummary) => void;
  onOpenAndroidApps: (asset: AssetSummary) => void;
  onOpenAndroidNativeViewer: (asset: AssetSummary) => void;
  onOpenAndroidNativeTrackpad?: (asset: AssetSummary) => void;
  onOpenQuickAdd: (kind?: string, port?: string) => void;
  onOpenSshImport: () => void;
  onOpenLanWebModal: () => void;
  onOpenSystemTab: (id: SystemViewId) => void;
  onOpenServerConsole: (opts?: {
    tab?: SystemViewId;
    action?: 'add_asset' | 'ssh_import';
  }) => void;
  onOpenVault: () => void;
  onOpenAssetAcp: (asset: AssetSummary) => void;
  onClearAcpTargetMachine: () => void;
  onRefreshAssets: () => Promise<boolean> | void;
  onRefreshCredentials: () => void;
  onRefreshStatusAll: () => void;
  onLocalAcpCountChange: (count: number) => void;
  onFleetAcpCountChange?: (count: number) => void;
  onCopyText: (id: string, value: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  inspectorOpen?: boolean;
  onToggleInspector?: () => void;
  networkSubTab: NetworkSubTabId;
  onNetworkSubTabChange: (tab: NetworkSubTabId) => void;
  aiSubTab: AiSubTabId;
  onAiSubTabChange: (tab: AiSubTabId) => void;
  securitySubTab: SecuritySubTabId;
  onSecuritySubTabChange: (tab: SecuritySubTabId) => void;
  acpAvailableCount?: number;
  pendingApprovals?: PendingApprovalCard[];
}

export function WorkbenchTabsPane({
  tabs,
  activeTab,
  inspectedAsset,
  activeOpsPane,
  assets,
  groups,
  groupFilter,
  onGroupFilterChange,
  onRefreshGroupsAndAssets,
  welcomeVisibleAssets,
  sshAssets,
  mysqlAssets,
  vaultCredentials,
  kindFilter,
  onKindFilterChange,
  health,
  effectiveServerUrl,
  accessKey,
  localToken,
  desktopLocalToken,
  isDesktopUnified,
  isServerConsole,
  serverConsoleUrl,
  isLanRemoteMode,
  lanHostName,
  isLocalMobileMode,
  clientIsLocal,
  localAcpSupported,
  acpTargetMachineKey,
  darkTheme,
  theme,
  localNodeStatus,
  localMobileNodeId,
  localMobileVip,
  localMobileVpnActive,
  androidHostStatus,
  desktopJoinName,
  onDesktopJoinNameChange,
  desktopJoinKey,
  onDesktopJoinKeyChange,
  desktopNodeBusy,
  onDesktopUnifiedJoin,
  onDesktopNodeControl,
  virtualDisplayMode,
  onVirtualDisplayModeChange,
  virtualDisplays,
  onVirtualDisplaysChange,
  autoResolution,
  onAutoResolutionChange,
  streamAudioMode,
  onStreamAudioModeChange,
  streamPrefs,
  preferWebControl,
  hasNativeStream,
  hasNativeRdp,
  launchingNativeId,
  copiedId,
  controlAssets,
  mountedOpsPanes,
  mintedKey,
  onMintedKeyChange,
  effectiveAssetViewMode,
  isLanHostAsset,
  isSelfLoopAsset,
  hasBuiltinStream,
  isAndroidPhoneAsset,
  supportsRdp,
  buildStreamTarget,
  onOpenAssetTab,
  onOpenAssetOps,
  onBackToOverview,
  onCloseAssetControl,
  onOpenAssetControl,
  onOpenWebStream,
  onOpenSmartWebControl,
  onLaunchNativeRemote,
  onOpenRdpModal,
  onOpenAndroidApps,
  onOpenAndroidNativeViewer,
  onOpenAndroidNativeTrackpad,
  onOpenQuickAdd,
  inspectorOpen,
  onToggleInspector,
  onOpenSshImport,
  onOpenLanWebModal,
  onOpenSystemTab,
  onOpenServerConsole,
  onOpenVault,
  onOpenAssetAcp,
  onClearAcpTargetMachine,
  onRefreshAssets,
  onRefreshCredentials,
  onRefreshStatusAll,
  onLocalAcpCountChange,
  onFleetAcpCountChange,
  onCopyText,
  onNotify,
  networkSubTab,
  onNetworkSubTabChange,
  aiSubTab,
  onAiSubTabChange,
  securitySubTab,
  onSecuritySubTabChange,
  acpAvailableCount,
  pendingApprovals = [],
}: WorkbenchTabsPaneProps) {
  return (
    <>
      {/* ── VIEW 1: NATIVE DESKTOP MASTER-DETAIL ASSETS WORKSPACE (Keep-Alive) ────── */}
      {tabs.some((t) => t.id === 'welcome') && (
        <div className={activeTab?.id === 'welcome' ? 'h-full' : 'hidden'}>
          <DesktopAssetsWorkspace
            assets={assets}
            visibleAssets={welcomeVisibleAssets}
            groups={groups}
            groupFilter={groupFilter}
            onGroupFilterChange={onGroupFilterChange}
            onRefreshGroupsAndAssets={onRefreshGroupsAndAssets}
            kindFilter={kindFilter}
            onKindFilterChange={onKindFilterChange}
            health={health}
            effectiveServerUrl={effectiveServerUrl}
            accessKey={accessKey}
            isDesktopUnified={isDesktopUnified}
            isServerConsole={isServerConsole}
            serverConsoleUrl={serverConsoleUrl}
            localToken={desktopLocalToken}
            localNodeStatus={localNodeStatus}
            desktopJoinName={desktopJoinName}
            onDesktopJoinNameChange={onDesktopJoinNameChange}
            desktopJoinKey={desktopJoinKey}
            onDesktopJoinKeyChange={onDesktopJoinKeyChange}
            desktopNodeBusy={desktopNodeBusy}
            onDesktopUnifiedJoin={onDesktopUnifiedJoin}
            onDesktopNodeControl={onDesktopNodeControl}
            virtualDisplayMode={virtualDisplayMode}
            onVirtualDisplayModeChange={onVirtualDisplayModeChange}
            virtualDisplays={virtualDisplays}
            onVirtualDisplaysChange={onVirtualDisplaysChange}
            autoResolution={autoResolution}
            onAutoResolutionChange={onAutoResolutionChange}
            streamAudioMode={streamAudioMode}
            onStreamAudioModeChange={onStreamAudioModeChange}
            streamPrefs={streamPrefs}
            onNotify={onNotify}
            preferWebControl={preferWebControl}
            hasNativeStream={hasNativeStream}
            hasNativeRdp={hasNativeRdp}
            launchingNativeId={launchingNativeId}
            copiedId={copiedId}
            isLanRemote={isLanRemoteMode}
            isLanHostAsset={isLanHostAsset}
            isSelfLoopAsset={isSelfLoopAsset}
            hasBuiltinStream={hasBuiltinStream}
            isAndroidPhoneAsset={isAndroidPhoneAsset}
            supportsRdp={supportsRdp}
            supportsSshWorkbench={supportsSshWorkbench}
            assetEndpointSummary={assetEndpointSummary}
            formatNodeCode={formatNodeCode}
            buildStreamTarget={buildStreamTarget}
            onOpenAssetTab={onOpenAssetTab}
            onOpenAssetOps={onOpenAssetOps}
            onOpenAssetControl={onOpenAssetControl}
            onOpenWebStream={(a) => onOpenWebStream(a)}
            onOpenSmartWebControl={onOpenSmartWebControl}
            onLaunchNativeRemote={onLaunchNativeRemote}
            onOpenRdpModal={onOpenRdpModal}
            onOpenAndroidApps={onOpenAndroidApps}
            onOpenQuickAdd={onOpenQuickAdd}
            onOpenSshImport={onOpenSshImport}
            onOpenSystemTab={onOpenSystemTab}
            onOpenServerConsole={onOpenServerConsole}
            onOpenAssetAcp={onOpenAssetAcp}
            onCopyText={onCopyText}
            inspectorOpen={inspectorOpen}
            onToggleInspector={onToggleInspector}
            active={activeTab?.id === 'welcome'}
          />
        </div>
      )}

      {/* ── VIEW 2: ASSET REMOTE CONTROL (Keep-Alive across tab switches) ── */}
      {tabs.flatMap((t) => {
        if (t.type !== 'asset') return [];
        const tabAsset = assets.find((a) => a.id === t.assetId);
        if (!tabAsset || !controlAssets[tabAsset.id]) return [];
        const isVisible = activeTab?.id === t.id;
        return (
          <div key={`keepalive:remote:${tabAsset.id}`} className={isVisible ? 'h-full' : 'hidden'}>
            <ErrorBoundary compact title="远程点控模块异常">
              <Suspense fallback={<LazyPaneFallback />}>
                <RemoteControl
                  key={`remote:${tabAsset.id}`}
                  asset={tabAsset}
                  accessKey={accessKey}
                  localToken={localToken}
                  active={isVisible}
                  onClose={() => onCloseAssetControl(tabAsset.id)}
                />
              </Suspense>
            </ErrorBoundary>
          </div>
        );
      })}

      {/* Keep all open SSH / SQL / Redis / Docker / S3 / ES workbenches mounted for tab lifetime so switching to Overview or another tab never drops live connections */}
      {tabs.flatMap((t) => {
        if (t.type !== 'asset') return [];
        const tabAsset = assets.find((a) => a.id === t.assetId);
        if (!tabAsset) return [];
        const currentPane = effectiveAssetViewMode(tabAsset);
        const modes = new Set<AssetOpsLaunchMode>(mountedOpsPanes[tabAsset.id] ?? []);
        if (
          !controlAssets[tabAsset.id] &&
          (currentPane === 'ssh' ||
            currentPane === 'mysql' ||
            currentPane === 'redis' ||
            currentPane === 'docker' ||
            currentPane === 's3' ||
            currentPane === 'elasticsearch')
        ) {
          modes.add(currentPane);
        }
        if (modes.size === 0) return [];
        return Array.from(modes).map((pane) => {
          const isVisible =
            activeTab?.id === t.id && !controlAssets[tabAsset.id] && currentPane === pane;
          const paneErrTitle =
            pane === 'ssh'
              ? 'SSH 工作台异常'
              : pane === 'redis'
                ? 'Redis 工作台异常'
                : pane === 'docker'
                  ? 'Docker 工作台异常'
                  : pane === 's3'
                    ? 'S3 对象存储工作台异常'
                    : pane === 'elasticsearch'
                      ? 'Elasticsearch 工作台异常'
                      : 'SQL 数据库工作台异常';
          return (
            <div key={`keepalive:${pane}:${tabAsset.id}`} className={isVisible ? 'h-full' : 'hidden'}>
              <ErrorBoundary compact title={paneErrTitle}>
                <Suspense fallback={<LazyPaneFallback />}>
                  {pane === 'ssh' ? (
                    <SshWorkbench
                      key={`ssh:${tabAsset.id}`}
                      asset={tabAsset}
                      allSshAssets={sshAssets}
                      accessKey={accessKey}
                      dark={darkTheme}
                      active={isVisible}
                      onNotify={onNotify}
                      onOpenCluster={isServerConsole ? undefined : () => onOpenSystemTab('cluster')}
                      onOpenVault={isServerConsole ? undefined : onOpenVault}
                      onBackToOverview={() => onBackToOverview(tabAsset.id)}
                    />
                  ) : pane === 'redis' ? (
                    <RedisWorkbench
                      key={`redis:${tabAsset.id}`}
                      asset={tabAsset}
                      accessKey={accessKey}
                      onNotify={onNotify}
                      onOpenVault={onOpenVault}
                      onBackToOverview={() => onBackToOverview(tabAsset.id)}
                    />
                  ) : pane === 'docker' ? (
                    <DockerWorkbench
                      key={`docker:${tabAsset.id}`}
                      asset={tabAsset}
                      allSshAssets={sshAssets}
                      accessKey={accessKey}
                      onNotify={onNotify}
                      onBackToOverview={() => onBackToOverview(tabAsset.id)}
                    />
                  ) : pane === 's3' ? (
                    <S3Workbench
                      key={`s3:${tabAsset.id}`}
                      asset={tabAsset}
                      accessKey={accessKey}
                      onNotify={onNotify}
                      onOpenVault={onOpenVault}
                      onBackToOverview={() => onBackToOverview(tabAsset.id)}
                    />
                  ) : pane === 'elasticsearch' ? (
                    <ElasticsearchWorkbench
                      key={`elasticsearch:${tabAsset.id}`}
                      asset={tabAsset}
                      accessKey={accessKey}
                      onNotify={onNotify}
                      onOpenVault={onOpenVault}
                      onBackToOverview={() => onBackToOverview(tabAsset.id)}
                    />
                  ) : (
                    <MysqlWorkbench
                      key={`mysql:${tabAsset.id}`}
                      asset={tabAsset}
                      allMysqlAssets={mysqlAssets}
                      accessKey={accessKey}
                      onNotify={onNotify}
                      onOpenVault={onOpenVault}
                      onBackToOverview={() => onBackToOverview(tabAsset.id)}
                    />
                  )}
                </Suspense>
              </ErrorBoundary>
            </div>
          );
        });
      })}

      {/* ── VIEW 2.5: ASSET OVERVIEW / INSPECTOR PANE ─────────────────── */}
      {activeTab?.type === 'asset' &&
        inspectedAsset &&
        !controlAssets[inspectedAsset.id] &&
        activeOpsPane === 'overview' && (
          <AssetOverviewPane
            asset={inspectedAsset}
            groups={groups}
            backgroundOpsModes={mountedOpsPanes[inspectedAsset.id]}
            accessKey={accessKey}
            onRefreshGroupsAndAssets={onRefreshGroupsAndAssets}
            onSelectGroupFilter={(gid) => {
              onGroupFilterChange(gid);
              onOpenSystemTab('welcome');
            }}
            isServerConsole={isServerConsole}
            isLocalMobileMode={isLocalMobileMode}
            readOnlyGroups={isLocalMobileMode || health?.domain_id === 'lan.local'}
            preferWebControl={preferWebControl}
            hasNativeStream={hasNativeStream}
            launchingNativeId={launchingNativeId}
            copiedId={copiedId}
            virtualDisplayMode={virtualDisplayMode}
            virtualDisplays={virtualDisplays}
            autoResolution={autoResolution}
            streamAudioMode={streamAudioMode}
            streamPrefs={streamPrefs}
            onNotify={onNotify}
            isSelfLoopAsset={isSelfLoopAsset}
            hasBuiltinStream={hasBuiltinStream}
            supportsRdp={supportsRdp}
            isAndroidPhoneAsset={isAndroidPhoneAsset}
            onOpenAssetOps={onOpenAssetOps}
            onLaunchNativeRemote={onLaunchNativeRemote}
            onOpenRdpModal={onOpenRdpModal}
            onOpenAndroidApps={onOpenAndroidApps}
            onOpenAndroidNativeViewer={onOpenAndroidNativeViewer}
            onOpenAndroidNativeTrackpad={onOpenAndroidNativeTrackpad}
            onOpenWebStream={onOpenWebStream}
            onOpenAssetControl={onOpenAssetControl}
            onOpenAssetAcp={onOpenAssetAcp}
            onVirtualDisplayModeChange={onVirtualDisplayModeChange}
            onVirtualDisplaysChange={onVirtualDisplaysChange}
            onAutoResolutionChange={onAutoResolutionChange}
            onStreamAudioModeChange={onStreamAudioModeChange}
            onCopyText={onCopyText}
          />
        )}

      {/* ── VIEW 3: NETWORK CENTER (Keep-Alive while tab open so Netcap WS & state survive) */}
      {tabs.some((t) => t.id === 'network') && (
        <div className={activeTab?.id === 'network' ? 'h-full' : 'hidden'}>
          <NetworkCenterView
            active={activeTab?.id === 'network'}
            subTab={networkSubTab}
            onSubTabChange={onNetworkSubTabChange}
            isServerConsole={isServerConsole}
            isDesktopUnified={isDesktopUnified}
            clientIsLocal={clientIsLocal}
            isLanRemoteMode={isLanRemoteMode}
            isLocalMobileMode={isLocalMobileMode}
            accessKey={accessKey}
            localToken={localToken}
            desktopLocalToken={desktopLocalToken}
            health={health}
            assets={assets}
            groups={groups}
            localNodeStatus={localNodeStatus}
            localMobileNodeId={localMobileNodeId}
            localMobileVip={localMobileVip}
            localMobileVpnActive={localMobileVpnActive}
            androidHostStatus={androidHostStatus}
            desktopNodeBusy={desktopNodeBusy}
            hasHarmonyBridge={hasHarmonyNativeBridge()}
            onDesktopNodeControl={onDesktopNodeControl}
            onOpenLanWebModal={onOpenLanWebModal}
            onRefreshGroupsAndAssets={onRefreshGroupsAndAssets}
            onRefreshStatusAll={onRefreshStatusAll}
            onOpenAssetTab={onOpenAssetTab}
            onNotify={onNotify}
          />
        </div>
      )}

      {/* ── VIEW 4: AI CENTER (ACP + AI Skill, Keep-Alive while tab open) ── */}
      {tabs.some((t) => t.id === 'ai') && (
        <div className={activeTab?.id === 'ai' ? 'h-full' : 'hidden'}>
          <AiCenterView
            subTab={aiSubTab}
            onSubTabChange={onAiSubTabChange}
            localAcpSupported={localAcpSupported}
            accessKey={accessKey}
            localToken={localToken}
            desktopLocalToken={desktopLocalToken}
            clientIsLocal={clientIsLocal}
            isLanRemoteMode={isLanRemoteMode}
            isLocalMobileMode={isLocalMobileMode}
            lanHostName={lanHostName}
            localNodeStatus={localNodeStatus}
            assets={assets}
            acpTargetMachineKey={acpTargetMachineKey}
            acpAvailableCount={acpAvailableCount}
            onClearAcpTargetMachine={onClearAcpTargetMachine}
            onRefreshAssets={onRefreshAssets}
            onLocalAcpCountChange={onLocalAcpCountChange}
            onFleetAcpCountChange={onFleetAcpCountChange}
            onNotify={onNotify}
          />
        </div>
      )}

      {/* ── VIEW 4.5: SSH CLUSTER WORKBENCH (Keep-Alive while tab open) ── */}
      {tabs.some((t) => t.id === 'cluster') && (
        <div className={activeTab?.id === 'cluster' ? 'h-full' : 'hidden'}>
          <ErrorBoundary compact title="SSH 集群工作台异常">
            <Suspense fallback={<LazyPaneFallback />}>
              <SshClusterWorkbench
                sshAssets={sshAssets}
                allAssets={assets}
                groups={groups}
                accessKey={accessKey}
                onNotify={onNotify}
              />
            </Suspense>
          </ErrorBoundary>
        </div>
      )}

      {/* ── VIEW 5: SECURITY & CREDENTIALS CENTER (Keep-Alive while tab open) */}
      {tabs.some((t) => t.id === 'security') && (
        <div className={activeTab?.id === 'security' ? 'h-full' : 'hidden'}>
          <SecurityCenterView
            subTab={securitySubTab}
            onSubTabChange={onSecuritySubTabChange}
            accessKey={accessKey}
            effectiveServerUrl={effectiveServerUrl}
            assets={assets}
            groups={groups}
            vaultCredentials={vaultCredentials}
            mintedKey={mintedKey}
            copiedId={copiedId}
            pendingApprovals={pendingApprovals}
            onMintedKeyChange={onMintedKeyChange}
            onCredentialsChanged={onRefreshCredentials}
            onCopyText={onCopyText}
            onNotify={onNotify}
          />
        </div>
      )}

      {/* ── VIEW 6: DESKTOP SETTINGS (Keep-Alive while tab open) ─────────────────────────────────── */}
      {tabs.some((t) => t.id === 'settings') && (
        <div className={activeTab?.id === 'settings' ? 'min-h-full' : 'hidden'}>
          <Suspense fallback={<LazyPaneFallback />}>
            <DesktopSettingsPanel
              clientIsLocal={clientIsLocal}
              isDesktopUnified={isDesktopUnified}
              isLanRemote={isLanRemoteMode}
              isServerConsole={isServerConsole}
              health={health}
              effectiveServerUrl={effectiveServerUrl}
              serverConsoleUrl={serverConsoleUrl}
              localToken={desktopLocalToken || localToken}
              localNodeStatus={localNodeStatus}
              desktopNodeBusy={desktopNodeBusy}
              onDesktopUnifiedJoin={onDesktopUnifiedJoin}
              onDesktopNodeControl={onDesktopNodeControl}
              onOpenLanWebModal={onOpenLanWebModal}
              onOpenSystemTab={onOpenSystemTab}
              onOpenServerConsole={onOpenServerConsole}
              onRefreshStatusAll={onRefreshStatusAll}
              streamPrefs={streamPrefs}
              virtualDisplayMode={virtualDisplayMode}
              onVirtualDisplayModeChange={onVirtualDisplayModeChange}
              streamAudioMode={streamAudioMode}
              onStreamAudioModeChange={onStreamAudioModeChange}
              theme={theme}
              onNotify={onNotify}
            />
          </Suspense>
        </div>
      )}
    </>
  );
}
