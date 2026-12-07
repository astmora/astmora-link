import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Boxes,
  Check,
  CheckSquare,
  ChevronDown,
  ChevronRight,
  Cloud,
  Copy,
  Database,
  ExternalLink,
  FolderInput,
  FolderKanban,
  FolderPlus,
  FolderTree,
  Globe,
  Hash,
  KeyRound,
  Laptop,
  Layers,
  LayoutGrid,
  List,
  Monitor,
  MonitorPlay,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Plus,
  Radar,
  RefreshCw,
  Search,
  Smartphone,
  Tablet,
  Tag,
  Terminal,
  Trash2,
  Upload,
  X,
  Zap,
} from 'lucide-react';
import {
  AssetPlatformIcon,
  LinuxLogo,
  PlatformBadge,
  WindowsLogo,
  getPlatformMeta,
} from '../PlatformIcons';
import { LatencyChip, type LatencyReading } from '../LatencyChip';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import {
  remoteProfile,
  type AudioMode,
  type StreamAssetTarget,
  type VirtualDisplayMode,
} from '../../lib/consoleHelpers';
import {
  assetBelongsToGroup,
  getGroupColorStyle,
  groupsApi,
  isAssetInDefaultGroup,
  isSystemPersonalMeshGroup,
  isUserGroup,
  type AssetGroupSummary,
} from '../../lib/groupsApi';
import { assetsApi } from '../../lib/assetsApi';
import {
  assetHasTag,
  collectAllTags,
  getTagColorStyle,
  mergeTags,
  parseTagInput,
  removeTagFromList,
} from '../../lib/tagsHelper';
import { AssetStreamParamsCard } from '../app/AssetStreamParamsCard';
import type { StreamPreferencesState } from '../app/useStreamPreferences';
import { cn } from '../../lib/utils';
import {
  AssetGroupChipsEditor,
  DeleteGroupDialog,
  GroupEditorDialog,
} from './AssetGroupDialogs';
import { AssetTagChipsEditor, QuickTagDialog } from './AssetTagChipsEditor';
import { AssetContextMenu, type ContextMenuEntry } from './AssetContextMenu';
import { AssetEditDialog, DeleteAssetDialog } from './AssetEditDialog';
import {
  ASSET_DRAG_MIME,
  AssetGroupCompactBar,
  AssetGroupRail,
} from './AssetGroupRail';
import type {
  DesktopAssetSummary,
  DesktopLocalNodeStatus,
  DesktopServerHealth,
  DesktopSystemViewId,
} from './types';

export type KindFilterId = 'all' | 'windows' | 'linux' | 'ssh' | 'tablet' | 'phone' | 'db' | 'other';

interface DesktopAssetsWorkspaceProps {
  assets: DesktopAssetSummary[];
  visibleAssets: DesktopAssetSummary[];
  groups: AssetGroupSummary[];
  groupFilter: string;
  onGroupFilterChange: (next: string) => void;
  onRefreshGroupsAndAssets: () => Promise<void> | void;
  kindFilter: KindFilterId;
  onKindFilterChange: (f: KindFilterId) => void;
  health: DesktopServerHealth | null;
  effectiveServerUrl: string;
  accessKey: string;
  isDesktopUnified: boolean;
  isServerConsole?: boolean;
  serverConsoleUrl?: string;
  /** Token of this machine's node; its `/api/local/latency` is where the readings come from. */
  localToken: string;
  localNodeStatus: DesktopLocalNodeStatus | null;
  desktopJoinName: string;
  onDesktopJoinNameChange: (v: string) => void;
  desktopJoinKey: string;
  onDesktopJoinKeyChange: (v: string) => void;
  desktopNodeBusy: boolean;
  onDesktopUnifiedJoin: () => void;
  onDesktopNodeControl: (payload: {
    action: 'start' | 'stop' | 'set_inbound' | 'set_autostart' | 'unjoin';
    inbound_mode?: string;
    enabled?: boolean;
  }) => void;
  virtualDisplayMode: VirtualDisplayMode;
  onVirtualDisplayModeChange: (m: VirtualDisplayMode) => void;
  virtualDisplays: number;
  onVirtualDisplaysChange: (n: number) => void;
  autoResolution: boolean;
  onAutoResolutionChange: (v: boolean) => void;
  streamAudioMode: AudioMode;
  onStreamAudioModeChange: (m: AudioMode) => void;
  streamPrefs: StreamPreferencesState;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  preferWebControl: boolean;
  hasNativeStream: boolean;
  hasNativeRdp: boolean;
  launchingNativeId: string | null;
  copiedId: string | null;
  isLanRemote?: boolean;
  isLanHostAsset?: (a: DesktopAssetSummary) => boolean;
  isSelfLoopAsset: (a: DesktopAssetSummary) => boolean;
  hasBuiltinStream: (a: DesktopAssetSummary) => boolean;
  isAndroidPhoneAsset: (a: DesktopAssetSummary) => boolean;
  supportsRdp: (a: DesktopAssetSummary) => boolean;
  supportsSshWorkbench: (a: DesktopAssetSummary) => boolean;
  assetEndpointSummary: (a: DesktopAssetSummary) => string;
  formatNodeCode: (code?: string) => string;
  buildStreamTarget: (a: DesktopAssetSummary) => StreamAssetTarget;
  onOpenAssetTab: (a: DesktopAssetSummary) => void;
  onOpenAssetOps: (
    a: DesktopAssetSummary,
    pane: 'ssh' | 'mysql' | 'redis' | 'docker' | 's3' | 'elasticsearch',
  ) => void;
  onOpenAssetControl: (a: DesktopAssetSummary) => void;
  onOpenWebStream: (a: DesktopAssetSummary) => void;
  onOpenSmartWebControl: (a: DesktopAssetSummary) => void;
  onLaunchNativeRemote: (a: DesktopAssetSummary, mode: 'moralink' | 'rdp') => void;
  onOpenRdpModal: (a: DesktopAssetSummary) => void;
  onOpenAndroidApps: (a: DesktopAssetSummary) => void;
  onOpenQuickAdd: (kind: string, port: string) => void;
  onOpenSshImport: () => void;
  onOpenSystemTab: (id: DesktopSystemViewId) => void;
  onOpenServerConsole?: (opts?: {
    tab?: DesktopSystemViewId;
    action?: 'add_asset' | 'ssh_import';
  }) => void;
  onOpenAssetAcp?: (a: DesktopAssetSummary) => void;
  onCopyText: (id: string, value: string) => void;
  inspectorOpen?: boolean;
  onToggleInspector?: () => void;
  active?: boolean;
}

const QUICK_ADD_ITEMS: { kind: string; label: string; port: string }[] = [
  { kind: 'ssh', label: 'SSH 主机', port: '22' },
  { kind: 'mysql', label: 'MySQL 数据库', port: '3306' },
  { kind: 'postgres', label: 'PostgreSQL', port: '5432' },
  { kind: 'sqlite', label: 'SQLite 数据库', port: '' },
  { kind: 'redis', label: 'Redis 缓存', port: '6379' },
  { kind: 'docker', label: 'Docker 引擎', port: '2375' },
  { kind: 's3', label: 'S3 对象存储', port: '9000' },
  { kind: 'elasticsearch', label: 'Elasticsearch', port: '9200' },
  { kind: 'http', label: 'HTTP / Web 服务', port: '80' },
  { kind: 'iot', label: 'IoT / MQTT 设备', port: '1883' },
];

const isSqlAssetKind = (kind?: string) =>
  kind === 'mysql' || kind === 'postgres' || kind === 'sqlite';

