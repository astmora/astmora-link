import { bundleManager, common, Want } from '@kit.AbilityKit';
import { fileIo } from '@kit.CoreFileKit';
import { webview } from '@kit.ArkWeb';
import { BusinessError, deviceInfo, pasteboard } from '@kit.BasicServicesKit';
import { display, router, window } from '@kit.ArkUI';
import { image } from '@kit.ImageKit';
import { notificationManager } from '@kit.NotificationKit';
import { connection, vpnExtension } from '@kit.NetworkKit';
import { util } from '@kit.ArkTS';
import { hilog } from '@kit.PerformanceAnalysisKit';
import astmora from 'libastmora_ohos.so';
import { FIT_CONTAIN, FIT_COVER, FIT_STRETCH, ViewerRouteParams } from '../common/Types';

const LOG_DOMAIN: number = 0xD004D01;
const LOG_TAG: string = 'MoraLinkIndex';
const BUNDLE_NAME: string = 'ai.astmora.moralink';

interface MobileStartCfg {
  state_dir: string;
  mode: string;
  node_name: string;
  device_kind: string;
  inbound_mode: string;
  allow_ai_agent: boolean;
  agent_virtual_only: boolean;
}

interface SubnetRouteEntry {
  cidr: string;
  node_id: string;
}

interface NativeStatusReply {
  ok?: boolean;
  console_url?: string;
  console_token?: string;
  node_running?: boolean;
  vpn_active?: boolean;
  virtual_ip?: string;
  overlay_cidr?: string;
  accept_routes?: boolean;
  accepted_subnet_routes?: string[];
  accepted_subnet_entries?: SubnetRouteEntry[];
  error?: string;
}

interface VpnMarkerPayload {
  active?: boolean;
  local_vip?: string;
  exit_node?: string;
  updated_at?: number;
}

interface UpdateEventPayload {
  state: string;
  progress: number;
  message: string;
  downloaded: number;
  total: number;
}

interface HarmonyHostStatusPayload {
  ok: boolean;
  platform: string;
  device_kind: string;
  node_running: boolean;
  tun_active: boolean;
  tun_vip: string;
  tun_exit_node: string;
  tun_error: string;
  port: number;
}

interface TunConfigPayload {
  local_vip?: string;
  exit_node?: string;
  bypass_lan?: boolean;
  bypass_china_ips?: boolean;
  exclude_routes?: string[];
  accept_routes?: boolean;
  subnet_routes?: SubnetRouteEntry[];
  subnet_cidrs?: string[];
}

interface AppVersionPayload {
  ok: boolean;
  version_code: number;
  version_name: string;
  flavor: string;
  platform: string;
  app_slug: string;
  releases_base_url: string;
}

interface ScreenResolutionPayload {
  width: number;
  height: number;
}

interface RemoteParams {
  text?: string;
}

interface RemoteRequest {
  request_id?: string;
  action?: string;
  params?: RemoteParams;
}

interface TextResult {
  text: string;
}

interface OkFlagResult {
  ok: boolean;
}

interface SnapshotNodesResult {
  nodes: string[];
}

interface CaptureResult {
  mime: string;
  width: number;
  height: number;
  screen_width: number;
  screen_height: number;
  image_b64: string;
}

interface RemoteOkTextReply {
  ok: boolean;
  result: TextResult;
}

interface RemoteOkFlagReply {
  ok: boolean;
  result: OkFlagResult;
}

interface RemoteOkNodesReply {
  ok: boolean;
  result: SnapshotNodesResult;
}

interface RemoteOkCaptureReply {
  ok: boolean;
  result: CaptureResult;
}

interface RemoteErrorReply {
  ok: boolean;
  error: string;
}

class HarmonyJsBridge {
  private deviceKind: string;
  private preferredFitMode: number = FIT_CONTAIN;
  private preferredReqWidth: number = 0;
  private preferredReqHeight: number = 0;
  private lastTunError: string = '';
  private getHandle: () => bigint;
  private getCtx: () => common.UIAbilityContext;
  private getController: () => webview.WebviewController;
  private onThemeBgChange: (bg: string) => void;

