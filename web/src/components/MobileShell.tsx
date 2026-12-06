import { useEffect, useMemo, useState, type ReactNode } from 'react';
import {
  Activity,
  ArrowLeft,
  ArrowLeftRight,
  Bot,
  Boxes,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Cpu,
  Database,
  Download,
  Globe,
  Hash,
  Keyboard,
  KeyRound,
  Laptop,
  Layers,
  LayoutGrid,
  Loader2,
  Lock,
  LogOut,
  Monitor,
  MonitorPlay,
  Moon,
  Network,
  Radar,
  RefreshCw,
  Search,
  Server,
  Settings,
  Shield,
  ShieldAlert,
  Sliders,
  Smartphone,
  Sparkles,
  Sun,
  Tablet,
  Terminal,
  Volume2,
  VolumeX,
  Wifi,
  X,
} from 'lucide-react';
import { remoteProfile } from './RemoteControl';
import {
  DEFAULT_MOBILE_SERVER_URL_PLACEHOLDER,
  DEFAULT_STREAM_UDP_PORT,
} from '../lib/ports';
import {
  getLocalScreenResolution,
  STREAM_RESOLUTION_OPTIONS,
} from '../lib/consoleHelpers';
import { NetworkTopologyGraph } from './NetworkTopologyGraph';
import {
  AndroidLogo,
  AppleLogo,
  AssetPlatformIcon,
  HarmonyLogo,
  LinuxLogo,
  PlatformBadge,
  WindowsLogo,
  getPlatformMeta,
  normalizePlatform,
} from './PlatformIcons';
import type { ThemeColor, ThemeMode } from './ThemeCustomizer';
import type { AudioMode, DisplayFitMode } from './WebStreamViewer';
import type { AcpAgentInfo } from './acp/types';
import {
  AssetStreamParamsCard,
  formatAssetStreamSummary,
} from './app/AssetStreamParamsCard';
import type { StreamPreferencesState } from './app/useStreamPreferences';
import { BrandLogo } from './ui/brand-logo';
import { Button } from './ui/button';
import { Input } from './ui/input';
import {
  assetBelongsToGroup,
  getGroupColorStyle,
  isAssetInDefaultGroup,
  isUserGroup,
  type AssetGroupSummary,
} from '../lib/groupsApi';
import { assetHasTag, collectAllTags, getTagColorStyle } from '../lib/tagsHelper';
import { cn } from '../lib/utils';

export type MobileQualityPreset = 'auto' | 'smooth' | 'hd' | 'ultra';
export type MobileFpsOption = 30 | 60 | 90 | 120 | 144;
export type MobileTabId = 'devices' | 'network' | 'this-device' | 'settings';

export interface MobileAssetSummary {
  id: string;
  kind: string;
  name: string;
  alias: string;
  host_node_id?: string;
  host_node_code?: string;
  host_platform?: string;
  is_primary_node: boolean;
  online: boolean;
  virtual_ip?: string;
  target_host?: string;
  target_port?: number;
  target_proto: string;
  actions: { name: string; description: string; dangerous: boolean; required_cap: string }[];
  acp_agents?: AcpAgentInfo[];
  tags: string[];
  groups: string[];
}

export interface MobileAndroidHostStatus {
  standby_online?: boolean;
  sharing?: boolean;
  connected?: boolean;
  shell_engine?: boolean;
  shizuku_available?: boolean;
  shizuku_granted?: boolean;
  root_detected?: boolean;
  shell_boost_method?: string;
  shell_boost_error?: string;
  accessibility_enabled?: boolean;
  overlay_granted?: boolean;
  allow_ai_agent?: boolean;
  agent_virtual_only?: boolean;
  node_running?: boolean;
  tun_active?: boolean;
  tun_vip?: string;
  tun_exit_node?: string;
  tun_error?: string;
  tun_prepared?: boolean;
  port?: number;
  enc_width?: number;
  enc_height?: number;
  fps?: number;
  rtt_ms?: number;
  last_error?: string;
}

