import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Cpu,
  Laptop,
  Layers,
  Loader2,
  MessageSquare,
  Power,
  Radar,
  RefreshCw,
  Search,
  Server,
  Shield,
  Sparkles,
  Terminal,
  WifiOff,
  X,
} from 'lucide-react';
import { AssetPlatformIcon, PlatformBadge, normalizePlatform } from './PlatformIcons';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Input } from './ui/input';
import { cn } from '../lib/utils';
import type { DesktopAssetSummary, DesktopLocalNodeStatus } from './desktop/types';
import { AcpChatPane } from './acp/AcpChatPane';
import {
  formatTimeShort,
  normalizeAcpAgents,
  sourceLabel,
  transportLabel,
  type AcpAgentInfo,
  type AcpMachineTarget,
  type ChatSessionSummary,
} from './acp/types';

export interface AcpManagePanelProps {
  localAcpSupported: boolean;
  accessKey: string;
  localToken: string;
  isLanRemote?: boolean;
  isLocalMobileMode?: boolean;
  lanHostName?: string;
  localNodeStatus: DesktopLocalNodeStatus | null;
  assets: DesktopAssetSummary[];
  initialMachineKey?: string | null;
  onClearInitialMachine?: () => void;
  onRefreshAssets?: () => Promise<boolean> | void;
  onOpenSkillPanel?: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onLocalAcpCountChange?: (count: number) => void;
  onFleetAcpCountChange?: (count: number) => void;
}

interface RemoteAcpOverride {
  agents: AcpAgentInfo[];
  scannedAt: number;
  error?: string | null;
}

type OverviewScope = 'all' | 'local' | 'remote' | 'with-acp';
type OverviewGroupMode = 'machine' | 'agent';

function isComputeNodeAsset(asset: DesktopAssetSummary): boolean {
  if (!asset.is_primary_node) return false;
  if (Array.isArray(asset.acp_agents) && asset.acp_agents.length > 0) return true;
  const plat = normalizePlatform(asset.host_platform, asset.kind);
  return plat !== 'android' && plat !== 'harmonyos' && asset.kind !== 'phone' && asset.kind !== 'tablet';
}

function formatNodeCodeShort(code?: string): string {
  if (!code) return '';
  const clean = code.replace(/\s+/g, '');
  return clean.length === 9
    ? `${clean.slice(0, 3)} ${clean.slice(3, 6)} ${clean.slice(6, 9)}`
    : code;
}

async function runBounded<T>(
  items: T[],
  limit: number,
  worker: (item: T) => Promise<void>,
): Promise<void> {
  let cursor = 0;
  const runners = Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (cursor < items.length) {
      const idx = cursor++;
      await worker(items[idx]);
    }
  });
  await Promise.allSettled(runners);
}

function AgentModelsPreview({
  models,
  currentModel,
}: {
  models: { id: string; name: string }[];
  currentModel?: string | null;
}) {
  const [expanded, setExpanded] = useState(false);
  if (models.length === 0) return null;
  const visible = expanded ? models : models.slice(0, 6);
  const rest = models.length - visible.length;

  return (
    <div className="flex flex-wrap items-center gap-1">
      {visible.map((m) => {
        const isCurrent = currentModel && (m.id === currentModel || m.name === currentModel);
        return (
          <span
            key={m.id}
            title={m.id !== m.name ? `${m.name} (${m.id})` : m.id}
            className={cn(
              'max-w-[175px] truncate rounded border px-1.5 py-0.5 font-mono text-[10px]',
              isCurrent
                ? 'border-primary/45 bg-primary/[0.12] font-medium text-primary'
                : 'border-border/70 bg-background/80 text-muted-foreground',
            )}
          >
            {m.name}
          </span>
        );
      })}
      {rest > 0 && (
        <button
          type="button"
          onClick={() => setExpanded(true)}
          className="rounded border border-border/70 bg-muted/50 px-1.5 py-0.5 font-mono text-[10px] text-primary hover:bg-accent"
        >
          +{rest}
        </button>
      )}
      {expanded && models.length > 6 && (
        <button
          type="button"
          onClick={() => setExpanded(false)}
          className="rounded px-1 py-0.5 text-[10px] text-muted-foreground hover:text-foreground"
        >
          收起
        </button>
      )}
    </div>
  );
}