  constructor(
    deviceKind: string,
    getHandle: () => bigint,
    getCtx: () => common.UIAbilityContext,
    getController: () => webview.WebviewController,
    onThemeBgChange: (bg: string) => void
  ) {
    this.deviceKind = deviceKind;
    this.getHandle = getHandle;
    this.getCtx = getCtx;
    this.getController = getController;
    this.onThemeBgChange = onThemeBgChange;
  }

  getDeviceKind(): string {
    return this.deviceKind;
  }

  getPreferredFitMode(): number {
    return this.preferredFitMode;
  }

  setPreferredFitMode(fitMode: number): void {
    if (fitMode === FIT_COVER) {
      this.preferredFitMode = FIT_COVER;
    } else if (fitMode === FIT_STRETCH) {
      this.preferredFitMode = FIT_STRETCH;
    } else {
      this.preferredFitMode = FIT_CONTAIN;
    }
  }

  setPreferredResolution(width: number, height: number): void {
    const w = Math.round(Number(width) || 0);
    const h = Math.round(Number(height) || 0);
    if (w >= 640 && w <= 3840 && h >= 480 && h <= 2160) {
      this.preferredReqWidth = w & ~1;
      this.preferredReqHeight = h & ~1;
    } else {
      this.preferredReqWidth = 0;
      this.preferredReqHeight = 0;
    }
  }

  getScreenResolutionJson(): string {
    let w = 1920;
    let h = 1080;
    try {
      const d = display.getDefaultDisplaySync();
      let longEdge = Math.max(d.width, d.height);
      let shortEdge = Math.min(d.width, d.height);
      if (longEdge >= 640 && shortEdge >= 480) {
        if (longEdge > 3840 || shortEdge > 2160) {
          const ratio = Math.min(3840 / longEdge, 2160 / shortEdge);
          longEdge = Math.round(longEdge * ratio);
          shortEdge = Math.round(shortEdge * ratio);
        }
        w = Math.max(640, Math.min(3840, longEdge)) & ~1;
        h = Math.max(480, Math.min(2160, shortEdge)) & ~1;
      }
    } catch (_err) {
      // fallback default
    }
    const payload: ScreenResolutionPayload = { width: w, height: h };
    return JSON.stringify(payload);
  }

  setSystemBarTheme(dark: boolean): void {
    const bg = dark ? '#0B0D12' : '#FFFFFF';
    const fg = dark ? '#F8FAFC' : '#0F172A';
    this.onThemeBgChange(bg);
    try {
      window.getLastWindow(this.getCtx()).then((win: window.Window) => {
        try {
          win.setWindowBackgroundColor(bg);
        } catch (_bgErr) {
          // ignore
        }
        win.setWindowSystemBarProperties({
          statusBarColor: bg,
          statusBarContentColor: fg,
          navigationBarColor: bg,
          navigationBarContentColor: fg,
        }).catch(() => {});
      }).catch(() => {});
    } catch (_err) {
      // ignore
    }
  }

  getAppVersionJson(): string {
    let versionCode = 14;
    let versionName = '0.1.11';
    try {
      const info = bundleManager.getBundleInfoForSelfSync(
        bundleManager.BundleFlag.GET_BUNDLE_INFO_DEFAULT
      );
      if (info && info.versionCode > 0) {
        versionCode = info.versionCode;
      }
      if (info && info.versionName && info.versionName.trim().length > 0) {
        versionName = info.versionName.trim();
      }
    } catch (_err) {
      // Fallback to compile-time defaults if bundleManager is unavailable.
    }
    const payload: AppVersionPayload = {
      ok: true,
      version_code: versionCode,
      version_name: versionName,
      flavor: 'full',
      platform: 'harmonyos-arm64',
      app_slug: 'moralink',
      releases_base_url: '',
    };
    return JSON.stringify(payload);
  }