export function DesktopAssetsWorkspace({
  assets,
  visibleAssets,
  groups,
  groupFilter,
  onGroupFilterChange,
  onRefreshGroupsAndAssets,
  kindFilter,
  onKindFilterChange,
  health,
  effectiveServerUrl,
  accessKey,
  isDesktopUnified,
  isServerConsole = false,
  serverConsoleUrl,
  localToken,
  localNodeStatus,
  desktopJoinName,
  onDesktopJoinNameChange,
  desktopJoinKey,
  onDesktopJoinKeyChange,
  desktopNodeBusy,
  onDesktopUnifiedJoin,
  onDesktopNodeControl,
  virtualDisplayMode,
  onVirtualDisplayModeChange,
  virtualDisplays,
  onVirtualDisplaysChange,
  autoResolution,
  onAutoResolutionChange,
  streamAudioMode,
  onStreamAudioModeChange,
  streamPrefs,
  onNotify,
  preferWebControl,
  hasNativeStream,
  hasNativeRdp,
  launchingNativeId,
  copiedId,
  isLanRemote,
  isLanHostAsset,
  isSelfLoopAsset,
  hasBuiltinStream,
  isAndroidPhoneAsset,
  supportsRdp,
  supportsSshWorkbench,
  assetEndpointSummary,
  formatNodeCode,
  onOpenAssetTab,
  onOpenAssetOps,
  onOpenAssetControl,
  onOpenWebStream,
  onOpenSmartWebControl,
  onLaunchNativeRemote,
  onOpenRdpModal,
  onOpenAndroidApps,
  onOpenQuickAdd,
  onOpenSshImport,
  onOpenSystemTab,
  onOpenServerConsole,
  onOpenAssetAcp,
  onCopyText,
  inspectorOpen: inspectorOpenProp,
  onToggleInspector,
  active = true,
}: DesktopAssetsWorkspaceProps) {
  const [viewLayout, setViewLayout] = useState<'list' | 'grid'>(() => {
    try {
      return localStorage.getItem('moralink.assetsView') === 'grid' ? 'grid' : 'list';
    } catch {
      return 'list';
    }
  });
  const [internalInspectorOpen, setInternalInspectorOpen] = useState<boolean>(() => {
    try {
      return localStorage.getItem('moralink.inspectorOpen') !== '0';
    } catch {
      return true;
    }
  });
  const inspectorOpen = inspectorOpenProp ?? internalInspectorOpen;
  const [groupRailOpen, setGroupRailOpen] = useState<boolean>(() => {
    try {
      return localStorage.getItem('moralink.groupRailOpen') === '1';
    } catch {
      return false;
    }
  });
  const [groupedView, setGroupedView] = useState<boolean>(() => {
    try {
      return localStorage.getItem('moralink.assetsGrouped') === '1';
    } catch {
      return false;
    }
  });
  const [collapsedSections, setCollapsedSections] = useState<Record<string, boolean>>(() => {
    try {
      const raw = localStorage.getItem('moralink.collapsedGroupSections');
      return raw ? (JSON.parse(raw) as Record<string, boolean>) : {};
    } catch {
      return {};
    }
  });
  const [groupEditorOpen, setGroupEditorOpen] = useState(false);
  const [editingGroup, setEditingGroup] = useState<AssetGroupSummary | null>(null);
  const [createGroupSeedAssetIds, setCreateGroupSeedAssetIds] = useState<string[]>([]);
  const [deletingGroup, setDeletingGroup] = useState<AssetGroupSummary | null>(null);
  const [editingAsset, setEditingAsset] = useState<DesktopAssetSummary | null>(null);
  const [deletingAsset, setDeletingAsset] = useState<DesktopAssetSummary | null>(null);
  const [contextMenu, setContextMenu] = useState<
    | { kind: 'asset'; x: number; y: number; asset: DesktopAssetSummary; batchIds: string[] }
    | { kind: 'group'; x: number; y: number; group: AssetGroupSummary }
    | { kind: 'workspace'; x: number; y: number }
    | null
  >(null);
  const [batchMode, setBatchMode] = useState(false);
  const [checkedIds, setCheckedIds] = useState<string[]>([]);
  const [batchMenuMode, setBatchMenuMode] = useState<
    'add' | 'remove' | 'tag-add' | 'tag-remove' | null
  >(null);
  const [batchTagInput, setBatchTagInput] = useState('');
  const [batchBusy, setBatchBusy] = useState(false);
  const [tagFilter, setTagFilter] = useState<string | null>(null);
  const [quickTagTargetIds, setQuickTagTargetIds] = useState<string[] | null>(null);
  const batchMenuRef = useRef<HTMLDivElement>(null);
  const dndInFlightRef = useRef(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [searchText, setSearchText] = useState('');
  const [latency, setLatency] = useState<Record<string, LatencyReading>>({});
  const groupWriteReadOnly = health?.domain_id === 'lan.local' || Boolean(isLanRemote);

  useEffect(() => {
    if (groupWriteReadOnly && batchMode) {
      setBatchMode(false);
      setCheckedIds([]);
      setBatchMenuMode(null);
    }
  }, [groupWriteReadOnly, batchMode]);

  // Latency is measured by this machine's node, and only while something keeps asking for it.
  useEffect(() => {
    if (!isDesktopUnified || !localToken || !active) return;
    let cancelled = false;
    const load = async () => {
      if (document.hidden) return;
      try {
        const res = await fetch('/api/local/latency', {
          headers: { Authorization: `Bearer ${localToken}` },
          cache: 'no-store',
        });
        if (!res.ok) return;
        const data = await res.json();
        if (!cancelled && data?.ok) setLatency(data.peers || {});
      } catch {
        // The node restarts now and then; the next poll picks up where this one left off.
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), 3000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [isDesktopUnified, localToken, active]);
  const [addMenuOpen, setAddMenuOpen] = useState(false);
  const addMenuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!addMenuOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (addMenuRef.current && !addMenuRef.current.contains(e.target as Node)) {
        setAddMenuOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setAddMenuOpen(false);
    };
    document.addEventListener('mousedown', onDocClick);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [addMenuOpen]);

  useEffect(() => {
    if (!batchMenuMode) return;
    const onDocClick = (e: MouseEvent) => {
      if (batchMenuRef.current && !batchMenuRef.current.contains(e.target as Node)) {
        setBatchMenuMode(null);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setBatchMenuMode(null);
    };
    document.addEventListener('mousedown', onDocClick);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [batchMenuMode]);

  const userGroups = useMemo(() => groups.filter(isUserGroup), [groups]);
  const allTags = useMemo(() => collectAllTags(assets), [assets]);

  useEffect(() => {
    if (
      tagFilter &&
      assets.length > 0 &&
      !allTags.some((item) => item.tag.toLowerCase() === tagFilter.toLowerCase())
    ) {
      setTagFilter(null);
    }
  }, [tagFilter, allTags, assets.length]);

  const activeGroupObj = useMemo(
    () =>
      groupFilter !== 'all' && groupFilter !== 'ungrouped'
        ? userGroups.find((g) => g.id === groupFilter) ?? null
        : null,
    [userGroups, groupFilter],
  );

  // If the selected group was deleted externally, fall back cleanly to 'all'.
  useEffect(() => {
    if (
      groupFilter !== 'all' &&
      groupFilter !== 'ungrouped' &&
      groups.length > 0 &&
      !userGroups.some((g) => g.id === groupFilter)
    ) {
      onGroupFilterChange('all');
    }
  }, [groupFilter, groups.length, userGroups, onGroupFilterChange]);

  const groupsByAssetId = useMemo(() => {
    const map = new Map<string, AssetGroupSummary[]>();
    const groupByName = new Map(groups.map((g) => [g.name.toLowerCase(), g]));
    for (const a of assets) {
      const list: AssetGroupSummary[] = [];
      const seen = new Set<string>();
      for (const g of groups) {
        if ((g.asset_ids || []).includes(a.id)) {
          list.push(g);
          seen.add(g.id);
        }
      }
      for (const gName of a.groups || []) {
        const g = groupByName.get(gName.toLowerCase());
        if (g && !seen.has(g.id)) {
          list.push(g);
          seen.add(g.id);
        }
      }
      map.set(a.id, list);
    }
    return map;
  }, [assets, groups]);

  const assetMatchesGroup = (a: DesktopAssetSummary, grp: AssetGroupSummary) =>
    assetBelongsToGroup(a, grp);

  const groupFilteredAssets = useMemo(() => {
    let base = visibleAssets;
    if (groupFilter === 'ungrouped') {
      base = base.filter((a) => isAssetInDefaultGroup(a, groups));
    } else if (groupFilter !== 'all') {
      const target = groups.find((g) => g.id === groupFilter);
      if (target) {
        base = base.filter((a) => assetMatchesGroup(a, target));
      }
    }
    if (tagFilter) {
      base = base.filter((a) => assetHasTag(a, tagFilter));
    }
    return base;
  }, [visibleAssets, groupFilter, groups, tagFilter]);

  const q = searchText.trim().toLowerCase();
  const displayAssets = useMemo(
    () =>
      q
        ? groupFilteredAssets.filter(
            (a) =>
              a.name.toLowerCase().includes(q) ||
              (a.alias || '').toLowerCase().includes(q) ||
              (a.virtual_ip || '').toLowerCase().includes(q) ||
              (a.target_host || '').toLowerCase().includes(q) ||
              (a.host_platform || '').toLowerCase().includes(q) ||
              a.kind.toLowerCase().includes(q) ||
              (a.tags || []).some((t) => t.toLowerCase().includes(q)) ||
              (a.groups || []).some((gn) => gn.toLowerCase().includes(q)) ||
              ('默认分组'.includes(q) && isAssetInDefaultGroup(a, groups)),
          )
        : groupFilteredAssets,
    [groupFilteredAssets, groups, q],
  );

  // Prune batch selection whenever displayAssets changes so off-filter or deleted IDs are never acted on.
  useEffect(() => {
    const visibleSet = new Set(displayAssets.map((a) => a.id));
    setCheckedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => visibleSet.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [displayAssets]);

  const groupedSections = useMemo(() => {
    if (!groupedView || groupFilter !== 'all') return null;
    const sections: {
      key: string;
      group: AssetGroupSummary | null;
      title: string;
      items: DesktopAssetSummary[];
    }[] = [];
    for (const grp of userGroups) {
      const items = displayAssets.filter((a) => assetMatchesGroup(a, grp));
      if (items.length > 0 || (!q && kindFilter === 'all')) {
        sections.push({ key: grp.id, group: grp, title: grp.name, items });
      }
    }
    const defaultItems = displayAssets.filter((a) => isAssetInDefaultGroup(a, groups));
    if (defaultItems.length > 0 || sections.length === 0) {
      sections.push({
        key: '__default__',
        group: null,
        title: '默认分组',
        items: defaultItems,
      });
    }
    return sections;
  }, [groupedView, groupFilter, groups, userGroups, displayAssets, q, kindFilter]);

  const selectedAsset =
    (selectedId ? assets.find((a) => a.id === selectedId) : null) ||
    displayAssets[0] ||
    null;

  const toggleLayout = (next: 'list' | 'grid') => {
    setViewLayout(next);
    try {
      localStorage.setItem('moralink.assetsView', next);
    } catch {
      /* ignore */
    }
  };

  const toggleGroupRail = () => {
    setGroupRailOpen((v) => {
      const next = !v;
      try {
        localStorage.setItem('moralink.groupRailOpen', next ? '1' : '0');
      } catch {
        /* ignore */
      }
      return next;
    });
  };

  const toggleGroupedView = () => {
    if (groupedView && groupFilter !== 'all') {
      onGroupFilterChange('all');
      return;
    }
    setGroupedView((v) => {
      const next = !v;
      if (next && groupFilter !== 'all') onGroupFilterChange('all');
      try {
        localStorage.setItem('moralink.assetsGrouped', next ? '1' : '0');
      } catch {
        /* ignore */
      }
      return next;
    });
  };

  const toggleSectionCollapsed = (key: string) => {
    setCollapsedSections((prev) => {
      const next = { ...prev, [key]: !prev[key] };
      try {
        localStorage.setItem('moralink.collapsedGroupSections', JSON.stringify(next));
      } catch {
        /* ignore */
      }
      return next;
    });
  };

  const toggleCheckedId = (id: string) => {
    setCheckedIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  };

  const handleOpenCreateGroup = () => {
    setEditingGroup(null);
    setCreateGroupSeedAssetIds([]);
    setGroupEditorOpen(true);
  };

  const handleOpenCreateGroupWithAssets = (seedAssetIds: string[]) => {
    setEditingGroup(null);
    setCreateGroupSeedAssetIds([...seedAssetIds]);
    setGroupEditorOpen(true);
  };

  const handleOpenEditGroup = (grp: AssetGroupSummary) => {
    setEditingGroup(grp);
    setCreateGroupSeedAssetIds([]);
    setGroupEditorOpen(true);
  };

  const handleDropAssetsToGroup = async (groupId: string, assetIds: string[]) => {
    if (groupWriteReadOnly || dndInFlightRef.current) return;
    const grp = groups.find((g) => g.id === groupId);
    if (!grp || assetIds.length === 0) return;
    dndInFlightRef.current = true;
    try {
      await groupsApi.attachAssets(accessKey, groupId, assetIds);
      onNotify?.(
        assetIds.length === 1
          ? `已将资产加入分组「${grp.name}」`
          : `已将 ${assetIds.length} 个资产加入分组「${grp.name}」`,
      );
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      try {
        await onRefreshGroupsAndAssets();
      } finally {
        dndInFlightRef.current = false;
      }
    }
  };

  /** Removes assets from all user-created groups (keeping internal system `personal-mesh` intact). */
  const handleMoveAssetsToDefaultGroup = async (assetIds: string[]): Promise<boolean> => {
    if (groupWriteReadOnly || assetIds.length === 0) return false;
    let detached = 0;
    let mutated = false;
    let succeeded = false;
    try {
      for (const aid of assetIds) {
        const asset = assets.find((a) => a.id === aid);
        if (!asset) continue;
        for (const grp of userGroups) {
          if (assetBelongsToGroup(asset, grp)) {
            mutated = true;
            await groupsApi.detachAsset(accessKey, grp.id, aid);
            detached += 1;
          }
        }
      }
      if (detached === 0) {
        onNotify?.('所选资产已在「默认分组」中');
      } else {
        onNotify?.(
          assetIds.length === 1
            ? '已移回「默认分组」'
            : `已将 ${assetIds.length} 个资产移回「默认分组」`,
        );
      }
      succeeded = true;
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      if (mutated) {
        await onRefreshGroupsAndAssets();
      }
    }
    return succeeded;
  };

  const handleDropAssetsToDefaultGroup = async (assetIds: string[]) => {
    if (groupWriteReadOnly || dndInFlightRef.current) return;
    dndInFlightRef.current = true;
    try {
      await handleMoveAssetsToDefaultGroup(assetIds);
    } finally {
      dndInFlightRef.current = false;
    }
  };

  const handleAddTagsToAssets = async (assetIds: string[], tagsToAdd: string[]): Promise<boolean> => {
    if (groupWriteReadOnly || assetIds.length === 0 || tagsToAdd.length === 0) return false;
    let updated = 0;
    try {
      for (const aid of assetIds) {
        const asset = assets.find((a) => a.id === aid);
        if (!asset) continue;
        const prev = asset.tags || [];
        const next = mergeTags(prev, tagsToAdd);
        if (next.length === prev.length) continue;
        await assetsApi.update(accessKey, aid, { tags: next });
        updated += 1;
      }
      if (updated === 0) {
        onNotify?.('所选资产已包含该标签');
      } else {
        const label = tagsToAdd.map((t) => `#${t}`).join(' ');
        onNotify?.(
          updated === 1
            ? `已添加标签 ${label}`
            : `已为 ${updated} 项资产添加标签 ${label}`,
        );
      }
      if (updated > 0) {
        await onRefreshGroupsAndAssets();
      }
      return true;
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
      return false;
    }
  };

  const handleRemoveTagFromAssets = async (assetIds: string[], tag: string): Promise<boolean> => {
    if (groupWriteReadOnly || assetIds.length === 0) return false;
    let updated = 0;
    try {
      for (const aid of assetIds) {
        const asset = assets.find((a) => a.id === aid);
        if (!asset || !assetHasTag(asset, tag)) continue;
        const next = removeTagFromList(asset.tags, tag);
        await assetsApi.update(accessKey, aid, { tags: next });
        updated += 1;
      }
      if (updated === 0) {
        onNotify?.(`所选资产均不包含标签 #${tag}`);
      } else {
        onNotify?.(
          updated === 1
            ? `已移除标签 #${tag}`
            : `已从 ${updated} 项资产移除标签 #${tag}`,
        );
      }
      if (updated > 0) {
        await onRefreshGroupsAndAssets();
      }
      return true;
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
      return false;
    }
  };

  const handleDropAssetsToTag = async (tag: string, assetIds: string[]) => {
    if (groupWriteReadOnly || dndInFlightRef.current) return;
    dndInFlightRef.current = true;
    try {
      await handleAddTagsToAssets(assetIds, [tag]);
    } finally {
      dndInFlightRef.current = false;
    }
  };

  const handleContextToggleTag = async (
    assetIds: string[],
    tag: string,
    allAlreadyHave: boolean,
  ) => {
    if (allAlreadyHave) {
      await handleRemoveTagFromAssets(assetIds, tag);
    } else {
      await handleAddTagsToAssets(assetIds, [tag]);
    }
  };

  const getCheckedAssetsWithTag = (tag: string): string[] =>
    checkedIds.filter((aid) => {
      const a = assets.find((x) => x.id === aid);
      return Boolean(a && assetHasTag(a, tag));
    });

  const getCheckedMembersInGroup = (grp: AssetGroupSummary): string[] =>
    checkedIds.filter((aid) => {
      const a = assets.find((x) => x.id === aid);
      return a ? assetBelongsToGroup(a, grp) : (grp.asset_ids || []).includes(aid);
    });

  const handleBatchAssignGroup = async (grp: AssetGroupSummary, mode: 'add' | 'remove') => {
    if (groupWriteReadOnly || checkedIds.length === 0) return;
    const targetIds = mode === 'remove' ? getCheckedMembersInGroup(grp) : checkedIds;
    if (targetIds.length === 0) {
      onNotify?.(`所选资产均不在分组「${grp.name}」中`);
      setBatchMenuMode(null);
      return;
    }
    setBatchBusy(true);
    setBatchMenuMode(null);
    let mutated = false;
    try {
      if (mode === 'add') {
        mutated = true;
        await groupsApi.attachAssets(accessKey, grp.id, targetIds);
        onNotify?.(`已将 ${targetIds.length} 个资产加入分组「${grp.name}」`);
      } else {
        for (const aid of targetIds) {
          mutated = true;
          await groupsApi.detachAsset(accessKey, grp.id, aid);
        }
        onNotify?.(`已将 ${targetIds.length} 个资产移出分组「${grp.name}」`);
      }
      setCheckedIds([]);
      setBatchMode(false);
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      if (mutated) {
        await onRefreshGroupsAndAssets();
      }
      setBatchBusy(false);
    }
  };

  const handleRowDragStart = (e: React.DragEvent, asset: DesktopAssetSummary) => {
    const ids =
      batchMode && checkedIds.includes(asset.id) && checkedIds.length > 0
        ? checkedIds
        : [asset.id];
    e.dataTransfer.setData(ASSET_DRAG_MIME, JSON.stringify(ids));
    e.dataTransfer.effectAllowed = 'copy';
  };

  const handleContextToggleGroupMembership = async (
    assetIds: string[],
    grp: AssetGroupSummary,
    allAlreadyIn: boolean,
  ) => {
    if (groupWriteReadOnly || assetIds.length === 0) return;
    let mutated = false;
    try {
      if (allAlreadyIn) {
        for (const aid of assetIds) {
          mutated = true;
          await groupsApi.detachAsset(accessKey, grp.id, aid);
        }
        onNotify?.(
          assetIds.length === 1
            ? `已从分组「${grp.name}」移出`
            : `已将 ${assetIds.length} 项资产移出分组「${grp.name}」`,
        );
      } else {
        const missing = assetIds.filter((aid) => {
          const a = assets.find((x) => x.id === aid);
          return a ? !assetBelongsToGroup(a, grp) : !(grp.asset_ids || []).includes(aid);
        });
        const toAttach = missing.length > 0 ? missing : assetIds;
        mutated = true;
        await groupsApi.attachAssets(accessKey, grp.id, toAttach);
        onNotify?.(
          assetIds.length === 1
            ? `已加入分组「${grp.name}」`
            : `已将 ${toAttach.length} 项资产加入分组「${grp.name}」`,
        );
      }
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      if (mutated) {
        await onRefreshGroupsAndAssets();
      }
    }
  };

  const openAssetContextMenu = (e: React.MouseEvent, asset: DesktopAssetSummary) => {
    e.preventDefault();
    e.stopPropagation();
    const inBatch = batchMode && checkedIds.includes(asset.id) && checkedIds.length > 1;
    if (!batchMode) {
      setSelectedId(asset.id);
    }
    setContextMenu({
      kind: 'asset',
      x: e.clientX,
      y: e.clientY,
      asset,
      batchIds: inBatch ? [...checkedIds] : [asset.id],
    });
  };

  const openGroupContextMenu = (e: React.MouseEvent, grp: AssetGroupSummary) => {
    e.preventDefault();
    e.stopPropagation();
    setContextMenu({ kind: 'group', x: e.clientX, y: e.clientY, group: grp });
  };

  const openWorkspaceContextMenu = (e: React.MouseEvent) => {
    e.preventDefault();
    setContextMenu({ kind: 'workspace', x: e.clientX, y: e.clientY });
  };

  const toggleInspector = () => {
    if (onToggleInspector) {
      onToggleInspector();
      return;
    }
    setInternalInspectorOpen((v) => {
      const next = !v;
      try {
        localStorage.setItem('moralink.inspectorOpen', next ? '1' : '0');
      } catch {
        /* ignore */
      }
      return next;
    });
  };

  const canLaunchNativeRemote = (a: DesktopAssetSummary) =>
    !preferWebControl && !isSelfLoopAsset(a) && (hasNativeStream || (hasNativeRdp && supportsRdp(a)));

  const isHeadlessServerAsset = (a: DesktopAssetSummary) =>
    a.is_primary_node &&
    a.kind === 'server' &&
    !hasBuiltinStream(a) &&
    supportsSshWorkbench(a);

  const selectedIsHeadlessServer = selectedAsset ? isHeadlessServerAsset(selectedAsset) : false;

  const handlePrimaryConnect = (a: DesktopAssetSummary) => {
    if (!a.online) {
      onOpenAssetTab(a);
      return;
    }
    if (isSqlAssetKind(a.kind)) {
      onOpenAssetOps(a, 'mysql');
      return;
    }
    if (a.kind === 'redis') {
      onOpenAssetOps(a, 'redis');
      return;
    }
    if (a.kind === 'docker') {
      onOpenAssetOps(a, 'docker');
      return;
    }
    if (a.kind === 's3') {
      onOpenAssetOps(a, 's3');
      return;
    }
    if (a.kind === 'elasticsearch') {
      onOpenAssetOps(a, 'elasticsearch');
      return;
    }
    if (a.kind === 'ssh' || isHeadlessServerAsset(a)) {
      onOpenAssetOps(a, 'ssh');
      return;
    }
    if (remoteProfile(a)) {
      if (isServerConsole || isSelfLoopAsset(a)) {
        onOpenAssetTab(a);
        return;
      }
      if (canLaunchNativeRemote(a)) {
        onLaunchNativeRemote(a, hasNativeStream ? 'moralink' : 'rdp');
      } else {
        onOpenSmartWebControl(a);
      }
      return;
    }
    onOpenAssetTab(a);
  };

  const renderPrimaryRowAction = (a: DesktopAssetSummary) => {
    if (!a.online) {
      return null;
    }
    if (isSqlAssetKind(a.kind)) {
      return (
        <button
          type="button"
          aria-label={`打开 ${a.name} 数据库工作台`}
          data-testid={`assets-connect-sql-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenAssetOps(a, 'mysql');
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-sky-500/35 bg-sky-500/[0.12] px-2 text-[11px] font-medium text-sky-600 transition-colors hover:bg-sky-500/20 dark:text-sky-400"
        >
          <Database className="h-3 w-3" />
          SQL
        </button>
      );
    }
    if (a.kind === 'redis') {
      return (
        <button
          type="button"
          aria-label={`打开 ${a.name} Redis 工作台`}
          data-testid={`assets-connect-redis-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenAssetOps(a, 'redis');
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-rose-500/35 bg-rose-500/[0.12] px-2 text-[11px] font-medium text-rose-600 transition-colors hover:bg-rose-500/20 dark:text-rose-400"
        >
          <Database className="h-3 w-3" />
          Redis
        </button>
      );
    }
    if (a.kind === 'docker') {
      return (
        <button
          type="button"
          aria-label={`打开 ${a.name} Docker 工作台`}
          data-testid={`assets-connect-docker-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenAssetOps(a, 'docker');
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-blue-500/35 bg-blue-500/[0.12] px-2 text-[11px] font-medium text-blue-600 transition-colors hover:bg-blue-500/20 dark:text-blue-400"
        >
          <Layers className="h-3 w-3" />
          Docker
        </button>
      );
    }
    if (a.kind === 's3') {
      return (
        <button
          type="button"
          aria-label={`打开 ${a.name} S3 工作台`}
          data-testid={`assets-connect-s3-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenAssetOps(a, 's3');
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-amber-500/35 bg-amber-500/[0.12] px-2 text-[11px] font-medium text-amber-600 transition-colors hover:bg-amber-500/20 dark:text-amber-400"
        >
          <Cloud className="h-3 w-3" />
          S3
        </button>
      );
    }
    if (a.kind === 'elasticsearch') {
      return (
        <button
          type="button"
          aria-label={`打开 ${a.name} Elasticsearch 工作台`}
          data-testid={`assets-connect-es-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenAssetOps(a, 'elasticsearch');
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-teal-500/35 bg-teal-500/[0.12] px-2 text-[11px] font-medium text-teal-600 transition-colors hover:bg-teal-500/20 dark:text-teal-400"
        >
          <Search className="h-3 w-3" />
          ES
        </button>
      );
    }
    if (a.kind === 'ssh' || isHeadlessServerAsset(a)) {
      return (
        <button
          type="button"
          aria-label={`打开 ${a.name} SSH 终端`}
          data-testid={`assets-connect-ssh-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenAssetOps(a, 'ssh');
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/[0.12] px-2 text-[11px] font-medium text-emerald-600 transition-colors hover:bg-emerald-500/20 dark:text-emerald-400"
        >
          <Terminal className="h-3 w-3" />
          SSH
        </button>
      );
    }
    if (remoteProfile(a)) {
      if (isServerConsole) {
        return (
          <button
            type="button"
            aria-label={`查看 ${a.name} 详情`}
            data-testid={`assets-view-${a.id}`}
            onClick={(e) => {
              e.stopPropagation();
              onOpenAssetTab(a);
            }}
            className="inline-flex h-6 items-center gap-1 rounded border border-border px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
          >
            详情
          </button>
        );
      }
      if (isSelfLoopAsset(a)) {
        return (
          <span
            className="px-1 text-[10.5px] text-muted-foreground/65"
            title="为防本机控制本机陷入死循环，已禁用自控；请从其他电脑/局域网浏览器控制本机"
          >
            禁自控
          </span>
        );
      }
      if (canLaunchNativeRemote(a)) {
        return (
          <button
            type="button"
            aria-label={`对 ${a.name} ${hasNativeStream ? '启动原生串流远程桌面' : '启动原生 RDP'}`}
            data-testid={`assets-connect-remote-${a.id}`}
            disabled={launchingNativeId !== null}
            onClick={(e) => {
              e.stopPropagation();
              onLaunchNativeRemote(a, hasNativeStream ? 'moralink' : 'rdp');
            }}
            className="inline-flex h-6 items-center gap-1 rounded border border-primary/40 bg-primary/[0.12] px-2 text-[11px] font-medium text-primary transition-colors hover:bg-primary/20 disabled:opacity-50"
          >
            <MonitorPlay className="h-3 w-3" />
            {hasNativeStream ? '原生串流' : '原生 RDP'}
          </button>
        );
      }
      return (
        <button
          type="button"
          aria-label={`对 ${a.name} ${hasBuiltinStream(a) ? '打开 Web 串流' : '打开 Web 远控'}`}
          data-testid={`assets-connect-web-${a.id}`}
          onClick={(e) => {
            e.stopPropagation();
            onOpenSmartWebControl(a);
          }}
          className="inline-flex h-6 items-center gap-1 rounded border border-primary/40 bg-primary/[0.12] px-2 text-[11px] font-medium text-primary transition-colors hover:bg-primary/20"
        >
          <MonitorPlay className="h-3 w-3" />
          {hasBuiltinStream(a) ? 'Web 串流' : 'Web 远控'}
        </button>
      );
    }
    return (
      <button
        type="button"
        aria-label={`查看 ${a.name} 详情`}
        data-testid={`assets-view-${a.id}`}
        onClick={(e) => {
          e.stopPropagation();
          onOpenAssetTab(a);
        }}
        className="inline-flex h-6 items-center gap-1 rounded border border-border px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
      >
        查看
      </button>
    );
  };

  const renderGroupPills = (a: DesktopAssetSummary, maxCount = 2) => {
    const assetGrps = (groupsByAssetId.get(a.id) || []).filter(isUserGroup);
    if (assetGrps.length === 0) return null;
    const shown = assetGrps.slice(0, maxCount);
    const extra = assetGrps.length - shown.length;
    return (
      <span className="inline-flex flex-wrap items-center gap-1">
        {shown.map((grp) => {
          const style = getGroupColorStyle(grp.color);
          return (
            <button
              key={grp.id}
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onGroupFilterChange(grp.id);
              }}
              title={`点击筛选「${grp.name}」分组`}
              className={cn(
                'inline-flex max-w-[96px] items-center gap-1 rounded border px-1.5 py-0 text-[9.5px] font-medium leading-[15px] transition-opacity hover:opacity-85',
                style.badge,
              )}
            >
              <span className={cn('h-1.5 w-1.5 shrink-0 rounded-full', style.dot)} />
              <span className="truncate">{grp.name}</span>
            </button>
          );
        })}
        {extra > 0 && (
          <span
            className="rounded border border-border/70 bg-muted/60 px-1 py-0 font-mono text-[9.5px] leading-[15px] text-muted-foreground"
            title={assetGrps.map((g) => g.name).join('、')}
          >
            +{extra}
          </span>
        )}
      </span>
    );
  };

  const renderTagPills = (a: DesktopAssetSummary, maxCount = 2) => {
    const list = (a.tags || []).map((t) => t.trim()).filter(Boolean);
    if (list.length === 0) return null;
    const shown = list.slice(0, maxCount);
    const extra = list.length - shown.length;
    return (
      <span className="inline-flex flex-wrap items-center gap-1">
        {shown.map((tag) => {
          const style = getTagColorStyle(tag);
          const isActive =
            Boolean(tagFilter) && tagFilter!.toLowerCase() === tag.toLowerCase();
          return (
            <button
              key={tag}
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                setTagFilter(isActive ? null : tag);
              }}
              title={isActive ? `取消筛选 #${tag}` : `点击筛选 #${tag} 标签`}
              className={cn(
                'inline-flex max-w-[88px] items-center gap-0.5 rounded border px-1.5 py-0 text-[9.5px] font-medium leading-[15px] transition-opacity hover:opacity-85',
                isActive ? style.activeBadge : style.badge,
              )}
            >
              <Hash className="h-2 w-2 shrink-0 opacity-75" />
              <span className="truncate">{tag}</span>
            </button>
          );
        })}
        {extra > 0 && (
          <span
            className="rounded border border-border/70 bg-muted/60 px-1 py-0 font-mono text-[9.5px] leading-[15px] text-muted-foreground"
            title={list.map((t) => `#${t}`).join(' ')}
          >
            +{extra}
          </span>
        )}
      </span>
    );
  };

  const renderAssetTableRow = (a: DesktopAssetSummary, keyPrefix = '') => {
    const isSelected = selectedAsset?.id === a.id;
    const isChecked = checkedIds.includes(a.id);
    const meta = getPlatformMeta(a.host_platform, a.kind, a.is_primary_node);
    const headlessServer = isHeadlessServerAsset(a);
    const secondaryBtnClass = cn(
      'inline-flex h-6 items-center rounded border border-border/70 bg-background/60 px-1.5 font-mono text-[10.5px] text-muted-foreground transition-all hover:border-border hover:bg-accent hover:text-foreground',
      isSelected ? 'opacity-95' : 'opacity-55 group-hover:opacity-100',
    );
    return (
      <tr
        key={`${keyPrefix}${a.id}`}
        draggable={!groupWriteReadOnly}
        onDragStart={groupWriteReadOnly ? undefined : (e) => handleRowDragStart(e, a)}
        onContextMenu={(e) => openAssetContextMenu(e, a)}
        onClick={() => {
          if (batchMode) {
            toggleCheckedId(a.id);
          } else {
            setSelectedId(a.id);
          }
        }}
        onDoubleClick={() => {
          if (!batchMode) handlePrimaryConnect(a);
        }}
        className={cn(
          'group cursor-default transition-colors',
          batchMode && isChecked
            ? 'bg-primary/[0.10] text-foreground'
            : isSelected
              ? 'bg-accent/85 text-foreground'
              : 'hover:bg-accent/40',
        )}
      >
        {batchMode && (
          <td
            className={cn(
              'w-8 py-2 pl-3 pr-1',
              isSelected && 'shadow-[inset_2px_0_0_0_oklch(var(--primary))]',
            )}
            onClick={(e) => {
              e.stopPropagation();
              toggleCheckedId(a.id);
            }}
          >
            <input
              type="checkbox"
              checked={isChecked}
              onChange={() => toggleCheckedId(a.id)}
              onClick={(e) => e.stopPropagation()}
              className="h-3.5 w-3.5 rounded border-border accent-primary"
            />
          </td>
        )}
        <td
          className={cn(
            'min-w-0 py-2 pr-2',
            batchMode
              ? 'pl-1'
              : cn('pl-3', isSelected && 'shadow-[inset_2px_0_0_0_oklch(var(--primary))]'),
          )}
        >
          <div className="flex min-w-0 items-center gap-2.5">
            <span
              className={cn(
                'flex h-7 w-7 shrink-0 items-center justify-center rounded-lg',
                meta.avatarClass,
              )}
            >
              <AssetPlatformIcon
                platform={a.host_platform}
                kind={a.kind}
                isPrimaryNode={a.is_primary_node}
                className="h-4 w-4"
                colored={false}
              />
            </span>
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="truncate font-medium text-foreground">{a.name}</span>
                {isSelfLoopAsset(a) && (
                  <span className="shrink-0 rounded bg-primary/15 px-1.5 py-0.5 text-[9.5px] font-medium text-primary">
                    本机
                  </span>
                )}
                {isLanRemote && !isSelfLoopAsset(a) && isLanHostAsset?.(a) && (
                  <span className="shrink-0 rounded bg-emerald-500/[0.14] px-1.5 py-0.5 text-[9.5px] font-medium text-emerald-600 dark:text-emerald-400">
                    宿主机
                  </span>
                )}
                {hasBuiltinStream(a) && (
                  <span className="shrink-0 rounded bg-emerald-500/[0.12] px-1.5 py-0.5 font-mono text-[9.5px] font-medium text-emerald-600 dark:text-emerald-400">
                    实时远控
                  </span>
                )}
                {!groupedSections && renderGroupPills(a, 2)}
                {renderTagPills(a, 2)}
              </div>
              <div className="truncate text-[11px] text-muted-foreground">
                {meta.label}
                <span
                  className={cn(
                    'font-mono',
                    inspectorOpen ? 'hidden lg:inline 2xl:hidden' : 'hidden',
                  )}
                >
                  {a.virtual_ip || a.target_host ? ` · ${a.virtual_ip || a.target_host}` : ''}
                </span>
                {a.alias ? ` · ${a.alias}` : ''}
              </div>
            </div>
          </div>
        </td>

        <td className="w-[76px] whitespace-nowrap px-1.5 py-2">
          <span
            className={cn(
              'inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[10.5px] font-medium',
              a.online
                ? 'bg-emerald-500/[0.12] text-emerald-600 dark:text-emerald-400'
                : 'bg-muted text-muted-foreground',
            )}
          >
            <span
              className={cn(
                'h-1.5 w-1.5 rounded-full',
                a.online ? 'bg-emerald-500' : 'bg-muted-foreground/50',
              )}
            />
            {a.online ? '在线' : '离线'}
          </span>
        </td>

        <td className="w-24 whitespace-nowrap px-1.5 py-2">
          {isSelfLoopAsset(a) ? (
            <span className="font-mono text-[11px] text-muted-foreground/60" title="本机设备">
              —
            </span>
          ) : a.online && a.host_node_id ? (
            <LatencyChip reading={latency[a.host_node_id]} showPath />
          ) : (
            <span className="text-[11px] text-muted-foreground/60">—</span>
          )}
        </td>

        <td
          className={cn(
            'w-[216px] truncate whitespace-nowrap px-2 py-2 font-mono text-[11.5px] tabular-nums text-muted-foreground',
            inspectorOpen ? 'hidden 2xl:table-cell' : 'hidden md:table-cell',
          )}
        >
          {assetEndpointSummary(a)}
        </td>

        <td className="w-[204px] whitespace-nowrap py-2 pl-2 pr-3 text-right">
          <div className="inline-flex items-center justify-end gap-1">
            {renderPrimaryRowAction(a)}
            {a.online && headlessServer && !isServerConsole && !isSelfLoopAsset(a) && (
              <button
                type="button"
                aria-label={`对 ${a.name} ${
                  canLaunchNativeRemote(a)
                    ? hasNativeStream
                      ? '启动原生串流远程桌面'
                      : '启动原生 RDP'
                    : hasBuiltinStream(a)
                      ? '打开 Web 串流远程桌面'
                      : '打开 Web 远控'
                }`}
                data-testid={`assets-remote-${a.id}`}
                title={
                  canLaunchNativeRemote(a)
                    ? hasNativeStream
                      ? '原生串流远程桌面'
                      : '启动原生 RDP'
                    : hasBuiltinStream(a)
                      ? 'Web 串流远程桌面'
                      : 'Web 远控'
                }
                disabled={canLaunchNativeRemote(a) && launchingNativeId !== null}
                onClick={(e) => {
                  e.stopPropagation();
                  if (canLaunchNativeRemote(a)) {
                    onLaunchNativeRemote(a, hasNativeStream ? 'moralink' : 'rdp');
                  } else {
                    onOpenSmartWebControl(a);
                  }
                }}
                className={cn(secondaryBtnClass, 'disabled:opacity-45')}
              >
                远控
              </button>
            )}
            {a.online && !headlessServer && supportsSshWorkbench(a) && a.kind !== 'ssh' && (
              <button
                type="button"
                aria-label={`对 ${a.name} 打开 SSH 终端与 SFTP`}
                data-testid={`assets-ssh-${a.id}`}
                title="打开 SSH 终端与 SFTP"
                onClick={(e) => {
                  e.stopPropagation();
                  onOpenAssetOps(a, 'ssh');
                }}
                className={secondaryBtnClass}
              >
                SSH
              </button>
            )}
            {!isServerConsole && a.online && supportsRdp(a) && (
              <button
                type="button"
                aria-label={`对 ${a.name} 拉起系统 RDP 远程桌面`}
                data-testid={`assets-rdp-${a.id}`}
                title="拉起系统 RDP 远程桌面"
                onClick={(e) => {
                  e.stopPropagation();
                  onOpenRdpModal(a);
                }}
                className={secondaryBtnClass}
              >
                RDP
              </button>
            )}
            {!isServerConsole && a.online && isAndroidPhoneAsset(a) && (
              <button
                type="button"
                aria-label={`打开 ${a.name} 手机应用分身小窗`}
                data-testid={`assets-android-apps-${a.id}`}
                title="打开手机应用分身小窗"
                onClick={(e) => {
                  e.stopPropagation();
                  onOpenAndroidApps(a);
                }}
                className="inline-flex h-6 items-center rounded border border-sky-500/35 bg-sky-500/[0.12] px-1.5 text-[10.5px] font-medium text-sky-600 hover:bg-sky-500/20 dark:text-sky-300"
              >
                小窗
              </button>
            )}
            <button
              type="button"
              aria-label={`在新标签页打开 ${a.name} 完整详情`}
              data-testid={`assets-open-tab-${a.id}`}
              title="在新标签页打开完整详情"
              onClick={(e) => {
                e.stopPropagation();
                onOpenAssetTab(a);
              }}
              className={cn(
                'flex h-6 w-6 items-center justify-center rounded text-muted-foreground transition-opacity hover:bg-accent hover:text-foreground',
                isSelected ? 'opacity-90' : 'opacity-45 group-hover:opacity-100',
              )}
            >
              <ExternalLink className="h-3 w-3" />
            </button>
          </div>
        </td>
      </tr>
    );
  };

  const renderAssetCard = (a: DesktopAssetSummary, keyPrefix = '') => {
    const isSelected = selectedAsset?.id === a.id;
    const isChecked = checkedIds.includes(a.id);
    const meta = getPlatformMeta(a.host_platform, a.kind, a.is_primary_node);
    return (
      <div
        key={`${keyPrefix}${a.id}`}
        draggable={!groupWriteReadOnly}
        onDragStart={groupWriteReadOnly ? undefined : (e) => handleRowDragStart(e, a)}
        onContextMenu={(e) => openAssetContextMenu(e, a)}
        onClick={() => {
          if (batchMode) toggleCheckedId(a.id);
          else setSelectedId(a.id);
        }}
        onDoubleClick={() => {
          if (!batchMode) handlePrimaryConnect(a);
        }}
        role="button"
        tabIndex={0}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget) return;
          if (e.key === 'Enter' && !batchMode) handlePrimaryConnect(a);
          if (e.key === ' ' && batchMode) {
            e.preventDefault();
            toggleCheckedId(a.id);
          }
        }}
        className={cn(
          'group flex cursor-default flex-col justify-between rounded-lg border bg-card p-3 transition-colors',
          batchMode && isChecked
            ? 'border-primary/70 bg-primary/[0.08] shadow-sm'
            : isSelected
              ? 'border-primary/60 bg-primary/[0.04] shadow-sm'
              : 'border-border/75 hover:border-border hover:bg-accent/35',
        )}
      >
        <div className="flex items-start justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2.5">
            {batchMode && (
              <input
                type="checkbox"
                checked={isChecked}
                onChange={() => toggleCheckedId(a.id)}
                onClick={(e) => e.stopPropagation()}
                className="h-3.5 w-3.5 shrink-0 rounded border-border accent-primary"
              />
            )}
            <span
              className={cn(
                'flex h-8 w-8 shrink-0 items-center justify-center rounded-lg',
                meta.avatarClass,
              )}
            >
              <AssetPlatformIcon
                platform={a.host_platform}
                kind={a.kind}
                isPrimaryNode={a.is_primary_node}
                className="h-4 w-4"
                colored={false}
              />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-1.5">
                <span className="truncate text-xs font-semibold text-foreground">{a.name}</span>
                {isSelfLoopAsset(a) && (
                  <span className="rounded bg-primary/15 px-1 py-0.5 text-[9px] font-medium text-primary">
                    本机
                  </span>
                )}
                {isLanRemote && !isSelfLoopAsset(a) && isLanHostAsset?.(a) && (
                  <span className="rounded bg-emerald-500/[0.14] px-1 py-0.5 text-[9px] font-medium text-emerald-600 dark:text-emerald-400">
                    宿主机
                  </span>
                )}
              </div>
              <div className="mt-0.5 truncate font-mono text-[10.5px] tabular-nums text-muted-foreground">
                {assetEndpointSummary(a)}
              </div>
            </div>
          </div>
          <span className="mt-1 flex items-center gap-1.5">
            <span
              className={cn(
                'h-2 w-2 shrink-0 rounded-full',
                a.online ? 'bg-emerald-500' : 'bg-muted-foreground/35',
              )}
              title={a.online ? '在线' : '离线'}
            />
            {!isSelfLoopAsset(a) && a.online && a.host_node_id && (
              <LatencyChip reading={latency[a.host_node_id]} />
            )}
          </span>
        </div>

        {((!groupedSections && (groupsByAssetId.get(a.id)?.some(isUserGroup) ?? false)) ||
          (a.tags && a.tags.length > 0)) && (
          <div className="mt-2 flex flex-wrap items-center gap-1">
            {!groupedSections && renderGroupPills(a, 2)}
            {renderTagPills(a, 3)}
          </div>
        )}

        <div className="mt-3 flex items-center justify-between gap-2 border-t border-border/50 pt-2">
          <PlatformBadge
            platform={a.host_platform}
            kind={a.kind}
            isPrimaryNode={a.is_primary_node}
            compact
          />
          <div className="flex items-center gap-1">
            {renderPrimaryRowAction(a)}
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onOpenAssetTab(a);
              }}
              aria-label={`打开 ${a.name} 详情标签页`}
              data-testid={`assets-open-tab-${a.id}`}
              title="打开详情标签页"
              className="flex h-6 w-6 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground"
            >
              <ExternalLink className="h-3 w-3" />
            </button>
          </div>
        </div>
      </div>
    );
  };

  const renderTableHead = () => (
    <thead className="desktop-chrome sticky top-0 z-10 border-b border-border/80 bg-sidebar/90 text-[11px] font-medium text-muted-foreground backdrop-blur-sm">
      <tr>
        {batchMode && (
          <th className="w-8 py-1.5 pl-3 pr-1">
            <input
              type="checkbox"
              checked={displayAssets.length > 0 && displayAssets.every((a) => checkedIds.includes(a.id))}
              onChange={(e) => {
                if (e.target.checked) setCheckedIds(displayAssets.map((a) => a.id));
                else setCheckedIds([]);
              }}
              aria-label="全选当前筛选资产"
              data-testid="assets-batch-select-all"
              className="h-3.5 w-3.5 rounded border-border accent-primary"
              title="全选当前筛选资产"
            />
          </th>
        )}
        <th className={cn('py-1.5 pr-2 font-medium', batchMode ? 'pl-1' : 'pl-3')}>设备 / 资产</th>
        <th className="w-[76px] px-1.5 py-1.5 font-medium">状态</th>
        <th className="w-24 px-1.5 py-1.5 font-medium">延迟</th>
        <th
          className={cn(
            'w-[216px] px-2 py-1.5 font-medium',
            inspectorOpen ? 'hidden 2xl:table-cell' : 'hidden md:table-cell',
          )}
        >
          地址 / 端点
        </th>
        <th className="w-[204px] py-1.5 pl-2 pr-3 text-right font-medium">
          {isServerConsole ? '状态 / 配置' : '快捷连接'}
        </th>
      </tr>
    </thead>
  );

  const showOnboardingStrip =
    isDesktopUnified &&
    localNodeStatus &&
    (!localNodeStatus.joined || Boolean(localNodeStatus.node_error));

  const contextMenuEntries = useMemo<ContextMenuEntry[]>(() => {
    if (!contextMenu) return [];

    const buildGroupAssignSubmenu = (targetIds: string[]): ContextMenuEntry => {
      const subItems: ContextMenuEntry[] = [];

      const pushGroupRow = (grp: AssetGroupSummary) => {
        const style = getGroupColorStyle(grp.color);
        const memberCount = targetIds.filter((aid) => {
          const item = assets.find((x) => x.id === aid);
          return item ? assetBelongsToGroup(item, grp) : (grp.asset_ids || []).includes(aid);
        }).length;
        const allIn = targetIds.length > 0 && memberCount === targetIds.length;
        const partial = memberCount > 0 && memberCount < targetIds.length;
        subItems.push({
          type: 'item',
          id: `grp-${grp.id}`,
          label: grp.name,
          checked: allIn,
          dotClass: style.dot,
          hint: partial ? `${memberCount}/${targetIds.length}` : undefined,
          onSelect: () => {
            void handleContextToggleGroupMembership(targetIds, grp, allIn);
          },
        });
      };

      if (userGroups.length > 0) {
        userGroups.forEach(pushGroupRow);
      } else {
        subItems.push({
          type: 'header',
          id: 'no-org-groups',
          label: '暂无自定义分组',
          subtitle: '点击下方新建并加入',
        });
      }
      subItems.push({ type: 'separator', id: 'sep-new-grp' });
      subItems.push({
        type: 'item',
        id: 'new-grp-seed',
        label: targetIds.length > 1 ? `新建分组并加入这 ${targetIds.length} 项…` : '新建分组并加入…',
        icon: <FolderPlus className="h-3.5 w-3.5 text-primary" />,
        onSelect: () => handleOpenCreateGroupWithAssets(targetIds),
      });

      return {
        type: 'submenu',
        id: 'assign-group',
        testId: 'assets-assign-group',
        label: '分配到分组',
        icon: <FolderInput className="h-3.5 w-3.5" />,
        items: subItems,
      };
    };

    const buildTagAssignSubmenu = (targetIds: string[]): ContextMenuEntry => {
      const subItems: ContextMenuEntry[] = [];
      if (allTags.length > 0) {
        for (const item of allTags) {
          const style = getTagColorStyle(item.tag);
          const count = targetIds.filter((aid) => {
            const a = assets.find((x) => x.id === aid);
            return Boolean(a && assetHasTag(a, item.tag));
          }).length;
          const allHave = targetIds.length > 0 && count === targetIds.length;
          const partial = count > 0 && count < targetIds.length;
          subItems.push({
            type: 'item',
            id: `tag-${item.tag}`,
            label: `#${item.tag}`,
            checked: allHave,
            dotClass: style.dot,
            hint: partial ? `${count}/${targetIds.length}` : undefined,
            onSelect: () => {
              void handleContextToggleTag(targetIds, item.tag, allHave);
            },
          });
        }
      } else {
        subItems.push({
          type: 'header',
          id: 'no-tags',
          label: '暂无已有标签',
          subtitle: '点击下方新建并打标',
        });
      }
      subItems.push({ type: 'separator', id: 'sep-new-tag' });
      subItems.push({
        type: 'item',
        id: 'new-tag-seed',
        label: targetIds.length > 1 ? `新建标签并打标这 ${targetIds.length} 项…` : '新建标签并打标…',
        icon: <Tag className="h-3.5 w-3.5 text-primary" />,
        onSelect: () => setQuickTagTargetIds([...targetIds]),
      });

      return {
        type: 'submenu',
        id: 'assign-tag',
        testId: 'assets-assign-tag',
        label: '打标签',
        icon: <Tag className="h-3.5 w-3.5" />,
        items: subItems,
      };
    };

    if (contextMenu.kind === 'workspace') {
      const items: ContextMenuEntry[] = [
        {
          type: 'header',
          label: '资产工作区',
          subtitle: `当前显示 ${displayAssets.length} / ${assets.length} 项资产`,
        },
        {
          type: 'item',
          id: 'ws-refresh',
          label: '刷新资产与分组',
          icon: <RefreshCw className="h-3.5 w-3.5" />,
          onSelect: () => {
            void onRefreshGroupsAndAssets();
          },
        },
      ];
      if (!groupWriteReadOnly) {
        items.push({ type: 'separator' });
        items.push({
          type: 'item',
          id: 'ws-new-group',
          testId: 'assets-new-group',
          label: '新建资产分组…',
          icon: <FolderPlus className="h-3.5 w-3.5" />,
          onSelect: () => handleOpenCreateGroup(),
        });
        items.push({
          type: 'submenu',
          id: 'ws-quick-add',
          testId: 'assets-quick-add',
          label: '快速接入服务端点',
          icon: <Plus className="h-3.5 w-3.5" />,
          items: QUICK_ADD_ITEMS.map((qItem) => ({
            type: 'item' as const,
            id: `qa-${qItem.kind}`,
            label: qItem.label,
            hint: `:${qItem.port}`,
            icon: (
              <AssetPlatformIcon
                kind={qItem.kind}
                isPrimaryNode={false}
                className="h-3.5 w-3.5"
                colored
              />
            ),
            onSelect: () => onOpenQuickAdd(qItem.kind, qItem.port),
          })),
        });
        items.push({
          type: 'item',
          id: 'ws-ssh-import',
          testId: 'assets-ssh-import',
          label: '批量导入 ~/.ssh/config…',
          icon: <Upload className="h-3.5 w-3.5" />,
          onSelect: () => onOpenSshImport(),
        });
        if (!isLanRemote) {
          items.push({
            type: 'item',
            id: 'ws-issue-key',
            testId: 'assets-issue-key',
            label: '签发终端入网码…',
            icon: <KeyRound className="h-3.5 w-3.5" />,
            onSelect: () => onOpenSystemTab('keys'),
          });
        }
      }
      items.push({ type: 'separator' });
      items.push({
        type: 'item',
        id: 'ws-view-list',
        label: '紧凑列表视图',
        checked: viewLayout === 'list',
        onSelect: () => toggleLayout('list'),
      });
      items.push({
        type: 'item',
        id: 'ws-view-grid',
        label: '卡片网格视图',
        checked: viewLayout === 'grid',
        onSelect: () => toggleLayout('grid'),
      });
      items.push({
        type: 'item',
        id: 'ws-grouped-view',
        label: '按分组折叠展示',
        checked: groupedView,
        onSelect: () => toggleGroupedView(),
      });
      if (!groupWriteReadOnly) {
        items.push({
          type: 'item',
          id: 'ws-batch-mode',
          label: batchMode ? '退出批量分组模式' : '开启批量分组模式',
          checked: batchMode,
          onSelect: () => {
            setBatchMode((v) => {
              if (v) {
                setCheckedIds([]);
                setBatchMenuMode(null);
              }
              return !v;
            });
          },
        });
      }
      return items;
    }

    if (contextMenu.kind === 'group') {
      const grp = contextMenu.group;
      const isProtected = isSystemPersonalMeshGroup(grp);
      const memberCount = assets.filter((a) => assetBelongsToGroup(a, grp)).length;
      const items: ContextMenuEntry[] = [
        {
          type: 'header',
          label: grp.name,
          subtitle: `资产分组 · ${memberCount} 项资产`,
        },
        {
          type: 'item',
          id: 'grp-filter',
          label: groupFilter === grp.id ? '查看全部资产' : '筛选查看此分组',
          icon: <FolderTree className="h-3.5 w-3.5" />,
          onSelect: () => onGroupFilterChange(groupFilter === grp.id ? 'all' : grp.id),
        },
      ];
      if (!groupWriteReadOnly) {
        items.push({ type: 'separator' });
        items.push({
          type: 'item',
          id: 'grp-edit',
          testId: 'groups-edit',
          label: '编辑分组与成员…',
          icon: <Pencil className="h-3.5 w-3.5" />,
          onSelect: () => handleOpenEditGroup(grp),
        });
        items.push({
          type: 'item',
          id: 'grp-create',
          testId: 'groups-new',
          label: '新建资产分组…',
          icon: <FolderPlus className="h-3.5 w-3.5" />,
          onSelect: () => handleOpenCreateGroup(),
        });
        items.push({ type: 'separator' });
        items.push({
          type: 'item',
          id: 'grp-delete',
          testId: 'groups-delete',
          label: '删除分组…',
          icon: <Trash2 className="h-3.5 w-3.5" />,
          danger: true,
          disabled: isProtected,
          hint: isProtected ? '系统保护' : undefined,
          onSelect: () => setDeletingGroup(grp),
        });
      }
      return items;
    }

    // Asset right-click menu (supports multi-select batch & single-asset full actions)
    const { asset: rawAsset, batchIds } = contextMenu;
    const a = assets.find((item) => item.id === rawAsset.id) ?? rawAsset;
    if (batchIds.length > 1) {
      const items: ContextMenuEntry[] = [
        {
          type: 'header',
          label: `已选中 ${batchIds.length} 项资产`,
          subtitle: '批量管理操作',
        },
      ];
      if (!groupWriteReadOnly) {
        items.push(buildGroupAssignSubmenu(batchIds));
        items.push(buildTagAssignSubmenu(batchIds));
        items.push({
          type: 'item',
          id: 'batch-move-default',
          label: '移回默认分组',
          icon: <FolderInput className="h-3.5 w-3.5" />,
          onSelect: () => {
            void handleMoveAssetsToDefaultGroup(batchIds);
          },
        });
      }
      items.push({ type: 'separator' });
      items.push({
        type: 'item',
        id: 'batch-clear',
        label: '取消全选',
        icon: <X className="h-3.5 w-3.5" />,
        onSelect: () => setCheckedIds([]),
      });
      items.push({
        type: 'item',
        id: 'batch-exit',
        label: '退出批量模式',
        icon: <CheckSquare className="h-3.5 w-3.5" />,
        onSelect: () => {
          setBatchMode(false);
          setCheckedIds([]);
          setBatchMenuMode(null);
        },
      });
      return items;
    }

    const meta = getPlatformMeta(a.host_platform, a.kind, a.is_primary_node);
    const selfLoop = isSelfLoopAsset(a);
    const hasRemote = Boolean(remoteProfile(a));
    const inCustomOrgGroup = !isAssetInDefaultGroup(a, groups);
    const cliCmd = a.target_port
      ? `linkctl connect ${a.name} --port ${a.target_port}`
      : `linkctl invoke ${a.name} device.status`;

    const items: ContextMenuEntry[] = [
      {
        type: 'header',
        label: a.name,
        subtitle: `${meta.label} · ${assetEndpointSummary(a)}`,
      },
    ];

    // Primary connect / workbench entry
    if (isSqlAssetKind(a.kind)) {
      items.push({
        type: 'item',
        id: 'act-sql',
        label: `打开 ${a.kind === 'postgres' ? 'PostgreSQL' : a.kind === 'sqlite' ? 'SQLite' : 'MySQL'} 工作台`,
        icon: <Database className="h-3.5 w-3.5" />,
        disabled: !a.online && a.kind !== 'sqlite',
        onSelect: () => onOpenAssetOps(a, 'mysql'),
      });
    } else if (a.kind === 'redis') {
      items.push({
        type: 'item',
        id: 'act-redis',
        label: '打开 Redis 工作台',
        icon: <Database className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetOps(a, 'redis'),
      });
    } else if (a.kind === 'docker') {
      items.push({
        type: 'item',
        id: 'act-docker',
        label: '打开 Docker 工作台',
        icon: <Layers className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetOps(a, 'docker'),
      });
    } else if (a.kind === 's3') {
      items.push({
        type: 'item',
        id: 'act-s3',
        label: '打开 S3 对象存储工作台',
        icon: <Cloud className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetOps(a, 's3'),
      });
    } else if (a.kind === 'elasticsearch') {
      items.push({
        type: 'item',
        id: 'act-es',
        label: '打开 Elasticsearch 工作台',
        icon: <Search className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetOps(a, 'elasticsearch'),
      });
    } else if (a.kind === 'ssh') {
      items.push({
        type: 'item',
        id: 'act-ssh',
        label: '打开 SSH 终端 / SFTP',
        icon: <Terminal className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetOps(a, 'ssh'),
      });
    } else if (!isServerConsole && hasRemote && !selfLoop) {
      if (canLaunchNativeRemote(a)) {
        items.push({
          type: 'item',
          id: 'act-native-remote',
          label: hasNativeStream ? '打开原生远程桌面' : '启动原生 RDP',
          icon: <MonitorPlay className="h-3.5 w-3.5 text-primary" />,
          disabled: !a.online || launchingNativeId !== null,
          onSelect: () => onLaunchNativeRemote(a, hasNativeStream ? 'moralink' : 'rdp'),
        });
      }
      items.push({
        type: 'item',
        id: 'act-web-stream',
        label: hasBuiltinStream(a) ? '网页远程桌面' : '网页远控',
        icon: <Globe className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => (hasBuiltinStream(a) ? onOpenWebStream(a) : onOpenSmartWebControl(a)),
      });
    }

    // Secondary capability actions
    if (!isServerConsole && supportsRdp(a) && !selfLoop) {
      items.push({
        type: 'item',
        id: 'act-rdp',
        label: '系统 RDP 远程桌面',
        icon: <Monitor className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenRdpModal(a),
      });
    }
    if (supportsSshWorkbench(a) && a.kind !== 'ssh') {
      items.push({
        type: 'item',
        id: 'act-ssh-sec',
        label: 'SSH 终端 / SFTP',
        icon: <Terminal className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetOps(a, 'ssh'),
      });
    }
    if (!isServerConsole && isAndroidPhoneAsset(a) && !selfLoop) {
      items.push({
        type: 'item',
        id: 'act-android-apps',
        label: '打开应用分身小窗',
        icon: <Layers className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAndroidApps(a),
      });
    }
    if (!isServerConsole && hasRemote && !selfLoop) {
      items.push({
        type: 'item',
        id: 'act-light-ctrl',
        label: '轻量点控面板',
        icon: <Zap className="h-3.5 w-3.5" />,
        disabled: !a.online,
        onSelect: () => onOpenAssetControl(a),
      });
    }
    if (!isServerConsole && onOpenAssetAcp && a.is_primary_node && !isAndroidPhoneAsset(a)) {
      const avail = a.acp_agents?.filter((ag) => ag.available).length ?? 0;
      items.push({
        type: 'item',
        id: 'act-acp',
        label: 'ACP Agent 管理',
        hint: avail > 0 ? `${avail} 就绪` : undefined,
        icon: <Radar className="h-3.5 w-3.5" />,
        onSelect: () => onOpenAssetAcp(a),
      });
    }
    items.push({
      type: 'item',
      id: 'act-open-tab',
      testId: 'assets-open-tab',
      label: '在新标签页打开详情',
      icon: <ExternalLink className="h-3.5 w-3.5" />,
      onSelect: () => onOpenAssetTab(a),
    });

    // Grouping, tagging & batch selection
    if (!groupWriteReadOnly) {
      items.push({ type: 'separator' });
      items.push(buildGroupAssignSubmenu([a.id]));
      items.push(buildTagAssignSubmenu([a.id]));
      if (inCustomOrgGroup) {
        items.push({
          type: 'item',
          id: 'act-move-default',
          label: '移回默认分组',
          icon: <FolderInput className="h-3.5 w-3.5" />,
          onSelect: () => {
            void handleMoveAssetsToDefaultGroup([a.id]);
          },
        });
      }
      items.push({
        type: 'item',
        id: 'act-batch-toggle',
        label: batchMode
          ? checkedIds.includes(a.id)
            ? '取消批量勾选'
            : '加入批量勾选'
          : '开启批量多选并勾选',
        icon: <CheckSquare className="h-3.5 w-3.5" />,
        onSelect: () => {
          if (!batchMode) {
            setBatchMode(true);
            setCheckedIds([a.id]);
          } else {
            toggleCheckedId(a.id);
          }
        },
      });
    }

    // Quick copy submenu
    const copyItems: ContextMenuEntry[] = [
      {
        type: 'item',
        id: 'copy-name',
        label: '复制资产名称',
        hint: a.name,
        icon: <Copy className="h-3.5 w-3.5" />,
        onSelect: () => onCopyText(`ctx-name-${a.id}`, a.name),
      },
    ];
    if (a.virtual_ip) {
      copyItems.push({
        type: 'item',
        id: 'copy-vip',
        label: '复制 Mesh VIP',
        hint: a.virtual_ip,
        icon: <Copy className="h-3.5 w-3.5" />,
        onSelect: () => onCopyText(`ctx-vip-${a.id}`, a.virtual_ip || ''),
      });
    }
    copyItems.push({
      type: 'item',
      id: 'copy-endpoint',
      label: '复制端点地址',
      hint: assetEndpointSummary(a),
      icon: <Copy className="h-3.5 w-3.5" />,
      onSelect: () => onCopyText(`ctx-ep-${a.id}`, assetEndpointSummary(a)),
    });
    if (a.host_node_code) {
      copyItems.push({
        type: 'item',
        id: 'copy-code',
        label: '复制设备码',
        hint: formatNodeCode(a.host_node_code),
        icon: <Copy className="h-3.5 w-3.5" />,
        onSelect: () => onCopyText(`ctx-code-${a.id}`, a.host_node_code || ''),
      });
    }
    copyItems.push({
      type: 'item',
      id: 'copy-cli',
      label: '复制 CLI 调用命令',
      icon: <Terminal className="h-3.5 w-3.5" />,
      onSelect: () => onCopyText(`ctx-cli-${a.id}`, cliCmd),
    });
    copyItems.push({
      type: 'item',
      id: 'copy-id',
      label: '复制资产 ID',
      hint: a.id.slice(0, 12),
      icon: <Copy className="h-3.5 w-3.5" />,
      onSelect: () => onCopyText(`ctx-id-${a.id}`, a.id),
    });

    items.push({ type: 'separator' });
    items.push({
      type: 'submenu',
      id: 'act-copy-menu',
      label: '复制信息',
      icon: <Copy className="h-3.5 w-3.5" />,
      items: copyItems,
    });

    // Asset edit & delete management
    if (!groupWriteReadOnly) {
      items.push({ type: 'separator' });
      items.push({
        type: 'item',
        id: 'act-edit-asset',
        testId: 'assets-edit',
        label: '编辑资产信息…',
        icon: <Pencil className="h-3.5 w-3.5" />,
        onSelect: () => setEditingAsset(a),
      });
      items.push({
        type: 'item',
        id: 'act-delete-asset',
        testId: 'assets-delete',
        label: '删除资产…',
        icon: <Trash2 className="h-3.5 w-3.5" />,
        danger: true,
        onSelect: () => setDeletingAsset(a),
      });
    }

    return items;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    contextMenu,
    assets,
    displayAssets.length,
    groups,
    groupFilter,
    groupWriteReadOnly,
    isLanRemote,
    isServerConsole,
    viewLayout,
    groupedView,
    batchMode,
    checkedIds,
    launchingNativeId,
    hasNativeStream,
    hasNativeRdp,
    preferWebControl,
  ]);

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      {/* Full-bleed Native Desktop Workspace Toolbar */}
      <div className="desktop-chrome flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border/80 bg-chrome/40 px-3">
        {/* Left: Group Rail Toggle + Category Segmented Pills + Search */}
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <button
            type="button"
            onClick={toggleGroupRail}
            aria-label={groupRailOpen ? '隐藏左侧分组栏' : '展开左侧分组栏'}
            data-testid={groupRailOpen ? 'assets-rail-hide' : 'assets-rail-show'}
            title={groupRailOpen ? '隐藏左侧分组栏' : '展开左侧分组栏'}
            className={cn(
              'hidden h-7 w-7 shrink-0 items-center justify-center rounded-md border transition-colors md:flex',
              groupRailOpen
                ? 'border-primary/40 bg-primary/10 text-primary'
                : 'border-border/70 bg-sidebar/80 text-muted-foreground hover:bg-accent hover:text-foreground',
            )}
          >
            <FolderTree className="h-3.5 w-3.5" />
          </button>

          <div className="no-scrollbar flex items-center gap-0.5 overflow-x-auto rounded-md border border-border/70 bg-sidebar/80 p-0.5 text-[11.5px]">
            {(
              [
                { id: 'all', label: '全部' },
                { id: 'windows', label: 'Windows' },
                { id: 'linux', label: 'Linux' },
                { id: 'ssh', label: 'SSH' },
                { id: 'tablet', label: '平板' },
                { id: 'phone', label: '手机' },
                { id: 'db', label: '数据库' },
                { id: 'other', label: '其他' },
              ] as const
            ).map((f) => (
              <button
                key={f.id}
                type="button"
                aria-pressed={kindFilter === f.id}
                data-testid={`assets-filter-${f.id}`}
                onClick={() => onKindFilterChange(f.id)}
                className={cn(
                  'inline-flex h-6 shrink-0 items-center gap-1 whitespace-nowrap rounded px-2 transition-colors',
                  kindFilter === f.id
                    ? 'bg-background font-medium text-foreground shadow-sm ring-1 ring-border/70'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {f.id === 'windows' && <WindowsLogo className="h-3 w-3 text-sky-500/85" />}
                {f.id === 'linux' && <LinuxLogo className="h-3 w-3 text-orange-500/85" />}
                {f.id === 'ssh' && <Terminal className="h-3 w-3 text-amber-500/85" />}
                {f.id === 'tablet' && <Tablet className="h-3 w-3 text-muted-foreground" />}
                {f.id === 'phone' && <Smartphone className="h-3 w-3 text-emerald-500/80" />}
                {f.id === 'db' && <Database className="h-3 w-3 text-cyan-500/80" />}
                {f.id === 'other' && <Boxes className="h-3 w-3 text-muted-foreground" />}
                <span>{f.label}</span>
              </button>
            ))}
          </div>

          <div className="relative hidden w-44 lg:block xl:w-56">
            <Search className="pointer-events-none absolute left-2 top-1.5 h-3.5 w-3.5 text-muted-foreground/75" />
            <Input
              value={searchText}
              onChange={(e) => setSearchText(e.target.value)}
              aria-label="筛选资产"
              data-testid="assets-search"
              placeholder="筛选名称、分组、标签、IP…"
              className="h-7 border-border/70 bg-background/70 pl-7 text-xs shadow-none focus-visible:bg-background"
            />
          </div>
        </div>

        {/* Right: Group/Batch/Layout Switcher + Quick Add + Inspector Toggle */}
        <div className="flex shrink-0 items-center gap-1.5">

          {/* Grouped Sections Toggle & Batch Group Mode */}
          <button
            type="button"
            onClick={toggleGroupedView}
            aria-label={groupedSections ? '切换为平铺视图' : '按分组折叠展示'}
            data-testid="assets-grouped-toggle"
            title={groupedSections ? '切换为平铺视图' : '按分组折叠展示'}
            className={cn(
              'inline-flex h-7 items-center gap-1 rounded-md border px-2 text-[11px] transition-colors',
              groupedSections
                ? 'border-primary/45 bg-primary/10 font-medium text-primary'
                : 'border-border/70 bg-sidebar/80 text-muted-foreground hover:bg-accent hover:text-foreground',
            )}
          >
            <FolderKanban className="h-3.5 w-3.5" />
            <span className="hidden xl:inline">分组展示</span>
          </button>

          {!groupWriteReadOnly && (
            <button
              type="button"
              onClick={() => {
                setBatchMode((v) => {
                  if (v) {
                    setCheckedIds([]);
                    setBatchMenuMode(null);
                  }
                  return !v;
                });
              }}
              aria-label={batchMode ? '退出批量管理' : '批量选择资产，快速分配分组或打标签'}
              data-testid="assets-batch-toggle"
              title="批量选择资产，快速分配分组或打标签"
              className={cn(
                'inline-flex h-7 items-center gap-1 rounded-md border px-2 text-[11px] transition-colors',
                batchMode
                  ? 'border-primary/45 bg-primary/10 font-medium text-primary'
                  : 'border-border/70 bg-sidebar/80 text-muted-foreground hover:bg-accent hover:text-foreground',
              )}
            >
              <CheckSquare className="h-3.5 w-3.5" />
              <span className="hidden xl:inline">批量管理</span>
            </button>
          )}

          {/* List / Grid Switcher */}
          <div className="flex items-center rounded-md border border-border/70 bg-sidebar/80 p-0.5">
            <button
              type="button"
              onClick={() => toggleLayout('list')}
              aria-label="紧凑列表视图"
              data-testid="assets-layout-list"
              title="紧凑列表视图"
              className={cn(
                'flex h-6 w-6 items-center justify-center rounded transition-colors',
                viewLayout === 'list'
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <List className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={() => toggleLayout('grid')}
              aria-label="卡片网格视图"
              data-testid="assets-layout-grid"
              title="卡片网格视图"
              className={cn(
                'flex h-6 w-6 items-center justify-center rounded transition-colors',
                viewLayout === 'grid'
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <LayoutGrid className="h-3.5 w-3.5" />
            </button>
          </div>

          <div className="mx-0.5 h-4 w-px bg-border/70" />

          {/* Quick Add Popover */}
          <div ref={addMenuRef} className="relative">
              <Button
                type="button"
                size="sm"
                className="h-7 gap-1 px-2.5 text-xs"
                aria-label="快速接入服务端点"
                data-testid="assets-add"
                onClick={() => setAddMenuOpen((v) => !v)}
              >
                <Plus className="h-3.5 w-3.5" />
                <span>接入</span>
                <ChevronDown className="h-3 w-3 opacity-75" />
              </Button>
              {addMenuOpen && (
                <div className="absolute right-0 top-8 z-50 w-52 rounded-lg border border-border bg-popover p-1.5 text-xs text-popover-foreground shadow-xl">
                  <div className="px-2 py-1 text-[10.5px] font-medium text-muted-foreground">
                    快速接入服务端点
                  </div>
                  {QUICK_ADD_ITEMS.map((item) => (
                    <button
                      key={item.kind}
                      type="button"
                      data-testid={`assets-add-${item.kind}`}
                      onClick={() => {
                        setAddMenuOpen(false);
                        onOpenQuickAdd(item.kind, item.port);
                      }}
                      className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent"
                    >
                      <AssetPlatformIcon
                        kind={item.kind}
                        isPrimaryNode={false}
                        className="h-3.5 w-3.5 shrink-0"
                        colored
                      />
                      <span className="flex-1 truncate">{item.label}</span>
                      <span className="font-mono text-[10px] text-muted-foreground">
                        :{item.port}
                      </span>
                    </button>
                  ))}
                  <div className="my-1 border-t border-border/70" />
                  <button
                    type="button"
                    data-testid="assets-add-ssh-import"
                    onClick={() => {
                      setAddMenuOpen(false);
                      onOpenSshImport();
                    }}
                    className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                  >
                    <Upload className="h-3.5 w-3.5 shrink-0" />
                    <span>批量导入 ~/.ssh/config</span>
                  </button>
                  {!isLanRemote && (
                    <button
                      type="button"
                      data-testid="assets-add-issue-key"
                      onClick={() => {
                        setAddMenuOpen(false);
                        onOpenSystemTab('keys');
                      }}
                      className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                    >
                      <KeyRound className="h-3.5 w-3.5 shrink-0" />
                      <span>签发终端入网码</span>
                    </button>
                  )}
                </div>
              )}
          </div>

          {!onToggleInspector && (
            <button
              type="button"
              onClick={toggleInspector}
              aria-label={inspectorOpen ? '隐藏右侧检查器' : '展开右侧检查器'}
              data-testid={inspectorOpen ? 'assets-inspector-hide' : 'assets-inspector-show'}
              title={inspectorOpen ? '隐藏右侧检查器' : '展开右侧检查器'}
              className="hidden h-7 w-7 items-center justify-center rounded-md border border-border/70 bg-sidebar/80 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground lg:flex"
            >
              {inspectorOpen ? (
                <PanelRightClose className="h-3.5 w-3.5" />
              ) : (
                <PanelRightOpen className="h-3.5 w-3.5" />
              )}
            </button>
          )}
        </div>
      </div>

      {/* Unobtrusive 1-Line Desktop Onboarding / Error Strip (disappears once node is joined & healthy) */}
      {showOnboardingStrip && localNodeStatus && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/80 bg-primary/[0.06] px-3.5 py-2 text-xs">
          <div className="flex min-w-0 items-center gap-2">
            <Laptop className="h-4 w-4 shrink-0 text-primary" />
            {localNodeStatus.node_error ? (
              <span className="truncate text-destructive">
                本机节点连接异常：{localNodeStatus.node_error}
              </span>
            ) : (
              <span className="truncate text-foreground/90">
                当前电脑尚未作为被控节点入网，一键入网即可获得独立内网 IP 与高清远程桌面能力
              </span>
            )}
          </div>
          {!localNodeStatus.joined ? (
            <div className="flex flex-wrap items-center gap-1.5">
              <Input
                value={desktopJoinName}
                onChange={(e) => onDesktopJoinNameChange(e.target.value)}
                placeholder="本机设备名"
                className="h-7 w-44 bg-background text-xs"
              />
              <Input
                value={desktopJoinKey}
                onChange={(e) => onDesktopJoinKeyChange(e.target.value)}
                placeholder="Join Key（留空自动签发）"
                className="h-7 w-44 bg-background font-mono text-xs"
              />
              <Button
                type="button"
                size="sm"
                className="h-7 px-2.5 text-xs"
                disabled={desktopNodeBusy}
                onClick={onDesktopUnifiedJoin}
              >
                <Zap className="h-3 w-3" />
                {desktopNodeBusy ? '入网中…' : '一键将本机入网'}
              </Button>
            </div>
          ) : (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 text-xs"
              disabled={desktopNodeBusy}
              onClick={() => onDesktopNodeControl({ action: 'start' })}
            >
              重新连接
            </Button>
          )}
        </div>
      )}

      {/* Compact horizontal group & tag bar when vertical rail is collapsed (or on narrow viewports) */}
      {!groupRailOpen ? (
        <AssetGroupCompactBar
          assets={assets}
          groups={groups}
          tags={allTags}
          groupFilter={groupFilter}
          tagFilter={tagFilter}
          readOnly={groupWriteReadOnly}
          onGroupFilterChange={onGroupFilterChange}
          onTagFilterChange={setTagFilter}
          onCreateGroup={handleOpenCreateGroup}
          onDropAssetsToGroup={handleDropAssetsToGroup}
          onDropAssetsToDefaultGroup={handleDropAssetsToDefaultGroup}
          onDropAssetsToTag={handleDropAssetsToTag}
          onGroupContextMenu={openGroupContextMenu}
          onBackgroundContextMenu={openWorkspaceContextMenu}
        />
      ) : (
        <div className="md:hidden">
          <AssetGroupCompactBar
            assets={assets}
            groups={groups}
            tags={allTags}
            groupFilter={groupFilter}
            tagFilter={tagFilter}
            readOnly={groupWriteReadOnly}
            onGroupFilterChange={onGroupFilterChange}
            onTagFilterChange={setTagFilter}
            onCreateGroup={handleOpenCreateGroup}
            onDropAssetsToGroup={handleDropAssetsToGroup}
            onDropAssetsToDefaultGroup={handleDropAssetsToDefaultGroup}
            onDropAssetsToTag={handleDropAssetsToTag}
            onGroupContextMenu={openGroupContextMenu}
            onBackgroundContextMenu={openWorkspaceContextMenu}
          />
        </div>
      )}

      {/* Batch Selection Toolbar */}
      {batchMode && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-primary/30 bg-primary/[0.06] px-3.5 py-1.5 text-xs">
          <div className="flex items-center gap-2.5">
            <span className="font-medium text-foreground">
              已选 <span className="font-mono text-primary">{checkedIds.length}</span> /{' '}
              {displayAssets.length} 项
            </span>
            <button
              type="button"
              onClick={() => setCheckedIds(displayAssets.map((a) => a.id))}
              className="text-[11px] text-primary hover:underline"
            >
              全选当前
            </button>
            {checkedIds.length > 0 && (
              <button
                type="button"
                onClick={() => setCheckedIds([])}
                className="text-[11px] text-muted-foreground hover:text-foreground hover:underline"
              >
                取消全选
              </button>
            )}
          </div>

          <div ref={batchMenuRef} className="relative flex flex-wrap items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              className="h-7 gap-1 px-2.5 text-[11px]"
              disabled={checkedIds.length === 0 || batchBusy}
              onClick={() => setBatchMenuMode((m) => (m === 'add' ? null : 'add'))}
            >
              <FolderPlus className="h-3 w-3" />
              <span>加入分组</span>
              <ChevronDown className="h-3 w-3 opacity-75" />
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 gap-1 px-2.5 text-[11px]"
              disabled={checkedIds.length === 0 || batchBusy || userGroups.length === 0}
              onClick={() => setBatchMenuMode((m) => (m === 'remove' ? null : 'remove'))}
            >
              <span>移出分组</span>
              <ChevronDown className="h-3 w-3 opacity-75" />
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 gap-1 px-2.5 text-[11px]"
              disabled={checkedIds.length === 0 || batchBusy}
              onClick={() => {
                setBatchTagInput('');
                setBatchMenuMode((m) => (m === 'tag-add' ? null : 'tag-add'));
              }}
            >
              <Tag className="h-3 w-3" />
              <span>打标签</span>
              <ChevronDown className="h-3 w-3 opacity-75" />
            </Button>
            {allTags.length > 0 && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 gap-1 px-2.5 text-[11px]"
                disabled={checkedIds.length === 0 || batchBusy}
                onClick={() => setBatchMenuMode((m) => (m === 'tag-remove' ? null : 'tag-remove'))}
              >
                <span>移除标签</span>
                <ChevronDown className="h-3 w-3 opacity-75" />
              </Button>
            )}
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 px-2.5 text-[11px]"
              disabled={checkedIds.length === 0 || batchBusy}
              title="移除选中资产的所有自定义分组，回归默认分组"
              onClick={async () => {
                setBatchBusy(true);
                setBatchMenuMode(null);
                try {
                  const ok = await handleMoveAssetsToDefaultGroup(checkedIds);
                  if (ok) {
                    setCheckedIds([]);
                    setBatchMode(false);
                  }
                } finally {
                  setBatchBusy(false);
                }
              }}
            >
              移回默认分组
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-[11px]"
              onClick={() => {
                setBatchMode(false);
                setCheckedIds([]);
                setBatchMenuMode(null);
              }}
            >
              <X className="h-3 w-3" />
              退出
            </Button>

            {(batchMenuMode === 'add' || batchMenuMode === 'remove') && (() => {
              const menuGroups =
                batchMenuMode === 'remove'
                  ? userGroups
                      .map((grp) => ({ grp, count: getCheckedMembersInGroup(grp).length }))
                      .filter((x) => x.count > 0)
                  : userGroups.map((grp) => ({ grp, count: getCheckedMembersInGroup(grp).length }));
              return (
                <div className="absolute right-0 top-8 z-50 w-56 rounded-lg border border-border bg-popover p-1.5 text-xs text-popover-foreground shadow-xl">
                  <div className="px-2 py-1 text-[10.5px] font-medium text-muted-foreground">
                    {batchMenuMode === 'add'
                      ? `将选中的 ${checkedIds.length} 项加入分组`
                      : `将选中的 ${checkedIds.length} 项移出分组`}
                  </div>
                  {menuGroups.length === 0 ? (
                    <div className="px-2 py-2 text-[11px] text-muted-foreground">
                      {batchMenuMode === 'remove' ? '所选资产未加入任何分组' : '暂无分组'}
                    </div>
                  ) : (
                    <div className="max-h-56 overflow-y-auto">
                      {menuGroups.map(({ grp, count }) => {
                        const style = getGroupColorStyle(grp.color);
                        return (
                          <button
                            key={grp.id}
                            type="button"
                            onClick={() => void handleBatchAssignGroup(grp, batchMenuMode)}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent"
                          >
                            <span className={cn('h-2 w-2 shrink-0 rounded-full', style.dot)} />
                            <span className="min-w-0 flex-1 truncate">{grp.name}</span>
                            {batchMenuMode === 'remove' && (
                              <span className="font-mono text-[10px] text-muted-foreground">
                                {count}
                              </span>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  )}
                  {batchMenuMode === 'add' && (
                    <>
                      <div className="my-1 border-t border-border/70" />
                      <button
                        type="button"
                        onClick={() => {
                          setBatchMenuMode(null);
                          handleOpenCreateGroup();
                        }}
                        className="flex w-full items-center gap-1.5 rounded-md px-2 py-1.5 text-left text-primary hover:bg-accent"
                      >
                        <FolderPlus className="h-3.5 w-3.5" />
                        <span>新建分组…</span>
                      </button>
                    </>
                  )}
                </div>
              );
            })()}

            {(batchMenuMode === 'tag-add' || batchMenuMode === 'tag-remove') && (() => {
              const menuTags =
                batchMenuMode === 'tag-remove'
                  ? allTags
                      .map((item) => ({ item, count: getCheckedAssetsWithTag(item.tag).length }))
                      .filter((x) => x.count > 0)
                  : allTags.map((item) => ({ item, count: getCheckedAssetsWithTag(item.tag).length }));
              return (
                <div className="absolute right-0 top-8 z-50 w-60 rounded-lg border border-border bg-popover p-1.5 text-xs text-popover-foreground shadow-xl">
                  <div className="px-2 py-1 text-[10.5px] font-medium text-muted-foreground">
                    {batchMenuMode === 'tag-add'
                      ? `为选中的 ${checkedIds.length} 项添加标签`
                      : `从选中的 ${checkedIds.length} 项移除标签`}
                  </div>
                  {menuTags.length === 0 ? (
                    <div className="px-2 py-2 text-[11px] text-muted-foreground">
                      {batchMenuMode === 'tag-remove' ? '所选资产暂无标签' : '暂无常用标签，下方直接输入'}
                    </div>
                  ) : (
                    <div className="max-h-48 overflow-y-auto">
                      {menuTags.map(({ item, count }) => {
                        const style = getTagColorStyle(item.tag);
                        return (
                          <button
                            key={item.tag}
                            type="button"
                            onClick={async () => {
                              setBatchBusy(true);
                              setBatchMenuMode(null);
                              try {
                                const ok =
                                  batchMenuMode === 'tag-add'
                                    ? await handleAddTagsToAssets(checkedIds, [item.tag])
                                    : await handleRemoveTagFromAssets(checkedIds, item.tag);
                                if (ok) {
                                  setCheckedIds([]);
                                  setBatchMode(false);
                                }
                              } finally {
                                setBatchBusy(false);
                              }
                            }}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent"
                          >
                            <span className={cn('h-2 w-2 shrink-0 rounded-full', style.dot)} />
                            <span className="min-w-0 flex-1 truncate">#{item.tag}</span>
                            {batchMenuMode === 'tag-remove' && (
                              <span className="font-mono text-[10px] text-muted-foreground">
                                {count}
                              </span>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  )}
                  {batchMenuMode === 'tag-add' && (
                    <form
                      onSubmit={async (e) => {
                        e.preventDefault();
                        const parsed = parseTagInput(batchTagInput);
                        if (parsed.length === 0) return;
                        setBatchBusy(true);
                        setBatchMenuMode(null);
                        try {
                          const ok = await handleAddTagsToAssets(checkedIds, parsed);
                          if (ok) {
                            setBatchTagInput('');
                            setCheckedIds([]);
                            setBatchMode(false);
                          }
                        } finally {
                          setBatchBusy(false);
                        }
                      }}
                      className="mt-1.5 flex items-center gap-1 border-t border-border/70 pt-1.5"
                    >
                      <Input
                        value={batchTagInput}
                        onChange={(e) => setBatchTagInput(e.target.value)}
                        placeholder="输入新标签回车…"
                        className="h-7 flex-1 text-[11px]"
                        maxLength={64}
                      />
                      <Button
                        type="submit"
                        size="sm"
                        variant="secondary"
                        className="h-7 shrink-0 px-2 text-[11px]"
                        disabled={!batchTagInput.trim() || batchBusy}
                      >
                        添加
                      </Button>
                    </form>
                  )}
                </div>
              );
            })()}
          </div>
        </div>
      )}

      {/* Active Group Context Banner */}
      {activeGroupObj && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/70 bg-sidebar/35 px-3.5 py-1.5 text-xs">
          <div className="flex min-w-0 items-center gap-2">
            <span
              className={cn(
                'h-2.5 w-2.5 shrink-0 rounded-full',
                getGroupColorStyle(activeGroupObj.color).dot,
              )}
            />
            <span className="truncate font-semibold text-foreground">{activeGroupObj.name}</span>
            {activeGroupObj.description && (
              <span className="hidden truncate text-[11px] text-muted-foreground sm:inline">
                · {activeGroupObj.description}
              </span>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-1">
            {!groupWriteReadOnly && (
              <>
                <button
                  type="button"
                  onClick={() => handleOpenEditGroup(activeGroupObj)}
                  className="inline-flex h-6 items-center gap-1 rounded border border-border/80 bg-background/80 px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
                >
                  <Pencil className="h-3 w-3" />
                  <span>编辑 / 管理成员</span>
                </button>
                {!isSystemPersonalMeshGroup(activeGroupObj) && (
                  <button
                    type="button"
                    onClick={() => setDeletingGroup(activeGroupObj)}
                    title="删除分组"
                    aria-label={`删除分组 ${activeGroupObj.name}`}
                    className="inline-flex h-6 items-center gap-1 rounded border border-border/80 bg-background/80 px-2 text-[11px] text-muted-foreground hover:border-destructive/40 hover:bg-destructive/10 hover:text-destructive"
                  >
                    <Trash2 className="h-3 w-3" />
                  </button>
                )}
              </>
            )}
            <button
              type="button"
              onClick={() => onGroupFilterChange('all')}
              className="inline-flex h-6 items-center gap-1 rounded px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
            >
              全部
            </button>
          </div>
        </div>
      )}

      {/* Active Tag Filter Banner */}
      {tagFilter && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/70 bg-sidebar/35 px-3.5 py-1.5 text-xs">
          <div className="flex min-w-0 items-center gap-2">
            <span
              className={cn(
                'inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] font-medium',
                getTagColorStyle(tagFilter).activeBadge,
              )}
            >
              <Hash className="h-3 w-3 opacity-80" />
              <span>{tagFilter}</span>
            </span>
            <span className="text-[11px] text-muted-foreground">
              筛选标签 · 匹配 {displayAssets.length} 项资产
            </span>
          </div>
          <button
            type="button"
            onClick={() => setTagFilter(null)}
            className="inline-flex h-6 items-center gap-1 rounded px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
          >
            <X className="h-3 w-3" />
            清除标签筛选
          </button>
        </div>
      )}

      {/* Main Split Workspace: Left Group Rail + Master List/Grid + Right Live Inspector */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {groupRailOpen && (
          <AssetGroupRail
            assets={assets}
            groups={groups}
            tags={allTags}
            groupFilter={groupFilter}
            tagFilter={tagFilter}
            readOnly={groupWriteReadOnly}
            onGroupFilterChange={onGroupFilterChange}
            onTagFilterChange={setTagFilter}
            onCreateGroup={handleOpenCreateGroup}
            onEditGroup={handleOpenEditGroup}
            onDeleteGroup={setDeletingGroup}
            onDropAssetsToGroup={handleDropAssetsToGroup}
            onDropAssetsToDefaultGroup={handleDropAssetsToDefaultGroup}
            onDropAssetsToTag={handleDropAssetsToTag}
            onGroupContextMenu={openGroupContextMenu}
            onBackgroundContextMenu={openWorkspaceContextMenu}
          />
        )}

        {/* Left/Center Master Asset Canvas */}
        <div
          onContextMenu={openWorkspaceContextMenu}
          className="min-w-0 flex-1 overflow-y-auto"
        >
          {displayAssets.length === 0 ? (
            <div
              data-testid="assets-empty"
              className="flex h-full min-h-[260px] flex-col items-center justify-center gap-3 p-8 text-center text-xs text-muted-foreground"
            >
              <div className="flex h-11 w-11 items-center justify-center rounded-xl border border-border/70 bg-sidebar">
                <Laptop className="h-5 w-5 text-muted-foreground/75" />
              </div>
              <div className="space-y-1">
                <p className="text-sm font-medium text-foreground">
                  {activeGroupObj
                    ? `分组「${activeGroupObj.name}」下暂无匹配资产`
                    : '当前筛选条件下暂无资产'}
                </p>
                <p className="text-xs text-muted-foreground">
                  {activeGroupObj
                    ? groupWriteReadOnly
                      ? '当前为纯局域网离线只读模式'
                      : '可以点击「管理成员」加入已有资产，或直接接入新服务到该分组'
                    : '可以快速接入 SSH / MySQL / Redis / S3 服务，或签发入网码绑定新设备'}
                </p>
              </div>
              <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
                {activeGroupObj && !groupWriteReadOnly && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    data-testid="assets-empty-manage-group"
                    onClick={() => handleOpenEditGroup(activeGroupObj)}
                  >
                    <FolderPlus className="h-3.5 w-3.5" />
                    管理分组成员
                  </Button>
                )}
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  data-testid="assets-empty-add-service"
                  onClick={() => onOpenQuickAdd('ssh', '22')}
                >
                  <Plus className="h-3.5 w-3.5" />
                  接入服务资产
                </Button>
                {groupFilter !== 'all' || tagFilter ? (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    data-testid="assets-empty-show-all"
                    onClick={() => {
                      onGroupFilterChange('all');
                      setTagFilter(null);
                    }}
                  >
                    查看全部资产
                  </Button>
                ) : (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    data-testid="assets-empty-issue-key"
                    onClick={() => onOpenSystemTab('keys')}
                  >
                    生成终端入网码
                  </Button>
                )}
              </div>
            </div>
          ) : groupedSections ? (
            /* Grouped Collapsible View (supports both List & Grid inside each group section) */
            <div className="divide-y divide-border/70">
              {groupedSections.map((sec) => {
                const collapsed = Boolean(collapsedSections[sec.key]);
                const onlineCount = sec.items.filter((x) => x.online).length;
                const style = sec.group
                  ? getGroupColorStyle(sec.group.color)
                  : null;
                return (
                  <section key={sec.key}>
                    <div
                      onContextMenu={
                        sec.group
                          ? (e) => openGroupContextMenu(e, sec.group!)
                          : undefined
                      }
                      className="sticky top-0 z-10 flex items-center justify-between gap-2 border-b border-border/60 bg-sidebar/90 px-3 py-1.5 text-xs backdrop-blur-sm"
                    >
                      <button
                        type="button"
                        onClick={() => toggleSectionCollapsed(sec.key)}
                        aria-label={collapsed ? `展开分组 ${sec.title}` : `折叠分组 ${sec.title}`}
                        data-testid={`assets-section-${sec.group?.id ?? 'default'}`}
                        className="flex min-w-0 flex-1 items-center gap-2 text-left"
                      >
                        {collapsed ? (
                          <ChevronRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                        ) : (
                          <ChevronDown className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                        )}
                        {style ? (
                          <span className={cn('h-2 w-2 shrink-0 rounded-full', style.dot)} />
                        ) : (
                          <span className="h-2 w-2 shrink-0 rounded-full bg-muted-foreground/40" />
                        )}
                        <span className="truncate font-semibold text-foreground">{sec.title}</span>
                        <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-muted-foreground">
                          {onlineCount}/{sec.items.length}
                        </span>
                        {sec.group?.description && (
                          <span className="hidden truncate text-[11px] text-muted-foreground lg:inline">
                            · {sec.group.description}
                          </span>
                        )}
                      </button>
                      {sec.group && !groupWriteReadOnly && (
                        <div className="flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            onClick={() => handleOpenEditGroup(sec.group!)}
                            aria-label={`编辑分组 ${sec.group!.name} 与成员`}
                            data-testid={`groups-edit-${sec.group!.id}`}
                            className="inline-flex h-6 items-center gap-1 rounded px-1.5 text-[10.5px] text-muted-foreground hover:bg-accent hover:text-foreground"
                            title="编辑分组与成员"
                          >
                            <Pencil className="h-3 w-3" />
                            <span>编辑</span>
                          </button>
                        </div>
                      )}
                    </div>
                    {!collapsed &&
                      (sec.items.length === 0 ? (
                        <div className="px-8 py-3 text-[11px] text-muted-foreground">
                          {groupWriteReadOnly
                            ? '暂无成员资产'
                            : '暂无成员资产，可拖拽资产到左侧分组或点击「编辑」添加成员'}
                        </div>
                      ) : viewLayout === 'list' ? (
                        <table className="w-full table-fixed border-collapse text-left text-xs">
                          <tbody className="divide-y divide-border/50">
                            {sec.items.map((a) => renderAssetTableRow(a, `${sec.key}:`))}
                          </tbody>
                        </table>
                      ) : (
                        <div className="grid grid-cols-1 gap-2.5 p-3 md:grid-cols-2 xl:grid-cols-3">
                          {sec.items.map((a) => renderAssetCard(a, `${sec.key}:`))}
                        </div>
                      ))}
                  </section>
                );
              })}
            </div>
          ) : viewLayout === 'list' ? (
            /* Native Dense Desktop Table View */
            <table className="w-full table-fixed border-collapse text-left text-xs">
              {renderTableHead()}
              <tbody className="divide-y divide-border/50">
                {displayAssets.map((a) => renderAssetTableRow(a))}
              </tbody>
            </table>
          ) : (
            /* Clean Desktop Grid View */
            <div className="grid grid-cols-1 gap-2.5 p-3.5 md:grid-cols-2 xl:grid-cols-3">
              {displayAssets.map((a) => renderAssetCard(a))}
            </div>
          )}
        </div>

        {/* Right Live Desktop Inspector Pane */}
        {inspectorOpen && (
          <aside className="hidden w-[312px] shrink-0 flex-col border-l border-border/80 bg-sidebar/50 lg:flex xl:w-[344px]">
            {selectedAsset ? (
              <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-3.5 text-xs">
                {/* Asset Header */}
                <div className="flex items-start justify-between gap-2">
                  <div className="flex min-w-0 items-center gap-2.5">
                    <span
                      className={cn(
                        'flex h-9 w-9 shrink-0 items-center justify-center rounded-xl',
                        getPlatformMeta(
                          selectedAsset.host_platform,
                          selectedAsset.kind,
                          selectedAsset.is_primary_node,
                        ).avatarClass,
                      )}
                    >
                      <AssetPlatformIcon
                        platform={selectedAsset.host_platform}
                        kind={selectedAsset.kind}
                        isPrimaryNode={selectedAsset.is_primary_node}
                        className="h-[18px] w-[18px]"
                        colored={false}
                      />
                    </span>
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5">
                        <h3 className="truncate text-[13px] font-semibold text-foreground">
                          {selectedAsset.name}
                        </h3>
                      </div>
                      <div className="mt-0.5 flex items-center gap-1.5">
                        <Badge
                          variant={selectedAsset.online ? 'success' : 'secondary'}
                          className="px-1.5 py-0 text-[10px]"
                        >
                          {selectedAsset.online ? '在线就绪' : '离线'}
                        </Badge>
                        <PlatformBadge
                          platform={selectedAsset.host_platform}
                          kind={selectedAsset.kind}
                          isPrimaryNode={selectedAsset.is_primary_node}
                          compact
                        />
                      </div>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-0.5">
                    {!groupWriteReadOnly && (
                      <>
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="h-7 w-7 text-muted-foreground hover:text-foreground"
                          aria-label={`编辑资产 ${selectedAsset.name}`}
                          data-testid="assets-edit"
                          title="编辑资产信息"
                          onClick={() => setEditingAsset(selectedAsset)}
                        >
                          <Pencil className="h-3.5 w-3.5" />
                        </Button>
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="h-7 w-7 text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
                          aria-label={`删除资产 ${selectedAsset.name}`}
                          data-testid="assets-delete"
                          title="删除资产"
                          onClick={() => setDeletingAsset(selectedAsset)}
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </Button>
                      </>
                    )}
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="h-7 w-7 text-muted-foreground hover:text-foreground"
                      aria-label={`在独立标签页打开 ${selectedAsset.name}`}
                      data-testid="assets-inspector-open-tab"
                      title="在独立标签页中打开"
                      onClick={() => onOpenAssetTab(selectedAsset)}
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>

                {/* Launch Actions Block */}
                <div className="space-y-1.5">
                  {!isServerConsole && remoteProfile(selectedAsset) && isSelfLoopAsset(selectedAsset) && (
                    <div className="rounded-md border border-border/80 bg-muted/40 px-2.5 py-2 text-[11px] leading-relaxed text-muted-foreground">
                      当前为本机设备，已自动禁用本机远控本机以防陷入死循环；可从其他设备或开启「局域网 Web」后在其他电脑浏览器远程控制本机。
                    </div>
                  )}

                  {!isServerConsole && selectedIsHeadlessServer && !isSelfLoopAsset(selectedAsset) && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      disabled={!selectedAsset.online}
                      aria-label={`打开 ${selectedAsset.name} SSH 终端 / SFTP`}
                      data-testid={`assets-connect-ssh-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 'ssh')}
                    >
                      <Terminal className="h-3.5 w-3.5" />
                      打开 SSH 终端 / SFTP
                    </Button>
                  )}

                  {!isServerConsole &&
                    !selectedIsHeadlessServer &&
                    remoteProfile(selectedAsset) &&
                    !isSelfLoopAsset(selectedAsset) && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      disabled={!selectedAsset.online || launchingNativeId !== null}
                      data-testid={`assets-connect-remote-${selectedAsset.id}`}
                      onClick={() =>
                        canLaunchNativeRemote(selectedAsset)
                          ? onLaunchNativeRemote(
                              selectedAsset,
                              hasNativeStream ? 'moralink' : 'rdp',
                            )
                          : onOpenSmartWebControl(selectedAsset)
                      }
                    >
                      <MonitorPlay className="h-3.5 w-3.5" />
                      {canLaunchNativeRemote(selectedAsset)
                        ? hasNativeStream
                          ? '打开远程桌面'
                          : '启动原生 RDP'
                        : hasBuiltinStream(selectedAsset)
                          ? '网页远程桌面'
                          : '网页远控'}
                    </Button>
                  )}

                  {isSqlAssetKind(selectedAsset.kind) && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      disabled={!selectedAsset.online && selectedAsset.kind !== 'sqlite'}
                      data-testid={`assets-connect-sql-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 'mysql')}
                    >
                      <Database className="h-3.5 w-3.5" />
                      打开 {selectedAsset.kind === 'postgres' ? 'PostgreSQL' : selectedAsset.kind === 'sqlite' ? 'SQLite' : 'MySQL'} 工作台
                    </Button>
                  )}

                  {selectedAsset.kind === 'redis' && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      data-testid={`assets-connect-redis-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 'redis')}
                    >
                      <Database className="h-3.5 w-3.5" />
                      打开 Redis 工作台
                    </Button>
                  )}

                  {selectedAsset.kind === 'docker' && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      data-testid={`assets-connect-docker-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 'docker')}
                    >
                      <Layers className="h-3.5 w-3.5" />
                      打开 Docker 工作台
                    </Button>
                  )}

                  {selectedAsset.kind === 's3' && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      data-testid={`assets-connect-s3-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 's3')}
                    >
                      <Cloud className="h-3.5 w-3.5" />
                      打开 S3 对象存储工作台
                    </Button>
                  )}

                  {selectedAsset.kind === 'elasticsearch' && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      data-testid={`assets-connect-es-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 'elasticsearch')}
                    >
                      <Search className="h-3.5 w-3.5" />
                      打开 Elasticsearch 工作台
                    </Button>
                  )}

                  {selectedAsset.kind === 'ssh' && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 w-full text-xs"
                      disabled={!selectedAsset.online}
                      aria-label={`打开 ${selectedAsset.name} SSH 终端 / SFTP`}
                      data-testid={`assets-connect-ssh-${selectedAsset.id}`}
                      onClick={() => onOpenAssetOps(selectedAsset, 'ssh')}
                    >
                      <Terminal className="h-3.5 w-3.5" />
                      打开 SSH 终端 / SFTP
                    </Button>
                  )}

                  <div className="grid grid-cols-2 gap-1.5">
                    {!isServerConsole &&
                      selectedIsHeadlessServer &&
                      remoteProfile(selectedAsset) &&
                      !isSelfLoopAsset(selectedAsset) && (
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          className="h-7 text-[11.5px]"
                          disabled={
                            !selectedAsset.online ||
                            (canLaunchNativeRemote(selectedAsset) && launchingNativeId !== null)
                          }
                          onClick={() =>
                            canLaunchNativeRemote(selectedAsset)
                              ? onLaunchNativeRemote(
                                  selectedAsset,
                                  hasNativeStream ? 'moralink' : 'rdp',
                                )
                              : onOpenSmartWebControl(selectedAsset)
                          }
                        >
                          <MonitorPlay className="h-3 w-3" />
                          远程桌面
                        </Button>
                      )}
                    {!isServerConsole &&
                      !selectedIsHeadlessServer &&
                      remoteProfile(selectedAsset) &&
                      !isSelfLoopAsset(selectedAsset) && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-[11.5px]"
                        disabled={!selectedAsset.online}
                        aria-label={`对 ${selectedAsset.name} 打开 Web 串流`}
                        data-testid={`assets-web-stream-${selectedAsset.id}`}
                        onClick={() => onOpenWebStream(selectedAsset)}
                      >
                        <Globe className="h-3 w-3" />
                        Web 串流
                      </Button>
                    )}
                    {!isServerConsole && supportsRdp(selectedAsset) && !isSelfLoopAsset(selectedAsset) && (
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          className="h-7 text-[11.5px]"
                          disabled={!selectedAsset.online}
                          aria-label={`对 ${selectedAsset.name} 拉起系统 RDP`}
                          data-testid={`assets-rdp-${selectedAsset.id}`}
                          onClick={() => onOpenRdpModal(selectedAsset)}
                        >
                          <Monitor className="h-3 w-3" />
                          系统 RDP
                        </Button>
                      )}
                    {!selectedIsHeadlessServer &&
                      supportsSshWorkbench(selectedAsset) &&
                      selectedAsset.kind !== 'ssh' && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-[11.5px]"
                        disabled={!selectedAsset.online}
                        aria-label={`对 ${selectedAsset.name} 打开 SSH / SFTP`}
                        data-testid={`assets-ssh-${selectedAsset.id}`}
                        onClick={() => onOpenAssetOps(selectedAsset, 'ssh')}
                      >
                        <Terminal className="h-3 w-3" />
                        SSH / SFTP
                      </Button>
                    )}
                    {!isServerConsole && isAndroidPhoneAsset(selectedAsset) && !isSelfLoopAsset(selectedAsset) && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 border-sky-500/35 bg-sky-500/[0.08] text-[11.5px] text-sky-600 hover:bg-sky-500/15 dark:text-sky-300"
                        disabled={!selectedAsset.online}
                        aria-label={`打开 ${selectedAsset.name} 应用分身小窗`}
                        data-testid={`assets-android-apps-${selectedAsset.id}`}
                        onClick={() => onOpenAndroidApps(selectedAsset)}
                      >
                        <Layers className="h-3 w-3" />
                        应用分身小窗
                      </Button>
                    )}
                    {!isServerConsole &&
                      !selectedIsHeadlessServer &&
                      remoteProfile(selectedAsset) &&
                      !isSelfLoopAsset(selectedAsset) && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-[11.5px]"
                        disabled={!selectedAsset.online}
                        aria-label={`对 ${selectedAsset.name} 打开轻量点控`}
                        data-testid={`assets-light-control-${selectedAsset.id}`}
                        onClick={() => onOpenAssetControl(selectedAsset)}
                      >
                        轻量点控
                      </Button>
                    )}
                    {!isServerConsole &&
                      !selectedIsHeadlessServer &&
                      remoteProfile(selectedAsset) &&
                      !isSelfLoopAsset(selectedAsset) &&
                      hasBuiltinStream(selectedAsset) && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-7 text-[11.5px]"
                        disabled={!selectedAsset.online}
                        aria-label={`在新标签页打开 ${selectedAsset.name} Web 串流`}
                        data-testid={`assets-new-tab-stream-${selectedAsset.id}`}
                        onClick={() => onOpenWebStream(selectedAsset)}
                      >
                        <ExternalLink className="h-3 w-3" />
                        新标签页
                      </Button>
                    )}
                    {!isServerConsole &&
                      onOpenAssetAcp &&
                      selectedAsset.is_primary_node &&
                      !isAndroidPhoneAsset(selectedAsset) && (
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          className="h-7 text-[11.5px]"
                          aria-label={`打开 ${selectedAsset.name} ACP 管理`}
                          data-testid={`assets-acp-${selectedAsset.id}`}
                          onClick={() => onOpenAssetAcp(selectedAsset)}
                        >
                          <Radar className="h-3 w-3 text-primary" />
                          <span>
                            ACP 管理
                            {(selectedAsset.acp_agents?.filter((a) => a.available).length ?? 0) > 0
                              ? ` (${selectedAsset.acp_agents!.filter((a) => a.available).length})`
                              : ''}
                          </span>
                        </Button>
                      )}
                  </div>
                </div>

                {/* Per-Device Stream Parameter Settings (Desktop & Android targets) */}
                {(() => {
                  if (isServerConsole || selectedIsHeadlessServer) return null;
                  const prof = remoteProfile(selectedAsset);
                  if (!prof || prof === 'harmony') return null;
                  if (isSelfLoopAsset(selectedAsset)) return null;
                  return (
                    <AssetStreamParamsCard
                      assetId={selectedAsset.id}
                      isDesktopTarget={prof !== 'android'}
                      streamPrefs={streamPrefs}
                      variant="compact"
                      collapsible
                      defaultExpanded={false}
                      onNotify={onNotify}
                    />
                  );
                })()}

                {/* Asset Group Memberships */}
                <AssetGroupChipsEditor
                  asset={selectedAsset}
                  groups={groups}
                  accessKey={accessKey}
                  readOnly={groupWriteReadOnly}
                  onChanged={onRefreshGroupsAndAssets}
                  onNotify={(msg, tone) => onNotify?.(msg, tone)}
                  onSelectGroupFilter={(gid) => onGroupFilterChange(gid)}
                />

                {/* Asset Tag Editor */}
                <AssetTagChipsEditor
                  asset={selectedAsset}
                  allTags={allTags}
                  accessKey={accessKey}
                  readOnly={groupWriteReadOnly}
                  activeTagFilter={tagFilter}
                  onChanged={onRefreshGroupsAndAssets}
                  onNotify={(msg, tone) => onNotify?.(msg, tone)}
                  onSelectTagFilter={(tag) =>
                    setTagFilter((prev) =>
                      prev && prev.toLowerCase() === tag.toLowerCase() ? null : tag,
                    )
                  }
                />

                {/* Properties Inspector Key-Value List */}
                <div className="space-y-1.5">
                  <div className="text-[11px] font-medium text-muted-foreground">属性与地址</div>
                  <div className="divide-y divide-border/60 rounded-md border border-border/70 bg-card/80 font-mono text-[11px]">
                    {selectedAsset.virtual_ip && (
                      <div className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                        <span className="font-sans text-muted-foreground">Mesh VIP</span>
                        <button
                          type="button"
                          onClick={() => onCopyText('insp-vip', selectedAsset.virtual_ip || '')}
                          className="inline-flex items-center gap-1 tabular-nums text-foreground hover:text-primary"
                        >
                          <span>{selectedAsset.virtual_ip}</span>
                          {copiedId === 'insp-vip' ? (
                            <Check className="h-3 w-3 text-emerald-500" />
                          ) : (
                            <Copy className="h-3 w-3 opacity-60" />
                          )}
                        </button>
                      </div>
                    )}
                    {selectedAsset.host_node_id &&
                      !isSelfLoopAsset(selectedAsset) &&
                      selectedAsset.online && (
                        <div className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                          <span className="font-sans text-muted-foreground">延迟</span>
                          <LatencyChip reading={latency[selectedAsset.host_node_id]} showPath />
                        </div>
                      )}
                    {selectedAsset.host_node_code && (
                      <div className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                        <span className="font-sans text-muted-foreground">设备码</span>
                        <button
                          type="button"
                          onClick={() =>
                            onCopyText('insp-code', selectedAsset.host_node_code || '')
                          }
                          className="inline-flex items-center gap-1 tabular-nums text-foreground hover:text-primary"
                        >
                          <span>{formatNodeCode(selectedAsset.host_node_code)}</span>
                          {copiedId === 'insp-code' ? (
                            <Check className="h-3 w-3 text-emerald-500" />
                          ) : (
                            <Copy className="h-3 w-3 opacity-60" />
                          )}
                        </button>
                      </div>
                    )}
                    {(!selectedAsset.is_primary_node || !selectedAsset.virtual_ip) && (
                      <div className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                        <span className="font-sans text-muted-foreground">端点</span>
                        <span className="truncate tabular-nums text-foreground/90">
                          {assetEndpointSummary(selectedAsset)}
                        </span>
                      </div>
                    )}
                    {selectedAsset.advertise_routes && selectedAsset.advertise_routes.length > 0 && (
                      <div className="flex items-start justify-between gap-2 px-2.5 py-1.5">
                        <span className="shrink-0 font-sans text-muted-foreground">宣告子网</span>
                        <div className="flex flex-wrap justify-end gap-1">
                          {selectedAsset.advertise_routes.map((cidr) => (
                            <button
                              key={cidr}
                              type="button"
                              onClick={() => onCopyText(`insp-subnet-${cidr}`, cidr)}
                              title="点击复制子网 CIDR"
                              className="inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.5 font-mono text-[10px] text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300"
                            >
                              <span>{cidr}</span>
                              {copiedId === `insp-subnet-${cidr}` ? (
                                <Check className="h-2.5 w-2.5 text-emerald-500" />
                              ) : (
                                <Copy className="h-2.5 w-2.5 opacity-60" />
                              )}
                            </button>
                          ))}
                        </div>
                      </div>
                    )}
                    <div className="flex items-center justify-between gap-2 px-2.5 py-1.5">
                      <span className="font-sans text-muted-foreground">声明能力</span>
                      <span className="tabular-nums text-foreground/90">
                        {selectedAsset.actions.length} 项
                      </span>
                    </div>
                  </div>
                </div>

                {/* Quick CLI Copy */}
                <div className="space-y-1.5">
                  <div className="text-[11px] font-medium text-muted-foreground">CLI / AI 调用</div>
                  {(() => {
                    const cliCmd = selectedAsset.target_port
                      ? `linkctl connect ${selectedAsset.name} --port ${selectedAsset.target_port}`
                      : `linkctl invoke ${selectedAsset.name} device.status`;
                    return (
                      <div className="flex items-center gap-1.5 rounded-md border border-border/70 bg-card/80 px-2.5 py-1.5 font-mono text-[10.5px] text-muted-foreground">
                        <span className="min-w-0 flex-1 truncate">{cliCmd}</span>
                        <button
                          type="button"
                          onClick={() => onCopyText('insp-cli', cliCmd)}
                          className="shrink-0 rounded p-1 hover:bg-accent hover:text-foreground"
                          title="复制命令"
                        >
                          {copiedId === 'insp-cli' ? (
                            <Check className="h-3 w-3 text-emerald-500" />
                          ) : (
                            <Copy className="h-3 w-3" />
                          )}
                        </button>
                      </div>
                    );
                  })()}
                </div>

                {/* Unified Server Cluster Telemetry */}
                <div className="space-y-1.5 border-t border-border/60 pt-3">
                  <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                    <span>
                      {health?.cluster_servers && health.cluster_servers.length > 1
                        ? `Server 集群 (${health.cluster_servers.filter((s) => s.reachable).length}/${health.cluster_servers.length})`
                        : '服务端状态'}
                    </span>
                    {!isLanRemote && (
                      <button
                        type="button"
                        onClick={() =>
                          onCopyText(
                            'cli-auth-insp',
                            `linkctl auth --server ${effectiveServerUrl} --key ${accessKey}`,
                          )
                        }
                        className="text-[10.5px] text-primary hover:underline"
                      >
                        {copiedId === 'cli-auth-insp' ? '已复制 Auth 命令' : '复制 Auth CLI'}
                      </button>
                    )}
                  </div>
                  <div className="space-y-1 rounded-md border border-border/70 bg-card/60 px-2.5 py-2 font-mono text-[10.5px] text-muted-foreground">
                    <div className="flex justify-between gap-2">
                      <span>Domain</span>
                      <span className="truncate text-foreground/85">
                        {health?.domain_id || 'personal.astmora.local'}
                      </span>
                    </div>
                    {health?.cluster_servers && health.cluster_servers.length > 1 ? (
                      <div className="space-y-1 border-t border-border/50 pt-1">
                        {health.cluster_servers.map((srv) => {
                          const host = srv.url.replace(/^https?:\/\//, '').split('/')[0];
                          return (
                            <div
                              key={srv.url}
                              className="flex items-center justify-between gap-2 text-[10px]"
                            >
                              <span className="flex min-w-0 items-center gap-1.5">
                                <span
                                  className={cn(
                                    'h-1.5 w-1.5 shrink-0 rounded-full',
                                    srv.reachable ? 'bg-emerald-500' : 'bg-destructive',
                                  )}
                                />
                                <span className="truncate text-foreground/85">{host}</span>
                              </span>
                              <span className="shrink-0 text-muted-foreground">
                                {srv.role === 'active'
                                  ? '主控+中转'
                                  : srv.reachable
                                    ? `热备+中转${srv.rtt_ms != null ? ` ${srv.rtt_ms}ms` : ''}`
                                    : '离线'}
                              </span>
                            </div>
                          );
                        })}
                      </div>
                    ) : (
                      <div className="flex justify-between gap-2">
                        <span>Server</span>
                        <span className="truncate text-foreground/85">
                          {health?.active_server_url?.replace(/^https?:\/\//, '') ||
                            health?.relay_addrs?.[0] ||
                            'local'}
                        </span>
                      </div>
                    )}
                  </div>
                </div>
              </div>
            ) : (
              <div className="flex flex-1 flex-col items-center justify-center p-6 text-center text-xs text-muted-foreground">
                点击左侧任意资产查看实时属性与快捷操作
              </div>
            )}
          </aside>
        )}
      </div>

      {/* Group Create / Edit & Delete Dialogs */}
      <GroupEditorDialog
        open={groupEditorOpen}
        onOpenChange={(open) => {
          setGroupEditorOpen(open);
          if (!open) setCreateGroupSeedAssetIds([]);
        }}
        accessKey={accessKey}
        editingGroup={editingGroup}
        initialAssetIds={createGroupSeedAssetIds}
        assets={assets}
        onSaved={async () => {
          await onRefreshGroupsAndAssets();
        }}
        onNotify={(msg, tone) => onNotify?.(msg, tone)}
      />
      <DeleteGroupDialog
        group={deletingGroup}
        onOpenChange={(open) => {
          if (!open) setDeletingGroup(null);
        }}
        accessKey={accessKey}
        onDeleted={async (deletedId) => {
          if (groupFilter === deletedId) onGroupFilterChange('all');
          await onRefreshGroupsAndAssets();
        }}
        onNotify={(msg, tone) => onNotify?.(msg, tone)}
      />

      {/* Asset Edit & Delete Dialogs */}
      <AssetEditDialog
        open={Boolean(editingAsset)}
        onOpenChange={(open) => {
          if (!open) setEditingAsset(null);
        }}
        accessKey={accessKey}
        asset={editingAsset}
        assets={assets}
        groups={groups}
        existingTags={allTags}
        onSaved={async () => {
          await onRefreshGroupsAndAssets();
        }}
        onNotify={(msg, tone) => onNotify?.(msg, tone)}
      />
      <QuickTagDialog
        open={Boolean(quickTagTargetIds && quickTagTargetIds.length > 0)}
        onOpenChange={(open) => {
          if (!open) setQuickTagTargetIds(null);
        }}
        targetCount={quickTagTargetIds?.length ?? 0}
        allTags={allTags}
        onSubmit={async (tagsToAdd) => {
          if (!quickTagTargetIds || quickTagTargetIds.length === 0) return;
          await handleAddTagsToAssets(quickTagTargetIds, tagsToAdd);
        }}
      />
      <DeleteAssetDialog
        asset={deletingAsset}
        onClose={() => setDeletingAsset(null)}
        accessKey={accessKey}
        isSelfHost={Boolean(deletingAsset && isSelfLoopAsset(deletingAsset))}
        onDeleted={async (deletedId) => {
          if (selectedId === deletedId) setSelectedId(null);
          setCheckedIds((prev) => prev.filter((id) => id !== deletedId));
          await onRefreshGroupsAndAssets();
        }}
        onNotify={(msg, tone) => onNotify?.(msg, tone)}
      />

      {/* Desktop Right-Click Context Menu */}
      <AssetContextMenu
        open={Boolean(contextMenu)}
        x={contextMenu?.x ?? 0}
        y={contextMenu?.y ?? 0}
        entries={contextMenuEntries}
        onClose={() => setContextMenu(null)}
      />
    </div>
  );
}