export interface MobileShellProps {
  isLocalMobileMode: boolean;
  hasAndroidBridge: boolean;
  hasHarmonyBridge?: boolean;
  hasNativeViewerBridge?: boolean;
  hasTunBridge?: boolean;
  clientIsLocal?: boolean;
  accessKey?: string;
  localToken?: string;
  relayAddrs?: string[];
  localMode: string;
  localMobileNodeId: string;
  localMobileNodeCode: string;
  localMobileVip: string;
  localMobileVpnActive: boolean;
  localNodeRunning: boolean;
  mobileHasKey: boolean;
  androidHostStatus: MobileAndroidHostStatus | null;
  healthOk: boolean;
  domainId: string;
  loading: boolean;
  assets: MobileAssetSummary[];
  groups?: AssetGroupSummary[];
  groupFilter?: string;
  onGroupFilterChange?: (next: string) => void;
  activeTabId: string;
  activeTabTitle: string;
  mobileTab: MobileTabId;
  onMobileTabChange: (tab: MobileTabId) => void;
  subPageContent?: ReactNode;
  isFullHeightSubPage?: boolean;
  // Streaming preferences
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
  streamPrefs?: StreamPreferencesState;
  // Theme
  themeMode: ThemeMode;
  onThemeModeChange: (m: ThemeMode) => void;
  themeColor: ThemeColor;
  onThemeColorChange: (c: ThemeColor) => void;
  // Onboarding inputs (local mobile login & join)
  mobileLoginServer: string;
  onMobileLoginServerChange: (v: string) => void;
  mobileLoginUser: string;
  onMobileLoginUserChange: (v: string) => void;
  mobileLoginPass: string;
  onMobileLoginPassChange: (v: string) => void;
  onMobileLoginSubmit: (accessKeyOverride?: string) => Promise<void>;
  joinServer: string;
  onJoinServerChange: (v: string) => void;
  joinKey: string;
  onJoinKeyChange: (v: string) => void;
  joinName: string;
  onJoinNameChange: (v: string) => void;
  onMobileJoinSubmit: () => Promise<void>;
  // Callbacks
  isSelfLoopAsset: (a: MobileAssetSummary) => boolean;
  hasBuiltinStream: (a: MobileAssetSummary) => boolean;
  supportsRdp: (a: MobileAssetSummary) => boolean;
  onConnectNativeViewer: (a: MobileAssetSummary) => Promise<void>;
  onConnectNativeTrackpad?: (a: MobileAssetSummary) => Promise<void>;
  onConnectWebControl: (a: MobileAssetSummary) => void;
  onOpenAndroidApps: (a: MobileAssetSummary) => void;
  onOpenRdp: (a: MobileAssetSummary) => void;
  onOpenAssetDetail: (a: MobileAssetSummary) => void;
  onOpenSystemView: (
    id:
      | 'network'
      | 'ai'
      | 'security'
      | 'acp'
      | 'exit'
      | 'forwards'
      | 'gateway'
      | 'capture'
      | 'cluster'
      | 'credentials'
      | 'skills'
      | 'keys'
      | 'topology'
      | 'audit',
  ) => void;
  onBackToHome: () => void;
  onRefreshAll: () => void;
  onCopyText: (id: string, value: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onLogout: () => void;
  onToggleTun: (currentlyActive: boolean, vip: string) => void;
  onToggleScreenShare: (currentlySharing: boolean) => void;
  onBoostShellEngine?: () => void;
  onUpdateAiPolicy?: (allowAiAgent: boolean, agentVirtualOnly: boolean) => void;
  onOpenAccessibilitySettings: () => void;
  onOpenOverlaySettings: () => void;
  pendingApprovalsCount?: number;
}

const COLOR_SWATCHES: { id: ThemeColor; label: string; dot: string }[] = [
  { id: 'mora', label: '深海蓝', dot: 'bg-[#3b6fd8]' },
  { id: 'violet', label: '紫罗兰', dot: 'bg-violet-500' },
  { id: 'green', label: '翡翠绿', dot: 'bg-emerald-500' },
  { id: 'orange', label: '琥珀橙', dot: 'bg-orange-500' },
  { id: 'zinc', label: '极简灰', dot: 'bg-zinc-500' },
];

const QUALITY_OPTIONS: { id: MobileQualityPreset; title: string; sub: string }[] = [
  { id: 'auto', title: '智能自适应', sub: '局域网14M · 直连10M · 中继6M' },
  { id: 'smooth', title: '流畅省流', sub: '6 Mbps · 弱网更稳' },
  { id: 'hd', title: '高清均衡', sub: '12 Mbps · 清晰跟手' },
  { id: 'ultra', title: '原画高码', sub: '24 Mbps · 局域网推荐' },
];

const FIT_MODE_OPTIONS: { id: DisplayFitMode; title: string; sub: string }[] = [
  { id: 'contain', title: '完整适应', sub: '保留原始比例' },
  { id: 'cover', title: '裁边满屏', sub: '消除黑边·可拖边' },
  { id: 'stretch', title: '拉伸铺满', sub: '无黑边无裁剪' },
];

function formatCode(code?: string): string {
  if (!code) return '';
  const clean = code.replace(/\s+/g, '');
  return clean.length === 9
    ? `${clean.slice(0, 3)} ${clean.slice(3, 6)} ${clean.slice(6, 9)}`
    : code;
}

function platformLabel(a: MobileAssetSummary): string {
  return getPlatformMeta(a.host_platform, a.kind, a.is_primary_node).label;
}

type MobileFilterCat = 'all' | 'windows' | 'linux' | 'macos' | 'ssh' | 'tablet' | 'phone' | 'service';

function classifyFilter(a: MobileAssetSummary): Exclude<MobileFilterCat, 'all'> {
  if (!a.is_primary_node) {
    if (a.kind === 'ssh' || a.kind === 'server') return 'ssh';
    return 'service';
  }
  if (a.kind === 'tablet') return 'tablet';
  const prof = remoteProfile(a);
  const p = normalizePlatform(a.host_platform, a.kind);
  if (prof === 'android' || prof === 'harmony' || p === 'android' || p === 'harmonyos') {
    return 'phone';
  }
  if (p === 'windows' || prof === 'windows') return 'windows';
  if (p === 'macos') return 'macos';
  return 'linux';
}

function DeviceAvatar({ asset }: { asset: MobileAssetSummary }) {
  const meta = getPlatformMeta(asset.host_platform, asset.kind, asset.is_primary_node);
  const isLinuxServer = meta.platform === 'linux' && asset.kind === 'server';
  const isTablet = asset.is_primary_node && asset.kind === 'tablet';

  return (
    <div
      className={cn(
        'relative flex h-11 w-11 shrink-0 items-center justify-center rounded-2xl',
        meta.avatarClass,
      )}
    >
      <AssetPlatformIcon
        platform={asset.host_platform}
        kind={asset.kind}
        isPrimaryNode={asset.is_primary_node}
        className="h-[21px] w-[21px]"
        colored={false}
      />
      {isLinuxServer && (
        <span
          className="absolute -left-0.5 -top-0.5 flex h-4 w-4 items-center justify-center rounded-md border border-card bg-amber-600 text-white shadow-sm"
          title="Linux 服务器"
        >
          <Server className="h-2.5 w-2.5" />
        </span>
      )}
      {isTablet && (
        <span
          className="absolute -left-0.5 -top-0.5 flex h-4 w-4 items-center justify-center rounded-md border border-card bg-violet-600 text-white shadow-sm"
          title="平板设备"
        >
          <Tablet className="h-2.5 w-2.5" />
        </span>
      )}
      <span
        className={cn(
          'absolute -bottom-0.5 -right-0.5 h-3 w-3 rounded-full border-2 border-card',
          asset.online ? 'bg-emerald-500' : 'bg-muted-foreground/40',
        )}
      />
    </div>
  );
}

function MobileSwitch({
  checked,
  disabled,
  onToggle,
  ariaLabel,
}: {
  checked: boolean;
  disabled?: boolean;
  onToggle: () => void;
  ariaLabel: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      onClick={onToggle}
      className={cn(
        'relative inline-flex h-7 w-12 shrink-0 items-center rounded-full p-0.5 transition-colors duration-200 focus:outline-none',
        checked ? 'bg-emerald-500' : 'bg-muted-foreground/30',
        disabled && 'opacity-50',
      )}
    >
      <span
        className={cn(
          'h-6 w-6 rounded-full bg-white shadow-md transition-transform duration-200',
          checked ? 'translate-x-5' : 'translate-x-0',
        )}
      />
    </button>
  );
}

declare global {
  interface Window {
    __astmoraHandleBack?: () => boolean;
  }
}

interface AndroidAppVersion {
  ok?: boolean;
  version_code: number;
  version_name: string;
  flavor: string;
  platform: string;
  app_slug: string;
  releases_base_url: string;
  can_install_packages?: boolean;
}

interface LatestReleaseInfo {
  app?: string;
  app_name?: string;
  channel?: string;
  platform?: string;
  has_update: boolean;
  force_update?: boolean;
  min_required_code?: number;
  version_code: number;
  version_name: string;
  notes?: string;
  filename?: string;
  size_bytes: number;
  sha256: string;
  signature?: string;
  signing_pubkey?: string;
  published_at?: number;
  download_url: string;
}

function formatUpdateBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return '0 B';
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

export function MobileShell(props: MobileShellProps) {
  const {
    isLocalMobileMode,
    hasAndroidBridge,
    hasHarmonyBridge = false,
    hasNativeViewerBridge = hasAndroidBridge,
    hasTunBridge = hasAndroidBridge,
    clientIsLocal = false,
    accessKey = '',
    localToken = '',
    relayAddrs = [],
    localMode,
    localMobileNodeId,
    localMobileNodeCode,
    localMobileVip,
    localMobileVpnActive,
    localNodeRunning,
    mobileHasKey,
    androidHostStatus,
    healthOk,
    domainId,
    loading,
    assets,
    groups = [],
    activeTabId,
    activeTabTitle,
    mobileTab,
    onMobileTabChange,
    subPageContent,
    isFullHeightSubPage,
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
    themeMode,
    onThemeModeChange,
    themeColor,
    onThemeColorChange,
    mobileLoginServer,
    onMobileLoginServerChange,
    mobileLoginUser,
    onMobileLoginUserChange,
    mobileLoginPass,
    onMobileLoginPassChange,
    onMobileLoginSubmit,
    joinServer,
    onJoinServerChange,
    joinKey,
    onJoinKeyChange,
    joinName,
    onJoinNameChange,
    onMobileJoinSubmit,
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
    onRefreshAll,
    onCopyText,
    onNotify,
    onLogout,
    onToggleTun,
    pendingApprovalsCount = 0,
    onToggleScreenShare,
    onBoostShellEngine,
    onUpdateAiPolicy,
    onOpenAccessibilitySettings,
    onOpenOverlaySettings,
  } = props;

  const [filterCat, setFilterCat] = useState<MobileFilterCat>('all');
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [offlineExpanded, setOfflineExpanded] = useState(false);
  const [sheetAsset, setSheetAsset] = useState<MobileAssetSummary | null>(null);
  const [sheetParamsOpen, setSheetParamsOpen] = useState(false);
  const [connectingAssetId, setConnectingAssetId] = useState<string | null>(null);
  const [loginBusy, setLoginBusy] = useState(false);
  const [loginMode, setLoginMode] = useState<'password' | 'key'>('password');
  const [mobileLoginKey, setMobileLoginKey] = useState('');
  const [joinBusy, setJoinBusy] = useState(false);

  const mobileUpdateBridge =
    typeof window !== 'undefined' ? window.MoraLinkAndroid || window.MoraLinkHarmony : undefined;
  const hasMobileUpdateBridge = Boolean(mobileUpdateBridge?.getAppVersionJson);

  const appVersion = useMemo<AndroidAppVersion | null>(() => {
    if (!hasMobileUpdateBridge || !mobileUpdateBridge) return null;
    try {
      const raw = mobileUpdateBridge.getAppVersionJson?.();
      if (!raw) return null;
      const parsed = JSON.parse(raw) as AndroidAppVersion;
      return parsed?.ok ? parsed : null;
    } catch {
      return null;
    }
  }, [hasMobileUpdateBridge, mobileUpdateBridge]);

  const [updateCheck, setUpdateCheck] = useState<{
    checking: boolean;
    error: string;
    latest: LatestReleaseInfo | null;
    lastCheckedAt: number;
  }>({ checking: false, error: '', latest: null, lastCheckedAt: 0 });

  const [updateProgress, setUpdateProgress] = useState<{
    state: string;
    progress: number;
    message: string;
    downloaded: number;
    total: number;
  }>({ state: 'idle', progress: 0, message: '', downloaded: 0, total: 0 });

  async function checkAppUpdate(silent = false) {
    if (!appVersion) return;
    setUpdateCheck((prev) => ({ ...prev, checking: true, error: '' }));
    try {
      const override =
        typeof window !== 'undefined'
          ? window.localStorage.getItem('astmora_releases_base_url') || ''
          : '';
      const baseUrl = (override || appVersion.releases_base_url || '')
        .trim()
        .replace(/\/+$/, '');
      if (!baseUrl) {
        setUpdateCheck((prev) => ({
          ...prev,
          checking: false,
          error: silent ? '' : '尚未配置更新中心地址',
        }));
        if (!silent) onNotify('尚未配置更新中心地址', 'error');
        return;
      }
      const url = `${baseUrl}/api/v1/apps/${encodeURIComponent(appVersion.app_slug)}/latest?platform=${encodeURIComponent(appVersion.platform)}&channel=stable&current_code=${appVersion.version_code}`;
      const resp = await fetch(url, { cache: 'no-store' });
      if (resp.status === 404) {
        setUpdateCheck({ checking: false, error: '', latest: null, lastCheckedAt: Date.now() });
        if (!silent) onNotify('当前已是最新版本');
        return;
      }
      if (!resp.ok) {
        const errBody = (await resp.json().catch(() => null)) as { error?: string } | null;
        throw new Error(errBody?.error || `HTTP ${resp.status}`);
      }
      const data = (await resp.json()) as LatestReleaseInfo;
      if (data.download_url) {
        const cleanDl = data.download_url.trim();
        if (!cleanDl.startsWith('http://') && !cleanDl.startsWith('https://')) {
          data.download_url = cleanDl.startsWith('/') ? `${baseUrl}${cleanDl}` : `${baseUrl}/${cleanDl}`;
        } else {
          data.download_url = cleanDl;
        }
      }
      // Enforce local version_code comparison as authoritative regardless of server `has_update`.
      data.has_update = Number(data.version_code) > Number(appVersion.version_code);
      setUpdateCheck({ checking: false, error: '', latest: data, lastCheckedAt: Date.now() });
      if (!silent) {
        if (data.has_update) {
          onNotify(`发现新版本 v${data.version_name}`);
        } else {
          onNotify('当前已是最新版本');
        }
      }
    } catch (e) {
      const msg = e instanceof Error ? e.message : '检查更新失败';
      setUpdateCheck((prev) => ({
        ...prev,
        checking: false,
        error: silent ? '' : `检查更新失败: ${msg}`,
      }));
      if (!silent) onNotify(`检查更新失败: ${msg}`, 'error');
    }
  }

  useEffect(() => {
    if (!hasMobileUpdateBridge || !appVersion) return;
    const timer = window.setTimeout(() => {
      void checkAppUpdate(true);
    }, 1500);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasMobileUpdateBridge, appVersion?.version_code]);

  useEffect(() => {
    if (!hasMobileUpdateBridge || typeof window === 'undefined') return;
    window.__astmoraUpdateEvent = (ev) => {
      setUpdateProgress({
        state: ev.state || 'idle',
        progress: Number(ev.progress) || 0,
        message: ev.message || '',
        downloaded: Number(ev.downloaded) || 0,
        total: Number(ev.total) || 0,
      });
      if (ev.state === 'error' && ev.message) {
        onNotify(ev.message, 'error');
      } else if (ev.state === 'installed') {
        onNotify('更新安装完成');
      } else if (ev.state === 'idle' && ev.progress === 100 && ev.message) {
        onNotify(ev.message);
      }
    };
    return () => {
      delete window.__astmoraUpdateEvent;
    };
  }, [hasMobileUpdateBridge, onNotify]);

  const setMobileTab = onMobileTabChange;
  const isSubPage = activeTabId !== 'welcome';

  // Bridge Android physical / gesture Back button cleanly into MobileShell navigation stack.
  useEffect(() => {
    window.__astmoraHandleBack = () => {
      if (sheetAsset) {
        setSheetAsset(null);
        return true;
      }
      if (searchOpen) {
        setSearchOpen(false);
        setSearchQuery('');
        return true;
      }
      if (isSubPage) {
        onBackToHome();
        return true;
      }
      if (mobileTab !== 'devices') {
        setMobileTab('devices');
        return true;
      }
      return false;
    };
    return () => {
      delete window.__astmoraHandleBack;
    };
  }, [sheetAsset, searchOpen, isSubPage, mobileTab, onBackToHome]);

  const selfAsset = useMemo(
    () => assets.find((a) => isSelfLoopAsset(a)) || null,
    [assets, isSelfLoopAsset],
  );
  const tunBridgeReady = Boolean(hasTunBridge || hasAndroidBridge);
  const effectiveVip = useMemo(() => {
    const raw = androidHostStatus?.tun_vip || localMobileVip || selfAsset?.virtual_ip || '';
    return raw && raw !== 'null' ? raw : '';
  }, [androidHostStatus?.tun_vip, localMobileVip, selfAsset?.virtual_ip]);
  const tunActive = Boolean(androidHostStatus?.tun_active || localMobileVpnActive);

  const terminalNodes = useMemo(() => assets.filter((a) => a.is_primary_node), [assets]);
  const serviceAssets = useMemo(() => assets.filter((a) => !a.is_primary_node), [assets]);
  const onlineNodeCount = useMemo(
    () => terminalNodes.filter((n) => n.online).length,
    [terminalNodes],
  );

  const availableFilters = useMemo(() => {
    const counts = { windows: 0, linux: 0, macos: 0, ssh: 0, tablet: 0, phone: 0, service: 0 };
    for (const a of assets) {
      counts[classifyFilter(a)] += 1;
    }
    const items: { id: MobileFilterCat; label: string; count: number }[] = [
      { id: 'all', label: '全部', count: assets.length },
    ];
    if (counts.windows > 0) items.push({ id: 'windows', label: 'Windows', count: counts.windows });
    if (counts.linux > 0) items.push({ id: 'linux', label: 'Linux', count: counts.linux });
    if (counts.macos > 0) items.push({ id: 'macos', label: 'macOS', count: counts.macos });
    if (counts.ssh > 0) items.push({ id: 'ssh', label: 'SSH', count: counts.ssh });
    if (counts.tablet > 0) items.push({ id: 'tablet', label: '平板', count: counts.tablet });
    if (counts.phone > 0) items.push({ id: 'phone', label: '手机', count: counts.phone });
    if (counts.service > 0) items.push({ id: 'service', label: '服务', count: counts.service });
    return items;
  }, [assets]);

  const [mobileTagFilter, setMobileTagFilter] = useState<string | null>(null);
  const mobileTags = useMemo(() => collectAllTags(assets), [assets]);

  useEffect(() => {
    if (
      mobileTagFilter &&
      assets.length > 0 &&
      !mobileTags.some((item) => item.tag.toLowerCase() === mobileTagFilter.toLowerCase())
    ) {
      setMobileTagFilter(null);
    }
  }, [mobileTagFilter, mobileTags, assets.length]);

  const [internalGroupFilter, setInternalGroupFilter] = useState<string>('all');
  const mobileGroupFilter = props.groupFilter ?? internalGroupFilter;
  const setMobileGroupFilter = (next: string | ((prev: string) => string)) => {
    const resolved = typeof next === 'function' ? next(mobileGroupFilter) : next;
    if (props.onGroupFilterChange) {
      props.onGroupFilterChange(resolved);
    } else {
      setInternalGroupFilter(resolved);
    }
  };

  // Reconcile `name:<gn>` filters to canonical group IDs once groups load, and reset stale/deleted filters.
  useEffect(() => {
    if (mobileGroupFilter === 'all' || mobileGroupFilter === 'ungrouped') return;
    if (mobileGroupFilter.startsWith('name:')) {
      const targetName = mobileGroupFilter.slice(5).toLowerCase();
      const matched = groups.find((g) => g.name.toLowerCase() === targetName);
      if (matched) {
        setMobileGroupFilter(matched.id);
        return;
      }
      const stillOnAssets = assets.some((a) =>
        (a.groups || []).some((n) => n.toLowerCase() === targetName),
      );
      if (assets.length > 0 && !stillOnAssets) {
        setMobileGroupFilter('all');
      }
      return;
    }
    if (groups.length > 0 && !groups.some((g) => g.id === mobileGroupFilter)) {
      setMobileGroupFilter('all');
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mobileGroupFilter, groups, assets]);

  const defaultGroupCount = useMemo(
    () => assets.filter((a) => isAssetInDefaultGroup(a, groups)).length,
    [assets, groups],
  );

  const mobileGroupChips = useMemo(() => {
    const out: { id: string; name: string; color?: string; topology?: string; count: number }[] = [];
    const seenNames = new Set<string>();
    for (const g of groups.filter(isUserGroup)) {
      const count = assets.filter((a) => assetBelongsToGroup(a, g)).length;
      if (count > 0) {
        out.push({ id: g.id, name: g.name, color: g.color, topology: g.topology, count });
        seenNames.add(g.name.toLowerCase());
      }
    }
    // Also surface any group name present on assets even if /api/local/groups wasn't loaded
    for (const a of assets) {
      for (const gn of a.groups || []) {
        const low = gn.toLowerCase();
        if (low !== 'personal-mesh' && !seenNames.has(low)) {
          seenNames.add(low);
          const count = assets.filter((x) =>
            (x.groups || []).some((n) => n.toLowerCase() === low),
          ).length;
          out.push({ id: `name:${gn}`, name: gn, count });
        }
      }
    }
    return out;
  }, [groups, assets]);

  const orgGroupsByAssetId = useMemo(() => {
    const map = new Map<string, { id: string; name: string; color?: string; topology?: string }[]>();
    const userGroups = groups.filter(isUserGroup);
    for (const a of assets) {
      const list: { id: string; name: string; color?: string; topology?: string }[] = [];
      const seen = new Set<string>();
      for (const g of userGroups) {
        if (assetBelongsToGroup(a, g)) {
          list.push({ id: g.id, name: g.name, color: g.color, topology: g.topology });
          seen.add(g.name.toLowerCase());
        }
      }
      if (groups.length === 0) {
        for (const gn of a.groups || []) {
          const low = gn.toLowerCase();
          if (low !== 'personal-mesh' && !seen.has(low)) {
            list.push({ id: `name:${gn}`, name: gn });
            seen.add(low);
          }
        }
      }
      map.set(a.id, list);
    }
    return map;
  }, [assets, groups]);

  const filteredAssets = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return assets.filter((a) => {
      if (filterCat !== 'all' && classifyFilter(a) !== filterCat) return false;
      if (mobileGroupFilter !== 'all') {
        if (mobileGroupFilter === 'ungrouped') {
          if (!isAssetInDefaultGroup(a, groups)) return false;
        } else if (mobileGroupFilter.startsWith('name:')) {
          const targetName = mobileGroupFilter.slice(5).toLowerCase();
          if (!(a.groups || []).some((n) => n.toLowerCase() === targetName)) return false;
        } else {
          const grp = groups.find((g) => g.id === mobileGroupFilter);
          if (grp && !assetBelongsToGroup(a, grp)) return false;
        }
      }
      if (mobileTagFilter && !assetHasTag(a, mobileTagFilter)) return false;
      if (!q) return true;
      return (
        a.name.toLowerCase().includes(q) ||
        (a.alias && a.alias.toLowerCase().includes(q)) ||
        (a.virtual_ip && a.virtual_ip.toLowerCase().includes(q)) ||
        (a.target_host && a.target_host.toLowerCase().includes(q)) ||
        (a.host_platform && a.host_platform.toLowerCase().includes(q)) ||
        a.kind.toLowerCase().includes(q) ||
        (a.tags || []).some((t) => t.toLowerCase().includes(q)) ||
        (a.groups || []).some((gn) => gn.toLowerCase().includes(q)) ||
        ('默认分组'.includes(q) && isAssetInDefaultGroup(a, groups))
      );
    });
  }, [assets, groups, filterCat, mobileGroupFilter, mobileTagFilter, searchQuery]);

