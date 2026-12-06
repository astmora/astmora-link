import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Activity,
  CheckCircle2,
  Cloud,
  Edit3,
  Globe,
  KeyRound,
  Lock,
  Plus,
  Power,
  Radar,
  RefreshCw,
  Settings2,
  Shield,
  Sparkles,
  Trash2,
  Upload,
  XCircle,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Select } from './ui/input';
import {
  gatewayApi,
  type DiscoveredPort,
  type GatewayAccessLogEntry,
  type GatewayAuthMode,
  type GatewayCertView,
  type GatewayDnsProviderView,
  type GatewayRouteView,
  type GatewayStatusSnapshot,
  type GatewayUpstreamKind,
  type SaveGatewayRouteInput,
  type SpaceshipDnsRecord,
  type SpaceshipDomainItem,
} from '../lib/gatewayApi';
import type { AssetSummary } from './app/types';
import { cn } from '../lib/utils';

type GatewaySubTab = 'routes' | 'certs' | 'dns' | 'logs';

interface GatewayPanelProps {
  accessKey: string;
  assets: AssetSummary[];
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

function formatTs(ts?: number | null): string {
  if (!ts) return '-';
  try {
    return new Date(ts * 1000).toLocaleString();
  } catch {
    return String(ts);
  }
}

function daysUntil(ts?: number | null): number | null {
  if (!ts) return null;
  return Math.floor((ts * 1000 - Date.now()) / 86_400_000);
}

function recordDisplayValue(rec: SpaceshipDnsRecord): string {
  if (typeof rec.address === 'string' && rec.address) return rec.address;
  if (typeof rec.cname === 'string' && rec.cname) return rec.cname;
  if (typeof rec.value === 'string' && rec.value) return rec.value;
  if (typeof rec.aliasName === 'string' && rec.aliasName) return rec.aliasName;
  if (typeof rec.exchange === 'string' && rec.exchange) {
    return `${rec.preference ?? 10} ${rec.exchange}`;
  }
  if (typeof rec.nameserver === 'string' && rec.nameserver) return rec.nameserver;
  const { type: _t, name: _n, ttl: _ttl, ...rest } = rec;
  return JSON.stringify(rest);
}

export function GatewayPanel({ accessKey, assets, onNotify }: GatewayPanelProps) {
  const [tab, setTab] = useState<GatewaySubTab>('routes');
  const [loading, setLoading] = useState(false);
  const [status, setStatus] = useState<GatewayStatusSnapshot | null>(null);
  const [routes, setRoutes] = useState<GatewayRouteView[]>([]);
  const [certs, setCerts] = useState<GatewayCertView[]>([]);
  const [providers, setProviders] = useState<GatewayDnsProviderView[]>([]);
  const [logs, setLogs] = useState<GatewayAccessLogEntry[]>([]);
  const [logFilter, setLogFilter] = useState('');

  // Listener config dialog
  const [cfgOpen, setCfgOpen] = useState(false);
  const [cfgEnabled, setCfgEnabled] = useState(false);
  const [cfgHttpBind, setCfgHttpBind] = useState('0.0.0.0:80');
  const [cfgHttpsBind, setCfgHttpsBind] = useState('0.0.0.0:443');
  const [savingCfg, setSavingCfg] = useState(false);

  // Route modal
  const [routeModalOpen, setRouteModalOpen] = useState(false);
  const [editingRouteId, setEditingRouteId] = useState<string | null>(null);
  const [rtName, setRtName] = useState('');
  const [rtDomains, setRtDomains] = useState('');
  const [rtPathPrefix, setRtPathPrefix] = useState('/');
  const [rtStripPrefix, setRtStripPrefix] = useState(false);
  const [rtUpstreamKind, setRtUpstreamKind] = useState<GatewayUpstreamKind>('direct');
  const [rtScheme, setRtScheme] = useState<'http' | 'https'>('http');
  const [rtHost, setRtHost] = useState('127.0.0.1');
  const [rtPort, setRtPort] = useState('8080');
  const [rtNodeId, setRtNodeId] = useState('');
  const [rtTlsInsecure, setRtTlsInsecure] = useState(false);
  const [rtCertId, setRtCertId] = useState('');
  const [rtForceHttps, setRtForceHttps] = useState(false);
  const [rtWebsocket, setRtWebsocket] = useState(true);
  const [rtPreserveHost, setRtPreserveHost] = useState(false);
  const [rtAuthMode, setRtAuthMode] = useState<GatewayAuthMode>('none');
  const [rtBasicUser, setRtBasicUser] = useState('');
  const [rtBasicPass, setRtBasicPass] = useState('');
  const [rtCustomHeaders, setRtCustomHeaders] = useState('');
  const [rtEnabled, setRtEnabled] = useState(true);
  const [savingRoute, setSavingRoute] = useState(false);
  const [scannedPorts, setScannedPorts] = useState<DiscoveredPort[]>([]);
  const [scanningPorts, setScanningPorts] = useState(false);
  const [scanPortsError, setScanPortsError] = useState('');

  // Manual cert modal
  const [manualCertOpen, setManualCertOpen] = useState(false);
  const [mcName, setMcName] = useState('');
  const [mcDomains, setMcDomains] = useState('');
  const [mcCertPem, setMcCertPem] = useState('');
  const [mcKeyPem, setMcKeyPem] = useState('');
  const [savingCert, setSavingCert] = useState(false);

  // ACME cert modal
  const [acmeOpen, setAcmeOpen] = useState(false);
  const [acmeName, setAcmeName] = useState('');
  const [acmeDomains, setAcmeDomains] = useState('');
  const [acmeEmail, setAcmeEmail] = useState('');
  const [acmeChallenge, setAcmeChallenge] = useState<'dns01' | 'http01'>('dns01');
  const [acmeProviderId, setAcmeProviderId] = useState('');
  const [acmeStaging, setAcmeStaging] = useState(false);
  const [acmeAutoRenew, setAcmeAutoRenew] = useState(true);
  const [issuingAcme, setIssuingAcme] = useState(false);
  const [renewingCertId, setRenewingCertId] = useState<string | null>(null);

  // DNS Provider modal & Spaceship browser
  const [dnsModalOpen, setDnsModalOpen] = useState(false);
  const [editingDnsId, setEditingDnsId] = useState<string | null>(null);
  const [dnsName, setDnsName] = useState('Spaceship 主账号');
  const [dnsApiBase, setDnsApiBase] = useState('https://spaceship.dev/api/v1');
  const [dnsApiKey, setDnsApiKey] = useState('');
  const [dnsApiSecret, setDnsApiSecret] = useState('');
  const [savingDns, setSavingDns] = useState(false);

  const [selectedProviderId, setSelectedProviderId] = useState<string>('');
  const [spDomains, setSpDomains] = useState<SpaceshipDomainItem[]>([]);
  const [loadingSpDomains, setLoadingSpDomains] = useState(false);
  const [selectedDomain, setSelectedDomain] = useState('');
  const [manualDomainInput, setManualDomainInput] = useState('');
  const [spRecords, setSpRecords] = useState<SpaceshipDnsRecord[]>([]);
  const [loadingSpRecords, setLoadingSpRecords] = useState(false);

  // Add DNS Record form
  const [recType, setRecType] = useState('A');
  const [recName, setRecName] = useState('*');
  const [recValue, setRecValue] = useState('');
  const [recTtl, setRecTtl] = useState('3600');
  const [recPriority, setRecPriority] = useState('10');
  const [recForce, setRecForce] = useState(false);
  const [savingRecord, setSavingRecord] = useState(false);

  const peerNodes = useMemo(() => {
    const seen = new Map<string, { nodeId: string; name: string; online: boolean; vip?: string }>();
    for (const a of assets) {
      if (a.host_node_id && !seen.has(a.host_node_id)) {
        seen.set(a.host_node_id, {
          nodeId: a.host_node_id,
          name: a.alias || a.name,
          online: a.online,
          vip: a.virtual_ip,
        });
      }
    }
    return Array.from(seen.values());
  }, [assets]);

  const nodeLabelMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const n of peerNodes) {
      m.set(n.nodeId, n.name);
    }
    return m;
  }, [peerNodes]);

  const loadAll = useCallback(async () => {
    if (!accessKey) return;
    setLoading(true);
    try {
      const [st, rts, crts, provs] = await Promise.all([
        gatewayApi.getStatus(accessKey),
        gatewayApi.listRoutes(accessKey),
        gatewayApi.listCerts(accessKey),
        gatewayApi.listDnsProviders(accessKey),
      ]);
      setStatus(st);
      setRoutes(rts);
      setCerts(crts);
      setProviders(provs);
      if (provs.length > 0 && !selectedProviderId) {
        setSelectedProviderId(provs[0].id);
      }
    } catch (e) {
      onNotify(`加载轻网关数据失败: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      setLoading(false);
    }
  }, [accessKey, onNotify, selectedProviderId]);

  const loadLogs = useCallback(async () => {
    if (!accessKey) return;
    try {
      const list = await gatewayApi.listLogs(accessKey, 200);
      setLogs(list);
    } catch (e) {
      onNotify(`加载访问日志失败: ${e instanceof Error ? e.message : String(e)}`, 'error');
    }
  }, [accessKey, onNotify]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  useEffect(() => {
    if (tab === 'logs') {
      void loadLogs();
    }
  }, [tab, loadLogs]);

  const openListenerConfig = () => {
    setCfgEnabled(status?.enabled ?? true);
    setCfgHttpBind(status?.httpBind || '0.0.0.0:80');
    setCfgHttpsBind(status?.httpsBind || '0.0.0.0:443');
    setCfgOpen(true);
  };

  const handleSaveConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingCfg(true);
    try {
      const st = await gatewayApi.updateConfig(accessKey, {
        enabled: cfgEnabled,
        httpBind: cfgHttpBind.trim(),
        httpsBind: cfgHttpsBind.trim(),
      });
      setStatus(st);
      setCfgOpen(false);
      onNotify(st.enabled ? '轻网关监听配置已应用' : '轻网关已关闭');
    } catch (err) {
      onNotify(`保存监听配置失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setSavingCfg(false);
    }
  };

  const handleScanPorts = useCallback(
    async (kind: GatewayUpstreamKind, nodeId?: string) => {
      if (kind === 'self_console' || kind === 'static') return;
      if (kind === 'peerlink' && !nodeId) {
        setScannedPorts([]);
        setScanPortsError('请先选择一个在线 PeerLink 节点');
        return;
      }
      setScanningPorts(true);
      setScanPortsError('');
      try {
        const list = await gatewayApi.discoverPorts(
          accessKey,
          kind === 'peerlink' ? nodeId : undefined,
        );
        setScannedPorts(list);
        if (list.length === 0) {
          setScanPortsError('未扫描到可反代的监听端口');
        }
      } catch (err) {
        setScannedPorts([]);
        setScanPortsError(err instanceof Error ? err.message : String(err));
      } finally {
        setScanningPorts(false);
      }
    },
    [accessKey],
  );

  // ── Routes Actions ──

  const openCreateRoute = () => {
    setEditingRouteId(null);
    setRtName('');
    setRtDomains('');
    setRtPathPrefix('/');
    setRtStripPrefix(false);
    setRtUpstreamKind('direct');
    setRtScheme('http');
    setRtHost('127.0.0.1');
    setRtPort('8080');
    setRtNodeId(peerNodes[0]?.nodeId || '');
    setRtTlsInsecure(false);
    setRtCertId('');
    setRtForceHttps(false);
    setRtWebsocket(true);
    setRtPreserveHost(false);
    setRtAuthMode('none');
    setRtBasicUser('');
    setRtBasicPass('');
    setRtCustomHeaders('');
    setRtEnabled(true);
    setScannedPorts([]);
    setScanPortsError('');
    setRouteModalOpen(true);
    void handleScanPorts('direct');
  };

  const openEditRoute = (r: GatewayRouteView) => {
    setEditingRouteId(r.id);
    setRtName(r.name);
    setRtDomains(r.domains.join(', '));
    setRtPathPrefix(r.pathPrefix || '/');
    setRtStripPrefix(r.stripPrefix);
    const kind = (r.upstreamKind as GatewayUpstreamKind) || 'direct';
    setRtUpstreamKind(kind);
    setRtScheme(r.upstreamScheme === 'https' ? 'https' : 'http');
    setRtHost(r.upstreamHost || '127.0.0.1');
    setRtPort(String(r.upstreamPort || 80));
    setRtNodeId(r.upstreamNodeId || '');
    setRtTlsInsecure(r.upstreamTlsInsecure);
    setRtCertId(r.certId || '');
    setRtForceHttps(r.forceHttps);
    setRtWebsocket(r.websocketEnabled);
    setRtPreserveHost(r.preserveHost);
    setRtAuthMode((r.authMode as GatewayAuthMode) || 'none');
    setRtBasicUser(r.basicUsername || '');
    setRtBasicPass('');
    setRtCustomHeaders(
      Object.entries(r.customHeaders || {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n'),
    );
    setRtEnabled(r.enabled);
    setScannedPorts([]);
    setScanPortsError('');
    setRouteModalOpen(true);
    if (kind === 'direct') {
      void handleScanPorts('direct');
    } else if (kind === 'peerlink' && r.upstreamNodeId) {
      const target = peerNodes.find((n) => n.nodeId === r.upstreamNodeId);
      if (target?.online) void handleScanPorts('peerlink', r.upstreamNodeId);
    }
  };

  const handleSaveRoute = async (e: React.FormEvent) => {
    e.preventDefault();
    const domainList = rtDomains
      .split(/[\s,;\n]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (domainList.length === 0) {
      onNotify('请至少填写一个绑定域名或泛域名', 'error');
      return;
    }
    const headersMap: Record<string, string> = {};
    for (const line of rtCustomHeaders.split('\n')) {
      const idx = line.indexOf(':');
      if (idx > 0) {
        const k = line.slice(0, idx).trim();
        const v = line.slice(idx + 1).trim();
        if (k) headersMap[k] = v;
      }
    }
    const payload: SaveGatewayRouteInput = {
      name: rtName.trim() || domainList[0],
      domains: domainList,
      pathPrefix: rtPathPrefix.trim() || '/',
      stripPrefix: rtStripPrefix,
      upstreamKind: rtUpstreamKind,
      upstreamScheme: rtScheme,
      upstreamHost:
        rtUpstreamKind === 'static' ? rtHost.trim() : rtHost.trim() || '127.0.0.1',
      upstreamPort:
        rtUpstreamKind === 'static'
          ? 0
          : Number(rtPort) || (rtScheme === 'https' ? 443 : 80),
      upstreamNodeId: rtUpstreamKind === 'peerlink' ? rtNodeId : null,
      upstreamTlsInsecure: rtTlsInsecure,
      certId: rtCertId,
      forceHttps: rtForceHttps,
      websocketEnabled: rtUpstreamKind === 'static' ? false : rtWebsocket,
      preserveHost: rtPreserveHost,
      customHeaders: headersMap,
      authMode: rtAuthMode,
      basicUsername: rtAuthMode === 'basic' ? rtBasicUser.trim() : undefined,
      basicPassword: rtAuthMode === 'basic' && rtBasicPass ? rtBasicPass : undefined,
      enabled: rtEnabled,
    };

    setSavingRoute(true);
    try {
      if (editingRouteId) {
        await gatewayApi.updateRoute(accessKey, editingRouteId, payload);
        onNotify('代理路由已更新并热生效');
      } else {
        await gatewayApi.createRoute(accessKey, payload);
        onNotify('代理路由已创建并热生效');
      }
      setRouteModalOpen(false);
      await loadAll();
    } catch (err) {
      onNotify(`保存路由失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setSavingRoute(false);
    }
  };

  const handleToggleRoute = async (r: GatewayRouteView) => {
    try {
      await gatewayApi.updateRoute(accessKey, r.id, {
        name: r.name,
        domains: r.domains,
        enabled: !r.enabled,
      });
      await loadAll();
    } catch (err) {
      onNotify(`切换状态失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  };

  const handleDeleteRoute = async (r: GatewayRouteView) => {
    if (!window.confirm(`确定删除代理路由「${r.name}」吗？`)) return;
    try {
      await gatewayApi.deleteRoute(accessKey, r.id);
      onNotify(`已删除路由「${r.name}」`);
      await loadAll();
    } catch (err) {
      onNotify(`删除失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  };

  // ── Certificates Actions ──

  const handleSaveManualCert = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingCert(true);
    try {
      const doms = mcDomains
        .split(/[\s,;\n]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      await gatewayApi.createManualCert(accessKey, {
        name: mcName.trim(),
        certPem: mcCertPem.trim(),
        keyPem: mcKeyPem.trim(),
        domains: doms.length > 0 ? doms : undefined,
      });
      setManualCertOpen(false);
      setMcName('');
      setMcDomains('');
      setMcCertPem('');
      setMcKeyPem('');
      onNotify('SSL 证书已加密入库并热加载到 SNI 引擎');
      await loadAll();
    } catch (err) {
      onNotify(`导入证书失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setSavingCert(false);
    }
  };

  const handleIssueAcme = async (e: React.FormEvent) => {
    e.preventDefault();
    const doms = acmeDomains
      .split(/[\s,;\n]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (doms.length === 0) {
      onNotify('请填写要签发证书的域名（支持 *.example.com）', 'error');
      return;
    }
    if (acmeChallenge === 'dns01' && !acmeProviderId) {
      onNotify('请选择 DNS-01 校验所用的 DNS 服务商', 'error');
      return;
    }
    setIssuingAcme(true);
    try {
      await gatewayApi.issueAcmeCert(accessKey, {
        name: acmeName.trim() || doms[0],
        domains: doms,
        email: acmeEmail.trim(),
        challenge: acmeChallenge,
        dnsProviderId: acmeChallenge === 'dns01' ? acmeProviderId : undefined,
        staging: acmeStaging,
        autoRenew: acmeAutoRenew,
      });
      setAcmeOpen(false);
      onNotify('ACME 证书签发成功并已热加载');
      await loadAll();
    } catch (err) {
      onNotify(`ACME 签发失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setIssuingAcme(false);
    }
  };

  const handleRenewCert = async (c: GatewayCertView) => {
    setRenewingCertId(c.id);
    try {
      await gatewayApi.renewCert(accessKey, c.id);
      onNotify(`证书「${c.name}」续期成功`);
      await loadAll();
    } catch (err) {
      onNotify(`续期失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setRenewingCertId(null);
    }
  };

  const handleDeleteCert = async (c: GatewayCertView) => {
    if (!window.confirm(`确定删除证书「${c.name}」吗？`)) return;
    try {
      await gatewayApi.deleteCert(accessKey, c.id);
      onNotify(`已删除证书「${c.name}」`);
      await loadAll();
    } catch (err) {
      onNotify(`删除证书失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  };

  // ── Spaceship DNS Actions ──

  const openCreateDns = () => {
    setEditingDnsId(null);
    setDnsName('Spaceship 主账号');
    setDnsApiBase('https://spaceship.dev/api/v1');
    setDnsApiKey('');
    setDnsApiSecret('');
    setDnsModalOpen(true);
  };

  const openEditDns = (p: GatewayDnsProviderView) => {
    setEditingDnsId(p.id);
    setDnsName(p.name);
    setDnsApiBase(p.apiBaseUrl || 'https://spaceship.dev/api/v1');
    setDnsApiKey('');
    setDnsApiSecret('');
    setDnsModalOpen(true);
  };

  const handleSaveDnsProvider = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingDns(true);
    try {
      if (editingDnsId) {
        await gatewayApi.updateDnsProvider(accessKey, editingDnsId, {
          name: dnsName.trim(),
          apiBaseUrl: dnsApiBase.trim(),
          apiKey: dnsApiKey.trim() || undefined,
          apiSecret: dnsApiSecret.trim() || undefined,
        });
        onNotify('Spaceship 服务商配置已更新');
      } else {
        const created = await gatewayApi.createDnsProvider(accessKey, {
          name: dnsName.trim(),
          provider: 'spaceship',
          apiBaseUrl: dnsApiBase.trim(),
          apiKey: dnsApiKey.trim(),
          apiSecret: dnsApiSecret.trim(),
        });
        setSelectedProviderId(created.id);
        onNotify('Spaceship DNS 服务商已加密保存');
      }
      setDnsModalOpen(false);
      await loadAll();
    } catch (err) {
      onNotify(`保存 DNS 服务商失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setSavingDns(false);
    }
  };

  const handleDeleteDnsProvider = async (p: GatewayDnsProviderView) => {
    if (!window.confirm(`确定删除 DNS 服务商「${p.name}」吗？`)) return;
    try {
      await gatewayApi.deleteDnsProvider(accessKey, p.id);
      if (selectedProviderId === p.id) {
        setSelectedProviderId('');
        setSpDomains([]);
        setSpRecords([]);
      }
      onNotify(`已删除「${p.name}」`);
      await loadAll();
    } catch (err) {
      onNotify(`删除失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  };

  const handleLoadSpaceshipDomains = async (providerId: string) => {
    if (!providerId) return;
    setLoadingSpDomains(true);
    try {
      const page = await gatewayApi.listSpaceshipDomains(accessKey, providerId);
      setSpDomains(page.items || []);
      if (page.items?.length && !selectedDomain) {
        const first = page.items[0].name;
        setSelectedDomain(first);
        void handleLoadSpaceshipRecords(providerId, first);
      }
    } catch (err) {
      onNotify(`拉取 Spaceship 域名失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setLoadingSpDomains(false);
    }
  };

  const handleLoadSpaceshipRecords = async (providerId: string, domain: string) => {
    if (!providerId || !domain.trim()) return;
    setLoadingSpRecords(true);
    setSelectedDomain(domain.trim());
    try {
      const page = await gatewayApi.listSpaceshipRecords(accessKey, providerId, domain.trim());
      setSpRecords(page.items || []);
    } catch (err) {
      onNotify(`拉取 DNS 记录失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setLoadingSpRecords(false);
    }
  };

  const handleSaveDnsRecord = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selectedProviderId || !selectedDomain) {
      onNotify('请先选择 Spaceship 服务商和域名', 'error');
      return;
    }
    const val = recValue.trim();
    if (!val) {
      onNotify('请填写记录值（如 IP、目标域名或 TXT 值）', 'error');
      return;
    }
    const t = recType.toUpperCase();
    const record: SpaceshipDnsRecord = {
      type: t,
      name: recName.trim() || '@',
      ttl: Number(recTtl) || 3600,
    };
    if (t === 'A' || t === 'AAAA') {
      record.address = val;
    } else if (t === 'CNAME') {
      record.cname = val;
    } else if (t === 'TXT') {
      record.value = val;
    } else if (t === 'ALIAS') {
      record.aliasName = val;
    } else if (t === 'MX') {
      record.exchange = val;
      record.preference = Number(recPriority) || 10;
    } else if (t === 'NS') {
      record.nameserver = val;
    } else {
      record.value = val;
    }

    setSavingRecord(true);
    try {
      await gatewayApi.saveSpaceshipRecords(
        accessKey,
        selectedProviderId,
        selectedDomain,
        [record],
        recForce,
      );
      onNotify(`已写入 ${t} 记录 (${record.name}.${selectedDomain})`);
      setRecValue('');
      await handleLoadSpaceshipRecords(selectedProviderId, selectedDomain);
    } catch (err) {
      onNotify(`写入 DNS 记录失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setSavingRecord(false);
    }
  };

  const handleDeleteDnsRecord = async (rec: SpaceshipDnsRecord) => {
    if (!selectedProviderId || !selectedDomain) return;
    if (!window.confirm(`确定删除 ${rec.type} 记录 ${rec.name} (${recordDisplayValue(rec)}) 吗？`)) {
      return;
    }
    try {
      await gatewayApi.deleteSpaceshipRecords(accessKey, selectedProviderId, selectedDomain, [rec]);
      onNotify('DNS 记录已删除');
      await handleLoadSpaceshipRecords(selectedProviderId, selectedDomain);
    } catch (err) {
      onNotify(`删除 DNS 记录失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  };

  const filteredLogs = useMemo(() => {
    const q = logFilter.trim().toLowerCase();
    if (!q) return logs;
    return logs.filter(
      (l) =>
        l.host.toLowerCase().includes(q) ||
        l.path.toLowerCase().includes(q) ||
        (l.routeName || '').toLowerCase().includes(q) ||
        l.clientIp.toLowerCase().includes(q) ||
        String(l.status).includes(q),
    );
  }, [logs, logFilter]);

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background text-foreground">
      {/* Header & Runtime Status Banner */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/75 bg-card/50 px-5 py-3.5">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <Globe className="h-4.5 w-4.5 text-primary" />
            <h2 className="text-[15px] font-semibold tracking-tight">
              轻网关（Reverse Proxy · SNI TLS · Spaceship DNS）
            </h2>
            {status?.enabled ? (
              <Badge variant="success" className="text-[10.5px]">
                运行中
              </Badge>
            ) : (
              <Badge variant="secondary" className="text-[10.5px]">
                未启用
              </Badge>
            )}
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-3 text-[11.5px] text-muted-foreground">
            <span className="inline-flex items-center gap-1">
              {status?.httpRunning ? (
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
              ) : (
                <XCircle className="h-3.5 w-3.5 text-muted-foreground/70" />
              )}
              HTTP: <code className="font-mono text-foreground/90">{status?.httpAddr || status?.httpBind || '-'}</code>
            </span>
            <span className="inline-flex items-center gap-1">
              {status?.httpsRunning ? (
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
              ) : (
                <XCircle className="h-3.5 w-3.5 text-muted-foreground/70" />
              )}
              HTTPS: <code className="font-mono text-foreground/90">{status?.httpsAddr || status?.httpsBind || '-'}</code>
            </span>
            <span>
              请求总数 <strong className="font-mono text-foreground">{status?.totalRequests ?? 0}</strong>
              {status && status.totalErrors > 0 && (
                <span className="ml-1.5 text-amber-500">({status.totalErrors} 异常)</span>
              )}
            </span>
          </div>
          {(status?.httpError || status?.httpsError) && (
            <div className="mt-1.5 rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-1 text-[11.5px] text-destructive">
              {[status.httpError, status.httpsError].filter(Boolean).join(' · ')}
            </div>
          )}
        </div>

        <div className="flex items-center gap-2">
          <Button size="sm" variant="outline" onClick={openListenerConfig}>
            <Settings2 className="mr-1.5 h-3.5 w-3.5" />
            监听端口设置
          </Button>
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              void loadAll();
              if (tab === 'logs') void loadLogs();
            }}
            disabled={loading}
          >
            <RefreshCw className={cn('mr-1.5 h-3.5 w-3.5', loading && 'animate-spin')} />
            刷新
          </Button>
        </div>
      </div>

      {/* Sub-navigation Tabs */}
      <div className="flex items-center justify-between gap-2 border-b border-border/70 px-5 pt-2">
        <div className="flex items-center gap-1">
          {[
            { id: 'routes' as const, label: `反向代理 (${routes.length})`, icon: Globe },
            { id: 'certs' as const, label: `SSL 证书 (${certs.length})`, icon: Lock },
            { id: 'dns' as const, label: `Spaceship 域名/DNS (${providers.length})`, icon: Cloud },
            { id: 'logs' as const, label: '访问日志', icon: Activity },
          ].map((item) => {
            const Icon = item.icon;
            const active = tab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => setTab(item.id)}
                className={cn(
                  'inline-flex items-center gap-1.5 border-b-2 px-3 py-2 text-[12.5px] font-medium transition-colors',
                  active
                    ? 'border-primary text-primary'
                    : 'border-transparent text-muted-foreground hover:text-foreground',
                )}
              >
                <Icon className="h-3.5 w-3.5" />
                {item.label}
              </button>
            );
          })}
        </div>

        <div className="pb-1.5">
          {tab === 'routes' && (
            <Button size="sm" onClick={openCreateRoute}>
              <Plus className="mr-1 h-3.5 w-3.5" />
              新建代理路由
            </Button>
          )}
          {tab === 'certs' && (
            <div className="flex items-center gap-2">
              <Button
                size="sm"
                variant="outline"
                onClick={() => setManualCertOpen(true)}
              >
                <Upload className="mr-1 h-3.5 w-3.5" />
                导入 PEM
              </Button>
              <Button
                size="sm"
                onClick={() => {
                  setAcmeProviderId(providers[0]?.id || '');
                  setAcmeOpen(true);
                }}
              >
                <Sparkles className="mr-1 h-3.5 w-3.5" />
                ACME 自动签发
              </Button>
            </div>
          )}
          {tab === 'dns' && (
            <Button size="sm" onClick={openCreateDns}>
              <Plus className="mr-1 h-3.5 w-3.5" />
              添加 Spaceship 凭据
            </Button>
          )}
        </div>
      </div>

      {/* Main Content */}
      <div className="flex-1 overflow-y-auto p-5">
        {/* ── TAB 1: PROXY HOSTS ────────────────────────────────────────── */}
        {tab === 'routes' && (
          <div className="space-y-3">
            {routes.length === 0 ? (
              <div className="rounded-xl border border-dashed border-border/80 bg-card/30 p-10 text-center">
                <Globe className="mx-auto h-9 w-9 text-muted-foreground/60" />
                <p className="mt-3 text-[14px] font-medium">还没有配置任何反向代理路由</p>
                <p className="mt-1 text-[12px] text-muted-foreground">
                  支持精确域名与泛域名（如 <code className="font-mono">*.example.com</code>），上游可直接反代本机服务或穿透至任意在线 PeerLink 内网节点。
                </p>
                <Button size="sm" className="mt-4" onClick={openCreateRoute}>
                  <Plus className="mr-1.5 h-3.5 w-3.5" />
                  创建第一条代理路由
                </Button>
              </div>
            ) : (
              <div className="grid gap-3">
                {routes.map((r) => (
                  <div
                    key={r.id}
                    className={cn(
                      'flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card/70 px-4 py-3 transition-colors',
                      r.enabled ? 'border-border/80' : 'border-border/50 opacity-65',
                    )}
                  >
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-[13.5px] font-semibold">{r.name}</span>
                        {r.domains.map((d) => (
                          <Badge
                            key={d}
                            variant={d.startsWith('*.') ? 'default' : 'secondary'}
                            className="font-mono text-[11px]"
                          >
                            {d}
                          </Badge>
                        ))}
                        {r.pathPrefix !== '/' && (
                          <Badge variant="outline" className="font-mono text-[10.5px]">
                            {r.pathPrefix}
                            {r.stripPrefix ? ' (strip)' : ''}
                          </Badge>
                        )}
                      </div>

                      <div className="flex flex-wrap items-center gap-2 text-[11.5px] text-muted-foreground">
                        <span className="font-mono text-foreground/90">
                          {r.upstreamKind === 'self_console'
                            ? '→ MoraLink 控制台自身'
                            : r.upstreamKind === 'static'
                              ? `→ 静态目录 ${r.upstreamHost}`
                              : r.upstreamKind === 'peerlink'
                                ? `→ PeerLink[${nodeLabelMap.get(r.upstreamNodeId || '') || r.upstreamNodeId?.slice(0, 12)}] ${r.upstreamScheme}://${r.upstreamHost}:${r.upstreamPort}`
                                : `→ ${r.upstreamScheme}://${r.upstreamHost}:${r.upstreamPort}`}
                        </span>
                        {r.forceHttps && (
                          <Badge variant="outline" className="text-[10px] text-emerald-500 border-emerald-500/40">
                            强制 HTTPS
                          </Badge>
                        )}
                        {r.websocketEnabled && (
                          <Badge variant="outline" className="text-[10px]">
                            WS
                          </Badge>
                        )}
                        {r.authMode === 'basic' && (
                          <Badge variant="outline" className="text-[10px] text-amber-500 border-amber-500/40">
                            <KeyRound className="mr-1 h-2.5 w-2.5" />
                            Basic Auth
                          </Badge>
                        )}
                        {r.authMode === 'moralink' && (
                          <Badge variant="outline" className="text-[10px] text-primary border-primary/40">
                            <Shield className="mr-1 h-2.5 w-2.5" />
                            MoraLink 零信任门禁
                          </Badge>
                        )}
                      </div>
                    </div>

                    <div className="flex items-center gap-1.5">
                      <Button
                        size="sm"
                        variant={r.enabled ? 'outline' : 'secondary'}
                        onClick={() => void handleToggleRoute(r)}
                        title={r.enabled ? '停用路由' : '启用路由'}
                      >
                        <Power className={cn('h-3.5 w-3.5', r.enabled && 'text-emerald-500')} />
                      </Button>
                      <Button size="sm" variant="outline" onClick={() => openEditRoute(r)}>
                        <Edit3 className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        className="text-destructive hover:bg-destructive/10"
                        onClick={() => void handleDeleteRoute(r)}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        {/* ── TAB 2: SSL CERTIFICATES ──────────────────────────────────── */}
        {tab === 'certs' && (
          <div className="space-y-3">
            {certs.length === 0 ? (
              <div className="rounded-xl border border-dashed border-border/80 bg-card/30 p-10 text-center">
                <Lock className="mx-auto h-9 w-9 text-muted-foreground/60" />
                <p className="mt-3 text-[14px] font-medium">暂无 SSL 证书</p>
                <p className="mt-1 text-[12px] text-muted-foreground">
                  可通过 Spaceship DNS-01 一键签发泛域名证书（<code className="font-mono">*.example.com</code>），或通过 HTTP-01 / 手动导入 PEM。
                </p>
              </div>
            ) : (
              <div className="grid gap-3">
                {certs.map((c) => {
                  const left = daysUntil(c.notAfter);
                  return (
                    <div
                      key={c.id}
                      className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border/80 bg-card/70 px-4 py-3"
                    >
                      <div className="min-w-0 flex-1 space-y-1.5">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-[13.5px] font-semibold">{c.name}</span>
                          <Badge variant="outline" className="text-[10.5px]">
                            {c.source === 'acme_dns01'
                              ? 'ACME DNS-01'
                              : c.source === 'acme_http01'
                                ? 'ACME HTTP-01'
                                : '手动导入'}
                          </Badge>
                          {c.acmeStaging && (
                            <Badge variant="secondary" className="text-[10px]">
                              Staging 测试
                            </Badge>
                          )}
                          {c.autoRenew && c.source !== 'manual' && (
                            <Badge variant="success" className="text-[10px]">
                              自动续期
                            </Badge>
                          )}
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5">
                          {c.domains.map((d) => (
                            <Badge key={d} variant="secondary" className="font-mono text-[10.5px]">
                              {d}
                            </Badge>
                          ))}
                        </div>
                        <div className="flex flex-wrap items-center gap-3 text-[11.5px] text-muted-foreground">
                          <span>签发者: {c.issuer || '-'}</span>
                          <span>到期时间: {formatTs(c.notAfter)}</span>
                          {left !== null && (
                            <span
                              className={cn(
                                'font-medium',
                                left < 15
                                  ? 'text-destructive'
                                  : left < 30
                                    ? 'text-amber-500'
                                    : 'text-emerald-500',
                              )}
                            >
                              剩余 {left} 天
                            </span>
                          )}
                        </div>
                        {c.lastError && (
                          <div className="text-[11px] text-destructive">最近错误: {c.lastError}</div>
                        )}
                      </div>

                      <div className="flex items-center gap-1.5">
                        {c.source !== 'manual' && (
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={renewingCertId === c.id}
                            onClick={() => void handleRenewCert(c)}
                          >
                            <RefreshCw
                              className={cn(
                                'mr-1 h-3.5 w-3.5',
                                renewingCertId === c.id && 'animate-spin',
                              )}
                            />
                            续期
                          </Button>
                        )}
                        <Button
                          size="sm"
                          variant="outline"
                          className="text-destructive hover:bg-destructive/10"
                          onClick={() => void handleDeleteCert(c)}
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </Button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}

        {/* ── TAB 3: SPACESHIP DNS & WILDCARD MANAGEMENT ───────────────── */}
        {tab === 'dns' && (
          <div className="grid gap-4 lg:grid-cols-[280px_1fr]">
            {/* Provider List */}
            <div className="space-y-2.5 rounded-xl border border-border/80 bg-card/50 p-3.5">
              <div className="text-[12px] font-semibold text-muted-foreground">
                已配置 DNS 服务商
              </div>
              {providers.length === 0 ? (
                <p className="text-[12px] text-muted-foreground">
                  点击右上角「添加 Spaceship 凭据」，录入 API Key 与 API Secret 即可管理域名与泛解析。
                </p>
              ) : (
                providers.map((p) => (
                  <div
                    key={p.id}
                    onClick={() => {
                      setSelectedProviderId(p.id);
                      void handleLoadSpaceshipDomains(p.id);
                    }}
                    className={cn(
                      'cursor-pointer rounded-lg border p-2.5 transition-colors',
                      selectedProviderId === p.id
                        ? 'border-primary bg-primary/[0.08]'
                        : 'border-border/70 bg-background/60 hover:border-border',
                    )}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-[13px] font-medium">{p.name}</span>
                      <div className="flex items-center gap-1">
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            openEditDns(p);
                          }}
                          className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                        >
                          <Edit3 className="h-3 w-3" />
                        </button>
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            void handleDeleteDnsProvider(p);
                          }}
                          className="rounded p-1 text-destructive hover:bg-destructive/10"
                        >
                          <Trash2 className="h-3 w-3" />
                        </button>
                      </div>
                    </div>
                    <div className="mt-1 flex items-center gap-1.5 text-[10.5px] text-muted-foreground">
                      <Badge variant="outline" className="text-[9.5px] uppercase">
                        {p.provider}
                      </Badge>
                      <span>{p.hasCredentials ? '凭据已加密' : '未配置密钥'}</span>
                    </div>
                  </div>
                ))
              )}

              {selectedProviderId && (
                <div className="space-y-2 border-t border-border/60 pt-3">
                  <div className="flex items-center justify-between">
                    <span className="text-[11.5px] font-medium text-muted-foreground">
                      Spaceship 域名列表
                    </span>
                    <Button
                      size="sm"
                      variant="ghost"
                      className="h-6 px-2 text-[11px]"
                      disabled={loadingSpDomains}
                      onClick={() => void handleLoadSpaceshipDomains(selectedProviderId)}
                    >
                      <RefreshCw className={cn('mr-1 h-3 w-3', loadingSpDomains && 'animate-spin')} />
                      拉取
                    </Button>
                  </div>
                  <div className="flex gap-1.5">
                    <Input
                      value={manualDomainInput}
                      onChange={(e) => setManualDomainInput(e.target.value)}
                      placeholder="或输入主域名如 example.com"
                      className="h-8 text-[12px]"
                    />
                    <Button
                      size="sm"
                      variant="outline"
                      className="h-8 shrink-0 px-2.5 text-[11.5px]"
                      onClick={() => {
                        if (manualDomainInput.trim()) {
                          void handleLoadSpaceshipRecords(
                            selectedProviderId,
                            manualDomainInput.trim(),
                          );
                        }
                      }}
                    >
                      查询
                    </Button>
                  </div>
                  <div className="max-h-60 space-y-1 overflow-y-auto">
                    {spDomains.map((d) => (
                      <button
                        key={d.name}
                        type="button"
                        onClick={() => void handleLoadSpaceshipRecords(selectedProviderId, d.name)}
                        className={cn(
                          'flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-left text-[12px] transition-colors',
                          selectedDomain === d.name
                            ? 'bg-primary text-primary-foreground font-medium'
                            : 'hover:bg-accent',
                        )}
                      >
                        <span className="truncate font-mono">{d.name}</span>
                        {d.lifecycleStatus && (
                          <span className="text-[10px] opacity-75">{d.lifecycleStatus}</span>
                        )}
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </div>

            {/* DNS Records Editor */}
            <div className="space-y-4 rounded-xl border border-border/80 bg-card/50 p-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <div className="text-[13.5px] font-semibold">
                    {selectedDomain ? `DNS 解析记录 · ${selectedDomain}` : '请选择或查询一个主域名'}
                  </div>
                  <div className="text-[11.5px] text-muted-foreground">
                    主机名填 <code className="font-mono">*</code> 即为泛域名解析（<code className="font-mono">*.{selectedDomain || 'example.com'}</code>），填 <code className="font-mono">@</code> 表示根域名。
                  </div>
                </div>
                {selectedDomain && selectedProviderId && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={loadingSpRecords}
                    onClick={() => void handleLoadSpaceshipRecords(selectedProviderId, selectedDomain)}
                  >
                    <RefreshCw className={cn('mr-1 h-3.5 w-3.5', loadingSpRecords && 'animate-spin')} />
                    刷新记录
                  </Button>
                )}
              </div>

              {/* Add Record Bar */}
              {selectedDomain && (
                <form
                  onSubmit={handleSaveDnsRecord}
                  className="grid gap-2 rounded-lg border border-border/70 bg-background/70 p-3 md:grid-cols-12"
                >
                  <Select
                    value={recType}
                    onChange={(e) => setRecType(e.target.value)}
                    className="h-9 px-2 text-[12px] md:col-span-2"
                  >
                    {['A', 'AAAA', 'CNAME', 'TXT', 'ALIAS', 'MX', 'NS'].map((t) => (
                      <option key={t} value={t}>
                        {t}
                      </option>
                    ))}
                  </Select>
                  <Input
                    value={recName}
                    onChange={(e) => setRecName(e.target.value)}
                    placeholder="主机名 (* / @ / sub)"
                    className="h-9 font-mono text-[12px] md:col-span-2"
                  />
                  <Input
                    value={recValue}
                    onChange={(e) => setRecValue(e.target.value)}
                    placeholder={
                      recType === 'A'
                        ? '服务器 IPv4（如 1.2.3.4）'
                        : recType === 'CNAME'
                          ? '目标域名'
                          : '记录值'
                    }
                    className="h-9 font-mono text-[12px] md:col-span-4"
                  />
                  <Input
                    value={recTtl}
                    onChange={(e) => setRecTtl(e.target.value)}
                    placeholder="TTL"
                    className="h-9 font-mono text-[12px] md:col-span-1"
                  />
                  {recType === 'MX' ? (
                    <Input
                      value={recPriority}
                      onChange={(e) => setRecPriority(e.target.value)}
                      placeholder="优先级"
                      className="h-9 font-mono text-[12px] md:col-span-1"
                    />
                  ) : (
                    <label className="flex items-center gap-1 text-[11px] text-muted-foreground md:col-span-1">
                      <input
                        type="checkbox"
                        checked={recForce}
                        onChange={(e) => setRecForce(e.target.checked)}
                      />
                      强覆
                    </label>
                  )}
                  <Button
                    type="submit"
                    size="sm"
                    disabled={savingRecord}
                    className="h-9 md:col-span-2"
                  >
                    <Plus className="mr-1 h-3.5 w-3.5" />
                    写入解析
                  </Button>
                </form>
              )}

              {/* Records Table */}
              <div className="overflow-x-auto rounded-lg border border-border/70">
                <table className="w-full text-left text-[12px]">
                  <thead className="border-b border-border/70 bg-muted/40 text-[11px] text-muted-foreground">
                    <tr>
                      <th className="px-3 py-2">类型</th>
                      <th className="px-3 py-2">主机名</th>
                      <th className="px-3 py-2">记录值</th>
                      <th className="px-3 py-2">TTL</th>
                      <th className="px-3 py-2 text-right">操作</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-border/50">
                    {spRecords.length === 0 ? (
                      <tr>
                        <td colSpan={5} className="px-3 py-8 text-center text-muted-foreground">
                          {selectedDomain ? '当前域名暂无解析记录或尚未拉取' : '请先在左侧选择 Spaceship 服务商并点击域名'}
                        </td>
                      </tr>
                    ) : (
                      spRecords.map((rec, idx) => (
                        <tr key={`${rec.type}-${rec.name}-${idx}`} className="hover:bg-accent/35">
                          <td className="px-3 py-2">
                            <Badge variant="outline" className="font-mono text-[10.5px]">
                              {rec.type}
                            </Badge>
                          </td>
                          <td className="px-3 py-2 font-mono">
                            {rec.name === '*' ? (
                              <Badge variant="default" className="font-mono text-[10.5px]">
                                * (泛解析)
                              </Badge>
                            ) : (
                              rec.name
                            )}
                          </td>
                          <td className="max-w-[360px] truncate px-3 py-2 font-mono text-[11.5px]">
                            {recordDisplayValue(rec)}
                          </td>
                          <td className="px-3 py-2 font-mono text-muted-foreground">
                            {rec.ttl ?? '-'}
                          </td>
                          <td className="px-3 py-2 text-right">
                            <Button
                              size="sm"
                              variant="ghost"
                              className="h-7 px-2 text-destructive hover:bg-destructive/10"
                              onClick={() => void handleDeleteDnsRecord(rec)}
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </Button>
                          </td>
                        </tr>
                      ))
                    )}
                  </tbody>
                </table>
              </div>
            </div>
          </div>
        )}

        {/* ── TAB 4: ACCESS LOGS ───────────────────────────────────────── */}
        {tab === 'logs' && (
          <div className="space-y-3">
            <div className="flex items-center justify-between gap-2">
              <Input
                value={logFilter}
                onChange={(e) => setLogFilter(e.target.value)}
                placeholder="筛选 Host / 路径 / 状态码 / 客户端 IP..."
                className="max-w-sm h-8 text-[12px]"
              />
              <Button size="sm" variant="outline" onClick={() => void loadLogs()}>
                <RefreshCw className="mr-1 h-3.5 w-3.5" />
                刷新日志
              </Button>
            </div>
            <div className="overflow-x-auto rounded-xl border border-border/75">
              <table className="w-full text-left text-[12px]">
                <thead className="border-b border-border/70 bg-muted/40 text-[11px] text-muted-foreground">
                  <tr>
                    <th className="px-3 py-2">时间</th>
                    <th className="px-3 py-2">状态</th>
                    <th className="px-3 py-2">方法</th>
                    <th className="px-3 py-2">Host / 路径</th>
                    <th className="px-3 py-2">路由 / 上游</th>
                    <th className="px-3 py-2">耗时</th>
                    <th className="px-3 py-2">客户端 IP</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border/50">
                  {filteredLogs.length === 0 ? (
                    <tr>
                      <td colSpan={7} className="px-3 py-8 text-center text-muted-foreground">
                        暂无网关访问记录
                      </td>
                    </tr>
                  ) : (
                    filteredLogs.map((l, i) => (
                      <tr key={`${l.ts}-${i}`} className="hover:bg-accent/35">
                        <td className="whitespace-nowrap px-3 py-1.5 font-mono text-[11px] text-muted-foreground">
                          {formatTs(l.ts)}
                        </td>
                        <td className="px-3 py-1.5">
                          <Badge
                            variant={
                              l.status >= 500
                                ? 'destructive'
                                : l.status >= 400
                                  ? 'secondary'
                                  : 'success'
                            }
                            className="font-mono text-[10.5px]"
                          >
                            {l.status}
                          </Badge>
                        </td>
                        <td className="px-3 py-1.5 font-mono text-[11px]">{l.method}</td>
                        <td className="max-w-[340px] truncate px-3 py-1.5 font-mono text-[11.5px]">
                          <span className="text-muted-foreground">{l.tls ? 'https://' : 'http://'}</span>
                          {l.host}
                          {l.path}
                        </td>
                        <td className="px-3 py-1.5 text-[11.5px]">
                          {l.routeName || '-'}{' '}
                          <span className="text-muted-foreground">({l.upstreamKind})</span>
                        </td>
                        <td className="px-3 py-1.5 font-mono text-[11px]">{l.latencyMs}ms</td>
                        <td className="px-3 py-1.5 font-mono text-[11px] text-muted-foreground">
                          {l.clientIp}
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </div>
        )}
      </div>

      {/* ── DIALOG: LISTENER CONFIG ──────────────────────────────────── */}
      <Dialog open={cfgOpen} onOpenChange={setCfgOpen} title="轻网关监听端口配置" className="max-w-md">
        <form onSubmit={handleSaveConfig} className="space-y-3 text-xs">
            <label className="flex items-center gap-2 font-medium">
              <input
                type="checkbox"
                checked={cfgEnabled}
                onChange={(e) => setCfgEnabled(e.target.checked)}
              />
              启用内嵌轻网关（HTTP / HTTPS 反向代理）
            </label>
            <div className="space-y-1">
              <label className="text-muted-foreground">HTTP 监听地址（留空关闭）</label>
              <Input
                value={cfgHttpBind}
                onChange={(e) => setCfgHttpBind(e.target.value)}
                placeholder="0.0.0.0:80 或 0.0.0.0:8080"
                className="font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <label className="text-muted-foreground">HTTPS 监听地址（留空关闭）</label>
              <Input
                value={cfgHttpsBind}
                onChange={(e) => setCfgHttpsBind(e.target.value)}
                placeholder="0.0.0.0:443 或 0.0.0.0:8443"
                className="font-mono text-xs"
              />
            </div>
            <p className="text-[11px] text-muted-foreground">
              提示：Linux 非 root 绑定 80/443 端口需提前执行{' '}
              <code className="font-mono">setcap cap_net_bind_service=+ep astmora-server</code>。
            </p>
            <div className="flex justify-end gap-2 pt-2">
              <Button type="button" variant="outline" size="sm" onClick={() => setCfgOpen(false)}>
                取消
              </Button>
              <Button type="submit" size="sm" disabled={savingCfg}>
                保存并热应用
              </Button>
            </div>
          </form>
      </Dialog>

      {/* ── DIALOG: CREATE / EDIT ROUTE ──────────────────────────────── */}
      <Dialog
        open={routeModalOpen}
        onOpenChange={setRouteModalOpen}
        title={editingRouteId ? '编辑代理路由' : '新建反向代理路由'}
        className="max-w-xl"
      >
        <form onSubmit={handleSaveRoute} className="max-h-[75vh] space-y-3 overflow-y-auto pr-1 text-xs">
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1">
                <label className="text-muted-foreground">路由名称</label>
                <Input
                  value={rtName}
                  onChange={(e) => setRtName(e.target.value)}
                  placeholder="例如：内网 NAS / 泛域名入口"
                  required
                />
              </div>
              <div className="space-y-1">
                <label className="text-muted-foreground">路径前缀（默认 /）</label>
                <Input
                  value={rtPathPrefix}
                  onChange={(e) => setRtPathPrefix(e.target.value)}
                  placeholder="/"
                  className="font-mono"
                />
              </div>
            </div>

            <div className="space-y-1">
              <label className="text-muted-foreground">
                绑定域名 / 泛域名（逗号分隔；<code className="font-mono">*.example.com</code> 匹配所有子域名，精确域名优先）
              </label>
              <Input
                value={rtDomains}
                onChange={(e) => setRtDomains(e.target.value)}
                placeholder="app.example.com 或 *.example.com"
                className="font-mono"
                required
              />
            </div>

            <div className="space-y-2 rounded-lg border border-border/70 bg-muted/20 p-3">
              <div className="flex items-center justify-between gap-2">
                <span className="font-medium">上游目标（Upstream）</span>
                {rtUpstreamKind !== 'self_console' && rtUpstreamKind !== 'static' && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-6 px-2 text-[11px]"
                    disabled={scanningPorts || (rtUpstreamKind === 'peerlink' && !rtNodeId)}
                    onClick={() => void handleScanPorts(rtUpstreamKind, rtNodeId)}
                  >
                    <Radar className={cn('mr-1 h-3 w-3', scanningPorts && 'animate-spin')} />
                    {scanningPorts
                      ? '扫描中…'
                      : rtUpstreamKind === 'peerlink'
                        ? '扫描节点端口'
                        : '扫描本机端口'}
                  </Button>
                )}
              </div>
              <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                {[
                  { id: 'direct' as const, label: '直连 HTTP/HTTPS' },
                  { id: 'peerlink' as const, label: 'PeerLink 节点穿透' },
                  { id: 'static' as const, label: '静态站点目录' },
                  { id: 'self_console' as const, label: 'MoraLink 控制台' },
                ].map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => {
                      setRtUpstreamKind(opt.id);
                      setScannedPorts([]);
                      setScanPortsError('');
                      if (opt.id === 'static' && (rtHost === '127.0.0.1' || !rtHost.startsWith('/'))) {
                        setRtHost('/opt/astmora-site/dist');
                      } else if (opt.id !== 'static' && rtHost.startsWith('/')) {
                        setRtHost('127.0.0.1');
                      }
                      if (opt.id === 'direct') {
                        void handleScanPorts('direct');
                      } else if (opt.id === 'peerlink' && rtNodeId) {
                        const target = peerNodes.find((n) => n.nodeId === rtNodeId);
                        if (target?.online) void handleScanPorts('peerlink', rtNodeId);
                      }
                    }}
                    className={cn(
                      'rounded-md border px-2.5 py-1.5 text-[11.5px] font-medium transition-colors',
                      rtUpstreamKind === opt.id
                        ? 'border-primary bg-primary/15 text-primary'
                        : 'border-border/70 bg-background hover:bg-accent',
                    )}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>

              {rtUpstreamKind === 'static' && (
                <div className="space-y-1">
                  <label className="text-muted-foreground">服务器静态文件目录（绝对路径）</label>
                  <Input
                    value={rtHost}
                    onChange={(e) => setRtHost(e.target.value)}
                    placeholder="/opt/astmora-site/dist"
                    className="h-9 font-mono text-xs"
                    required
                  />
                  <p className="text-[11px] text-muted-foreground">
                    内置 SPA 回退（自动匹配 <code className="font-mono">index.html</code>）、MIME 识别、ETag 与静态资源缓存，无需额外部署 Nginx。
                  </p>
                </div>
              )}

              {rtUpstreamKind === 'peerlink' && (
                <div className="space-y-1">
                  <label className="text-muted-foreground">目标 PeerLink 在线节点</label>
                  <Select
                    value={rtNodeId}
                    onChange={(e) => {
                      const nextId = e.target.value;
                      setRtNodeId(nextId);
                      setScannedPorts([]);
                      setScanPortsError('');
                      const target = peerNodes.find((n) => n.nodeId === nextId);
                      if (nextId && target?.online) {
                        void handleScanPorts('peerlink', nextId);
                      }
                    }}
                    className="h-9 w-full px-2.5 text-xs"
                  >
                    <option value="">-- 请选择已注册节点 --</option>
                    {peerNodes.map((n) => (
                      <option key={n.nodeId} value={n.nodeId}>
                        {n.name}
                        {n.vip ? ` · ${n.vip}` : ''} ({n.online ? '在线' : '离线'})
                      </option>
                    ))}
                  </Select>
                </div>
              )}

              {rtUpstreamKind !== 'self_console' && rtUpstreamKind !== 'static' && (
                <>
                  <div className="grid grid-cols-12 gap-2">
                    <Select
                      value={rtScheme}
                      onChange={(e) => setRtScheme(e.target.value as 'http' | 'https')}
                      className="col-span-3 h-9 px-2 text-xs"
                    >
                      <option value="http">http://</option>
                      <option value="https">https://</option>
                    </Select>
                    <Input
                      value={rtHost}
                      onChange={(e) => setRtHost(e.target.value)}
                      placeholder="127.0.0.1"
                      className="col-span-6 h-9 font-mono text-xs"
                    />
                    <Input
                      value={rtPort}
                      onChange={(e) => setRtPort(e.target.value)}
                      placeholder="8080"
                      className="col-span-3 h-9 font-mono text-xs"
                    />
                  </div>

                  {/* Discovered listening services quick picker */}
                  {(scannedPorts.length > 0 || scanPortsError) && (
                    <div className="space-y-1.5 rounded-md border border-border/60 bg-background/70 p-2">
                      <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                        <span>
                          {scannedPorts.length > 0
                            ? `已扫描到 ${scannedPorts.length} 个监听端口（点击自动填入）`
                            : '扫描结果'}
                        </span>
                        {scanPortsError && (
                          <span className="text-destructive">{scanPortsError}</span>
                        )}
                      </div>
                      {scannedPorts.length > 0 && (
                        <div className="flex max-h-32 flex-wrap gap-1.5 overflow-y-auto">
                          {scannedPorts.map((item) => {
                            const selected =
                              rtHost.trim() === item.connectHost &&
                              Number(rtPort) === item.port;
                            return (
                              <button
                                key={`${item.connectHost}:${item.port}`}
                                type="button"
                                onClick={() => {
                                  setRtScheme(
                                    item.suggestedScheme === 'https' ? 'https' : 'http',
                                  );
                                  setRtHost(item.connectHost);
                                  setRtPort(String(item.port));
                                  if (!rtName.trim() && item.process) {
                                    setRtName(item.process);
                                  }
                                }}
                                title={`监听 ${item.bindAddr}:${item.port} -> 连接 ${item.suggestedScheme}://${item.connectHost}:${item.port}`}
                                className={cn(
                                  'inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] transition-colors',
                                  selected
                                    ? 'border-primary bg-primary/15 text-primary font-medium'
                                    : 'border-border/70 bg-card/80 text-foreground/90 hover:border-primary/40 hover:bg-accent/60',
                                )}
                              >
                                <span className="font-mono font-semibold">:{item.port}</span>
                                {item.process && (
                                  <span className="max-w-[110px] truncate text-muted-foreground">
                                    {item.process}
                                  </span>
                                )}
                                {item.connectHost !== '127.0.0.1' && (
                                  <span className="font-mono text-[10px] text-muted-foreground">
                                    {item.connectHost}
                                  </span>
                                )}
                              </button>
                            );
                          })}
                        </div>
                      )}
                    </div>
                  )}
                </>
              )}
            </div>

            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1">
                <label className="text-muted-foreground">SSL 证书绑定</label>
                <Select
                  value={rtCertId}
                  onChange={(e) => setRtCertId(e.target.value)}
                  className="h-9 w-full px-2 text-xs"
                >
                  <option value="">自动按域名 / 泛域名 SNI 匹配</option>
                  {certs.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name} ({c.domains.join(', ')})
                    </option>
                  ))}
                </Select>
              </div>
              <div className="space-y-1">
                <label className="text-muted-foreground">访问鉴权门禁</label>
                <Select
                  value={rtAuthMode}
                  onChange={(e) => setRtAuthMode(e.target.value as GatewayAuthMode)}
                  className="h-9 w-full px-2 text-xs"
                >
                  <option value="none">公开访问（无鉴权）</option>
                  <option value="moralink">MoraLink 零信任登录门禁</option>
                  <option value="basic">HTTP Basic Auth</option>
                </Select>
              </div>
            </div>

            {rtAuthMode === 'basic' && (
              <div className="grid gap-2 sm:grid-cols-2">
                <Input
                  value={rtBasicUser}
                  onChange={(e) => setRtBasicUser(e.target.value)}
                  placeholder="Basic 用户名"
                />
                <Input
                  type="password"
                  value={rtBasicPass}
                  onChange={(e) => setRtBasicPass(e.target.value)}
                  placeholder={editingRouteId ? '留空保持原密码' : 'Basic 密码'}
                />
              </div>
            )}

            <div className="flex flex-wrap gap-x-5 gap-y-2 pt-1">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={rtForceHttps}
                  onChange={(e) => setRtForceHttps(e.target.checked)}
                />
                强制 HTTPS 跳转
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={rtWebsocket}
                  onChange={(e) => setRtWebsocket(e.target.checked)}
                />
                WebSocket 透传
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={rtPreserveHost}
                  onChange={(e) => setRtPreserveHost(e.target.checked)}
                />
                透传原始 Host
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={rtStripPrefix}
                  onChange={(e) => setRtStripPrefix(e.target.checked)}
                />
                剥离路径前缀
              </label>
              {rtScheme === 'https' && (
                <label className="flex items-center gap-1.5">
                  <input
                    type="checkbox"
                    checked={rtTlsInsecure}
                    onChange={(e) => setRtTlsInsecure(e.target.checked)}
                  />
                  跳过上游 TLS 校验
                </label>
              )}
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={rtEnabled}
                  onChange={(e) => setRtEnabled(e.target.checked)}
                />
                启用路由
              </label>
            </div>

            <div className="space-y-1">
              <label className="text-muted-foreground">自定义上游请求头（每行 `Key: Value`，可选）</label>
              <textarea
                value={rtCustomHeaders}
                onChange={(e) => setRtCustomHeaders(e.target.value)}
                rows={2}
                placeholder="X-Env: prod"
                className="w-full rounded-md border border-input bg-background px-2.5 py-1.5 font-mono text-xs"
              />
            </div>

            <div className="flex justify-end gap-2 pt-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => setRouteModalOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" disabled={savingRoute}>
                保存路由
              </Button>
            </div>
          </form>
      </Dialog>

      {/* ── DIALOG: MANUAL PEM CERT ──────────────────────────────────── */}
      <Dialog open={manualCertOpen} onOpenChange={setManualCertOpen} title="手动导入 SSL 证书（PEM）" className="max-w-lg">
        <form onSubmit={handleSaveManualCert} className="space-y-3 text-xs">
            <div className="grid gap-2 sm:grid-cols-2">
              <Input
                value={mcName}
                onChange={(e) => setMcName(e.target.value)}
                placeholder="证书名称（如 *.example.com）"
                required
              />
              <Input
                value={mcDomains}
                onChange={(e) => setMcDomains(e.target.value)}
                placeholder="域名覆盖（留空自动解析 SAN）"
                className="font-mono"
              />
            </div>
            <div className="space-y-1">
              <label className="text-muted-foreground">证书链 Fullchain PEM</label>
              <textarea
                value={mcCertPem}
                onChange={(e) => setMcCertPem(e.target.value)}
                rows={5}
                required
                placeholder="-----BEGIN CERTIFICATE-----&#10;...&#10;-----END CERTIFICATE-----"
                className="w-full rounded-md border border-input bg-background p-2 font-mono text-[11px]"
              />
            </div>
            <div className="space-y-1">
              <label className="text-muted-foreground">私钥 Private Key PEM（AES-256-GCM 加密存库）</label>
              <textarea
                value={mcKeyPem}
                onChange={(e) => setMcKeyPem(e.target.value)}
                rows={4}
                required
                placeholder="-----BEGIN PRIVATE KEY-----&#10;...&#10;-----END PRIVATE KEY-----"
                className="w-full rounded-md border border-input bg-background p-2 font-mono text-[11px]"
              />
            </div>
            <div className="flex justify-end gap-2 pt-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => setManualCertOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" disabled={savingCert}>
                导入并热加载
              </Button>
            </div>
          </form>
      </Dialog>

      {/* ── DIALOG: ACME AUTO ISSUE ──────────────────────────────────── */}
      <Dialog
        open={acmeOpen}
        onOpenChange={setAcmeOpen}
        title="ACME 自动签发 SSL 证书（Let's Encrypt）"
        className="max-w-lg"
      >
        <form onSubmit={handleIssueAcme} className="space-y-3 text-xs">
            <div className="grid grid-cols-2 gap-2">
              <button
                type="button"
                onClick={() => setAcmeChallenge('dns01')}
                className={cn(
                  'rounded-lg border p-2.5 text-left transition-colors',
                  acmeChallenge === 'dns01'
                    ? 'border-primary bg-primary/10'
                    : 'border-border/70 hover:bg-accent/50',
                )}
              >
                <div className="font-semibold">DNS-01（推荐 · 支持泛域名）</div>
                <div className="mt-0.5 text-[11px] text-muted-foreground">
                  通过 Spaceship API 自动写 TXT，支持 *.example.com
                </div>
              </button>
              <button
                type="button"
                onClick={() => setAcmeChallenge('http01')}
                className={cn(
                  'rounded-lg border p-2.5 text-left transition-colors',
                  acmeChallenge === 'http01'
                    ? 'border-primary bg-primary/10'
                    : 'border-border/70 hover:bg-accent/50',
                )}
              >
                <div className="font-semibold">HTTP-01（单域名）</div>
                <div className="mt-0.5 text-[11px] text-muted-foreground">
                  需轻网关 80 端口公网可达，不支持泛域名
                </div>
              </button>
            </div>

            <div className="space-y-1">
              <label className="text-muted-foreground">申请域名（逗号分隔，可含根域名与泛域名）</label>
              <Input
                value={acmeDomains}
                onChange={(e) => setAcmeDomains(e.target.value)}
                placeholder="*.example.com, example.com"
                className="font-mono"
                required
              />
            </div>

            <div className="grid gap-2 sm:grid-cols-2">
              <div className="space-y-1">
                <label className="text-muted-foreground">ACME 通知邮箱</label>
                <Input
                  type="email"
                  value={acmeEmail}
                  onChange={(e) => setAcmeEmail(e.target.value)}
                  placeholder="admin@example.com"
                  required
                />
              </div>
              <div className="space-y-1">
                <label className="text-muted-foreground">证书显示名称（可选）</label>
                <Input
                  value={acmeName}
                  onChange={(e) => setAcmeName(e.target.value)}
                  placeholder="默认取第一个域名"
                />
              </div>
            </div>

            {acmeChallenge === 'dns01' && (
              <div className="space-y-1">
                <label className="text-muted-foreground">Spaceship DNS 服务商</label>
                <Select
                  value={acmeProviderId}
                  onChange={(e) => setAcmeProviderId(e.target.value)}
                  required
                  className="h-9 w-full px-2 text-xs"
                >
                  <option value="">-- 请选择 DNS 服务商 --</option>
                  {providers.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.name} ({p.provider})
                    </option>
                  ))}
                </Select>
              </div>
            )}

            <div className="flex items-center gap-5 pt-1">
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={acmeAutoRenew}
                  onChange={(e) => setAcmeAutoRenew(e.target.checked)}
                />
                到期前 30 天自动续期
              </label>
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={acmeStaging}
                  onChange={(e) => setAcmeStaging(e.target.checked)}
                />
                Let&apos;s Encrypt Staging（测试用）
              </label>
            </div>

            <div className="flex justify-end gap-2 pt-2">
              <Button type="button" variant="outline" size="sm" onClick={() => setAcmeOpen(false)}>
                取消
              </Button>
              <Button type="submit" size="sm" disabled={issuingAcme}>
                {issuingAcme ? '正在签发（请稍候）...' : '开始自动签发'}
              </Button>
            </div>
          </form>
      </Dialog>

      {/* ── DIALOG: DNS PROVIDER ─────────────────────────────────────── */}
      <Dialog
        open={dnsModalOpen}
        onOpenChange={setDnsModalOpen}
        title={editingDnsId ? '编辑 Spaceship 凭据' : '添加 Spaceship DNS 服务商'}
        className="max-w-md"
      >
        <form onSubmit={handleSaveDnsProvider} className="space-y-3 text-xs">
            <div className="space-y-1">
              <label className="text-muted-foreground">名称</label>
              <Input
                value={dnsName}
                onChange={(e) => setDnsName(e.target.value)}
                required
              />
            </div>
            <div className="space-y-1">
              <label className="text-muted-foreground">Spaceship API Key</label>
              <Input
                value={dnsApiKey}
                onChange={(e) => setDnsApiKey(e.target.value)}
                placeholder={editingDnsId ? '留空保持不变' : '在 Spaceship API Manager 创建'}
                className="font-mono"
                required={!editingDnsId}
              />
            </div>
            <div className="space-y-1">
              <label className="text-muted-foreground">Spaceship API Secret</label>
              <Input
                type="password"
                value={dnsApiSecret}
                onChange={(e) => setDnsApiSecret(e.target.value)}
                placeholder={editingDnsId ? '留空保持不变' : 'API Secret（加密存储）'}
                className="font-mono"
                required={!editingDnsId}
              />
            </div>
            <div className="space-y-1">
              <label className="text-muted-foreground">API Base URL</label>
              <Input
                value={dnsApiBase}
                onChange={(e) => setDnsApiBase(e.target.value)}
                className="font-mono"
              />
            </div>
            <p className="text-[11px] text-muted-foreground">
              请确保 Spaceship API Key 勾选了 <code className="font-mono">domains:read</code> 与{' '}
              <code className="font-mono">dnsrecords:read/write</code> 权限。
            </p>
            <div className="flex justify-end gap-2 pt-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => setDnsModalOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" disabled={savingDns}>
                加密保存
              </Button>
            </div>
          </form>
      </Dialog>
    </div>
  );
}
