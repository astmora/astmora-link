import type {
  AiSubTabId,
  AssetGroupSummary,
  DesktopActionSpec,
  DesktopActiveTab,
  DesktopAssetSummary,
  DesktopLocalNodeStatus,
  DesktopServerHealth,
  DesktopSystemViewId,
  NetworkSubTabId,
  SecuritySubTabId,
} from '../desktop/types';

export type {
  AiSubTabId,
  AssetGroupSummary,
  NetworkSubTabId,
  SecuritySubTabId,
};
export type ActionSpec = DesktopActionSpec;
export type AssetSummary = DesktopAssetSummary;
export type ServerHealth = DesktopServerHealth;
export type LocalNodeStatus = DesktopLocalNodeStatus;
export type SystemViewId = DesktopSystemViewId;
export type ActiveTab = DesktopActiveTab;

export type AssetOpsLaunchMode = 'ssh' | 'mysql' | 'redis' | 'docker' | 's3' | 'elasticsearch';
export type AssetOpsPaneMode = AssetOpsLaunchMode | 'overview';
export type KindFilterId = 'all' | 'windows' | 'linux' | 'ssh' | 'tablet' | 'phone' | 'db' | 'other';

export interface MintedKeyInfo {
  kind: string;
  key: string;
  id: string;
}

export interface CreatedGroupInfo {
  id: string;
  name: string;
  topology: string;
}

export interface DesktopNodeControlPayload {
  action: 'start' | 'stop' | 'restart' | 'unjoin' | 'set_inbound' | 'set_autostart' | 'set_tun';
  inbound_mode?: string;
  enabled?: boolean;
}

export interface RdpModalDefaults {
  port?: string;
  username?: string;
  domain?: string;
  credentialId?: string;
}

export interface NativeRemoteOptions {
  port?: number;
  title?: string;
  fps?: number;
  bitrateMbps?: number;
  credentialId?: string;
  username?: string;
  password?: string;
  domain?: string;
  fullscreen?: boolean;
}

export interface AndroidHostStatus {
  standby_online?: boolean;
  sharing?: boolean;
  connected?: boolean;
  shell_engine?: boolean;
  shizuku_available?: boolean;
  shizuku_granted?: boolean;
  root_detected?: boolean;
  shell_boost_method?: string;
  shell_boost_error?: string;
  allow_ai_agent?: boolean;
  agent_virtual_only?: boolean;
  accessibility_enabled?: boolean;
  overlay_granted?: boolean;
  node_running?: boolean;
  tun_active?: boolean;
  tun_vip?: string;
  tun_exit_node?: string;
  tun_http_proxy_port?: number;
  sdk_int?: number;
  tun_error?: string;
  tun_prepared?: boolean;
  port?: number;
  enc_width?: number;
  enc_height?: number;
  fps?: number;
  rtt_ms?: number;
  last_error?: string;
}

export interface MobileNativeBridge {
  platform?: 'android' | 'harmonyos';
  deviceKind?: 'phone' | 'tablet';
  getDeviceKind?(): string;
  openViewer(
    addr: string,
    fps: number,
    bitrateMbps: number,
    audioEnabled: boolean,
    virtualDisplayMode: number,
    autoRes: boolean,
  ): void;
  openViewerEx?(
    addr: string,
    fps: number,
    bitrateMbps: number,
    audioEnabled: boolean,
    virtualDisplayMode: number,
    autoRes: boolean,
    targetName: string,
    targetPlatform: string,
    linkLabel: string,
  ): void;
  openTrackpad?(
    addr: string,
    targetName: string,
    targetPlatform: string,
    linkLabel: string,
  ): void;
  startScreenShare?(): void;
  stopScreenShare?(): void;
  boostShellEngine?(): string;
  setAiPolicy?(allowAiAgent: boolean, agentVirtualOnly: boolean): string;
  startTun?(localVip: string, exitNodeId: string): void;
  startTunWithConfig?(configJson: string): void;
  stopTun?(): void;
  getHostStatusJson?(): string;
  openAccessibilitySettings?(): void;
  openOverlaySettings?(): void;
  setSystemBarTheme?(dark: boolean): void;
  getPreferredFitMode?(): number;
  setPreferredFitMode?(fitMode: number): void;
  setPreferredResolution?(width: number, height: number): void;
  getScreenResolutionJson?(): string;
  getAppVersionJson?(): string;
  downloadAndInstallUpdate?(
    downloadUrl: string,
    expectedSha256: string,
    authToken: string,
  ): void;
  downloadAndInstallManifest?(manifestJson: string, authToken: string): void;
  openInstallPermissionSettings?(): void;
  openExternalUrl?(url: string): void;
  getNetcapCertStatusJson?(subjectHashOld: string): string;
  installNetcapUserCert?(pemContent: string): string;
  injectNetcapSystemCertRoot?(pemContent: string, subjectHashOld: string): string;
  removeNetcapSystemCertRoot?(subjectHashOld: string): string;
  setVpnHttpProxyPort?(port: number): string;
  notifyApproval?(title: string, body: string, count: number): void;
}

export function getNativeMobileBridge(): MobileNativeBridge | undefined {
  if (typeof window === 'undefined') return undefined;
  return window.MoraLinkAndroid || window.MoraLinkHarmony;
}

