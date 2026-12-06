import {
  buildStandaloneStreamUrl,
  parseResolutionPreset,
  remoteProfile,
  resolveStreamBitrateMbps,
  type StreamAssetTarget,
} from '../../lib/consoleHelpers';
import { DEFAULT_STREAM_UDP_PORT } from '../../lib/ports';
import type { StreamPreferencesState } from './useStreamPreferences';
import { getNativeMobileBridge, type AssetSummary, type NativeRemoteOptions } from './types';

export function buildAssetStreamTarget(
  asset: AssetSummary,
  prefs: Pick<StreamPreferencesState, 'getEffectiveConfig'>,
  isSelf: boolean,
  opts?: { streamPort?: number; title?: string },
): StreamAssetTarget {
  const prof = remoteProfile(asset);
  const cfg = prefs.getEffectiveConfig(asset.id);
  const isAndroid = prof === 'android';
  const fixedRes = isAndroid ? null : parseResolutionPreset(cfg.resolutionPreset);
  return {
    assetId: asset.id,
    title: opts?.title || asset.name,
    virtualIp: asset.virtual_ip,
    streamPort: opts?.streamPort,
    isSelf,
    isAndroid,
    fps: cfg.fps,
    bitrateMbps: resolveStreamBitrateMbps(cfg),
    audioMode: cfg.audioMode,
    virtualDisplayMode: isAndroid ? undefined : cfg.virtualDisplayMode,
    virtualDisplays:
      isAndroid || cfg.virtualDisplayMode === 'off' ? undefined : cfg.virtualDisplays,
    autoResolution: isAndroid ? false : cfg.resolutionPreset === 'auto',
    width: fixedRes?.width,
    height: fixedRes?.height,
    fitMode: cfg.fitMode,
  };
}

export function launchWebStreamAction(params: {
  asset: AssetSummary;
  baseTarget: StreamAssetTarget;
  isLocalMobileMode: boolean;
  isCompactViewport: boolean;
  opts?: { streamPort?: number; title?: string; newTab?: boolean; inline?: boolean };
  onSetInlineTarget: (target: StreamAssetTarget) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}): void {
  const { baseTarget, isLocalMobileMode, isCompactViewport, opts, onSetInlineTarget, onNotify } =
    params;
  const usePopupWindows =
    opts?.newTab || (!opts?.inline && !isLocalMobileMode && !isCompactViewport);
  if (!usePopupWindows) {
    onSetInlineTarget(baseTarget);
    return;
  }

  const screenCount =
    !baseTarget.isAndroid &&
    !opts?.streamPort &&
    baseTarget.virtualDisplayMode &&
    baseTarget.virtualDisplayMode !== 'off' &&
    baseTarget.virtualDisplays &&
    baseTarget.virtualDisplays >= 2
      ? Math.min(4, baseTarget.virtualDisplays)
      : 1;

  const basePort = opts?.streamPort ?? DEFAULT_STREAM_UDP_PORT;
  const targets: StreamAssetTarget[] =
    screenCount === 1
      ? [baseTarget]
      : Array.from({ length: screenCount }, (_, idx) => {
          const screenIndex = idx + 1;
          return {
            ...baseTarget,
            title: `${baseTarget.title} · 屏 ${screenIndex}/${screenCount}`,
            streamPort: basePort + idx,
            display: `@${screenIndex}`,
            screenIndex,
            totalScreens: screenCount,
            audioMode: screenIndex === 1 ? baseTarget.audioMode : 'host',
          };
        });

  let opened = 0;
  for (let i = 0; i < targets.length; i++) {
    const win = window.open(buildStandaloneStreamUrl(targets[i]), '_blank');
    if (win) opened += 1;
  }

  if (opened === 0) {
    onSetInlineTarget(targets[0]);
    onNotify(
      '浏览器拦截了新标签页，已改在当前页打开；在地址栏允许本站弹出窗口后即可自动打开多屏标签页',
      'error',
    );
  } else if (opened < targets.length) {
    onNotify(
      `已打开 ${opened}/${targets.length} 个屏幕标签页，其余被浏览器拦截；请允许本站弹出式窗口或在屏 1 顶栏点击「打开副屏」补开`,
      'error',
    );
  } else if (targets.length > 1) {
    onNotify(`已在新标签页分别打开 ${targets.length} 个屏幕串流`);
  }
}

