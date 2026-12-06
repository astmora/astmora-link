import type { CredentialScope, OpsCredentialView } from './opsApi';

export interface RemoteAssetLike {
  id: string;
  name: string;
  kind: string;
  online: boolean;
  host_platform?: string;
  is_primary_node: boolean;
  host_node_id?: string;
}

export type RemoteProfile = 'android' | 'harmony' | 'windows' | 'linux';
export type AudioMode = 'viewer' | 'host' | 'both';
export type VirtualDisplayMode = 'off' | 'exclusive' | 'extend';
export type DisplayFitMode = 'contain' | 'cover' | 'stretch';
export type StreamQualityPreset = 'auto' | 'smooth' | 'hd' | 'ultra';
export type StreamFpsOption = 30 | 60 | 90 | 120 | 144;
export type StreamResolutionPreset =
  | 'auto'
  | 'local'
  | 'native'
  | '1280x720'
  | '1920x1080'
  | '2560x1440'
  | '2560x1600'
  | '3840x2160';

export const STREAM_RESOLUTION_OPTIONS: readonly {
  id: StreamResolutionPreset;
  label: string;
  short: string;
  sub: string;
}[] = [
  { id: 'auto', label: '自适应本机', short: '自适应', sub: '匹配本机比例 · 均衡清晰' },
  { id: 'local', label: '本地分辨率', short: '本地分辨率', sub: '使用本机原生屏幕分辨率' },
  { id: 'native', label: '远端原始', short: '远端原始', sub: '保持对方桌面当前分辨率' },
  { id: '1920x1080', label: '1080P (1920×1080)', short: '1080P', sub: '清晰流畅 · 16:9 标准' },
  { id: '2560x1440', label: '2K 宽屏 (2560×1440)', short: '2K 宽屏', sub: '高清细腻 · 16:9 宽屏' },
  { id: '2560x1600', label: '2K 平板 (2560×1600)', short: '2K 平板', sub: '适合大屏平板 · 16:10' },
  { id: '1280x720', label: '720P (1280×720)', short: '720P', sub: '省流量 · 弱网更稳' },
  { id: '3840x2160', label: '4K 超清 (3840×2160)', short: '4K', sub: '极致清晰 · 需高带宽' },
];

export function isStreamResolutionPreset(value: unknown): value is StreamResolutionPreset {
  return (
    value === 'auto' ||
    value === 'local' ||
    value === 'native' ||
    value === '1280x720' ||
    value === '1920x1080' ||
    value === '2560x1440' ||
    value === '2560x1600' ||
    value === '3840x2160'
  );
}

export function getLocalScreenResolution(): { width: number; height: number } | null {
  if (typeof window === 'undefined') return null;
  const clampPair = (rawW: number, rawH: number) => {
    if (!Number.isFinite(rawW) || !Number.isFinite(rawH) || rawW < 320 || rawH < 240) return null;
    let w = Math.max(rawW, rawH);
    let h = Math.min(rawW, rawH);
    if (w > 3840 || h > 2160) {
      const ratio = Math.min(3840 / w, 2160 / h);
      w = Math.round(w * ratio);
      h = Math.round(h * ratio);
    }
    w = Math.max(640, Math.min(3840, Math.round(w))) & ~1;
    h = Math.max(480, Math.min(2160, Math.round(h))) & ~1;
    return { width: w, height: h };
  };
  try {
    const bridge = (window as unknown as {
      MoraLinkHarmony?: { getScreenResolutionJson?: () => string };
      MoraLinkAndroid?: { getScreenResolutionJson?: () => string };
    }).MoraLinkHarmony || (window as unknown as {
      MoraLinkAndroid?: { getScreenResolutionJson?: () => string };
    }).MoraLinkAndroid;
    const rawJson = bridge?.getScreenResolutionJson?.();
    if (rawJson) {
      const parsed = JSON.parse(rawJson) as { width?: number; height?: number };
      const pair = clampPair(Number(parsed.width || 0), Number(parsed.height || 0));
      if (pair) return pair;
    }
  } catch {
    // ignore bridge parse error
  }
  const dpr = window.devicePixelRatio || 1;
  const sw = (window.screen?.width || window.innerWidth || 0) * dpr;
  const sh = (window.screen?.height || window.innerHeight || 0) * dpr;
  return clampPair(sw, sh);
}

