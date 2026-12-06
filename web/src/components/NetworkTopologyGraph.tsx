import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeftRight,
  Expand,
  Maximize2,
  Minimize2,
  Network,
  Radio,
  RefreshCw,
  RotateCcw,
  Shield,
  Wifi,
  Zap,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { AssetPlatformIcon, PlatformBadge, getPlatformMeta } from './PlatformIcons';
import { cn } from '../lib/utils';

export interface TopologyAssetFallback {
  id: string;
  kind: string;
  name: string;
  alias?: string;
  host_node_id?: string;
  host_node_code?: string;
  host_platform?: string;
  is_primary_node: boolean;
  online: boolean;
  virtual_ip?: string;
  advertise_exit?: boolean;
  target_host?: string;
  target_port?: number;
  groups?: string[];
}

export interface TopologyEndpoint {
  addr: string;
  kind: string;
}

export interface TopologyNode {
  asset_id: string;
  node_id: string;
  node_code?: string | null;
  name: string;
  alias?: string;
  kind: string;
  platform?: string | null;
  virtual_ip?: string | null;
  online: boolean;
  advertise_exit: boolean;
  last_seen_at?: number;
  endpoints?: TopologyEndpoint[];
  lan_ips?: string[];
  public_ips?: string[];
  lan_subnet?: string | null;
  groups: string[];
}

export interface TopologyService {
  asset_id: string;
  name: string;
  alias?: string;
  kind: string;
  host_node_id?: string | null;
  target_host?: string | null;
  target_port?: number | null;
  online: boolean;
  groups: string[];
}

export interface TopologyGroup {
  id: string;
  name: string;
  topology: 'mesh' | 'isolated' | string;
  asset_ids: string[];
}

export interface TopologyRule {
  id: string;
  priority: number;
  src: { type?: 'node' | 'group' | string; id?: string; Node?: string; Group?: string } | Record<string, string>;
  dst: { type?: 'node' | 'asset' | 'group' | string; id?: string; Node?: string; Asset?: string; Group?: string } | Record<string, string>;
  direction: string;
  effect: 'allow' | 'deny' | string;
}

export interface ServerTopologyResponse {
  ok: boolean;
  hub?: {
    domain_id: string;
    relay_addrs: string[];
    online_nodes: number;
  };
  control_plane?: {
    domain_id: string;
    relay_addrs: string[];
    online_nodes: number;
  };
  nodes?: TopologyNode[];
  services?: TopologyService[];
  groups?: TopologyGroup[];
  rules?: TopologyRule[];
}

export interface LocalActiveLink {
  peer_node_id: string;
  peer_vip?: string | null;
  path_kind: 'direct' | 'relay' | string;
  rtt_ms: number;
  active_addr: string;
  source?: string;
}

export interface LocalForwardSummary {
  id: string;
  name: string;
  dst_node_id: string;
  listen_addr: string;
  remote_host: string;
  remote_port: number;
  protocol: string;
  active?: boolean;
  enabled?: boolean;
}

export interface LocalTopologyResponse {
  ok: boolean;
  self_node_id?: string;
  self_node_name?: string;
  self_virtual_ip?: string | null;
  tun_enabled?: boolean;
  proxy_addr?: string | null;
  exit_mode?: string;
  advertise_exit?: boolean;
  effective_exit_node_id?: string | null;
  effective_exit_node_name?: string | null;
  effective_exit_virtual_ip?: string | null;
  tun_exit_active?: boolean;
  active_links?: LocalActiveLink[];
  forwards?: LocalForwardSummary[];
  server_topology?: ServerTopologyResponse;
  // Canonical merged payload returned by local_console / desktop_console / mobile_bridge
  control_plane?: ServerTopologyResponse['control_plane'];
  nodes?: TopologyNode[];
  services?: TopologyService[];
  groups?: TopologyGroup[];
  rules?: TopologyRule[];
  local?: {
    self_node_id?: string;
    self_node_name?: string;
    self_virtual_ip?: string | null;
    proxy_addr?: string | null;
    tun_active?: boolean;
    exit?: {
      effective_exit_node_id?: string | null;
      effective_exit_node_name?: string | null;
      effective_exit_virtual_ip?: string | null;
      tun_exit_active?: boolean;
      config?: { mode?: string; advertise_exit?: boolean };
    } | null;
    active_peers?: Array<{
      node_id: string;
      path_kind: string;
      rtt_ms?: number;
      active_addr?: string;
      source?: string;
    }>;
    forwards?: LocalForwardSummary[];
  };
}

export interface NetworkTopologyGraphProps {
  accessKey?: string;
  localToken?: string;
  isLocalMobileMode?: boolean;
  clientIsLocal?: boolean;
  selfNodeId?: string;
  domainId?: string;
  relayAddrs?: string[];
  assets: TopologyAssetFallback[];
  compact?: boolean;
  onOpenFullTopology?: () => void;
  onOpenAssetById?: (assetId: string) => void;
  onGroupsLoaded?: (groups: TopologyGroup[]) => void;
}

type NodePos = { x: number; y: number };

type SelectedItem =
  | { kind: 'hub' }
  | { kind: 'node'; node: TopologyNode };

function nodeCategory(n: { kind: string; platform?: string | null }): 'phone' | 'pc' | 'server' {
  const plat = (n.platform || '').toLowerCase();
  const k = (n.kind || '').toLowerCase();
  if (plat === 'android' || plat === 'harmonyos' || k === 'phone' || k === 'tablet') {
    return 'phone';
  }
  if (k === 'desktop' || plat === 'windows' || plat === 'macos' || plat === 'darwin') {
    return 'pc';
  }
  return 'server';
}