async function resolveAndroidStreamRoute(params: {
  asset: AssetSummary;
  portOverride?: number;
  isLocalMobileMode: boolean;
  localToken: string;
}) {
  const { asset, portOverride, isLocalMobileMode, localToken } = params;
  const port = portOverride ?? DEFAULT_STREAM_UDP_PORT;
  let addr = asset.virtual_ip ? `${asset.virtual_ip}:${port}` : '';
  let resolvedVia = '';
  let resolvedPathKind = '';
  let resolvedRtt: number | undefined;
  let fallbackWeb = false;
  let errorMsg = '';

  if (isLocalMobileMode && localToken) {
    try {
      const resp = await fetch('/api/local/resolve-stream', {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${localToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          asset_id: asset.id,
          dst_node_id: asset.host_node_id || null,
          virtual_ip: asset.virtual_ip || null,
          port,
        }),
      });
      const data = (await resp.json()) as {
        ok?: boolean;
        addr?: string;
        via?: string;
        path_kind?: string;
        rtt_ms?: number;
        fallback_web?: boolean;
        error?: string;
        detail?: string;
      };
      if (resp.ok && data.ok && data.addr) {
        addr = data.addr;
        resolvedVia = data.via || '';
        resolvedPathKind = data.path_kind || '';
        resolvedRtt = typeof data.rtt_ms === 'number' ? data.rtt_ms : undefined;
      } else {
        // Never blindly launch Android ViewerActivity against an unverified VIP when
        // /api/local/resolve-stream failed (AstmoraVpnService excludes the app from TUN
        // and desktop hosts bind 127.0.0.1:16890 loopback-only).
        addr = '';
        fallbackWeb = true;
        errorMsg = data.error || data.detail || '直连通道建立失败，已切换至网页版远控';
      }
    } catch (err) {
      addr = '';
      fallbackWeb = true;
      errorMsg =
        err instanceof Error && err.message
          ? `通道解析异常（${err.message}），已切换至网页版远控`
          : '通道解析异常，已切换至网页版远控';
    }
  }

  const linkLabel =
    resolvedVia === 'lan'
      ? '局域网直连'
      : resolvedVia === 'tun'
        ? 'TUN 加密'
        : resolvedVia === 'p2p_ch1_udp'
          ? resolvedPathKind === 'direct'
            ? 'P2P 直连'
            : 'Relay 中继'
          : '';
  return { addr, resolvedVia, resolvedPathKind, resolvedRtt, linkLabel, fallbackWeb, errorMsg };
}

export async function launchAndroidNativeTrackpadAction(params: {
  asset: AssetSummary;
  portOverride?: number;
  isLocalMobileMode: boolean;
  localToken: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}): Promise<void> {
  const { asset, portOverride, isLocalMobileMode, localToken, onNotify } = params;
  const nativeBridge = getNativeMobileBridge();
  if (!nativeBridge?.openTrackpad) {
    onNotify('当前客户端版本暂不支持无线键鼠模式', 'error');
    return;
  }
  const route = await resolveAndroidStreamRoute({
    asset,
    portOverride,
    isLocalMobileMode,
    localToken,
  });
  if (!route.addr) {
    onNotify(route.errorMsg || '无法解析目标电脑通道，请确认设备在线', 'error');
    return;
  }
  if (route.resolvedVia === 'p2p_ch1_udp') {
    const p = route.resolvedPathKind === 'direct' ? 'P2P 直连' : 'Relay 中继';
    const rtt = typeof route.resolvedRtt === 'number' ? ` · ${route.resolvedRtt}ms` : '';
    onNotify(`已建立无画面键鼠通道（${p}${rtt}）`);
  } else if (route.resolvedVia === 'lan') {
    onNotify('已建立局域网超低延迟无线键鼠');
  } else if (route.resolvedVia === 'tun') {
    onNotify('已通过加密 TUN 通道连接无线键鼠');
  }
  const targetTitle = asset.alias || asset.name;
  const targetPlatform = (asset.host_platform || remoteProfile(asset) || '').toLowerCase();
  nativeBridge.openTrackpad(route.addr, targetTitle, targetPlatform, route.linkLabel);
}

