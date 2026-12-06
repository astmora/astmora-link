import {
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { ErrorBoundary } from './components/ErrorBoundary';
import { DesktopLanUnlockView } from './components/desktop/DesktopLanUnlockView';
import { DesktopLanWebDialog } from './components/desktop/DesktopLanWebDialog';
import { DesktopLoginView } from './components/desktop/DesktopLoginView';
import { DesktopNativeContextMenu } from './components/desktop/DesktopNativeContextMenu';
import { DesktopSidebar } from './components/desktop/DesktopSidebar';
import { DesktopStatusBar } from './components/desktop/DesktopStatusBar';
import { NativeTopResizeStrip } from './components/desktop/NativeWindowChrome';
import { normalizePlatform } from './components/PlatformIcons';
import { useShadcnTheme } from './components/ThemeCustomizer';
import type { MobileTabId } from './components/MobileShell';
import { AddExternalAssetDialog } from './components/app/AddExternalAssetDialog';
import { CommandPaletteDialog } from './components/app/CommandPaletteDialog';
import { DesktopTabBar, MobileSubPageHeader } from './components/app/DesktopTabBar';
import { MobileShellContainer } from './components/app/MobileShellContainer';
import { RdpLaunchModal } from './components/app/RdpLaunchModal';
import { WorkbenchTabsPane } from './components/app/WorkbenchTabsPane';
import {
  buildAssetStreamTarget,
  launchAndroidNativeTrackpadAction,
  launchAndroidNativeViewerAction,
  launchNativeRemoteAction,
  launchWebStreamAction,
} from './components/app/remoteLaunchers';
import { LazyPaneFallback } from './components/app/sharedUi';
import {
  SYSTEM_TAB_TITLES,
  formatNodeCode,
  getNativeMobileBridge,
  resolveSystemViewTarget,
  supportsSshWorkbench,
  type ActiveTab,
  type AiSubTabId,
  type AssetOpsLaunchMode,
  type AssetOpsPaneMode,
  type AssetSummary,
  type KindFilterId,
  type MintedKeyInfo,
  type NativeRemoteOptions,
  type NetworkSubTabId,
  type RdpModalDefaults,
  type SecuritySubTabId,
  type SystemViewId,
} from './components/app/types';
import { useMoraLinkSession } from './components/app/useMoraLinkSession';
import { useStreamPreferences } from './components/app/useStreamPreferences';
import {
  parseStandaloneStreamTarget,
  remoteProfile,
  type StreamAssetTarget,
} from './lib/consoleHelpers';
import { collectAllTags } from './lib/tagsHelper';
import { resolveServerConsoleUrl } from './lib/ports';
import { cn } from './lib/utils';
import type { PendingApprovalCard } from './lib/opsApi';
import {
  setNativeWindowTheme,
  subscribeNativeDeepLink,
  subscribeNativeNavKey,
} from './lib/windowChrome';

const AndroidAppsModal = lazy(() =>
  import('./components/AndroidAppsModal').then((m) => ({ default: m.AndroidAppsModal })),
);
const SshConfigImportDialog = lazy(() =>
  import('./components/SshConfigImportDialog').then((m) => ({ default: m.SshConfigImportDialog })),
);
const WebStreamViewer = lazy(() =>
  import('./components/WebStreamViewer').then((m) => ({ default: m.WebStreamViewer })),
);
const OpsApprovalOverlay = lazy(() =>
  import('./components/OpsApprovalOverlay').then((m) => ({ default: m.OpsApprovalOverlay })),
);

type TabHistoryEntry = {
  tabId: string;
  opsMode?: AssetOpsPaneMode | 'control';
  subTab?: string;
};

function historyEntriesEqual(a?: TabHistoryEntry, b?: TabHistoryEntry): boolean {
  return Boolean(
    a && b && a.tabId === b.tabId && a.opsMode === b.opsMode && a.subTab === b.subTab,
  );
}

const ALLOWED_DEEP_LINK_TABS: SystemViewId[] = [
  'welcome',
  'network',
  'ai',
  'security',
  'cluster',
  'settings',
  'credentials',
  'keys',
  'audit',
  'gateway',
  'topology',
  'exit',
  'forwards',
  'capture',
  'acp',
  'skills',
];

function isOpsLaunchMode(mode: AssetOpsPaneMode): mode is AssetOpsLaunchMode {
  return (
    mode === 'ssh' ||
    mode === 'mysql' ||
    mode === 'redis' ||
    mode === 'docker' ||
    mode === 's3' ||
    mode === 'elasticsearch'
  );
}

export default function App() {
  const theme = useShadcnTheme();

  // ── Runtime operating mode detection ────────────────────────────────────────
  const localToken = useMemo(
    () => new URLSearchParams(window.location.search).get('token') || '',
    [],
  );
  const desktopLocalToken = useMemo(
    () => (typeof window !== 'undefined' ? window.__MORALINK_LOCAL_TOKEN__ || '' : ''),
    [],
  );
  const isDesktopUnified = useMemo(
    () =>
      typeof window !== 'undefined' &&
      Boolean(window.__MORALINK_DESKTOP_UNIFIED__) &&
      Boolean(window.__MORALINK_LOCAL_TOKEN__),
    [],
  );
  const lanRemoteBoot = useMemo(
    () => (typeof window !== 'undefined' ? window.__MORALINK_LAN_REMOTE__ : undefined),
    [],
  );
  const isLanRemoteMode = Boolean(lanRemoteBoot?.lan_web);
  const standaloneStreamTarget = useMemo(() => parseStandaloneStreamTarget(), []);
  const isLocalMobileMode = localToken.length > 0;

  // ── Notifications & clipboard ───────────────────────────────────────────────
  const [toast, setToast] = useState<{ text: string; tone?: 'default' | 'error' } | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const toastTimerRef = useRef<number>(0);

  const notify = useCallback((text: string, tone: 'default' | 'error' = 'default') => {
    setToast({ text, tone });
    if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => {
      setToast((prev) => (prev?.text === text ? null : prev));
    }, 3200);
  }, []);

  const copyText = useCallback(
    async (id: string, value: string) => {
      try {
        await navigator.clipboard.writeText(value);
        setCopiedId(id);
        notify('已复制到剪贴板');
        window.setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1500);
      } catch {
        notify('请手动选中复制', 'error');
      }
    },
    [notify],
  );

  // ── Shell tabs, drawers, modals & preferences ───────────────────────────────
  const [tabs, setTabs] = useState<ActiveTab[]>([
    { type: 'system', id: 'welcome', title: '全部资产' },
  ]);
  const [activeTabId, setActiveTabId] = useState<string>('welcome');
  const [tabHistory, setTabHistory] = useState<{ stack: TabHistoryEntry[]; index: number }>({
    stack: [{ tabId: 'welcome' }],
    index: 0,
  });
  const skipNextHistoryPushRef = useRef(false);
  const [isCompactViewport, setIsCompactViewport] = useState<boolean>(() =>
    typeof window !== 'undefined' ? window.innerWidth < 768 : false,
  );
  const isMobileShell = isLocalMobileMode || isCompactViewport;

  const [sidebarOpen, setSidebarOpen] = useState<boolean>(() =>
    typeof window === 'undefined' ? true : !isLocalMobileMode && window.innerWidth >= 768,
  );
  const [inspectorOpen, setInspectorOpen] = useState<boolean>(() => {
    try {
      return localStorage.getItem('moralink.inspectorOpen') !== '0';
    } catch {
      return true;
    }
  });
  const toggleInspector = useCallback(() => {
    setInspectorOpen((v) => {
      const next = !v;
      try {
        localStorage.setItem('moralink.inspectorOpen', next ? '1' : '0');
      } catch {
        /* ignore */
      }
      return next;
    });
  }, []);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [lanWebModalOpen, setLanWebModalOpen] = useState(false);
  const [localAcpAvailableCount, setLocalAcpAvailableCount] = useState(0);
  const [fleetAcpCountOverride, setFleetAcpCountOverride] = useState<number | null>(null);
  const [acpTargetMachineKey, setAcpTargetMachineKey] = useState<string | null>(null);
  const [mobileTab, setMobileTab] = useState<MobileTabId>('devices');
  const [kindFilter, setKindFilter] = useState<KindFilterId>('all');
  const [groupFilter, setGroupFilter] = useState<string>('all');

  const [streamTarget, setStreamTarget] = useState<StreamAssetTarget | null>(null);
  const [launchingNativeId, setLaunchingNativeId] = useState<string | null>(null);
  const [rdpModalState, setRdpModalState] = useState<{
    asset: AssetSummary;
    defaults?: RdpModalDefaults;
    initialError?: string;
  } | null>(null);
  const [androidAppsAsset, setAndroidAppsAsset] = useState<AssetSummary | null>(null);
  const [addAssetModal, setAddAssetModal] = useState<{
    open: boolean;
    kind: string;
    port: string;
  }>({ open: false, kind: 'mysql', port: '3306' });
  const [showSshConfigImport, setShowSshConfigImport] = useState(false);
  const [mintedKey, setMintedKey] = useState<MintedKeyInfo | null>(null);

  const [controlAssets, setControlAssets] = useState<Record<string, boolean>>({});
  const [opsModeAssets, setOpsModeAssets] = useState<Record<string, AssetOpsPaneMode>>({});
  const [mountedOpsPanes, setMountedOpsPanes] = useState<Record<string, AssetOpsLaunchMode[]>>({});
  const [networkSubTab, setNetworkSubTab] = useState<NetworkSubTabId>('exit');
  const [aiSubTab, setAiSubTab] = useState<AiSubTabId>('acp');
  const [securitySubTab, setSecuritySubTab] = useState<SecuritySubTabId>('credentials');
  const [pendingApprovals, setPendingApprovals] = useState<PendingApprovalCard[]>([]);

  const prefs = useStreamPreferences();
  const session = useMoraLinkSession({
    localToken,
    desktopLocalToken,
    isDesktopUnified,
    isLanRemoteMode,
    lanRemoteBoot,
    isLocalMobileMode,
    notify,
    onLoggedOut: () => {
      setTabs([{ type: 'system', id: 'welcome', title: '全部资产' }]);
      setActiveTabId('welcome');
      setTabHistory({ stack: [{ tabId: 'welcome' }], index: 0 });
      setMountedOpsPanes({});
      setOpsModeAssets({});
      setControlAssets({});
      setGroupFilter('all');
      setFleetAcpCountOverride(null);
      setPendingApprovals([]);
    },
  });

  // ── Viewport, Android back, ACP badge & global keyboard shortcuts ───────────
  useEffect(() => {
    const onResize = () => setIsCompactViewport(window.innerWidth < 768);
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  useEffect(() => {
    getNativeMobileBridge()?.setSystemBarTheme?.(theme.mode === 'dark');
    setNativeWindowTheme(theme.mode);
  }, [theme.mode]);

  useEffect(() => {
    if (!isMobileShell || activeTabId === 'welcome') return;
    window.__astmoraHandleBack = () => {
      if (streamTarget) {
        setStreamTarget(null);
        return true;
      }
      if (androidAppsAsset) {
        setAndroidAppsAsset(null);
        return true;
      }
      if (rdpModalState) {
        setRdpModalState(null);
        return true;
      }
      setActiveTabId('welcome');
      return true;
    };
    return () => {
      delete window.__astmoraHandleBack;
    };
  }, [isMobileShell, activeTabId, streamTarget, androidAppsAsset, rdpModalState]);

  useEffect(() => {
    if (typeof session.localNodeStatus?.acp_available_count === 'number') {
      setLocalAcpAvailableCount(session.localNodeStatus.acp_available_count);
    }
  }, [session.localNodeStatus?.acp_available_count]);

  const localAcpSupported = Boolean(
    session.localNodeStatus?.acp_supported || isDesktopUnified || isLanRemoteMode,
  );

  const toggleAcpTab = useCallback(() => {
    if (activeTabId === 'ai' && aiSubTab === 'acp') {
      setActiveTabId('welcome');
      return;
    }
    setAiSubTab('acp');
    setTabs((prev) =>
      prev.some((t) => t.id === 'ai')
        ? prev
        : [...prev, { type: 'system', id: 'ai', title: SYSTEM_TAB_TITLES.ai }],
    );
    setActiveTabId('ai');
  }, [activeTabId, aiSubTab]);

  // Global desktop keyboard shortcuts (Ctrl+K / Ctrl+B / Ctrl+Shift+A / Ctrl+Shift+W / Ctrl+Tab / Ctrl+1..9)
  // Always skip inside xterm / inputs / stream so terminal & editing keys (e.g. Ctrl+W, Ctrl+R) are never hijacked.
  const shortcutsAllowedRef = useRef(false);
  shortcutsAllowedRef.current = session.authed && !streamTarget;
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const activeTabIdRef = useRef(activeTabId);
  activeTabIdRef.current = activeTabId;
  const tabHistoryRef = useRef(tabHistory);
  tabHistoryRef.current = tabHistory;

  const resolveHistoryEntry = useCallback(
    (tabId: string): TabHistoryEntry => {
      const tab = tabs.find((t) => t.id === tabId);
      if (tab?.type !== 'asset') {
        if (tabId === 'network') return { tabId, subTab: networkSubTab };
        if (tabId === 'ai') return { tabId, subTab: aiSubTab };
        if (tabId === 'security') return { tabId, subTab: securitySubTab };
        return { tabId };
      }
      if (controlAssets[tab.assetId]) return { tabId, opsMode: 'control' };
      const asset = session.assets.find((a) => a.id === tab.assetId);
      if (!asset) {
        const explicit = opsModeAssets[tab.assetId];
        return explicit ? { tabId, opsMode: explicit } : { tabId };
      }
      const explicit = opsModeAssets[tab.assetId];
      const mode: AssetOpsPaneMode = explicit
        ? explicit
        : asset.kind === 'ssh'
          ? 'ssh'
          : asset.kind === 'mysql' || asset.kind === 'postgres' || asset.kind === 'sqlite'
            ? 'mysql'
            : asset.kind === 'redis'
              ? 'redis'
              : asset.kind === 'docker'
                ? 'docker'
                : asset.kind === 's3'
                  ? 's3'
                  : asset.kind === 'elasticsearch'
                    ? 'elasticsearch'
                    : 'overview';
      return { tabId, opsMode: mode };
    },
    [
      tabs,
      session.assets,
      opsModeAssets,
      controlAssets,
      networkSubTab,
      aiSubTab,
      securitySubTab,
    ],
  );

  // Keep opened ops workbenches mounted for the lifetime of their tab even when switching to overview/control,
  // and cleanly dispose closed tabs' view & keep-alive state.
  useEffect(() => {
    const openAssetIds = new Set(
      tabs.filter((t): t is Extract<ActiveTab, { type: 'asset' }> => t.type === 'asset').map((t) => t.assetId),
    );
    setMountedOpsPanes((prev) => {
      let changed = false;
      const next: Record<string, AssetOpsLaunchMode[]> = {};
      for (const [assetId, list] of Object.entries(prev)) {
        if (openAssetIds.has(assetId)) {
          next[assetId] = list;
        } else {
          changed = true;
        }
      }
      for (const assetId of openAssetIds) {
        if (controlAssets[assetId]) continue;
        const asset = session.assets.find((a) => a.id === assetId);
        if (!asset) continue;
        const explicit = opsModeAssets[assetId];
        const mode: AssetOpsPaneMode = explicit
          ? explicit
          : asset.kind === 'ssh'
            ? 'ssh'
            : asset.kind === 'mysql' || asset.kind === 'postgres' || asset.kind === 'sqlite'
              ? 'mysql'
              : asset.kind === 'redis'
                ? 'redis'
                : asset.kind === 'docker'
                  ? 'docker'
                  : asset.kind === 's3'
                    ? 's3'
                    : asset.kind === 'elasticsearch'
                      ? 'elasticsearch'
                      : 'overview';
        if (isOpsLaunchMode(mode)) {
          const curList = next[assetId] ?? [];
          if (!curList.includes(mode)) {
            next[assetId] = [...curList, mode];
            changed = true;
          }
        }
      }
      return changed ? next : prev;
    });
    setOpsModeAssets((prev) => {
      const keys = Object.keys(prev);
      if (keys.every((k) => openAssetIds.has(k))) return prev;
      const next: Record<string, AssetOpsPaneMode> = {};
      for (const k of keys) {
        if (openAssetIds.has(k)) next[k] = prev[k]!;
      }
      return next;
    });
    setControlAssets((prev) => {
      const keys = Object.keys(prev);
      if (keys.every((k) => openAssetIds.has(k))) return prev;
      const next: Record<string, boolean> = {};
      for (const k of keys) {
        if (openAssetIds.has(k)) next[k] = prev[k]!;
      }
      return next;
    });
  }, [tabs, session.assets, opsModeAssets, controlAssets]);

  useEffect(() => {
    const openIds = new Set(tabs.map((t) => t.id));
    const curEntry = resolveHistoryEntry(activeTabId);
    const isHistoryJump = skipNextHistoryPushRef.current;
    skipNextHistoryPushRef.current = false;
    setTabHistory((prev) => {
      const cleaned: TabHistoryEntry[] = [];
      let nextIdx = -1;
      for (let i = 0; i < prev.stack.length; i++) {
        const entry = prev.stack[i]!;
        if (!openIds.has(entry.tabId)) continue;
        const last = cleaned[cleaned.length - 1];
        if (!historyEntriesEqual(last, entry)) {
          cleaned.push(entry);
        }
        if (i <= prev.index) {
          nextIdx = cleaned.length - 1;
        }
      }
      if (cleaned.length === 0) {
        cleaned.push(openIds.has(curEntry.tabId) ? curEntry : { tabId: 'welcome' });
        nextIdx = 0;
      }
      if (nextIdx < 0) nextIdx = 0;
      const atIdx = cleaned[nextIdx];
      const matchesCurrent = historyEntriesEqual(atIdx, curEntry);
      if (!isHistoryJump && !matchesCurrent && openIds.has(curEntry.tabId)) {
        const truncated = cleaned.slice(0, nextIdx + 1);
        const tail = truncated[truncated.length - 1];
        if (!historyEntriesEqual(tail, curEntry)) {
          truncated.push(curEntry);
        }
        const capped = truncated.length > 50 ? truncated.slice(truncated.length - 50) : truncated;
        return { stack: capped, index: capped.length - 1 };
      }
      if (
        cleaned.length === prev.stack.length &&
        nextIdx === prev.index &&
        cleaned.every((item, i) => historyEntriesEqual(item, prev.stack[i]))
      ) {
        return prev;
      }
      return { stack: cleaned, index: nextIdx };
    });
  }, [tabs, activeTabId, resolveHistoryEntry]);

  const applyHistoryEntry = useCallback((entry: TabHistoryEntry) => {
    skipNextHistoryPushRef.current = true;
    if (entry.tabId.startsWith('asset:') && entry.opsMode) {
      const assetId = entry.tabId.slice('asset:'.length);
      if (entry.opsMode === 'control') {
        setControlAssets((prev) => (prev[assetId] ? prev : { ...prev, [assetId]: true }));
      } else {
        const nextMode = entry.opsMode;
        setControlAssets((prev) => (prev[assetId] ? { ...prev, [assetId]: false } : prev));
        setOpsModeAssets((prev) =>
          prev[assetId] === nextMode ? prev : { ...prev, [assetId]: nextMode },
        );
      }
    } else if (entry.tabId === 'network' && entry.subTab) {
      setNetworkSubTab(entry.subTab as NetworkSubTabId);
    } else if (entry.tabId === 'ai' && entry.subTab) {
      setAiSubTab(entry.subTab as AiSubTabId);
    } else if (entry.tabId === 'security' && entry.subTab) {
      setSecuritySubTab(entry.subTab as SecuritySubTabId);
    }
    setActiveTabId(entry.tabId);
  }, []);

  const goBackTab = useCallback(() => {
    const { stack, index } = tabHistoryRef.current;
    const openIds = new Set(tabsRef.current.map((t) => t.id));
    for (let i = index - 1; i >= 0; i--) {
      const entry = stack[i]!;
      if (openIds.has(entry.tabId)) {
        setTabHistory({ stack, index: i });
        applyHistoryEntry(entry);
        return;
      }
    }
  }, [applyHistoryEntry]);

  const goForwardTab = useCallback(() => {
    const { stack, index } = tabHistoryRef.current;
    const openIds = new Set(tabsRef.current.map((t) => t.id));
    for (let i = index + 1; i < stack.length; i++) {
      const entry = stack[i]!;
      if (openIds.has(entry.tabId)) {
        setTabHistory({ stack, index: i });
        applyHistoryEntry(entry);
        return;
      }
    }
  }, [applyHistoryEntry]);

  useEffect(() => {
    const onMouseUp = (e: MouseEvent) => {
      if (!shortcutsAllowedRef.current) return;
      if (e.button === 3) {
        e.preventDefault();
        goBackTab();
      } else if (e.button === 4) {
        e.preventDefault();
        goForwardTab();
      }
    };
    window.addEventListener('mouseup', onMouseUp);
    return () => window.removeEventListener('mouseup', onMouseUp);
  }, [goBackTab, goForwardTab]);

  useEffect(() => {
    return subscribeNativeNavKey((dir) => {
      if (!shortcutsAllowedRef.current) return;
      if (dir === 'back') goBackTab();
      else if (dir === 'forward') goForwardTab();
    });
  }, [goBackTab, goForwardTab]);

  const closeTabRef = useRef<(id: string) => void>(() => {});
  closeTabRef.current = closeTab;
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!shortcutsAllowedRef.current) return;
      const target = e.target as HTMLElement | null;
      if (target?.closest('.xterm, input, textarea, select, [contenteditable="true"]')) {
        return;
      }
      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();
      if (mod && !e.shiftKey && !e.altKey && key === 'k') {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      } else if (mod && !e.shiftKey && !e.altKey && key === 'b') {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      } else if (mod && e.shiftKey && !e.altKey && key === 'a') {
        e.preventDefault();
        toggleAcpTab();
      } else if (mod && e.shiftKey && !e.altKey && key === 'w') {
        if (activeTabIdRef.current !== 'welcome') {
          e.preventDefault();
          closeTabRef.current(activeTabIdRef.current);
        }
      } else if (e.altKey && !mod && !e.shiftKey && e.key === 'ArrowLeft') {
        e.preventDefault();
        goBackTab();
      } else if (e.altKey && !mod && !e.shiftKey && e.key === 'ArrowRight') {
        e.preventDefault();
        goForwardTab();
      } else if (e.ctrlKey && !e.metaKey && !e.altKey && e.key === 'Tab') {
        const list = tabsRef.current;
        if (list.length > 1) {
          e.preventDefault();
          const idx = list.findIndex((t) => t.id === activeTabIdRef.current);
          const delta = e.shiftKey ? -1 : 1;
          const next = list[(Math.max(0, idx) + delta + list.length) % list.length];
          if (next) setActiveTabId(next.id);
        }
      } else if (mod && !e.shiftKey && !e.altKey && e.key >= '1' && e.key <= '9') {
        const list = tabsRef.current;
        const num = Number(e.key);
        const picked = num === 9 ? list[list.length - 1] : list[num - 1];
        if (picked) {
          e.preventDefault();
          setActiveTabId(picked.id);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [toggleAcpTab, goBackTab, goForwardTab]);

  // Support deep-link `http://127.0.0.1:16889/?open_rdp=<asset_id>&port=3389&username=...`
  useEffect(() => {
    if (!session.assets.length) return;
    const params = new URLSearchParams(window.location.search);
    const openRdpId = params.get('open_rdp');
    if (!openRdpId) return;
    const matched = session.assets.find((a) => a.id === openRdpId);
    if (!matched) return;
    openRdpModal(matched, {
      port: params.get('port') || undefined,
      username: params.get('username') || undefined,
      domain: params.get('domain') || undefined,
      credentialId: params.get('credential_id') || undefined,
    });
    window.history.replaceState({}, '', window.location.pathname);
  }, [session.assets]);

  // ── Capability checks & navigation helpers ──────────────────────────────────
  const clientIsLocal = Boolean(session.localNodeStatus?.client_is_local);
  const viewerSupported = Boolean(session.localNodeStatus?.viewer_supported);
  const nativeViewers = session.localNodeStatus?.native_viewers ?? [];
  const hasNativeStream = clientIsLocal && nativeViewers.includes('moralink');
  const hasNativeRdp = clientIsLocal && nativeViewers.includes('rdp');
  const preferWebControl = !clientIsLocal || !viewerSupported;

  function isLanHostAsset(asset: AssetSummary): boolean {
    if (asset.id === '__lan_host__') return true;
    if (!asset.is_primary_node) return false;
    if (!session.localNodeStatus) return false;
    if (asset.host_node_id && session.localNodeStatus.self_node_id) {
      return asset.host_node_id === session.localNodeStatus.self_node_id;
    }
    if (asset.virtual_ip && session.localNodeStatus.self_virtual_ip) {
      return asset.virtual_ip === session.localNodeStatus.self_virtual_ip;
    }
    return false;
  }

  function isSelfLoopAsset(asset: AssetSummary): boolean {
    if (!asset.is_primary_node && asset.id !== '__lan_host__') return false;
    if (
      isLocalMobileMode &&
      session.localMobileNodeId &&
      asset.host_node_id === session.localMobileNodeId
    ) {
      return true;
    }
    const isSameHostContext = clientIsLocal || (isLanRemoteMode && session.lanSameHost);
    if (!isSameHostContext) return false;
    return isLanHostAsset(asset);
  }

  function hasBuiltinStream(asset: AssetSummary): boolean {
    return asset.actions.some((act) => act.name === 'stream.moralink');
  }

  function supportsRdp(asset: AssetSummary): boolean {
    if (asset.kind === 'phone' || asset.kind === 'tablet') return false;
    const prof = remoteProfile(asset);
    if (prof === 'android' || prof === 'harmony') return false;
    if (asset.target_port === 3389) return true;
    if (!asset.is_primary_node) return false;
    return prof !== null;
  }

  function isAndroidPhoneAsset(asset: AssetSummary): boolean {
    return remoteProfile(asset) === 'android';
  }

  function openSystemTab(id: SystemViewId) {
    const resolved = resolveSystemViewTarget(id, isServerConsole);
    if (resolved.networkSubTab) {
      setNetworkSubTab(resolved.networkSubTab);
    } else if (resolved.tabId === 'network' && isServerConsole) {
      setNetworkSubTab((cur) => (cur === 'gateway' || cur === 'topology' ? cur : 'gateway'));
    }
    if (resolved.aiSubTab) {
      setAiSubTab(resolved.aiSubTab);
    }
    if (resolved.securitySubTab) {
      setSecuritySubTab(resolved.securitySubTab);
    }
    setTabs((prev) =>
      prev.some((t) => t.id === resolved.tabId)
        ? prev
        : [
            ...prev,
            {
              type: 'system',
              id: resolved.tabId,
              title: SYSTEM_TAB_TITLES[resolved.tabId],
            },
          ],
    );
    setActiveTabId(resolved.tabId);
    if (isMobileShell) setSidebarOpen(false);
    if (resolved.tabId === 'security') void session.refreshCredentials();
  }

  function openAssetAcp(asset: AssetSummary) {
    const targetKey = localAcpSupported && isLanHostAsset(asset) ? 'local' : asset.id;
    setAcpTargetMachineKey(targetKey);
    openSystemTab('acp');
  }

  function openAssetTab(asset: AssetSummary) {
    const tabId = `asset:${asset.id}`;
    setTabs((prev) =>
      prev.some((t) => t.id === tabId)
        ? prev
        : [...prev, { type: 'asset', id: tabId, title: asset.name, assetId: asset.id }],
    );
    setActiveTabId(tabId);
    if (isMobileShell) setSidebarOpen(false);
  }

  function closeTab(id: string) {
    if (id === 'welcome') return;
    if (id === 'ai') setFleetAcpCountOverride(null);
    setTabs((prev) => {
      const idx = prev.findIndex((t) => t.id === id);
      const next = prev.filter((t) => t.id !== id);
      if (activeTabId === id) {
        const fallback = next[Math.max(0, idx - 1)] ?? next[0];
        setActiveTabId(fallback?.id ?? 'welcome');
      }
      return next;
    });
  }

  function closeOtherTabs(keepId: string) {
    if (keepId !== 'ai') {
      setFleetAcpCountOverride(null);
    }
    setTabs((prev) => prev.filter((t) => t.id === 'welcome' || t.id === keepId));
    setActiveTabId(keepId);
  }

  function closeRightTabs(fromId: string) {
    setTabs((prev) => {
      const idx = prev.findIndex((t) => t.id === fromId);
      if (idx < 0) return prev;
      const removed = prev.slice(idx + 1).filter((t) => t.id !== 'welcome');
      if (removed.some((t) => t.id === 'ai')) {
        setFleetAcpCountOverride(null);
      }
      if (removed.some((t) => t.id === activeTabId)) {
        setActiveTabId(fromId);
      }
      return prev.filter((t, i) => i <= idx || t.id === 'welcome');
    });
  }

  function closeAllTabs() {
    setFleetAcpCountOverride(null);
    setTabs((prev) => {
      const welcome = prev.filter((t) => t.id === 'welcome');
      return welcome.length > 0
        ? welcome
        : [{ type: 'system', id: 'welcome', title: '全部资产' }];
    });
    setActiveTabId('welcome');
  }

  function effectiveAssetViewMode(asset: AssetSummary): AssetOpsPaneMode {
    const explicit = opsModeAssets[asset.id];
    if (explicit) return explicit;
    if (asset.kind === 'ssh') return 'ssh';
    if (asset.kind === 'mysql' || asset.kind === 'postgres' || asset.kind === 'sqlite') {
      return 'mysql';
    }
    if (asset.kind === 'redis') return 'redis';
    if (asset.kind === 'docker') return 'docker';
    if (asset.kind === 's3') return 's3';
    if (asset.kind === 'elasticsearch') return 'elasticsearch';
    return 'overview';
  }

  function openAssetOps(asset: AssetSummary, mode: AssetOpsLaunchMode) {
    setControlAssets((prev) => ({ ...prev, [asset.id]: false }));
    setOpsModeAssets((prev) => ({ ...prev, [asset.id]: mode }));
    openAssetTab(asset);
  }

  function openQuickAdd(kind = 'mysql', port = '3306') {
    setAddAssetModal({ open: true, kind, port });
  }

  function openRdpModal(
    asset: AssetSummary,
    defaults?: RdpModalDefaults,
    initialError?: string,
  ) {
    if (isSelfLoopAsset(asset)) {
      notify('为防止本机控制本机陷入死循环，已禁止对当前本机发起 RDP 远控', 'error');
      return;
    }
    if (!supportsRdp(asset)) {
      notify('手机设备不支持系统 RDP，请使用原生串流或 Web 串流', 'error');
      return;
    }
    setRdpModalState({ asset, defaults, initialError });
  }

  // ── Remote control & streaming wrappers ─────────────────────────────────────
  function buildStreamTarget(
    asset: AssetSummary,
    opts?: { streamPort?: number; title?: string },
  ): StreamAssetTarget {
    return buildAssetStreamTarget(asset, prefs, isSelfLoopAsset(asset), opts);
  }

  function openAssetControl(asset: AssetSummary) {
    if (isSelfLoopAsset(asset)) {
      notify(
        '为防止本机控制本机陷入死循环，已禁止在本机浏览器远控当前设备；请从其他电脑/手机通过局域网 Web 访问控制',
        'error',
      );
      return;
    }
    openAssetTab(asset);
    setControlAssets((prev) => ({ ...prev, [asset.id]: true }));
  }

  function openWebStream(
    asset: AssetSummary,
    opts?: { streamPort?: number; title?: string; newTab?: boolean; inline?: boolean },
  ) {
    if (isSelfLoopAsset(asset)) {
      notify(
        '为防止本机控制本机陷入死循环，已禁止在本机浏览器串流当前设备；请从其他电脑/手机通过局域网 Web 访问控制',
        'error',
      );
      return;
    }
    launchWebStreamAction({
      asset,
      baseTarget: buildStreamTarget(asset, opts),
      isLocalMobileMode,
      isCompactViewport,
      opts,
      onSetInlineTarget: setStreamTarget,
      onNotify: notify,
    });
  }

  function openSmartWebControl(asset: AssetSummary) {
    if (isSelfLoopAsset(asset)) {
      notify(
        '为防止本机控制本机陷入死循环，已禁止在本机浏览器远控当前设备；请从其他电脑/手机通过局域网 Web 访问控制',
        'error',
      );
      return;
    }
    if (hasBuiltinStream(asset) && !isLocalMobileMode) {
      openWebStream(asset);
    } else {
      openAssetControl(asset);
    }
  }

  function openAndroidNativeViewer(asset: AssetSummary, portOverride?: number) {
    return launchAndroidNativeViewerAction({
      asset,
      portOverride,
      isLocalMobileMode,
      localToken,
      prefs,
      onFallbackWebControl: openSmartWebControl,
      onNotify: notify,
    });
  }

  function openAndroidNativeTrackpad(asset: AssetSummary, portOverride?: number) {
    return launchAndroidNativeTrackpadAction({
      asset,
      portOverride,
      isLocalMobileMode,
      localToken,
      onNotify: notify,
    });
  }

  function launchNativeRemote(
    asset: AssetSummary,
    mode: 'moralink' | 'rdp' = 'moralink',
    opts?: NativeRemoteOptions,
  ) {
    return launchNativeRemoteAction({
      asset,
      mode,
      opts,
      desktopLocalToken,
      accessKey: session.accessKey,
      isSelfLoop: isSelfLoopAsset(asset),
      supportsRdp: supportsRdp(asset),
      prefs,
      onNeedRdpCredentials: (target, msg) => openRdpModal(target, undefined, msg),
      onLaunchingChange: setLaunchingNativeId,
      onNotify: notify,
    });
  }

  // ── Derived asset lists & active layout flags ───────────────────────────────
  const isServerConsole =
    !isDesktopUnified && !isLanRemoteMode && !clientIsLocal && !isLocalMobileMode;

  const effectiveServerUrl = (
    session.localNodeStatus?.server_url ||
    session.desktopServerUrl ||
    window.location.origin
  ).replace(/\/+$/, '');
  const serverConsoleUrl = resolveServerConsoleUrl(session.health, effectiveServerUrl);

  const openServerConsole = (opts?: {
    tab?: SystemViewId;
    action?: 'add_asset' | 'ssh_import';
  }) => {
    if (opts?.tab) openSystemTab(opts.tab);
    if (opts?.action === 'add_asset') openQuickAdd('ssh', '22');
    else if (opts?.action === 'ssh_import') setShowSshConfigImport(true);
    else if (!opts?.tab) openSystemTab('welcome');
  };

  // Support deep-links `/?tab=credentials` or `/?action=add_asset|ssh_import`
  useEffect(() => {
    if (!session.authed) return;
    const params = new URLSearchParams(window.location.search);
    const tabParam = params.get('tab');
    const actionParam = params.get('action');
    if (!tabParam && !actionParam) return;
    if (tabParam && ALLOWED_DEEP_LINK_TABS.includes(tabParam as SystemViewId)) {
      openSystemTab(tabParam as SystemViewId);
    }
    if (actionParam === 'add_asset') {
      openQuickAdd('ssh', '22');
    } else if (actionParam === 'ssh_import') {
      setShowSshConfigImport(true);
    }
    params.delete('tab');
    params.delete('action');
    const nextSearch = params.toString();
    const nextUrl = `${window.location.pathname}${nextSearch ? `?${nextSearch}` : ''}${window.location.hash}`;
    window.history.replaceState({}, '', nextUrl);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session.authed, isServerConsole]);

  const deepLinkContextRef = useRef({
    authed: false,
    assets: session.assets,
    openSystemTab: (_id: SystemViewId) => {},
    openQuickAdd: (_kind?: string, _port?: string) => {},
    openRdpModal: (_asset: AssetSummary, _defaults?: RdpModalDefaults, _initialError?: string) => {},
  });
  deepLinkContextRef.current = {
    authed: session.authed,
    assets: session.assets,
    openSystemTab,
    openQuickAdd,
    openRdpModal,
  };

  useEffect(() => {
    return subscribeNativeDeepLink((rawUrl) => {
      const ctx = deepLinkContextRef.current;
      if (!ctx.authed) return false;
      let parsed: URL;
      try {
        parsed = new URL(rawUrl, window.location.origin);
      } catch {
        return false;
      }
      const params = parsed.searchParams;
      const tabParam = params.get('tab');
      const actionParam = params.get('action');
      const openRdpId = params.get('open_rdp');
      if (!tabParam && !actionParam && !openRdpId) {
        return parsed.origin === window.location.origin && parsed.pathname === window.location.pathname;
      }
      let handled = false;
      if (tabParam && ALLOWED_DEEP_LINK_TABS.includes(tabParam as SystemViewId)) {
        ctx.openSystemTab(tabParam as SystemViewId);
        handled = true;
      }
      if (actionParam === 'add_asset') {
        ctx.openQuickAdd('ssh', '22');
        handled = true;
      } else if (actionParam === 'ssh_import') {
        setShowSshConfigImport(true);
        handled = true;
      }
      if (openRdpId) {
        const matched = ctx.assets.find((a) => a.id === openRdpId);
        if (matched) {
          ctx.openRdpModal(matched, {
            port: params.get('port') || undefined,
            username: params.get('username') || undefined,
            domain: params.get('domain') || undefined,
            credentialId: params.get('credential_id') || undefined,
          });
          handled = true;
        }
      }
      return handled;
    });
  }, []);

  const allTags = useMemo(() => collectAllTags(session.assets), [session.assets]);

  const terminalNodes = useMemo(
    () => session.assets.filter((a) => a.is_primary_node && a.host_node_id),
    [session.assets],
  );
  const welcomeVisibleAssets = useMemo(() => {
    return session.assets.filter((a) => {
      if (kindFilter === 'all') return true;
      if (kindFilter === 'windows') {
        return a.is_primary_node && normalizePlatform(a.host_platform, a.kind) === 'windows';
      }
      if (kindFilter === 'linux') {
        return a.is_primary_node && normalizePlatform(a.host_platform, a.kind) === 'linux';
      }
      if (kindFilter === 'ssh') {
        return a.kind === 'ssh' || (!a.is_primary_node && a.kind === 'server');
      }
      if (kindFilter === 'tablet') {
        return a.is_primary_node && a.kind === 'tablet';
      }
      if (kindFilter === 'phone') {
        const p = normalizePlatform(a.host_platform, a.kind);
        return (
          a.is_primary_node &&
          a.kind !== 'tablet' &&
          (p === 'android' || p === 'harmonyos' || a.kind === 'phone')
        );
      }
      if (kindFilter === 'db') {
        return (
          a.kind === 'mysql' ||
          a.kind === 'postgres' ||
          a.kind === 'sqlite' ||
          a.kind === 'redis' ||
          a.kind === 'elasticsearch'
        );
      }
      return (
        !a.is_primary_node &&
        a.kind !== 'ssh' &&
        a.kind !== 'server' &&
        a.kind !== 'mysql' &&
        a.kind !== 'postgres' &&
        a.kind !== 'sqlite' &&
        a.kind !== 'redis' &&
        a.kind !== 'elasticsearch'
      );
    });
  }, [session.assets, kindFilter]);

  const totalAcpAvailableCount = useMemo(() => {
    if (fleetAcpCountOverride !== null) return fleetAcpCountOverride;
    let total = localAcpSupported ? localAcpAvailableCount : 0;
    for (const a of session.assets) {
      if (!a.is_primary_node || !a.online) continue;
      if (localAcpSupported && isLanHostAsset(a)) continue;
      if (Array.isArray(a.acp_agents)) {
        total += a.acp_agents.filter((ag) => ag.available).length;
      }
    }
    return total;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    fleetAcpCountOverride,
    localAcpSupported,
    localAcpAvailableCount,
    session.assets,
    session.localNodeStatus?.self_node_id,
    session.localNodeStatus?.self_virtual_ip,
  ]);

  const activeTab = tabs.find((t) => t.id === activeTabId) ?? tabs[0];
  const inspectedAsset =
    activeTab?.type === 'asset'
      ? session.assets.find((a) => a.id === activeTab.assetId) ?? null
      : null;
  const mysqlAssets = useMemo(
    () => session.assets.filter((a) => a.kind === 'mysql'),
    [session.assets],
  );
  const sshAssets = useMemo(
    () => session.assets.filter((a) => supportsSshWorkbench(a)),
    [session.assets],
  );
  const activeOpsPane: AssetOpsPaneMode =
    activeTab?.type === 'asset' && inspectedAsset && !controlAssets[inspectedAsset.id]
      ? effectiveAssetViewMode(inspectedAsset)
      : 'overview';
  const isFullHeightPane =
    (!isMobileShell && activeTab?.id === 'welcome') ||
    activeTab?.id === 'network' ||
    activeTab?.id === 'ai' ||
    activeTab?.id === 'security' ||
    activeTab?.id === 'cluster' ||
    (activeTab?.type === 'asset' &&
      Boolean(inspectedAsset) &&
      (Boolean(inspectedAsset && controlAssets[inspectedAsset.id]) ||
        activeOpsPane === 'ssh' ||
        activeOpsPane === 'mysql' ||
        activeOpsPane === 'redis' ||
        activeOpsPane === 'docker' ||
        activeOpsPane === 's3' ||
        activeOpsPane === 'elasticsearch'));

  let content: ReactNode;

  // ── Standalone Web Stream Popup (`?web_control=<asset_id>`) ─────────────────
  if (standaloneStreamTarget && session.authed && (session.accessKey || isLanRemoteMode)) {
    content = (
      <ErrorBoundary title="远程串流视图异常">
        <Suspense fallback={<LazyPaneFallback />}>
          <WebStreamViewer
            key={`${standaloneStreamTarget.assetId}:${standaloneStreamTarget.streamPort ?? ''}`}
            target={standaloneStreamTarget}
            accessKey={session.accessKey === '__lan_cookie__' ? '' : session.accessKey}
            clientIsLocal={clientIsLocal}
            standalone
            onClose={() => {
              window.close();
              window.location.href = window.location.pathname;
            }}
          />
        </Suspense>
      </ErrorBoundary>
    );
  } else if (isLanRemoteMode && !session.authed) {
    // ── LAN Remote Unlock Screen (Computer B accessing Computer A over LAN) ──
    content = (
      <DesktopLanUnlockView
        hostName={session.lanHostName}
        sameHost={session.lanSameHost}
        authError={session.authError}
        submitting={session.submitting}
        onUnlock={session.handleLanUnlock}
        theme={theme}
      />
    );
  } else if (!session.authed && !isLocalMobileMode) {
    // ── LoginView (Native Desktop Split Auth Window) ──────────────────────────
    content = (
      <DesktopLoginView
        isDesktopUnified={isDesktopUnified}
        localNodeStatus={session.localNodeStatus}
        health={session.health}
        loginTab={session.loginTab}
        onLoginTabChange={(tab) => {
          session.setLoginTab(tab);
          session.setAuthError('');
        }}
        desktopServerUrl={session.desktopServerUrl}
        onDesktopServerUrlChange={session.setDesktopServerUrl}
        username={session.username}
        onUsernameChange={session.setUsername}
        password={session.password}
        onPasswordChange={session.setPassword}
        keyInput={session.keyInput}
        onKeyInputChange={session.setKeyInput}
        authError={session.authError}
        submitting={session.submitting}
        onPasswordLogin={session.handlePasswordLogin}
        onKeyLogin={session.handleKeyLogin}
        theme={theme}
      />
    );
  } else {
    // ── Main Authenticated Shell (Desktop Workbench / MobileShell) ────────────
    const showDedicatedMobileRoot = isMobileShell && activeTabId === 'welcome';

    const handleRefreshAll = () => {
      void session.refreshHealth();
      void session.refreshAssets();
      void session.refreshGroups();
      session.refreshAndroidHostStatus();
    };

    const handleRefreshAssetsAndGroups = async () => {
      await Promise.all([session.refreshAssets(), session.refreshGroups()]);
    };

    content = (
      <div className="fixed inset-0 flex h-[100dvh] w-full flex-col overflow-hidden bg-background text-foreground">
      {showDedicatedMobileRoot ? (
        <MobileShellContainer
          isLocalMobileMode={isLocalMobileMode}
          clientIsLocal={clientIsLocal}
          accessKey={session.accessKey}
          localToken={localToken}
          desktopLocalToken={desktopLocalToken}
          health={session.health}
          localMode={session.localMode}
          localMobileNodeId={session.localMobileNodeId}
          localMobileNodeCode={session.localMobileNodeCode}
          localMobileVip={session.localMobileVip}
          localMobileVpnActive={session.localMobileVpnActive}
          localNodeRunning={session.localNodeRunning}
          mobileHasKey={session.mobileHasKey}
          androidHostStatus={session.androidHostStatus}
          loading={session.loading}
          assets={session.assets}
          groups={session.groups}
          groupFilter={groupFilter}
          onGroupFilterChange={setGroupFilter}
          activeTabId={activeTabId}
          activeTabTitle={activeTab?.title || 'MoraLink'}
          mobileTab={mobileTab}
          onMobileTabChange={setMobileTab}
          qualityPreset={prefs.mobileQualityPreset}
          onQualityPresetChange={prefs.updateMobileQualityPreset}
          targetFps={prefs.mobileTargetFps}
          onTargetFpsChange={prefs.updateMobileTargetFps}
          autoResolution={prefs.autoResolution}
          onToggleAutoResolution={prefs.toggleAutoResolution}
          fitMode={prefs.streamFitMode}
          onFitModeChange={prefs.updateStreamFitMode}
          streamAudioMode={prefs.streamAudioMode}
          onToggleAudioMode={prefs.toggleMobileAudioMode}
          streamPrefs={prefs}
          theme={theme}
          mobileLoginServer={session.mobileLoginServer}
          onMobileLoginServerChange={session.setMobileLoginServer}
          mobileLoginUser={session.mobileLoginUser}
          onMobileLoginUserChange={session.setMobileLoginUser}
          mobileLoginPass={session.mobileLoginPass}
          onMobileLoginPassChange={session.setMobileLoginPass}
          onMobileHasKeyChange={session.setMobileHasKey}
          joinServer={session.joinServer}
          onJoinServerChange={session.setJoinServer}
          joinKey={session.joinKey}
          onJoinKeyChange={session.setJoinKey}
          joinName={session.joinName}
          onJoinNameChange={session.setJoinName}
          onLocalNodeRunningChange={session.setLocalNodeRunning}
          isSelfLoopAsset={isSelfLoopAsset}
          hasBuiltinStream={hasBuiltinStream}
          supportsRdp={supportsRdp}
          onConnectNativeViewer={openAndroidNativeViewer}
          onConnectNativeTrackpad={openAndroidNativeTrackpad}
          onConnectWebControl={openSmartWebControl}
          onOpenAndroidApps={(a) => setAndroidAppsAsset(a)}
          onOpenRdp={(a) => openRdpModal(a)}
          onOpenAssetDetail={openAssetTab}
          onOpenSystemView={openSystemTab}
          onBackToHome={() => setActiveTabId('welcome')}
          onRefreshHealth={session.refreshHealth}
          onRefreshAssets={async () => {
            const ok = await session.refreshAssets();
            if (ok) void session.refreshGroups();
            return ok;
          }}
          onRefreshAndroidHostStatus={session.refreshAndroidHostStatus}
          onCopyText={(id, val) => void copyText(id, val)}
          onNotify={notify}
          onLogout={session.handleLogout}
          pendingApprovalsCount={pendingApprovals.length}
        />
      ) : (
        <>
          <NativeTopResizeStrip />
          {isMobileShell ? (
            <MobileSubPageHeader
              title={activeTab?.title || '详情'}
              loading={session.loading}
              onBack={() => setActiveTabId('welcome')}
              onRefresh={handleRefreshAll}
            />
          ) : (
            <DesktopTabBar
              sidebarOpen={sidebarOpen}
              tabs={tabs}
              activeTabId={activeTabId}
              activeTab={activeTab}
              assets={session.assets}
              acpAvailableCount={totalAcpAvailableCount}
              pendingApprovalsCount={pendingApprovals.length}
              isServerConsole={isServerConsole}
              isDesktopUnified={isDesktopUnified}
              isLanRemoteMode={isLanRemoteMode}
              lanSameHost={session.lanSameHost}
              lanHostName={session.lanHostName}
              localNodeStatus={session.localNodeStatus}
              loading={session.loading}
              theme={theme}
              canGoBack={tabHistory.index > 0}
              canGoForward={tabHistory.index < tabHistory.stack.length - 1}
              onGoBack={goBackTab}
              onGoForward={goForwardTab}
              onExpandSidebar={() => setSidebarOpen(true)}
              onToggleSidebar={() => setSidebarOpen((v) => !v)}
              inspectorOpen={inspectorOpen}
              showInspectorToggle={activeTab?.id === 'welcome'}
              onToggleInspector={toggleInspector}
              onSelectTab={setActiveTabId}
              onCloseTab={closeTab}
              onCloseOtherTabs={closeOtherTabs}
              onCloseRightTabs={closeRightTabs}
              onCloseAllTabs={closeAllTabs}
              onOpenSystemTab={openSystemTab}
              onQuickAdd={() => openQuickAdd()}
              onOpenSshImport={!isServerConsole ? () => setShowSshConfigImport(true) : undefined}
              onToggleAcpTab={toggleAcpTab}
              onOpenLanWebModal={isDesktopUnified ? () => setLanWebModalOpen(true) : undefined}
              onOpenPalette={() => setPaletteOpen(true)}
              onRefresh={handleRefreshAll}
            />
          )}

          {/* Main Split Workspace: Resizable Desktop Sidebar + Integrated Workbench */}
          <div className="relative flex min-h-0 flex-1 overflow-hidden">
            {!isMobileShell && sidebarOpen && (
              <DesktopSidebar
                activeTabId={activeTabId}
                assets={session.assets}
                terminalNodes={terminalNodes}
                credentialsCount={session.vaultCredentials.length}
                acpAvailableCount={totalAcpAvailableCount}
                pendingApprovalsCount={pendingApprovals.length}
                health={session.health}
                isDesktopUnified={isDesktopUnified}
                isLanRemote={isLanRemoteMode}
                clientIsLocal={clientIsLocal}
                isServerConsole={isServerConsole}
                serverConsoleUrl={serverConsoleUrl}
                localNodeStatus={session.localNodeStatus}
                desktopNodeBusy={session.desktopNodeBusy}
                copiedId={copiedId}
                hideBrandHeader
                onCollapse={() => setSidebarOpen(false)}
                onOpenSystemTab={openSystemTab}
                onCopyText={(id, val) => void copyText(id, val)}
                onDesktopNodeControl={(payload) => void session.handleDesktopNodeControl(payload)}
                onOpenLanWebSettings={
                  isDesktopUnified ? () => setLanWebModalOpen(true) : undefined
                }
                onLogout={session.handleLogout}
              />
            )}

            {/* Right Main Workbench Area */}
            <div className="flex min-w-0 flex-1 flex-col overflow-hidden bg-background">
              {/* Tab Body */}
              <div
                className={cn(
                  'min-h-0 flex-1',
                  isFullHeightPane ? 'overflow-hidden' : 'overflow-y-auto',
                )}
              >
                <WorkbenchTabsPane
                  tabs={tabs}
                  activeTab={activeTab}
                  inspectedAsset={inspectedAsset}
                  activeOpsPane={activeOpsPane}
                  assets={session.assets}
                  groups={session.groups}
                  groupFilter={groupFilter}
                  onGroupFilterChange={(next) => {
                    setGroupFilter(next);
                    if (isMobileShell) setMobileTab('devices');
                  }}
                  onRefreshGroupsAndAssets={handleRefreshAssetsAndGroups}
                  welcomeVisibleAssets={welcomeVisibleAssets}
                  sshAssets={sshAssets}
                  mysqlAssets={mysqlAssets}
                  vaultCredentials={session.vaultCredentials}
                  kindFilter={kindFilter}
                  onKindFilterChange={setKindFilter}
                  health={session.health}
                  effectiveServerUrl={effectiveServerUrl}
                  accessKey={session.accessKey}
                  localToken={localToken}
                  desktopLocalToken={desktopLocalToken}
                  isDesktopUnified={isDesktopUnified}
                  isServerConsole={isServerConsole}
                  serverConsoleUrl={serverConsoleUrl}
                  isLanRemoteMode={isLanRemoteMode}
                  lanHostName={session.lanHostName}
                  isLocalMobileMode={isLocalMobileMode}
                  clientIsLocal={clientIsLocal}
                  localAcpSupported={localAcpSupported}
                  acpTargetMachineKey={acpTargetMachineKey}
                  darkTheme={theme.mode === 'dark'}
                  theme={theme}
                  localNodeStatus={session.localNodeStatus}
                  localMobileNodeId={session.localMobileNodeId}
                  localMobileVip={session.localMobileVip}
                  localMobileVpnActive={session.localMobileVpnActive}
                  androidHostStatus={session.androidHostStatus}
                  desktopJoinName={session.desktopJoinName}
                  onDesktopJoinNameChange={session.setDesktopJoinName}
                  desktopJoinKey={session.desktopJoinKey}
                  onDesktopJoinKeyChange={session.setDesktopJoinKey}
                  desktopNodeBusy={session.desktopNodeBusy}
                  onDesktopUnifiedJoin={() => void session.handleDesktopUnifiedJoin()}
                  onDesktopNodeControl={(payload) => void session.handleDesktopNodeControl(payload)}
                  virtualDisplayMode={prefs.virtualDisplayMode}
                  onVirtualDisplayModeChange={prefs.updateVirtualDisplayMode}
                  virtualDisplays={prefs.virtualDisplays}
                  onVirtualDisplaysChange={prefs.updateVirtualDisplays}
                  autoResolution={prefs.autoResolution}
                  onAutoResolutionChange={prefs.updateAutoResolution}
                  streamAudioMode={prefs.streamAudioMode}
                  onStreamAudioModeChange={prefs.updateStreamAudioMode}
                  streamPrefs={prefs}
                  preferWebControl={preferWebControl}
                  hasNativeStream={hasNativeStream}
                  hasNativeRdp={hasNativeRdp}
                  launchingNativeId={launchingNativeId}
                  copiedId={copiedId}
                  controlAssets={controlAssets}
                  mountedOpsPanes={mountedOpsPanes}
                  mintedKey={mintedKey}
                  onMintedKeyChange={setMintedKey}
                  effectiveAssetViewMode={effectiveAssetViewMode}
                  isLanHostAsset={isLanHostAsset}
                  isSelfLoopAsset={isSelfLoopAsset}
                  hasBuiltinStream={hasBuiltinStream}
                  isAndroidPhoneAsset={isAndroidPhoneAsset}
                  supportsRdp={supportsRdp}
                  buildStreamTarget={buildStreamTarget}
                  onOpenAssetTab={openAssetTab}
                  onOpenAssetOps={openAssetOps}
                  onBackToOverview={(assetId) =>
                    setOpsModeAssets((prev) => ({ ...prev, [assetId]: 'overview' }))
                  }
                  onCloseAssetControl={(assetId) =>
                    setControlAssets((prev) => ({ ...prev, [assetId]: false }))
                  }
                  onOpenAssetControl={openAssetControl}
                  onOpenWebStream={openWebStream}
                  onOpenSmartWebControl={openSmartWebControl}
                  onLaunchNativeRemote={(a, mode) => void launchNativeRemote(a, mode)}
                  onOpenRdpModal={(a) => openRdpModal(a)}
                  onOpenAndroidApps={(a) => setAndroidAppsAsset(a)}
                  onOpenAndroidNativeViewer={(a) => void openAndroidNativeViewer(a)}
                  onOpenAndroidNativeTrackpad={(a) => void openAndroidNativeTrackpad(a)}
                  onOpenQuickAdd={openQuickAdd}
                  onOpenSshImport={() => setShowSshConfigImport(true)}
                  onOpenLanWebModal={() => setLanWebModalOpen(true)}
                  onOpenSystemTab={openSystemTab}
                  onOpenServerConsole={openServerConsole}
                  onOpenVault={() => openSystemTab('credentials')}
                  onOpenAssetAcp={openAssetAcp}
                  onClearAcpTargetMachine={() => setAcpTargetMachineKey(null)}
                  onRefreshAssets={() => session.refreshAssets()}
                  onRefreshCredentials={() => void session.refreshCredentials()}
                  onRefreshStatusAll={handleRefreshAll}
                  onLocalAcpCountChange={setLocalAcpAvailableCount}
                  onFleetAcpCountChange={setFleetAcpCountOverride}
                  onCopyText={(id, val) => void copyText(id, val)}
                  onNotify={notify}
                  inspectorOpen={inspectorOpen}
                  onToggleInspector={toggleInspector}
                  networkSubTab={networkSubTab}
                  onNetworkSubTabChange={setNetworkSubTab}
                  aiSubTab={aiSubTab}
                  onAiSubTabChange={setAiSubTab}
                  securitySubTab={securitySubTab}
                  onSecuritySubTabChange={setSecuritySubTab}
                  acpAvailableCount={totalAcpAvailableCount}
                  pendingApprovals={pendingApprovals}
                />
              </div>
            </div>
          </div>

          {/* Native Desktop 24px Bottom Status Bar */}
          {!isMobileShell && (
            <DesktopStatusBar
              health={session.health}
              onlineNodesCount={terminalNodes.filter((n) => n.online).length}
              totalNodesCount={terminalNodes.length}
              localNodeStatus={session.localNodeStatus}
              tabsCount={tabs.length}
              copiedId={copiedId}
              isServerConsole={isServerConsole}
              acpAvailableCount={totalAcpAvailableCount}
              acpTabActive={activeTab?.id === 'ai' && aiSubTab === 'acp'}
              onToggleAcpTab={toggleAcpTab}
              onCopyText={(id, val) => void copyText(id, val)}
              onOpenSystemTab={openSystemTab}
              onOpenPalette={() => setPaletteOpen(true)}
            />
          )}
        </>
      )}

      {/* ── Command Palette Dialog (⌘K) ──────────────────────────────────── */}
      <CommandPaletteDialog
        open={paletteOpen}
        onOpenChange={setPaletteOpen}
        assets={session.assets}
        isDesktopUnified={isDesktopUnified}
        isServerConsole={isServerConsole}
        serverConsoleUrl={serverConsoleUrl}
        themeMode={theme.mode}
        onOpenAssetTab={openAssetTab}
        onOpenSystemTab={openSystemTab}
        onOpenLanWebModal={() => setLanWebModalOpen(true)}
        onOpenQuickAdd={openQuickAdd}
        onOpenSshImport={() => setShowSshConfigImport(true)}
        onToggleThemeMode={() => theme.setMode(theme.mode === 'dark' ? 'light' : 'dark')}
      />

      {/* ── Quick Register External/Service Asset Modal ──────────────────── */}
      <AddExternalAssetDialog
        open={addAssetModal.open}
        onOpenChange={(open) => setAddAssetModal((prev) => ({ ...prev, open }))}
        initialKind={addAssetModal.kind}
        initialPort={addAssetModal.port}
        initialGroupIds={
          groupFilter !== 'all' && groupFilter !== 'ungrouped' ? [groupFilter] : []
        }
        accessKey={session.accessKey}
        terminalNodes={terminalNodes}
        groups={session.groups}
        existingTags={allTags}
        vaultCredentials={session.vaultCredentials}
        onRefreshCredentials={() => void session.refreshCredentials()}
        onOpenCredentialsVault={() => openSystemTab('credentials')}
        onCreated={async (created) => {
          await handleRefreshAssetsAndGroups();
          const createdId = created.id;
          if (
            createdId &&
            (created.kind === 'ssh' ||
              created.kind === 'mysql' ||
              created.kind === 'postgres' ||
              created.kind === 'sqlite' ||
              created.kind === 'redis' ||
              created.kind === 'docker' ||
              created.kind === 's3' ||
              created.kind === 'elasticsearch')
          ) {
            const tabId = `asset:${createdId}`;
            setTabs((prev) =>
              prev.some((t) => t.id === tabId)
                ? prev
                : [...prev, { type: 'asset', id: tabId, title: created.name, assetId: createdId }],
            );
            setActiveTabId(tabId);
          }
        }}
        onNotify={notify}
      />

      {/* ── System RDP Launch Modal (Native mstsc/FreeRDP + Pure Web .rdp) ── */}
      <RdpLaunchModal
        asset={rdpModalState?.asset ?? null}
        defaults={rdpModalState?.defaults}
        initialError={rdpModalState?.initialError}
        accessKey={session.accessKey}
        isLanRemoteMode={isLanRemoteMode}
        clientIsLocal={clientIsLocal}
        hasNativeRdp={hasNativeRdp}
        launchingNativeId={launchingNativeId}
        copiedId={copiedId}
        vaultCredentials={session.vaultCredentials}
        onClose={() => setRdpModalState(null)}
        onRefreshCredentials={(key) => void session.refreshCredentials(key)}
        onOpenCredentialsVault={() => openSystemTab('credentials')}
        onLaunchNativeRdp={(asset, opts) => launchNativeRemote(asset, 'rdp', opts)}
        onCopyText={(id, val) => void copyText(id, val)}
        onNotify={notify}
      />

      {/* ── Android Parallel VirtualDisplay App Windows Modal ────────────── */}
      {androidAppsAsset && (
        <Suspense fallback={null}>
          <AndroidAppsModal
            open={Boolean(androidAppsAsset)}
            asset={androidAppsAsset}
            accessKey={session.accessKey}
            localToken={isLocalMobileMode ? localToken : desktopLocalToken}
            nativeSupported={Boolean(clientIsLocal && hasNativeStream)}
            onClose={() => setAndroidAppsAsset(null)}
            onOpenWebApp={(_a, port, label, newTab) => {
              if (!androidAppsAsset) return;
              openWebStream(androidAppsAsset, {
                streamPort: port,
                title: `${label} · ${androidAppsAsset.name}`,
                newTab,
              });
            }}
            onOpenNativeApp={async (_a, port, label) => {
              if (!androidAppsAsset) return;
              const res = await launchNativeRemote(androidAppsAsset, 'moralink', {
                port,
                title: `${label} · ${androidAppsAsset.name}`,
              });
              if (res.ok) setAndroidAppsAsset(null);
            }}
            onNotice={(msg, tone) => notify(msg, tone === 'error' ? 'error' : 'default')}
          />
        </Suspense>
      )}

      {/* ── Fullscreen Web Streaming Overlay (WebCodecs / fMP4 MSE) ──────── */}
      {streamTarget && (
        <ErrorBoundary title="远程串流视图异常">
          <Suspense fallback={<LazyPaneFallback />}>
            <WebStreamViewer
              key={`${streamTarget.assetId}:${streamTarget.streamPort ?? ''}`}
              target={streamTarget}
              accessKey={session.accessKey === '__lan_cookie__' ? '' : session.accessKey}
              clientIsLocal={clientIsLocal}
              onClose={() => setStreamTarget(null)}
              onOpenAndroidApps={
                streamTarget.isAndroid
                  ? () => {
                      const matched = session.assets.find((a) => a.id === streamTarget.assetId);
                      if (matched) setAndroidAppsAsset(matched);
                    }
                  : undefined
              }
              onFallbackLite={() => {
                const matched = session.assets.find((a) => a.id === streamTarget.assetId);
                setStreamTarget(null);
                if (matched) openAssetControl(matched);
              }}
            />
          </Suspense>
        </ErrorBoundary>
      )}

      {/* ── Batch ~/.ssh/config Importer Dialog ──────────────────────────── */}
      {showSshConfigImport && (
        <Suspense fallback={null}>
          <SshConfigImportDialog
            open={showSshConfigImport}
            onOpenChange={setShowSshConfigImport}
            accessKey={session.accessKey}
            existingAssets={session.assets}
            groups={session.groups}
            initialGroupIds={
              groupFilter !== 'all' && groupFilter !== 'ungrouped' ? [groupFilter] : []
            }
            onImported={async () => {
              await handleRefreshAssetsAndGroups();
            }}
            onNotify={notify}
          />
        </Suspense>
      )}

      {/* ── LAN Web Access Settings Modal (Desktop Unified only) ─────────── */}
      {isDesktopUnified && (
        <DesktopLanWebDialog
          open={lanWebModalOpen}
          onOpenChange={setLanWebModalOpen}
          status={session.localNodeStatus?.lan_web}
          hostName={session.localNodeStatus?.self_node_name || '本机'}
          busy={session.lanWebBusy}
          copiedId={copiedId}
          onCopyText={(id, val) => void copyText(id, val)}
          onUpdate={session.handleLanWebUpdate}
        />
      )}

      {/* ── Real-Time Cross-Device Ops Approval Overlay (`/ws/v1/ops/approvals`) ── */}
      {(isLocalMobileMode
        ? session.mobileHasKey && Boolean(session.accessKey.trim())
        : session.authed &&
          (isDesktopUnified || isLanRemoteMode || Boolean(session.accessKey.trim()))) && (
        <ErrorBoundary compact title="操作审批弹窗异常">
          <Suspense fallback={null}>
            <OpsApprovalOverlay
              accessKey={session.accessKey}
              proxyAuth={isDesktopUnified || isLanRemoteMode}
              onNotify={notify}
              onPendingChange={setPendingApprovals}
            />
          </Suspense>
        </ErrorBoundary>
      )}

      {/* ── Toast ────────────────────────────────────────────────────────── */}
      {toast && (
        <div
          className={cn(
            'fixed bottom-20 left-4 right-4 z-50 mx-auto max-w-md rounded-2xl border px-4 py-3 text-center text-[13px] font-medium shadow-xl sm:bottom-8 sm:left-auto sm:right-4 sm:mx-0 sm:max-w-none sm:rounded-md sm:px-3.5 sm:py-2 sm:text-left sm:text-xs',
            toast.tone === 'error'
              ? 'border-destructive/50 bg-destructive text-destructive-foreground'
              : 'border-border/70 bg-popover/95 text-popover-foreground backdrop-blur-md',
          )}
        >
          {toast.text}
        </div>
      )}
    </div>
    );
  }

  return (
    <>
      {content}
      <DesktopNativeContextMenu enabled={!isMobileShell} onNotify={notify} />
    </>
  );
}