  private emitUpdateEvent(state: string, progress: number, message: string): void {
    const payload: UpdateEventPayload = {
      state: state,
      progress: progress,
      message: message,
      downloaded: 0,
      total: 0,
    };
    const evJson = JSON.stringify(payload);
    setTimeout(() => {
      try {
        this.getController().runJavaScript(
          `window.__astmoraUpdateEvent && window.__astmoraUpdateEvent(${evJson});`
        ).catch(() => {});
      } catch (_err) {
        // ignore
      }
    }, 0);
  }

  openExternalUrl(url: string): void {
    const cleanUrl = (url || '').trim();
    if (!cleanUrl.startsWith('http://') && !cleanUrl.startsWith('https://')) {
      return;
    }
    const want: Want = {
      action: 'ohos.want.action.viewData',
      entities: ['entity.system.browsable'],
      uri: cleanUrl,
    };
    setTimeout(() => {
      this.getCtx().startAbility(want).catch((err: Error) => {
        hilog.error(LOG_DOMAIN, LOG_TAG, 'openExternalUrl failed: %{public}s', `${err}`);
      });
    }, 0);
  }

  downloadAndInstallUpdate(downloadUrl: string, _expectedSha256: string, _authToken: string): void {
    const cleanUrl = (downloadUrl || '').trim();
    if (!cleanUrl.startsWith('http://') && !cleanUrl.startsWith('https://')) {
      this.emitUpdateEvent('error', 0, '更新包下载地址无效');
      return;
    }
    const want: Want = {
      action: 'ohos.want.action.viewData',
      entities: ['entity.system.browsable'],
      uri: cleanUrl,
    };
    this.emitUpdateEvent('downloading', 10, '正在打开系统浏览器下载新版安装包…');
    setTimeout(() => {
      this.getCtx().startAbility(want).then(() => {
        this.emitUpdateEvent('idle', 100, '已跳转系统浏览器下载安装包');
      }).catch((err: Error) => {
        hilog.error(LOG_DOMAIN, LOG_TAG, 'downloadAndInstallUpdate startAbility failed: %{public}s', `${err}`);
        this.emitUpdateEvent('error', 0, `打开下载链接失败: ${err}`);
      });
    }, 0);
  }

  private readVpnMarker(): VpnMarkerPayload | null {
    try {
      const markerPath = `${this.getCtx().filesDir}/vpn_active.json`;
      if (!fileIo.accessSync(markerPath)) {
        return null;
      }
      const raw = fileIo.readTextSync(markerPath);
      if (!raw || raw.trim().length === 0) {
        return null;
      }
      return JSON.parse(raw) as VpnMarkerPayload;
    } catch (_err) {
      return null;
    }
  }

  private removeVpnMarker(): void {
    try {
      const markerPath = `${this.getCtx().filesDir}/vpn_active.json`;
      if (fileIo.accessSync(markerPath)) {
        fileIo.unlinkSync(markerPath);
      }
    } catch (_err) {
      // ignore
    }
  }

  getHostStatusJson(): string {
    let nodeRunning = false;
    let tunActive = false;
    let tunVip = '';
    let tunExitNode = '';
    const h = this.getHandle();
    if (h !== 0n) {
      try {
        const parsed = JSON.parse(astmora.statusJson(h)) as NativeStatusReply;
        nodeRunning = parsed.node_running === true;
        tunActive = parsed.vpn_active === true;
        if (parsed.virtual_ip && parsed.virtual_ip !== 'null') {
          tunVip = parsed.virtual_ip;
        }
      } catch (_err) {
        // ignore
      }
    }
    const marker = this.readVpnMarker();
    if (marker && marker.active === true) {
      tunActive = true;
      if (marker.exit_node && marker.exit_node.trim().length > 0) {
        tunExitNode = marker.exit_node.trim();
      }
      if (tunVip.length === 0 && marker.local_vip && marker.local_vip.trim().length > 0) {
        tunVip = marker.local_vip.trim();
      }
    }
    const payload: HarmonyHostStatusPayload = {
      ok: true,
      platform: 'harmonyos',
      device_kind: this.deviceKind,
      node_running: nodeRunning,
      tun_active: tunActive,
      tun_vip: tunVip,
      tun_exit_node: tunExitNode,
      tun_error: this.lastTunError,
      port: 16890,
    };
    return JSON.stringify(payload);
  }

