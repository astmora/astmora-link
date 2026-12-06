import { Suspense, lazy } from 'react';
import type {
  MobileFpsOption,
  MobileQualityPreset,
  MobileTabId,
} from '../MobileShell';
import type { useShadcnTheme } from '../ThemeCustomizer';
import type { AudioMode, DisplayFitMode } from '../../lib/consoleHelpers';
import { LazyPaneFallback } from './sharedUi';
import type { StreamPreferencesState } from './useStreamPreferences';
import {
  getNativeMobileBridge,
  hasAndroidNativeBridge,
  hasHarmonyNativeBridge,
  hasNativeViewerBridge,
  type AndroidHostStatus,
  type AssetSummary,
  type ServerHealth,
  type SystemViewId,
} from './types';

const MobileShell = lazy(() =>
  import('../MobileShell').then((m) => ({ default: m.MobileShell })),
);

interface MobileShellContainerProps {
  isLocalMobileMode: boolean;
  clientIsLocal: boolean;
  accessKey: string;
  localToken: string;
  desktopLocalToken: string;
  health: ServerHealth | null;
  localMode: string;
  localMobileNodeId: string;
  localMobileNodeCode: string;
  localMobileVip: string;
  localMobileVpnActive: boolean;
  localNodeRunning: boolean;
  mobileHasKey: boolean;
  androidHostStatus: AndroidHostStatus | null;
  loading: boolean;
  assets: AssetSummary[];
  groups?: import('../../lib/groupsApi').AssetGroupSummary[];
  groupFilter: string;
  onGroupFilterChange: (next: string) => void;
  activeTabId: string;
  activeTabTitle: string;
  mobileTab: MobileTabId;
  onMobileTabChange: (tab: MobileTabId) => void;
  qualityPreset: MobileQualityPreset;
  onQualityPresetChange: (preset: MobileQualityPreset) => void;
  targetFps: MobileFpsOption;
  onTargetFpsChange: (fps: MobileFpsOption) => void;
  autoResolution: boolean;
  onToggleAutoResolution: () => void;
  fitMode: DisplayFitMode;
  onFitModeChange: (mode: DisplayFitMode) => void;
  streamAudioMode: AudioMode;
  onToggleAudioMode: () => void;
  streamPrefs: StreamPreferencesState;
  theme: ReturnType<typeof useShadcnTheme>;
  mobileLoginServer: string;
  onMobileLoginServerChange: (v: string) => void;
  mobileLoginUser: string;
  onMobileLoginUserChange: (v: string) => void;
  mobileLoginPass: string;
  onMobileLoginPassChange: (v: string) => void;
  onMobileHasKeyChange: (v: boolean) => void;
  joinServer: string;
  onJoinServerChange: (v: string) => void;
  joinKey: string;
  onJoinKeyChange: (v: string) => void;
  joinName: string;
  onJoinNameChange: (v: string) => void;
  onLocalNodeRunningChange: (v: boolean) => void;
  isSelfLoopAsset: (a: AssetSummary) => boolean;
  hasBuiltinStream: (a: AssetSummary) => boolean;
  supportsRdp: (a: AssetSummary) => boolean;
  onConnectNativeViewer: (a: AssetSummary) => Promise<void>;
  onConnectNativeTrackpad?: (a: AssetSummary) => Promise<void>;
  onConnectWebControl: (a: AssetSummary) => void;
  onOpenAndroidApps: (a: AssetSummary) => void;
  onOpenRdp: (a: AssetSummary) => void;
  onOpenAssetDetail: (a: AssetSummary) => void;
  onOpenSystemView: (id: SystemViewId) => void;
  onBackToHome: () => void;
  onRefreshHealth: () => Promise<void> | void;
  onRefreshAssets: () => Promise<boolean> | void;
  onRefreshAndroidHostStatus: () => void;
  onCopyText: (id: string, value: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onLogout: () => void;
  pendingApprovalsCount?: number;
}

export function MobileShellContainer({
  isLocalMobileMode,
  clientIsLocal,
  accessKey,
  localToken,
  desktopLocalToken,
  health,
  localMode,
  localMobileNodeId,
  localMobileNodeCode,
  localMobileVip,
  localMobileVpnActive,
  localNodeRunning,
  mobileHasKey,
  androidHostStatus,
  loading,
  assets,
  groups = [],
  groupFilter,
  onGroupFilterChange,
  activeTabId,
  activeTabTitle,
  mobileTab,
  onMobileTabChange,
  qualityPreset,
  onQualityPresetChange,
  targetFps,
  onTargetFpsChange,
  autoResolution,
  onToggleAutoResolution,
  fitMode,
  onFitModeChange,
  streamAudioMode,
  onToggleAudioMode,
  streamPrefs,
  theme,
  mobileLoginServer,
  onMobileLoginServerChange,
  mobileLoginUser,
  onMobileLoginUserChange,
  mobileLoginPass,
  onMobileLoginPassChange,
  onMobileHasKeyChange,
  joinServer,
  onJoinServerChange,
  joinKey,
  onJoinKeyChange,
  joinName,
  onJoinNameChange,
  onLocalNodeRunningChange,
  isSelfLoopAsset,
  hasBuiltinStream,
  supportsRdp,
  onConnectNativeViewer,
  onConnectNativeTrackpad,
  onConnectWebControl,
  onOpenAndroidApps,
  onOpenRdp,
  onOpenAssetDetail,
  onOpenSystemView,
  onBackToHome,
  onRefreshHealth,
  onRefreshAssets,
  onRefreshAndroidHostStatus,
  onCopyText,
  onNotify,
  onLogout,
  pendingApprovalsCount = 0,
}: MobileShellContainerProps) {
  const nativeBridge = getNativeMobileBridge();
  const hasAndroidBridge = hasAndroidNativeBridge();
  const hasHarmonyBridge = hasHarmonyNativeBridge();
  const hasNativeViewer = hasNativeViewerBridge();
  const hasTunBridge = Boolean(nativeBridge && (nativeBridge.startTunWithConfig || nativeBridge.startTun));

  return (
    <Suspense fallback={<LazyPaneFallback />}>
      <MobileShell
        isLocalMobileMode={isLocalMobileMode}
        hasAndroidBridge={hasAndroidBridge}
        hasHarmonyBridge={hasHarmonyBridge}
        hasNativeViewerBridge={hasNativeViewer}
        hasTunBridge={hasTunBridge}
        clientIsLocal={clientIsLocal}
        accessKey={accessKey}
        localToken={isLocalMobileMode ? localToken : desktopLocalToken}
        relayAddrs={health?.relay_addrs || []}
        localMode={localMode}
        localMobileNodeId={localMobileNodeId}
        localMobileNodeCode={localMobileNodeCode}
        localMobileVip={localMobileVip}
        localMobileVpnActive={localMobileVpnActive}
        localNodeRunning={localNodeRunning}
        mobileHasKey={mobileHasKey}
        androidHostStatus={androidHostStatus}
        healthOk={Boolean(health?.ok)}
        domainId={health?.domain_id || 'personal.astmora.local'}
        loading={loading}
        assets={assets}
        groups={groups}
        groupFilter={groupFilter}
        onGroupFilterChange={onGroupFilterChange}
        activeTabId={activeTabId}
        activeTabTitle={activeTabTitle}
        mobileTab={mobileTab}
        onMobileTabChange={onMobileTabChange}
        qualityPreset={qualityPreset}
        onQualityPresetChange={onQualityPresetChange}
        targetFps={targetFps}
        onTargetFpsChange={onTargetFpsChange}
        autoResolution={autoResolution}
        onToggleAutoResolution={onToggleAutoResolution}
        fitMode={fitMode}
        onFitModeChange={onFitModeChange}
        streamAudioMode={streamAudioMode}
        onToggleAudioMode={onToggleAudioMode}
        streamPrefs={streamPrefs}
        themeMode={theme.mode}
        onThemeModeChange={theme.setMode}
        themeColor={theme.color}
        onThemeColorChange={theme.setColor}
        mobileLoginServer={mobileLoginServer}
        onMobileLoginServerChange={onMobileLoginServerChange}
        mobileLoginUser={mobileLoginUser}
        onMobileLoginUserChange={onMobileLoginUserChange}
        mobileLoginPass={mobileLoginPass}
        onMobileLoginPassChange={onMobileLoginPassChange}
        onMobileLoginSubmit={async (accessKeyOverride?: string) => {
          const rawKey = accessKeyOverride?.trim() || '';
          const payload = rawKey
            ? {
                server_url: mobileLoginServer.trim(),
                access_key: rawKey,
              }
            : {
                server_url: mobileLoginServer.trim(),
                username: mobileLoginUser.trim(),
                password: mobileLoginPass,
              };
          const resp = await fetch('/api/local/login', {
            method: 'POST',
            headers: {
              Authorization: `Bearer ${localToken}`,
              'Content-Type': 'application/json',
            },
            body: JSON.stringify(payload),
          });
          const data = await resp.json();
          if (!resp.ok || data.ok === false) {
            onNotify(data.error || '登录失败', 'error');
            return;
          }
          onMobileHasKeyChange(true);
          onMobileLoginPassChange('');
          onNotify('已连接主控台服务端');
          await onRefreshAssets();
        }}
        joinServer={joinServer}
        onJoinServerChange={onJoinServerChange}
        joinKey={joinKey}
        onJoinKeyChange={onJoinKeyChange}
        joinName={joinName}
        onJoinNameChange={onJoinNameChange}
        onMobileJoinSubmit={async () => {
          const resp = await fetch('/api/local/join', {
            method: 'POST',
            headers: {
              Authorization: `Bearer ${localToken}`,
              'Content-Type': 'application/json',
            },
            body: JSON.stringify({
              server_url: joinServer.trim(),
              join_key: joinKey.trim(),
              name: joinName.trim(),
            }),
          });
          const data = await resp.json();
          if (!resp.ok || data.ok === false) {
            onNotify(data.error || '入网失败', 'error');
            return;
          }
          onLocalNodeRunningChange(true);
          onNotify('本机已作为被控节点入网');
          await onRefreshAssets();
        }}
        isSelfLoopAsset={isSelfLoopAsset}
        hasBuiltinStream={hasBuiltinStream}
        supportsRdp={supportsRdp}
        onConnectNativeViewer={onConnectNativeViewer}
        onConnectNativeTrackpad={onConnectNativeTrackpad}
        onConnectWebControl={onConnectWebControl}
        onOpenAndroidApps={onOpenAndroidApps}
        onOpenRdp={onOpenRdp}
        onOpenAssetDetail={onOpenAssetDetail}
        onOpenSystemView={onOpenSystemView}
        onBackToHome={onBackToHome}
        onRefreshAll={() => {
          void onRefreshHealth();
          void onRefreshAssets();
          onRefreshAndroidHostStatus();
        }}
        onCopyText={onCopyText}
        onNotify={onNotify}
        onLogout={onLogout}
        pendingApprovalsCount={pendingApprovalsCount}
        onToggleTun={(currentlyActive, vip) => {
          const bridge = getNativeMobileBridge();
          if (currentlyActive) {
            bridge?.stopTun?.();
            onNotify('正在关闭本机 TUN 虚拟网卡…');
          } else {
            if (!vip) {
              onNotify('尚未获取到本机虚拟 IP，请先完成入网', 'error');
              return;
            }
            const startWithExitConfig = async () => {
              try {
                if (localToken) {
                  const res = await fetch('/api/local/exit', {
                    headers: { Authorization: `Bearer ${localToken}` },
                    cache: 'no-store',
                  });
                  if (res.ok) {
                    const data = await res.json();
                    const activeSubnets: { cidr: string; node_id: string }[] = Array.isArray(
                      data?.active_subnet_routes,
                    )
                      ? data.active_subnet_routes
                          .filter((r: { active?: boolean; cidr?: string; node_id?: string }) => r?.active && r?.cidr)
                          .map((r: { cidr: string; node_id: string }) => ({
                            cidr: r.cidr,
                            node_id: r.node_id,
                          }))
                      : [];
                    const acceptRoutes = data?.config?.accept_routes ?? true;
                    const wantsExit =
                      data?.ok &&
                      (data?.config?.mode === 'tun' || data?.config?.mode === 'both') &&
                      Boolean(data?.effective_exit_node_id);
                    if (bridge?.startTunWithConfig && (wantsExit || activeSubnets.length > 0)) {
                      bridge.startTunWithConfig(
                        JSON.stringify({
                          local_vip: vip,
                          exit_node: wantsExit ? data.effective_exit_node_id : '',
                          exit_name: wantsExit ? data.effective_exit_node_name || '' : '',
                          bypass_lan: data?.config?.bypass_lan ?? true,
                          bypass_china_ips: data?.config?.bypass_china_ips ?? true,
                          exclude_routes: wantsExit ? data?.config?.exclude_routes || [] : [],
                          exclude_apps: data?.config?.exclude_apps || [],
                          accept_routes: acceptRoutes,
                          subnet_routes: acceptRoutes ? activeSubnets : [],
                          subnet_cidrs: acceptRoutes ? activeSubnets.map((r) => r.cidr) : [],
                        }),
                      );
                      onNotify(
                        wantsExit
                          ? `正在开启 TUN (${vip} · 出口 ${data.effective_exit_node_name || data.effective_exit_node_id}${activeSubnets.length > 0 ? ` · ${activeSubnets.length} 条子网` : ''})…`
                          : `正在开启 TUN (${vip} · 已接入 ${activeSubnets.length} 条远端子网)…`,
                      );
                      return;
                    }
                  }
                }
              } catch {
                // Fallback to pure mesh TUN below
              }
              bridge?.startTun?.(vip, '');
              onNotify(`正在开启 TUN (${vip})…`);
            };
            void startWithExitConfig();
          }
          window.setTimeout(() => {
            onRefreshAndroidHostStatus();
            void onRefreshHealth();
          }, 900);
          window.setTimeout(() => {
            onRefreshAndroidHostStatus();
            void onRefreshHealth();
          }, 2400);
        }}
        onToggleScreenShare={(currentlySharing) => {
          if (currentlySharing) {
            window.MoraLinkAndroid?.stopScreenShare?.();
          } else {
            window.MoraLinkAndroid?.startScreenShare?.();
          }
          window.setTimeout(onRefreshAndroidHostStatus, 600);
        }}
        onBoostShellEngine={() => {
          try {
            const raw = window.MoraLinkAndroid?.boostShellEngine?.();
            if (!raw) {
              onNotify('当前版本不支持应用内唤醒特权引擎，请更新 APK', 'error');
              return;
            }
            const parsed = JSON.parse(raw) as {
              ok?: boolean;
              running?: boolean;
              permission_requested?: boolean;
              message?: string;
              error?: string;
            };
            if (parsed.ok || parsed.running) {
              onNotify(parsed.message || '免录屏特权引擎已启动');
            } else if (parsed.permission_requested) {
              onNotify(parsed.message || '请在 Shizuku 弹窗中点击允许');
            } else {
              onNotify(parsed.error || '未能启动特权引擎，请授权 Shizuku / Root 或连接 ADB', 'error');
            }
          } catch {
            onNotify('唤醒特权引擎调用失败', 'error');
          }
          window.setTimeout(onRefreshAndroidHostStatus, 700);
          window.setTimeout(onRefreshAndroidHostStatus, 2200);
        }}
        onUpdateAiPolicy={(allowAiAgent, agentVirtualOnly) => {
          try {
            const raw = window.MoraLinkAndroid?.setAiPolicy?.(allowAiAgent, agentVirtualOnly);
            if (raw) {
              const parsed = JSON.parse(raw) as { ok?: boolean; error?: string };
              if (parsed.ok === false) {
                onNotify(parsed.error || '更新 AI 操控策略失败', 'error');
              } else {
                onNotify(
                  allowAiAgent
                    ? agentVirtualOnly
                      ? '已开启 AI Agent 操控（仅限独立虚拟屏与小窗）'
                      : '已开启 AI Agent 操控（允许虚拟屏与物理主屏）'
                    : '已关闭 AI Agent 操控本机',
                );
              }
            }
          } catch {
            onNotify('更新 AI 操控策略失败', 'error');
          }
          window.setTimeout(onRefreshAndroidHostStatus, 200);
        }}
        onOpenAccessibilitySettings={() => window.MoraLinkAndroid?.openAccessibilitySettings?.()}
        onOpenOverlaySettings={() => window.MoraLinkAndroid?.openOverlaySettings?.()}
      />
    </Suspense>
  );
}