export async function launchAndroidNativeViewerAction(params: {
  asset: AssetSummary;
  portOverride?: number;
  isLocalMobileMode: boolean;
  localToken: string;
  prefs: Pick<StreamPreferencesState, 'getEffectiveConfig'>;
  onFallbackWebControl: (asset: AssetSummary) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}): Promise<void> {
  const { asset, portOverride, isLocalMobileMode, localToken, prefs, onFallbackWebControl, onNotify } =
    params;
  const nativeBridge = getNativeMobileBridge();
  if (!nativeBridge) return;
  const cfg = prefs.getEffectiveConfig(asset.id);
  const route = await resolveAndroidStreamRoute({
    asset,
    portOverride,
    isLocalMobileMode,
    localToken,
  });
  if (route.fallbackWeb) {
    onNotify(route.errorMsg || '已切换至网页版远控');
    onFallbackWebControl(asset);
    return;
  }
  const { addr, resolvedVia, resolvedPathKind, resolvedRtt, linkLabel } = route;
  if (resolvedVia === 'p2p_ch1_udp') {
    const p = resolvedPathKind === 'direct' ? '直连' : '中继';
    const rtt = typeof resolvedRtt === 'number' ? ` · ${resolvedRtt}ms` : '';
    onNotify(`已连接（${p}${rtt}）`);
  } else if (resolvedVia === 'lan') {
    onNotify('已通过局域网直连');
  } else if (resolvedVia === 'tun') {
    onNotify('已通过虚拟网卡连接');
  }
  if (!addr) {
    onNotify('直连暂不可用，已切换至网页版远控');
    onFallbackWebControl(asset);
    return;
  }

  const autoBitrateMbps =
    resolvedVia === 'lan'
      ? 14
      : resolvedVia === 'p2p_ch1_udp' && resolvedPathKind === 'direct'
        ? 10
        : resolvedVia === 'p2p_ch1_udp' && resolvedPathKind === 'relay'
          ? 6
          : 8;
  const bitrateMbps = resolveStreamBitrateMbps(cfg) ?? autoBitrateMbps;
  const vmodeInt =
    cfg.virtualDisplayMode === 'exclusive' ? 2 : cfg.virtualDisplayMode === 'extend' ? 1 : 0;
  const targetTitle = asset.alias || asset.name;
  const targetPlatform = (asset.host_platform || remoteProfile(asset) || '').toLowerCase();
  const isMobileTarget = targetPlatform === 'android' || targetPlatform === 'harmonyos';
  const fixedRes = isMobileTarget ? null : parseResolutionPreset(cfg.resolutionPreset);
  const wantAutoRes =
    !isMobileTarget && (cfg.resolutionPreset === 'auto' || cfg.resolutionPreset === 'local');
  try {
    const fitCode = cfg.fitMode === 'cover' ? 1 : cfg.fitMode === 'stretch' ? 2 : 0;
    nativeBridge.setPreferredFitMode?.(fitCode);
    nativeBridge.setPreferredResolution?.(fixedRes?.width ?? 0, fixedRes?.height ?? 0);
  } catch {
    // ignore
  }
  if (nativeBridge.openViewerEx) {
    nativeBridge.openViewerEx(
      addr,
      cfg.fps,
      bitrateMbps,
      cfg.audioMode !== 'host',
      vmodeInt,
      wantAutoRes,
      targetTitle,
      targetPlatform,
      linkLabel,
    );
  } else {
    nativeBridge.openViewer(
      addr,
      cfg.fps,
      bitrateMbps,
      cfg.audioMode !== 'host',
      vmodeInt,
      wantAutoRes,
    );
  }
}