  // Sort online devices: remote controllable devices first, self device last among online.
  const onlineList = useMemo(() => {
    return filteredAssets
      .filter((a) => a.online)
      .sort((a, b) => {
        const aSelf = isSelfLoopAsset(a) ? 1 : 0;
        const bSelf = isSelfLoopAsset(b) ? 1 : 0;
        if (aSelf !== bSelf) return aSelf - bSelf;
        return a.name.localeCompare(b.name);
      });
  }, [filteredAssets, isSelfLoopAsset]);

  const offlineList = useMemo(
    () => filteredAssets.filter((a) => !a.online).sort((a, b) => a.name.localeCompare(b.name)),
    [filteredAssets],
  );

  async function triggerPrimaryConnect(asset: MobileAssetSummary) {
    if (isSelfLoopAsset(asset)) {
      setMobileTab('this-device');
      return;
    }
    if (!asset.is_primary_node) {
      onOpenAssetDetail(asset);
      return;
    }
    if (!asset.online) {
      setSheetAsset(asset);
      return;
    }
    if (hasBuiltinStream(asset)) {
      if (hasNativeViewerBridge) {
        setConnectingAssetId(asset.id);
        try {
          await onConnectNativeViewer(asset);
        } finally {
          window.setTimeout(() => setConnectingAssetId((cur) => (cur === asset.id ? null : cur)), 800);
        }
      } else {
        onConnectWebControl(asset);
      }
      return;
    }
    onOpenAssetDetail(asset);
  }

  async function triggerTrackpadConnect(asset: MobileAssetSummary) {
    if (!onConnectNativeTrackpad || !asset.online || isSelfLoopAsset(asset)) {
      return;
    }
    setConnectingAssetId(asset.id);
    try {
      await onConnectNativeTrackpad(asset);
    } finally {
      window.setTimeout(() => setConnectingAssetId((cur) => (cur === asset.id ? null : cur)), 800);
    }
  }

  // ── Full-height Sub-Page Shell (Asset Workbench / Forwards / Topology / Keys / Cluster / Audit) ──
  if (isSubPage) {
    return (
      <div className="flex h-[100dvh] w-full flex-col overflow-hidden bg-background text-foreground">
        <header className="flex h-14 shrink-0 items-center justify-between gap-2 border-b border-border/60 bg-card/95 px-2 backdrop-blur-md">
          <div className="flex min-w-0 items-center gap-1">
            <button
              type="button"
              onClick={onBackToHome}
              className="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl text-foreground active:bg-accent"
              aria-label="返回"
            >
              <ArrowLeft className="h-5 w-5" />
            </button>
            <h1 className="truncate text-[16px] font-semibold tracking-tight">{activeTabTitle}</h1>
          </div>
          <button
            type="button"
            onClick={onRefreshAll}
            className="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl text-muted-foreground active:bg-accent"
            aria-label="刷新"
          >
            <RefreshCw className={cn('h-4 w-4', loading && 'animate-spin')} />
          </button>
        </header>
        <main className={cn('min-h-0 flex-1', isFullHeightSubPage ? 'overflow-hidden' : 'overflow-y-auto')}>
          {subPageContent}
        </main>
      </div>
    );
  }

  const isHarmonyTablet =
    hasHarmonyBridge &&
    typeof window !== 'undefined' &&
    (window.MoraLinkHarmony?.deviceKind === 'tablet' ||
      window.MoraLinkHarmony?.getDeviceKind?.() === 'tablet');
  const selfDeviceIcon = isHarmonyTablet ? Tablet : Smartphone;

  const hostStatusMeta = hasHarmonyBridge
    ? {
        label: localNodeRunning ? '鸿蒙设备已就绪' : '远程控制已就绪',
        sub: localNodeRunning
          ? `高清远程控制与声音同步已就绪${effectiveVip ? ` · IP ${effectiveVip}` : ''}`
          : '支持高清远程控制；加入组网后可跨网直连',
        tone: localNodeRunning ? 'text-emerald-500' : 'text-violet-400',
        dot: localNodeRunning ? 'bg-emerald-500' : 'bg-violet-400',
        ring: localNodeRunning
          ? 'border-emerald-500/30 bg-emerald-500/5'
          : 'border-violet-500/30 bg-violet-500/5',
      }
    : androidHostStatus?.shell_engine
      ? {
          label: 'Shell 免弹窗特权引擎运行中',
          sub: `端口 :${androidHostStatus.port ?? DEFAULT_STREAM_UDP_PORT} · 支持熄屏控机与虚拟屏分身`,
          tone: 'text-emerald-500',
          dot: 'bg-emerald-500',
          ring: 'border-emerald-500/30 bg-emerald-500/5',
        }
      : androidHostStatus?.sharing
        ? {
            label: '屏幕录屏被控中',
            sub: `端口 :${androidHostStatus.port ?? DEFAULT_STREAM_UDP_PORT} · 正在对外提供画面`,
            tone: 'text-primary',
            dot: 'bg-primary',
            ring: 'border-primary/30 bg-primary/5',
          }
        : androidHostStatus?.standby_online
          ? {
              label: '待机就绪',
              sub: `端口 :${androidHostStatus.port ?? DEFAULT_STREAM_UDP_PORT} · 等待远端连入`,
              tone: 'text-emerald-500',
              dot: 'bg-emerald-500',
              ring: 'border-border/60 bg-card',
            }
          : {
              label: '被控引擎未启动',
              sub: '可在下方开启录屏被控或连接电脑启动特权引擎',
              tone: 'text-muted-foreground',
              dot: 'bg-muted-foreground/50',
              ring: 'border-border/60 bg-card',
            };

  const navItems: { id: MobileTabId; label: string; icon: typeof Laptop; badge?: boolean }[] = [
    { id: 'devices', label: '设备', icon: MonitorPlay },
    { id: 'network', label: '网络', icon: Network, badge: tunActive },
    ...(isLocalMobileMode && localMode !== 'console'
      ? [{ id: 'this-device' as const, label: '本机', icon: selfDeviceIcon }]
      : []),
    { id: 'settings', label: '设置', icon: Settings, badge: Boolean(updateCheck.latest?.has_update) || pendingApprovalsCount > 0 },
  ];