  openViewer(
    addr: string,
    fps: number,
    bitrateMbps: number,
    audioEnabled: boolean,
    virtualDisplayMode: number,
    autoRes: boolean
  ): void {
    this.openViewerEx(addr, fps, bitrateMbps, audioEnabled, virtualDisplayMode, autoRes, '', '', '');
  }

  openViewerEx(
    addr: string,
    fps: number,
    bitrateMbps: number,
    audioEnabled: boolean,
    virtualDisplayMode: number,
    autoRes: boolean,
    targetName: string,
    targetPlatform: string,
    linkLabel: string
  ): void {
    const cleanAddr = (addr || '').trim();
    if (cleanAddr.length === 0) {
      return;
    }
    const params: ViewerRouteParams = {
      addr: cleanAddr,
      title: (targetName || '').trim() || cleanAddr,
      fps: fps > 0 ? fps : 60,
      bitrateMbps: bitrateMbps > 0 ? bitrateMbps : 14,
      audioEnabled: audioEnabled !== false,
      virtualDisplayMode: virtualDisplayMode >= 0 ? virtualDisplayMode : 0,
      autoResolution: autoRes === true,
      reqWidth: this.preferredReqWidth,
      reqHeight: this.preferredReqHeight,
      targetPlatform: (targetPlatform || '').trim(),
      linkLabel: (linkLabel || '').trim(),
      fitMode: this.preferredFitMode,
    };
    hilog.info(LOG_DOMAIN, LOG_TAG, 'Opening native 60fps ViewerPage for %{public}s', cleanAddr);
    setTimeout(() => {
      router.pushUrl({
        url: 'pages/ViewerPage',
        params: params,
      }).catch((err: Error) => {
        hilog.error(LOG_DOMAIN, LOG_TAG, 'router.pushUrl ViewerPage failed: %{public}s', `${err}`);
      });
    }, 0);
  }

  startTun(localVip: string, exitNodeId: string): void {
    const cfg: TunConfigPayload = {
      local_vip: (localVip || '').trim(),
      exit_node: (exitNodeId || '').trim(),
      bypass_lan: true,
      bypass_china_ips: true,
      exclude_routes: [],
    };
    this.startTunWithConfig(JSON.stringify(cfg));
  }