export async function launchNativeRemoteAction(params: {
  asset: AssetSummary;
  mode: 'moralink' | 'rdp';
  opts?: NativeRemoteOptions;
  desktopLocalToken: string;
  accessKey: string;
  isSelfLoop: boolean;
  supportsRdp: boolean;
  prefs: Pick<StreamPreferencesState, 'getEffectiveConfig'>;
  onNeedRdpCredentials: (asset: AssetSummary, message: string) => void;
  onLaunchingChange: (id: string | null) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}): Promise<{ ok: boolean; error?: string }> {
  const {
    asset,
    mode,
    opts,
    desktopLocalToken,
    accessKey,
    isSelfLoop,
    supportsRdp,
    prefs,
    onNeedRdpCredentials,
    onLaunchingChange,
    onNotify,
  } = params;

  if (!desktopLocalToken) {
    const msg = '当前为纯 Web 浏览器模式，无法直接拉起本机原生窗口';
    onNotify(msg, 'error');
    return { ok: false, error: msg };
  }
  if (isSelfLoop) {
    const msg =
      '为防止本机控制本机陷入死循环，已禁止远控当前本机；请从其他电脑/手机通过局域网 Web 访问控制';
    onNotify(msg, 'error');
    return { ok: false, error: msg };
  }
  if (mode === 'rdp' && !supportsRdp) {
    const msg = '手机设备不支持系统 RDP，请使用原生串流或 Web 串流';
    onNotify(msg, 'error');
    return { ok: false, error: msg };
  }

  const cfg = prefs.getEffectiveConfig(asset.id);
  const effectiveFps = opts?.fps ?? cfg.fps;
  const effectiveBitrateMbps = opts?.bitrateMbps ?? resolveStreamBitrateMbps(cfg) ?? null;

  onLaunchingChange(`${asset.id}:${mode}`);
  try {
    const cid = mode === 'rdp' ? opts?.credentialId?.trim() || null : null;
    const resp = await fetch('/api/local/remote/open', {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${desktopLocalToken}`,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        asset_id: asset.id,
        dst_node_id: asset.host_node_id || null,
        name: opts?.title || asset.name,
        virtual_ip: asset.virtual_ip || null,
        mode,
        port: mode === 'rdp' ? opts?.port ?? 3389 : opts?.port ?? null,
        fps: mode === 'moralink' ? effectiveFps : null,
        bitrate_mbps: mode === 'moralink' ? effectiveBitrateMbps : null,
        credential_id: cid,
        control_access_key: cid ? accessKey.trim() || null : null,
        username: mode === 'rdp' && !cid ? opts?.username?.trim() || null : null,
        password: mode === 'rdp' && !cid ? opts?.password || null : null,
        domain: mode === 'rdp' && !cid ? opts?.domain?.trim() || null : null,
        fullscreen: mode === 'rdp' ? Boolean(opts?.fullscreen) : false,
        auto_resolution:
          mode === 'moralink' && asset.kind !== 'phone' && !opts?.port
            ? cfg.autoResolution
            : false,
        virtual_display_mode:
          mode === 'moralink' && asset.kind !== 'phone' && !opts?.port
            ? cfg.virtualDisplayMode
            : 'off',
        virtual_displays:
          mode === 'moralink' &&
          asset.kind !== 'phone' &&
          !opts?.port &&
          cfg.virtualDisplayMode !== 'off'
            ? cfg.virtualDisplays
            : null,
        audio_mode: cfg.audioMode,
      }),
    });
    const data = await resp.json();
    if (!resp.ok || !data.ok) {
      if (mode === 'rdp' && data.code === 'need_credentials') {
        const msg = data.error || '请输入远端 Windows 用户名和密码';
        onNeedRdpCredentials(asset, msg);
        return { ok: false, error: msg };
      }
      const msg = data.error || (mode === 'rdp' ? '启动原生 RDP 失败' : '启动原生远控窗口失败');
      onNotify(msg, 'error');
      return { ok: false, error: msg };
    }
    const via = data.tun_less_tunnel
      ? '无 TUN 加密隧道'
      : data.lan_direct
        ? '局域网直连'
        : data.transport === 'p2p_ch1_udp'
          ? data.path_kind === 'direct'
            ? `P2P 直连${typeof data.rtt_ms === 'number' && data.rtt_ms > 0 ? ` · ${data.rtt_ms}ms` : ''}`
            : `Relay 中继${typeof data.rtt_ms === 'number' && data.rtt_ms > 0 ? ` · ${data.rtt_ms}ms` : ''}`
          : 'TUN 直连';
    const vdesc =
      mode === 'moralink' &&
      asset.kind !== 'phone' &&
      !opts?.port &&
      cfg.virtualDisplayMode !== 'off'
        ? ` · ${cfg.virtualDisplayMode === 'exclusive' ? '专属虚拟屏' : '扩展虚拟屏'}×${cfg.virtualDisplays}`
        : '';
    const fpsDesc = mode === 'moralink' ? ` · ${effectiveFps}fps` : '';
    onNotify(
      `已打开 MoraLink ${mode === 'rdp' ? '系统 RDP' : '原生串流窗口'} · ${data.target} (${via}${fpsDesc}${vdesc})`,
    );
    return { ok: true };
  } catch (err) {
    const msg = `调用本机拉起接口失败：${err instanceof Error ? err.message : String(err)}`;
    onNotify(msg, 'error');
    return { ok: false, error: msg };
  } finally {
    onLaunchingChange(null);
  }
}