function platformShort(p?: string | null): string {
  const s = (p || '').toLowerCase();
  if (s === 'windows') return 'Win';
  if (s === 'linux') return 'Linux';
  if (s === 'macos' || s === 'darwin') return 'macOS';
  if (s === 'android') return 'Android';
  if (s === 'harmonyos') return 'Harmony';
  return s ? s.toUpperCase() : 'Node';
}

function formatEndpointKind(kind: string): string {
  const k = kind.toLowerCase();
  if (k === 'lan') return '局域网';
  if (k === 'reflexive' || k === 'stun') return 'NAT 公网';
  if (k === 'public') return '公网直连';
  return kind;
}

function curvePath(a: NodePos, b: NodePos, bend = 0): string {
  if (Math.abs(bend) < 0.01) {
    return `M ${a.x.toFixed(1)} ${a.y.toFixed(1)} L ${b.x.toFixed(1)} ${b.y.toFixed(1)}`;
  }
  const mx = (a.x + b.x) / 2;
  const my = (a.y + b.y) / 2;
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const len = Math.hypot(dx, dy) || 1;
  const cx = mx - (dy / len) * bend;
  const cy = my + (dx / len) * bend;
  return `M ${a.x.toFixed(1)} ${a.y.toFixed(1)} Q ${cx.toFixed(1)} ${cy.toFixed(1)} ${b.x.toFixed(1)} ${b.y.toFixed(1)}`;
}

function curveMidpoint(a: NodePos, b: NodePos, bend = 0): NodePos {
  const mx = (a.x + b.x) / 2;
  const my = (a.y + b.y) / 2;
  if (Math.abs(bend) < 0.01) return { x: mx, y: my };
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const len = Math.hypot(dx, dy) || 1;
  return {
    x: mx - (dy / len) * (bend * 0.5),
    y: my + (dx / len) * (bend * 0.5),
  };
}

function DeviceGlyph({
  cat,
  platform,
  nodeKind,
  serviceKind,
  className = 'h-4 w-4',
}: {
  cat?: 'phone' | 'pc' | 'server';
  platform?: string | null;
  nodeKind?: string;
  serviceKind?: string;
  className?: string;
}) {
  if (serviceKind) {
    return (
      <AssetPlatformIcon
        kind={serviceKind}
        isPrimaryNode={false}
        className={className}
        colored={false}
      />
    );
  }
  const fallbackKind = nodeKind || (cat === 'phone' ? 'phone' : cat === 'pc' ? 'desktop' : 'server');
  return (
    <AssetPlatformIcon
      platform={platform}
      kind={fallbackKind}
      isPrimaryNode
      className={className}
      colored={false}
    />
  );
}

