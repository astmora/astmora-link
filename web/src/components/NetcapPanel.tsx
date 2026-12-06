import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  Check,
  Copy,
  Download,
  FileJson,
  Filter,
  Globe,
  Laptop,
  Link2,
  Pause,
  Play,
  Radar,
  RefreshCw,
  RotateCcw,
  Send,
  Shield,
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  Terminal,
  Trash2,
  Wifi,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from './ui/card';
import { Dialog } from './ui/dialog';
import { Input, Select } from './ui/input';
import type { AndroidHostStatus, AssetSummary } from './app/types';
import {
  buildCurlCommand,
  buildNetcapDownloadUrl,
  clearNetcapEntries,
  fetchNetcapCaPem,
  getNetcapEntryDetail,
  getNetcapFlows,
  getNetcapStatus,
  listNetcapEntries,
  openNetcapWebSocket,
  regenerateNetcapCa,
  replayNetcapEntry,
  updateNetcapConfig,
  type CaptureKind,
  type CapturedEntryDetail,
  type CapturedEntrySummary,
  type DnsRecordSummary,
  type L3FlowSummary,
  type NetcapStatusSnapshot,
  type NetcapTargetOpts,
} from '../lib/netcapApi';
import { cn } from '../lib/utils';

interface NetcapPanelProps {
  clientIsLocal: boolean;
  isLanRemoteMode?: boolean;
  localToken: string;
  active?: boolean;
  accessKey?: string;
  assets?: AssetSummary[];
  selfNodeId?: string;
  androidHostStatus?: AndroidHostStatus | null;
  onRefreshHostStatus?: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

interface AndroidCertStatus {
  ok: boolean;
  sdk?: number;
  hash?: string;
  android_filename?: string;
  user_installed?: boolean;
  system_installed?: boolean;
  apex_conscrypt_present?: boolean;
  root_detected?: boolean;
  shizuku_available?: boolean;
  error?: string;
}

type NetcapTab = 'l7' | 'l3';
type StatusQuickFilter = 'all' | '2xx' | '3xx' | '4xx' | '5xx' | 'ws' | 'tls' | 'err';
type DetailTab = 'overview' | 'request' | 'response' | 'ws';

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatTime(ms: number): string {
  if (!ms) return '--:--:--';
  const d = new Date(ms);
  return d.toTimeString().slice(0, 8);
}

function tryPrettyJson(text: string | null, contentType: string | null): string | null {
  if (!text) return null;
  const trimmed = text.trim();
  const looksJson =
    Boolean(contentType && contentType.toLowerCase().includes('json')) ||
    trimmed.startsWith('{') ||
    trimmed.startsWith('[');
  if (!looksJson) return text;
  try {
    return JSON.stringify(JSON.parse(trimmed), null, 2);
  } catch {
    return text;
  }
}

function kindBadgeLabel(kind: CaptureKind): string {
  switch (kind) {
    case 'https':
      return 'HTTPS';
    case 'http':
      return 'HTTP';
    case 'web_socket':
      return 'WS';
    case 'tls_tunnel':
      return 'TLS';
    case 'tcp_tunnel':
      return 'TCP';
  }
}

function statusToneClass(status: number | null, error: string | null): string {
  if (error) return 'bg-rose-500/15 text-rose-500 border-rose-500/30';
  if (status == null) return 'bg-muted text-muted-foreground border-border/60';
  if (status >= 200 && status < 300) return 'bg-emerald-500/15 text-emerald-500 border-emerald-500/30';
  if (status >= 300 && status < 400) return 'bg-sky-500/15 text-sky-500 border-sky-500/30';
  if (status >= 400 && status < 500) return 'bg-amber-500/15 text-amber-500 border-amber-500/30';
  return 'bg-rose-500/15 text-rose-500 border-rose-500/30';
}

export function NetcapPanel({
  clientIsLocal,
  isLanRemoteMode = false,
  localToken,
  active = true,
  accessKey = '',
  assets = [],
  selfNodeId = '',
  androidHostStatus = null,
  onRefreshHostStatus,
  onNotify,
}: NetcapPanelProps) {
  const available = clientIsLocal || isLanRemoteMode;
  const [selectedTargetId, setSelectedTargetId] = useState<string>('');
  const [remoteError, setRemoteError] = useState<string | null>(null);
  const [status, setStatus] = useState<NetcapStatusSnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState(false);
  const [wsLive, setWsLive] = useState(false);
  const [activeSubView, setActiveSubView] = useState<NetcapTab>('l7');

  const [entries, setEntries] = useState<CapturedEntrySummary[]>([]);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [detail, setDetail] = useState<CapturedEntryDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailTab, setDetailTab] = useState<DetailTab>('overview');
  const [prettyBody, setPrettyBody] = useState(true);

  const [searchQuery, setSearchQuery] = useState('');
  const [quickFilter, setQuickFilter] = useState<StatusQuickFilter>('all');
  const [redactView, setRedactView] = useState(false);

  const [flows, setFlows] = useState<L3FlowSummary[]>([]);
  const [dnsRecords, setDnsRecords] = useState<DnsRecordSummary[]>([]);
  const [pcapBytes, setPcapBytes] = useState(0);

  const [caModalOpen, setCaModalOpen] = useState(false);
  const [androidCertStatus, setAndroidCertStatus] = useState<AndroidCertStatus | null>(null);
  const [androidBusy, setAndroidBusy] = useState(false);
  const [copiedTag, setCopiedTag] = useState<string | null>(null);
  const [hostRulesInput, setHostRulesInput] = useState('');
  const [excludeHostsInput, setExcludeHostsInput] = useState('');
  const [replayDialogOpen, setReplayDialogOpen] = useState(false);
  const [replayMethod, setReplayMethod] = useState('GET');
  const [replayUrl, setReplayUrl] = useState('');
  const [replayBody, setReplayBody] = useState('');

  const selectedIdRef = useRef<number | null>(null);
  selectedIdRef.current = selectedId;

  const remoteTargets = useMemo(() => {
    return assets
      .filter(
        (a) =>
          a.is_primary_node &&
          Boolean(a.host_node_id) &&
          (!selfNodeId || (a.host_node_id !== selfNodeId && a.id !== selfNodeId)),
      )
      .slice()
      .sort((a, b) => {
        if (a.online !== b.online) return a.online ? -1 : 1;
        return (a.alias || a.name).localeCompare(b.alias || b.name);
      });
  }, [assets, selfNodeId]);

  const selectedAsset = useMemo(
    () => remoteTargets.find((a) => a.id === selectedTargetId) ?? null,
    [remoteTargets, selectedTargetId],
  );

  const targetOpts = useMemo<NetcapTargetOpts | undefined>(
    () => (selectedTargetId ? { assetId: selectedTargetId, accessKey } : undefined),
    [selectedTargetId, accessKey],
  );

  const isRemoteTarget = Boolean(selectedTargetId);
  const hasAndroidCertBridge =
    !isRemoteTarget &&
    typeof window !== 'undefined' &&
    Boolean(window.MoraLinkAndroid?.getNetcapCertStatusJson);
  const hasAndroidVpnProxy =
    !isRemoteTarget &&
    typeof window !== 'undefined' &&
    Boolean(window.MoraLinkAndroid?.setVpnHttpProxyPort);
  const androidVpnProxyPort = androidHostStatus?.tun_http_proxy_port ?? 0;
  const androidVpnProxyActive = androidVpnProxyPort > 0;