export function parseResolutionPreset(
  preset: StreamResolutionPreset | undefined,
): { width: number; height: number } | null {
  switch (preset) {
    case 'local':
      return getLocalScreenResolution();
    case '1280x720':
      return { width: 1280, height: 720 };
    case '1920x1080':
      return { width: 1920, height: 1080 };
    case '2560x1440':
      return { width: 2560, height: 1440 };
    case '2560x1600':
      return { width: 2560, height: 1600 };
    case '3840x2160':
      return { width: 3840, height: 2160 };
    default:
      return null;
  }
}

export interface StreamParamsConfig {
  fps: number;
  qualityPreset: StreamQualityPreset;
  customBitrateMbps: number | null;
  virtualDisplayMode: VirtualDisplayMode;
  virtualDisplays: number;
  autoResolution: boolean;
  resolutionPreset: StreamResolutionPreset;
  audioMode: AudioMode;
  fitMode: DisplayFitMode;
}

export type AssetStreamOverride = Partial<StreamParamsConfig>;

export function resolveStreamBitrateMbps(
  cfg: Pick<StreamParamsConfig, 'qualityPreset' | 'customBitrateMbps'>,
): number | undefined {
  if (
    typeof cfg.customBitrateMbps === 'number' &&
    Number.isFinite(cfg.customBitrateMbps) &&
    cfg.customBitrateMbps >= 2 &&
    cfg.customBitrateMbps <= 80
  ) {
    return Math.round(cfg.customBitrateMbps);
  }
  switch (cfg.qualityPreset) {
    case 'smooth':
      return 6;
    case 'hd':
      return 12;
    case 'ultra':
      return 24;
    default:
      return undefined;
  }
}

export interface StreamAssetTarget {
  assetId: string;
  title: string;
  virtualIp?: string;
  streamPort?: number;
  display?: string;
  screenIndex?: number;
  totalScreens?: number;
  isSelf?: boolean;
  isAndroid?: boolean;
  fps?: number;
  bitrateMbps?: number;
  audioMode?: AudioMode;
  virtualDisplayMode?: VirtualDisplayMode;
  virtualDisplays?: number;
  autoResolution?: boolean;
  width?: number;
  height?: number;
  fitMode?: DisplayFitMode;
}

export function remoteProfile(asset: RemoteAssetLike): RemoteProfile | null {
  const terminal = ['phone', 'tablet', 'desktop', 'server', 'nas', 'router', 'edge'].includes(
    asset.kind,
  );
  if (!terminal) return null;
  if (!asset.is_primary_node && !asset.host_node_id) return null;
  switch (asset.host_platform) {
    case 'android':
      return 'android';
    case 'harmonyos':
      return 'harmony';
    case 'windows':
      return 'windows';
    case 'linux':
    case 'openwrt':
    case 'macos':
      return 'linux';
    default:
      return asset.kind === 'phone' || asset.kind === 'tablet' ? 'android' : 'linux';
  }
}

export function buildStandaloneStreamUrl(target: StreamAssetTarget): string {
  const params = new URLSearchParams();
  params.set('web_control', target.assetId);
  params.set('title', target.title);
  if (target.virtualIp) params.set('vip', target.virtualIp);
  if (target.streamPort) params.set('stream_port', String(target.streamPort));
  if (target.display) params.set('display', target.display);
  if (target.screenIndex && target.screenIndex >= 1) {
    params.set('screen_idx', String(target.screenIndex));
  }
  if (target.totalScreens && target.totalScreens >= 1) {
    params.set('total_screens', String(target.totalScreens));
  }
  if (target.fps) params.set('fps', String(target.fps));
  if (target.bitrateMbps) params.set('bitrate_mbps', String(target.bitrateMbps));
  if (target.isSelf) params.set('is_self', '1');
  if (target.isAndroid) params.set('is_android', '1');
  if (target.audioMode) params.set('audio_mode', target.audioMode);
  if (target.virtualDisplayMode && target.virtualDisplayMode !== 'off') {
    params.set('virtual_display_mode', target.virtualDisplayMode);
    if (target.virtualDisplays && target.virtualDisplays >= 1) {
      params.set('virtual_displays', String(target.virtualDisplays));
    }
  }
  if (target.autoResolution) params.set('auto_resolution', '1');
  if (target.width && target.width >= 640 && target.height && target.height >= 480) {
    params.set('width', String(target.width));
    params.set('height', String(target.height));
  }
  if (target.fitMode) params.set('fit_mode', target.fitMode);
  return `${window.location.origin}${window.location.pathname}?${params.toString()}`;
}