export function AcpManagePanel({
  localAcpSupported,
  accessKey,
  localToken,
  isLanRemote,
  isLocalMobileMode,
  lanHostName,
  localNodeStatus,
  assets,
  initialMachineKey,
  onClearInitialMachine,
  onRefreshAssets,
  onOpenSkillPanel,
  onNotify,
  onLocalAcpCountChange,
  onFleetAcpCountChange,
}: AcpManagePanelProps) {
  const [localAgents, setLocalAgents] = useState<AcpAgentInfo[]>([]);
  const [localSessions, setLocalSessions] = useState<ChatSessionSummary[]>([]);
  const [localDefaultCwd, setLocalDefaultCwd] = useState('');
  const [localScannedAt, setLocalScannedAt] = useState(0);
  const [localActivePoolCount, setLocalActivePoolCount] = useState(0);
  const [releasingLocalPool, setReleasingLocalPool] = useState(false);
  const [remoteOverrides, setRemoteOverrides] = useState<Record<string, RemoteAcpOverride>>({});

  const [selectedMachineKey, setSelectedMachineKey] = useState<string>('__all__');
  const [machineViewTab, setMachineViewTab] = useState<'inventory' | 'chat'>('inventory');
  const [chatTargetByMachine, setChatTargetByMachine] = useState<Record<string, string | null>>({});
  /** Keep-alive registry of machines whose chat pane has been opened so switching views never drops streams. */
  const [mountedChatKeys, setMountedChatKeys] = useState<Record<string, boolean>>({});

  const [searchText, setSearchText] = useState('');
  const [overviewScope, setOverviewScope] = useState<OverviewScope>('all');
  const [overviewGroupMode, setOverviewGroupMode] = useState<OverviewGroupMode>('machine');
  const [showUnavailable, setShowUnavailable] = useState(false);
  const [offlineExpanded, setOfflineExpanded] = useState(false);

  const [scanningMachines, setScanningMachines] = useState<Record<string, boolean>>({});
  const [scanningAll, setScanningAll] = useState(false);
  const [probingKeys, setProbingKeys] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const localAuthHeaders = useMemo(() => {
    const h: Record<string, string> = { 'Content-Type': 'application/json' };
    if (isLanRemote) {
      if (accessKey && accessKey !== '__lan_cookie__') {
        h.Authorization = `Bearer ${accessKey}`;
      }
    } else if (localToken) {
      h.Authorization = `Bearer ${localToken}`;
    }
    return h;
  }, [isLanRemote, accessKey, localToken]);

  const controlAuthHeaders = useMemo(() => {
    const h: Record<string, string> = { 'Content-Type': 'application/json' };
    if (isLanRemote) {
      if (accessKey && accessKey !== '__lan_cookie__') {
        h.Authorization = `Bearer ${accessKey}`;
      }
    } else if (accessKey) {
      h.Authorization = `Bearer ${accessKey}`;
    }
    return h;
  }, [isLanRemote, accessKey]);

  const canCallRemoteControlApi =
    !isLocalMobileMode && (Boolean(isLanRemote) || Boolean(accessKey));

  const fetchLocalSnapshot = useCallback(async () => {
    if (!localAcpSupported) return;
    try {
      const resp = await fetch('/api/local/acp/agents', { headers: localAuthHeaders });
      if (!resp.ok) return;
      const data = await resp.json();
      if (!data.ok) return;
      const list = normalizeAcpAgents(data.agents);
      setLocalAgents(list);
      onLocalAcpCountChange?.(list.filter((a) => a.available).length);
      if (Array.isArray(data.sessions)) setLocalSessions(data.sessions);
      if (typeof data.scanned_at === 'number') setLocalScannedAt(data.scanned_at);
      if (typeof data.default_cwd === 'string') setLocalDefaultCwd(data.default_cwd);
      if (typeof data.active_pool_count === 'number') {
        setLocalActivePoolCount(data.active_pool_count);
      }
    } catch {
      // ignore initial fetch error
    }
  }, [localAcpSupported, localAuthHeaders, onLocalAcpCountChange]);

  useEffect(() => {
    void fetchLocalSnapshot();
  }, [fetchLocalSnapshot]);

  const isSelfAsset = useCallback(
    (asset: DesktopAssetSummary): boolean => {
      if (!localAcpSupported) return false;
      if (asset.id === '__lan_host__') return true;
      if (
        asset.host_node_id &&
        localNodeStatus?.self_node_id &&
        asset.host_node_id === localNodeStatus.self_node_id
      ) {
        return true;
      }
      if (
        asset.virtual_ip &&
        localNodeStatus?.self_virtual_ip &&
        asset.virtual_ip === localNodeStatus.self_virtual_ip
      ) {
        return true;
      }
      return false;
    },
    [localAcpSupported, localNodeStatus?.self_node_id, localNodeStatus?.self_virtual_ip],
  );

  const { localMachine, remoteMachines, allMachines } = useMemo(() => {
    const matchedSelfAsset = assets.find((a) => isSelfAsset(a)) ?? null;

    let local: AcpMachineTarget | null = null;
    if (localAcpSupported) {
      const agents =
        localAgents.length > 0
          ? localAgents
          : normalizeAcpAgents(matchedSelfAsset?.acp_agents || []);
      const availableCount = agents.filter((a) => a.available).length;
      const name =
        localNodeStatus?.self_node_name ||
        matchedSelfAsset?.alias ||
        matchedSelfAsset?.name ||
        (isLanRemote ? lanHostName || '宿主机' : '本机');
      local = {
        key: 'local',
        isLocal: true,
        assetId: matchedSelfAsset?.id,
        name,
        rawName: matchedSelfAsset?.name || name,
        hostLabel: isLanRemote ? '宿主机 (LAN)' : '本机',
        online: true,
        platform: localNodeStatus?.platform || matchedSelfAsset?.host_platform || 'linux',
        kind: matchedSelfAsset?.kind || 'desktop',
        virtualIp: localNodeStatus?.self_virtual_ip || matchedSelfAsset?.virtual_ip || undefined,
        nodeCode: matchedSelfAsset?.host_node_code,
        agents,
        availableCount,
        totalCount: agents.length,
        activePoolCount: localActivePoolCount,
        scannedAt: localScannedAt,
      };
    }

    const remotes: AcpMachineTarget[] = assets
      .filter((a) => isComputeNodeAsset(a) && !isSelfAsset(a))
      .map((asset) => {
        const override = remoteOverrides[asset.id];
        const agents = override ? override.agents : normalizeAcpAgents(asset.acp_agents || []);
        const availableCount = agents.filter((a) => a.available).length;
        return {
          key: asset.id,
          isLocal: false,
          assetId: asset.id,
          name: asset.alias || asset.name,
          rawName: asset.name,
          hostLabel: '远端节点',
          online: asset.online,
          platform: asset.host_platform,
          kind: asset.kind,
          virtualIp: asset.virtual_ip,
          nodeCode: asset.host_node_code,
          agents,
          availableCount,
          totalCount: agents.length,
          scannedAt: override?.scannedAt,
          lastError: override?.error ?? null,
        };
      })
      .sort((a, b) => {
        if (a.online !== b.online) return a.online ? -1 : 1;
        if (a.availableCount !== b.availableCount) return b.availableCount - a.availableCount;
        return a.name.localeCompare(b.name);
      });

    const combined = local ? [local, ...remotes] : remotes;
    return { localMachine: local, remoteMachines: remotes, allMachines: combined };
  }, [
    assets,
    isSelfAsset,
    localAcpSupported,
    localAgents,
    localNodeStatus,
    isLanRemote,
    lanHostName,
    localActivePoolCount,
    localScannedAt,
    remoteOverrides,
  ]);

  useEffect(() => {
    if (!initialMachineKey) return;
    if (initialMachineKey === 'local' && localMachine) {
      setSelectedMachineKey('local');
      setMachineViewTab('inventory');
      onClearInitialMachine?.();
      return;
    }
    if (allMachines.some((m) => m.key === initialMachineKey)) {
      setSelectedMachineKey(initialMachineKey);
      setMachineViewTab('inventory');
      onClearInitialMachine?.();
    } else if (localMachine && localMachine.assetId === initialMachineKey) {
      setSelectedMachineKey('local');
      setMachineViewTab('inventory');
      onClearInitialMachine?.();
    }
  }, [initialMachineKey, localMachine, allMachines, onClearInitialMachine]);

  const onlineRemoteMachines = useMemo(
    () => remoteMachines.filter((m) => m.online),
    [remoteMachines],
  );
  const offlineRemoteMachines = useMemo(
    () => remoteMachines.filter((m) => !m.online),
    [remoteMachines],
  );

  const selectedMachine = useMemo(
    () =>
      selectedMachineKey === '__all__'
        ? null
        : allMachines.find((m) => m.key === selectedMachineKey) ?? null,
    [allMachines, selectedMachineKey],
  );

  const fleetStats = useMemo(() => {
    const onlineMachines = allMachines.filter((m) => m.online);
    const localAvail = localMachine?.availableCount ?? 0;
    const remoteAvail = onlineRemoteMachines.reduce((sum, m) => sum + m.availableCount, 0);
    const totalAvailable = localAvail + remoteAvail;
    const machinesWithAcp = onlineMachines.filter((m) => m.availableCount > 0).length;
    const probedModels = onlineMachines.reduce(
      (sum, m) =>
        sum +
        m.agents
          .filter((a) => a.available)
          .reduce((s, a) => s + (a.models?.length || 0), 0),
      0,
    );
    return {
      onlineCount: onlineMachines.length,
      totalMachines: allMachines.length,
      localAvail,
      remoteAvail,
      totalAvailable,
      machinesWithAcp,
      probedModels,
    };
  }, [allMachines, localMachine, onlineRemoteMachines]);

  useEffect(() => {
    onFleetAcpCountChange?.(fleetStats.totalAvailable);
  }, [fleetStats.totalAvailable, onFleetAcpCountChange]);

  const copyText = useCallback(
    async (id: string, value: string) => {
      try {
        await navigator.clipboard.writeText(value);
        setCopiedId(id);
        onNotify('已复制到剪贴板');
        window.setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1500);
      } catch {
        onNotify('复制失败，请手动复制', 'error');
      }
    },
    [onNotify],
  );

  const releaseAllLocalProcesses = useCallback(async () => {
    if (!localAcpSupported) return;
    setReleasingLocalPool(true);
    try {
      const resp = await fetch('/api/local/acp/close-all', {
        method: 'POST',
        headers: localAuthHeaders,
      });
      const data = await resp.json();
      if (!resp.ok || data.ok === false) {
        onNotify(data.error || '释放本机 ACP 进程失败', 'error');
        return;
      }
      setLocalActivePoolCount(
        typeof data.active_pool_count === 'number' ? data.active_pool_count : 0,
      );
      onNotify(`已释放 ${data.released ?? 0} 个本机复用 ACP 子进程`);
    } catch (err) {
      onNotify(`释放失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setReleasingLocalPool(false);
    }
  }, [localAcpSupported, localAuthHeaders, onNotify]);

  const scanMachine = useCallback(
    async (
      machine: AcpMachineTarget,
      opts?: { probe?: boolean; agentId?: string; silent?: boolean },
    ) => {
      const pKey = opts?.agentId ? `${machine.key}:${opts.agentId}` : null;
      if (pKey) {
        setProbingKeys((prev) => ({ ...prev, [pKey]: true }));
      } else {
        setScanningMachines((prev) => ({ ...prev, [machine.key]: true }));
      }
      try {
        if (machine.isLocal) {
          const resp = await fetch('/api/local/acp/scan', {
            method: 'POST',
            headers: localAuthHeaders,
            body: JSON.stringify({
              probe: Boolean(opts?.probe),
              force: true,
              agent_id: opts?.agentId ?? null,
              cwd: localDefaultCwd || null,
            }),
          });
          const data = await resp.json();
          if (!resp.ok || !data.ok) {
            if (!opts?.silent) onNotify(data.error || '本机 ACP 扫描失败', 'error');
            return;
          }
          const list = normalizeAcpAgents(data.agents);
          setLocalAgents(list);
          onLocalAcpCountChange?.(list.filter((a) => a.available).length);
          if (typeof data.scanned_at === 'number') setLocalScannedAt(data.scanned_at);
          if (typeof data.active_pool_count === 'number') {
            setLocalActivePoolCount(data.active_pool_count);
          }
          if (!opts?.silent) {
            if (opts?.agentId) {
              const probed = data.probed_agent as AcpAgentInfo | null | undefined;
              const mCount = probed?.models?.length ?? 0;
              onNotify(
                probed
                  ? mCount > 0
                    ? `本机 ${probed.name} 探测完成：发现 ${mCount} 个模型`
                    : `本机 ${probed.name} 握手成功`
                  : '本机能力探测完成',
              );
            } else {
              onNotify(
                `本机扫描完成：发现 ${data.available_count}/${data.total_count} 个可用 ACP`,
              );
            }
          }
          return;
        }

        if (!machine.assetId) return;
        if (!machine.online) {
          if (!opts?.silent) onNotify(`${machine.name} 当前离线，无法扫描`, 'error');
          return;
        }
        if (!canCallRemoteControlApi) {
          if (!opts?.silent) onNotify('当前模式不支持主动触发远端扫描，请刷新设备列表', 'error');
          return;
        }

        const resp = await fetch(
          `/api/v1/assets/${encodeURIComponent(machine.assetId)}/acp/probe`,
          {
            method: 'POST',
            headers: controlAuthHeaders,
            body: JSON.stringify({
              acp_agent: opts?.agentId ?? null,
              refresh: true,
              ai: false,
            }),
          },
        );
        const data = await resp.json();
        const returnedAgents = normalizeAcpAgents(data.agents);
        const probedSingle =
          data.agent && typeof data.agent === 'object'
            ? normalizeAcpAgents([data.agent])[0]
            : undefined;

        if (!resp.ok || data.ok === false) {
          const errText = data.error || `远端扫描失败 (HTTP ${resp.status})`;
          setRemoteOverrides((prev) => ({
            ...prev,
            [machine.assetId!]: {
              agents:
                returnedAgents.length > 0
                  ? returnedAgents
                  : prev[machine.assetId!]?.agents ?? machine.agents,
              scannedAt: Math.floor(Date.now() / 1000),
              error: errText,
            },
          }));
          if (!opts?.silent) onNotify(`${machine.name}: ${errText}`, 'error');
          return;
        }

        setRemoteOverrides((prev) => {
          const current = prev[machine.assetId!]?.agents ?? machine.agents;
          let nextAgents = returnedAgents.length > 0 ? returnedAgents : current;
          if (probedSingle) {
            const exists = nextAgents.some((a) => a.id === probedSingle.id);
            nextAgents = exists
              ? nextAgents.map((a) => (a.id === probedSingle.id ? probedSingle : a))
              : [...nextAgents, probedSingle];
          }
          return {
            ...prev,
            [machine.assetId!]: {
              agents: nextAgents,
              scannedAt: Math.floor(Date.now() / 1000),
              error: null,
            },
          };
        });

        if (!opts?.silent) {
          if (opts?.agentId) {
            const mCount = probedSingle?.models?.length ?? 0;
            onNotify(
              probedSingle
                ? mCount > 0
                  ? `${machine.name} / ${probedSingle.name}：发现 ${mCount} 个模型`
                  : `${machine.name} / ${probedSingle.name} 握手成功`
                : `${machine.name} 能力探测完成`,
            );
          } else {
            const avail = returnedAgents.filter((a) => a.available).length;
            onNotify(`${machine.name} 扫描完成：发现 ${avail}/${returnedAgents.length} 个可用 ACP`);
          }
        }
      } catch (err) {
        if (!opts?.silent) {
          onNotify(
            `${machine.name} 扫描异常: ${err instanceof Error ? err.message : String(err)}`,
            'error',
          );
        }
      } finally {
        if (pKey) {
          setProbingKeys((prev) => {
            const next = { ...prev };
            delete next[pKey];
            return next;
          });
        } else {
          setScanningMachines((prev) => ({ ...prev, [machine.key]: false }));
        }
      }
    },
    [
      localAuthHeaders,
      localDefaultCwd,
      onLocalAcpCountChange,
      canCallRemoteControlApi,
      controlAuthHeaders,
      onNotify,
    ],
  );

  const probeAllAvailableOnMachine = useCallback(
    async (machine: AcpMachineTarget) => {
      if (machine.isLocal) {
        await scanMachine(machine, { probe: true });
        return;
      }
      const targets = machine.agents.filter((a) => a.available);
      if (targets.length === 0) {
        await scanMachine(machine);
        return;
      }
      setScanningMachines((prev) => ({ ...prev, [machine.key]: true }));
      try {
        await runBounded(targets, 3, async (agent) => {
          await scanMachine(machine, { probe: true, agentId: agent.id, silent: true });
        });
        onNotify(`已完成 ${machine.name} 上 ${targets.length} 个可用 ACP 的并发能力探测`);
      } finally {
        setScanningMachines((prev) => ({ ...prev, [machine.key]: false }));
      }
    },
    [scanMachine, onNotify],
  );

  const scanAllMachines = useCallback(async () => {
    setScanningAll(true);
    try {
      const tasks: Promise<unknown>[] = [];
      if (localMachine) {
        tasks.push(scanMachine(localMachine, { silent: true }));
      }
      if (onRefreshAssets) {
        tasks.push(Promise.resolve(onRefreshAssets()));
      }
      if (canCallRemoteControlApi) {
        tasks.push(
          runBounded(onlineRemoteMachines, 4, async (m) => {
            await scanMachine(m, { silent: true });
          }),
        );
      }
      await Promise.allSettled(tasks);
      onNotify(
        `已完成全部在线机器扫描（共 ${
          (localMachine ? 1 : 0) + onlineRemoteMachines.length
        } 台）`,
      );
    } finally {
      setScanningAll(false);
    }
  }, [
    localMachine,
    onlineRemoteMachines,
    canCallRemoteControlApi,
    scanMachine,
    onRefreshAssets,
    onNotify,
  ]);

  const handleMachineAgentsUpdated = useCallback(
    (machineKey: string, updatedAgents: AcpAgentInfo[]) => {
      if (machineKey === 'local') {
        setLocalAgents(updatedAgents);
        onLocalAcpCountChange?.(updatedAgents.filter((a) => a.available).length);
      } else {
        setRemoteOverrides((prev) => ({
          ...prev,
          [machineKey]: {
            agents: updatedAgents,
            scannedAt: Math.floor(Date.now() / 1000),
            error: null,
          },
        }));
      }
    },
    [onLocalAcpCountChange],
  );

  const handleSingleAgentUpdated = useCallback(
    (machineKey: string, updated: AcpAgentInfo) => {
      if (machineKey === 'local') {
        setLocalAgents((prev) => {
          const exists = prev.some((a) => a.id === updated.id);
          const next = exists
            ? prev.map((a) => (a.id === updated.id ? updated : a))
            : [...prev, updated];
          onLocalAcpCountChange?.(next.filter((a) => a.available).length);
          return next;
        });
      } else {
        setRemoteOverrides((prev) => {
          const cur = prev[machineKey]?.agents ?? [];
          const exists = cur.some((a) => a.id === updated.id);
          const next = exists
            ? cur.map((a) => (a.id === updated.id ? updated : a))
            : [...cur, updated];
          return {
            ...prev,
            [machineKey]: {
              agents: next,
              scannedAt: Math.floor(Date.now() / 1000),
              error: null,
            },
          };
        });
      }
    },
    [onLocalAcpCountChange],
  );

  const openChatForAgent = useCallback((machine: AcpMachineTarget, agentId?: string) => {
    setSelectedMachineKey(machine.key);
    if (agentId) {
      setChatTargetByMachine((prev) => ({ ...prev, [machine.key]: agentId }));
    }
    setMountedChatKeys((prev) => ({ ...prev, [machine.key]: true }));
    setMachineViewTab('chat');
  }, []);

  const switchToChatTab = useCallback((machineKey: string) => {
    setMountedChatKeys((prev) => ({ ...prev, [machineKey]: true }));
    setMachineViewTab('chat');
  }, []);

  const q = searchText.trim().toLowerCase();

  const agentMatchesQuery = useCallback(
    (agent: AcpAgentInfo) => {
      if (!q) return true;
      return (
        agent.id.toLowerCase().includes(q) ||
        agent.name.toLowerCase().includes(q) ||
        (agent.binary_path || '').toLowerCase().includes(q) ||
        (agent.command_preview || '').toLowerCase().includes(q) ||
        (agent.models || []).some(
          (m) => m.id.toLowerCase().includes(q) || m.name.toLowerCase().includes(q),
        )
      );
    },
    [q],
  );

  const machineMatchesQuery = useCallback(
    (m: AcpMachineTarget) => {
      if (!q) return true;
      return (
        m.name.toLowerCase().includes(q) ||
        m.rawName.toLowerCase().includes(q) ||
        (m.virtualIp || '').toLowerCase().includes(q) ||
        (m.platform || '').toLowerCase().includes(q) ||
        m.agents.some((a) => agentMatchesQuery(a))
      );
    },
    [q, agentMatchesQuery],
  );

  const filteredOnlineRemotes = useMemo(
    () => onlineRemoteMachines.filter(machineMatchesQuery),
    [onlineRemoteMachines, machineMatchesQuery],
  );
  const filteredOfflineRemotes = useMemo(
    () => offlineRemoteMachines.filter(machineMatchesQuery),
    [offlineRemoteMachines, machineMatchesQuery],
  );

  const overviewMachines = useMemo(() => {
    return allMachines.filter((m) => {
      if (overviewScope === 'local' && !m.isLocal) return false;
      if (overviewScope === 'remote' && m.isLocal) return false;
      if (overviewScope === 'with-acp' && m.availableCount === 0) return false;
      return machineMatchesQuery(m);
    });
  }, [allMachines, overviewScope, machineMatchesQuery]);

  const groupedByAgent = useMemo(() => {
    const map = new Map<
      string,
      { id: string; name: string; entries: { machine: AcpMachineTarget; agent: AcpAgentInfo }[] }
    >();
    for (const machine of overviewMachines) {
      if (!machine.online) continue;
      for (const agent of machine.agents) {
        if (!agent.available) continue;
        if (
          q &&
          !machine.name.toLowerCase().includes(q) &&
          !(machine.virtualIp || '').toLowerCase().includes(q) &&
          !agentMatchesQuery(agent)
        ) {
          continue;
        }
        const existing = map.get(agent.id);
        if (existing) {
          existing.entries.push({ machine, agent });
        } else {
          map.set(agent.id, {
            id: agent.id,
            name: agent.name,
            entries: [{ machine, agent }],
          });
        }
      }
    }
    return Array.from(map.values()).sort((a, b) => {
      if (b.entries.length !== a.entries.length) return b.entries.length - a.entries.length;
      return a.name.localeCompare(b.name);
    });
  }, [overviewMachines, q, agentMatchesQuery]);

  const selectedMachineAgents = useMemo(() => {
    if (!selectedMachine) return [];
    const base = showUnavailable
      ? selectedMachine.agents
      : selectedMachine.agents.filter((a) => a.available);
    if (!q) return base;
    if (
      selectedMachine.name.toLowerCase().includes(q) ||
      (selectedMachine.virtualIp || '').toLowerCase().includes(q)
    ) {
      return base;
    }
    return base.filter(agentMatchesQuery);
  }, [selectedMachine, showUnavailable, q, agentMatchesQuery]);

  const mountedChatMachines = useMemo(
    () => allMachines.filter((m) => mountedChatKeys[m.key]),
    [allMachines, mountedChatKeys],
  );

  const renderMachineListItem = (m: AcpMachineTarget) => {
    const active = selectedMachineKey === m.key;
    const isScanning = Boolean(scanningMachines[m.key]);
    const hasOpenChat = Boolean(mountedChatKeys[m.key]);
    const topAgents = m.agents.filter((a) => a.available).slice(0, 3);

    return (
      <div
        key={m.key}
        role="button"
        tabIndex={0}
        onClick={() => {
          setSelectedMachineKey(m.key);
          setMachineViewTab('inventory');
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            setSelectedMachineKey(m.key);
            setMachineViewTab('inventory');
          }
        }}
        className={cn(
          'group relative flex w-full cursor-pointer flex-col gap-1 rounded-lg border px-2.5 py-2 text-left transition-colors',
          active
            ? 'border-primary/45 bg-primary/[0.09] text-foreground'
            : 'border-transparent hover:border-border/70 hover:bg-accent/45',
          !m.online && 'opacity-60',
        )}
      >
        <div className="flex items-center justify-between gap-1.5">
          <div className="flex min-w-0 items-center gap-1.5">
            <AssetPlatformIcon
              platform={m.platform}
              kind={m.kind}
              isPrimaryNode
              className="h-3.5 w-3.5 shrink-0"
              colored
            />
            <span className="truncate text-[12px] font-semibold text-foreground">{m.name}</span>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            {m.online && !isScanning && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  void scanMachine(m);
                }}
                title={`扫描 ${m.name} 的 ACP`}
                className="flex h-4 w-4 items-center justify-center rounded text-muted-foreground opacity-0 transition-opacity hover:bg-accent hover:text-foreground group-hover:opacity-100"
              >
                <RefreshCw className="h-2.5 w-2.5" />
              </button>
            )}
            {m.online && m.availableCount > 0 && !hasOpenChat && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  openChatForAgent(m);
                }}
                title={`直接进入 ${m.name} 在线对话`}
                className="flex h-4 w-4 items-center justify-center rounded text-muted-foreground opacity-0 transition-opacity hover:bg-primary/15 hover:text-primary group-hover:opacity-100"
              >
                <MessageSquare className="h-2.5 w-2.5" />
              </button>
            )}
            {hasOpenChat && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  openChatForAgent(m);
                }}
                className="flex h-4 w-4 items-center justify-center rounded bg-primary/15 text-primary transition-colors hover:bg-primary/25"
                title="点击返回进行中的对话会话"
              >
                <MessageSquare className="h-2.5 w-2.5" />
              </button>
            )}
            {isScanning ? (
              <Loader2 className="h-3 w-3 animate-spin text-primary" />
            ) : (
              <span
                className={cn(
                  'rounded px-1.5 py-0.5 font-mono text-[10px] font-medium tabular-nums',
                  m.availableCount > 0
                    ? 'bg-emerald-500/[0.14] text-emerald-600 dark:text-emerald-400'
                    : 'bg-muted text-muted-foreground',
                )}
              >
                {m.availableCount}
              </span>
            )}
          </div>
        </div>

        <div className="flex items-center gap-1.5 text-[10px] text-muted-foreground">
          <span
            className={cn(
              'h-1.5 w-1.5 shrink-0 rounded-full',
              m.online ? 'bg-emerald-500' : 'bg-muted-foreground/40',
            )}
          />
          <span
            className={cn(
              'shrink-0 rounded px-1 py-0 text-[9.5px] font-medium',
              m.isLocal ? 'bg-primary/15 text-primary' : 'bg-muted/80 text-muted-foreground',
            )}
          >
            {m.hostLabel}
          </span>
          {m.virtualIp && <span className="truncate font-mono">{m.virtualIp}</span>}
        </div>

        {topAgents.length > 0 && (
          <div className="mt-0.5 flex flex-wrap items-center gap-1">
            {topAgents.map((a) => (
              <span
                key={a.id}
                className="rounded bg-background/80 px-1 py-0 font-mono text-[9.5px] text-muted-foreground ring-1 ring-inset ring-border/70"
              >
                {a.id}
              </span>
            ))}
            {m.availableCount > topAgents.length && (
              <span className="font-mono text-[9.5px] text-muted-foreground/80">
                +{m.availableCount - topAgents.length}
              </span>
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-background">
      {/* Mobile Compact Header + Machine Pills (md:hidden) */}
      <div className="flex shrink-0 flex-col border-b border-border/75 bg-sidebar/55 md:hidden">
        <div className="flex items-center justify-between gap-2 px-3 py-2">
          <div className="flex items-center gap-1.5">
            <Radar className="h-3.5 w-3.5 text-primary" />
            <span className="text-xs font-semibold">ACP 管理</span>
            <span className="rounded bg-emerald-500/[0.14] px-1.5 py-0.5 font-mono text-[10px] text-emerald-600 dark:text-emerald-400">
              {fleetStats.totalAvailable} 可用
            </span>
          </div>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 gap-1 px-2 text-[11px]"
            disabled={scanningAll}
            onClick={() => void scanAllMachines()}
          >
            <RefreshCw className={cn('h-3 w-3', scanningAll && 'animate-spin')} />
            <span>扫描全部</span>
          </Button>
        </div>
        <div className="no-scrollbar flex items-center gap-1.5 overflow-x-auto px-2.5 pb-2">
          <button
            type="button"
            onClick={() => setSelectedMachineKey('__all__')}
            className={cn(
              'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-[11px] font-medium transition-colors',
              selectedMachineKey === '__all__'
                ? 'border-primary bg-primary text-primary-foreground'
                : 'border-border/75 bg-background text-muted-foreground',
            )}
          >
            <span>全部 ({fleetStats.totalAvailable})</span>
          </button>
          {allMachines.map((m) => (
            <button
              key={m.key}
              type="button"
              onClick={() => {
                setSelectedMachineKey(m.key);
                setMachineViewTab('inventory');
              }}
              className={cn(
                'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-[11px] font-medium transition-colors',
                selectedMachineKey === m.key
                  ? 'border-primary bg-primary text-primary-foreground'
                  : 'border-border/75 bg-background text-muted-foreground',
                !m.online && 'opacity-60',
              )}
            >
              <span
                className={cn(
                  'h-1.5 w-1.5 rounded-full',
                  m.online ? 'bg-emerald-400' : 'bg-muted-foreground/50',
                )}
              />
              <span className="max-w-[110px] truncate">
                {m.isLocal ? `${m.hostLabel}·${m.name}` : m.name}
              </span>
              <span className="font-mono text-[10px] opacity-85">{m.availableCount}</span>
            </button>
          ))}
        </div>
      </div>

      {/* ── Main Two-Pane Workspace (Zero Redundant Global Bar!) ── */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Left Machine Rail (Desktop) */}
        <aside className="hidden w-[252px] shrink-0 flex-col border-r border-border/80 bg-sidebar/60 md:flex xl:w-[268px]">
          {/* Integrated Rail Header + Search */}
          <div className="shrink-0 space-y-2 border-b border-border/70 p-2.5">
            <div className="flex items-center justify-between gap-1.5 px-0.5">
              <div className="flex items-center gap-1.5">
                <Radar className="h-3.5 w-3.5 text-primary" />
                <span className="text-[12.5px] font-semibold tracking-tight text-foreground">
                  ACP 节点
                </span>
                <span className="rounded bg-emerald-500/[0.14] px-1.5 py-0 font-mono text-[10px] font-medium text-emerald-600 dark:text-emerald-400">
                  {fleetStats.totalAvailable}
                </span>
              </div>
              <button
                type="button"
                disabled={scanningAll}
                onClick={() => void scanAllMachines()}
                title="同时扫描本机和全部在线远端机器的 ACP"
                className="inline-flex h-6 items-center gap-1 rounded-md border border-border/75 bg-background/80 px-2 text-[10.5px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50"
              >
                <RefreshCw className={cn('h-2.5 w-2.5', scanningAll && 'animate-spin')} />
                <span>扫描</span>
              </button>
            </div>

            <div className="relative">
              <Search className="pointer-events-none absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-muted-foreground/70" />
              <Input
                value={searchText}
                onChange={(e) => setSearchText(e.target.value)}
                placeholder="过滤机器 / ACP / 模型…"
                className="h-7 border-border/70 bg-background/70 pl-7 pr-6 text-[11px] shadow-none focus-visible:bg-background"
              />
              {searchText && (
                <button
                  type="button"
                  onClick={() => setSearchText('')}
                  className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                  aria-label="清空搜索"
                >
                  <X className="h-3 w-3" />
                </button>
              )}
            </div>
          </div>

          <div className="min-h-0 flex-1 overflow-y-auto p-2">
            {/* All Machines Overview Entry */}
            <button
              type="button"
              onClick={() => setSelectedMachineKey('__all__')}
              className={cn(
                'mb-2.5 flex w-full items-center justify-between gap-2 rounded-lg border px-2.5 py-2 text-left transition-colors',
                selectedMachineKey === '__all__'
                  ? 'border-primary/45 bg-primary/[0.09] text-foreground'
                  : 'border-transparent text-muted-foreground hover:border-border/70 hover:bg-accent/45 hover:text-foreground',
              )}
            >
              <div className="flex min-w-0 items-center gap-2">
                <Cpu
                  className={cn(
                    'h-4 w-4 shrink-0',
                    selectedMachineKey === '__all__' ? 'text-primary' : 'text-muted-foreground',
                  )}
                />
                <div className="min-w-0">
                  <div className="text-[12px] font-semibold text-foreground">全部机器总览</div>
                  <div className="font-mono text-[10px] text-muted-foreground">
                    {fleetStats.onlineCount}/{fleetStats.totalMachines} 在线 · {fleetStats.totalAvailable} ACP
                  </div>
                </div>
              </div>
              <Badge variant="outline" className="shrink-0 font-mono text-[10px]">
                {fleetStats.totalMachines}
              </Badge>
            </button>

            {/* Local Machine Section */}
            {localMachine && machineMatchesQuery(localMachine) && (
              <div className="mb-2.5 space-y-1">
                <div className="flex items-center justify-between px-2 text-[10.5px] font-medium tracking-wide text-muted-foreground/80">
                  <span>{isLanRemote ? '当前宿主机' : '本机'}</span>
                  <span className="font-mono text-[10px]">
                    {localMachine.availableCount}/{localMachine.totalCount}
                  </span>
                </div>
                {renderMachineListItem(localMachine)}
              </div>
            )}

            {/* Online Remote Machines Section */}
            <div className="space-y-1">
              <div className="flex items-center justify-between px-2 text-[10.5px] font-medium tracking-wide text-muted-foreground/80">
                <span>其他在线机器 ({filteredOnlineRemotes.length})</span>
                <span className="font-mono text-[10px]">{fleetStats.remoteAvail} ACP</span>
              </div>
              {filteredOnlineRemotes.length === 0 ? (
                <div className="rounded-md border border-dashed border-border/75 bg-card/40 px-2.5 py-3 text-center text-[11px] text-muted-foreground">
                  {q ? '无匹配的在线机器' : '暂无其他在线计算节点'}
                </div>
              ) : (
                <div className="space-y-0.5">
                  {filteredOnlineRemotes.map(renderMachineListItem)}
                </div>
              )}
            </div>

            {/* Offline Remote Machines (Collapsible) */}
            {filteredOfflineRemotes.length > 0 && (
              <div className="mt-3 border-t border-border/60 pt-2">
                <button
                  type="button"
                  onClick={() => setOfflineExpanded((v) => !v)}
                  className="flex h-6 w-full items-center gap-1 rounded px-1.5 text-[11px] font-medium text-muted-foreground hover:text-foreground"
                >
                  {offlineExpanded ? (
                    <ChevronDown className="h-3 w-3 shrink-0" />
                  ) : (
                    <ChevronRight className="h-3 w-3 shrink-0" />
                  )}
                  <span>离线机器</span>
                  <span className="ml-auto font-mono text-[10px]">
                    {filteredOfflineRemotes.length}
                  </span>
                </button>
                {offlineExpanded && (
                  <div className="mt-1 space-y-0.5">
                    {filteredOfflineRemotes.map(renderMachineListItem)}
                  </div>
                )}
              </div>
            )}
          </div>
        </aside>

        {/* Right Detail Canvas — Single Unified Top Bar */}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {selectedMachine ? (
            /* Single Crisp Machine Header Bar (48px) */
            <div className="flex min-h-12 shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border/80 bg-chrome/45 px-4 py-2">
              <div className="flex min-w-0 items-center gap-2.5">
                <AssetPlatformIcon
                  platform={selectedMachine.platform}
                  kind={selectedMachine.kind}
                  isPrimaryNode
                  className="h-[18px] w-[18px] shrink-0"
                  colored
                />
                <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                  <h2 className="truncate text-[13.5px] font-semibold tracking-tight text-foreground">
                    {selectedMachine.name}
                  </h2>
                  <Badge
                    variant={selectedMachine.isLocal ? 'default' : 'outline'}
                    className="h-5 px-1.5 text-[10px]"
                  >
                    {selectedMachine.hostLabel}
                  </Badge>
                  <span
                    className={cn(
                      'inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium',
                      selectedMachine.online
                        ? 'bg-emerald-500/[0.12] text-emerald-600 dark:text-emerald-400'
                        : 'bg-muted text-muted-foreground',
                    )}
                  >
                    <span
                      className={cn(
                        'h-1.5 w-1.5 rounded-full',
                        selectedMachine.online ? 'bg-emerald-500' : 'bg-muted-foreground/45',
                      )}
                    />
                    {selectedMachine.online ? '在线' : '离线'}
                  </span>
                  {selectedMachine.virtualIp && (
                    <span className="hidden font-mono text-[11px] text-muted-foreground sm:inline">
                      {selectedMachine.virtualIp}
                    </span>
                  )}
                  {selectedMachine.nodeCode && (
                    <span className="hidden font-mono text-[10.5px] text-muted-foreground/75 xl:inline">
                      · {formatNodeCodeShort(selectedMachine.nodeCode)}
                    </span>
                  )}
                  {selectedMachine.isLocal && localActivePoolCount > 0 && (
                    <button
                      type="button"
                      disabled={releasingLocalPool}
                      onClick={() => void releaseAllLocalProcesses()}
                      className="inline-flex items-center gap-1 rounded-full border border-border/75 bg-background/80 px-2 py-0.5 font-mono text-[10px] text-muted-foreground transition-colors hover:border-destructive/40 hover:bg-destructive/10 hover:text-destructive disabled:opacity-50"
                      title="点击释放所有本机复用 ACP 子进程"
                    >
                      <Power className="h-2.5 w-2.5" />
                      <span>
                        {releasingLocalPool ? '释放中…' : `进程池 ${localActivePoolCount}`}
                      </span>
                    </button>
                  )}
                </div>
              </div>

              <div className="flex shrink-0 items-center gap-1.5">
                <div className="flex items-center gap-0.5 rounded-lg border border-border/75 bg-background/70 p-0.5 text-[11px]">
                  <button
                    type="button"
                    onClick={() => setMachineViewTab('inventory')}
                    className={cn(
                      'inline-flex h-6 items-center gap-1 rounded-md px-2.5 transition-colors',
                      machineViewTab === 'inventory'
                        ? 'bg-accent font-medium text-foreground shadow-sm'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    <Radar className="h-3 w-3" />
                    <span>ACP 清单 ({selectedMachine.availableCount})</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => switchToChatTab(selectedMachine.key)}
                    className={cn(
                      'inline-flex h-6 items-center gap-1 rounded-md px-2.5 transition-colors',
                      machineViewTab === 'chat'
                        ? 'bg-accent font-medium text-foreground shadow-sm'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    <MessageSquare className="h-3 w-3" />
                    <span>在线对话</span>
                  </button>
                </div>

                {selectedMachine.online && machineViewTab === 'inventory' && (
                  <>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-7 gap-1 px-2.5 text-[11px]"
                      disabled={Boolean(scanningMachines[selectedMachine.key])}
                      onClick={() => void scanMachine(selectedMachine)}
                    >
                      <RefreshCw
                        className={cn(
                          'h-3 w-3',
                          scanningMachines[selectedMachine.key] && 'animate-spin',
                        )}
                      />
                      <span>扫描</span>
                    </Button>
                    {selectedMachine.availableCount > 0 && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 gap-1 px-2.5 text-[11px]"
                        disabled={Boolean(scanningMachines[selectedMachine.key])}
                        onClick={() => void probeAllAvailableOnMachine(selectedMachine)}
                        title="并发探测该机器上所有已安装 ACP 的模型与模式"
                      >
                        <Sparkles className="h-3 w-3" />
                        <span className="hidden sm:inline">探测全部</span>
                      </Button>
                    )}
                  </>
                )}
              </div>
            </div>
          ) : (
            /* Single Crisp Overview Header Bar (48px) */
            <div className="flex min-h-12 shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border/80 bg-chrome/45 px-4 py-2">
              <div className="flex min-w-0 items-center gap-2">
                <h2 className="text-[13.5px] font-semibold tracking-tight text-foreground">
                  全网 ACP 总览
                </h2>
                <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/[0.12] px-2 py-0.5 font-mono text-[10.5px] font-medium text-emerald-600 dark:text-emerald-400">
                  {fleetStats.totalAvailable} 可用
                </span>
                <span className="hidden font-mono text-[11px] text-muted-foreground sm:inline">
                  {localMachine ? `本机 ${fleetStats.localAvail} · ` : ''}
                  远端 {fleetStats.remoteAvail} · 在线 {fleetStats.onlineCount}/
                  {fleetStats.totalMachines}
                </span>
              </div>

              <div className="flex shrink-0 items-center gap-1.5">
                <div className="flex items-center gap-0.5 rounded-lg border border-border/75 bg-background/70 p-0.5 text-[11px]">
                  <button
                    type="button"
                    onClick={() => setOverviewGroupMode('machine')}
                    className={cn(
                      'inline-flex h-6 items-center gap-1 rounded-md px-2 transition-colors',
                      overviewGroupMode === 'machine'
                        ? 'bg-accent font-medium text-foreground shadow-sm'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    <Server className="h-3 w-3" />
                    <span>按机器</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setOverviewGroupMode('agent')}
                    className={cn(
                      'inline-flex h-6 items-center gap-1 rounded-md px-2 transition-colors',
                      overviewGroupMode === 'agent'
                        ? 'bg-accent font-medium text-foreground shadow-sm'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    <Layers className="h-3 w-3" />
                    <span>按 ACP ({groupedByAgent.length})</span>
                  </button>
                </div>

                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 gap-1 px-2.5 text-[11px]"
                  disabled={scanningAll}
                  onClick={() => void scanAllMachines()}
                >
                  <RefreshCw className={cn('h-3 w-3', scanningAll && 'animate-spin')} />
                  <span>扫描全部</span>
                </Button>
              </div>
            </div>
          )}

          {/* ═══ FLEET OVERVIEW VIEW (ALL MACHINES) ═══ */}
          {!selectedMachine && (
            <div className="min-h-0 flex-1 overflow-y-auto p-4 sm:p-5">
              <div className="mx-auto max-w-6xl space-y-4">
                {/* Summary KPI Strip */}
                <div className="grid grid-cols-2 gap-2.5 lg:grid-cols-4">
                  <div className="rounded-xl border border-border/75 bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">全网可用 ACP</div>
                    <div className="mt-1 flex items-baseline gap-2">
                      <span className="font-mono text-xl font-bold tabular-nums text-foreground">
                        {fleetStats.totalAvailable}
                      </span>
                      <span className="font-mono text-[10.5px] text-muted-foreground">
                        {localMachine ? `本机 ${fleetStats.localAvail} · ` : ''}
                        远端 {fleetStats.remoteAvail}
                      </span>
                    </div>
                  </div>
                  <div className="rounded-xl border border-border/75 bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">已就绪机器</div>
                    <div className="mt-1 flex items-baseline gap-2">
                      <span className="font-mono text-xl font-bold tabular-nums text-foreground">
                        {fleetStats.machinesWithAcp}
                      </span>
                      <span className="font-mono text-[10.5px] text-muted-foreground">
                        / {fleetStats.onlineCount} 在线节点
                      </span>
                    </div>
                  </div>
                  <div className="rounded-xl border border-border/75 bg-card p-3">
                    <div className="text-[11px] text-muted-foreground">已探测模型数</div>
                    <div className="mt-1 flex items-baseline gap-2">
                      <span className="font-mono text-xl font-bold tabular-nums text-foreground">
                        {fleetStats.probedModels}
                      </span>
                      <span className="text-[10.5px] text-muted-foreground">
                        点击「探测」获取
                      </span>
                    </div>
                  </div>
                  <div className="rounded-xl border border-border/75 bg-card p-3">
                    <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                      <span>{localMachine ? '本机复用进程池' : '接入模式'}</span>
                      {localMachine && localActivePoolCount > 0 && (
                        <button
                          type="button"
                          disabled={releasingLocalPool}
                          onClick={() => void releaseAllLocalProcesses()}
                          className="inline-flex items-center gap-0.5 text-[10px] text-primary hover:underline disabled:opacity-50"
                        >
                          <Power className="h-2.5 w-2.5" />
                          <span>释放</span>
                        </button>
                      )}
                    </div>
                    <div className="mt-1 flex items-baseline gap-2">
                      {localMachine ? (
                        <>
                          <span className="font-mono text-xl font-bold tabular-nums text-foreground">
                            {localActivePoolCount}
                          </span>
                          <span className="text-[10.5px] text-muted-foreground">活跃子进程</span>
                        </>
                      ) : (
                        <span className="text-sm font-semibold text-foreground">
                          控制面远端管理
                        </span>
                      )}
                    </div>
                  </div>
                </div>

                {/* Scope Filter Tabs */}
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-0.5 rounded-lg border border-border/75 bg-sidebar/60 p-0.5 text-[11px]">
                    {(
                      [
                        { id: 'all', label: `全部机器 (${allMachines.length})` },
                        ...(localMachine ? [{ id: 'local', label: '仅看本机' }] : []),
                        { id: 'remote', label: `其他机器 (${remoteMachines.length})` },
                        {
                          id: 'with-acp',
                          label: `有可用 ACP (${allMachines.filter((m) => m.availableCount > 0).length})`,
                        },
                      ] as { id: OverviewScope; label: string }[]
                    ).map((opt) => (
                      <button
                        key={opt.id}
                        type="button"
                        onClick={() => setOverviewScope(opt.id)}
                        className={cn(
                          'rounded-md px-2.5 py-1 transition-colors',
                          overviewScope === opt.id
                            ? 'bg-background font-medium text-foreground shadow-sm'
                            : 'text-muted-foreground hover:text-foreground',
                        )}
                      >
                        {opt.label}
                      </button>
                    ))}
                  </div>

                  {onOpenSkillPanel && localMachine && (
                    <button
                      type="button"
                      onClick={onOpenSkillPanel}
                      className="text-[11px] text-primary hover:underline"
                    >
                      安装本机 MoraLink Skill →
                    </button>
                  )}
                </div>

                {/* Fleet Content: Grouped by Machine OR Grouped by ACP */}
                {overviewGroupMode === 'agent' ? (
                  groupedByAgent.length === 0 ? (
                    <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-border/80 bg-card/50 px-6 py-12 text-center">
                      <Layers className="mb-2.5 h-8 w-8 text-muted-foreground/45" />
                      <div className="text-sm font-medium text-foreground">
                        {q ? '没有匹配的 ACP Agent' : '当前在线机器暂无已安装的 ACP'}
                      </div>
                      <p className="mt-1 max-w-md text-xs text-muted-foreground">
                        点击右上角「扫描全部」刷新各机器目录，或切换回「按机器」查看全部节点状态。
                      </p>
                    </div>
                  ) : (
                    <div className="space-y-3">
                      {groupedByAgent.map((group) => (
                        <div
                          key={group.id}
                          className="overflow-hidden rounded-xl border border-border/80 bg-card"
                        >
                          <div className="flex items-center justify-between gap-2 border-b border-border/70 bg-sidebar/45 px-3.5 py-2">
                            <div className="flex items-center gap-2">
                              <span className="h-2 w-2 rounded-full bg-emerald-500" />
                              <span className="text-[13px] font-semibold text-foreground">
                                {group.name}
                              </span>
                              <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground">
                                {group.id}
                              </code>
                            </div>
                            <Badge variant="outline" className="font-mono text-[10px]">
                              分布在 {group.entries.length} 台机器
                            </Badge>
                          </div>

                          <div className="divide-y divide-border/60">
                            {group.entries.map(({ machine, agent }) => {
                              const probing = Boolean(probingKeys[`${machine.key}:${agent.id}`]);
                              return (
                                <div
                                  key={`${group.id}:${machine.key}`}
                                  className="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2.5 text-xs hover:bg-accent/25"
                                >
                                  <div className="flex min-w-0 flex-1 items-center gap-2.5">
                                    <AssetPlatformIcon
                                      platform={machine.platform}
                                      kind={machine.kind}
                                      isPrimaryNode
                                      className="h-4 w-4 shrink-0"
                                      colored
                                    />
                                    <div className="min-w-0 flex-1">
                                      <div className="flex flex-wrap items-center gap-1.5">
                                        <button
                                          type="button"
                                          onClick={() => {
                                            setSelectedMachineKey(machine.key);
                                            setMachineViewTab('inventory');
                                          }}
                                          className="font-semibold text-foreground hover:text-primary"
                                        >
                                          {machine.name}
                                        </button>
                                        <Badge
                                          variant={machine.isLocal ? 'default' : 'outline'}
                                          className="h-4 px-1 text-[9.5px]"
                                        >
                                          {machine.hostLabel}
                                        </Badge>
                                        {machine.virtualIp && (
                                          <span className="font-mono text-[10.5px] text-muted-foreground">
                                            {machine.virtualIp}
                                          </span>
                                        )}
                                        <span className="rounded bg-muted px-1.5 py-0 font-mono text-[9.5px] text-muted-foreground">
                                          {transportLabel(agent.transport)}
                                        </span>
                                        {agent.models && agent.models.length > 0 && (
                                          <span className="font-mono text-[10px] text-emerald-600 dark:text-emerald-400">
                                            {agent.models.length} 模型
                                          </span>
                                        )}
                                      </div>
                                      {agent.binary_path && (
                                        <div
                                          className="mt-0.5 truncate font-mono text-[10px] text-muted-foreground/85"
                                          title={agent.binary_path}
                                        >
                                          {agent.binary_path}
                                        </div>
                                      )}
                                    </div>
                                  </div>

                                  <div className="flex shrink-0 items-center gap-1.5">
                                    <Button
                                      type="button"
                                      size="sm"
                                      variant="outline"
                                      className="h-6 gap-1 px-2 text-[10.5px]"
                                      disabled={probing}
                                      onClick={() =>
                                        void scanMachine(machine, {
                                          probe: true,
                                          agentId: agent.id,
                                        })
                                      }
                                    >
                                      {probing ? (
                                        <Loader2 className="h-2.5 w-2.5 animate-spin" />
                                      ) : (
                                        <Sparkles className="h-2.5 w-2.5" />
                                      )}
                                      <span>探测</span>
                                    </Button>
                                    <Button
                                      type="button"
                                      size="sm"
                                      className="h-6 gap-1 px-2 text-[10.5px]"
                                      onClick={() => openChatForAgent(machine, agent.id)}
                                    >
                                      <MessageSquare className="h-2.5 w-2.5" />
                                      <span>对话</span>
                                    </Button>
                                  </div>
                                </div>
                              );
                            })}
                          </div>
                        </div>
                      ))}
                    </div>
                  )
                ) : overviewMachines.length === 0 ? (
                  <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-border/80 bg-card/50 px-6 py-12 text-center">
                    <Server className="mb-2.5 h-8 w-8 text-muted-foreground/45" />
                    <div className="text-sm font-medium text-foreground">
                      {q ? '没有匹配的机器或 ACP' : '暂无可展示的机器'}
                    </div>
                    <p className="mt-1 max-w-md text-xs text-muted-foreground">
                      {q
                        ? '请尝试清除左侧搜索词或切换筛选范围。'
                        : '将其他电脑或服务器接入 MoraLink 后，它们会自动上报本机安装的 Claude Code / Codex / Gemini CLI 以及自定义 ACP Agent。'}
                    </p>
                  </div>
                ) : (
                  <div className="space-y-3">
                    {overviewMachines.map((machine) => {
                      const availAgents = machine.agents.filter(
                        (a) =>
                          a.available &&
                          (!q ||
                            machine.name.toLowerCase().includes(q) ||
                            (machine.virtualIp || '').toLowerCase().includes(q) ||
                            agentMatchesQuery(a)),
                      );
                      const isScanning = Boolean(scanningMachines[machine.key]);

                      return (
                        <div
                          key={machine.key}
                          className={cn(
                            'overflow-hidden rounded-xl border border-border/80 bg-card transition-colors',
                            !machine.online && 'opacity-75',
                          )}
                        >
                          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/70 bg-sidebar/45 px-3.5 py-2.5">
                            <div className="flex min-w-0 items-center gap-2.5">
                              <AssetPlatformIcon
                                platform={machine.platform}
                                kind={machine.kind}
                                isPrimaryNode
                                className="h-4 w-4 shrink-0"
                                colored
                              />
                              <button
                                type="button"
                                onClick={() => {
                                  setSelectedMachineKey(machine.key);
                                  setMachineViewTab('inventory');
                                }}
                                className="truncate text-[13px] font-semibold text-foreground hover:text-primary"
                              >
                                {machine.name}
                              </button>
                              <Badge
                                variant={machine.isLocal ? 'default' : 'outline'}
                                className="h-5 px-1.5 text-[10px]"
                              >
                                {machine.hostLabel}
                              </Badge>
                              <PlatformBadge
                                platform={machine.platform}
                                kind={machine.kind}
                                isPrimaryNode
                                compact
                              />
                              <span
                                className={cn(
                                  'inline-flex items-center gap-1 text-[11px]',
                                  machine.online
                                    ? 'text-emerald-600 dark:text-emerald-400'
                                    : 'text-muted-foreground',
                                )}
                              >
                                <span
                                  className={cn(
                                    'h-1.5 w-1.5 rounded-full',
                                    machine.online ? 'bg-emerald-500' : 'bg-muted-foreground/40',
                                  )}
                                />
                                {machine.online ? '在线' : '离线'}
                              </span>
                              {machine.virtualIp && (
                                <span className="hidden font-mono text-[11px] text-muted-foreground sm:inline">
                                  {machine.virtualIp}
                                </span>
                              )}
                            </div>

                            <div className="flex shrink-0 items-center gap-1.5">
                              <span className="font-mono text-[11px] text-muted-foreground">
                                可用{' '}
                                <strong className="text-foreground">{machine.availableCount}</strong>
                                {machine.totalCount > 0 ? `/${machine.totalCount}` : ''}
                              </span>
                              {machine.online && (
                                <Button
                                  type="button"
                                  size="sm"
                                  variant="outline"
                                  className="h-6 gap-1 px-2 text-[11px]"
                                  disabled={isScanning}
                                  onClick={() => void scanMachine(machine)}
                                >
                                  <RefreshCw
                                    className={cn('h-3 w-3', isScanning && 'animate-spin')}
                                  />
                                  <span>扫描</span>
                                </Button>
                              )}
                              <Button
                                type="button"
                                size="sm"
                                variant="ghost"
                                className="h-6 gap-1 px-2 text-[11px] text-primary hover:bg-primary/10 hover:text-primary"
                                onClick={() => {
                                  setSelectedMachineKey(machine.key);
                                  setMachineViewTab('inventory');
                                }}
                              >
                                <span>详情</span>
                                <ChevronRight className="h-3 w-3" />
                              </Button>
                            </div>
                          </div>

                          <div className="p-3">
                            {machine.lastError && (
                              <div className="mb-2.5 flex items-center gap-1.5 rounded-md border border-destructive/35 bg-destructive/10 px-2.5 py-1.5 text-[11px] text-destructive">
                                <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                                <span className="truncate">{machine.lastError}</span>
                              </div>
                            )}

                            {!machine.online ? (
                              <div className="flex items-center gap-2 text-xs text-muted-foreground">
                                <WifiOff className="h-3.5 w-3.5" />
                                <span>节点当前离线，上线后将自动同步其本机安装的 ACP 清单。</span>
                              </div>
                            ) : availAgents.length === 0 ? (
                              <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                                <span>
                                  {machine.totalCount > 0
                                    ? `已扫描 ${machine.totalCount} 项内置/注册表目录，暂未检测到已安装的 ACP CLI。`
                                    : '尚未收到该节点的 ACP 目录（请确认远端节点已更新至支持 ACP 的 astmora-node 并点击「扫描」）。'}
                                </span>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setSelectedMachineKey(machine.key);
                                    setShowUnavailable(true);
                                    setMachineViewTab('inventory');
                                  }}
                                  className="text-[11px] text-primary hover:underline"
                                >
                                  查看全部目录 →
                                </button>
                              </div>
                            ) : (
                              <div className="grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
                                {availAgents.map((agent) => {
                                  const probing = Boolean(
                                    probingKeys[`${machine.key}:${agent.id}`],
                                  );
                                  return (
                                    <div
                                      key={agent.id}
                                      className="flex flex-col justify-between gap-2 rounded-lg border border-border/75 bg-background/70 p-2.5 transition-colors hover:border-border"
                                    >
                                      <div className="space-y-1">
                                        <div className="flex items-center justify-between gap-1.5">
                                          <div className="flex min-w-0 items-center gap-1.5">
                                            <span className="h-2 w-2 shrink-0 rounded-full bg-emerald-500" />
                                            <span className="truncate text-xs font-semibold text-foreground">
                                              {agent.name}
                                            </span>
                                            <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                                              {agent.id}
                                            </span>
                                          </div>
                                          <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 font-mono text-[9.5px] text-muted-foreground">
                                            {transportLabel(agent.transport)}
                                          </span>
                                        </div>

                                        {agent.binary_path && (
                                          <div
                                            className="truncate font-mono text-[10px] text-muted-foreground/85"
                                            title={agent.binary_path}
                                          >
                                            {agent.binary_path}
                                          </div>
                                        )}

                                        {agent.models && agent.models.length > 0 && (
                                          <div className="flex flex-wrap items-center gap-1 pt-0.5">
                                            {agent.models.slice(0, 3).map((m) => (
                                              <span
                                                key={m.id}
                                                className="max-w-[130px] truncate rounded border border-border/65 bg-card px-1 py-0 font-mono text-[9.5px] text-muted-foreground"
                                              >
                                                {m.name}
                                              </span>
                                            ))}
                                            {agent.models.length > 3 && (
                                              <span className="font-mono text-[9.5px] text-muted-foreground">
                                                +{agent.models.length - 3}
                                              </span>
                                            )}
                                          </div>
                                        )}
                                      </div>

                                      <div className="flex items-center justify-between gap-1.5 border-t border-border/50 pt-1.5">
                                        <span className="text-[10px] text-muted-foreground">
                                          {sourceLabel(agent.source)}
                                          {agent.models && agent.models.length > 0
                                            ? ` · ${agent.models.length} 模型`
                                            : ''}
                                        </span>
                                        <div className="flex items-center gap-1">
                                          <button
                                            type="button"
                                            disabled={probing}
                                            onClick={() =>
                                              void scanMachine(machine, {
                                                probe: true,
                                                agentId: agent.id,
                                              })
                                            }
                                            className="inline-flex h-5 items-center gap-1 rounded border border-border/75 bg-card px-1.5 text-[10px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50"
                                            title="探测该 ACP 支持的模型与模式"
                                          >
                                            {probing ? (
                                              <Loader2 className="h-2.5 w-2.5 animate-spin" />
                                            ) : (
                                              <Sparkles className="h-2.5 w-2.5" />
                                            )}
                                            <span>探测</span>
                                          </button>
                                          <button
                                            type="button"
                                            onClick={() => openChatForAgent(machine, agent.id)}
                                            className="inline-flex h-5 items-center gap-1 rounded border border-primary/40 bg-primary/[0.11] px-1.5 text-[10px] font-medium text-primary transition-colors hover:bg-primary/20"
                                            title={`向 ${machine.name} 的 ${agent.name} 发起对话测试`}
                                          >
                                            <MessageSquare className="h-2.5 w-2.5" />
                                            <span>对话</span>
                                          </button>
                                        </div>
                                      </div>
                                    </div>
                                  );
                                })}
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </div>
          )}

          {/* ═══ SINGLE MACHINE INVENTORY VIEW ═══ */}
          {selectedMachine && machineViewTab === 'inventory' && (
            <div className="min-h-0 flex-1 overflow-y-auto p-4 sm:p-5">
              <div className="mx-auto max-w-5xl space-y-3.5">
                {selectedMachine.lastError && (
                  <div className="flex items-start gap-2 rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
                    <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
                    <div>
                      <div className="font-medium">远端 ACP 查询返回错误</div>
                      <div className="mt-0.5 text-[11.5px] opacity-90">
                        {selectedMachine.lastError}
                      </div>
                    </div>
                  </div>
                )}

                <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                  <div className="flex flex-wrap items-center gap-2 text-muted-foreground">
                    <span>
                      显示{' '}
                      <strong className="font-mono text-foreground">
                        {selectedMachineAgents.length}
                      </strong>{' '}
                      项
                      {!showUnavailable &&
                        selectedMachine.totalCount > selectedMachine.availableCount && (
                          <span>
                            （已隐藏 {selectedMachine.totalCount - selectedMachine.availableCount}{' '}
                            个未安装项）
                          </span>
                        )}
                    </span>
                    {selectedMachine.scannedAt && selectedMachine.scannedAt > 0 ? (
                      <span className="font-mono text-[10.5px] text-muted-foreground/75">
                        · 上次扫描 {formatTimeShort(selectedMachine.scannedAt)}
                      </span>
                    ) : null}
                  </div>
                  <button
                    type="button"
                    onClick={() => setShowUnavailable((v) => !v)}
                    className="text-[11.5px] font-medium text-primary hover:underline"
                  >
                    {showUnavailable ? '仅看已安装' : '显示未安装目录'}
                  </button>
                </div>

                {!selectedMachine.online ? (
                  <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-border/80 bg-card/50 px-6 py-12 text-center">
                    <WifiOff className="mb-2.5 h-8 w-8 text-muted-foreground/45" />
                    <div className="text-sm font-medium text-foreground">
                      {selectedMachine.name} 当前离线
                    </div>
                    <p className="mt-1 max-w-md text-xs text-muted-foreground">
                      节点重新上线后会自动上报其安装的 ACP Agent 目录，届时可直接扫描、探测模型并发起对话。
                    </p>
                  </div>
                ) : selectedMachineAgents.length === 0 ? (
                  <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-border/80 bg-card/50 px-6 py-12 text-center">
                    <Laptop className="mb-2.5 h-8 w-8 text-muted-foreground/45" />
                    <div className="text-sm font-medium text-foreground">
                      {q
                        ? '没有匹配的 ACP Agent'
                        : `${selectedMachine.name} 暂未检出已安装的 ACP Agent`}
                    </div>
                    <p className="mt-1 max-w-md text-xs text-muted-foreground">
                      {selectedMachine.isLocal
                        ? '可安装支持 ACP 的 CLI（如 claude / codex / gemini，或配置 ~/.config/moralink/acp-agents.json）后点击右上角「扫描」。'
                        : '请确认该机器已安装支持的 ACP CLI 或已配置 ~/.config/moralink/acp-agents.json，然后点击右上角「扫描」。'}
                    </p>
                  </div>
                ) : (
                  <div className="grid gap-3 lg:grid-cols-2">
                    {selectedMachineAgents.map((agent) => {
                      const probing = Boolean(probingKeys[`${selectedMachine.key}:${agent.id}`]);
                      const copyKey = `bin:${selectedMachine.key}:${agent.id}`;
                      return (
                        <div
                          key={agent.id}
                          className={cn(
                            'flex flex-col justify-between gap-3 rounded-xl border bg-card p-3.5 transition-colors',
                            agent.available
                              ? 'border-border/80 hover:border-border'
                              : 'border-border/50 opacity-60',
                          )}
                        >
                          <div className="space-y-2.5">
                            <div className="flex items-start justify-between gap-2">
                              <div className="min-w-0">
                                <div className="flex flex-wrap items-center gap-1.5">
                                  <span
                                    className={cn(
                                      'h-2 w-2 shrink-0 rounded-full',
                                      agent.available
                                        ? 'bg-emerald-500 shadow-[0_0_6px_rgba(16,185,129,0.55)]'
                                        : 'bg-muted-foreground/40',
                                    )}
                                  />
                                  <span className="truncate text-[13.5px] font-semibold text-foreground">
                                    {agent.name}
                                  </span>
                                  <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground">
                                    {agent.id}
                                  </code>
                                  {agent.probed && (
                                    <Badge variant="success" className="h-4 px-1.5 text-[9.5px]">
                                      已探测
                                    </Badge>
                                  )}
                                </div>
                                <div className="mt-1.5 flex flex-wrap items-center gap-1 text-[10.5px]">
                                  <span className="rounded bg-muted px-1.5 py-0.5 font-mono text-muted-foreground">
                                    {transportLabel(agent.transport)}
                                  </span>
                                  <span className="rounded bg-muted/65 px-1.5 py-0.5 text-muted-foreground">
                                    {sourceLabel(agent.source)}
                                  </span>
                                </div>
                              </div>

                              {!agent.available && (
                                <Badge variant="secondary" className="shrink-0 text-[10px]">
                                  未安装
                                </Badge>
                              )}
                            </div>

                            <div className="space-y-1 rounded-md border border-border/60 bg-background/60 p-2 font-mono text-[10.5px]">
                              {agent.binary_path ? (
                                <div className="flex items-center justify-between gap-1.5">
                                  <span
                                    className="min-w-0 flex-1 truncate text-foreground/90"
                                    title={agent.binary_path}
                                  >
                                    {agent.binary_path}
                                  </span>
                                  <button
                                    type="button"
                                    onClick={() => void copyText(copyKey, agent.binary_path!)}
                                    className="shrink-0 rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                                    title="复制可执行文件路径"
                                  >
                                    {copiedId === copyKey ? (
                                      <Check className="h-3 w-3 text-emerald-500" />
                                    ) : (
                                      <Copy className="h-3 w-3" />
                                    )}
                                  </button>
                                </div>
                              ) : (
                                <div className="text-muted-foreground">未在环境中发现二进制</div>
                              )}
                              {agent.command_preview && (
                                <div
                                  className="flex items-center gap-1 truncate text-[10px] text-muted-foreground"
                                  title={agent.command_preview}
                                >
                                  <Terminal className="h-2.5 w-2.5 shrink-0" />
                                  <span className="truncate">{agent.command_preview}</span>
                                </div>
                              )}
                            </div>

                            {agent.modes && agent.modes.length > 0 && (
                              <div className="space-y-1">
                                <div className="text-[10.5px] font-medium text-muted-foreground">
                                  执行模式 ({agent.modes.length})
                                </div>
                                <div className="flex flex-wrap gap-1">
                                  {agent.modes.map((mode) => {
                                    const isCur = agent.current_mode === mode.id;
                                    return (
                                      <span
                                        key={mode.id}
                                        className={cn(
                                          'rounded border px-1.5 py-0.5 text-[10px]',
                                          isCur
                                            ? 'border-primary/45 bg-primary/[0.12] font-medium text-primary'
                                            : 'border-border/70 bg-muted/40 text-muted-foreground',
                                        )}
                                      >
                                        {mode.name}
                                      </span>
                                    );
                                  })}
                                </div>
                              </div>
                            )}

                            {agent.available && (
                              <div className="space-y-1">
                                <div className="text-[10.5px] font-medium text-muted-foreground">
                                  可用模型{' '}
                                  {agent.models && agent.models.length > 0
                                    ? `(${agent.models.length})`
                                    : ''}
                                </div>
                                {agent.models && agent.models.length > 0 ? (
                                  <AgentModelsPreview
                                    models={agent.models}
                                    currentModel={agent.current_model}
                                  />
                                ) : (
                                  <div className="text-[11px] text-muted-foreground/80">
                                    {agent.probed
                                      ? '握手成功，使用 Agent 默认模型配置'
                                      : '尚未探测，点击下方「探测能力」获取模型列表'}
                                  </div>
                                )}
                              </div>
                            )}
                          </div>

                          {agent.available && (
                            <div className="flex items-center justify-end gap-1.5 border-t border-border/60 pt-2.5">
                              <Button
                                type="button"
                                size="sm"
                                variant="outline"
                                className="h-7 gap-1 px-2.5 text-[11px]"
                                disabled={probing}
                                onClick={() =>
                                  void scanMachine(selectedMachine, {
                                    probe: true,
                                    agentId: agent.id,
                                  })
                                }
                              >
                                {probing ? (
                                  <Loader2 className="h-3 w-3 animate-spin" />
                                ) : (
                                  <Sparkles className="h-3 w-3" />
                                )}
                                <span>探测能力</span>
                              </Button>
                              <Button
                                type="button"
                                size="sm"
                                className="h-7 gap-1 px-2.5 text-[11px]"
                                onClick={() => openChatForAgent(selectedMachine, agent.id)}
                              >
                                <MessageSquare className="h-3 w-3" />
                                <span>发起对话</span>
                              </Button>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}

                <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/65 bg-sidebar/45 px-3.5 py-2.5 text-[11px] leading-relaxed text-muted-foreground">
                  {selectedMachine.isLocal ? (
                    <div>
                      自动扫描 PATH、<code className="font-mono">~/.local/bin</code>、Zed 注册表、
                      <code className="font-mono">*-acp</code> 与{' '}
                      <code className="font-mono">~/.config/moralink/acp-agents.json</code>
                      ；扫描结果将同步上报至控制面供其他机器查看。
                    </div>
                  ) : (
                    <div className="flex items-center gap-1.5">
                      <Shield className="h-3.5 w-3.5 shrink-0 text-primary" />
                      <span>
                        远端 ACP 受双锁主权策略保护：目录扫描与能力探测需{' '}
                        <code className="font-mono">Observe</code> 权限，在线对话执行需{' '}
                        <code className="font-mono">Exec</code> 权限。
                      </span>
                    </div>
                  )}
                  {selectedMachine.isLocal && onOpenSkillPanel && (
                    <button
                      type="button"
                      onClick={onOpenSkillPanel}
                      className="shrink-0 font-medium text-primary hover:underline"
                    >
                      安装 MoraLink Skill →
                    </button>
                  )}
                </div>
              </div>
            </div>
          )}

          {/* ═══ KEEP-ALIVE CHAT PANES ═══ */}
          {mountedChatMachines.map((chatMachine) => {
            const visible =
              selectedMachine?.key === chatMachine.key && machineViewTab === 'chat';
            return (
              <div
                key={`acp-chat:${chatMachine.key}`}
                className={visible ? 'min-h-0 flex-1 overflow-hidden' : 'hidden'}
              >
                <AcpChatPane
                  machine={chatMachine}
                  initialAgentId={chatTargetByMachine[chatMachine.key] ?? null}
                  localDefaultCwd={localDefaultCwd}
                  localSessions={localSessions}
                  onLocalSessionsChange={setLocalSessions}
                  onLocalPoolCountChange={
                    chatMachine.isLocal ? setLocalActivePoolCount : undefined
                  }
                  onMachineAgentsUpdated={handleMachineAgentsUpdated}
                  onSingleAgentUpdated={handleSingleAgentUpdated}
                  onProbeAgent={(m, aid) => scanMachine(m, { probe: true, agentId: aid })}
                  probingKeys={probingKeys}
                  localAuthHeaders={localAuthHeaders}
                  controlAuthHeaders={controlAuthHeaders}
                  localToken={localToken}
                  accessKey={accessKey}
                  isLanRemote={isLanRemote}
                  isLocalMobileMode={isLocalMobileMode}
                  assets={assets}
                  onNotify={onNotify}
                />
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