  const handleSelectTarget = (nextId: string) => {
    if (nextId === selectedTargetId) return;
    setSelectedTargetId(nextId);
    setRemoteError(null);
    setStatus(null);
    setEntries([]);
    setSelectedId(null);
    setDetail(null);
    setFlows([]);
    setDnsRecords([]);
    setPcapBytes(0);
    setWsLive(false);
  };

  const copyText = (tag: string, value: string) => {
    if (!value) return;
    navigator.clipboard?.writeText(value).then(() => {
      setCopiedTag(tag);
      window.setTimeout(() => setCopiedTag((c) => (c === tag ? null : c)), 1500);
      onNotify('已复制到剪贴板');
    });
  };

  const refreshAll = useCallback(async () => {
    if (!available) return;
    setLoading(true);
    try {
      const [st, listRes] = await Promise.all([
        getNetcapStatus(localToken, targetOpts),
        listNetcapEntries(localToken, { limit: 500 }, targetOpts),
      ]);
      setRemoteError(null);
      setStatus(st);
      setEntries(listRes.entries);
      setRedactView(st.config.redact_secrets);
      setHostRulesInput(st.config.include_hosts.join(', '));
      setExcludeHostsInput(st.config.exclude_hosts.join(', '));
    } catch (err) {
      const msg = err instanceof Error ? err.message : '加载抓包状态失败';
      if (targetOpts?.assetId) {
        setRemoteError(msg);
      }
      onNotify(msg, 'error');
    } finally {
      setLoading(false);
    }
  }, [available, localToken, targetOpts, onNotify]);

  const refreshFlows = useCallback(async () => {
    if (!available) return;
    try {
      const res = await getNetcapFlows(localToken, 300, targetOpts);
      setFlows(res.flows);
      setDnsRecords(res.dns);
      setPcapBytes(res.pcap_bytes);
    } catch {
      /* ignore flow poll errors */
    }
  }, [available, localToken, targetOpts]);

  const loadEntryDetail = useCallback(
    async (id: number, redactFlag: boolean) => {
      setDetailLoading(true);
      try {
        const res = await getNetcapEntryDetail(localToken, id, redactFlag, targetOpts);
        setDetail(res.entry);
      } catch (err) {
        onNotify(err instanceof Error ? err.message : '读取请求详情失败', 'error');
      } finally {
        setDetailLoading(false);
      }
    },
    [localToken, targetOpts, onNotify],
  );

  useEffect(() => {
    void refreshAll();
  }, [refreshAll]);

  useEffect(() => {
    if (!available) return;
    return openNetcapWebSocket(
      localToken,
      (ev) => {
        if (ev.type === 'remote_error') {
          setRemoteError(ev.error);
          setWsLive(false);
        } else if (ev.type === 'init') {
          setRemoteError(null);
          setStatus(ev.status);
        } else if (ev.type === 'entry_added') {
          setEntries((prev) => {
            if (prev.some((x) => x.id === ev.entry.id)) return prev;
            const next = [...prev, ev.entry];
            return next.length > 1500 ? next.slice(next.length - 1500) : next;
          });
        } else if (ev.type === 'entry_updated') {
          setEntries((prev) => prev.map((x) => (x.id === ev.entry.id ? ev.entry : x)));
          if (selectedIdRef.current === ev.entry.id) {
            void loadEntryDetail(ev.entry.id, redactView);
          }
        } else if (ev.type === 'ws_frame') {
          if (selectedIdRef.current === ev.entry_id) {
            setDetail((prev) =>
              prev && prev.id === ev.entry_id
                ? { ...prev, ws_frames: [...prev.ws_frames, ev.frame].slice(-500) }
                : prev,
            );
          }
        } else if (ev.type === 'cleared') {
          if (ev.scope === 'http' || ev.scope === 'all') {
            setEntries([]);
            setSelectedId(null);
            setDetail(null);
          }
          if (ev.scope === 'tun' || ev.scope === 'all') {
            setFlows([]);
            setDnsRecords([]);
            setPcapBytes(0);
          }
        } else if (ev.type === 'config_updated') {
          setStatus((prev) =>
            prev
              ? {
                  ...prev,
                  config: ev.config,
                  proxy_bound_addr: ev.proxy_bound_addr,
                  proxy_error: ev.proxy_error,
                }
              : prev,
          );
        }
      },
      setWsLive,
      targetOpts,
    );
  }, [available, localToken, targetOpts, loadEntryDetail, redactView]);

  useEffect(() => {
    if (activeSubView !== 'l3' || !available || !active) return;
    void refreshFlows();
    const timer = window.setInterval(() => {
      void refreshFlows();
    }, 2000);
    return () => window.clearInterval(timer);
  }, [activeSubView, available, active, refreshFlows]);

  useEffect(() => {
    if (selectedId != null) {
      void loadEntryDetail(selectedId, redactView);
    }
  }, [selectedId, redactView, loadEntryDetail]);

  const refreshAndroidCertStatus = useCallback(() => {
    const hash = status?.ca?.subject_hash_old;
    if (isRemoteTarget || !hash || !window.MoraLinkAndroid?.getNetcapCertStatusJson) return;
    try {
      const raw = window.MoraLinkAndroid.getNetcapCertStatusJson(hash);
      setAndroidCertStatus(JSON.parse(raw) as AndroidCertStatus);
    } catch {
      /* ignore */
    }
  }, [isRemoteTarget, status?.ca?.subject_hash_old]);

  useEffect(() => {
    if (caModalOpen) {
      refreshAndroidCertStatus();
    }
  }, [caModalOpen, refreshAndroidCertStatus]);

