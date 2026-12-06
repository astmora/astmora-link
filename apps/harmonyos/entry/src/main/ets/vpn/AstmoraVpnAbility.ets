import { connection, VpnExtensionAbility, vpnExtension } from '@kit.NetworkKit';
import { Want } from '@kit.AbilityKit';
import { BusinessError, deviceInfo } from '@kit.BasicServicesKit';
import { fileIo } from '@kit.CoreFileKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import astmora from 'libastmora_ohos.so';

const BUNDLE_NAME: string = 'ai.astmora.moralink';
const LOG_DOMAIN: number = 0xD004D01;
const LOG_TAG: string = 'MoraLinkVpn';

interface VpnBypassConfig {
  bypass_lan: boolean;
  bypass_china_ips: boolean;
  exclude_routes: string[];
}

interface VpnSubnetRouteDto {
  cidr: string;
  node_id: string;
}

interface IncomingVpnCfg {
  local_vip?: string;
  exit_node?: string;
  bypass_lan?: boolean;
  bypass_china_ips?: boolean;
  exclude_routes?: string[];
  bypass?: VpnBypassConfig;
  accept_routes?: boolean;
  subnet_routes?: VpnSubnetRouteDto[];
  subnet_cidrs?: string[];
}

interface NormalizedVpnCfg {
  local_vip: string;
  peers: string[];
  bypass: VpnBypassConfig;
  exit_node?: string;
  subnet_routes?: VpnSubnetRouteDto[];
  installed_subnet_cidrs?: string[];
}

interface HarmonyPlatformBudget {
  platform: string;
  api: number;
}

interface RoutePlanReq {
  platform: HarmonyPlatformBudget;
  mandatory_routes: string[];
  exit_enabled: boolean;
  bypass: VpnBypassConfig;
}

interface RoutePlanData {
  included?: string[];
  excluded?: string[];
  dns_servers?: string[];
}

interface RoutePlanResp {
  ok?: boolean;
  plan?: RoutePlanData;
  error?: string;
}

interface VpnStartFdResp {
  ok?: boolean;
  vpn_active?: boolean;
  error?: string;
}

interface VpnCoreStartCfg {
  state_dir: string;
  mode: string;
  node_name: string;
}

interface VpnMarkerPayload {
  active: boolean;
  local_vip: string;
  exit_node: string;
  updated_at: number;
}

interface ExcludedRouteInfo extends vpnExtension.RouteInfo {
  isExcludedRoute?: boolean;
}

function sanitizeExcludeCidrs(rawRoutes?: string[]): string[] {
  const out: string[] = [];
  if (!rawRoutes || rawRoutes.length === 0) {
    return out;
  }
  const ipv4Re = /^\d{1,3}(\.\d{1,3}){3}(\/\d{1,2})?$/;
  for (let i = 0; i < rawRoutes.length; i++) {
    const line = (rawRoutes[i] || '').trim();
    if (
      line.length === 0 ||
      line.startsWith('#') ||
      line.startsWith('//') ||
      line.startsWith(';')
    ) {
      continue;
    }
    let candidate = line.toLowerCase();
    if (candidate.startsWith('ip-cidr,')) {
      const parts = candidate.substring('ip-cidr,'.length).split(',');
      candidate = parts.length > 0 ? parts[0].trim() : '';
    } else if (candidate.startsWith('ip:')) {
      candidate = candidate.substring('ip:'.length).trim();
    }
    if (ipv4Re.test(candidate)) {
      const cidr = candidate.includes('/') ? candidate : `${candidate}/32`;
      const sp = cidr.split('/');
      const pfx = Number(sp[1] ?? '32');
      if (pfx >= 2 && pfx <= 32) {
        out.push(cidr);
      }
    }
  }
  return out;
}

/**
 * Naturally process-isolated HarmonyOS NEXT VpnExtensionAbility (`ai.astmora.moralink`).
 * Delegates exact API 18/20/23 route ceiling planning to unified Rust `astmora.planRoutesJson`.
 */
export default class AstmoraVpnAbility extends VpnExtensionAbility {
  private vpnHandle: bigint = 0n;
  private vpnConn?: vpnExtension.VpnConnection;
  private netCon?: connection.NetConnection;
  private netPokeTimer: number = -1;