  startTunWithConfig(configJson: string): void {
    this.lastTunError = '';
    let localVip = '10.123.45.2';
    let overlayCidr = '10.123.45.0/24';
    let exitEnabled = false;
    let coreAcceptRoutes = true;
    let coreSubnetCidrs: string[] = [];
    let coreSubnetEntries: SubnetRouteEntry[] = [];
    const h = this.getHandle();
    if (h !== 0n) {
      try {
        const st = JSON.parse(astmora.statusJson(h)) as NativeStatusReply;
        if (st.virtual_ip && st.virtual_ip !== 'null' && st.virtual_ip.trim().length > 0) {
          localVip = st.virtual_ip.trim();
        }
        if (st.overlay_cidr && st.overlay_cidr !== 'null' && st.overlay_cidr.trim().length > 0) {
          overlayCidr = st.overlay_cidr.trim();
        }
        if (st.accept_routes !== undefined) {
          coreAcceptRoutes = st.accept_routes;
        }
        if (st.accepted_subnet_routes && st.accepted_subnet_routes.length > 0) {
          coreSubnetCidrs = st.accepted_subnet_routes;
        }
        if (st.accepted_subnet_entries && st.accepted_subnet_entries.length > 0) {
          coreSubnetEntries = st.accepted_subnet_entries;
        }
      } catch (_err) {
        // ignore
      }
    }
    let parsed: TunConfigPayload = {};
    try {
      parsed = JSON.parse(configJson || '{}') as TunConfigPayload;
      if (parsed.local_vip && parsed.local_vip.trim().length > 0) {
        localVip = parsed.local_vip.trim();
      }
      exitEnabled = Boolean(parsed.exit_node && parsed.exit_node.trim().length > 0);
    } catch (_err) {
      parsed = {};
    }
    const acceptRoutes = parsed.accept_routes ?? coreAcceptRoutes;
    const mandatoryRoutes: string[] = [overlayCidr];
    const mergedSubnetCidrs: string[] = [];
    const mergedSubnetEntries: SubnetRouteEntry[] = [];
    if (acceptRoutes) {
      const addCidr = (raw?: string): void => {
        const c = (raw || '').trim();
        if (/^\d{1,3}(\.\d{1,3}){3}\/\d{1,2}$/.test(c)) {
          if (!mergedSubnetCidrs.includes(c)) mergedSubnetCidrs.push(c);
          if (!mandatoryRoutes.includes(c)) mandatoryRoutes.push(c);
        }
      };
      const addEntries = (list?: SubnetRouteEntry[]): void => {
        if (!list) return;
        for (let i = 0; i < list.length; i++) {
          const item = list[i];
          const c = (item?.cidr || '').trim();
          const nid = (item?.node_id || '').trim();
          if (/^\d{1,3}(\.\d{1,3}){3}\/\d{1,2}$/.test(c) && nid.length > 0) {
            if (!mergedSubnetEntries.some((e) => e.cidr === c && e.node_id === nid)) {
              mergedSubnetEntries.push({ cidr: c, node_id: nid });
            }
            addCidr(c);
          }
        }
      };
      const inCidrs = parsed.subnet_cidrs ?? [];
      for (let i = 0; i < inCidrs.length; i++) addCidr(inCidrs[i]);
      addEntries(parsed.subnet_routes);
      for (let i = 0; i < coreSubnetCidrs.length; i++) addCidr(coreSubnetCidrs[i]);
      addEntries(coreSubnetEntries);
    }
    const enrichedCfg: TunConfigPayload = {
      local_vip: localVip,
      exit_node: parsed.exit_node,
      bypass_lan: parsed.bypass_lan,
      bypass_china_ips: parsed.bypass_china_ips,
      exclude_routes: parsed.exclude_routes,
      accept_routes: acceptRoutes,
      subnet_routes: mergedSubnetEntries,
      subnet_cidrs: mergedSubnetCidrs,
    };
    const stopWant: Want = {
      bundleName: BUNDLE_NAME,
      abilityName: 'AstmoraVpnAbility',
    };
    const startWant: Want = {
      bundleName: BUNDLE_NAME,
      abilityName: 'AstmoraVpnAbility',
      parameters: {
        'local_vip': localVip,
        'mandatory_routes': mandatoryRoutes,
        'exit_enabled': exitEnabled,
        'vpn_cfg_json': JSON.stringify(enrichedCfg),
      },
    };
    setTimeout(() => {
      // Stop any running VpnExtensionAbility instance before restarting with updated exit/bypass config.
      vpnExtension.stopVpnExtensionAbility(stopWant).catch(() => {
        // Expected when VPN was not yet running.
      }).then(() => {
        return vpnExtension.startVpnExtensionAbility(startWant);
      }).catch((err: Error) => {
        this.lastTunError = `${err}`;
        this.removeVpnMarker();
        hilog.error(LOG_DOMAIN, LOG_TAG, 'startVpnExtensionAbility failed: %{public}s', `${err}`);
      });
    }, 0);
  }

  stopTun(): void {
    const want: Want = {
      bundleName: BUNDLE_NAME,
      abilityName: 'AstmoraVpnAbility',
    };
    setTimeout(() => {
      vpnExtension.stopVpnExtensionAbility(want).then(() => {
        this.removeVpnMarker();
      }).catch((err: Error) => {
        this.removeVpnMarker();
        hilog.warn(LOG_DOMAIN, LOG_TAG, 'stopVpnExtensionAbility failed: %{public}s', `${err}`);
      });
    }, 0);
  }