export function parseStandaloneStreamTarget(): StreamAssetTarget | null {
  if (typeof window === 'undefined') return null;
  const params = new URLSearchParams(window.location.search);
  const assetId = params.get('web_control')?.trim();
  if (!assetId) return null;
  const audioRaw = params.get('audio_mode');
  const audioMode: AudioMode | undefined =
    audioRaw === 'viewer' || audioRaw === 'host' || audioRaw === 'both' ? audioRaw : undefined;
  const vmodeRaw = params.get('virtual_display_mode');
  const virtualDisplayMode: VirtualDisplayMode | undefined =
    vmodeRaw === 'exclusive' || vmodeRaw === 'extend' || vmodeRaw === 'off' ? vmodeRaw : undefined;
  const vcountRaw = Number(params.get('virtual_displays'));
  const virtualDisplays =
    Number.isFinite(vcountRaw) && vcountRaw >= 1 && vcountRaw <= 4 ? vcountRaw : undefined;
  const spRaw = Number(params.get('stream_port'));
  const streamPort =
    Number.isFinite(spRaw) && spRaw >= 1024 && spRaw <= 65535 ? spRaw : undefined;
  const fpsRaw = Number(params.get('fps'));
  const fps = Number.isFinite(fpsRaw) && fpsRaw >= 15 && fpsRaw <= 240 ? fpsRaw : undefined;
  const brRaw = Number(params.get('bitrate_mbps'));
  const bitrateMbps = Number.isFinite(brRaw) && brRaw >= 2 && brRaw <= 80 ? brRaw : undefined;
  const fitRaw = params.get('fit_mode');
  const fitMode: DisplayFitMode | undefined =
    fitRaw === 'contain' || fitRaw === 'cover' || fitRaw === 'stretch' ? fitRaw : undefined;
  const sIdxRaw = Number(params.get('screen_idx'));
  const screenIndex =
    Number.isFinite(sIdxRaw) && sIdxRaw >= 1 && sIdxRaw <= 4 ? sIdxRaw : undefined;
  const totRaw = Number(params.get('total_screens'));
  const totalScreens =
    Number.isFinite(totRaw) && totRaw >= 1 && totRaw <= 4 ? totRaw : undefined;
  const display = params.get('display')?.trim() || undefined;
  const wRaw = Number(params.get('width'));
  const hRaw = Number(params.get('height'));
  const width = Number.isFinite(wRaw) && wRaw >= 640 && wRaw <= 3840 ? Math.round(wRaw) : undefined;
  const height = Number.isFinite(hRaw) && hRaw >= 480 && hRaw <= 2160 ? Math.round(hRaw) : undefined;
  return {
    assetId,
    title: params.get('title') || assetId,
    virtualIp: params.get('vip') || undefined,
    streamPort,
    display,
    screenIndex,
    totalScreens,
    fps,
    bitrateMbps,
    isSelf: params.get('is_self') === '1' || params.get('is_self') === 'true',
    isAndroid: params.get('is_android') === '1' || params.get('is_android') === 'true',
    audioMode,
    virtualDisplayMode,
    virtualDisplays,
    autoResolution: params.get('auto_resolution') === '1',
    width,
    height,
    fitMode,
  };
}

export function credentialSupportsScope(
  cred: OpsCredentialView,
  scope: CredentialScope,
): boolean {
  const scopes =
    Array.isArray(cred.scopes) && cred.scopes.length > 0
      ? cred.scopes
      : cred.authKind === 'password'
        ? (['ssh', 'mysql', 'postgres', 'redis', 'rdp', 's3', 'elasticsearch'] as CredentialScope[])
        : (['ssh'] as CredentialScope[]);
  if (
    scope === 'mysql' ||
    scope === 'postgres' ||
    scope === 'redis' ||
    scope === 'rdp' ||
    scope === 's3' ||
    scope === 'elasticsearch'
  ) {
    if (cred.authKind === 'private_key' && !cred.hasPassword) return false;
  }
  return scopes.includes(scope);
}

export function formatCredentialOptionLabel(cred: OpsCredentialView): string {
  const acct = cred.domain ? `${cred.domain}\\${cred.username || '-'}` : cred.username || '-';
  const kindTag =
    cred.authKind === 'private_key'
      ? '私钥'
      : cred.authKind === 'mfa'
        ? 'MFA'
        : '密码';
  return `${cred.name} (${acct} · ${kindTag})`;
}