export function NetworkTopologyGraph({
  accessKey = '',
  localToken = '',
  isLocalMobileMode = false,
  clientIsLocal = false,
  selfNodeId: propSelfNodeId = '',
  domainId = 'personal.astmora.local',
  relayAddrs = [],
  assets,
  compact = false,
  onOpenFullTopology,
  onOpenAssetById,
  onGroupsLoaded,
}: NetworkTopologyGraphProps) {
  const [serverTopo, setServerTopo] = useState<ServerTopologyResponse | null>(null);
  const [localTopo, setLocalTopo] = useState<LocalTopologyResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [showStarLines, setShowStarLines] = useState(true);
  const [showOffline, setShowOffline] = useState(true);
  const [zoom, setZoom] = useState(1);
  const [customPos, setCustomPos] = useState<Record<string, NodePos>>({});
  const [selected, setSelected] = useState<SelectedItem | null>(null);

  const svgRef = useRef<SVGSVGElement | null>(null);
  const onGroupsLoadedRef = useRef(onGroupsLoaded);
  onGroupsLoadedRef.current = onGroupsLoaded;
  const dragRef = useRef<{ id: string; moved: boolean } | null>(null);
  const suppressNextClickRef = useRef(false);

  const fetchTopology = useCallback(async (silent = false) => {
    if (silent && typeof document !== 'undefined' && document.hidden) return;
    if (!silent) setLoading(true);
    try {
      const trimmedKey = accessKey.trim();
      const hasLocalTopo = (clientIsLocal || isLocalMobileMode) && Boolean(localToken.trim());
      if (hasLocalTopo) {
        const localHeaders: Record<string, string> = {
          Authorization: `Bearer ${localToken.trim()}`,
        };
        if (trimmedKey) {
          localHeaders['X-Control-Key'] = trimmedKey;
        }
        let gotServerFromLocal = false;
        try {
          const r = await fetch('/api/local/topology', { headers: localHeaders });
          if (r.ok) {
            const data = (await r.json()) as LocalTopologyResponse;
            if (data && data.ok) {
              setLocalTopo(data);
              if (data.server_topology && data.server_topology.ok) {
                setServerTopo(data.server_topology);
                onGroupsLoadedRef.current?.(data.server_topology.groups || []);
                gotServerFromLocal = true;
              } else if (Array.isArray(data.nodes)) {
                setServerTopo({
                  ok: true,
                  control_plane: data.control_plane,
                  nodes: data.nodes,
                  services: data.services || [],
                  groups: data.groups || [],
                  rules: data.rules || [],
                });
                onGroupsLoadedRef.current?.(data.groups || []);
                gotServerFromLocal = true;
              }
            }
          }
        } catch {
          /* fallback below */
        }
        if (gotServerFromLocal || isLocalMobileMode || !trimmedKey) {
          return;
        }
      }
      if (!isLocalMobileMode && trimmedKey) {
        try {
          const r = await fetch('/api/v1/topology', {
            headers: { Authorization: `Bearer ${trimmedKey}` },
          });
          if (r.ok) {
            const data = (await r.json()) as ServerTopologyResponse;
            if (data && data.ok) {
              setServerTopo(data);
              onGroupsLoadedRef.current?.(data.groups || []);
            }
          }
        } catch {
          /* ignore */
        }
      }
    } finally {
      if (!silent) setLoading(false);
    }
  }, [accessKey, clientIsLocal, isLocalMobileMode, localToken]);

  useEffect(() => {
    void fetchTopology(false);
    const id = window.setInterval(() => {
      void fetchTopology(true);
    }, 5000);
    return () => window.clearInterval(id);
  }, [fetchTopology]);

  // Build unified nodes & services list (server topology preferred, seamless fallback to `assets`)
  const nodes: TopologyNode[] = useMemo(() => {
    if (serverTopo && Array.isArray(serverTopo.nodes) && serverTopo.nodes.length > 0) {
      return serverTopo.nodes.map((n) => {
        const eps: TopologyEndpoint[] =
          Array.isArray(n.endpoints) && n.endpoints.length > 0
            ? n.endpoints
            : [
                ...(n.lan_ips || []).map((ip) => ({ addr: ip, kind: 'lan' })),
                ...(n.public_ips || []).map((ip) => ({ addr: ip, kind: 'public' })),
              ];
        return { ...n, endpoints: eps, groups: n.groups || [] };
      });
    }
    return assets
      .filter((a) => a.is_primary_node && a.host_node_id)
      .map((a) => ({
        asset_id: a.id,
        node_id: a.host_node_id || a.id,
        node_code: a.host_node_code || null,
        name: a.name,
        alias: a.alias || '',
        kind: a.kind,
        platform: a.host_platform || null,
        virtual_ip: a.virtual_ip || null,
        online: a.online,
        advertise_exit: Boolean(a.advertise_exit),
        endpoints: [],
        groups: a.groups || [],
      }));
  }, [serverTopo, assets]);

  const groups = serverTopo?.groups ?? [];
  const rules = serverTopo?.rules ?? [];
  const hubRaw = serverTopo?.control_plane ?? serverTopo?.hub;
  const hubInfo = {
    domain_id: hubRaw?.domain_id || domainId,
    relay_addrs: hubRaw?.relay_addrs || relayAddrs,
    online_nodes: hubRaw?.online_nodes ?? nodes.filter((n) => n.online).length,
  };

  const localInner = localTopo?.local;
  const selfNodeId = localInner?.self_node_id || localTopo?.self_node_id || propSelfNodeId;
  const localTunEnabled = Boolean(localInner?.tun_active ?? localTopo?.tun_enabled);
  const localSelfVip = localInner?.self_virtual_ip ?? localTopo?.self_virtual_ip ?? null;
  const activeLinks: LocalActiveLink[] = useMemo(() => {
    if (localInner?.active_peers && localInner.active_peers.length > 0) {
      return localInner.active_peers.map((p) => ({
        peer_node_id: p.node_id,
        path_kind: p.path_kind,
        rtt_ms: p.rtt_ms ?? 0,
        active_addr: p.active_addr || '',
        source: p.source,
      }));
    }
    return localTopo?.active_links ?? [];
  }, [localInner, localTopo]);
  const activeForwards = useMemo(
    () =>
      (localInner?.forwards ?? localTopo?.forwards ?? []).filter((f) =>
        Boolean(f.active ?? f.enabled),
      ),
    [localInner, localTopo],
  );
  const effectiveExitNodeId =
    localInner?.exit?.effective_exit_node_id ?? localTopo?.effective_exit_node_id ?? null;

  const visibleNodes = useMemo(
    () => (showOffline ? nodes : nodes.filter((n) => n.online)),
    [nodes, showOffline],
  );

  // Canvas logical coordinates
  const W = compact ? 640 : 880;
  const H = compact ? 370 : 500;
  const cx = W / 2;
  const cy = H / 2;

  // Deterministic radial layout: Control Hub (Server / Relay) at center, PeerLink Mesh Nodes on clean orbital ring.
  const basePositions = useMemo(() => {
    const map: Record<string, NodePos> = {
      hub: { x: cx, y: cy },
    };

    // Order nodes nicely: self node at top (-90°), then online servers/desktops, phones, offline last
    const ordered = [...visibleNodes].sort((a, b) => {
      if (a.node_id === selfNodeId) return -1;
      if (b.node_id === selfNodeId) return 1;
      if (a.online !== b.online) return a.online ? -1 : 1;
      return a.name.localeCompare(b.name);
    });

    const count = ordered.length;
    const rx = compact ? Math.min(220, W * 0.35) : Math.min(295, W * 0.35);
    const ry = compact ? Math.min(128, H * 0.35) : Math.min(178, H * 0.36);

    ordered.forEach((n, idx) => {
      const angle = -Math.PI / 2 + (idx / Math.max(1, count)) * Math.PI * 2;
      map[`node:${n.node_id}`] = {
        x: cx + Math.cos(angle) * rx,
        y: cy + Math.sin(angle) * ry,
      };
    });

    return map;
  }, [visibleNodes, selfNodeId, cx, cy, W, H, compact]);

  const getPos = useCallback(
    (key: string): NodePos => customPos[key] ?? basePositions[key] ?? { x: cx, y: cy },
    [customPos, basePositions, cx, cy],
  );

  // Mesh edges from groups with topology === 'mesh'
  const meshEdges = useMemo(() => {
    const assetToNodeId = new Map<string, string>();
    for (const n of visibleNodes) assetToNodeId.set(n.asset_id, n.node_id);

    const edges: { key: string; a: string; b: string; groupName: string }[] = [];
    const seen = new Set<string>();
    for (const g of groups) {
      if (g.topology !== 'mesh') continue;
      const memberNodeIds = g.asset_ids
        .map((aid) => assetToNodeId.get(aid))
        .filter((nid): nid is string => Boolean(nid));
      for (let i = 0; i < memberNodeIds.length; i++) {
        for (let j = i + 1; j < memberNodeIds.length; j++) {
          const [u, v] = [memberNodeIds[i], memberNodeIds[j]].sort();
          const ek = `${u}::${v}`;
          if (seen.has(ek)) continue;
          seen.add(ek);
          edges.push({ key: ek, a: u, b: v, groupName: g.name });
        }
      }
    }
    return edges;
  }, [groups, visibleNodes]);

  // Explicit node-to-node link rules
  const ruleEdges = useMemo(() => {
    const nodeIds = new Set(visibleNodes.map((n) => n.node_id));
    const assetToNode = new Map(visibleNodes.map((n) => [n.asset_id, n.node_id]));
    const out: { id: string; from: string; to: string; effect: string; bidirectional: boolean }[] =
      [];
    for (const r of rules) {
      const srcObj = r.src as { type?: string; id?: string; Node?: string };
      const dstObj = r.dst as { type?: string; id?: string; Node?: string; Asset?: string };
      const srcNid =
        (srcObj?.type === 'node' ? srcObj.id : undefined) || srcObj?.Node;
      const dstNid =
        (dstObj?.type === 'node' ? dstObj.id : undefined) ||
        (dstObj?.type === 'asset' && dstObj.id ? assetToNode.get(dstObj.id) : undefined) ||
        dstObj?.Node ||
        (dstObj?.Asset ? assetToNode.get(dstObj.Asset) : undefined);
      if (srcNid && dstNid && srcNid !== dstNid && nodeIds.has(srcNid) && nodeIds.has(dstNid)) {
        out.push({
          id: r.id,
          from: srcNid,
          to: dstNid,
          effect: r.effect,
          bidirectional: r.direction === 'bidirectional',
        });
      }
    }
    return out;
  }, [rules, visibleNodes]);

  const activeLinkByPeer = useMemo(() => {
    const m = new Map<string, LocalActiveLink>();
    for (const l of activeLinks) m.set(l.peer_node_id, l);
    return m;
  }, [activeLinks]);

  const directCount = activeLinks.filter((l) => l.path_kind === 'direct').length;
  const relayCount = activeLinks.filter((l) => l.path_kind === 'relay').length;
  const onlineNodeCount = nodes.filter((n) => n.online).length;
  const exitCapableCount = nodes.filter((n) => n.online && n.advertise_exit).length;

  // Pointer drag handling inside SVG coordinates
  const clientToSvg = (clientX: number, clientY: number): NodePos | null => {
    const svg = svgRef.current;
    if (!svg) return null;
    const rect = svg.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    const vbW = W / zoom;
    const vbH = H / zoom;
    const vbX = cx - vbW / 2;
    const vbY = cy - vbH / 2;
    return {
      x: vbX + ((clientX - rect.left) / rect.width) * vbW,
      y: vbY + ((clientY - rect.top) / rect.height) * vbH,
    };
  };

  const handleSvgPointerMove = (e: React.PointerEvent<SVGSVGElement>) => {
    if (!dragRef.current) return;
    const pt = clientToSvg(e.clientX, e.clientY);
    if (!pt) return;
    dragRef.current.moved = true;
    const id = dragRef.current.id;
    setCustomPos((prev) => ({
      ...prev,
      [id]: {
        x: Math.max(46, Math.min(W - 46, pt.x)),
        y: Math.max(36, Math.min(H - 36, pt.y)),
      },
    }));
  };

  const handleSvgPointerUp = () => {
    if (dragRef.current?.moved) {
      suppressNextClickRef.current = true;
      window.setTimeout(() => {
        suppressNextClickRef.current = false;
      }, 0);
    }
    dragRef.current = null;
  };

  const vbW = W / zoom;
  const vbH = H / zoom;
  const viewBox = `${(cx - vbW / 2).toFixed(1)} ${(cy - vbH / 2).toFixed(1)} ${vbW.toFixed(1)} ${vbH.toFixed(1)}`;

  const selfPos = selfNodeId && visibleNodes.some((n) => n.node_id === selfNodeId)
    ? getPos(`node:${selfNodeId}`)
    : null;

  return (
    <div
      className={cn(
        'overflow-hidden border bg-card text-card-foreground shadow-sm',
        compact ? 'rounded-2xl border-border/65' : 'rounded-xl border-border/80',
      )}
    >
      {/* Top Header & Live Telemetry Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 bg-muted/20 px-3.5 py-2.5">
        <div className="flex min-w-0 items-center gap-2">
          <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-emerald-500/15 text-emerald-500">
            <Network className="h-4 w-4" />
          </div>
          <div className="min-w-0">
            <div className="flex items-center gap-1.5">
              <span className="truncate text-xs font-semibold sm:text-[13px]">
                实时网络拓扑图
              </span>
              <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/[0.12] px-2 py-0.5 font-mono text-[10px] font-medium text-emerald-600 dark:text-emerald-400">
                <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
                {onlineNodeCount}/{nodes.length} 在线
              </span>
              {directCount > 0 && (
                <span className="hidden items-center gap-1 rounded-full bg-sky-500/[0.12] px-2 py-0.5 font-mono text-[10px] font-medium text-sky-600 dark:text-sky-400 sm:inline-flex">
                  P2P {directCount}
                </span>
              )}
              {relayCount > 0 && (
                <span className="hidden items-center gap-1 rounded-full bg-amber-500/[0.12] px-2 py-0.5 font-mono text-[10px] font-medium text-amber-600 dark:text-amber-400 sm:inline-flex">
                  Relay {relayCount}
                </span>
              )}
              {exitCapableCount > 0 && (
                <span className="hidden items-center gap-1 rounded-full bg-cyan-500/[0.12] px-2 py-0.5 font-mono text-[10px] font-medium text-cyan-600 dark:text-cyan-400 sm:inline-flex">
                  Exit {exitCapableCount}
                </span>
              )}
            </div>
            {!compact && (
              <div className="truncate text-[11px] text-muted-foreground">
                星形 O(N) 控制面 + 按需 Noise IK P2P 直连 / 中继 · 支持拖拽节点与点击查看链路详情
              </div>
            )}
          </div>
        </div>

        <div className="flex items-center gap-1">
          {!compact && (
            <>
              <button
                type="button"
                onClick={() => setShowStarLines((v) => !v)}
                className={cn(
                  'rounded-md border px-2 py-1 text-[11px] transition-colors',
                  showStarLines
                    ? 'border-primary/40 bg-primary/10 text-primary'
                    : 'border-border/60 text-muted-foreground hover:text-foreground',
                )}
              >
                星形心跳
              </button>
              <button
                type="button"
                onClick={() => setShowOffline((v) => !v)}
                className={cn(
                  'rounded-md border px-2 py-1 text-[11px] transition-colors',
                  showOffline
                    ? 'border-border/80 bg-muted text-foreground'
                    : 'border-border/60 text-muted-foreground hover:text-foreground',
                )}
              >
                离线节点
              </button>
              <div className="mx-0.5 h-4 w-px bg-border/70" />
              <Button
                type="button"
                size="icon"
                variant="ghost"
                className="h-7 w-7"
                title="放大"
                onClick={() => setZoom((z) => Math.min(1.6, Number((z + 0.15).toFixed(2))))}
              >
                <Maximize2 className="h-3.5 w-3.5" />
              </Button>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                className="h-7 w-7"
                title="缩小"
                onClick={() => setZoom((z) => Math.max(0.7, Number((z - 0.15).toFixed(2))))}
              >
                <Minimize2 className="h-3.5 w-3.5" />
              </Button>
              {Object.keys(customPos).length > 0 && (
                <Button
                  type="button"
                  size="icon"
                  variant="ghost"
                  className="h-7 w-7"
                  title="重置节点布局"
                  onClick={() => {
                    setCustomPos({});
                    setZoom(1);
                  }}
                >
                  <RotateCcw className="h-3.5 w-3.5" />
                </Button>
              )}
            </>
          )}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7"
            title="刷新拓扑状态"
            onClick={() => void fetchTopology()}
          >
            <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
          </Button>
          {compact && onOpenFullTopology && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 gap-1 rounded-lg px-2.5 text-[11px]"
              onClick={onOpenFullTopology}
            >
              <Expand className="h-3 w-3" />
              <span>展开</span>
            </Button>
          )}
        </div>
      </div>

      {/* Interactive SVG Topology Canvas */}
      <div
        className={cn(
          'relative select-none bg-[radial-gradient(circle_at_center,rgba(16,185,129,0.06)_0%,transparent_65%)]',
          compact ? 'h-[260px]' : 'h-[430px] sm:h-[490px]',
        )}
      >
        <style>{`
          @keyframes topoFlow {
            to { stroke-dashoffset: -28; }
          }
          .topo-flow {
            animation: topoFlow 1.4s linear infinite;
          }
          .topo-flow-slow {
            animation: topoFlow 2.6s linear infinite;
          }
        `}</style>

        <svg
          ref={svgRef}
          viewBox={viewBox}
          className="h-full w-full touch-none"
          onPointerMove={handleSvgPointerMove}
          onPointerUp={handleSvgPointerUp}
          onPointerCancel={handleSvgPointerUp}
          onClick={() => setSelected(null)}
        >
          <defs>
            <radialGradient id="topo-hub-glow" cx="50%" cy="50%" r="50%">
              <stop offset="0%" stopColor="#10b981" stopOpacity="0.28" />
              <stop offset="100%" stopColor="#10b981" stopOpacity="0" />
            </radialGradient>
            <pattern id="topo-grid" width="28" height="28" patternUnits="userSpaceOnUse">
              <circle cx="1" cy="1" r="0.9" fill="currentColor" opacity="0.11" />
            </pattern>
            <marker
              id="topo-arrow-allow"
              markerWidth="7"
              markerHeight="7"
              refX="6"
              refY="3.5"
              orient="auto"
            >
              <path d="M 0 0 L 7 3.5 L 0 7 z" fill="#10b981" />
            </marker>
            <marker
              id="topo-arrow-deny"
              markerWidth="7"
              markerHeight="7"
              refX="6"
              refY="3.5"
              orient="auto"
            >
              <path d="M 0 0 L 7 3.5 L 0 7 z" fill="#ef4444" />
            </marker>
          </defs>

          {/* Subtle dot grid background */}
          <rect
            x={cx - W}
            y={cy - H}
            width={W * 2}
            height={H * 2}
            fill="url(#topo-grid)"
            className="text-muted-foreground"
          />

          {/* Orbital guide ring */}
          <ellipse
            cx={cx}
            cy={cy}
            rx={compact ? Math.min(220, W * 0.35) : Math.min(295, W * 0.35)}
            ry={compact ? Math.min(128, H * 0.35) : Math.min(178, H * 0.36)}
            fill="none"
            stroke="currentColor"
            strokeOpacity="0.09"
            strokeDasharray="4 6"
            className="text-foreground"
          />

          {/* Layer 1: Star Control-Plane Heartbeat Lines (Hub -> Nodes) */}
          {showStarLines &&
            visibleNodes.map((n) => {
              const p = getPos(`node:${n.node_id}`);
              const hubP = getPos('hub');
              return (
                <line
                  key={`star:${n.node_id}`}
                  x1={hubP.x}
                  y1={hubP.y}
                  x2={p.x}
                  y2={p.y}
                  stroke={n.online ? '#64748b' : '#94a3b8'}
                  strokeOpacity={n.online ? 0.35 : 0.16}
                  strokeWidth={n.online ? 1.25 : 1}
                  strokeDasharray={n.online ? '4 4' : '2 5'}
                />
              );
            })}

          {/* Layer 2: Mesh Group Interconnect Arcs */}
          {meshEdges.map((edge) => {
            const pa = getPos(`node:${edge.a}`);
            const pb = getPos(`node:${edge.b}`);
            return (
              <path
                key={`mesh:${edge.key}`}
                d={curvePath(pa, pb, 24)}
                fill="none"
                stroke="#6366f1"
                strokeOpacity="0.22"
                strokeWidth="1.15"
                strokeDasharray="5 4"
              />
            );
          })}

          {/* Layer 3: Explicit Policy Link Rules */}
          {ruleEdges.map((r) => {
            const pa = getPos(`node:${r.from}`);
            const pb = getPos(`node:${r.to}`);
            const isDeny = r.effect === 'deny';
            return (
              <path
                key={`rule:${r.id}`}
                d={curvePath(pa, pb, -26)}
                fill="none"
                stroke={isDeny ? '#ef4444' : '#22c55e'}
                strokeOpacity="0.7"
                strokeWidth="1.8"
                strokeDasharray={isDeny ? '4 4' : undefined}
                markerEnd={isDeny ? 'url(#topo-arrow-deny)' : 'url(#topo-arrow-allow)'}
              />
            );
          })}

          {/* Layer 5: LIVE Active PeerLinks (Direct P2P / Relay + RTT ms) */}
          {selfPos &&
            activeLinks.map((lnk) => {
              if (!visibleNodes.some((n) => n.node_id === lnk.peer_node_id)) return null;
              const targetPos = getPos(`node:${lnk.peer_node_id}`);
              const isDirect = lnk.path_kind === 'direct';
              const bend = isDirect ? 22 : -22;
              const pathD = curvePath(selfPos, targetPos, bend);
              const mid = curveMidpoint(selfPos, targetPos, bend);
              const label = `${isDirect ? 'P2P' : 'Relay'}${lnk.rtt_ms > 0 ? ` ${lnk.rtt_ms}ms` : ''}`;
              return (
                <g key={`live:${lnk.peer_node_id}`}>
                  <path
                    d={pathD}
                    fill="none"
                    stroke={isDirect ? '#10b981' : '#f59e0b'}
                    strokeOpacity="0.28"
                    strokeWidth="6"
                  />
                  <path
                    d={pathD}
                    fill="none"
                    stroke={isDirect ? '#10b981' : '#f59e0b'}
                    strokeWidth="2.4"
                    strokeDasharray="8 6"
                    className={isDirect ? 'topo-flow' : 'topo-flow-slow'}
                  />
                  <g transform={`translate(${mid.x.toFixed(1)}, ${mid.y.toFixed(1)})`}>
                    <rect
                      x="-32"
                      y="-10"
                      width="64"
                      height="20"
                      rx="10"
                      fill={isDirect ? '#064e3b' : '#78350f'}
                      stroke={isDirect ? '#10b981' : '#f59e0b'}
                      strokeWidth="1"
                    />
                    <text
                      textAnchor="middle"
                      dominantBaseline="central"
                      fill={isDirect ? '#a7f3d0' : '#fde68a'}
                      fontSize="9.5"
                      fontFamily="ui-monospace, monospace"
                      fontWeight="600"
                    >
                      {label}
                    </text>
                  </g>
                </g>
              );
            })}

          {/* Layer 6: Active Exit Node Route */}
          {selfPos &&
            effectiveExitNodeId &&
            effectiveExitNodeId !== selfNodeId &&
            visibleNodes.some((n) => n.node_id === effectiveExitNodeId) && (() => {
              const exitPos = getPos(`node:${effectiveExitNodeId}`);
              const pathD = curvePath(selfPos, exitPos, -34);
              const mid = curveMidpoint(selfPos, exitPos, -34);
              return (
                <g key="exit-route">
                  <path
                    d={pathD}
                    fill="none"
                    stroke="#06b6d4"
                    strokeWidth="2.4"
                    strokeDasharray="6 6"
                    className="topo-flow"
                  />
                  <g transform={`translate(${mid.x.toFixed(1)}, ${mid.y.toFixed(1)})`}>
                    <rect
                      x="-26"
                      y="-9"
                      width="52"
                      height="18"
                      rx="9"
                      fill="#164e63"
                      stroke="#22d3ee"
                      strokeWidth="1"
                    />
                    <text
                      textAnchor="middle"
                      dominantBaseline="central"
                      fill="#a5f3fc"
                      fontSize="9"
                      fontWeight="700"
                    >
                      EXIT 出口
                    </text>
                  </g>
                </g>
              );
            })()}

          {/* Layer 7: Active Port Forward Tunnels */}
          {selfPos &&
            activeForwards.map((fwd) => {
              if (!visibleNodes.some((n) => n.node_id === fwd.dst_node_id)) return null;
              const targetPos = getPos(`node:${fwd.dst_node_id}`);
              const pathD = curvePath(selfPos, targetPos, 40);
              const mid = curveMidpoint(selfPos, targetPos, 40);
              return (
                <g key={`fwd:${fwd.id}`}>
                  <path
                    d={pathD}
                    fill="none"
                    stroke="#8b5cf6"
                    strokeWidth="2"
                    strokeDasharray="5 5"
                    className="topo-flow-slow"
                  />
                  <g transform={`translate(${mid.x.toFixed(1)}, ${mid.y.toFixed(1)})`}>
                    <rect
                      x="-24"
                      y="-9"
                      width="48"
                      height="18"
                      rx="9"
                      fill="#4c1d95"
                      stroke="#a78bfa"
                      strokeWidth="1"
                    />
                    <text
                      textAnchor="middle"
                      dominantBaseline="central"
                      fill="#ddd6fe"
                      fontSize="9"
                      fontFamily="ui-monospace, monospace"
                    >
                      :{fwd.remote_port}
                    </text>
                  </g>
                </g>
              );
            })}

          {/* CENTER HUB NODE: Control Plane + Relay */}
          {(() => {
            const p = getPos('hub');
            const isSel = selected?.kind === 'hub';
            return (
              <g
                transform={`translate(${p.x.toFixed(1)}, ${p.y.toFixed(1)})`}
                className="cursor-grab active:cursor-grabbing"
                onPointerDown={(e) => {
                  e.stopPropagation();
                  dragRef.current = { id: 'hub', moved: false };
                }}
                onClick={(e) => {
                  e.stopPropagation();
                  if (!suppressNextClickRef.current) setSelected({ kind: 'hub' });
                }}
              >
                <circle r="54" fill="url(#topo-hub-glow)" />
                <circle
                  r={compact ? 30 : 35}
                  className="fill-card"
                  stroke={isSel ? '#34d399' : '#10b981'}
                  strokeWidth={isSel ? 2.6 : 1.8}
                />
                <circle
                  r={compact ? 24 : 28}
                  fill="#10b981"
                  fillOpacity="0.12"
                />
                {/* 4-point Astmora Star mark */}
                <path
                  d="M 0 -13 L 3 -3 L 13 0 L 3 3 L 0 13 L -3 3 L -13 0 L -3 -3 Z"
                  fill="#10b981"
                />
                <rect
                  x="-54"
                  y={compact ? 34 : 40}
                  width="108"
                  height="22"
                  rx="8"
                  className="fill-background/95 stroke-border"
                  strokeWidth="1"
                />
                <text
                  y={compact ? 45 : 51}
                  textAnchor="middle"
                  dominantBaseline="central"
                  className="fill-foreground"
                  fontSize="10"
                  fontWeight="700"
                >
                  控制面 · Relay
                </text>
              </g>
            );
          })()}

          {/* PRIMARY TERMINAL NODES */}
          {visibleNodes.map((n) => {
            const p = getPos(`node:${n.node_id}`);
            const isSelf = Boolean(selfNodeId && n.node_id === selfNodeId);
            const isExit = n.advertise_exit || n.node_id === effectiveExitNodeId;
            const liveLink = activeLinkByPeer.get(n.node_id);
            const isSel = selected?.kind === 'node' && selected.node.node_id === n.node_id;
            const cat = nodeCategory(n);
            const cardW = compact ? 116 : 132;
            const cardH = compact ? 44 : 48;

            const borderColor = isSel
              ? '#38bdf8'
              : isSelf
                ? '#3b82f6'
                : liveLink?.path_kind === 'direct'
                  ? '#10b981'
                  : liveLink?.path_kind === 'relay'
                    ? '#f59e0b'
                    : n.online
                      ? '#10b981'
                      : '#64748b';

            return (
              <g
                key={`node:${n.node_id}`}
                transform={`translate(${p.x.toFixed(1)}, ${p.y.toFixed(1)})`}
                className="cursor-grab active:cursor-grabbing"
                opacity={n.online ? 1 : 0.52}
                onPointerDown={(e) => {
                  e.stopPropagation();
                  dragRef.current = { id: `node:${n.node_id}`, moved: false };
                }}
                onClick={(e) => {
                  e.stopPropagation();
                  if (!suppressNextClickRef.current) setSelected({ kind: 'node', node: n });
                }}
              >
                {/* Selection / Self subtle outer halo */}
                {(isSel || isSelf) && (
                  <rect
                    x={-cardW / 2 - 3}
                    y={-cardH / 2 - 3}
                    width={cardW + 6}
                    height={cardH + 6}
                    rx="15"
                    fill="none"
                    stroke={isSel ? '#38bdf8' : '#3b82f6'}
                    strokeOpacity="0.35"
                    strokeWidth="2.5"
                  />
                )}

                {/* Node Card Body */}
                <rect
                  x={-cardW / 2}
                  y={-cardH / 2}
                  width={cardW}
                  height={cardH}
                  rx="12"
                  className="fill-card"
                  stroke={borderColor}
                  strokeOpacity={isSel || isSelf || liveLink ? 0.95 : 0.45}
                  strokeWidth={isSel || isSelf || liveLink ? 1.9 : 1.2}
                />

                {/* Device Icon Badge (OS-coded: Windows sky / Linux orange-amber / Android emerald) */}
                {(() => {
                  const pMeta = getPlatformMeta(n.platform, n.kind, true);
                  return (
                    <>
                      <rect
                        x={-cardW / 2 + 8}
                        y={-13}
                        width="26"
                        height="26"
                        rx="8"
                        fill={pMeta.svgFill}
                      />
                      <foreignObject x={-cardW / 2 + 13} y={-8} width="16" height="16">
                        <div className={cn('flex h-4 w-4 items-center justify-center', pMeta.svgTextClass)}>
                          <DeviceGlyph cat={cat} platform={n.platform} nodeKind={n.kind} className="h-3.5 w-3.5" />
                        </div>
                      </foreignObject>
                    </>
                  );
                })()}

                {/* Online Status Dot */}
                <circle
                  cx={-cardW / 2 + 31}
                  cy={-10}
                  r="3.5"
                  fill={n.online ? '#10b981' : '#94a3b8'}
                  className="stroke-card"
                  strokeWidth="1.4"
                />

                {/* Node Name & VIP */}
                <text
                  x={-cardW / 2 + 40}
                  y={-4}
                  className="fill-foreground"
                  fontSize={compact ? '10.5' : '11'}
                  fontWeight="600"
                >
                  {(n.alias || n.name).slice(0, compact ? 10 : 12)}
                </text>
                <text
                  x={-cardW / 2 + 40}
                  y={10}
                  className="fill-muted-foreground"
                  fontSize="9"
                  fontFamily="ui-monospace, monospace"
                >
                  {n.virtual_ip || platformShort(n.platform)}
                </text>

                {/* Top-right Tag Badge (本机 / EXIT) */}
                {(isSelf || isExit) && (
                  <g transform={`translate(${cardW / 2 - 4}, ${-cardH / 2 - 2})`}>
                    <rect
                      x={isSelf && isExit ? -52 : -30}
                      y="-8"
                      width={isSelf && isExit ? 52 : 30}
                      height="15"
                      rx="7"
                      fill={isExit ? '#0891b2' : '#2563eb'}
                    />
                    <text
                      x={isSelf && isExit ? -26 : -15}
                      y="-0.5"
                      textAnchor="middle"
                      dominantBaseline="central"
                      fill="#ffffff"
                      fontSize="8.5"
                      fontWeight="700"
                    >
                      {isSelf && isExit ? '本机·EXIT' : isSelf ? '本机' : 'EXIT'}
                    </text>
                  </g>
                )}
              </g>
            );
          })}
        </svg>

        {/* Legend Overlay */}
        <div className="pointer-events-none absolute bottom-2 left-2.5 right-2.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[10px] text-muted-foreground">
          <span className="inline-flex items-center gap-1 rounded bg-background/80 px-1.5 py-0.5 backdrop-blur-sm">
            <span className="h-0.5 w-3 bg-emerald-500" />
            P2P 直连
          </span>
          <span className="inline-flex items-center gap-1 rounded bg-background/80 px-1.5 py-0.5 backdrop-blur-sm">
            <span className="h-0.5 w-3 border-t-2 border-dashed border-amber-500" />
            Relay 中继
          </span>
          <span className="inline-flex items-center gap-1 rounded bg-background/80 px-1.5 py-0.5 backdrop-blur-sm">
            <span className="h-0.5 w-3 border-t-2 border-dashed border-cyan-500" />
            Exit 出口
          </span>
          <span className="inline-flex items-center gap-1 rounded bg-background/80 px-1.5 py-0.5 backdrop-blur-sm">
            <span className="h-0.5 w-3 border-t border-dashed border-indigo-400" />
            Mesh 组网
          </span>
          <span className="inline-flex items-center gap-1 rounded bg-background/80 px-1.5 py-0.5 backdrop-blur-sm">
            <span className="h-0.5 w-3 border-t border-dotted border-slate-400" />
            控制面心跳 O(N)
          </span>
        </div>
      </div>

      {/* Interactive Node / Hub / Service Inspector Footer */}
      {selected && (
        <div className="border-t border-border/60 bg-muted/20 px-4 py-3 text-xs">
          {selected.kind === 'hub' && (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="space-y-1">
                <div className="flex items-center gap-2 font-semibold">
                  <Radio className="h-3.5 w-3.5 text-emerald-500" />
                  <span>控制面与无状态中继中心 · {hubInfo.domain_id}</span>
                  <Badge variant="success" className="text-[10px]">
                    在线节点 {hubInfo.online_nodes}
                  </Badge>
                </div>
                <div className="font-mono text-[11px] text-muted-foreground">
                  Relay 地址：{hubInfo.relay_addrs.length > 0 ? hubInfo.relay_addrs.join(' · ') : '本地'}
                </div>
              </div>
              {localTunEnabled && (
                <Badge variant="outline" className="gap-1 font-mono text-[10.5px]">
                  <Shield className="h-3 w-3 text-emerald-500" />
                  本机 TUN 已开启 ({localSelfVip || '10.123.45.x'})
                </Badge>
              )}
            </div>
          )}

          {selected.kind === 'node' && (() => {
            const n = selected.node;
            const liveLink = activeLinkByPeer.get(n.node_id);
            const isSelf = Boolean(selfNodeId && n.node_id === selfNodeId);
            return (
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 flex-1 space-y-1.5">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <AssetPlatformIcon
                      platform={n.platform}
                      kind={n.kind}
                      isPrimaryNode
                      className="h-4 w-4"
                    />
                    <span className="font-semibold">{n.alias || n.name}</span>
                    <PlatformBadge platform={n.platform} kind={n.kind} isPrimaryNode />
                    <Badge variant={n.online ? 'success' : 'secondary'} className="text-[10px]">
                      {n.online ? '在线' : '离线'}
                    </Badge>
                    {isSelf && (
                      <Badge variant="outline" className="text-[10px] text-blue-500">
                        当前本机
                      </Badge>
                    )}
                    {n.advertise_exit && (
                      <Badge variant="outline" className="text-[10px] text-cyan-500">
                        Exit 出口节点
                      </Badge>
                    )}
                    {liveLink && (
                      <Badge
                        variant={liveLink.path_kind === 'direct' ? 'success' : 'warning'}
                        className="gap-1 font-mono text-[10px]"
                      >
                        <Zap className="h-2.5 w-2.5" />
                        {liveLink.path_kind === 'direct' ? 'P2P 直连' : 'Relay 中继'} ·{' '}
                        {liveLink.rtt_ms}ms ({liveLink.active_addr})
                      </Badge>
                    )}
                  </div>
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted-foreground">
                    <span>VIP: {n.virtual_ip || '-'}</span>
                    <span>平台: {platformShort(n.platform)}</span>
                    {n.node_code && <span>识别码: {n.node_code}</span>}
                    <span>ID: {n.node_id.slice(0, 14)}…</span>
                  </div>
                  {n.endpoints && n.endpoints.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                      <Wifi className="h-3 w-3 text-muted-foreground" />
                      {n.endpoints.slice(0, 4).map((ep, i) => (
                        <span
                          key={`${ep.addr}-${i}`}
                          className="rounded border border-border/60 bg-background px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground"
                        >
                          {formatEndpointKind(ep.kind)} {ep.addr}
                        </span>
                      ))}
                    </div>
                  )}
                </div>
                {onOpenAssetById && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 shrink-0 gap-1 text-xs"
                    onClick={() => onOpenAssetById(n.asset_id)}
                  >
                    <ArrowLeftRight className="h-3 w-3" />
                    打开设备
                  </Button>
                )}
              </div>
            );
          })()}

        </div>
      )}
    </div>
  );
}