  notifyApproval(title: string, body: string, count: number): void {
    try {
      const n = Number(count) || 0;
      if (n <= 0) {
        notificationManager.cancel(41001).catch((_err: BusinessError) => {});
        return;
      }
      const req: notificationManager.NotificationRequest = {
        id: 41001,
        content: {
          notificationContentType: notificationManager.ContentType.NOTIFICATION_CONTENT_BASIC_TEXT,
          normal: {
            title: (title || '').trim() || `MoraLink · 有 ${n} 条 AI 操作待审核`,
            text: (body || '').trim() || '请在 MoraLink 主控台确认或拒绝执行',
          },
        },
      };
      notificationManager.publish(req).catch((_err: BusinessError) => {});
    } catch (_err) {
      // ignore notification errors when permission not granted
    }
  }
}

/**
 * HarmonyOS NEXT Console shell (`ai.astmora.moralink`):
 * Starts the embedded Rust loopback HTTP console server, renders the unified `web/dist` SPA,
 * exposes `window.MoraLinkHarmony` for native 60fps OH_VideoDecoder Viewer & VpnExtensionAbility,
 * and drains remote-control requests (window snapshot and clipboard).
 */
@Entry
@Component
struct Index {
  private controller: webview.WebviewController = new webview.WebviewController();
  private nativeHandle: bigint = 0n;
  private pumpTimer: number = -1;
  private netCon?: connection.NetConnection;
  private netPokeTimer: number = -1;
  private pumping: boolean = false;
  private harmonyBridge: HarmonyJsBridge = new HarmonyJsBridge(
    this.resolveDeviceKind(),
    () => this.nativeHandle,
    () => getContext(this) as common.UIAbilityContext,
    () => this.controller,
    (bg: string) => {
      this.pageBgColor = bg;
    }
  );
  @State consoleUrl: string = '';
  @State bootError: string = '';
  @State pageBgColor: string = '#0B0D12';

  private resolveDeviceName(): string {
    if (deviceInfo.marketName && deviceInfo.marketName.trim().length > 0) {
      return deviceInfo.marketName.trim();
    }
    if (deviceInfo.productModel && deviceInfo.productModel.trim().length > 0) {
      return deviceInfo.productModel.trim();
    }
    return 'HarmonyOS-Device';
  }

  private resolveDeviceKind(): string {
    const dt = (deviceInfo.deviceType || '').trim().toLowerCase();
    if (dt === 'tablet' || dt === '2in1') {
      return 'tablet';
    }
    return 'phone';
  }

  aboutToAppear(): void {
    const filesDir = getContext(this).filesDir;
    const deviceName = this.resolveDeviceName();
    const deviceKind = this.resolveDeviceKind();
    try {
      astmora.setIdentityHint(filesDir, deviceName);
    } catch (_err) {
      // ignore
    }
    const startCfg: MobileStartCfg = {
      state_dir: filesDir,
      mode: 'full',
      node_name: deviceName,
      device_kind: deviceKind,
      inbound_mode: 'unattended',
      allow_ai_agent: false,
      agent_virtual_only: true,
    };
    this.nativeHandle = astmora.start(JSON.stringify(startCfg));
    if (this.nativeHandle !== 0n) {
      const rawStatus = astmora.statusJson(this.nativeHandle);
      const status = JSON.parse(rawStatus) as NativeStatusReply;
      if (status.ok && status.console_url && status.console_token) {
        this.consoleUrl = `${status.console_url}/?token=${status.console_token}`;
        hilog.info(
          LOG_DOMAIN,
          LOG_TAG,
          'MoraLink console ready at %{public}s (kind=%{public}s)',
          status.console_url,
          deviceKind
        );
      } else {
        this.bootError = status.error ?? 'Failed to initialize MoraLink console';
      }
    } else {
      this.bootError = 'Failed to start MoraLink native runtime';
      hilog.error(LOG_DOMAIN, LOG_TAG, 'astmora.start returned null handle');
    }
    this.pumpTimer = setInterval(() => {
      this.pumpRemote();
    }, 400);
    this.registerNetworkWatcher();
  }