export function hasNativeViewerBridge(): boolean {
  const b = getNativeMobileBridge();
  return Boolean(b && (b.openViewerEx || b.openViewer));
}

export function hasAndroidNativeBridge(): boolean {
  return typeof window !== 'undefined' && Boolean(window.MoraLinkAndroid);
}

export function hasHarmonyNativeBridge(): boolean {
  return typeof window !== 'undefined' && Boolean(window.MoraLinkHarmony);
}

export interface NativeWindowStateSnapshot {
  maximized: boolean;
  focused: boolean;
}

export interface NativeDesktopWindowBridge {
  platform: string;
  frameless: boolean;
  isMaximized: () => boolean;
  isFocused: () => boolean;
  startDrag: () => void;
  startResize: (dir: 'n' | 'nw' | 'ne') => void;
  minimize: () => void;
  toggleMaximize: () => void;
  close: () => void;
  setTheme?: (mode: 'dark' | 'light') => void;
  subscribe?: (fn: (state: NativeWindowStateSnapshot) => void) => () => void;
  onNavKey?: (fn: (dir: 'back' | 'forward') => void) => () => void;
  onDeepLink?: (fn: (url: string) => boolean | void) => () => void;
}

declare global {
  interface Window {
    __MORALINK_LOCAL_TOKEN__?: string;
    __MORALINK_DESKTOP_UNIFIED__?: boolean;
    __MORALINK_NATIVE_WINDOW__?: NativeDesktopWindowBridge;
    __MORALINK_LAN_REMOTE__?: {
      lan_web: boolean;
      host_name: string;
      same_host: boolean;
      authenticated: boolean;
    };
    MoraLinkAndroid?: MobileNativeBridge;
    MoraLinkHarmony?: MobileNativeBridge;
    __astmoraUpdateEvent?: (ev: {
      state: string;
      progress: number;
      message: string;
      downloaded?: number;
      total?: number;
    }) => void;
  }
}

export const SYSTEM_TAB_TITLES: Record<SystemViewId, string> = {
  welcome: '全部资产',
  network: '网络中心',
  ai: 'AI 中心',
  security: '安全与凭据',
  acp: 'ACP 管理',
  exit: '出口网络',
  forwards: '端口映射',
  gateway: '轻网关',
  capture: '网络抓包',
  cluster: 'SSH 集群',
  credentials: '凭据库',
  skills: 'AI Skill',
  keys: '入网访问码',
  topology: '网络拓扑',
  audit: '策略与审计',
  settings: '设置',
};

export interface ResolvedSystemView {
  tabId: 'welcome' | 'network' | 'ai' | 'security' | 'cluster' | 'settings';
  networkSubTab?: NetworkSubTabId;
  aiSubTab?: AiSubTabId;
  securitySubTab?: SecuritySubTabId;
}

export function resolveSystemViewTarget(
  id: SystemViewId,
  isServerConsole: boolean,
): ResolvedSystemView {
  switch (id) {
    case 'network':
      return { tabId: 'network' };
    case 'exit':
    case 'forwards':
    case 'capture':
      return { tabId: 'network', networkSubTab: isServerConsole ? 'gateway' : id };
    case 'topology':
    case 'gateway':
      return { tabId: 'network', networkSubTab: id };
    case 'ai':
      return { tabId: 'ai' };
    case 'acp':
    case 'skills':
      return { tabId: 'ai', aiSubTab: id };
    case 'security':
      return { tabId: 'security' };
    case 'credentials':
    case 'keys':
    case 'audit':
      return { tabId: 'security', securitySubTab: id };
    case 'welcome':
    case 'cluster':
    case 'settings':
      return { tabId: id };
  }
}

export const QUICK_SERVICES: { kind: string; label: string; port: string }[] = [
  { kind: 'ssh', label: 'SSH 主机', port: '22' },
  { kind: 'mysql', label: 'MySQL', port: '3306' },
  { kind: 'postgres', label: 'PostgreSQL', port: '5432' },
  { kind: 'sqlite', label: 'SQLite', port: '' },
  { kind: 'redis', label: 'Redis', port: '6379' },
  { kind: 'docker', label: 'Docker', port: '2375' },
  { kind: 's3', label: 'S3 对象存储', port: '9000' },
  { kind: 'elasticsearch', label: 'Elasticsearch', port: '9200' },
  { kind: 'http', label: 'HTTP 服务', port: '80' },
  { kind: 'iot', label: 'IoT 硬件', port: '1883' },
];

export function formatNodeCode(code?: string): string {
  if (!code) return '-';
  const clean = code.replace(/\s+/g, '');
  return clean.length === 9
    ? `${clean.slice(0, 3)} ${clean.slice(3, 6)} ${clean.slice(6, 9)}`
    : code;
}

export function assetEndpointSummary(a: AssetSummary): string {
  if (a.target_port) {
    const via = a.host_node_id ? '代理节点' : '本地直连';
    return `${a.target_host || '127.0.0.1'}:${a.target_port} · ${via}`;
  }
  return `${a.virtual_ip || '10.123.45.x'} · ${formatNodeCode(a.host_node_code)}`;
}

export function supportsSshWorkbench(asset: AssetSummary): boolean {
  if (asset.kind === 'ssh') return true;
  return ['server', 'nas', 'router', 'desktop', 'edge'].includes(asset.kind.toLowerCase());
}