  return (
    <div className="flex h-[100dvh] w-full flex-col overflow-hidden bg-background text-foreground select-none md:flex-row">
      {/* ── Tablet Wide-Screen Left Navigation Rail (>= 768px) ── */}
      <aside
        aria-label="平板主导航"
        className="hidden shrink-0 flex-col border-r border-border/60 bg-card/90 px-3 py-4 backdrop-blur-md md:flex md:w-60 lg:w-64"
      >
        <div className="flex items-center gap-2.5 px-2 pb-4">
          <BrandLogo size={28} />
          <div className="min-w-0 flex-1">
            <div className="truncate text-[16px] font-bold tracking-tight">MoraLink</div>
            <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
              <span
                className={cn(
                  'h-1.5 w-1.5 rounded-full',
                  healthOk || onlineNodeCount > 0 ? 'bg-emerald-500' : 'bg-destructive',
                )}
              />
              <span>{onlineNodeCount} 台在线</span>
              {hasHarmonyBridge && (
                <span className="rounded bg-violet-500/15 px-1.5 py-0.5 text-[10px] font-medium text-violet-400">
                  {isHarmonyTablet ? '鸿蒙平板' : '鸿蒙'}
                </span>
              )}
            </div>
          </div>
        </div>

        <nav className="flex-1 space-y-1">
          {navItems.map((item) => {
            const Icon = item.icon;
            const active = mobileTab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => setMobileTab(item.id)}
                className={cn(
                  'flex h-11 w-full items-center justify-between rounded-xl px-3 text-sm font-medium transition-colors active:scale-[0.98]',
                  active
                    ? 'bg-primary/15 text-primary'
                    : 'text-muted-foreground hover:bg-accent/50 hover:text-foreground',
                )}
              >
                <span className="flex items-center gap-3">
                  <Icon className="h-[18px] w-[18px]" />
                  <span>{item.label}</span>
                </span>
                {item.badge && <span className="h-2 w-2 rounded-full bg-emerald-500" />}
              </button>
            );
          })}
        </nav>

        <div className="mt-3 space-y-2 border-t border-border/50 pt-3">
          {tunBridgeReady && (
            <button
              type="button"
              onClick={() => setMobileTab('network')}
              className={cn(
                'flex w-full items-center justify-between rounded-xl border px-3 py-2 text-xs font-medium transition-colors',
                tunActive
                  ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-500'
                  : 'border-border/60 bg-muted/30 text-muted-foreground',
              )}
            >
              <span className="flex items-center gap-2">
                <span
                  className={cn(
                    'h-2 w-2 rounded-full',
                    tunActive ? 'bg-emerald-500' : 'bg-muted-foreground/50',
                  )}
                />
                <span>{tunActive ? '虚拟网卡已开启' : '加密直连模式'}</span>
              </span>
              <ChevronRight className="h-3.5 w-3.5 opacity-60" />
            </button>
          )}
          {effectiveVip && (
            <div className="flex items-center justify-between rounded-xl bg-muted/40 px-3 py-2 text-[11px]">
              <span className="text-muted-foreground">本机 VIP</span>
              <span className="font-mono font-semibold text-foreground">{effectiveVip}</span>
            </div>
          )}
        </div>
      </aside>

      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      {/* ── Clean Top App Header ── */}
      <header className="shrink-0 border-b border-border/50 bg-card/90 px-4 backdrop-blur-md">
        <div className="flex h-14 items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2.5">
            {mobileTab === 'devices' && (
              <span className="md:hidden">
                <BrandLogo size={26} />
              </span>
            )}
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h1 className="truncate text-[18px] font-bold tracking-tight">
                  {mobileTab === 'devices'
                    ? '设备与资产'
                    : mobileTab === 'network'
                      ? '网络中心'
                      : mobileTab === 'this-device'
                        ? isHarmonyTablet
                          ? '本机平板'
                          : '本机被控'
                        : '偏好设置'}
                </h1>
                {mobileTab === 'devices' && (
                  <span className="inline-flex items-center gap-1.5 rounded-full bg-muted/70 px-2.5 py-0.5 text-[11px] font-medium text-muted-foreground">
                    <span
                      className={cn(
                        'h-1.5 w-1.5 rounded-full',
                        healthOk || onlineNodeCount > 0 ? 'bg-emerald-500' : 'bg-destructive',
                      )}
                    />
                    {onlineNodeCount} 在线
                  </span>
                )}
              </div>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1">
            {pendingApprovalsCount > 0 && (
              <button
                type="button"
                onClick={() => window.dispatchEvent(new Event('moralink:open-approval-overlay'))}
                className="mr-0.5 flex h-9 items-center gap-1.5 rounded-full border border-amber-500/50 bg-amber-500/15 px-3 text-xs font-semibold text-amber-500 active:scale-95"
              >
                <ShieldAlert className="h-3.5 w-3.5 shrink-0" />
                <span>待审 {pendingApprovalsCount}</span>
              </button>
            )}
            {tunBridgeReady && mobileTab === 'devices' && (
              <button
                type="button"
                onClick={() => setMobileTab('network')}
                className={cn(
                  'mr-0.5 flex h-9 items-center gap-1.5 rounded-full border px-3 text-xs font-medium transition-colors active:scale-95',
                  tunActive
                    ? 'border-emerald-500/35 bg-emerald-500/[0.12] text-emerald-500'
                    : 'border-border/70 bg-muted/40 text-muted-foreground',
                )}
              >
                <span
                  className={cn(
                    'h-2 w-2 rounded-full',
                    tunActive ? 'bg-emerald-500' : 'bg-muted-foreground/50',
                  )}
                />
                <span>{tunActive ? 'TUN' : '直连'}</span>
              </button>
            )}
            {mobileTab === 'devices' && (
              <button
                type="button"
                onClick={() => {
                  setSearchOpen((v) => !v);
                  if (searchOpen) setSearchQuery('');
                }}
                className={cn(
                  'flex h-10 w-10 items-center justify-center rounded-xl transition-colors active:bg-accent',
                  searchOpen ? 'bg-accent text-foreground' : 'text-muted-foreground',
                )}
                aria-label="搜索设备"
              >
                {searchOpen ? <X className="h-5 w-5" /> : <Search className="h-5 w-5" />}
              </button>
            )}
            <button
              type="button"
              onClick={onRefreshAll}
              className="flex h-10 w-10 items-center justify-center rounded-xl text-muted-foreground transition-colors active:bg-accent"
              aria-label="刷新"
            >
              <RefreshCw className={cn('h-[18px] w-[18px]', loading && 'animate-spin')} />
            </button>
          </div>
        </div>

        {/* Expandable Search Input on Devices Tab */}
        {mobileTab === 'devices' && searchOpen && (
          <div className="pb-3">
            <div className="relative">
              <Search className="pointer-events-none absolute left-3.5 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
              <Input
                autoFocus
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="搜索设备名称、系统或虚拟 IP…"
                className="h-11 rounded-xl border-border/70 bg-background/80 pl-10 pr-10 text-sm select-text"
              />
              {searchQuery && (
                <button
                  type="button"
                  onClick={() => setSearchQuery('')}
                  className="absolute right-2.5 top-1/2 flex h-7 w-7 -translate-y-1/2 items-center justify-center rounded-full text-muted-foreground active:bg-muted"
                >
                  <X className="h-4 w-4" />
                </button>
              )}
            </div>
          </div>
        )}
      </header>

      {/* ── Main Scrollable Content ── */}
      <main className="min-h-0 flex-1 overflow-y-auto px-4 pb-6 pt-4 md:px-6">
        {/* ══════════ TAB 1: DEVICES (HOME) ══════════ */}
        {mobileTab === 'devices' && (
          <div className="mx-auto max-w-lg space-y-4 md:max-w-5xl">
            {/* Onboarding: Server Login (shown only when needed) */}
            {((isLocalMobileMode && !mobileHasKey) ||
              (isLocalMobileMode && localMode !== 'console' && !localNodeRunning)) && (
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
            {isLocalMobileMode && !mobileHasKey && (
              <div className="space-y-3 rounded-2xl border border-primary/30 bg-card p-4 shadow-sm">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2.5">
                    <div className="flex h-9 w-9 items-center justify-center rounded-xl bg-primary/15 text-primary">
                      <Sparkles className="h-[18px] w-[18px]" />
                    </div>
                    <div>
                      <div className="text-[15px] font-semibold">登录主控服务端</div>
                      <div className="text-xs text-muted-foreground">连接后即可一键远控您的电脑、手机与服务器</div>
                    </div>
                  </div>
                  <div className="flex shrink-0 rounded-lg border border-border/60 bg-muted/40 p-0.5 text-[11px]">
                    <button
                      type="button"
                      onClick={() => setLoginMode('password')}
                      className={cn(
                        'rounded-md px-2 py-1 font-medium transition-colors',
                        loginMode === 'password'
                          ? 'bg-primary text-primary-foreground'
                          : 'text-muted-foreground',
                      )}
                    >
                      账号密码
                    </button>
                    <button
                      type="button"
                      onClick={() => setLoginMode('key')}
                      className={cn(
                        'rounded-md px-2 py-1 font-medium transition-colors',
                        loginMode === 'key'
                          ? 'bg-primary text-primary-foreground'
                          : 'text-muted-foreground',
                      )}
                    >
                      访问码
                    </button>
                  </div>
                </div>
                <div className="space-y-2.5">
                  <Input
                    value={mobileLoginServer}
                    onChange={(e) => onMobileLoginServerChange(e.target.value)}
                    placeholder={DEFAULT_MOBILE_SERVER_URL_PLACEHOLDER}
                    className="h-11 rounded-xl text-sm select-text"
                  />
                  {loginMode === 'password' ? (
                    <div className="grid grid-cols-2 gap-2.5">
                      <Input
                        value={mobileLoginUser}
                        onChange={(e) => onMobileLoginUserChange(e.target.value)}
                        placeholder="用户名"
                        className="h-11 rounded-xl text-sm select-text"
                      />
                      <Input
                        type="password"
                        value={mobileLoginPass}
                        onChange={(e) => onMobileLoginPassChange(e.target.value)}
                        placeholder="密码"
                        className="h-11 rounded-xl text-sm select-text"
                      />
                    </div>
                  ) : (
                    <Input
                      type="password"
                      value={mobileLoginKey}
                      onChange={(e) => setMobileLoginKey(e.target.value)}
                      placeholder="个人访问码（amk_login_...）"
                      className="h-11 rounded-xl font-mono text-sm select-text"
                    />
                  )}
                </div>
                <Button
                  type="button"
                  disabled={loginBusy}
                  className="h-11 w-full rounded-xl text-sm font-semibold"
                  onClick={() => {
                    setLoginBusy(true);
                    void onMobileLoginSubmit(loginMode === 'key' ? mobileLoginKey : undefined).finally(() =>
                      setLoginBusy(false),
                    );
                  }}
                >
                  {loginBusy ? '正在连接…' : '登录并同步设备'}
                </Button>
              </div>
            )}

            {/* Onboarding: Join as Managed Node (shown only when needed) */}
            {isLocalMobileMode && localMode !== 'console' && !localNodeRunning && (
              <div className="space-y-3 rounded-2xl border border-border/70 bg-card p-4 shadow-sm">
                <div>
                  <div className="text-[15px] font-semibold">将本机加入组网</div>
                  <div className="mt-0.5 text-xs text-muted-foreground">
                    填入 Join Key 后本机即可被其他设备发现，并支持跨网直连远程控制
                  </div>
                </div>
                <div className="space-y-2.5">
                  <Input
                    value={joinServer}
                    onChange={(e) => onJoinServerChange(e.target.value)}
                    placeholder={DEFAULT_MOBILE_SERVER_URL_PLACEHOLDER}
                    className="h-11 rounded-xl text-sm select-text"
                  />
                  <Input
                    value={joinKey}
                    onChange={(e) => onJoinKeyChange(e.target.value)}
                    placeholder="Join Key"
                    className="h-11 rounded-xl font-mono text-sm select-text"
                  />
                  <Input
                    value={joinName}
                    onChange={(e) => onJoinNameChange(e.target.value)}
                    placeholder="本机名称（如 OPPO Find X）"
                    className="h-11 rounded-xl text-sm select-text"
                  />
                </div>
                <Button
                  type="button"
                  disabled={joinBusy}
                  className="h-11 w-full rounded-xl text-sm font-semibold"
                  onClick={() => {
                    setJoinBusy(true);
                    void onMobileJoinSubmit().finally(() => setJoinBusy(false));
                  }}
                >
                  {joinBusy ? '正在入网…' : '立即入网'}
                </Button>
              </div>
            )}
              </div>
            )}

            {/* Category Filter Chips */}
            {availableFilters.length > 1 && (
              <div className="no-scrollbar -mx-1 flex items-center gap-2 overflow-x-auto px-1 pb-0.5">
                {availableFilters.map((f) => {
                  const active = filterCat === f.id;
                  return (
                    <button
                      key={f.id}
                      type="button"
                      onClick={() => setFilterCat(f.id)}
                      className={cn(
                        'flex h-9 shrink-0 items-center gap-1.5 rounded-full px-3.5 text-[13px] font-medium transition-all active:scale-95',
                        active
                          ? 'bg-primary text-primary-foreground shadow-sm'
                          : 'border border-border/60 bg-card text-muted-foreground',
                      )}
                    >
                      {f.id === 'windows' && (
                        <WindowsLogo className={cn('h-3.5 w-3.5', active ? '' : 'text-sky-500')} />
                      )}
                      {f.id === 'linux' && (
                        <LinuxLogo className={cn('h-3.5 w-3.5', active ? '' : 'text-orange-500')} />
                      )}
                      {f.id === 'macos' && (
                        <AppleLogo className={cn('h-3.5 w-3.5', active ? '' : 'text-zinc-500')} />
                      )}
                      {f.id === 'ssh' && (
                        <Terminal className={cn('h-3.5 w-3.5', active ? '' : 'text-amber-500')} />
                      )}
                      {f.id === 'tablet' && (
                        <Tablet className={cn('h-3.5 w-3.5', active ? '' : 'text-violet-500')} />
                      )}
                      {f.id === 'phone' && (
                        <AndroidLogo className={cn('h-3.5 w-3.5', active ? '' : 'text-emerald-500')} />
                      )}
                      <span>{f.label}</span>
                      <span
                        className={cn(
                          'text-[11px]',
                          active ? 'text-primary-foreground/80' : 'text-muted-foreground/70',
                        )}
                      >
                        {f.count}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}

            {/* Group Filter Chips (shown when user has asset groups) */}
            {mobileGroupChips.length > 0 && (
              <div className="no-scrollbar -mx-1 flex items-center gap-1.5 overflow-x-auto px-1 pb-0.5">
                <button
                  type="button"
                  onClick={() => setMobileGroupFilter('all')}
                  className={cn(
                    'flex h-7 shrink-0 items-center gap-1 rounded-full border px-2.5 text-[11.5px] font-medium transition-all active:scale-95',
                    mobileGroupFilter === 'all'
                      ? 'border-primary/50 bg-primary/15 text-foreground'
                      : 'border-border/60 bg-card/80 text-muted-foreground',
                  )}
                >
                  <span>全部分组</span>
                </button>
                {mobileGroupChips.map((chip) => {
                  const active = mobileGroupFilter === chip.id;
                  const style = getGroupColorStyle(chip.color, chip.topology);
                  return (
                    <button
                      key={chip.id}
                      type="button"
                      onClick={() => setMobileGroupFilter(active ? 'all' : chip.id)}
                      className={cn(
                        'flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] font-medium transition-all active:scale-95',
                        active
                          ? style.badge
                          : 'border-border/60 bg-card/80 text-muted-foreground',
                      )}
                    >
                      <span className={cn('h-1.5 w-1.5 rounded-full', style.dot)} />
                      <span className="max-w-[110px] truncate">{chip.name}</span>
                      <span className="font-mono text-[10px] opacity-75">{chip.count}</span>
                    </button>
                  );
                })}
                {defaultGroupCount > 0 && (
                  <button
                    type="button"
                    onClick={() =>
                      setMobileGroupFilter((v) => (v === 'ungrouped' ? 'all' : 'ungrouped'))
                    }
                    className={cn(
                      'flex h-7 shrink-0 items-center gap-1 rounded-full border px-2.5 text-[11.5px] font-medium transition-all active:scale-95',
                      mobileGroupFilter === 'ungrouped'
                        ? 'border-primary/50 bg-primary/15 text-foreground'
                        : 'border-border/60 bg-card/80 text-muted-foreground',
                    )}
                  >
                    <span>默认分组</span>
                    <span className="font-mono text-[10px] opacity-75">{defaultGroupCount}</span>
                  </button>
                )}
              </div>
            )}

            {/* Tag Filter Chips (shown when assets have tags) */}
            {mobileTags.length > 0 && (
              <div className="no-scrollbar -mx-1 flex items-center gap-1.5 overflow-x-auto px-1 pb-0.5">
                {mobileTagFilter && (
                  <button
                    type="button"
                    onClick={() => setMobileTagFilter(null)}
                    className="flex h-7 shrink-0 items-center gap-1 rounded-full border border-border/70 bg-card/80 px-2.5 text-[11.5px] font-medium text-muted-foreground transition-all active:scale-95"
                  >
                    <X className="h-3 w-3" />
                    <span>清除标签</span>
                  </button>
                )}
                {mobileTags.map((item) => {
                  const active =
                    Boolean(mobileTagFilter) &&
                    mobileTagFilter!.toLowerCase() === item.tag.toLowerCase();
                  const style = getTagColorStyle(item.tag);
                  return (
                    <button
                      key={`m-tag-${item.tag}`}
                      type="button"
                      onClick={() => setMobileTagFilter(active ? null : item.tag)}
                      className={cn(
                        'flex h-7 shrink-0 items-center gap-1 rounded-full border px-2.5 text-[11.5px] font-medium transition-all active:scale-95',
                        active
                          ? style.activeBadge
                          : 'border-border/60 bg-card/80 text-muted-foreground',
                      )}
                    >
                      <Hash className="h-2.5 w-2.5 opacity-75" />
                      <span className="max-w-[100px] truncate">{item.tag}</span>
                      <span className="font-mono text-[10px] opacity-75">{item.total}</span>
                    </button>
                  );
                })}
              </div>
            )}

            {/* Online Devices List */}
            {onlineList.length === 0 && offlineList.length === 0 ? (() => {
              const hasActiveFilter =
                Boolean(searchQuery.trim()) ||
                filterCat !== 'all' ||
                mobileGroupFilter !== 'all' ||
                Boolean(mobileTagFilter);
              const activeGroupLabel =
                mobileGroupFilter === 'ungrouped'
                  ? '默认分组'
                  : mobileGroupFilter.startsWith('name:')
                    ? mobileGroupFilter.slice(5)
                    : groups.find((g) => g.id === mobileGroupFilter)?.name || '';
              return (
                <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-border/70 bg-card/50 px-6 py-14 text-center">
                  <MonitorPlay className="mb-3 h-10 w-10 text-muted-foreground/40" />
                  <div className="text-[15px] font-medium text-foreground">
                    {searchQuery.trim()
                      ? '没有匹配的设备'
                      : activeGroupLabel
                        ? `「${activeGroupLabel}」下暂无匹配设备`
                        : hasActiveFilter
                          ? '当前筛选条件下暂无设备'
                          : '暂无可用设备'}
                  </div>
                  <p className="mt-1 text-xs text-muted-foreground">
                    {hasActiveFilter
                      ? '可清除搜索或切换筛选条件查看全部设备'
                      : '点击右上角刷新或前往「连接」查看入网码'}
                  </p>
                  {hasActiveFilter && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="mt-3.5 h-9 rounded-xl px-4 text-xs"
                      onClick={() => {
                        setSearchQuery('');
                        setFilterCat('all');
                        setMobileGroupFilter('all');
                        setMobileTagFilter(null);
                      }}
                    >
                      查看全部设备
                    </Button>
                  )}
                </div>
              );
            })() : (
              <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2 md:gap-3">
                {onlineList.map((a) => {
                  const isSelf = isSelfLoopAsset(a);
                  const cat = classifyFilter(a);
                  const canStream = a.is_primary_node && hasBuiltinStream(a) && !isSelf;
                  const canTrackpad =
                    canStream &&
                    hasAndroidBridge &&
                    (cat === 'windows' || cat === 'linux') &&
                    Boolean(onConnectNativeTrackpad);
                  const isBusy = connectingAssetId === a.id;
                  const orgPills = orgGroupsByAssetId.get(a.id) || [];
                  const subtitle = isSelf
                    ? `${platformLabel(a)} · 本机${a.virtual_ip ? ` · ${a.virtual_ip}` : ''}`
                    : a.is_primary_node
                      ? `${platformLabel(a)}${canStream ? ' · 可远控' : ''}${a.virtual_ip ? ` · ${a.virtual_ip}` : ''}`
                      : `${a.target_host || '127.0.0.1'}:${a.target_port || '-'} · ${a.kind.toUpperCase()}`;

                  return (
                    <div
                      key={a.id}
                      role="button"
                      tabIndex={0}
                      onClick={() => setSheetAsset(a)}
                      onKeyDown={(e) => {
                        if (e.target !== e.currentTarget) return;
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setSheetAsset(a);
                        }
                      }}
                      className="flex min-h-[72px] items-center justify-between gap-3 rounded-2xl border border-border/65 bg-card px-3.5 py-3 shadow-sm transition-transform active:scale-[0.985]"
                    >
                      <div className="flex min-w-0 flex-1 items-center gap-3">
                        <DeviceAvatar asset={a} />
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5">
                            <span className="truncate text-[15px] font-semibold leading-snug text-foreground">
                              {a.alias || a.name}
                            </span>
                            {a.is_primary_node && (
                              <PlatformBadge
                                platform={a.host_platform}
                                kind={a.kind}
                                isPrimaryNode={a.is_primary_node}
                                compact
                              />
                            )}
                            {isSelf && (
                              <span className="shrink-0 rounded-md bg-primary/[0.12] px-1.5 py-0.5 text-[10px] font-semibold text-primary">
                                本机
                              </span>
                            )}
                          </div>
                          <div className="mt-0.5 truncate text-xs text-muted-foreground">
                            {subtitle}
                          </div>
                          {(orgPills.length > 0 || (a.tags && a.tags.length > 0)) && (
                            <div className="mt-1 flex flex-wrap items-center gap-1">
                              {orgPills.slice(0, 2).map((grp) => {
                                const style = getGroupColorStyle(grp.color);
                                return (
                                  <span
                                    key={grp.id}
                                    className={cn(
                                      'inline-flex max-w-[100px] items-center gap-1 rounded border px-1.5 py-0 text-[10px] font-medium leading-[16px]',
                                      style.badge,
                                    )}
                                  >
                                    <span className={cn('h-1.5 w-1.5 shrink-0 rounded-full', style.dot)} />
                                    <span className="truncate">{grp.name}</span>
                                  </span>
                                );
                              })}
                              {orgPills.length > 2 && (
                                <span className="rounded border border-border/70 bg-muted/60 px-1 py-0 font-mono text-[10px] leading-[16px] text-muted-foreground">
                                  +{orgPills.length - 2}
                                </span>
                              )}
                              {(a.tags || []).slice(0, 2).map((tag) => {
                                const style = getTagColorStyle(tag);
                                return (
                                  <span
                                    key={`m-card-tag-${tag}`}
                                    className={cn(
                                      'inline-flex max-w-[90px] items-center gap-0.5 rounded border px-1.5 py-0 text-[10px] font-medium leading-[16px]',
                                      style.badge,
                                    )}
                                  >
                                    <Hash className="h-2 w-2 shrink-0 opacity-75" />
                                    <span className="truncate">{tag}</span>
                                  </span>
                                );
                              })}
                              {(a.tags || []).length > 2 && (
                                <span className="rounded border border-border/70 bg-muted/60 px-1 py-0 font-mono text-[10px] leading-[16px] text-muted-foreground">
                                  +{(a.tags || []).length - 2}
                                </span>
                              )}
                            </div>
                          )}
                        </div>
                      </div>

                      {canStream ? (
                        <div className="flex shrink-0 items-center gap-1.5">
                          {canTrackpad && (
                            <button
                              type="button"
                              disabled={isBusy}
                              onClick={(e) => {
                                e.stopPropagation();
                                void triggerTrackpadConnect(a);
                              }}
                              aria-label="无线键鼠"
                              title="无线键鼠（无画面）"
                              className="flex h-10 shrink-0 items-center justify-center gap-1 rounded-xl border border-border/70 bg-secondary/85 px-2.5 text-[12.5px] font-semibold text-foreground transition-transform active:scale-95 disabled:opacity-60"
                            >
                              <Keyboard className="h-4 w-4 text-primary" />
                              <span>键鼠</span>
                            </button>
                          )}
                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={(e) => {
                              e.stopPropagation();
                              void triggerPrimaryConnect(a);
                            }}
                            className="flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-xl bg-primary px-3.5 text-[13px] font-semibold text-primary-foreground shadow-sm transition-transform active:scale-95 disabled:opacity-70"
                          >
                            {isBusy ? (
                              <Loader2 className="h-4 w-4 animate-spin" />
                            ) : (
                              <MonitorPlay className="h-4 w-4" />
                            )}
                            <span>{isBusy ? '连接中' : '控机'}</span>
                          </button>
                        </div>
                      ) : isSelf ? (
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            setMobileTab('this-device');
                          }}
                          className="flex h-9 shrink-0 items-center gap-1 rounded-xl bg-secondary px-3 text-xs font-medium text-secondary-foreground active:scale-95"
                        >
                          <span>状态</span>
                          <ChevronRight className="h-3.5 w-3.5 opacity-60" />
                        </button>
                      ) : (
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            void triggerPrimaryConnect(a);
                          }}
                          className="flex h-10 shrink-0 items-center gap-1 rounded-xl bg-secondary px-3.5 text-[13px] font-medium text-secondary-foreground active:scale-95"
                        >
                          <span>打开</span>
                          <ChevronRight className="h-4 w-4 opacity-60" />
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            )}

            {/* Collapsible Offline Devices */}
            {offlineList.length > 0 && (
              <div className="pt-1">
                <button
                  type="button"
                  onClick={() => setOfflineExpanded((v) => !v)}
                  className="flex h-10 w-full items-center justify-between rounded-xl px-2 text-xs font-medium text-muted-foreground active:bg-accent/50"
                >
                  <span>离线设备 ({offlineList.length})</span>
                  {offlineExpanded ? (
                    <ChevronDown className="h-4 w-4" />
                  ) : (
                    <ChevronRight className="h-4 w-4" />
                  )}
                </button>
                {offlineExpanded && (
                  <div className="mt-1.5 grid grid-cols-1 gap-2 opacity-70 md:grid-cols-2 md:gap-3">
                    {offlineList.map((a) => {
                      const orgPills = orgGroupsByAssetId.get(a.id) || [];
                      return (
                        <div
                          key={a.id}
                          role="button"
                          tabIndex={0}
                          onClick={() => setSheetAsset(a)}
                          onKeyDown={(e) => {
                            if (e.target !== e.currentTarget) return;
                            if (e.key === 'Enter' || e.key === ' ') {
                              e.preventDefault();
                              setSheetAsset(a);
                            }
                          }}
                          className="flex min-h-[64px] items-center justify-between gap-3 rounded-2xl border border-border/50 bg-card/70 px-3.5 py-2.5 active:scale-[0.985]"
                        >
                          <div className="flex min-w-0 flex-1 items-center gap-3">
                            <DeviceAvatar asset={a} />
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1.5">
                                <span className="truncate text-[14px] font-medium text-foreground">
                                  {a.alias || a.name}
                                </span>
                                {a.is_primary_node && (
                                  <PlatformBadge
                                    platform={a.host_platform}
                                    kind={a.kind}
                                    isPrimaryNode={a.is_primary_node}
                                    compact
                                  />
                                )}
                              </div>
                              <div className="mt-0.5 truncate text-xs text-muted-foreground">
                                {platformLabel(a)} · 已离线{a.virtual_ip ? ` · ${a.virtual_ip}` : ''}
                              </div>
                              {(orgPills.length > 0 || (a.tags && a.tags.length > 0)) && (
                                <div className="mt-1 flex flex-wrap items-center gap-1">
                                  {orgPills.slice(0, 2).map((grp) => {
                                    const style = getGroupColorStyle(grp.color);
                                    return (
                                      <span
                                        key={grp.id}
                                        className={cn(
                                          'inline-flex max-w-[100px] items-center gap-1 rounded border px-1.5 py-0 text-[10px] font-medium leading-[16px]',
                                          style.badge,
                                        )}
                                      >
                                        <span className={cn('h-1.5 w-1.5 shrink-0 rounded-full', style.dot)} />
                                        <span className="truncate">{grp.name}</span>
                                      </span>
                                    );
                                  })}
                                  {orgPills.length > 2 && (
                                    <span className="rounded border border-border/70 bg-muted/60 px-1 py-0 font-mono text-[10px] leading-[16px] text-muted-foreground">
                                      +{orgPills.length - 2}
                                    </span>
                                  )}
                                  {(a.tags || []).slice(0, 2).map((tag) => {
                                    const style = getTagColorStyle(tag);
                                    return (
                                      <span
                                        key={`m-off-tag-${tag}`}
                                        className={cn(
                                          'inline-flex max-w-[90px] items-center gap-0.5 rounded border px-1.5 py-0 text-[10px] font-medium leading-[16px]',
                                          style.badge,
                                        )}
                                      >
                                        <Hash className="h-2 w-2 shrink-0 opacity-75" />
                                        <span className="truncate">{tag}</span>
                                      </span>
                                    );
                                  })}
                                </div>
                              )}
                            </div>
                          </div>
                          <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground/60" />
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {/* ══════════ TAB 2: NETWORK & TUNNELS ══════════ */}
        {mobileTab === 'network' && (
          <div className="mx-auto max-w-lg space-y-4 md:max-w-3xl">
            {/* Hero TUN Virtual NIC Switch Card */}
            {tunBridgeReady && (
              <div
                className={cn(
                  'rounded-2xl border p-4 shadow-sm transition-colors',
                  tunActive
                    ? 'border-emerald-500/35 bg-emerald-500/[0.06]'
                    : 'border-border/65 bg-card',
                )}
              >
                <div className="flex items-center justify-between gap-3">
                  <div className="flex min-w-0 items-center gap-3">
                    <div
                      className={cn(
                        'flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl',
                        tunActive
                          ? 'bg-emerald-500/20 text-emerald-500'
                          : 'bg-muted text-muted-foreground',
                      )}
                    >
                      <Shield className="h-6 w-6" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[16px] font-semibold">虚拟内网网卡 (TUN)</div>
                      <div className="mt-0.5 text-xs text-muted-foreground">
                        {tunActive
                          ? `已加密入网 · ${effectiveVip || '10.123.45.x'}`
                          : '未开启 · 远程控制仍可自动直连'}
                      </div>
                    </div>
                  </div>
                  <MobileSwitch
                    checked={tunActive}
                    onToggle={() => onToggleTun(tunActive, effectiveVip)}
                    ariaLabel="开关虚拟网卡 TUN"
                  />
                </div>
                {effectiveVip && (
                  <div className="mt-3 flex items-center justify-between rounded-xl bg-background/70 px-3 py-2 text-xs">
                    <span className="text-muted-foreground">本机虚拟 IP</span>
                    <button
                      type="button"
                      onClick={() => onCopyText('mob-vip', effectiveVip)}
                      className="flex items-center gap-1.5 font-mono font-medium text-foreground active:opacity-70"
                    >
                      <span>{effectiveVip}</span>
                      <Copy className="h-3.5 w-3.5 text-muted-foreground" />
                    </button>
                  </div>
                )}
                {androidHostStatus?.tun_error && (
                  <div className="mt-2.5 rounded-xl bg-destructive/10 px-3 py-2 text-xs text-destructive">
                    {androidHostStatus.tun_error}
                  </div>
                )}
              </div>
            )}

            {/* Live Interactive Network Topology Card */}
            <NetworkTopologyGraph
              compact
              accessKey={accessKey}
              localToken={localToken}
              isLocalMobileMode={isLocalMobileMode}
              clientIsLocal={clientIsLocal || isLocalMobileMode}
              selfNodeId={localMobileNodeId}
              domainId={domainId}
              relayAddrs={relayAddrs}
              assets={assets}
              onOpenFullTopology={() => onOpenSystemView('topology')}
              onOpenAssetById={(aid) => {
                const matched = assets.find((x) => x.id === aid);
                if (matched) onOpenAssetDetail(matched);
              }}
            />

            {/* Network & Tunnels Grid (purely network-scoped) */}
            <div>
              <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                网络与隧道工具
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <button
                  type="button"
                  onClick={() => onOpenSystemView('exit')}
                  className="col-span-2 flex items-center justify-between gap-3 rounded-2xl border border-emerald-500/35 bg-emerald-500/[0.06] px-4 py-3.5 text-left shadow-sm transition-transform active:scale-[0.98]"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-emerald-500/20 text-emerald-500">
                      <Globe className="h-5 w-5" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-semibold text-foreground">
                        出口网络与智能分流（Exit Node）
                      </div>
                      <div className="mt-0.5 truncate text-[11.5px] text-muted-foreground">
                        全局 VPN 出口 + SOCKS5 代理 + 子网路由与 geoip:cn 分流
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
                {[
                  {
                    id: 'forwards' as const,
                    title: '端口映射隧道',
                    sub: 'TCP / UDP 无 TUN 转发',
                    icon: ArrowLeftRight,
                    tone: 'bg-primary/15 text-primary',
                  },
                  {
                    id: 'gateway' as const,
                    title: '轻网关反代',
                    sub: '泛域名 · SSL · Spaceship',
                    icon: Globe,
                    tone: 'bg-sky-500/15 text-sky-500',
                  },
                  {
                    id: 'capture' as const,
                    title: '网络抓包（HTTP / HTTPS / TUN PCAP）',
                    sub: 'HTTPS MITM 解密 · 请求重放 · 安卓无模块系统证书 · HAR/PCAP 导出',
                    icon: Radar,
                    tone: 'bg-amber-500/15 text-amber-500',
                    span2: true,
                  },
                ].map((tool) => {
                  const Icon = tool.icon;
                  return (
                    <button
                      key={tool.id}
                      type="button"
                      onClick={() => onOpenSystemView(tool.id)}
                      className={cn(
                        'flex flex-col items-start gap-2.5 rounded-2xl border border-border/65 bg-card p-4 text-left shadow-sm transition-transform active:scale-[0.97]',
                        'span2' in tool && tool.span2 && 'col-span-2 flex-row items-center gap-3 py-3.5',
                      )}
                    >
                      <div
                        className={cn(
                          'flex h-10 w-10 items-center justify-center rounded-xl',
                          tool.tone,
                        )}
                      >
                        <Icon className="h-5 w-5" />
                      </div>
                      <div>
                        <div className="text-[14px] font-semibold text-foreground">{tool.title}</div>
                        <div className="mt-0.5 text-[11.5px] leading-snug text-muted-foreground">
                          {tool.sub}
                        </div>
                      </div>
                    </button>
                  );
                })}
                <button
                  type="button"
                  onClick={() => onOpenSystemView('topology')}
                  className="col-span-2 flex items-center justify-between gap-3 rounded-2xl border border-border/65 bg-card px-4 py-3.5 text-left shadow-sm transition-transform active:scale-[0.98]"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-emerald-500/15 text-emerald-500">
                      <Network className="h-5 w-5" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-semibold text-foreground">
                        网络拓扑与设备互联
                      </div>
                      <div className="mt-0.5 truncate text-[11.5px] text-muted-foreground">
                        实时链路拓扑图、P2P/Relay 延时与 Mesh 分组规则
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
              </div>
            </div>

            {/* Service Endpoints Shortcuts */}
            {serviceAssets.length > 0 && (
              <div>
                <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                  已接入服务端点 ({serviceAssets.length})
                </div>
                <div className="divide-y divide-border/50 overflow-hidden rounded-2xl border border-border/65 bg-card">
                  {serviceAssets.map((s) => (
                    <button
                      key={s.id}
                      type="button"
                      onClick={() => onOpenAssetDetail(s)}
                      className="flex min-h-[60px] w-full items-center justify-between gap-3 px-4 py-2.5 text-left active:bg-accent/50"
                    >
                      <div className="flex min-w-0 items-center gap-3">
                        <DeviceAvatar asset={s} />
                        <div className="min-w-0">
                          <div className="truncate text-[14px] font-medium">{s.alias || s.name}</div>
                          <div className="truncate font-mono text-xs text-muted-foreground">
                            {s.target_host || '127.0.0.1'}:{s.target_port || '-'}
                          </div>
                        </div>
                      </div>
                      <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                    </button>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}

        {/* ══════════ TAB 3: THIS DEVICE (HOST CONSOLE) ══════════ */}
        {mobileTab === 'this-device' && (
          <div className="mx-auto max-w-lg space-y-4 md:max-w-3xl">
            {/* Host Hero Status Card */}
            <div className={cn('rounded-2xl border p-4 shadow-sm', hostStatusMeta.ring)}>
              <div className="flex items-start justify-between gap-3">
                <div className="flex items-center gap-3">
                  <div className="flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl bg-background/80 shadow-sm">
                    {hasHarmonyBridge ? (
                      <HarmonyLogo className={cn('h-6 w-6', hostStatusMeta.tone)} />
                    ) : (
                      <Smartphone className={cn('h-6 w-6', hostStatusMeta.tone)} />
                    )}
                  </div>
                  <div>
                    <div className="flex items-center gap-2">
                      <span className={cn('h-2 w-2 rounded-full', hostStatusMeta.dot)} />
                      <span className="text-[15px] font-semibold">{hostStatusMeta.label}</span>
                    </div>
                    <div className="mt-0.5 text-xs text-muted-foreground">{hostStatusMeta.sub}</div>
                  </div>
                </div>
              </div>

              {localMobileNodeCode && (
                <div className="mt-4 flex items-center justify-between rounded-xl bg-background/75 px-3.5 py-2.5">
                  <div>
                    <div className="text-[11px] text-muted-foreground">本机识别码</div>
                    <div className="font-mono text-base font-bold tracking-wider text-foreground">
                      {formatCode(localMobileNodeCode)}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => onCopyText('self-code', localMobileNodeCode)}
                    className="flex h-9 items-center gap-1.5 rounded-xl bg-secondary px-3 text-xs font-medium text-secondary-foreground active:scale-95"
                  >
                    <Copy className="h-3.5 w-3.5" />
                    <span>复制</span>
                  </button>
                </div>
              )}
            </div>

            {/* Host Controls & Permissions Checklist */}
            <div>
              <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                被控能力与系统权限
              </div>
              <div className="divide-y divide-border/50 overflow-hidden rounded-2xl border border-border/65 bg-card">
                {/* Privileged Shell Engine Row (No Screen-Recording Dialog) */}
                {hasAndroidBridge && (
                  <button
                    type="button"
                    onClick={() => onBoostShellEngine?.()}
                    className="flex min-h-[64px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="text-[14.5px] font-medium">免录屏特权引擎 (UID 2000)</div>
                      <div className="mt-0.5 text-xs text-muted-foreground">
                        {androidHostStatus?.shell_engine
                          ? `运行中${androidHostStatus.shell_boost_method ? ` (${androidHostStatus.shell_boost_method})` : ''} · 免录屏弹窗、支持独立应用小窗与息屏控机`
                          : androidHostStatus?.shizuku_available
                            ? androidHostStatus.shizuku_granted
                              ? 'Shizuku 已授权，点此立即唤醒免录屏引擎'
                              : '检测到 Shizuku，点此授权并自动开启免录屏模式'
                            : androidHostStatus?.root_detected
                              ? '检测到 Root (su)，点此尝试自动启动免录屏引擎'
                              : '支持 Shizuku / Root 免电脑自启，或由电脑 ADB 自动拉起'}
                      </div>
                    </div>
                    {androidHostStatus?.shell_engine ? (
                      <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-500">
                        <Check className="h-3.5 w-3.5" />
                        已就绪
                      </span>
                    ) : (
                      <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-sky-500/15 px-2.5 py-1 text-xs font-medium text-sky-500">
                        {androidHostStatus?.shizuku_available && !androidHostStatus?.shizuku_granted
                          ? '授权启动'
                          : '一键唤醒'}
                        <ChevronRight className="h-3.5 w-3.5" />
                      </span>
                    )}
                  </button>
                )}

                {/* AI Agent Sovereignty Controls */}
                {hasAndroidBridge && onUpdateAiPolicy && (
                  <>
                    <div className="flex min-h-[64px] items-center justify-between gap-3 px-4 py-3">
                      <div className="min-w-0 flex-1">
                        <div className="text-[14.5px] font-medium">允许 AI Agent 操控本机</div>
                        <div className="mt-0.5 text-xs text-muted-foreground">
                          {androidHostStatus?.allow_ai_agent !== false
                            ? '已开放零信任 Agent 操控，支持虚拟屏悬浮小窗围观与手势动效'
                            : '已关闭，所有 AI 自动化请求将被本机拦截'}
                        </div>
                      </div>
                      <MobileSwitch
                        checked={androidHostStatus?.allow_ai_agent !== false}
                        onToggle={() =>
                          onUpdateAiPolicy(
                            !(androidHostStatus?.allow_ai_agent !== false),
                            androidHostStatus?.agent_virtual_only !== false,
                          )
                        }
                        ariaLabel="允许 AI Agent 操控本机"
                      />
                    </div>
                    {androidHostStatus?.allow_ai_agent !== false && (
                      <div className="flex min-h-[60px] items-center justify-between gap-3 bg-muted/20 px-4 py-3">
                        <div className="min-w-0 flex-1">
                          <div className="text-[14px] font-medium">AI 仅限独立虚拟屏（不打扰主屏）</div>
                          <div className="mt-0.5 text-xs text-muted-foreground">
                            开启后 AI 只能在后台虚拟屏与悬浮小窗内点击滑动，禁止触碰主屏
                          </div>
                        </div>
                        <MobileSwitch
                          checked={androidHostStatus?.agent_virtual_only !== false}
                          onToggle={() =>
                            onUpdateAiPolicy(
                              true,
                              !(androidHostStatus?.agent_virtual_only !== false),
                            )
                          }
                          ariaLabel="AI 仅限独立虚拟屏"
                        />
                      </div>
                    )}
                  </>
                )}

                {/* Screen Share & Android Permissions (Android only) */}
                {hasAndroidBridge && (
                  <>
                    {/* Screen Share Toggle */}
                    <div className="flex min-h-[64px] items-center justify-between gap-3 px-4 py-3">
                      <div className="min-w-0 flex-1">
                        <div className="text-[14.5px] font-medium">录屏投射被控</div>
                        <div className="mt-0.5 text-xs text-muted-foreground">
                          {androidHostStatus?.shell_engine
                            ? '已由 Shell 特权引擎免弹窗接管，无需手动开启'
                            : androidHostStatus?.sharing
                              ? '正在共享当前手机画面'
                              : '无 ADB 特权时可手动开启屏幕共享'}
                        </div>
                      </div>
                      <MobileSwitch
                        checked={Boolean(androidHostStatus?.sharing)}
                        onToggle={() => onToggleScreenShare(Boolean(androidHostStatus?.sharing))}
                        ariaLabel="开关录屏被控"
                      />
                    </div>

                    {/* Accessibility Permission Row */}
                    <button
                      type="button"
                      onClick={onOpenAccessibilitySettings}
                      className="flex min-h-[60px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="text-[14.5px] font-medium">无障碍远程触控</div>
                        <div className="mt-0.5 text-xs text-muted-foreground">
                          允许主控端滑动、点击、输入文字和返回主页
                        </div>
                      </div>
                      {androidHostStatus?.accessibility_enabled ? (
                        <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-500">
                          <Check className="h-3.5 w-3.5" />
                          已开启
                        </span>
                      ) : (
                        <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-amber-500/15 px-2.5 py-1 text-xs font-medium text-amber-500">
                          去开启
                          <ChevronRight className="h-3.5 w-3.5" />
                        </span>
                      )}
                    </button>

                    {/* Overlay Permission Row */}
                    <button
                      type="button"
                      onClick={onOpenOverlaySettings}
                      className="flex min-h-[60px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="text-[14.5px] font-medium">悬浮窗显示权限</div>
                        <div className="mt-0.5 text-xs text-muted-foreground">
                          后台保持被控通知与远端操作指示
                        </div>
                      </div>
                      {androidHostStatus?.overlay_granted ? (
                        <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-500">
                          <Check className="h-3.5 w-3.5" />
                          已授权
                        </span>
                      ) : (
                        <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-amber-500/15 px-2.5 py-1 text-xs font-medium text-amber-500">
                          去授权
                          <ChevronRight className="h-3.5 w-3.5" />
                        </span>
                      )}
                    </button>
                  </>
                )}

                {/* HarmonyOS Native Capabilities Summary */}
                {hasHarmonyBridge && (
                  <div className="flex min-h-[60px] items-center justify-between gap-3 px-4 py-3">
                    <div className="min-w-0 flex-1">
                      <div className="text-[14.5px] font-medium">
                        高清远程控制（{isHarmonyTablet ? '平板模式' : '手机模式'}）
                      </div>
                      <div className="mt-0.5 text-xs text-muted-foreground">
                        支持高清低延迟画面、声音同步与外接键鼠
                      </div>
                    </div>
                    <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-500">
                      <Check className="h-3.5 w-3.5" />
                      已启用
                    </span>
                  </div>
                )}

                {/* TUN Quick Mirror */}
                {tunBridgeReady && (
                  <div className="flex min-h-[60px] items-center justify-between gap-3 px-4 py-3">
                    <div className="min-w-0 flex-1">
                      <div className="text-[14.5px] font-medium">本机虚拟网卡 TUN</div>
                      <div className="mt-0.5 font-mono text-xs text-muted-foreground">
                        {tunActive
                          ? `已开启 · ${effectiveVip || '10.123.45.x'}`
                          : effectiveVip
                            ? `未开启 · VIP ${effectiveVip}`
                            : '未开启'}
                      </div>
                    </div>
                    <MobileSwitch
                      checked={tunActive}
                      onToggle={() => onToggleTun(tunActive, effectiveVip)}
                      ariaLabel="开关本机 TUN"
                    />
                  </div>
                )}
              </div>
            </div>

            {/* Node Details Card */}
            <div className="divide-y divide-border/50 overflow-hidden rounded-2xl border border-border/65 bg-card text-xs">
              <div className="flex items-center justify-between px-4 py-3">
                <span className="text-muted-foreground">组网域</span>
                <span className="font-mono font-medium">{domainId || 'personal.astmora.local'}</span>
              </div>
              {localMobileNodeId && (
                <button
                  type="button"
                  onClick={() => onCopyText('self-nid', localMobileNodeId)}
                  className="flex w-full items-center justify-between px-4 py-3 active:bg-accent/40"
                >
                  <span className="text-muted-foreground">节点 ID</span>
                  <span className="flex items-center gap-1.5 font-mono text-foreground">
                    <span>
                      {localMobileNodeId.length > 20
                        ? `${localMobileNodeId.slice(0, 10)}…${localMobileNodeId.slice(-6)}`
                        : localMobileNodeId}
                    </span>
                    <Copy className="h-3.5 w-3.5 text-muted-foreground" />
                  </span>
                </button>
              )}
              {effectiveVip && (
                <div className="flex items-center justify-between px-4 py-3">
                  <span className="text-muted-foreground">虚拟 IP</span>
                  <span className="font-mono font-medium">{effectiveVip}</span>
                </div>
              )}
            </div>
          </div>
        )}

        {/* ══════════ TAB 4: SETTINGS ══════════ */}
        {mobileTab === 'settings' && (
          <div className="mx-auto max-w-lg space-y-5 md:max-w-3xl">
            {/* Streaming Quality & FPS */}
            <div>
              <div className="mb-2 flex items-center gap-1.5 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                <Sliders className="h-3.5 w-3.5" />
                <span>画面与清晰度</span>
              </div>
              <div className="space-y-4 rounded-2xl border border-border/65 bg-card p-4">
                <div>
                  <div className="mb-2 text-xs font-medium text-muted-foreground">默认清晰度策略</div>
                  <div className="grid grid-cols-2 gap-2">
                    {QUALITY_OPTIONS.map((opt) => {
                      const active = qualityPreset === opt.id;
                      return (
                        <button
                          key={opt.id}
                          type="button"
                          onClick={() => onQualityPresetChange(opt.id)}
                          className={cn(
                            'flex flex-col items-start rounded-xl border p-3 text-left transition-all active:scale-[0.98]',
                            active
                              ? 'border-primary bg-primary/10 text-foreground'
                              : 'border-border/60 bg-background/50 text-muted-foreground',
                          )}
                        >
                          <div className="flex w-full items-center justify-between">
                            <span className="text-[13.5px] font-semibold text-foreground">
                              {opt.title}
                            </span>
                            {active && <Check className="h-4 w-4 text-primary" />}
                          </div>
                          <span className="mt-0.5 text-[11px] leading-snug text-muted-foreground">
                            {opt.sub}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div className="border-t border-border/50 pt-3.5">
                  <div className="mb-2 text-xs font-medium text-muted-foreground">全局默认帧率（单台设备可在设备菜单独立覆盖）</div>
                  <div className="grid grid-cols-5 gap-1.5">
                    {([30, 60, 90, 120, 144] as const).map((f) => {
                      const active = targetFps === f;
                      return (
                        <button
                          key={f}
                          type="button"
                          onClick={() => onTargetFpsChange(f)}
                          className={cn(
                            'flex h-11 flex-col items-center justify-center rounded-xl border text-[12.5px] font-semibold transition-all active:scale-95',
                            active
                              ? 'border-primary bg-primary text-primary-foreground'
                              : 'border-border/60 bg-background/50 text-muted-foreground',
                          )}
                        >
                          <span>{f}</span>
                          <span className="text-[10px] font-normal opacity-80">FPS</span>
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div className="border-t border-border/50 pt-3.5">
                  <div className="mb-2 text-xs font-medium text-muted-foreground">画面填充（消除黑边）</div>
                  <div className="grid grid-cols-3 gap-2">
                    {FIT_MODE_OPTIONS.map((opt) => {
                      const active = fitMode === opt.id;
                      return (
                        <button
                          key={opt.id}
                          type="button"
                          onClick={() => onFitModeChange(opt.id)}
                          className={cn(
                            'flex flex-col items-center justify-center rounded-xl border px-2 py-2.5 text-center transition-all active:scale-95',
                            active
                              ? 'border-primary bg-primary/[0.12] text-foreground'
                              : 'border-border/60 bg-background/50 text-muted-foreground',
                          )}
                        >
                          <span className="text-[12.5px] font-semibold text-foreground">{opt.title}</span>
                          <span className="mt-0.5 text-[10px] text-muted-foreground">{opt.sub}</span>
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div className="border-t border-border/50 pt-3.5">
                  <div className="mb-2 text-xs font-medium text-muted-foreground">
                    远端分辨率（连控电脑时生效，控机中也可随时切换）
                  </div>
                  {streamPrefs ? (
                    <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 md:grid-cols-4">
                      {STREAM_RESOLUTION_OPTIONS.map((opt) => {
                        const active = streamPrefs.resolutionPreset === opt.id;
                        const localRes = opt.id === 'local' ? getLocalScreenResolution() : null;
                        const subText =
                          opt.id === 'local'
                            ? localRes
                              ? `${localRes.width}×${localRes.height}`
                              : opt.sub
                            : opt.id === 'auto' || opt.id === 'native'
                              ? opt.sub
                              : opt.id.replace('x', '×');
                        return (
                          <button
                            key={opt.id}
                            type="button"
                            onClick={() => streamPrefs.updateResolutionPreset(opt.id)}
                            className={cn(
                              'flex flex-col items-start rounded-xl border px-3 py-2.5 text-left transition-all active:scale-[0.98]',
                              active
                                ? 'border-primary bg-primary/[0.12] text-foreground'
                                : 'border-border/60 bg-background/50 text-muted-foreground',
                            )}
                          >
                            <div className="flex w-full items-center justify-between gap-1">
                              <span className="truncate text-[12.5px] font-semibold text-foreground">
                                {opt.short}
                              </span>
                              {active && <Check className="h-3.5 w-3.5 shrink-0 text-primary" />}
                            </div>
                            <span className="mt-0.5 line-clamp-1 text-[10.5px] text-muted-foreground">
                              {subText}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  ) : (
                    <div className="flex items-center justify-between">
                      <div className="min-w-0 pr-3">
                        <div className="text-[14px] font-medium">自动匹配本机分辨率</div>
                        <div className="text-[11.5px] text-muted-foreground">
                          连控电脑时按本机屏幕比例调整远端分辨率，消除黑边
                        </div>
                      </div>
                      <MobileSwitch
                        checked={autoResolution}
                        onToggle={onToggleAutoResolution}
                        ariaLabel="自动匹配本机分辨率"
                      />
                    </div>
                  )}
                </div>

                <div className="flex items-center justify-between border-t border-border/50 pt-3.5">
                  <div className="flex items-center gap-2.5">
                    {streamAudioMode !== 'host' ? (
                      <Volume2 className="h-[18px] w-[18px] text-primary" />
                    ) : (
                      <VolumeX className="h-[18px] w-[18px] text-muted-foreground" />
                    )}
                    <div>
                      <div className="text-[14px] font-medium">同步远端声音</div>
                      <div className="text-[11.5px] text-muted-foreground">
                        远程控制时将对方声音同步到本机
                      </div>
                    </div>
                  </div>
                  <MobileSwitch
                    checked={streamAudioMode !== 'host'}
                    onToggle={onToggleAudioMode}
                    ariaLabel="同步远端声音"
                  />
                </div>
              </div>
            </div>

            {/* Appearance */}
            <div>
              <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                外观与主题
              </div>
              <div className="space-y-4 rounded-2xl border border-border/65 bg-card p-4">
                <div className="grid grid-cols-2 gap-2">
                  <button
                    type="button"
                    onClick={() => onThemeModeChange('dark')}
                    className={cn(
                      'flex h-11 items-center justify-center gap-2 rounded-xl border text-[13.5px] font-medium transition-all active:scale-95',
                      themeMode === 'dark'
                        ? 'border-primary bg-primary/[0.12] text-foreground'
                        : 'border-border/60 text-muted-foreground',
                    )}
                  >
                    <Moon className="h-4 w-4" />
                    <span>深色 OLED</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => onThemeModeChange('light')}
                    className={cn(
                      'flex h-11 items-center justify-center gap-2 rounded-xl border text-[13.5px] font-medium transition-all active:scale-95',
                      themeMode === 'light'
                        ? 'border-primary bg-primary/[0.12] text-foreground'
                        : 'border-border/60 text-muted-foreground',
                    )}
                  >
                    <Sun className="h-4 w-4" />
                    <span>浅色明亮</span>
                  </button>
                </div>

                <div className="flex items-center justify-between pt-1">
                  <span className="text-xs text-muted-foreground">主题强调色</span>
                  <div className="flex items-center gap-2.5">
                    {COLOR_SWATCHES.map((s) => {
                      const active = themeColor === s.id;
                      return (
                        <button
                          key={s.id}
                          type="button"
                          onClick={() => onThemeColorChange(s.id)}
                          aria-label={s.label}
                          className={cn(
                            'flex h-8 w-8 items-center justify-center rounded-full transition-transform active:scale-90',
                            s.dot,
                            active && 'ring-2 ring-foreground ring-offset-2 ring-offset-card',
                          )}
                        >
                          {active && <Check className="h-4 w-4 text-white" />}
                        </button>
                      );
                    })}
                  </div>
                </div>
              </div>
            </div>

            {/* App Version & In-App Self-Update (Android & HarmonyOS NEXT) */}
            {hasMobileUpdateBridge && appVersion ? (
              <div>
                <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                  应用版本与更新
                </div>
                <div className="space-y-3 rounded-2xl border border-border/65 bg-card p-4">
                  <div className="flex items-center justify-between gap-2">
                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="text-[14.5px] font-semibold">
                          MoraLink v{appVersion.version_name}
                        </span>
                        <span className="rounded-full bg-secondary px-2 py-0.5 font-mono text-[11px] text-muted-foreground">
                          Build {appVersion.version_code}
                        </span>
                      </div>
                      <div className="mt-0.5 text-[11.5px] text-muted-foreground">
                        {updateCheck.latest?.has_update
                          ? `发现新版本 v${updateCheck.latest.version_name} (Build ${updateCheck.latest.version_code}) · ${formatUpdateBytes(updateCheck.latest.size_bytes)}`
                          : updateCheck.error
                            ? updateCheck.error
                            : updateCheck.lastCheckedAt > 0
                              ? '当前已是最新版本'
                              : `通道：${appVersion.platform}`}
                      </div>
                    </div>
                    <button
                      type="button"
                      disabled={updateCheck.checking}
                      onClick={() => void checkAppUpdate(false)}
                      className="flex h-9 shrink-0 items-center gap-1.5 rounded-xl border border-border/70 bg-background/70 px-3 text-xs font-semibold text-foreground active:scale-95 disabled:opacity-60"
                    >
                      <RefreshCw className={cn('h-3.5 w-3.5', updateCheck.checking && 'animate-spin')} />
                      <span>{updateCheck.checking ? '检查中' : '检查更新'}</span>
                    </button>
                  </div>

                  {updateCheck.latest?.has_update && updateCheck.latest.notes && (
                    <div className="whitespace-pre-wrap rounded-xl border border-border/50 bg-background/60 px-3 py-2 text-xs leading-relaxed text-muted-foreground">
                      {updateCheck.latest.notes}
                    </div>
                  )}

                  {(updateProgress.state === 'downloading' ||
                    updateProgress.state === 'verifying' ||
                    updateProgress.state === 'installing') && (
                    <div className="space-y-1.5">
                      <div className="flex items-center justify-between text-xs text-muted-foreground">
                        <span>{updateProgress.message || '准备更新…'}</span>
                        <span className="font-mono">{updateProgress.progress}%</span>
                      </div>
                      <div className="h-2 w-full overflow-hidden rounded-full bg-secondary">
                        <div
                          className="h-full rounded-full bg-primary transition-all duration-150"
                          style={{ width: `${Math.max(4, Math.min(100, updateProgress.progress))}%` }}
                        />
                      </div>
                    </div>
                  )}

                  {updateProgress.state === 'error' && updateProgress.message && (
                    <div className="rounded-xl border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
                      {updateProgress.message}
                    </div>
                  )}

                  {updateProgress.state === 'need_permission' && (
                    <button
                      type="button"
                      onClick={() => mobileUpdateBridge?.openInstallPermissionSettings?.()}
                      className="flex h-10 w-full items-center justify-center gap-2 rounded-xl border border-amber-500/50 bg-amber-500/15 text-xs font-semibold text-amber-500 active:scale-[0.98]"
                    >
                      <span>前往系统设置允许「安装未知应用」</span>
                    </button>
                  )}

                  {updateCheck.latest?.has_update && (
                    <button
                      type="button"
                      disabled={
                        updateProgress.state === 'downloading' ||
                        updateProgress.state === 'verifying' ||
                        updateProgress.state === 'installing'
                      }
                      onClick={() => {
                        const rel = updateCheck.latest;
                        if (!rel) return;
                        if (mobileUpdateBridge?.downloadAndInstallManifest) {
                          mobileUpdateBridge.downloadAndInstallManifest(JSON.stringify(rel), '');
                        } else if (mobileUpdateBridge?.downloadAndInstallUpdate) {
                          mobileUpdateBridge.downloadAndInstallUpdate(
                            rel.download_url,
                            rel.sha256 || '',
                            '',
                          );
                        } else if (mobileUpdateBridge?.openExternalUrl) {
                          mobileUpdateBridge.openExternalUrl(rel.download_url);
                        } else if (typeof window !== 'undefined') {
                          window.open(rel.download_url, '_blank', 'noopener,noreferrer');
                        }
                      }}
                      className="flex h-11 w-full items-center justify-center gap-2 rounded-xl bg-primary text-[13.5px] font-semibold text-primary-foreground shadow-sm active:scale-[0.98] disabled:opacity-60"
                    >
                      <Download className="h-4 w-4" />
                      <span>
                        {updateProgress.state === 'downloading'
                          ? `正在下载 (${updateProgress.progress}%)`
                          : updateProgress.state === 'verifying'
                            ? '正在校验签名与 SHA-256…'
                            : updateProgress.state === 'installing'
                              ? '正在调起系统安装器…'
                              : `立即下载并更新 v${updateCheck.latest.version_name}`}
                      </span>
                    </button>
                  )}
                </div>
              </div>
            ) : (
              <div>
                <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                  应用版本与客户端下载
                </div>
                <div className="flex items-center justify-between gap-3 rounded-2xl border border-border/65 bg-card p-4">
                  <div className="min-w-0">
                    <div className="text-[14.5px] font-semibold">MoraLink 全端发布中心</div>
                    <div className="mt-0.5 text-[11.5px] text-muted-foreground">
                      下载 Android / 鸿蒙 / Windows / Linux 最新客户端安装包
                    </div>
                  </div>
                  <a
                    href={
                      (typeof window !== 'undefined'
                        ? window.localStorage.getItem('astmora_releases_base_url') || ''
                        : ''
                      ).trim()
                        ? `${(window.localStorage.getItem('astmora_releases_base_url') || '').trim().replace(/\/+$/, '')}/apps/moralink`
                        : 'https://github.com/astmora/astmora-link/releases'
                    }
                    target="_blank"
                    rel="noreferrer"
                    className="flex h-9 shrink-0 items-center gap-1.5 rounded-xl bg-primary px-3 text-xs font-semibold text-primary-foreground active:scale-95"
                  >
                    <Download className="h-3.5 w-3.5" />
                    <span>下载页</span>
                  </a>
                </div>
              </div>
            )}

            {/* AI & Ops Tools */}
            <div>
              <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                AI 与运维工具
              </div>
              <div className="divide-y divide-border/50 overflow-hidden rounded-2xl border border-border/65 bg-card">
                <button
                  type="button"
                  onClick={() => onOpenSystemView('acp')}
                  className="flex min-h-[58px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-primary/15 text-primary">
                      <Radar className="h-[18px] w-[18px]" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-medium text-foreground">ACP 管理</div>
                      <div className="truncate text-[11.5px] text-muted-foreground">
                        查看各台机器的 Claude / Codex / Gemini 等 ACP
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
                <button
                  type="button"
                  onClick={() => onOpenSystemView('skills')}
                  className="flex min-h-[58px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-violet-500/15 text-violet-500">
                      <Bot className="h-[18px] w-[18px]" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-medium text-foreground">AI Skill 与 P2P 控制</div>
                      <div className="truncate text-[11.5px] text-muted-foreground">
                        安装本机 AI Agent Skill · 可视化跨设备执行动作
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
                <button
                  type="button"
                  onClick={() => onOpenSystemView('cluster')}
                  className="flex min-h-[58px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-amber-500/15 text-amber-500">
                      <LayoutGrid className="h-[18px] w-[18px]" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-medium text-foreground">SSH 集群终端</div>
                      <div className="truncate text-[11.5px] text-muted-foreground">
                        批量执行与多机同屏命令
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
              </div>
            </div>

            {/* Security & Credentials */}
            <div>
              <div className="mb-2 px-1 text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                安全与凭据
              </div>
              <div className="divide-y divide-border/50 overflow-hidden rounded-2xl border border-border/65 bg-card">
                <button
                  type="button"
                  onClick={() => onOpenSystemView('credentials')}
                  className="flex min-h-[58px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-sky-500/15 text-sky-500">
                      <Lock className="h-[18px] w-[18px]" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-medium text-foreground">账号与密钥库</div>
                      <div className="truncate text-[11.5px] text-muted-foreground">
                        统一管理 SSH / MySQL / S3 / RDP 账号密码与私钥
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
                <button
                  type="button"
                  onClick={() => onOpenSystemView('keys')}
                  className="flex min-h-[58px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-violet-500/15 text-violet-500">
                      <KeyRound className="h-[18px] w-[18px]" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[14px] font-medium text-foreground">入网访问码</div>
                      <div className="truncate text-[11.5px] text-muted-foreground">
                        签发或吊销设备 Join / Login / Share Key
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
                <button
                  type="button"
                  onClick={() => onOpenSystemView('audit')}
                  className="flex min-h-[58px] w-full items-center justify-between gap-3 px-4 py-3 text-left active:bg-accent/50"
                >
                  <div className="flex min-w-0 items-center gap-3">
                    <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-emerald-500/15 text-emerald-500">
                      <Shield className="h-[18px] w-[18px]" />
                    </div>
                    <div className="min-w-0">
                      <div className="flex items-center gap-2 text-[14px] font-medium text-foreground">
                        <span>策略与安全审计</span>
                        {pendingApprovalsCount > 0 && (
                          <span className="rounded-full border border-amber-500/50 bg-amber-500/15 px-2 py-0.5 text-[10.5px] font-semibold text-amber-500">
                            待审 {pendingApprovalsCount}
                          </span>
                        )}
                      </div>
                      <div className="truncate text-[11.5px] text-muted-foreground">
                        审核中心、全局模型审核器、Allow/Deny 规则与审计流水
                      </div>
                    </div>
                  </div>
                  <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
                </button>
              </div>
            </div>

            {/* Account Actions */}
            {!isLocalMobileMode && (
              <div className="overflow-hidden rounded-2xl border border-border/65 bg-card">
                <button
                  type="button"
                  onClick={onLogout}
                  className="flex min-h-[56px] w-full items-center justify-between px-4 py-3 text-left text-destructive active:bg-destructive/10"
                >
                  <div className="flex items-center gap-3">
                    <LogOut className="h-[18px] w-[18px]" />
                    <span className="text-[14.5px] font-medium">退出登录</span>
                  </div>
                </button>
              </div>
            )}
          </div>
        )}
      </main>

      {/* ── Native-Style Bottom Navigation Bar (phones < 768px) ── */}
      <nav
        aria-label="移动端主导航"
        className={cn(
          'grid h-16 shrink-0 border-t border-border/60 bg-card/95 px-2 backdrop-blur-md md:hidden',
          navItems.length === 4 ? 'grid-cols-4' : 'grid-cols-3',
        )}
      >
        {navItems.map((item) => {
          const Icon = item.icon;
          const active = mobileTab === item.id;
          return (
            <button
              key={item.id}
              type="button"
              onClick={() => setMobileTab(item.id)}
              className="flex flex-col items-center justify-center gap-1 transition-colors active:scale-95"
            >
              <div
                className={cn(
                  'relative flex h-8 w-14 items-center justify-center rounded-full transition-colors',
                  active ? 'bg-primary/15 text-primary' : 'text-muted-foreground',
                )}
              >
                <Icon className="h-5 w-5" />
                {item.badge && (
                  <span className="absolute right-3 top-1.5 h-2 w-2 rounded-full bg-emerald-500" />
                )}
              </div>
              <span
                className={cn(
                  'text-[11px] font-medium leading-none',
                  active ? 'text-primary' : 'text-muted-foreground',
                )}
              >
                {item.label}
              </span>
            </button>
          );
        })}
      </nav>
      </div>

      {/* ── Device Action BottomSheet ── */}
      {sheetAsset && (
        <div
          className="fixed inset-0 z-50 flex items-end justify-center bg-black/60 backdrop-blur-[2px]"
          onClick={() => {
            setSheetAsset(null);
            setSheetParamsOpen(false);
          }}
        >
          <div
            className="animate-mobile-sheet max-h-[86vh] w-full max-w-lg overflow-y-auto rounded-t-3xl border-t border-border/70 bg-card px-5 pb-7 pt-3 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            {/* Drag Handle */}
            <div className="mx-auto mb-4 h-1 w-10 rounded-full bg-muted-foreground/30" />

            {/* Sheet Header */}
            <div className="flex items-center justify-between gap-3 pb-4">
              <div className="flex min-w-0 items-center gap-3">
                <DeviceAvatar asset={sheetAsset} />
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="truncate text-[17px] font-bold text-foreground">
                      {sheetAsset.alias || sheetAsset.name}
                    </span>
                    <PlatformBadge
                      platform={sheetAsset.host_platform}
                      kind={sheetAsset.kind}
                      isPrimaryNode={sheetAsset.is_primary_node}
                    />
                  </div>
                  <div className="mt-0.5 flex items-center gap-2 text-xs text-muted-foreground">
                    <span className={sheetAsset.online ? 'text-emerald-500' : ''}>
                      {sheetAsset.online ? '在线' : '离线'}
                    </span>
                    {sheetAsset.virtual_ip && (
                      <>
                        <span>·</span>
                        <span className="font-mono">{sheetAsset.virtual_ip}</span>
                      </>
                    )}
                  </div>
                  {(() => {
                    const sheetOrgGroups = orgGroupsByAssetId.get(sheetAsset.id) || [];
                    if (sheetOrgGroups.length === 0) return null;
                    return (
                      <div className="mt-1.5 flex flex-wrap items-center gap-1">
                        {sheetOrgGroups.map((grp) => {
                          const style = getGroupColorStyle(grp.color, grp.topology);
                          return (
                            <button
                              key={grp.id}
                              type="button"
                              onClick={() => {
                                setMobileGroupFilter(grp.id);
                                setSheetAsset(null);
                                setSheetParamsOpen(false);
                              }}
                              className={cn(
                                'inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[10.5px] font-medium active:scale-95',
                                style.badge,
                              )}
                            >
                              <span className={cn('h-1.5 w-1.5 shrink-0 rounded-full', style.dot)} />
                              <span className="max-w-[120px] truncate">{grp.name}</span>
                            </button>
                          );
                        })}
                      </div>
                    );
                  })()}
                </div>
              </div>
              {sheetAsset.virtual_ip && (
                <button
                  type="button"
                  onClick={() => onCopyText('sheet-vip', sheetAsset.virtual_ip!)}
                  className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-secondary text-muted-foreground active:scale-95"
                  aria-label="复制 IP"
                >
                  <Copy className="h-4 w-4" />
                </button>
              )}
            </div>

            {/* Action Tiles */}
            {(() => {
              const isSelf = isSelfLoopAsset(sheetAsset);
              const isAndroid = remoteProfile(sheetAsset) === 'android';
              const sheetCat = classifyFilter(sheetAsset);
              const canStream = sheetAsset.is_primary_node && hasBuiltinStream(sheetAsset) && !isSelf;
              const canTrackpad =
                canStream &&
                sheetAsset.online &&
                hasAndroidBridge &&
                (sheetCat === 'windows' || sheetCat === 'linux') &&
                Boolean(onConnectNativeTrackpad);
              const canRdp = supportsRdp(sheetAsset) && !isSelf;

              const secondaryCount =
                (canTrackpad ? 1 : 0) +
                (canStream && sheetAsset.online ? 1 : 0) +
                (isAndroid && sheetAsset.online && !isSelf ? 1 : 0) +
                (canRdp && sheetAsset.online ? 1 : 0) +
                1;

              const sheetHasOverride = streamPrefs?.hasAssetOverride(sheetAsset.id) ?? false;
              const sheetIsDesktop = !isAndroid && remoteProfile(sheetAsset) !== 'harmony';

              return (
                <div className="space-y-2.5">
                  {canStream && sheetAsset.online && hasNativeViewerBridge && (
                    <button
                      type="button"
                      onClick={() => {
                        const target = sheetAsset;
                        setSheetAsset(null);
                        setSheetParamsOpen(false);
                        void triggerPrimaryConnect(target);
                      }}
                      className="flex h-12 w-full items-center justify-center gap-2 rounded-2xl bg-primary px-4 text-[15px] font-semibold text-primary-foreground shadow-sm active:scale-[0.98]"
                    >
                      <MonitorPlay className="h-5 w-5" />
                      <span>开始远程控制</span>
                    </button>
                  )}

                  {canStream && streamPrefs && (
                    <div className="rounded-2xl border border-border/65 bg-background/60 p-2.5">
                      <button
                        type="button"
                        onClick={() => setSheetParamsOpen((v) => !v)}
                        className="flex w-full items-center justify-between gap-2 text-left"
                      >
                        <div className="min-w-0">
                          <div className="flex items-center gap-1.5 text-[12.5px] font-semibold text-foreground">
                            <Sliders className="h-3.5 w-3.5 text-primary" />
                            <span>画面与分辨率设置</span>
                            {sheetHasOverride && (
                              <span className="rounded bg-primary/15 px-1.5 py-0.5 text-[10px] font-medium text-primary">
                                独立
                              </span>
                            )}
                          </div>
                          <div className="mt-0.5 truncate text-[11px] text-muted-foreground">
                            {formatAssetStreamSummary(streamPrefs, sheetAsset.id, sheetIsDesktop)}
                          </div>
                        </div>
                        <ChevronDown
                          className={cn(
                            'h-4 w-4 shrink-0 text-muted-foreground transition-transform',
                            sheetParamsOpen && 'rotate-180',
                          )}
                        />
                      </button>
                      {sheetParamsOpen && (
                        <div className="mt-2.5">
                          <AssetStreamParamsCard
                            assetId={sheetAsset.id}
                            isDesktopTarget={sheetIsDesktop}
                            streamPrefs={streamPrefs}
                            variant="compact"
                            onNotify={(msg) => onNotify(msg)}
                          />
                        </div>
                      )}
                    </div>
                  )}

                  <div className="grid grid-cols-2 gap-2.5">
                    {canTrackpad && (
                      <button
                        type="button"
                        onClick={() => {
                          const target = sheetAsset;
                          setSheetAsset(null);
                          void triggerTrackpadConnect(target);
                        }}
                        className="flex h-14 items-center gap-2.5 rounded-2xl border border-primary/35 bg-primary/[0.08] px-3.5 text-left active:scale-[0.97]"
                      >
                        <Keyboard className="h-[18px] w-[18px] shrink-0 text-primary" />
                        <div className="min-w-0">
                          <div className="text-[13.5px] font-semibold">无线键鼠</div>
                          <div className="text-[11px] text-muted-foreground">无画面 · 触控板键盘</div>
                        </div>
                      </button>
                    )}

                    {canStream && sheetAsset.online && (
                      <button
                        type="button"
                        onClick={() => {
                          const target = sheetAsset;
                          setSheetAsset(null);
                          onConnectWebControl(target);
                        }}
                        className="flex h-14 items-center gap-2.5 rounded-2xl border border-border/65 bg-background/70 px-3.5 text-left active:scale-[0.97]"
                      >
                        <Wifi className="h-[18px] w-[18px] shrink-0 text-primary" />
                        <div className="min-w-0">
                          <div className="text-[13.5px] font-semibold">网页版远控</div>
                          <div className="text-[11px] text-muted-foreground">兼容备用模式</div>
                        </div>
                      </button>
                    )}

                    {isAndroid && sheetAsset.online && !isSelf && (
                      <button
                        type="button"
                        onClick={() => {
                          const target = sheetAsset;
                          setSheetAsset(null);
                          onOpenAndroidApps(target);
                        }}
                        className="flex h-14 items-center gap-2.5 rounded-2xl border border-border/65 bg-background/70 px-3.5 text-left active:scale-[0.97]"
                      >
                        <Layers className="h-[18px] w-[18px] shrink-0 text-violet-500" />
                        <div className="min-w-0">
                          <div className="text-[13.5px] font-semibold">应用分身小窗</div>
                          <div className="text-[11px] text-muted-foreground">后台独立虚拟屏</div>
                        </div>
                      </button>
                    )}

                    {canRdp && sheetAsset.online && (
                      <button
                        type="button"
                        onClick={() => {
                          const target = sheetAsset;
                          setSheetAsset(null);
                          onOpenRdp(target);
                        }}
                        className="flex h-14 items-center gap-2.5 rounded-2xl border border-border/65 bg-background/70 px-3.5 text-left active:scale-[0.97]"
                      >
                        <Monitor className="h-[18px] w-[18px] shrink-0 text-emerald-500" />
                        <div className="min-w-0">
                          <div className="text-[13.5px] font-semibold">RDP 远程桌面</div>
                          <div className="text-[11px] text-muted-foreground">导出或直连 3389</div>
                        </div>
                      </button>
                    )}

                    <button
                      type="button"
                      onClick={() => {
                        const target = sheetAsset;
                        setSheetAsset(null);
                        onOpenAssetDetail(target);
                      }}
                      className={cn(
                        'flex h-14 items-center gap-2.5 rounded-2xl border border-border/65 bg-background/70 px-3.5 text-left active:scale-[0.97]',
                        secondaryCount % 2 === 1 && 'col-span-2',
                      )}
                    >
                      <Terminal className="h-[18px] w-[18px] shrink-0 text-muted-foreground" />
                      <div className="min-w-0">
                        <div className="text-[13.5px] font-semibold">
                          {sheetAsset.is_primary_node ? '终端与详情' : '打开工作台'}
                        </div>
                        <div className="text-[11px] text-muted-foreground">命令 / 能力 / 状态</div>
                      </div>
                    </button>
                  </div>
                </div>
              );
            })()}
          </div>
        </div>
      )}
    </div>
  );
}