  private scheduleNetworkPoke(): void {
    if (this.netPokeTimer >= 0) {
      clearTimeout(this.netPokeTimer);
    }
    this.netPokeTimer = setTimeout(() => {
      this.netPokeTimer = -1;
      if (this.nativeHandle !== 0n) {
        try {
          astmora.pokeReconnect(this.nativeHandle);
        } catch (_err) {
          // ignore
        }
      }
    }, 500);
  }

  private registerNetworkWatcher(): void {
    if (this.netCon) {
      return;
    }
    try {
      const caps: connection.NetCapabilities = {
        networkCap: [
          connection.NetCap.NET_CAPABILITY_INTERNET,
          connection.NetCap.NET_CAPABILITY_NOT_VPN,
        ],
        bearerTypes: [
          connection.NetBearType.BEARER_CELLULAR,
          connection.NetBearType.BEARER_WIFI,
          connection.NetBearType.BEARER_ETHERNET,
        ],
      };
      const spec: connection.NetSpecifier = { netCapabilities: caps };
      const conn = connection.createNetConnection(spec);
      conn.on('netAvailable', (_data: connection.NetHandle) => {
        this.scheduleNetworkPoke();
      });
      conn.on('netLost', (_data: connection.NetHandle) => {
        this.scheduleNetworkPoke();
      });
      conn.on('netConnectionPropertiesChange', (_info: connection.NetConnectionPropertyInfo) => {
        this.scheduleNetworkPoke();
      });
      conn.register((err: BusinessError) => {
        if (err) {
          hilog.warn(LOG_DOMAIN, LOG_TAG, 'register NetConnection failed: %{public}s', `${err.message}`);
        }
      });
      this.netCon = conn;
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'createNetConnection failed: %{public}s', `${err}`);
    }
  }

  private unregisterNetworkWatcher(): void {
    if (this.netPokeTimer >= 0) {
      clearTimeout(this.netPokeTimer);
      this.netPokeTimer = -1;
    }
    const conn = this.netCon;
    this.netCon = undefined;
    if (conn) {
      try {
        conn.unregister((_err: BusinessError) => {});
      } catch (_err) {
        // ignore
      }
    }
  }

  onPageShow(): void {
    if (this.nativeHandle !== 0n) {
      try {
        astmora.pokeReconnect(this.nativeHandle);
      } catch (_err) {
        // ignore
      }
    }
  }

  onBackPress(): boolean {
    try {
      if (this.controller.accessBackward()) {
        this.controller.backward();
        return true;
      }
    } catch (_err) {
      // ignore
    }
    return false;
  }

  aboutToDisappear(): void {
    this.unregisterNetworkWatcher();
    if (this.pumpTimer >= 0) {
      clearInterval(this.pumpTimer);
      this.pumpTimer = -1;
    }
    try {
      astmora.viewerDisconnect();
    } catch (_err) {
      // ignore
    }
    if (this.nativeHandle !== 0n) {
      astmora.stop(this.nativeHandle);
      this.nativeHandle = 0n;
    }
  }

  private async pumpRemote(): Promise<void> {
    if (this.pumping) {
      return;
    }
    const raw = astmora.remoteTake(0);
    if (!raw || raw.length === 0) {
      return;
    }
    this.pumping = true;
    let requestId = '';
    try {
      const req = JSON.parse(raw) as RemoteRequest;
      requestId = req.request_id ?? '';
      const replyJson = await this.handleRemote(req);
      astmora.remoteComplete(requestId, replyJson);
    } catch (err) {
      const errReply: RemoteErrorReply = { ok: false, error: `${err}` };
      astmora.remoteComplete(requestId, JSON.stringify(errReply));
    } finally {
      this.pumping = false;
    }
  }

  private async handleRemote(req: RemoteRequest): Promise<string> {
    const action = req.action ?? '';
    const params = req.params;
    if (action === 'screen.capture') {
      return await this.captureScreen();
    }
    if (action === 'clipboard.get') {
      const board = pasteboard.getSystemPasteboard();
      const data = await board.getData();
      const text = data.getPrimaryText() ?? '';
      const reply: RemoteOkTextReply = { ok: true, result: { text } };
      return JSON.stringify(reply);
    }
    if (action === 'clipboard.set') {
      const board = pasteboard.getSystemPasteboard();
      const text = params?.text ?? '';
      const data = pasteboard.createData(pasteboard.MIMETYPE_TEXT_PLAIN, text);
      await board.setData(data);
      const reply: RemoteOkFlagReply = { ok: true, result: { ok: true } };
      return JSON.stringify(reply);
    }
    if (action === 'input.action' || action === 'ui.action') {
      const reply: RemoteErrorReply = {
        ok: false,
        error: '鸿蒙系统未向普通应用开放键鼠注入。窗口截屏和剪贴板可用；触控需要系统无障碍授权。',
      };
      return JSON.stringify(reply);
    }
    if (action === 'ui.snapshot') {
      const reply: RemoteOkNodesReply = { ok: true, result: { nodes: [] } };
      return JSON.stringify(reply);
    }
    const unsupported: RemoteErrorReply = { ok: false, error: `unsupported action ${action}` };
    return JSON.stringify(unsupported);
  }

  private async captureScreen(): Promise<string> {
    const win = await window.getLastWindow(getContext(this));
    const pixel = await win.snapshot();
    try {
      const packer = image.createImagePacker();
      const packOpts: image.PackingOption = { format: 'image/jpeg', quality: 55 };
      const packed = await packer.packing(pixel, packOpts);
      const bytes = new Uint8Array(packed);
      const helper = new util.Base64Helper();
      const imageB64 = helper.encodeToStringSync(bytes);
      const info = pixel.getImageInfoSync();
      const reply: RemoteOkCaptureReply = {
        ok: true,
        result: {
          mime: 'image/jpeg',
          width: info.size.width,
          height: info.size.height,
          screen_width: info.size.width,
          screen_height: info.size.height,
          image_b64: imageB64,
        },
      };
      return JSON.stringify(reply);
    } finally {
      pixel.release();
    }
  }

  build() {
    Column() {
      if (this.consoleUrl.length > 0) {
        Web({ src: this.consoleUrl, controller: this.controller })
          .javaScriptAccess(true)
          .domStorageAccess(true)
          .databaseAccess(true)
          .zoomAccess(false)
          .mixedMode(MixedMode.All)
          .backgroundColor(this.pageBgColor)
          .javaScriptProxy({
            object: this.harmonyBridge,
            name: 'MoraLinkHarmony',
            methodList: [
              'getDeviceKind',
              'openViewer',
              'openViewerEx',
              'getHostStatusJson',
              'setSystemBarTheme',
              'getPreferredFitMode',
              'setPreferredFitMode',
              'setPreferredResolution',
              'getScreenResolutionJson',
              'getAppVersionJson',
              'downloadAndInstallUpdate',
              'openExternalUrl',
              'startTun',
              'startTunWithConfig',
              'stopTun',
              'notifyApproval',
            ],
            controller: this.controller,
          })
          .width('100%')
          .height('100%')
          .expandSafeArea([SafeAreaType.SYSTEM], [SafeAreaEdge.BOTTOM])
      } else if (this.bootError.length > 0) {
        Column() {
          Text('MoraLink 启动失败')
            .fontSize(18)
            .fontWeight(FontWeight.Medium)
            .fontColor('#F8FAFC')
            .margin({ bottom: 8 })
          Text(this.bootError)
            .fontSize(14)
            .fontColor('#94A3B8')
        }
        .width('100%')
        .height('100%')
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
        .padding(24)
      }
    }
    .width('100%')
    .height('100%')
    .backgroundColor(this.pageBgColor)
    .expandSafeArea([SafeAreaType.SYSTEM], [SafeAreaEdge.BOTTOM])
  }
}