  private scheduleNetworkPoke(): void {
    if (this.netPokeTimer >= 0) {
      clearTimeout(this.netPokeTimer);
    }
    this.netPokeTimer = setTimeout(() => {
      this.netPokeTimer = -1;
      if (this.vpnHandle !== 0n) {
        try {
          astmora.pokeReconnect(this.vpnHandle);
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

  private writeVpnMarker(marker: VpnMarkerPayload): void {
    try {
      const markerPath = `${this.context.filesDir}/vpn_active.json`;
      const f = fileIo.openSync(
        markerPath,
        fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC | fileIo.OpenMode.WRITE_ONLY
      );
      try {
        fileIo.writeSync(f.fd, JSON.stringify(marker));
      } finally {
        fileIo.closeSync(f);
      }
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'Failed to write vpn_active.json: %{public}s', `${err}`);
    }
  }

  private removeVpnMarker(): void {
    try {
      const markerPath = `${this.context.filesDir}/vpn_active.json`;
      if (fileIo.accessSync(markerPath)) {
        fileIo.unlinkSync(markerPath);
      }
    } catch (_err) {
      // ignore
    }
  }

  onCreate(want: Want): void {
    this.setup(want).catch((err: Error) => {
      this.removeVpnMarker();
      hilog.error(LOG_DOMAIN, LOG_TAG, 'AstmoraVpnAbility setup failed: %{public}s', `${err}`);
    });
  }

  private async setup(want: Want): Promise<void> {
    let localVip = (want.parameters?.['local_vip'] as string) || '10.123.45.2';
    const mandatoryRoutes = (want.parameters?.['mandatory_routes'] as string[]) || [`${localVip}/32`];
    const rawVpnCfgJson = (want.parameters?.['vpn_cfg_json'] as string) || '{}';

    let incoming: IncomingVpnCfg = {};
    try {
      incoming = JSON.parse(rawVpnCfgJson) as IncomingVpnCfg;
    } catch (_err) {
      incoming = {};
    }

    if (incoming.local_vip && incoming.local_vip.trim().length > 0) {
      localVip = incoming.local_vip.trim();
    }
    const exitNode = (incoming.exit_node || '').trim();
    const exitEnabled = exitNode.length > 0 || Boolean(want.parameters?.['exit_enabled']);

    const bypassLan = incoming.bypass?.bypass_lan ?? incoming.bypass_lan ?? true;
    const bypassChina = incoming.bypass?.bypass_china_ips ?? incoming.bypass_china_ips ?? true;
    const acceptRoutes = incoming.accept_routes ?? true;
    const rawExclude = incoming.bypass?.exclude_routes ?? incoming.exclude_routes ?? [];
    const normalizedBypass: VpnBypassConfig = {
      bypass_lan: bypassLan,
      bypass_china_ips: bypassChina,
      exclude_routes: sanitizeExcludeCidrs(rawExclude),
    };

    const effectiveMandatory: string[] = [];
    for (let i = 0; i < mandatoryRoutes.length; i++) {
      const r = (mandatoryRoutes[i] || '').trim();
      if (r.length > 0 && !effectiveMandatory.includes(r)) {
        effectiveMandatory.push(r);
      }
    }
    const subnetRoutes: VpnSubnetRouteDto[] = [];
    const installedSubnetCidrs: string[] = [];
    if (acceptRoutes) {
      const rawCidrs = incoming.subnet_cidrs ?? [];
      for (let i = 0; i < rawCidrs.length; i++) {
        const c = (rawCidrs[i] || '').trim();
        if (/^\d{1,3}(\.\d{1,3}){3}\/\d{1,2}$/.test(c)) {
          if (!installedSubnetCidrs.includes(c)) installedSubnetCidrs.push(c);
          if (!effectiveMandatory.includes(c)) effectiveMandatory.push(c);
        }
      }
      const rawEntries = incoming.subnet_routes ?? [];
      for (let i = 0; i < rawEntries.length; i++) {
        const item = rawEntries[i];
        const c = (item?.cidr || '').trim();
        const nid = (item?.node_id || '').trim();
        if (/^\d{1,3}(\.\d{1,3}){3}\/\d{1,2}$/.test(c) && nid.length > 0) {
          subnetRoutes.push({ cidr: c, node_id: nid });
          if (!installedSubnetCidrs.includes(c)) installedSubnetCidrs.push(c);
          if (!effectiveMandatory.includes(c)) effectiveMandatory.push(c);
        }
      }
    }

    const normalizedCfg: NormalizedVpnCfg = exitNode.length > 0
      ? {
          local_vip: localVip,
          peers: [],
          bypass: normalizedBypass,
          exit_node: exitNode,
          subnet_routes: subnetRoutes,
          installed_subnet_cidrs: installedSubnetCidrs,
        }
      : {
          local_vip: localVip,
          peers: [],
          bypass: normalizedBypass,
          subnet_routes: subnetRoutes,
          installed_subnet_cidrs: installedSubnetCidrs,
        };
    const vpnCfgJson = JSON.stringify(normalizedCfg);

    const routeReq: RoutePlanReq = {
      platform: { platform: 'harmony_os', api: deviceInfo.sdkApiVersion },
      mandatory_routes: effectiveMandatory,
      exit_enabled: exitEnabled,
      bypass: normalizedBypass,
    };
    const planResp = JSON.parse(astmora.planRoutesJson(JSON.stringify(routeReq))) as RoutePlanResp;
    if (!planResp.ok || !planResp.plan) {
      this.removeVpnMarker();
      hilog.error(LOG_DOMAIN, LOG_TAG, 'planRoutesJson rejected: %{public}s', planResp.error ?? 'unknown');
      return;
    }

    const routes: vpnExtension.RouteInfo[] = [];
    const included = planResp.plan.included ?? [];
    for (let i = 0; i < included.length; i++) {
      const cidr = included[i];
      const parts = cidr.split('/');
      const addr = parts[0] ?? '0.0.0.0';
      const pfx = Number(parts[1] ?? '32');
      routes.push({
        interface: '',
        destination: { address: { address: addr, family: 1 }, prefixLength: pfx },
        gateway: { address: '0.0.0.0', family: 1 },
        hasGateway: false,
        isDefaultRoute: pfx === 0,
      });
    }

    const excluded = planResp.plan.excluded ?? [];
    for (let i = 0; i < excluded.length; i++) {
      const cidr = excluded[i];
      const parts = cidr.split('/');
      const addr = parts[0] ?? '0.0.0.0';
      const pfx = Number(parts[1] ?? '32');
      const exRoute: ExcludedRouteInfo = {
        interface: '',
        destination: { address: { address: addr, family: 1 }, prefixLength: pfx },
        gateway: { address: '0.0.0.0', family: 1 },
        hasGateway: false,
        isDefaultRoute: false,
        isExcludedRoute: true,
      };
      routes.push(exRoute);
    }

    this.vpnConn = vpnExtension.createVpnConnection(this.context);
    const tunFd = await this.vpnConn.create({
      addresses: [{ address: { address: localVip, family: 1 }, prefixLength: 32 }],
      routes,
      dnsAddresses: planResp.plan.dns_servers ?? [],
      mtu: 1280,
      isIPv4Accepted: true,
      isIPv6Accepted: false,
      blockedApplications: [BUNDLE_NAME],
    });

    try {
      const coreCfg: VpnCoreStartCfg = {
        state_dir: this.context.filesDir,
        mode: 'node',
        node_name: 'HarmonyOS-VPN',
      };
      this.vpnHandle = astmora.start(JSON.stringify(coreCfg));
      if (this.vpnHandle === 0n || tunFd < 0) {
        this.removeVpnMarker();
        this.vpnConn?.destroy();
        this.vpnConn = undefined;
        hilog.error(LOG_DOMAIN, LOG_TAG, 'VPN core handle or tunFd invalid');
        return;
      }
      // C++ N-API duplicates fd via F_DUPFD_CLOEXEC before handing OwnedFd to Rust.
      const rawReply = astmora.vpnStartFd(this.vpnHandle, tunFd, 1280, vpnCfgJson);
      const startResp = JSON.parse(rawReply || '{}') as VpnStartFdResp;
      if (!startResp.ok) {
        this.removeVpnMarker();
        hilog.error(LOG_DOMAIN, LOG_TAG, 'vpnStartFd rejected: %{public}s', startResp.error ?? 'unknown');
        astmora.stop(this.vpnHandle);
        this.vpnHandle = 0n;
        this.vpnConn?.destroy();
        this.vpnConn = undefined;
        return;
      }
      this.writeVpnMarker({
        active: true,
        local_vip: localVip,
        exit_node: exitNode,
        updated_at: Date.now(),
      });
      this.registerNetworkWatcher();
    } finally {
      if (tunFd >= 0) {
        astmora.closeFd(tunFd);
      }
    }
  }

  onDestroy(): void {
    this.unregisterNetworkWatcher();
    this.removeVpnMarker();
    if (this.vpnHandle !== 0n) {
      astmora.vpnStop(this.vpnHandle);
      astmora.stop(this.vpnHandle);
      this.vpnHandle = 0n;
    }
    this.vpnConn?.destroy();
    this.vpnConn = undefined;
  }
}