  const patchConfig = async (patch: Parameters<typeof updateNetcapConfig>[1]) => {
    setBusyAction(true);
    try {
      if (!isRemoteTarget && patch.enabled === false && androidVpnProxyActive) {
        window.MoraLinkAndroid?.setVpnHttpProxyPort?.(0);
        onRefreshHostStatus?.();
        window.setTimeout(() => onRefreshHostStatus?.(), 500);
      }
      const next = await updateNetcapConfig(localToken, patch, targetOpts);
      setRemoteError(null);
      setStatus(next);
      if (next.proxy_error) {
        onNotify(next.proxy_error, 'error');
      } else if (!isRemoteTarget && patch.enabled === false && androidVpnProxyActive) {
        onNotify('已停止抓包并同步关闭 VPN 透明代理，避免 App 断网');
      }
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '更新抓包配置失败', 'error');
    } finally {
      setBusyAction(false);
    }
  };

  const toggleAndroidVpnProxy = async (enable: boolean) => {
    const bridge = window.MoraLinkAndroid;
    if (!bridge?.setVpnHttpProxyPort || isRemoteTarget) return;
    setAndroidBusy(true);
    try {
      if (enable) {
        let nextStatus = status;
        if (!nextStatus?.config.enabled || !nextStatus?.proxy_bound_addr) {
          nextStatus = await updateNetcapConfig(localToken, {
            enabled: true,
            proxy_listen: nextStatus?.config.proxy_listen || '127.0.0.1:18888',
          });
          setStatus(nextStatus);
        }
        const boundPort =
          Number(nextStatus.proxy_bound_addr?.split(':').pop() || '18888') || 18888;
        const raw = bridge.setVpnHttpProxyPort(boundPort);
        const res = raw
          ? (JSON.parse(raw) as { ok?: boolean; error?: string; needs_permission?: boolean })
          : {};
        if (res.ok === false) {
          onNotify(res.error || '开启 VPN 透明代理失败', 'error');
        } else {
          onNotify(
            res.needs_permission
              ? `请在系统弹窗授予 VPN 权限以启用 127.0.0.1:${boundPort} 透明抓包`
              : `已开启 VPN 透明代理抓包 (127.0.0.1:${boundPort})，免改 Wi-Fi 设置`,
          );
        }
      } else {
        const raw = bridge.setVpnHttpProxyPort(0);
        const res = raw ? (JSON.parse(raw) as { ok?: boolean; error?: string }) : {};
        if (res.ok === false) {
          onNotify(res.error || '关闭 VPN 透明代理失败', 'error');
        } else {
          onNotify('已关闭 VPN 透明代理抓包');
        }
      }
      onRefreshHostStatus?.();
      window.setTimeout(() => onRefreshHostStatus?.(), 700);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : 'VPN 透明代理切换失败', 'error');
    } finally {
      setAndroidBusy(false);
    }
  };

  const handleClear = async (scope: 'all' | 'http' | 'tun') => {
    setBusyAction(true);
    try {
      await clearNetcapEntries(localToken, scope, targetOpts);
      if (scope === 'http' || scope === 'all') {
        setEntries([]);
        setSelectedId(null);
        setDetail(null);
      }
      if (scope === 'tun' || scope === 'all') {
        setFlows([]);
        setDnsRecords([]);
        setPcapBytes(0);
      }
      onNotify('已清空抓包缓冲');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '清空失败', 'error');
    } finally {
      setBusyAction(false);
    }
  };

  const handleReplayDirect = async (target: CapturedEntryDetail, override?: { method?: string; url?: string; body_text?: string }) => {
    setBusyAction(true);
    try {
      const res = await replayNetcapEntry(localToken, target.id, override, targetOpts);
      onNotify(`重放完成：${res.entry.status ?? 'ERR'} ${res.entry.method} ${res.entry.path}`);
      setSelectedId(res.entry.id);
      setDetail(res.entry);
      setReplayDialogOpen(false);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '重放失败', 'error');
    } finally {
      setBusyAction(false);
    }
  };

  const openReplayEditor = (target: CapturedEntryDetail) => {
    setReplayMethod(target.method);
    setReplayUrl(target.url);
    setReplayBody(target.request_body_text ?? '');
    setReplayDialogOpen(true);
  };

  const filteredEntries = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return entries.filter((e) => {
      if (quickFilter === '2xx' && !(e.status != null && e.status >= 200 && e.status < 300)) {
        return false;
      }
      if (quickFilter === '3xx' && !(e.status != null && e.status >= 300 && e.status < 400)) {
        return false;
      }
      if (quickFilter === '4xx' && !(e.status != null && e.status >= 400 && e.status < 500)) {
        return false;
      }
      if (quickFilter === '5xx' && !(e.status != null && e.status >= 500)) {
        return false;
      }
      if (quickFilter === 'ws' && e.kind !== 'web_socket') return false;
      if (quickFilter === 'tls' && e.kind !== 'tls_tunnel' && e.kind !== 'tcp_tunnel') return false;
      if (quickFilter === 'err' && !e.error && !(e.status != null && e.status >= 400)) return false;

      if (!q) return true;
      return (
        e.url.toLowerCase().includes(q) ||
        e.host.toLowerCase().includes(q) ||
        e.path.toLowerCase().includes(q) ||
        e.method.toLowerCase().includes(q) ||
        (e.sni?.toLowerCase().includes(q) ?? false) ||
        (e.status != null && String(e.status).includes(q))
      );
    });
  }, [entries, quickFilter, searchQuery]);

  if (!available) {
    return (
      <div className="mx-auto max-w-3xl p-6">
        <Card className="border-border/70">
          <CardHeader>
            <CardTitle className="flex items-center gap-2 text-base">
              <Radar className="h-4 w-4 text-primary" />
              网络抓包（仅本地/局域网节点可用）
            </CardTitle>
            <CardDescription>
              当前通过云端纯控制台访问，未挂载本机节点运行时。请在桌面端、手机端 App 或局域网控制台中使用实时抓包功能。
            </CardDescription>
          </CardHeader>
        </Card>
      </div>
    );
  }

  const enabled = Boolean(status?.config.enabled);
  const mitmEnabled = status?.config.mitm_enabled ?? true;
  const tunEnabled = status?.config.capture_tun ?? true;
  const proxyListen = status?.config.proxy_listen ?? '127.0.0.1:18888';
  const isLanListen = proxyListen.startsWith('0.0.0.0:');
  const listenPort = proxyListen.split(':')[1] || '18888';
  const lanIp = status?.lan_ips?.[0] || '';
  const lanProxyDisplay = lanIp ? `${lanIp}:${listenPort}` : `0.0.0.0:${listenPort}`;

  const reqBodyRendered = prettyBody
    ? tryPrettyJson(detail?.request_body_text ?? null, detail?.request_content_type ?? null)
    : detail?.request_body_text ?? null;
  const respBodyRendered = prettyBody
    ? tryPrettyJson(detail?.response_body_text ?? null, detail?.response_content_type ?? null)
    : detail?.response_body_text ?? null;

  return (
    <div className="flex h-full min-h-0 flex-col gap-3 p-3 sm:p-4">
      {/* ── Control Toolbar ──────────────────────────────────────────────── */}
      <Card className="shrink-0 border-border/70 bg-card/80">
        <CardContent className="flex flex-col gap-2.5 p-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <div className="flex items-center gap-1.5 rounded-md border border-border/70 bg-background/80 px-2 py-0.5">
                {isRemoteTarget ? (
                  <Smartphone className="h-3.5 w-3.5 text-primary" />
                ) : (
                  <Laptop className="h-3.5 w-3.5 text-primary" />
                )}
                <span className="text-[11px] text-muted-foreground">抓包目标:</span>
                <select
                  aria-label="抓包目标设备"
                  value={selectedTargetId}
                  onChange={(e) => handleSelectTarget(e.target.value)}
                  className="h-7 max-w-[220px] bg-transparent pr-1 text-xs font-medium text-foreground focus:outline-none"
                >
                  <option value="">本机 (当前设备)</option>
                  {remoteTargets.map((a) => {
                    const label = a.alias || a.name;
                    const plat = a.host_platform || a.kind;
                    const vip = a.virtual_ip ? ` · ${a.virtual_ip}` : '';
                    return (
                      <option key={a.id} value={a.id}>
                        {a.online ? '● ' : '○ '}
                        {label} ({plat}
                        {vip})
                      </option>
                    );
                  })}
                </select>
              </div>

              <Button
                size="sm"
                variant={enabled ? 'destructive' : 'default'}
                disabled={busyAction}
                onClick={() => void patchConfig({ enabled: !enabled })}
                className="h-8 gap-1.5 text-xs"
              >
                {enabled ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
                <span>{enabled ? '停止抓包' : '开启抓包'}</span>
              </Button>

              {hasAndroidVpnProxy && (
                <button
                  type="button"
                  disabled={androidBusy || busyAction}
                  onClick={() => void toggleAndroidVpnProxy(!androidVpnProxyActive)}
                  className={cn(
                    'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-xs transition-colors',
                    androidVpnProxyActive
                      ? 'border-emerald-500/50 bg-emerald-500/15 text-emerald-500'
                      : 'border-border/70 bg-background text-muted-foreground hover:text-foreground',
                  )}
                  title="通过 Android VpnService.setHttpProxy 一键接管本机 App HTTP(S) 流量，免改 Wi-Fi 代理"
                >
                  <Smartphone className="h-3.5 w-3.5" />
                  <span>
                    {androidVpnProxyActive
                      ? `VPN 透明代理 :${androidVpnProxyPort}`
                      : 'VPN 透明代理: 关'}
                  </span>
                </button>
              )}

              <button
                type="button"
                disabled={busyAction}
                onClick={() => void patchConfig({ mitm_enabled: !mitmEnabled })}
                className={cn(
                  'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-xs transition-colors',
                  mitmEnabled
                    ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-500'
                    : 'border-border/70 bg-background text-muted-foreground hover:text-foreground',
                )}
                title="开启后将使用 MoraLink CA 动态签发证书解密 HTTPS/WSS 明文"
              >
                <ShieldCheck className="h-3.5 w-3.5" />
                <span>HTTPS 解密 (MITM): {mitmEnabled ? '开' : '关'}</span>
              </button>

              <button
                type="button"
                disabled={busyAction}
                onClick={() => void patchConfig({ capture_tun: !tunEnabled })}
                className={cn(
                  'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-xs transition-colors',
                  tunEnabled
                    ? 'border-sky-500/40 bg-sky-500/10 text-sky-500'
                    : 'border-border/70 bg-background text-muted-foreground hover:text-foreground',
                )}
                title="旁路录制经由 TUN 虚拟网卡的所有 L3 IP 包，支持导出 Wireshark .pcap"
              >
                <Activity className="h-3.5 w-3.5" />
                <span>TUN L3 录包: {tunEnabled ? '开' : '关'}</span>
              </button>

              <button
                type="button"
                disabled={busyAction}
                onClick={() =>
                  void patchConfig({
                    proxy_listen: isLanListen ? `127.0.0.1:${listenPort}` : `0.0.0.0:${listenPort}`,
                  })
                }
                className={cn(
                  'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-xs transition-colors',
                  isLanListen
                    ? 'border-amber-500/40 bg-amber-500/10 text-amber-500'
                    : 'border-border/70 bg-background text-muted-foreground hover:text-foreground',
                )}
                title="切换允许局域网手机连入该设备抓包代理端口"
              >
                <Wifi className="h-3.5 w-3.5" />
                <span>{isLanListen ? '局域网代理 (0.0.0.0)' : '仅本机代理 (127.0.0.1)'}</span>
              </button>
            </div>

            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                variant="outline"
                className="h-8 gap-1 text-xs"
                onClick={() => setCaModalOpen(true)}
              >
                <Shield className="h-3.5 w-3.5 text-primary" />
                <span>{isRemoteTarget ? '远端 CA & 安装指引' : 'CA 证书 & 安卓配置'}</span>
              </Button>
              <Button
                size="sm"
                variant="outline"
                className="h-8 gap-1 text-xs"
                onClick={() =>
                  window.open(
                    buildNetcapDownloadUrl('har', localToken, redactView, targetOpts),
                    '_blank',
                  )
                }
              >
                <FileJson className="h-3.5 w-3.5" />
                <span>导出 HAR</span>
              </Button>
              <Button
                size="sm"
                variant="outline"
                className="h-8 gap-1 text-xs"
                onClick={() =>
                  window.open(
                    buildNetcapDownloadUrl('pcap', localToken, undefined, targetOpts),
                    '_blank',
                  )
                }
              >
                <Download className="h-3.5 w-3.5" />
                <span>导出 PCAP</span>
              </Button>
              <Button
                size="sm"
                variant="outline"
                className="h-8 gap-1 text-xs"
                disabled={busyAction}
                onClick={() => void handleClear('all')}
              >
                <Trash2 className="h-3.5 w-3.5" />
                <span>清空</span>
              </Button>
              <Button
                size="sm"
                variant="ghost"
                className="h-8 w-8 p-0"
                onClick={() => void refreshAll()}
                disabled={loading}
                title="刷新"
              >
                <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
              </Button>
            </div>
          </div>

          {isRemoteTarget && (
            <div
              className={cn(
                'flex flex-wrap items-center justify-between gap-2 rounded-lg border px-2.5 py-2 text-xs',
                remoteError
                  ? 'border-rose-500/40 bg-rose-500/10 text-rose-500'
                  : 'border-primary/35 bg-primary/[0.06] text-foreground',
              )}
            >
              <div className="flex flex-wrap items-center gap-2">
                <Link2 className="h-3.5 w-3.5 shrink-0 text-primary" />
                <span className="font-medium">
                  协同抓包中 · {selectedAsset?.alias || selectedAsset?.name || selectedTargetId}
                  {selectedAsset?.host_platform ? ` (${selectedAsset.host_platform})` : ''}
                </span>
                <Badge variant="outline" className="text-[10px]">
                  PeerLink 端到端加密同步
                </Badge>
                {remoteError ? (
                  <span className="text-rose-500">· 连接异常: {remoteError}</span>
                ) : (selectedAsset?.kind === 'phone' ||
                    selectedAsset?.host_platform?.toLowerCase() === 'android') ? (
                  <span className="text-[11px] text-muted-foreground">
                    请在手机端 MoraLink「抓包」页开启「VPN 透明代理」，App 流量即会实时同步到当前电脑
                  </span>
                ) : (
                  <span className="text-[11px] text-muted-foreground">
                    跨 4G/5G/NAT 实时回传远端流量与 L3 流表
                  </span>
                )}
              </div>
              <div className="flex items-center gap-1.5">
                {remoteError && (
                  <Button
                    size="sm"
                    variant="outline"
                    className="h-7 text-[11px]"
                    onClick={() => void refreshAll()}
                  >
                    重试连接
                  </Button>
                )}
                <Button
                  size="sm"
                  variant="ghost"
                  className="h-7 text-[11px]"
                  onClick={() => handleSelectTarget('')}
                >
                  切回本机
                </Button>
              </div>
            </div>
          )}

          {/* Live endpoints & status bar */}
          <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
            <span className="inline-flex items-center gap-1.5">
              <span
                className={cn(
                  'h-2 w-2 rounded-full',
                  enabled ? 'animate-pulse bg-emerald-500' : 'bg-muted-foreground/40',
                )}
              />
              <span>{enabled ? '抓包运行中' : '抓包已暂停'}</span>
            </span>
            <span>·</span>
            <span className="inline-flex items-center gap-1">
              <span>WS 通道:</span>
              <span className={wsLive ? 'text-emerald-500' : 'text-amber-500'}>
                {wsLive ? '实时' : '重连中'}
              </span>
            </span>
            {status?.proxy_bound_addr && (
              <>
                <span>·</span>
                <button
                  type="button"
                  onClick={() => copyText('proxy', isLanListen ? lanProxyDisplay : status.proxy_bound_addr!)}
                  className="inline-flex items-center gap-1 rounded bg-muted/70 px-1.5 py-0.5 font-mono text-foreground hover:bg-muted"
                >
                  <span>抓包代理: {isLanListen ? lanProxyDisplay : status.proxy_bound_addr}</span>
                  {copiedTag === 'proxy' ? (
                    <Check className="h-3 w-3 text-emerald-500" />
                  ) : (
                    <Copy className="h-3 w-3 opacity-70" />
                  )}
                </button>
              </>
            )}
            {status?.userspace_proxy_addr && (
              <>
                <span>·</span>
                <span className="font-mono">
                  出口/组网代理: {status.userspace_proxy_addr}
                  {status.config.capture_userspace_proxy ? ' (已纳入抓包)' : ''}
                </span>
              </>
            )}
            {enabled && (
              <>
                <span>·</span>
                <button
                  type="button"
                  onClick={() => copyText('ca-url', 'http://moralink.ca')}
                  className="inline-flex items-center gap-1 rounded bg-muted/70 px-1.5 py-0.5 font-mono text-foreground hover:bg-muted"
                >
                  <span>手机浏览器装证: http://moralink.ca</span>
                  {copiedTag === 'ca-url' ? (
                    <Check className="h-3 w-3 text-emerald-500" />
                  ) : (
                    <Copy className="h-3 w-3 opacity-70" />
                  )}
                </button>
              </>
            )}
            {status?.proxy_error && (
              <span className="inline-flex items-center gap-1 text-rose-500">
                <AlertTriangle className="h-3.5 w-3.5" />
                {status.proxy_error}
              </span>
            )}
          </div>
        </CardContent>
      </Card>

      {/* ── Sub-view Tabs & Filter Bar ───────────────────────────────────── */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1 rounded-lg border border-border/70 bg-muted/40 p-0.5">
          <button
            type="button"
            onClick={() => setActiveSubView('l7')}
            className={cn(
              'rounded-md px-3 py-1 text-xs font-medium transition-colors',
              activeSubView === 'l7'
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            HTTP / HTTPS / WS ({entries.length})
          </button>
          <button
            type="button"
            onClick={() => setActiveSubView('l3')}
            className={cn(
              'rounded-md px-3 py-1 text-xs font-medium transition-colors',
              activeSubView === 'l3'
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            TUN L3 流量与 DNS ({status?.pcap.flow_count ?? flows.length} 流 /{' '}
            {status?.pcap.packet_count ?? 0} 包)
          </button>
        </div>

        {activeSubView === 'l7' && (
          <div className="flex flex-wrap items-center gap-1.5">
            <div className="relative w-52 sm:w-64">
              <Filter className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-muted-foreground" />
              <Input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="过滤 URL / Host / SNI / 方法..."
                className="h-8 pl-8 text-xs"
              />
            </div>
            {(['all', '2xx', '3xx', '4xx', '5xx', 'ws', 'tls', 'err'] as StatusQuickFilter[]).map(
              (f) => (
                <button
                  key={f}
                  type="button"
                  onClick={() => setQuickFilter(f)}
                  className={cn(
                    'h-7 rounded border px-2 text-[11px] font-medium uppercase transition-colors',
                    quickFilter === f
                      ? 'border-primary/50 bg-primary/15 text-primary'
                      : 'border-border/60 bg-background text-muted-foreground hover:text-foreground',
                  )}
                >
                  {f === 'all' ? '全部' : f}
                </button>
              ),
            )}
            <button
              type="button"
              onClick={() => setRedactView((v) => !v)}
              className={cn(
                'h-7 rounded border px-2 text-[11px] transition-colors',
                redactView
                  ? 'border-amber-500/40 bg-amber-500/10 text-amber-500'
                  : 'border-border/60 bg-background text-muted-foreground hover:text-foreground',
              )}
              title="预览或导出时脱敏 Authorization / Cookie 等请求头"
            >
              {redactView ? '脱敏: 开' : '脱敏: 关'}
            </button>
          </div>
        )}
      </div>

      {/* ── L7 Master/Detail View ────────────────────────────────────────── */}
      {activeSubView === 'l7' ? (
        <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-12">
          {/* Request Table */}
          <Card className="flex min-h-[260px] flex-col overflow-hidden border-border/70 lg:col-span-6">
            <div className="min-h-0 flex-1 overflow-auto">
              <table className="w-full border-collapse text-left text-xs">
                <thead className="sticky top-0 z-10 border-b border-border/70 bg-muted/80 text-[11px] text-muted-foreground backdrop-blur">
                  <tr>
                    <th className="px-2.5 py-2 font-medium">#</th>
                    <th className="px-2 py-2 font-medium">方法</th>
                    <th className="px-2 py-2 font-medium">状态</th>
                    <th className="px-2 py-2 font-medium">域名 / 目标</th>
                    <th className="px-2 py-2 font-medium">路径</th>
                    <th className="px-2 py-2 font-medium text-right">耗时</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border/50">
                  {filteredEntries.length === 0 ? (
                    <tr>
                      <td colSpan={6} className="py-12 text-center text-xs text-muted-foreground">
                        {enabled
                          ? '正在监听流量… 请通过抓包代理（或已启用捕获的出口代理）发起请求'
                          : '点击上方「开启抓包」开始捕获 HTTP / HTTPS / WebSocket 流量'}
                      </td>
                    </tr>
                  ) : (
                    filteredEntries.map((item) => {
                      const active = item.id === selectedId;
                      return (
                        <tr
                          key={item.id}
                          onClick={() => setSelectedId(item.id)}
                          className={cn(
                            'cursor-pointer transition-colors hover:bg-accent/50',
                            active && 'bg-primary/10',
                          )}
                        >
                          <td className="whitespace-nowrap px-2.5 py-1.5 font-mono text-[11px] text-muted-foreground">
                            {item.id}
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5">
                            <span className="font-mono text-[11px] font-semibold text-foreground">
                              {item.method}
                            </span>
                            <span className="ml-1 rounded bg-muted px-1 py-0.5 text-[10px] text-muted-foreground">
                              {kindBadgeLabel(item.kind)}
                            </span>
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5">
                            <span
                              className={cn(
                                'inline-block rounded border px-1.5 py-0.5 font-mono text-[10.5px]',
                                statusToneClass(item.status, item.error),
                              )}
                            >
                              {item.error ? 'ERR' : item.status ?? '...'}
                            </span>
                          </td>
                          <td className="max-w-[160px] truncate px-2 py-1.5 font-mono text-[11px] text-foreground">
                            {item.host}
                          </td>
                          <td className="max-w-[200px] truncate px-2 py-1.5 font-mono text-[11px] text-muted-foreground">
                            {item.path || (item.sni ? `SNI: ${item.sni}` : '-')}
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right font-mono text-[11px] text-muted-foreground">
                            {item.duration_ms}ms
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </Card>

          {/* Inspector Detail Pane */}
          <Card className="flex min-h-[280px] flex-col overflow-hidden border-border/70 lg:col-span-6">
            {!detail ? (
              <div className="flex flex-1 items-center justify-center p-6 text-xs text-muted-foreground">
                {detailLoading ? '正在加载详情…' : '选择左侧任意一条请求以查看请求头、响应体、WebSocket 帧或重放'}
              </div>
            ) : (
              <>
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/70 bg-muted/30 px-3 py-2">
                  <div className="flex min-w-0 items-center gap-2">
                    <Badge variant="outline" className="font-mono text-[11px]">
                      {detail.method}
                    </Badge>
                    <span className="truncate font-mono text-xs text-foreground" title={detail.url}>
                      {detail.url}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    {(detail.kind === 'http' || detail.kind === 'https') && (
                      <>
                        <Button
                          size="sm"
                          variant="outline"
                          className="h-7 gap-1 px-2 text-[11px]"
                          disabled={busyAction}
                          onClick={() => void handleReplayDirect(detail)}
                        >
                          <RotateCcw className="h-3 w-3" />
                          <span>重放</span>
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          className="h-7 gap-1 px-2 text-[11px]"
                          onClick={() => openReplayEditor(detail)}
                        >
                          <Send className="h-3 w-3" />
                          <span>编辑重放</span>
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          className="h-7 gap-1 px-2 text-[11px]"
                          onClick={() => copyText('curl', buildCurlCommand(detail))}
                        >
                          <Terminal className="h-3 w-3" />
                          <span>cURL</span>
                        </Button>
                      </>
                    )}
                  </div>
                </div>

                {/* Detail subtabs */}
                <div className="flex items-center justify-between border-b border-border/70 px-3 py-1.5">
                  <div className="flex items-center gap-1">
                    {(
                      [
                        { id: 'overview', label: '概览' },
                        { id: 'request', label: `请求 (${formatBytes(detail.request_body_size)})` },
                        { id: 'response', label: `响应 (${formatBytes(detail.response_body_size)})` },
                        ...(detail.ws_frames.length > 0 || detail.kind === 'web_socket'
                          ? [{ id: 'ws', label: `WS 帧 (${detail.ws_frames.length})` }]
                          : []),
                      ] as { id: DetailTab; label: string }[]
                    ).map((tab) => (
                      <button
                        key={tab.id}
                        type="button"
                        onClick={() => setDetailTab(tab.id)}
                        className={cn(
                          'rounded px-2.5 py-1 text-xs font-medium transition-colors',
                          detailTab === tab.id
                            ? 'bg-primary/15 text-primary'
                            : 'text-muted-foreground hover:text-foreground',
                        )}
                      >
                        {tab.label}
                      </button>
                    ))}
                  </div>
                  {(detailTab === 'request' || detailTab === 'response') && (
                    <button
                      type="button"
                      onClick={() => setPrettyBody((v) => !v)}
                      className="rounded border border-border/60 px-2 py-0.5 text-[11px] text-muted-foreground hover:text-foreground"
                    >
                      {prettyBody ? 'JSON 美化: 开' : '原始文本'}
                    </button>
                  )}
                </div>

                <div className="min-h-0 flex-1 overflow-auto p-3 text-xs">
                  {detailTab === 'overview' && (
                    <div className="space-y-3">
                      <div className="grid grid-cols-2 gap-2 rounded-lg border border-border/60 bg-muted/20 p-2.5 font-mono text-[11px]">
                        <div>时间: {formatTime(detail.started_at_ms)}</div>
                        <div>耗时: {detail.duration_ms} ms</div>
                        <div>协议: {kindBadgeLabel(detail.kind)} ({detail.http_version})</div>
                        <div>路由: {detail.route_via}</div>
                        <div>来源: {detail.source}</div>
                        <div>客户端: {detail.client_addr}</div>
                        <div>TX: {formatBytes(detail.tx_bytes)}</div>
                        <div>RX: {formatBytes(detail.rx_bytes)}</div>
                        {detail.sni && <div className="col-span-2">TLS SNI: {detail.sni}</div>}
                      </div>
                      {detail.error && (
                        <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 p-2.5 text-rose-500">
                          {detail.error}
                        </div>
                      )}
                    </div>
                  )}

                  {detailTab === 'request' && (
                    <div className="space-y-3">
                      <div>
                        <div className="mb-1 text-[11px] font-semibold text-muted-foreground">
                          请求头 ({detail.request_headers.length})
                        </div>
                        <div className="rounded-lg border border-border/60 bg-muted/20 p-2 font-mono text-[11px]">
                          {detail.request_headers.length === 0 ? (
                            <span className="text-muted-foreground">无请求头</span>
                          ) : (
                            detail.request_headers.map((h, i) => (
                              <div key={i} className="break-all py-0.5">
                                <span className="text-primary">{h.name}:</span> {h.value}
                              </div>
                            ))
                          )}
                        </div>
                      </div>
                      <div>
                        <div className="mb-1 text-[11px] font-semibold text-muted-foreground">
                          请求体 {detail.request_body_truncated ? '(已截断)' : ''}
                        </div>
                        <pre className="max-h-[340px] overflow-auto whitespace-pre-wrap break-all rounded-lg border border-border/60 bg-muted/20 p-2.5 font-mono text-[11px]">
                          {reqBodyRendered ??
                            (detail.request_body_b64
                              ? `[Base64 ${detail.request_body_size} bytes]\n${detail.request_body_b64}`
                              : '(空)')}
                        </pre>
                      </div>
                    </div>
                  )}

                  {detailTab === 'response' && (
                    <div className="space-y-3">
                      <div>
                        <div className="mb-1 text-[11px] font-semibold text-muted-foreground">
                          响应头 ({detail.response_headers.length})
                        </div>
                        <div className="rounded-lg border border-border/60 bg-muted/20 p-2 font-mono text-[11px]">
                          {detail.response_headers.length === 0 ? (
                            <span className="text-muted-foreground">无响应头</span>
                          ) : (
                            detail.response_headers.map((h, i) => (
                              <div key={i} className="break-all py-0.5">
                                <span className="text-emerald-500">{h.name}:</span> {h.value}
                              </div>
                            ))
                          )}
                        </div>
                      </div>
                      <div>
                        <div className="mb-1 text-[11px] font-semibold text-muted-foreground">
                          响应体 {detail.response_body_truncated ? '(已截断)' : ''}
                        </div>
                        <pre className="max-h-[340px] overflow-auto whitespace-pre-wrap break-all rounded-lg border border-border/60 bg-muted/20 p-2.5 font-mono text-[11px]">
                          {respBodyRendered ??
                            (detail.response_body_b64
                              ? `[Base64 ${detail.response_body_size} bytes]\n${detail.response_body_b64}`
                              : '(空)')}
                        </pre>
                      </div>
                    </div>
                  )}

                  {detailTab === 'ws' && (
                    <div className="space-y-1.5">
                      {detail.ws_frames.length === 0 ? (
                        <div className="py-6 text-center text-muted-foreground">
                          暂无 WebSocket 消息帧
                        </div>
                      ) : (
                        detail.ws_frames.map((f) => (
                          <div
                            key={f.seq}
                            className="rounded-md border border-border/60 bg-muted/20 p-2 font-mono text-[11px]"
                          >
                            <div className="mb-1 flex items-center justify-between text-[10px] text-muted-foreground">
                              <span
                                className={
                                  f.direction === 'client' ? 'text-sky-500' : 'text-emerald-500'
                                }
                              >
                                {f.direction === 'client' ? '↑ Client → Server' : '↓ Server → Client'} ·{' '}
                                {f.opcode}
                              </span>
                              <span>
                                {formatTime(f.timestamp_ms)} · {f.payload_len} B
                              </span>
                            </div>
                            <div className="whitespace-pre-wrap break-all text-foreground">
                              {f.text_preview ?? f.payload_b64 ?? ''}
                            </div>
                          </div>
                        ))
                      )}
                    </div>
                  )}
                </div>
              </>
            )}
          </Card>
        </div>
      ) : (
        /* ── L3 TUN Flows & DNS View ────────────────────────────────────── */
        <div className="grid min-h-0 flex-1 grid-cols-1 gap-3 lg:grid-cols-12">
          <Card className="flex min-h-[260px] flex-col overflow-hidden border-border/70 lg:col-span-8">
            <CardHeader className="flex flex-row items-center justify-between border-b border-border/60 px-3 py-2">
              <div>
                <CardTitle className="text-xs font-semibold">TUN L3/L4 实时五元组流表</CardTitle>
                <CardDescription className="text-[11px]">
                  当前缓存 {status?.pcap.packet_count ?? 0} 包（{formatBytes(pcapBytes)}），支持直接导出为 Wireshark .pcap
                </CardDescription>
              </div>
              <Button
                size="sm"
                variant="outline"
                className="h-7 gap-1 text-[11px]"
                onClick={() =>
                  window.open(
                    buildNetcapDownloadUrl('pcap', localToken, undefined, targetOpts),
                    '_blank',
                  )
                }
              >
                <Download className="h-3 w-3" />
                <span>下载 .pcap</span>
              </Button>
            </CardHeader>
            <div className="min-h-0 flex-1 overflow-auto">
              <table className="w-full border-collapse text-left text-xs">
                <thead className="sticky top-0 border-b border-border/70 bg-muted/80 text-[11px] text-muted-foreground">
                  <tr>
                    <th className="px-2.5 py-2">协议</th>
                    <th className="px-2 py-2">源 → 目的</th>
                    <th className="px-2 py-2">关联域名 / TLS SNI</th>
                    <th className="px-2 py-2 text-right">TX</th>
                    <th className="px-2 py-2 text-right">RX</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border/50 font-mono text-[11px]">
                  {flows.length === 0 ? (
                    <tr>
                      <td colSpan={5} className="py-10 text-center font-sans text-muted-foreground">
                        暂无 TUN 数据包（需开启抓包 + 开启本机 TUN / 出口网络）
                      </td>
                    </tr>
                  ) : (
                    flows.map((f) => (
                      <tr key={f.key} className="hover:bg-accent/40">
                        <td className="px-2.5 py-1.5 font-semibold">{f.proto}</td>
                        <td className="px-2 py-1.5">
                          {f.src_ip}:{f.src_port} → {f.dst_ip}:{f.dst_port}
                        </td>
                        <td className="px-2 py-1.5 text-primary">
                          {f.sni || f.domain || '-'}
                        </td>
                        <td className="px-2 py-1.5 text-right text-muted-foreground">
                          {f.tx_packets}p / {formatBytes(f.tx_bytes)}
                        </td>
                        <td className="px-2 py-1.5 text-right text-muted-foreground">
                          {f.rx_packets}p / {formatBytes(f.rx_bytes)}
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </Card>

          <Card className="flex min-h-[220px] flex-col overflow-hidden border-border/70 lg:col-span-4">
            <CardHeader className="border-b border-border/60 px-3 py-2">
              <CardTitle className="text-xs font-semibold">TUN DNS 解析记录</CardTitle>
              <CardDescription className="text-[11px]">
                自动从 UDP/53 流量提取并关联到 TCP/UDP 五元组
              </CardDescription>
            </CardHeader>
            <div className="min-h-0 flex-1 divide-y divide-border/50 overflow-auto p-2 text-xs">
              {dnsRecords.length === 0 ? (
                <div className="py-10 text-center text-muted-foreground">暂无 DNS 应答记录</div>
              ) : (
                dnsRecords.map((d, idx) => (
                  <div key={`${d.domain}-${idx}`} className="py-2 font-mono text-[11px]">
                    <div className="flex items-center justify-between">
                      <span className="font-semibold text-foreground">{d.domain}</span>
                      <span className="text-[10px] text-muted-foreground">
                        {formatTime(d.timestamp_ms)}
                      </span>
                    </div>
                    <div className="mt-0.5 text-emerald-500">
                      {d.answers.length > 0 ? d.answers.join(', ') : `rcode=${d.rcode}`}
                    </div>
                  </div>
                ))
              )}
            </div>
          </Card>
        </div>
      )}

      {/* ── CA Certificate & Android Setup Modal ─────────────────────────── */}
      <Dialog
        open={caModalOpen}
        onOpenChange={setCaModalOpen}
        title={
          isRemoteTarget
            ? `远端节点 (${selectedAsset?.alias || selectedAsset?.name || selectedTargetId}) 抓包 CA 证书`
            : 'HTTPS 抓包根证书与 Android 证书方案'
        }
        description="解密 HTTPS 明文需在客户端信任此根证书；不装证书仍可查看明文 HTTP、DNS、目标 IP 与 TLS SNI 元数据。"
        className="max-w-2xl"
      >
          <div className="space-y-4 text-xs">
            {isRemoteTarget && (
              <div className="rounded-xl border border-primary/35 bg-primary/[0.06] p-2.5 text-[11px] text-foreground">
                当前查看及下载的是远端设备「
                <strong>{selectedAsset?.alias || selectedAsset?.name || selectedTargetId}</strong>
                」生成的 Root CA；若要在手机上解密该设备的 HTTPS 流量，请在手机端「抓包 → CA 证书 & 安卓配置」完成安装或注入。
              </div>
            )}
            {/* CA Info & Downloads */}
            <div className="rounded-xl border border-border/70 bg-muted/25 p-3">
              <div className="grid grid-cols-1 gap-1.5 font-mono text-[11px]">
                <div>Subject: {status?.ca.subject ?? '-'}</div>
                <div>
                  Android Hash 文件名: <span className="text-primary">{status?.ca.android_filename ?? '-'}</span>
                </div>
                <div className="break-all">SHA-256: {status?.ca.sha256_fingerprint ?? '-'}</div>
              </div>
              <div className="mt-3 flex flex-wrap gap-2">
                <Button
                  size="sm"
                  variant="outline"
                  className="h-7 gap-1 text-xs"
                  onClick={() =>
                    window.open(
                      buildNetcapDownloadUrl('ca-pem', localToken, undefined, targetOpts),
                      '_blank',
                    )
                  }
                >
                  <Download className="h-3.5 w-3.5" />
                  下载 PEM (.crt)
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  className="h-7 gap-1 text-xs"
                  onClick={() =>
                    window.open(
                      buildNetcapDownloadUrl('ca-der', localToken, undefined, targetOpts),
                      '_blank',
                    )
                  }
                >
                  <Download className="h-3.5 w-3.5" />
                  下载 DER (.der)
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  className="h-7 gap-1 text-xs"
                  onClick={() =>
                    window.open(
                      buildNetcapDownloadUrl('ca-android', localToken, undefined, targetOpts),
                      '_blank',
                    )
                  }
                >
                  <Download className="h-3.5 w-3.5" />
                  下载系统格式 ({status?.ca.android_filename ?? 'hash.0'})
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  className="h-7 gap-1 text-xs text-amber-500 hover:text-amber-500"
                  onClick={async () => {
                    try {
                      await regenerateNetcapCa(localToken, targetOpts);
                      await refreshAll();
                      refreshAndroidCertStatus();
                      onNotify('已轮换并生成新的抓包 Root CA');
                    } catch (err) {
                      onNotify(err instanceof Error ? err.message : '轮换 CA 失败', 'error');
                    }
                  }}
                >
                  <RotateCcw className="h-3.5 w-3.5" />
                  轮换根证书
                </Button>
              </div>
            </div>

            {/* Android Native Interactive Controls (inside Android WebView) */}
            {hasAndroidCertBridge && (
              <div className="rounded-xl border border-primary/35 bg-primary/[0.05] p-3">
                <div className="mb-2 flex items-center justify-between">
                  <div className="flex items-center gap-1.5 font-semibold text-foreground">
                    <Smartphone className="h-4 w-4 text-primary" />
                    <span>当前 Android 设备一键证书管理</span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Badge variant="outline" className="text-[10px]">
                      SDK {androidCertStatus?.sdk ?? '-'}
                    </Badge>
                    <Badge
                      variant="outline"
                      className={cn(
                        'text-[10px]',
                        androidCertStatus?.user_installed ? 'text-emerald-500' : 'text-muted-foreground',
                      )}
                    >
                      用户证书: {androidCertStatus?.user_installed ? '已安装' : '未安装'}
                    </Badge>
                    <Badge
                      variant="outline"
                      className={cn(
                        'text-[10px]',
                        androidCertStatus?.system_installed ? 'text-emerald-500' : 'text-muted-foreground',
                      )}
                    >
                      系统证书: {androidCertStatus?.system_installed ? '已注入' : '未注入'}
                    </Badge>
                  </div>
                </div>

                <div className="flex flex-wrap gap-2">
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={androidBusy}
                    className="h-8 gap-1.5 text-xs"
                      onClick={async () => {
                      setAndroidBusy(true);
                      try {
                        const pem = await fetchNetcapCaPem(localToken, targetOpts);
                        const raw = window.MoraLinkAndroid?.installNetcapUserCert?.(pem);
                        const res = raw ? (JSON.parse(raw) as { ok?: boolean; message?: string; error?: string }) : {};
                        onNotify(res.ok ? res.message || '已拉起安装界面' : res.error || '安装失败', res.ok ? 'default' : 'error');
                      } catch (err) {
                        onNotify(err instanceof Error ? err.message : '操作失败', 'error');
                      } finally {
                        setAndroidBusy(false);
                        window.setTimeout(refreshAndroidCertStatus, 1000);
                      }
                    }}
                  >
                    <Shield className="h-3.5 w-3.5" />
                    安装用户证书（免 Root）
                  </Button>

                  <Button
                    size="sm"
                    disabled={androidBusy || !androidCertStatus?.root_detected}
                    className="h-8 gap-1.5 text-xs"
                      onClick={async () => {
                      setAndroidBusy(true);
                      try {
                        const hash = status?.ca.subject_hash_old || '';
                        const pem = await fetchNetcapCaPem(localToken, targetOpts);
                        const raw = window.MoraLinkAndroid?.injectNetcapSystemCertRoot?.(pem, hash);
                        const res = raw ? (JSON.parse(raw) as { ok?: boolean; message?: string; error?: string }) : {};
                        onNotify(res.ok ? res.message || '注入成功' : res.error || '注入失败', res.ok ? 'default' : 'error');
                        refreshAndroidCertStatus();
                      } catch (err) {
                        onNotify(err instanceof Error ? err.message : 'Root 注入失败', 'error');
                      } finally {
                        setAndroidBusy(false);
                      }
                    }}
                  >
                    <ShieldCheck className="h-3.5 w-3.5" />
                    Root 无模块注入系统证书 (tmpfs + APEX)
                  </Button>

                  {androidCertStatus?.system_installed && (
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={androidBusy}
                      className="h-8 gap-1.5 text-xs text-rose-500"
                      onClick={() => {
                        setAndroidBusy(true);
                        try {
                          const hash = status?.ca.subject_hash_old || '';
                          const raw = window.MoraLinkAndroid?.removeNetcapSystemCertRoot?.(hash);
                          const res = raw ? (JSON.parse(raw) as { ok?: boolean; message?: string; error?: string }) : {};
                          onNotify(res.ok ? res.message || '已卸载还原' : res.error || '卸载失败', res.ok ? 'default' : 'error');
                          refreshAndroidCertStatus();
                        } finally {
                          setAndroidBusy(false);
                        }
                      }}
                    >
                      <ShieldAlert className="h-3.5 w-3.5" />
                      卸载临时注入并还原
                    </Button>
                  )}
                </div>
                <p className="mt-2 text-[11px] text-muted-foreground">
                  提示：Root 无模块方案基于 <code className="rounded bg-muted px-1">tmpfs + mount --bind</code>，Android 14+ 自动通过 <code className="rounded bg-muted px-1">nsenter</code> 同步注入 <code className="rounded bg-muted px-1">/apex/com.android.conscrypt/cacerts</code> 到 zygote/system_server 命名空间，不改动 /system 分区，重启即还原。
                </p>
              </div>
            )}

            {/* Android & Domain Filtering Options */}
            <div className="space-y-2 rounded-xl border border-border/70 p-3">
              <div className="font-semibold text-foreground">HTTPS 解密域名过滤（可选）</div>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <div>
                  <div className="mb-1 text-[11px] text-muted-foreground">
                    仅解密指定域名（逗号分隔，空=全部）
                  </div>
                  <Input
                    value={hostRulesInput}
                    onChange={(e) => setHostRulesInput(e.target.value)}
                    placeholder="如 *.example.com, api.foo.cn"
                    className="h-8 text-xs"
                  />
                </div>
                <div>
                  <div className="mb-1 text-[11px] text-muted-foreground">
                    排除域名（直接透传不做 MITM）
                  </div>
                  <Input
                    value={excludeHostsInput}
                    onChange={(e) => setExcludeHostsInput(e.target.value)}
                    placeholder="如 *.apple.com, banking.example"
                    className="h-8 text-xs"
                  />
                </div>
              </div>
              <div className="flex justify-end">
                <Button
                  size="sm"
                  variant="outline"
                  className="h-7 text-xs"
                  onClick={() =>
                    void patchConfig({
                      include_hosts: hostRulesInput
                        .split(',')
                        .map((s) => s.trim())
                        .filter(Boolean),
                      exclude_hosts: excludeHostsInput
                        .split(',')
                        .map((s) => s.trim())
                        .filter(Boolean),
                    })
                  }
                >
                  保存域名过滤规则
                </Button>
              </div>
            </div>

            {/* Android Cert Guide */}
            <div className="space-y-1.5 rounded-xl border border-border/70 bg-muted/20 p-3 text-[11px] text-muted-foreground">
              <div className="flex items-center gap-1.5 font-semibold text-foreground">
                <Globe className="h-3.5 w-3.5 text-primary" />
                <span>Android 除了 Magisk 模块外的证书方案速查</span>
              </div>
              <div>
                1. <strong>已 Root 无模块</strong>：直接使用上方「Root 无模块注入系统证书 (tmpfs + APEX)」，不改分区、不装模块，重开目标 App 即信任。
              </div>
              <div>
                2. <strong>免 Root 调试自家 App</strong>：在 Manifest 配置 <code className="rounded bg-muted px-1">network_security_config.xml</code> 信任 <code className="rounded bg-muted px-1">user</code> 证书 + 安装用户证书。
              </div>
              <div>
                3. <strong>免 Root 抓第三方 App</strong>：用 <code className="rounded bg-muted px-1">LSPatch</code>（加载 TrustMeAlready/JustTrustMe）或 <code className="rounded bg-muted px-1">apk-mitm</code> 重打包注入用户 CA 信任；若启用手机系统代理，可访问 <code className="rounded bg-muted px-1">http://moralink.ca</code> 直接安装证书。
              </div>
            </div>
          </div>
      </Dialog>

      {/* ── Edit & Replay Modal ──────────────────────────────────────────── */}
      <Dialog
        open={replayDialogOpen}
        onOpenChange={setReplayDialogOpen}
        title="编辑并重放 HTTP 请求"
        description="修改方法、URL 或请求体后重新发送，结果将记录到抓包列表中。"
        className="max-w-xl"
      >
          <div className="space-y-3 text-xs">
            <div className="flex gap-2">
              <Select
                value={replayMethod}
                onChange={(e) => setReplayMethod(e.target.value)}
                className="h-8 w-28 font-mono text-xs"
              >
                {['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'].map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </Select>
              <Input
                value={replayUrl}
                onChange={(e) => setReplayUrl(e.target.value)}
                className="h-8 flex-1 font-mono text-xs"
              />
            </div>
            <div>
              <div className="mb-1 text-[11px] text-muted-foreground">请求体文本</div>
              <textarea
                value={replayBody}
                onChange={(e) => setReplayBody(e.target.value)}
                rows={7}
                className="w-full rounded-md border border-border bg-background p-2 font-mono text-xs focus:outline-none focus:ring-1 focus:ring-primary"
              />
            </div>
            <div className="flex justify-end gap-2">
              <Button variant="outline" size="sm" onClick={() => setReplayDialogOpen(false)}>
                取消
              </Button>
              <Button
                size="sm"
                disabled={busyAction || !detail}
                onClick={() =>
                  detail &&
                  void handleReplayDirect(detail, {
                    method: replayMethod,
                    url: replayUrl,
                    body_text: replayBody,
                  })
                }
              >
                发送重放
              </Button>
            </div>
          </div>
      </Dialog>
    </div>
  );
}
