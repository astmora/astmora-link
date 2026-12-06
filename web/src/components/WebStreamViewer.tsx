import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft,
  Bell,
  Check,
  ChevronDown,
  ChevronUp,
  Circle,
  Clipboard,
  Copy,
  Crosshair,
  ExternalLink,
  Grid2x2,
  Keyboard,
  Layers,
  Maximize2,
  Minimize2,
  Monitor,
  Moon,
  PanelRight,
  PanelRightClose,
  Pin,
  PinOff,
  Power,
  RefreshCw,
  RotateCw,
  Send,
  Settings,
  Sliders,
  Smartphone,
  Square,
  Sun,
  Volume1,
  Volume2,
  VolumeX,
  X,
} from 'lucide-react';
import { AndroidPhoneWorkbench, type PhoneWorkbenchTab } from './AndroidPhoneWorkbench';
import { Button } from './ui/button';
import { DEFAULT_STREAM_UDP_PORT } from '../lib/ports';
import {
  WS_BIN_AUDIO,
  WS_BIN_VIDEO,
  WebKeyInputGuard,
  domCodeToScanCode,
  domMouseButtonToWire,
  encodeKey,
  encodeMouseButton,
  encodePointerMove,
  encodeRelativePointer,
  encodeReset,
  encodeWheel,
  remoteCursorToCss,
} from '../lib/scancode';
import { WebKeyboardFocusCapture } from '../lib/keyboardFocus';
import { WebAudioPlayer } from '../lib/webAudioPlayer';
import {
  WebVideoPlayer,
  isWebCodecsAvailable,
  type ActiveDecoderBackend,
  type DecoderPreference,
} from '../lib/webVideoPlayer';

export const WS_BIN_AUDIO_QOA = 0x04;

export type AudioMode = 'viewer' | 'host' | 'both';
export type VirtualDisplayMode = 'off' | 'exclusive' | 'extend';
export type DisplayFitMode = 'contain' | 'cover' | 'stretch';

function fitModeLabel(mode: DisplayFitMode): string {
  switch (mode) {
    case 'contain':
      return '完整适应';
    case 'cover':
      return '裁边满屏';
    case 'stretch':
      return '拉伸铺满';
  }
}

function nextFitMode(mode: DisplayFitMode): DisplayFitMode {
  if (mode === 'contain') return 'cover';
  if (mode === 'cover') return 'stretch';
  return 'contain';
}

export interface DisplayInfo {
  name: string;
  width: number;
  height: number;
  primary: boolean;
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

interface Props {
  target: StreamAssetTarget;
  accessKey: string;
  clientIsLocal: boolean;
  standalone?: boolean;
  onClose: () => void;
  onFallbackLite?: () => void;
  onOpenAndroidApps?: () => void;
}

interface StreamStats {
  w: number;
  h: number;
  fps: number;
  kbps: number;
  rttMs: number | null;
}

function audioModeLabel(mode: AudioMode): string {
  switch (mode) {
    case 'viewer':
      return '本机出声';
    case 'host':
      return '远端出声';
    case 'both':
      return '双端出声';
  }
}

function nextAudioMode(mode: AudioMode): AudioMode {
  if (mode === 'viewer') return 'host';
  if (mode === 'host') return 'both';
  return 'viewer';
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
    fitMode,
  };
}

function isPrivateLanHost(): boolean {
  if (typeof window === 'undefined') return false;
  const h = window.location.hostname.toLowerCase();
  if (h === 'localhost' || h === '::1' || h.endsWith('.local')) return true;
  if (/^127\./.test(h) || /^10\./.test(h) || /^192\.168\./.test(h)) return true;
  if (/^172\.(1[6-9]|2\d|3[01])\./.test(h)) return true;
  if (/^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(h)) return true;
  return false;
}

/**
 * Computes an interactive-friendly remote resolution + DPI scale for Web auto-resolution.
 * Prevents 4K HiDPI displays (dpr=2 -> 3840x2160) from silently choking MSE/QSV at 30-40fps,
 * while still allowing manual 1440P/custom selection in the quality menu.
 */
function computeAutoWebResolution(
  cssW: number,
  cssH: number,
  webCodecsActive: boolean,
): { w: number; h: number; scale: number } {
  const rawDpr = Math.min(2, window.devicePixelRatio || 1);
  const maxW = webCodecsActive ? 2560 : 1920;
  const maxH = webCodecsActive ? 1440 : 1080;
  const targetW = cssW * rawDpr;
  const targetH = cssH * rawDpr;
  const down = Math.min(1, maxW / Math.max(1, targetW), maxH / Math.max(1, targetH));
  const w = Math.max(640, Math.min(maxW, Math.round(targetW * down) & ~1));
  const h = Math.max(480, Math.min(maxH, Math.round(targetH * down) & ~1));
  const effectiveDpr = cssW > 0 ? w / cssW : 1;
  const scale = Math.max(100, Math.min(250, Math.round((effectiveDpr * 100) / 25) * 25));
  return { w, h, scale };
}

function fitVideoRect(
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number,
  fitMode: DisplayFitMode = 'contain',
): { left: number; top: number; width: number; height: number } | null {
  if (containerW <= 0 || containerH <= 0 || videoW <= 0 || videoH <= 0) {
    return null;
  }
  if (fitMode === 'stretch') {
    return { left: 0, top: 0, width: containerW, height: containerH };
  }
  const scale =
    fitMode === 'cover'
      ? Math.max(containerW / videoW, containerH / videoH)
      : Math.min(containerW / videoW, containerH / videoH);
  const width = videoW * scale;
  const height = videoH * scale;
  return {
    left: (containerW - width) / 2,
    top: (containerH - height) / 2,
    width,
    height,
  };
}

export function WebStreamViewer({
  target,
  accessKey,
  clientIsLocal,
  standalone = false,
  onClose,
  onFallbackLite,
  onOpenAndroidApps,
}: Props) {
  const rootRef = useRef<HTMLDivElement | null>(null);
  const phoneAreaRef = useRef<HTMLDivElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);

  const wsRef = useRef<WebSocket | null>(null);
  const playerRef = useRef<WebVideoPlayer | null>(null);
  const audioRef = useRef<WebAudioPlayer | null>(null);
  const relRemRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const stageRectRef = useRef<{ left: number; top: number; width: number; height: number } | null>(
    null,
  );
  const pendingAbsPtrRef = useRef<[number, number] | null>(null);
  const pendingRelPtrRef = useRef<{ dx: number; dy: number }>({ dx: 0, dy: 0 });
  const ptrFlushRafRef = useRef<number>(0);
  const lastPtrSendMsRef = useRef<number>(0);
  const keyGuardRef = useRef<WebKeyInputGuard>(new WebKeyInputGuard());
  const keyboardFocusRef = useRef<WebKeyboardFocusCapture>(new WebKeyboardFocusCapture(true));
  const winTimerRef = useRef<number>(0);
  const swallowActivatePointerRef = useRef<number | null>(null);
  const buttonsDownRef = useRef<Set<number>>(new Set());
  const remoteDimsRef = useRef<{ w: number; h: number }>({ w: 1920, h: 1080 });
  const targetFpsRef = useRef<number>(target.fps ?? 60);
  const pointerLockedRef = useRef<boolean>(false);
  const panelOpenRef = useRef<boolean>(false);
  const cursorCssRef = useRef<string>('default');
  const statsRef = useRef<StreamStats>({ w: 0, h: 0, fps: 0, kbps: 0, rttMs: null });
  const statsResSpanRef = useRef<HTMLSpanElement | null>(null);
  const statsMetricsSpanRef = useRef<HTMLSpanElement | null>(null);

  const isLanOrigin = useMemo(() => isPrivateLanHost(), []);
  const [connSeq, setConnSeq] = useState(0);
  const [liveFps, setLiveFps] = useState<number>(target.fps ?? 60);
  const [liveBitrateMbps, setLiveBitrateMbps] = useState<number>(
    target.bitrateMbps ?? (clientIsLocal || isLanOrigin ? 16 : 8),
  );
  const [fitMode, setFitMode] = useState<DisplayFitMode>(() => {
    if (target.fitMode) return target.fitMode;
    const raw =
      typeof window !== 'undefined' ? window.localStorage.getItem('moralink_web_fit_mode') : null;
    return raw === 'cover' || raw === 'stretch' ? raw : 'contain';
  });
  const liveFpsRef = useRef<number>(liveFps);
  const liveBitrateRef = useRef<number>(liveBitrateMbps);
  const fitModeRef = useRef<DisplayFitMode>(fitMode);
  useEffect(() => {
    liveFpsRef.current = liveFps;
  }, [liveFps]);
  useEffect(() => {
    liveBitrateRef.current = liveBitrateMbps;
  }, [liveBitrateMbps]);
  useEffect(() => {
    fitModeRef.current = fitMode;
  }, [fitMode]);
  const [phase, setPhase] = useState<'connecting' | 'live' | 'error' | 'closed'>('connecting');
  const [streamRouteAddr, setStreamRouteAddr] = useState<string>('');
  const [statusMsg, setStatusMsg] = useState(
    clientIsLocal ? '正在经本机直连通道连接串流引擎…' : '正在经 Link 加密桥接连接目标节点…',
  );
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [audioMode, setAudioMode] = useState<AudioMode>(target.audioMode ?? 'viewer');
  const [localMuted, setLocalMuted] = useState(false);
  const [displays, setDisplays] = useState<DisplayInfo[]>([]);
  const [activeDisplay, setActiveDisplay] = useState<string>('');
  const [pointerLocked, setPointerLocked] = useState(false);
  const [keyboardCaptured, setKeyboardCaptured] = useState(true);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [toolbarPinned, setToolbarPinned] = useState(true);
  const [toolbarHover, setToolbarHover] = useState(false);

  const [decoderPref, setDecoderPref] = useState<DecoderPreference>('auto');
  const [activeBackend, setActiveBackend] = useState<ActiveDecoderBackend>('none');
  const [backendNote, setBackendNote] = useState<string>('');
  const [hasFirstFrame, setHasFirstFrame] = useState(false);

  const renderStatsDom = useCallback(() => {
    const s = statsRef.current;
    if (statsResSpanRef.current) {
      statsResSpanRef.current.textContent = s.w > 0 ? `${s.w}×${s.h} · ` : '';
    }
    if (statsMetricsSpanRef.current) {
      const mbpsText = s.kbps > 0 ? `${(s.kbps / 1000).toFixed(1)}M` : '—';
      const rttText = s.rttMs !== null ? ` · ${s.rttMs}ms` : '';
      statsMetricsSpanRef.current.textContent = `${s.fps.toFixed(0)} FPS · ${mbpsText}${rttText}`;
    }
  }, []);

  useEffect(() => {
    if (stageRef.current) {
      stageRef.current.style.cursor = phase === 'live' ? cursorCssRef.current : 'default';
    }
    if (phase === 'live') {
      renderStatsDom();
    }
  }, [phase, renderStatsDom]);

  const [openMenu, setOpenMenu] = useState<'none' | 'stream' | 'keys' | 'clipboard' | 'displays'>(
    'none',
  );
  const [clipInput, setClipInput] = useState('');
  const [remoteClip, setRemoteClip] = useState('');
  const [clipCopied, setClipCopied] = useState(false);
  const [phoneImeText, setPhoneImeText] = useState('');
  const [phoneImeOpen, setPhoneImeOpen] = useState(false);
  const [phoneScreenOff, setPhoneScreenOff] = useState(false);
  const [remoteDims, setRemoteDims] = useState<{ w: number; h: number }>(() =>
    target.isAndroid ? { w: 1080, h: 2340 } : { w: 1920, h: 1080 },
  );
  const [phoneAreaSize, setPhoneAreaSize] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [phoneWorkbenchOpen, setPhoneWorkbenchOpen] = useState<boolean>(() =>
    Boolean(
      target.isAndroid &&
        !standalone &&
        typeof window !== 'undefined' &&
        window.innerWidth >= 1024,
    ),
  );
  const [phoneWorkbenchTab, setPhoneWorkbenchTab] = useState<PhoneWorkbenchTab>('apps');

  const sendPhoneControl = useCallback((action: string) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ t: 'phone_control', action }));
    }
  }, []);

  const sendPhoneImeText = useCallback((text: string) => {
    if (!text) return;
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ t: 'ime_commit', text }));
    }
  }, []);

  const submitPhoneIme = useCallback(() => {
    const text = phoneImeText;
    if (!text) return;
    sendPhoneImeText(text);
    setPhoneImeText('');
  }, [phoneImeText, sendPhoneImeText]);

  const togglePhoneWorkbenchTab = useCallback(
    (tab: PhoneWorkbenchTab) => {
      if (phoneWorkbenchOpen && phoneWorkbenchTab === tab) {
        setPhoneWorkbenchOpen(false);
      } else {
        setPhoneWorkbenchTab(tab);
        setPhoneWorkbenchOpen(true);
      }
    },
    [phoneWorkbenchOpen, phoneWorkbenchTab],
  );

  const [notice, setNotice] = useState<string | null>(null);

  const webCodecsCapable = useMemo(() => isWebCodecsAvailable(), []);

  useEffect(() => {
    panelOpenRef.current = openMenu === 'clipboard' || phoneImeOpen;
  }, [openMenu, phoneImeOpen]);

  useEffect(() => {
    if (standalone && typeof document !== 'undefined' && target.title) {
      document.title = `MoraLink · ${target.title}`;
    }
  }, [standalone, target.title]);

  useEffect(() => {
    if (!notice) return;
    const t = window.setTimeout(() => setNotice(null), 2600);
    return () => window.clearTimeout(t);
  }, [notice]);

  const sendBinary = useCallback((buf: Uint8Array, droppable = false) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      // Keep droppable pointer backlog tight (32 KiB) so mouse moves never pile behind congestion.
      if (droppable && ws.bufferedAmount > 32 * 1024) return;
      ws.send(buf);
    }
  }, []);

  const sendJson = useCallback((payload: Record<string, unknown>) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
    }
  }, []);

  const clearWinTimer = useCallback(() => {
    if (winTimerRef.current) {
      window.clearTimeout(winTimerRef.current);
      winTimerRef.current = 0;
    }
  }, []);

  const resetRemoteInputs = useCallback(() => {
    clearWinTimer();
    keyGuardRef.current.reset();
    buttonsDownRef.current.clear();
    relRemRef.current = { x: 0, y: 0 };
    sendBinary(encodeReset());
  }, [clearWinTimer, sendBinary]);

  const syncBrowserKeyboardLock = useCallback((shouldLock: boolean) => {
    const nav =
      typeof navigator !== 'undefined'
        ? (navigator as Navigator & {
            keyboard?: { lock?: () => Promise<void>; unlock?: () => void };
          })
        : undefined;
    const kb = nav?.keyboard;
    if (!kb) return;
    try {
      if (shouldLock) {
        void kb.lock?.()?.catch(() => {});
      } else {
        kb.unlock?.();
      }
    } catch {
      // ignore unsupported browser keyboard lock states
    }
  }, []);

  const enterKeyboardCapture = useCallback(
    (fromClick: boolean) => {
      const changed = keyboardFocusRef.current.enterCapture();
      setKeyboardCaptured(true);
      stageRef.current?.focus();
      syncBrowserKeyboardLock(Boolean(document.fullscreenElement));
      if (changed) {
        setNotice(fromClick ? '已捕获键盘焦点 · 双击 Win 退出' : '键盘已捕获 · 双击 Win 退出焦点');
      }
    },
    [syncBrowserKeyboardLock],
  );

  const exitKeyboardCapture = useCallback(
    (notifyUser: boolean) => {
      clearWinTimer();
      keyboardFocusRef.current.exitCapture();
      setKeyboardCaptured(false);
      swallowActivatePointerRef.current = null;
      syncBrowserKeyboardLock(false);
      if (document.pointerLockElement === stageRef.current) {
        document.exitPointerLock();
      }
      resetRemoteInputs();
      if (notifyUser) {
        stageRef.current?.blur();
        setNotice('已退出键盘焦点 · 点击画面重新捕获');
      }
    },
    [clearWinTimer, resetRemoteInputs, syncBrowserKeyboardLock],
  );

  useEffect(() => {
    syncBrowserKeyboardLock(phase === 'live' && keyboardCaptured && isFullscreen);
    return () => {
      syncBrowserKeyboardLock(false);
    };
  }, [isFullscreen, keyboardCaptured, phase, syncBrowserKeyboardLock]);

  useEffect(() => {
    if (phase === 'live') {
      enterKeyboardCapture(false);
    }
  }, [enterKeyboardCapture, phase]);

  // Initialize video/audio players and Link WebSocket media bridge
  useEffect(() => {
    const canvas = canvasRef.current;
    const video = videoRef.current;
    if (!canvas || !video) return;

    let disposed = false;
    setPhase('connecting');
    setErrorMsg(null);
    setHasFirstFrame(false);
    setStatusMsg(
      clientIsLocal ? '正在经本机 P2P 加密通道连接串流桥…' : '正在经 Link 加密桥接连接目标节点…',
    );

    const audio = new WebAudioPlayer();
    audioRef.current = audio;

    const player = new WebVideoPlayer(canvas, video, decoderPref, {
      onBackendChange: (backend, reason) => {
        if (disposed) return;
        setActiveBackend(backend);
        setBackendNote(reason || '');
      },
      onResolutionChange: (w, h) => {
        if (disposed) return;
        remoteDimsRef.current = { w, h };
        if (w > 0 && h > 0) {
          setRemoteDims((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
        }
        statsRef.current.w = w;
        statsRef.current.h = h;
        renderStatsDom();
      },
      onRequestIdr: () => {
        const ws = wsRef.current;
        if (ws && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ t: 'refresh' }));
        }
      },
      onFrameDecoded: () => {
        if (!disposed) {
          setHasFirstFrame(true);
        }
      },
      onError: (message) => {
        if (disposed) return;
        setErrorMsg(message);
        setPhase('error');
      },
    });
    playerRef.current = player;

    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const params = new URLSearchParams();
    params.set('token', accessKey);
    params.set('fps', String(liveFpsRef.current || target.fps || 60));
    const chosenBitrate =
      liveBitrateRef.current || target.bitrateMbps || (clientIsLocal || isLanOrigin ? 16 : 8);
    if (chosenBitrate) params.set('bitrate_mbps', String(chosenBitrate));
    if (target.streamPort) params.set('stream_port', String(target.streamPort));
    if (target.display) params.set('display', target.display);
    params.set('is_android', target.isAndroid ? '1' : '0');
    if (target.audioMode) params.set('audio_mode', target.audioMode);
    if (target.virtualDisplayMode && target.virtualDisplayMode !== 'off') {
      params.set('virtual_display_mode', target.virtualDisplayMode);
      if (target.virtualDisplays && target.virtualDisplays >= 1) {
        params.set('virtual_displays', String(target.virtualDisplays));
      }
    }
    if (target.autoResolution) params.set('auto_resolution', 'true');
    const autoInit = computeAutoWebResolution(
      window.innerWidth,
      window.innerHeight,
      player.getActiveBackend() === 'webcodecs',
    );
    const hasFixedRes = Boolean(target.width && target.width >= 640 && target.height && target.height >= 480);
    params.set('window_w', String(hasFixedRes ? target.width : autoInit.w));
    params.set('window_h', String(hasFixedRes ? target.height : autoInit.h));

    const wsUrl = `${proto}//${window.location.host}/ws/v1/assets/${encodeURIComponent(
      target.assetId,
    )}/stream?${params.toString()}`;
    const ws = new WebSocket(wsUrl);
    ws.binaryType = 'arraybuffer';
    wsRef.current = ws;

    const pingTimer = window.setInterval(() => {
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ t: 'ping', ts: performance.now() }));
      }
    }, 2000);

    ws.onopen = () => {
      if (disposed) return;
      ws.send(JSON.stringify({ t: 'set_audio_codec', codec: 'qoa' }));
      ws.send(JSON.stringify({ t: 'ping', ts: performance.now() }));
    };

    ws.onmessage = (ev) => {
      if (disposed) return;
      if (typeof ev.data === 'string') {
        let msg: Record<string, unknown>;
        try {
          msg = JSON.parse(ev.data) as Record<string, unknown>;
        } catch {
          return;
        }
        switch (msg.t) {
          case 'status':
            if (typeof msg.message === 'string') setStatusMsg(msg.message);
            break;
          case 'ready': {
            const w = Number(msg.w) || 0;
            const h = Number(msg.h) || 0;
            const fps = Number(msg.fps) || 60;
            if (typeof msg.addr === 'string') setStreamRouteAddr(msg.addr);
            remoteDimsRef.current = { w: w || 1920, h: h || 1080 };
            if (w > 0 && h > 0) {
              setRemoteDims((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
            }
            targetFpsRef.current = fps;
            if (msg.audio_mode === 'viewer' || msg.audio_mode === 'host' || msg.audio_mode === 'both') {
              setAudioMode(msg.audio_mode);
            }
            statsRef.current.w = w;
            statsRef.current.h = h;
            renderStatsDom();
            setPhase('live');
            setErrorMsg(null);
            if (pointerLockedRef.current && ws.readyState === WebSocket.OPEN) {
              ws.send(JSON.stringify({ t: 'set_capture_cursor', enabled: true }));
            }
            break;
          }
          case 'config': {
            const w = Number(msg.w) || 0;
            const h = Number(msg.h) || 0;
            const fps = Number(msg.fps) || targetFpsRef.current;
            if (w > 0 && h > 0) {
              remoteDimsRef.current = { w, h };
              setRemoteDims((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
              targetFpsRef.current = fps;
              statsRef.current.w = w;
              statsRef.current.h = h;
              renderStatsDom();
            }
            break;
          }
          case 'displays':
            if (Array.isArray(msg.displays)) setDisplays(msg.displays as DisplayInfo[]);
            if (typeof msg.active === 'string') setActiveDisplay(msg.active);
            break;
          case 'cursor':
            if (typeof msg.shape === 'string') {
              const nextCursor = remoteCursorToCss(msg.shape);
              if (nextCursor !== cursorCssRef.current) {
                cursorCssRef.current = nextCursor;
                if (stageRef.current) stageRef.current.style.cursor = nextCursor;
              }
            }
            break;
          case 'audio_mode':
            if (msg.mode === 'viewer' || msg.mode === 'host' || msg.mode === 'both') {
              setAudioMode(msg.mode);
            }
            break;
          case 'clipboard':
            if (typeof msg.text === 'string') {
              setRemoteClip(msg.text);
              if (navigator.clipboard && window.isSecureContext) {
                navigator.clipboard.writeText(msg.text).catch(() => {});
              }
              setNotice('已收到远端剪贴板内容');
            }
            break;
          case 'stats':
            statsRef.current = {
              ...statsRef.current,
              w: Number(msg.w) || statsRef.current.w,
              h: Number(msg.h) || statsRef.current.h,
              fps: Number(msg.fps) || 0,
              kbps: Number(msg.kbps) || 0,
            };
            renderStatsDom();
            break;
          case 'pong':
            if (typeof msg.ts === 'number') {
              statsRef.current.rttMs = Math.max(0, Math.round(performance.now() - msg.ts));
              renderStatsDom();
            }
            break;
          case 'error':
            setErrorMsg(typeof msg.message === 'string' ? msg.message : '远控串流连接失败');
            if (msg.fatal !== false) setPhase('error');
            break;
          case 'closed':
            setStatusMsg(
              typeof msg.reason === 'string' && msg.reason
                ? `会话已结束：${msg.reason}`
                : '远控串流已断开',
            );
            setPhase('closed');
            break;
        }
        return;
      }

      if (!(ev.data instanceof ArrayBuffer)) return;
      const bytes = new Uint8Array(ev.data);
      if (bytes.length < 2) return;
      const tag = bytes[0];
      if (tag === WS_BIN_VIDEO && bytes.length > 18) {
        const view = new DataView(ev.data);
        const flags = bytes[1];
        const isIdr = (flags & 0x01) !== 0;
        const width = view.getUint16(2, true);
        const height = view.getUint16(4, true);
        const ptsLo = view.getUint32(10, true);
        const ptsHi = view.getUint32(14, true);
        const ptsUs = ptsHi * 4294967296 + ptsLo;
        const au = bytes.subarray(18);
        player.pushAu(au, width, height, ptsUs, isIdr, targetFpsRef.current);
      } else if (tag === WS_BIN_AUDIO_QOA && bytes.length > 10) {
        audio.pushQoa(bytes.subarray(10));
      } else if (tag === WS_BIN_AUDIO && bytes.length > 10) {
        const view = new DataView(ev.data);
        const rate = view.getUint32(5, true);
        const channels = bytes[9];
        audio.pushPcm(rate, channels, bytes.subarray(10));
      }
    };

    ws.onerror = () => {
      if (disposed) return;
      setErrorMsg('WebSocket 串流通道连接失败，请确认目标节点已启用内置串流引擎或改用轻量点控');
      setPhase('error');
    };

    ws.onclose = () => {
      if (disposed) return;
      setPhase((cur) => (cur === 'error' ? cur : 'closed'));
    };

    return () => {
      disposed = true;
      window.clearInterval(pingTimer);
      try {
        if (ws.readyState === WebSocket.OPEN) {
          if (pointerLockedRef.current) {
            ws.send(JSON.stringify({ t: 'set_capture_cursor', enabled: false }));
          }
          ws.send(encodeReset());
          ws.send(JSON.stringify({ t: 'close' }));
        }
        ws.close();
      } catch {
        // ignore
      }
      wsRef.current = null;
      player.destroy();
      playerRef.current = null;
      audio.destroy();
      audioRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    connSeq,
    target.assetId,
    target.streamPort,
    target.virtualDisplayMode,
    target.virtualDisplays,
    target.isAndroid,
    accessKey,
    clientIsLocal,
  ]);

  const handleChangeDecoder = useCallback((pref: DecoderPreference) => {
    setDecoderPref(pref);
    playerRef.current?.setPreference(pref);
  }, []);

  const handleSelectFitMode = useCallback((mode: DisplayFitMode) => {
    setFitMode(mode);
    fitModeRef.current = mode;
    try {
      window.localStorage.setItem('moralink_web_fit_mode', mode);
    } catch {
      // ignore
    }
    setNotice(
      mode === 'cover'
        ? '裁边满屏：已消除黑边 (Ctrl+Alt+F)'
        : mode === 'stretch'
          ? '拉伸铺满：无黑边无裁剪 (Ctrl+Alt+F)'
          : '完整适应：保留原始比例 (Ctrl+Alt+F)',
    );
  }, []);

  const handleSetLiveFps = useCallback(
    (fps: number) => {
      setLiveFps(fps);
      liveFpsRef.current = fps;
      targetFpsRef.current = fps;
      sendJson({ t: 'set_stream_params', fps });
      setNotice(`已实时调整远端帧率 → ${fps} FPS（免重连）`);
    },
    [sendJson],
  );

  const handleSetLiveBitrate = useCallback(
    (mbps: number) => {
      setLiveBitrateMbps(mbps);
      liveBitrateRef.current = mbps;
      sendJson({ t: 'set_stream_params', bitrate_mbps: mbps });
      setNotice(`已实时调整远端码率上限 → ${mbps} Mbps（免重连）`);
    },
    [sendJson],
  );

  const handleSetPresetResolution = useCallback(
    (w: number, h: number) => {
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const scale = Math.max(100, Math.min(250, Math.round(dpr * 100)));
      sendJson({ t: 'set_resolution', w, h, scale });
      setNotice(`已请求远端分辨率 ${w}×${h}`);
    },
    [sendJson],
  );

  useEffect(() => {
    const onLockChange = () => {
      const locked = document.pointerLockElement === stageRef.current;
      pointerLockedRef.current = locked;
      setPointerLocked(locked);
      relRemRef.current = { x: 0, y: 0 };
      sendJson({ t: 'set_capture_cursor', enabled: locked });
      if (locked) {
        keyboardFocusRef.current.enterCapture();
        setKeyboardCaptured(true);
      } else {
        resetRemoteInputs();
      }
    };
    const onFsChange = () => setIsFullscreen(Boolean(document.fullscreenElement));
    const onBlur = () => exitKeyboardCapture(false);
    const onVisibility = () => {
      if (document.hidden) exitKeyboardCapture(false);
      else sendJson({ t: 'refresh' });
    };
    document.addEventListener('pointerlockchange', onLockChange);
    document.addEventListener('fullscreenchange', onFsChange);
    window.addEventListener('blur', onBlur);
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      document.removeEventListener('pointerlockchange', onLockChange);
      document.removeEventListener('fullscreenchange', onFsChange);
      window.removeEventListener('blur', onBlur);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [exitKeyboardCapture, resetRemoteInputs, sendJson]);

  // Global keyboard scancode pass-through
  useEffect(() => {
    const isEditableTarget = (t: EventTarget | null) => {
      const el = t as HTMLElement | null;
      if (!el) return false;
      const tag = el.tagName;
      return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable;
    };

    const emitFocusEvents = (
      events: Array<[number, boolean]>,
      meta: { repeat: boolean; isComposing: boolean; isProcess: boolean },
    ) => {
      const nowMs = performance.now();
      for (const [scanCode, pressed] of events) {
        if (pressed) {
          const shouldSend = keyGuardRef.current.onKeyDown(scanCode, {
            repeat: meta.repeat,
            isComposing: meta.isComposing,
            isProcess: meta.isProcess,
            isAndroid: Boolean(target.isAndroid),
            nowMs,
          });
          if (shouldSend) {
            sendBinary(encodeKey(scanCode, true));
          }
        } else if (keyGuardRef.current.onKeyUp(scanCode)) {
          sendBinary(encodeKey(scanCode, false));
        }
      }
    };

    const scheduleWinTimer = (delayMs?: number) => {
      clearWinTimer();
      if (!delayMs) return;
      winTimerRef.current = window.setTimeout(() => {
        winTimerRef.current = 0;
        const polled = keyboardFocusRef.current.pollTimer(performance.now());
        if (polled.length > 0) {
          emitFocusEvents(polled, {
            repeat: false,
            isComposing: false,
            isProcess: false,
          });
        }
      }, delayMs);
    };

    const onCompositionStart = (e: CompositionEvent) => {
      if (panelOpenRef.current || phase !== 'live' || isEditableTarget(e.target)) return;
      if (!keyboardFocusRef.current.isCaptured()) return;
      keyGuardRef.current.onCompositionStart();
    };

    const onCompositionEnd = (e: CompositionEvent) => {
      if (panelOpenRef.current || phase !== 'live' || isEditableTarget(e.target)) return;
      if (!keyboardFocusRef.current.isCaptured()) return;
      keyGuardRef.current.onCompositionEnd(performance.now());
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (panelOpenRef.current || phase !== 'live' || isEditableTarget(e.target)) return;
      if (e.ctrlKey && e.altKey && e.code === 'KeyM' && !e.repeat) {
        e.preventDefault();
        resetRemoteInputs();
        if (document.pointerLockElement === stageRef.current) {
          document.exitPointerLock();
        } else {
          enterKeyboardCapture(false);
          stageRef.current?.requestPointerLock?.();
        }
        return;
      }
      if (e.ctrlKey && e.altKey && e.code === 'KeyF' && !e.repeat) {
        e.preventDefault();
        resetRemoteInputs();
        handleSelectFitMode(nextFitMode(fitModeRef.current));
        return;
      }
      if (!keyboardFocusRef.current.isCaptured()) return;
      const sc = domCodeToScanCode(e.code);
      if (sc === null) return;
      e.preventDefault();
      e.stopPropagation();
      audioRef.current?.resume();
      playerRef.current?.ensurePlaying();
      const res = keyboardFocusRef.current.onKeyDown(
        e.code,
        sc,
        e.repeat,
        e.ctrlKey || e.shiftKey || e.altKey,
        performance.now(),
      );
      scheduleWinTimer(res.scheduleTimerMs);
      if (res.kind === 'exit_capture') {
        exitKeyboardCapture(true);
        return;
      }
      if (res.events.length > 0) {
        emitFocusEvents(res.events, {
          repeat: e.repeat,
          isComposing: e.isComposing,
          isProcess: e.key === 'Process' || e.keyCode === 229,
        });
      }
    };

    const onKeyUp = (e: KeyboardEvent) => {
      if (panelOpenRef.current || phase !== 'live' || isEditableTarget(e.target)) return;
      if (!keyboardFocusRef.current.isCaptured()) return;
      const sc = domCodeToScanCode(e.code);
      if (sc === null) return;
      e.preventDefault();
      e.stopPropagation();
      const res = keyboardFocusRef.current.onKeyUp(e.code, sc, performance.now());
      scheduleWinTimer(res.scheduleTimerMs);
      if (res.events.length > 0) {
        emitFocusEvents(res.events, {
          repeat: false,
          isComposing: false,
          isProcess: false,
        });
      }
      // macOS suppresses keyup for keys pressed while Meta is held; release non-modifiers cleanly.
      if (res.emittedMetaRelease) {
        resetRemoteInputs();
      }
    };

    window.addEventListener('compositionstart', onCompositionStart, true);
    window.addEventListener('compositionend', onCompositionEnd, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('keyup', onKeyUp, true);
    return () => {
      clearWinTimer();
      window.removeEventListener('compositionstart', onCompositionStart, true);
      window.removeEventListener('compositionend', onCompositionEnd, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('keyup', onKeyUp, true);
    };
  }, [
    clearWinTimer,
    enterKeyboardCapture,
    exitKeyboardCapture,
    handleSelectFitMode,
    phase,
    resetRemoteInputs,
    sendBinary,
    target.isAndroid,
  ]);

  // Non-passive wheel capture (smooth fractional accumulator for precision trackpads)
  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    let wheelAccum = 0;
    const onWheel = (e: WheelEvent) => {
      if (phase !== 'live') return;
      e.preventDefault();
      audioRef.current?.resume();
      playerRef.current?.ensurePlaying();
      if (e.deltaMode === 1) {
        // Line-mode mouse wheel: each notch ≈ 120 units
        const steps = Math.max(-360, Math.min(360, Math.round(-e.deltaY * 40)));
        if (steps !== 0) sendBinary(encodeWheel(steps));
        return;
      }
      // Pixel-mode trackpad/smooth wheel: accumulate small deltas without artificial 60-unit jump
      wheelAccum += -e.deltaY * 1.2;
      const steps = Math.max(-360, Math.min(360, Math.trunc(wheelAccum)));
      if (steps !== 0) {
        wheelAccum -= steps;
        sendBinary(encodeWheel(steps));
      }
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [phase, sendBinary]);

  // Cached stage bounding rect + debounced auto-resolution sync on resize/fullscreen + RAF pointer flush
  const lastAutoResRef = useRef<{ w: number; h: number } | null>(null);
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    let autoResTimer = 0;
    const syncRect = () => {
      const r = stage.getBoundingClientRect();
      stageRectRef.current = { left: r.left, top: r.top, width: r.width, height: r.height };
      if (phase === 'live' && target.width && target.height && !target.autoResolution) {
        const w = target.width;
        const h = target.height;
        const scale = w >= 3840 ? 175 : w >= 2560 ? 150 : 100;
        const cur = remoteDimsRef.current;
        const prev = lastAutoResRef.current;
        const sameAsRemote = Math.abs(cur.w - w) <= 16 && Math.abs(cur.h - h) <= 16;
        const sameAsPrev = prev && prev.w === w && prev.h === h;
        if (!sameAsRemote && !sameAsPrev) {
          lastAutoResRef.current = { w, h };
          sendJson({ t: 'set_resolution', w, h, scale });
        }
      } else if (target.autoResolution && phase === 'live' && r.width >= 320 && r.height >= 240) {
        if (autoResTimer) window.clearTimeout(autoResTimer);
        autoResTimer = window.setTimeout(() => {
          const { w, h, scale } = computeAutoWebResolution(
            r.width,
            r.height,
            playerRef.current?.getActiveBackend() === 'webcodecs',
          );
          const cur = remoteDimsRef.current;
          const prev = lastAutoResRef.current;
          const sameAsRemote = Math.abs(cur.w - w) <= 16 && Math.abs(cur.h - h) <= 16;
          const sameAsPrev = prev && Math.abs(prev.w - w) <= 16 && Math.abs(prev.h - h) <= 16;
          if (!sameAsRemote && !sameAsPrev) {
            lastAutoResRef.current = { w, h };
            sendJson({ t: 'set_resolution', w, h, scale });
          }
        }, 350);
      }
    };
    syncRect();
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(syncRect) : null;
    ro?.observe(stage);
    window.addEventListener('resize', syncRect);
    return () => {
      if (autoResTimer) window.clearTimeout(autoResTimer);
      ro?.disconnect();
      window.removeEventListener('resize', syncRect);
      if (ptrFlushRafRef.current) {
        cancelAnimationFrame(ptrFlushRafRef.current);
        ptrFlushRafRef.current = 0;
      }
    };
  }, [phase, sendJson, target.autoResolution, target.width, target.height]);

  const flushPendingPointer = useCallback(() => {
    if (ptrFlushRafRef.current) {
      cancelAnimationFrame(ptrFlushRafRef.current);
      ptrFlushRafRef.current = 0;
    }
    const rel = pendingRelPtrRef.current;
    if (rel.dx !== 0 || rel.dy !== 0) {
      sendBinary(encodeRelativePointer(rel.dx, rel.dy), true);
      rel.dx = 0;
      rel.dy = 0;
      lastPtrSendMsRef.current = performance.now();
    }
    const abs = pendingAbsPtrRef.current;
    if (abs) {
      pendingAbsPtrRef.current = null;
      sendBinary(encodePointerMove(abs[0], abs[1]), true);
      lastPtrSendMsRef.current = performance.now();
    }
  }, [sendBinary]);

  const schedulePointerFlush = useCallback(() => {
    // Leading-edge immediate send when >=8ms elapsed since last packet (eliminates up to 16.7ms
    // RAF wait on first move / normal pointer motion), coalescing high-Hz mouse bursts into RAF.
    const now = performance.now();
    if (!ptrFlushRafRef.current && now - lastPtrSendMsRef.current >= 8) {
      const rel = pendingRelPtrRef.current;
      if (rel.dx !== 0 || rel.dy !== 0) {
        sendBinary(encodeRelativePointer(rel.dx, rel.dy), true);
        rel.dx = 0;
        rel.dy = 0;
        lastPtrSendMsRef.current = now;
      }
      const abs = pendingAbsPtrRef.current;
      if (abs) {
        pendingAbsPtrRef.current = null;
        sendBinary(encodePointerMove(abs[0], abs[1]), true);
        lastPtrSendMsRef.current = now;
      }
      return;
    }
    if (ptrFlushRafRef.current) return;
    ptrFlushRafRef.current = requestAnimationFrame(() => {
      ptrFlushRafRef.current = 0;
      const rel = pendingRelPtrRef.current;
      if (rel.dx !== 0 || rel.dy !== 0) {
        sendBinary(encodeRelativePointer(rel.dx, rel.dy), true);
        rel.dx = 0;
        rel.dy = 0;
        lastPtrSendMsRef.current = performance.now();
      }
      const abs = pendingAbsPtrRef.current;
      if (abs) {
        pendingAbsPtrRef.current = null;
        sendBinary(encodePointerMove(abs[0], abs[1]), true);
        lastPtrSendMsRef.current = performance.now();
      }
    });
  }, [sendBinary]);

  const mapClientToNormalized = useCallback((clientX: number, clientY: number): [number, number] | null => {
    let rect = stageRectRef.current;
    if (!rect) {
      const stage = stageRef.current;
      if (!stage) return null;
      const r = stage.getBoundingClientRect();
      rect = { left: r.left, top: r.top, width: r.width, height: r.height };
      stageRectRef.current = rect;
    }
    const { w, h } = remoteDimsRef.current;
    const fit = fitVideoRect(rect.width, rect.height, w, h, fitModeRef.current);
    if (!fit) return null;
    const rx = clientX - rect.left - fit.left;
    const ry = clientY - rect.top - fit.top;
    if (rx < 0 || ry < 0 || rx > fit.width || ry > fit.height) return null;
    const nx = Math.max(0, Math.min(65535, Math.round((rx / fit.width) * 65535)));
    const ny = Math.max(0, Math.min(65535, Math.round((ry / fit.height) * 65535)));
    return [nx, ny];
  }, []);

  const handlePointerMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (phase !== 'live') return;
      if (pointerLockedRef.current) {
        const rem = relRemRef.current;
        const tx = rem.x + e.movementX;
        const ty = rem.y + e.movementY;
        const dx = Math.trunc(tx);
        const dy = Math.trunc(ty);
        rem.x = tx - dx;
        rem.y = ty - dy;
        if (dx !== 0 || dy !== 0) {
          pendingRelPtrRef.current.dx += dx;
          pendingRelPtrRef.current.dy += dy;
          schedulePointerFlush();
        }
        return;
      }
      const mapped = mapClientToNormalized(e.clientX, e.clientY);
      if (mapped) {
        pendingAbsPtrRef.current = mapped;
        schedulePointerFlush();
      }
    },
    [mapClientToNormalized, phase, schedulePointerFlush],
  );

  const handlePointerDown = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (phase !== 'live') return;
      setOpenMenu('none');
      audioRef.current?.resume();
      playerRef.current?.ensurePlaying();

      if (!keyboardFocusRef.current.isCaptured() && e.pointerType !== 'touch') {
        swallowActivatePointerRef.current = e.pointerId;
        enterKeyboardCapture(true);
        return;
      }
      stageRef.current?.focus();

      const pendingKeys = keyboardFocusRef.current.onPointerClick();
      if (pendingKeys.length > 0) {
        clearWinTimer();
        const nowMs = performance.now();
        for (const [sc, pressed] of pendingKeys) {
          if (pressed) {
            if (
              keyGuardRef.current.onKeyDown(sc, {
                repeat: false,
                isComposing: false,
                isProcess: false,
                isAndroid: Boolean(target.isAndroid),
                nowMs,
              })
            ) {
              sendBinary(encodeKey(sc, true));
            }
          } else if (keyGuardRef.current.onKeyUp(sc)) {
            sendBinary(encodeKey(sc, false));
          }
        }
      }

      flushPendingPointer();
      if (!pointerLockedRef.current) {
        const mapped = mapClientToNormalized(e.clientX, e.clientY);
        if (!mapped) return;
        sendBinary(encodePointerMove(mapped[0], mapped[1]));
      }
      const btn = e.pointerType === 'touch' ? 1 : domMouseButtonToWire(e.button);
      if (btn !== null) {
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // ignore
        }
        buttonsDownRef.current.add(btn);
        sendBinary(encodeMouseButton(btn, true));
      }
    },
    [clearWinTimer, enterKeyboardCapture, flushPendingPointer, mapClientToNormalized, phase, sendBinary, target.isAndroid],
  );

  const handlePointerUp = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (phase !== 'live') return;
      if (swallowActivatePointerRef.current === e.pointerId) {
        swallowActivatePointerRef.current = null;
        return;
      }
      flushPendingPointer();
      const btn = e.pointerType === 'touch' ? 1 : domMouseButtonToWire(e.button);
      if (btn !== null && buttonsDownRef.current.has(btn)) {
        buttonsDownRef.current.delete(btn);
        sendBinary(encodeMouseButton(btn, false));
      }
      try {
        if (e.currentTarget.hasPointerCapture(e.pointerId)) {
          e.currentTarget.releasePointerCapture(e.pointerId);
        }
      } catch {
        // ignore
      }
    },
    [flushPendingPointer, phase, sendBinary],
  );

  const sendKeyCombo = useCallback(
    (codes: number[]) => {
      for (const sc of codes) sendBinary(encodeKey(sc, true));
      for (const sc of [...codes].reverse()) sendBinary(encodeKey(sc, false));
      setOpenMenu('none');
    },
    [sendBinary],
  );

  const handleFitResolution = useCallback(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const rect = stage.getBoundingClientRect();
    const { w, h, scale } = computeAutoWebResolution(
      rect.width,
      rect.height,
      playerRef.current?.getActiveBackend() === 'webcodecs',
    );
    sendJson({ t: 'set_resolution', w, h, scale });
    setNotice(`已请求远端分辨率 ${w}×${h}`);
  }, [sendJson]);

  const handleSetAudioMode = useCallback(
    (mode: AudioMode) => {
      setAudioMode(mode);
      sendJson({ t: 'set_audio_mode', mode });
      audioRef.current?.resume();
      setNotice(`声音模式：${audioModeLabel(mode)}`);
    },
    [sendJson],
  );

  const handleCycleAudio = useCallback(() => {
    handleSetAudioMode(nextAudioMode(audioMode));
  }, [audioMode, handleSetAudioMode]);

  const handleTogglePhoneScreenOff = useCallback(() => {
    setPhoneScreenOff((prev) => {
      const next = !prev;
      setNotice(next ? '息屏控机：已关闭手机物理屏幕' : '已点亮手机物理屏幕');
      return next;
    });
    sendPhoneControl('toggle_screen_power');
  }, [sendPhoneControl]);

  const handleSendClipboardText = useCallback(
    (text: string, pasteAfter: boolean) => {
      if (!text) return;
      sendJson({ t: pasteAfter ? 'ime_commit' : 'clipboard', text });
      setNotice(pasteAfter ? '已发送到手机并触发粘贴' : '已同步到手机剪贴板');
    },
    [sendJson],
  );

  useEffect(() => {
    if (!target.isAndroid) return;
    const area = phoneAreaRef.current;
    if (!area) return;
    const measure = () => {
      const r = area.getBoundingClientRect();
      const w = Math.floor(r.width);
      const h = Math.floor(r.height);
      setPhoneAreaSize((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
    };
    measure();
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null;
    ro?.observe(area);
    window.addEventListener('resize', measure);
    return () => {
      ro?.disconnect();
      window.removeEventListener('resize', measure);
    };
  }, [target.isAndroid]);

  const phoneFrameSize = useMemo(() => {
    if (!target.isAndroid || phoneAreaSize.w <= 0 || phoneAreaSize.h <= 0) {
      return null;
    }
    const aspect =
      remoteDims.w > 0 && remoteDims.h > 0 ? remoteDims.w / remoteDims.h : 9 / 19.5;
    const isLandscape = aspect > 1.05;
    const bezelPad = 14;
    const sideRailReserve = phoneAreaSize.w >= 460 ? 54 : 0;
    const maxW = Math.max(160, phoneAreaSize.w - bezelPad - sideRailReserve);
    const maxH = Math.max(200, phoneAreaSize.h - bezelPad);
    let w = maxW;
    let h = w / aspect;
    if (h > maxH) {
      h = maxH;
      w = h * aspect;
    }
    return {
      width: Math.max(140, Math.floor(w)),
      height: Math.max(180, Math.floor(h)),
      isLandscape,
    };
  }, [phoneAreaSize.h, phoneAreaSize.w, remoteDims.h, remoteDims.w, target.isAndroid]);

  const handleToggleLocalMute = useCallback(() => {
    const next = !localMuted;
    setLocalMuted(next);
    audioRef.current?.setMuted(next);
    sendJson({ t: 'set_audio_muted', muted: next });
    if (!next) audioRef.current?.resume();
  }, [localMuted, sendJson]);

  const handleToggleFullscreen = useCallback(() => {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    } else {
      rootRef.current?.requestFullscreen?.().catch(() => {});
    }
  }, []);

  const handleTogglePointerLock = useCallback(() => {
    if (document.pointerLockElement === stageRef.current) {
      document.exitPointerLock();
    } else {
      enterKeyboardCapture(false);
      stageRef.current?.requestPointerLock?.();
    }
  }, [enterKeyboardCapture]);

  const handleToggleKeyboardCapture = useCallback(() => {
    if (keyboardFocusRef.current.isCaptured()) {
      exitKeyboardCapture(true);
    } else {
      enterKeyboardCapture(true);
    }
  }, [enterKeyboardCapture, exitKeyboardCapture]);

  const handleCopyRemoteClip = useCallback(async () => {
    if (!remoteClip) return;
    try {
      await navigator.clipboard.writeText(remoteClip);
      setClipCopied(true);
      window.setTimeout(() => setClipCopied(false), 1800);
    } catch {
      // ignore
    }
  }, [remoteClip]);

  const handlePushClipboard = useCallback(
    (pasteAfter: boolean) => {
      if (!clipInput) return;
      sendJson({ t: pasteAfter ? 'ime_commit' : 'clipboard', text: clipInput });
      setNotice(pasteAfter ? '已发送到远端并触发粘贴' : '已同步到远端剪贴板');
      if (pasteAfter) {
        setClipInput('');
        setOpenMenu('none');
      }
    },
    [clipInput, sendJson],
  );

  const showToolbar = toolbarPinned || toolbarHover || openMenu !== 'none' || phase !== 'live';

  const routeLabel = target.isSelf
    ? '本机环回预览'
    : clientIsLocal && streamRouteAddr && !streamRouteAddr.startsWith('127.0.0.1:')
      ? `TUN UDP 直连 · ${streamRouteAddr}`
      : clientIsLocal
        ? `P2P Ch2 加密串流${target.virtualIp ? ` · ${target.virtualIp}` : ''}`
        : `Link 加密桥接${target.virtualIp ? ` · ${target.virtualIp}` : ''}`;

  if (target.isAndroid) {
    const isLandscape = phoneFrameSize?.isLandscape ?? remoteDims.w > remoteDims.h;
    const showSideRail = phoneAreaSize.w >= 460;
    const screenStyle = phoneFrameSize
      ? { width: `${phoneFrameSize.width}px`, height: `${phoneFrameSize.height}px` }
      : {
          aspectRatio: `${remoteDims.w} / ${remoteDims.h}`,
          height: '100%',
          maxHeight: '100%',
          maxWidth: '100%',
        };

    return (
      <div
        ref={rootRef}
        className="fixed inset-0 z-[60] flex flex-col overflow-hidden bg-[#070a11] text-slate-100 select-none"
      >
        {/* Minimal Android Studio Header */}
        <header className="relative z-30 flex h-11 shrink-0 items-center justify-between gap-2 border-b border-white/[0.08] bg-[#0b101b]/95 px-3.5 backdrop-blur-xl">
          <div className="flex min-w-0 items-center gap-2.5">
            <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-sky-500/15 text-sky-400 ring-1 ring-sky-400/25">
              <Smartphone className="h-3.5 w-3.5" />
            </span>
            <span
              className={`h-2 w-2 shrink-0 rounded-full ${
                phase === 'live'
                  ? 'bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.85)]'
                  : phase === 'connecting'
                    ? 'animate-pulse bg-amber-400'
                    : 'bg-red-500'
              }`}
            />
            <span className="truncate text-xs font-semibold tracking-tight text-white">
              {target.title}
            </span>
            {phase === 'live' && (
              <span
                className="inline-flex items-center gap-1.5 rounded-full border border-emerald-400/20 bg-emerald-500/10 px-2.5 py-0.5 font-mono text-[10px] text-emerald-300"
                title={backendNote || undefined}
              >
                <span>
                  <span ref={statsResSpanRef} className="hidden sm:inline" />
                  <span ref={statsMetricsSpanRef}>0 FPS · —</span>
                </span>
                <span className="hidden rounded bg-white/10 px-1 text-[9px] uppercase text-white/90 md:inline">
                  {activeBackend === 'webcodecs'
                    ? 'WebCodecs'
                    : activeBackend === 'mse'
                      ? 'MSE'
                      : '—'}
                </span>
              </span>
            )}
            <span className="hidden rounded-full border border-white/10 bg-white/[0.04] px-2 py-0.5 font-mono text-[10px] text-slate-400 xl:inline">
              {routeLabel}
            </span>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={handleToggleKeyboardCapture}
              className={`inline-flex h-7 items-center gap-1.5 rounded-lg border px-2 text-[11px] transition ${
                keyboardCaptured
                  ? 'border-emerald-400/45 bg-emerald-500/15 text-emerald-200 hover:bg-emerald-500/25'
                  : 'border-amber-400/60 bg-amber-500/20 text-amber-200 hover:bg-amber-500/30'
              }`}
              title={
                keyboardCaptured
                  ? '键盘已捕获 · 双击 Win 退出焦点'
                  : '键盘未捕获 · 点击画面进入焦点'
              }
            >
              <Keyboard className="h-3.5 w-3.5" />
              <span className="hidden lg:inline">
                {keyboardCaptured ? '已捕获焦点' : '未捕获焦点'}
              </span>
            </button>

            <button
              type="button"
              onClick={handleToggleLocalMute}
              className={`inline-flex h-7 items-center gap-1.5 rounded-lg border px-2 text-[11px] transition ${
                localMuted
                  ? 'border-amber-400/35 bg-amber-500/15 text-amber-200'
                  : 'border-white/10 bg-white/[0.04] text-slate-200 hover:bg-white/10'
              }`}
              title={localMuted ? '取消浏览器静音' : '静音浏览器音频'}
            >
              {localMuted ? (
                <VolumeX className="h-3.5 w-3.5" />
              ) : (
                <Volume2 className="h-3.5 w-3.5 text-emerald-400" />
              )}
              <span className="hidden lg:inline">
                {localMuted ? '已静音' : audioModeLabel(audioMode)}
              </span>
            </button>

            <button
              type="button"
              onClick={() => setPhoneWorkbenchOpen((v) => !v)}
              className={`inline-flex h-7 items-center gap-1.5 rounded-lg border px-2.5 text-[11px] font-medium transition ${
                phoneWorkbenchOpen
                  ? 'border-sky-400/45 bg-sky-500/20 text-sky-200'
                  : 'border-white/10 bg-white/[0.04] text-slate-200 hover:bg-white/10'
              }`}
              title={phoneWorkbenchOpen ? '收起右侧工作台' : '展开应用与控制工作台'}
            >
              {phoneWorkbenchOpen ? (
                <PanelRightClose className="h-3.5 w-3.5" />
              ) : (
                <PanelRight className="h-3.5 w-3.5" />
              )}
              <span className="hidden sm:inline">工作台</span>
            </button>

            {!standalone && (
              <button
                type="button"
                onClick={() =>
                  window.open(
                    buildStandaloneStreamUrl(target),
                    '_blank',
                    'width=460,height=880,menubar=no,toolbar=no,location=no,status=no,resizable=yes',
                  )
                }
                className="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-white/10 bg-white/[0.04] text-slate-300 transition hover:bg-white/10 hover:text-white"
                title="在独立小窗打开"
              >
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            )}

            <button
              type="button"
              onClick={handleToggleFullscreen}
              className="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-white/10 bg-white/[0.04] text-slate-300 transition hover:bg-white/10 hover:text-white"
              title={isFullscreen ? '退出全屏' : '全屏'}
            >
              {isFullscreen ? (
                <Minimize2 className="h-3.5 w-3.5" />
              ) : (
                <Maximize2 className="h-3.5 w-3.5" />
              )}
            </button>

            <button
              type="button"
              onClick={onClose}
              className="inline-flex h-7 items-center gap-1 rounded-lg border border-red-500/35 bg-red-500/15 px-2.5 text-[11px] font-medium text-red-200 transition hover:bg-red-500/30"
            >
              <X className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">断开</span>
            </button>
          </div>
        </header>

        {/* Main Phone Studio Workspace */}
        <div className="relative flex min-h-0 flex-1 overflow-hidden">
          {/* Center Studio Stage */}
          <div className="relative flex min-w-0 flex-1 flex-col items-center justify-between overflow-hidden px-3 py-3 sm:px-5 sm:py-3.5">
            {/* Ambient studio backdrop */}
            <div
              className="pointer-events-none absolute inset-0 opacity-45"
              style={{
                backgroundImage:
                  'radial-gradient(rgba(148, 163, 184, 0.14) 1px, transparent 1px)',
                backgroundSize: '22px 22px',
              }}
            />
            <div
              className="pointer-events-none absolute left-1/2 top-1/2 h-[520px] w-[520px] -translate-x-1/2 -translate-y-1/2 rounded-full opacity-35 blur-3xl"
              style={{
                background:
                  'radial-gradient(circle, rgba(56, 189, 248, 0.24) 0%, rgba(59, 130, 246, 0.08) 45%, transparent 72%)',
              }}
            />

            {/* Aspect-matched Phone Frame + Side Hardware Rail */}
            <div
              ref={phoneAreaRef}
              className="relative z-10 flex min-h-0 w-full flex-1 items-center justify-center"
            >
              <div className="flex items-center justify-center gap-3">
                {/* Precision Titanium Phone Chassis */}
                <div
                  className={`relative bg-gradient-to-b from-[#262e40] via-[#151b27] to-[#0d111a] p-[7px] shadow-[0_28px_72px_-16px_rgba(0,0,0,0.9),0_0_0_1px_rgba(255,255,255,0.13)] transition-[border-radius] duration-200 ${
                    isLandscape ? 'rounded-[24px]' : 'rounded-[28px]'
                  }`}
                >
                  {/* Live Screen Surface (100% unobstructed, exact aspect ratio) */}
                  <div
                    ref={stageRef}
                    tabIndex={0}
                    onPointerMove={handlePointerMove}
                    onPointerDown={handlePointerDown}
                    onPointerUp={handlePointerUp}
                    onPointerCancel={resetRemoteInputs}
                    onContextMenu={(e) => e.preventDefault()}
                    style={{
                      ...screenStyle,
                      cursor: 'default',
                      touchAction: 'none',
                    }}
                    className={`relative overflow-hidden bg-black ring-1 ring-black/80 outline-none ${
                      isLandscape ? 'rounded-[17px]' : 'rounded-[21px]'
                    }`}
                  >
                    <canvas
                      ref={canvasRef}
                      className={`${
                        fitMode === 'cover'
                          ? 'h-full w-full object-cover'
                          : fitMode === 'stretch'
                            ? 'h-full w-full object-fill'
                            : 'h-full w-full object-contain'
                      } ${activeBackend === 'webcodecs' ? 'block' : 'hidden'}`}
                    />
                    <video
                      ref={videoRef}
                      muted
                      playsInline
                      autoPlay
                      className={`${
                        fitMode === 'cover'
                          ? 'h-full w-full object-cover'
                          : fitMode === 'stretch'
                            ? 'h-full w-full object-fill'
                            : 'h-full w-full object-contain'
                      } ${activeBackend === 'mse' ? 'block' : 'hidden'}`}
                    />
                  </div>
                </div>

                {/* Tactile Side Hardware Rail (outside bezel, zero screen overlap) */}
                {showSideRail && (
                  <div
                    onPointerDown={(e) => e.stopPropagation()}
                    className="flex flex-col items-center gap-1 rounded-2xl border border-white/10 bg-[#0d1320]/85 p-1.5 text-slate-300 shadow-xl backdrop-blur-xl"
                  >
                    <button
                      type="button"
                      onClick={() => sendPhoneControl('volume_up')}
                      className="flex h-8 w-8 items-center justify-center rounded-xl transition hover:bg-white/10 hover:text-white"
                      title="音量 +"
                    >
                      <Volume2 className="h-4 w-4" />
                    </button>
                    <button
                      type="button"
                      onClick={() => sendPhoneControl('volume_down')}
                      className="flex h-8 w-8 items-center justify-center rounded-xl transition hover:bg-white/10 hover:text-white"
                      title="音量 −"
                    >
                      <Volume1 className="h-4 w-4" />
                    </button>
                    <div className="my-0.5 h-px w-5 bg-white/10" />
                    <button
                      type="button"
                      onClick={handleTogglePhoneScreenOff}
                      className={`flex h-8 w-8 items-center justify-center rounded-xl transition ${
                        phoneScreenOff
                          ? 'bg-amber-500/25 text-amber-300 ring-1 ring-amber-400/50'
                          : 'hover:bg-white/10 hover:text-white'
                      }`}
                      title={phoneScreenOff ? '点亮手机物理屏' : '息屏省电控机'}
                    >
                      {phoneScreenOff ? (
                        <Sun className="h-4 w-4" />
                      ) : (
                        <Moon className="h-4 w-4" />
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={() => sendPhoneControl('rotate')}
                      className="flex h-8 w-8 items-center justify-center rounded-xl transition hover:bg-white/10 hover:text-white"
                      title="旋转屏幕"
                    >
                      <RotateCw className="h-4 w-4" />
                    </button>
                    <button
                      type="button"
                      onClick={() => sendPhoneControl('notifications')}
                      className="flex h-8 w-8 items-center justify-center rounded-xl transition hover:bg-white/10 hover:text-white"
                      title="下拉通知栏"
                    >
                      <Bell className="h-4 w-4" />
                    </button>
                    <div className="my-0.5 h-px w-5 bg-white/10" />
                    <button
                      type="button"
                      onClick={() => sendPhoneControl('power')}
                      className="flex h-8 w-8 items-center justify-center rounded-xl text-rose-300/90 transition hover:bg-rose-500/20 hover:text-rose-200"
                      title="电源键（锁屏 / 唤醒）"
                    >
                      <Power className="h-4 w-4" />
                    </button>
                  </div>
                )}
              </div>

              {/* Connecting / Error / Closed Overlay */}
              {(phase !== 'live' || !hasFirstFrame) && (
                <div className="absolute inset-0 z-20 flex items-center justify-center bg-[#070a11]/75 p-4 backdrop-blur-sm">
                  <div className="w-full max-w-sm space-y-3 rounded-2xl border border-white/10 bg-[#0d1320]/95 p-5 text-center shadow-2xl">
                    <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-2xl bg-sky-500/15 text-sky-400 ring-1 ring-sky-400/25">
                      <Smartphone className="h-5 w-5" />
                    </div>
                    <div className="text-sm font-semibold text-white">
                      {phase === 'error'
                        ? '无法建立实时手机远控'
                        : phase === 'closed'
                          ? '手机远控会话已断开'
                          : '正在连接手机画面…'}
                    </div>
                    <p className="text-xs leading-relaxed text-slate-300">
                      {errorMsg || statusMsg}
                    </p>
                    <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
                      <Button
                        type="button"
                        size="sm"
                        className="h-8 text-xs"
                        onClick={() => setConnSeq((s) => s + 1)}
                      >
                        <RefreshCw className="h-3.5 w-3.5" />
                        重试连接
                      </Button>
                      {onFallbackLite && (
                        <Button
                          type="button"
                          size="sm"
                          variant="secondary"
                          className="h-8 text-xs"
                          onClick={onFallbackLite}
                        >
                          轻量截屏点控
                        </Button>
                      )}
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-8 text-xs text-slate-300"
                        onClick={onClose}
                      >
                        关闭
                      </Button>
                    </div>
                  </div>
                </div>
              )}

              {/* Uncaptured keyboard focus banner */}
              {phase === 'live' && hasFirstFrame && !keyboardCaptured && !notice && (
                <div className="pointer-events-none absolute top-2 left-1/2 z-30 -translate-x-1/2 whitespace-nowrap rounded-full border border-sky-400/40 bg-[#0c1220]/90 px-3.5 py-1 text-[11px] text-sky-100 shadow-lg backdrop-blur-md">
                  键盘未捕获 · 点击画面进入焦点
                </div>
              )}

              {/* Toast Feedback Pill */}
              {notice && (
                <div className="pointer-events-none absolute bottom-1.5 left-1/2 z-30 -translate-x-1/2 whitespace-nowrap rounded-full border border-white/15 bg-[#0c1220]/90 px-3.5 py-1 text-[11px] text-slate-100 shadow-lg backdrop-blur-md">
                  {notice}
                </div>
              )}
            </div>

            {/* Inline Quick IME Bar (sits cleanly in layout flow above dock — zero screen overlap) */}
            {phoneImeOpen && (
              <form
                onPointerDown={(e) => e.stopPropagation()}
                onSubmit={(e) => {
                  e.preventDefault();
                  submitPhoneIme();
                }}
                className="relative z-20 mt-2 flex w-full max-w-md shrink-0 items-center gap-1.5 rounded-2xl border border-sky-400/30 bg-[#0d1320]/95 p-1.5 shadow-xl backdrop-blur-xl"
              >
                <input
                  value={phoneImeText}
                  onChange={(e) => setPhoneImeText(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') {
                      e.preventDefault();
                      setPhoneImeOpen(false);
                    }
                  }}
                  placeholder="输入中文或文本，回车直接发送到手机…"
                  autoFocus
                  className="h-8 flex-1 rounded-xl border border-white/10 bg-black/40 px-3 text-xs text-white placeholder:text-slate-500 outline-none focus:border-sky-400/60"
                />
                <button
                  type="submit"
                  disabled={!phoneImeText}
                  className="inline-flex h-8 items-center gap-1 rounded-xl bg-sky-600 px-3 text-[11px] font-medium text-white transition hover:bg-sky-500 disabled:opacity-40"
                >
                  <Send className="h-3 w-3" />
                  发送
                </button>
                <button
                  type="button"
                  onClick={() => setPhoneImeOpen(false)}
                  className="inline-flex h-8 w-8 items-center justify-center rounded-xl text-slate-400 hover:bg-white/10 hover:text-white"
                  title="关闭输入框"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              </form>
            )}

            {/* Dedicated Bottom Navigation Dock (100% BELOW phone bezel, zero obstruction) */}
            <div
              onPointerDown={(e) => e.stopPropagation()}
              className="relative z-20 mt-2.5 flex shrink-0 items-center justify-center"
            >
              <div className="flex items-center gap-1 rounded-2xl border border-white/12 bg-[#0d1320]/90 px-2 py-1.5 text-slate-200 shadow-[0_12px_36px_rgba(0,0,0,0.55)] backdrop-blur-xl">
                <button
                  type="button"
                  onClick={() => sendPhoneControl('back')}
                  className="inline-flex h-8 items-center gap-1.5 rounded-xl px-3 text-xs font-medium transition hover:bg-white/10 hover:text-white active:scale-95"
                  title="返回 (右键 / Esc)"
                >
                  <ArrowLeft className="h-4 w-4" />
                  <span className="hidden sm:inline">返回</span>
                </button>
                <button
                  type="button"
                  onClick={() => sendPhoneControl('recents')}
                  className="inline-flex h-8 items-center gap-1.5 rounded-xl px-3 text-xs font-medium transition hover:bg-white/10 hover:text-white active:scale-95"
                  title="多任务视图"
                >
                  <Square className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">多任务</span>
                </button>
                <button
                  type="button"
                  onClick={() => sendPhoneControl('home')}
                  className="inline-flex h-8 items-center gap-1.5 rounded-xl px-3 text-xs font-medium transition hover:bg-white/10 hover:text-white active:scale-95"
                  title="回到桌面"
                >
                  <Circle className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">桌面</span>
                </button>

                <div className="mx-1 h-4 w-px bg-white/12" />

                {!showSideRail && (
                  <>
                    <button
                      type="button"
                      onClick={handleTogglePhoneScreenOff}
                      className={`inline-flex h-8 w-8 items-center justify-center rounded-xl transition ${
                        phoneScreenOff
                          ? 'bg-amber-500/25 text-amber-300'
                          : 'hover:bg-white/10 hover:text-white'
                      }`}
                      title={phoneScreenOff ? '点亮手机屏幕' : '息屏控机'}
                    >
                      {phoneScreenOff ? (
                        <Sun className="h-4 w-4" />
                      ) : (
                        <Moon className="h-4 w-4" />
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={() => sendPhoneControl('rotate')}
                      className="inline-flex h-8 w-8 items-center justify-center rounded-xl transition hover:bg-white/10 hover:text-white"
                      title="旋转屏幕"
                    >
                      <RotateCw className="h-4 w-4" />
                    </button>
                  </>
                )}

                <button
                  type="button"
                  onClick={() => togglePhoneWorkbenchTab('apps')}
                  className={`inline-flex h-8 items-center gap-1.5 rounded-xl px-3 text-xs font-medium transition active:scale-95 ${
                    phoneWorkbenchOpen && phoneWorkbenchTab === 'apps'
                      ? 'bg-sky-500/25 text-sky-200 ring-1 ring-sky-400/45'
                      : 'hover:bg-white/10 hover:text-white'
                  }`}
                  title="应用面板 · 小窗启动 App"
                >
                  <Grid2x2 className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">应用</span>
                </button>

                <button
                  type="button"
                  onClick={() => setPhoneImeOpen((v) => !v)}
                  className={`inline-flex h-8 items-center gap-1.5 rounded-xl px-3 text-xs font-medium transition active:scale-95 ${
                    phoneImeOpen
                      ? 'bg-sky-500/25 text-sky-200 ring-1 ring-sky-400/45'
                      : 'hover:bg-white/10 hover:text-white'
                  }`}
                  title="快捷中文/文本输入"
                >
                  <Keyboard className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">输入</span>
                </button>

                <button
                  type="button"
                  onClick={() => togglePhoneWorkbenchTab('settings')}
                  className={`inline-flex h-8 items-center gap-1.5 rounded-xl px-3 text-xs font-medium transition active:scale-95 ${
                    phoneWorkbenchOpen && phoneWorkbenchTab === 'settings'
                      ? 'bg-sky-500/25 text-sky-200 ring-1 ring-sky-400/45'
                      : 'hover:bg-white/10 hover:text-white'
                  }`}
                  title="画质、声音与连接设置"
                >
                  <Settings className="h-3.5 w-3.5" />
                  <span className="hidden sm:inline">设置</span>
                </button>
              </div>
            </div>
          </div>

          {/* Right Collapsible Phone Workbench (Apps / Input & Clipboard / Settings) */}
          <AndroidPhoneWorkbench
            open={phoneWorkbenchOpen}
            activeTab={phoneWorkbenchTab}
            onTabChange={setPhoneWorkbenchTab}
            onClose={() => setPhoneWorkbenchOpen(false)}
            target={target}
            accessKey={accessKey}
            phase={phase}
            routeLabel={routeLabel}
            screenOff={phoneScreenOff}
            onToggleScreenOff={handleTogglePhoneScreenOff}
            onSendPhoneControl={sendPhoneControl}
            onSendImeCommit={sendPhoneImeText}
            onSendClipboard={handleSendClipboardText}
            remoteClip={remoteClip}
            onCopyRemoteClip={() => void handleCopyRemoteClip()}
            clipCopied={clipCopied}
            liveFps={liveFps}
            onSetLiveFps={handleSetLiveFps}
            liveBitrateMbps={liveBitrateMbps}
            onSetLiveBitrate={handleSetLiveBitrate}
            audioMode={audioMode}
            onSetAudioMode={handleSetAudioMode}
            localMuted={localMuted}
            onToggleLocalMute={handleToggleLocalMute}
            fitMode={fitMode}
            onSelectFitMode={handleSelectFitMode}
            decoderPref={decoderPref}
            activeBackend={activeBackend}
            webCodecsCapable={webCodecsCapable}
            onChangeDecoder={handleChangeDecoder}
            onRefreshIdr={() => {
              sendJson({ t: 'refresh' });
              setNotice('已请求刷新关键帧');
            }}
            onResetInputs={() => {
              resetRemoteInputs();
              setNotice('已重置远端键鼠状态');
            }}
            onReconnect={() => setConnSeq((s) => s + 1)}
            onOpenNativeAppsModal={onOpenAndroidApps}
            onFallbackLite={onFallbackLite}
            onNotice={setNotice}
          />
        </div>
      </div>
    );
  }

  return (
    <div
      ref={rootRef}
      className="fixed inset-0 z-[60] flex flex-col overflow-hidden bg-[#05070b] text-slate-100 select-none"
    >
      {!toolbarPinned && (
        <div className="fixed inset-x-0 top-0 z-30 h-3" onMouseEnter={() => setToolbarHover(true)} />
      )}

      {/* Floating Top Control Bar */}
      <header
        onMouseEnter={() => setToolbarHover(true)}
        onMouseLeave={() => setToolbarHover(false)}
        className={`relative z-30 flex flex-wrap items-center justify-between gap-2 border-b border-white/10 bg-[#0b0f17]/95 px-3 py-1.5 backdrop-blur-md transition-all duration-200 ${
          showToolbar ? 'translate-y-0 opacity-100' : 'pointer-events-none -translate-y-full opacity-0'
        }`}
      >
        <div className="flex min-w-0 items-center gap-2">
          <span
            className={`h-2 w-2 shrink-0 rounded-full ${
              phase === 'live'
                ? 'bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.8)]'
                : phase === 'connecting'
                  ? 'animate-pulse bg-amber-400'
                  : 'bg-red-500'
            }`}
          />
          <span className="truncate text-xs font-semibold text-white">{target.title}</span>
          <span className="hidden rounded bg-white/10 px-1.5 py-0.5 font-mono text-[10px] text-slate-300 sm:inline">
            {target.isSelf
              ? '本机环回预览'
              : clientIsLocal && streamRouteAddr && !streamRouteAddr.startsWith('127.0.0.1:')
                ? `TUN UDP 直连 · ${streamRouteAddr}`
                : clientIsLocal
                  ? `P2P Ch2 加密串流${target.virtualIp ? ` · ${target.virtualIp}` : ''}`
                  : `Link 加密桥接${target.virtualIp ? ` · ${target.virtualIp}` : ''}`}
          </span>
          {phase === 'live' && (
            <span
              className="inline-flex items-center gap-1.5 rounded bg-emerald-500/15 px-2 py-0.5 font-mono text-[10px] text-emerald-300"
              title={backendNote || undefined}
            >
              <span>
                <span ref={statsResSpanRef} className="hidden sm:inline" />
                <span ref={statsMetricsSpanRef}>0 FPS · —</span>
              </span>
              <span className="hidden rounded bg-white/10 px-1 text-[9px] uppercase text-white/90 sm:inline">
                {activeBackend === 'webcodecs'
                  ? 'WebCodecs'
                  : activeBackend === 'mse'
                    ? 'MSE'
                    : '—'}
              </span>
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1">
          {displays.length > 0 && (
            <div className="relative">
              <button
                type="button"
                onClick={() => setOpenMenu((m) => (m === 'displays' ? 'none' : 'displays'))}
                className="inline-flex h-7 items-center gap-1 rounded-md border border-white/10 bg-white/5 px-2 text-[11px] text-slate-200 hover:bg-white/15"
              >
                <Monitor className="h-3.5 w-3.5" />
                <span className="hidden max-w-[80px] truncate lg:inline">
                  {activeDisplay || '切屏'}
                </span>
                {openMenu === 'displays' ? (
                  <ChevronUp className="h-3 w-3" />
                ) : (
                  <ChevronDown className="h-3 w-3" />
                )}
              </button>
              {openMenu === 'displays' && (
                <div className="absolute right-0 top-9 z-40 w-56 rounded-xl border border-white/15 bg-[#101622] p-1.5 shadow-2xl">
                  {displays.map((d) => (
                    <button
                      key={d.name}
                      type="button"
                      onClick={() => {
                        sendJson({ t: 'select_display', name: d.name });
                        setOpenMenu('none');
                      }}
                      className={`flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-xs ${
                        d.name === activeDisplay
                          ? 'bg-emerald-500/20 text-emerald-300'
                          : 'text-slate-200 hover:bg-white/10'
                      }`}
                    >
                      <span className="truncate font-medium">
                        {d.name}
                        {d.primary ? ' (主)' : ''}
                      </span>
                      <span className="font-mono text-[10px] text-slate-400">
                        {d.width}×{d.height}
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </div>
          )}

          {/* Live Stream Quality & Black-Bar Display Menu */}
          <div className="relative">
            <button
              type="button"
              onClick={() => setOpenMenu((m) => (m === 'stream' ? 'none' : 'stream'))}
              className={`inline-flex h-7 items-center gap-1 rounded-md border px-2 text-[11px] ${
                openMenu === 'stream'
                  ? 'border-emerald-400/60 bg-emerald-500/20 text-emerald-200'
                  : 'border-white/10 bg-white/5 text-slate-200 hover:bg-white/15'
              }`}
              title="实时调整远端帧率/码率/分辨率与画面填充（消除黑边）"
            >
              <Sliders className="h-3.5 w-3.5 text-sky-400" />
              <span className="hidden md:inline">
                画质·{fitModeLabel(fitMode)}
              </span>
            </button>
            {openMenu === 'stream' && (
              <div
                onPointerDown={(e) => e.stopPropagation()}
                className="absolute right-0 top-9 z-40 w-72 space-y-2.5 rounded-xl border border-white/15 bg-[#101622] p-3 text-xs shadow-2xl"
              >
                <div className="flex items-center justify-between">
                  <span className="font-semibold text-white">串流参数与画面（实时生效）</span>
                  <button
                    type="button"
                    onClick={() => setOpenMenu('none')}
                    className="text-slate-400 hover:text-white"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>

                {/* Black-bar elimination / Fit Mode */}
                <div>
                  <div className="mb-1 flex items-center justify-between text-[10px] text-slate-400">
                    <span>消除黑边（画面填充）</span>
                    <span className="font-mono text-[9px] text-slate-500">Ctrl+Alt+F</span>
                  </div>
                  <div className="grid grid-cols-3 gap-1">
                    {(['contain', 'cover', 'stretch'] as const).map((m) => (
                      <button
                        key={m}
                        type="button"
                        onClick={() => handleSelectFitMode(m)}
                        className={`rounded-lg px-2 py-1.5 text-[11px] font-medium transition-colors ${
                          fitMode === m
                            ? 'bg-sky-500/25 text-sky-200 ring-1 ring-sky-400/50'
                            : 'bg-white/5 text-slate-300 hover:bg-white/15'
                        }`}
                      >
                        {fitModeLabel(m)}
                      </button>
                    ))}
                  </div>
                </div>

                {/* Live FPS */}
                <div className="border-t border-white/10 pt-2">
                  <div className="mb-1 text-[10px] text-slate-400">远端目标帧率（免重连）</div>
                  <div className="grid grid-cols-5 gap-1">
                    {[30, 60, 90, 120, 144].map((fps) => (
                      <button
                        key={fps}
                        type="button"
                        onClick={() => handleSetLiveFps(fps)}
                        className={`rounded-lg px-1 py-1.5 text-[11px] font-medium ${
                          liveFps === fps
                            ? 'bg-emerald-500/25 text-emerald-300 ring-1 ring-emerald-400/50'
                            : 'bg-white/5 text-slate-300 hover:bg-white/15'
                        }`}
                      >
                        {fps}
                      </button>
                    ))}
                  </div>
                </div>

                {/* Live Bitrate */}
                <div className="border-t border-white/10 pt-2">
                  <div className="mb-1 text-[10px] text-slate-400">远端码率上限（免重连）</div>
                  <div className="grid grid-cols-3 gap-1">
                    {[4, 8, 12, 20, 32, 50].map((mbps) => (
                      <button
                        key={mbps}
                        type="button"
                        onClick={() => handleSetLiveBitrate(mbps)}
                        className={`rounded-lg px-1.5 py-1.5 text-[11px] font-medium ${
                          liveBitrateMbps === mbps
                            ? 'bg-emerald-500/25 text-emerald-300 ring-1 ring-emerald-400/50'
                            : 'bg-white/5 text-slate-300 hover:bg-white/15'
                        }`}
                      >
                        {mbps} Mbps
                      </button>
                    ))}
                  </div>
                </div>

                {/* Remote Resolution (PC targets) */}
                {!target.isAndroid && (
                  <div className="border-t border-white/10 pt-2">
                    <div className="mb-1 text-[10px] text-slate-400">远端分辨率（适配窗口去黑边）</div>
                    <div className="grid grid-cols-4 gap-1">
                      <button
                        type="button"
                        onClick={() => {
                          handleFitResolution();
                          setOpenMenu('none');
                        }}
                        className="rounded-lg bg-sky-500/15 px-1.5 py-1.5 text-[11px] font-medium text-sky-300 hover:bg-sky-500/25"
                      >
                        匹配窗口
                      </button>
                      {[
                        { label: '720P', w: 1280, h: 720 },
                        { label: '1080P', w: 1920, h: 1080 },
                        { label: '1440P', w: 2560, h: 1440 },
                      ].map((res) => (
                        <button
                          key={res.label}
                          type="button"
                          onClick={() => {
                            handleSetPresetResolution(res.w, res.h);
                            setOpenMenu('none');
                          }}
                          className="rounded-lg bg-white/5 px-1.5 py-1.5 text-[11px] font-medium text-slate-300 hover:bg-white/15"
                        >
                          {res.label}
                        </button>
                      ))}
                    </div>
                  </div>
                )}

                {/* Decoder */}
                <div className="border-t border-white/10 pt-2">
                  <div className="mb-1 text-[10px] text-slate-400">浏览器解码器</div>
                  <div className="grid grid-cols-3 gap-1">
                    {(['auto', 'webcodecs', 'mse'] as const).map((pref) => (
                      <button
                        key={pref}
                        type="button"
                        disabled={pref === 'webcodecs' && !webCodecsCapable}
                        onClick={() => handleChangeDecoder(pref)}
                        className={`rounded-lg px-1.5 py-1 text-[10px] font-medium disabled:opacity-40 ${
                          decoderPref === pref
                            ? 'bg-emerald-500/25 text-emerald-300'
                            : 'bg-white/5 text-slate-300 hover:bg-white/15'
                        }`}
                      >
                        {pref === 'auto' ? '自动' : pref === 'webcodecs' ? 'WebCodecs' : 'MSE'}
                      </button>
                    ))}
                  </div>
                </div>
              </div>
            )}
          </div>

          <button
            type="button"
            onClick={handleFitResolution}
            className="inline-flex h-7 items-center gap-1 rounded-md border border-white/10 bg-white/5 px-2 text-[11px] text-slate-200 hover:bg-white/15"
            title="适配远端分辨率"
          >
            <RefreshCw className="h-3 w-3" />
            <span className="hidden xl:inline">适配分辨率</span>
          </button>

          <button
            type="button"
            onClick={handleCycleAudio}
            className="inline-flex h-7 items-center gap-1 rounded-md border border-white/10 bg-white/5 px-2 text-[11px] text-slate-200 hover:bg-white/15"
            title="切换声音路由"
          >
            <Volume2 className="h-3.5 w-3.5 text-emerald-400" />
            <span className="hidden xl:inline">{audioModeLabel(audioMode)}</span>
          </button>
          <button
            type="button"
            onClick={handleToggleLocalMute}
            className={`inline-flex h-7 w-7 items-center justify-center rounded-md border border-white/10 text-slate-200 hover:bg-white/15 ${
              localMuted ? 'bg-amber-500/20 text-amber-300' : 'bg-white/5'
            }`}
            title={localMuted ? '取消浏览器静音' : '浏览器静音'}
          >
            {localMuted ? <VolumeX className="h-3.5 w-3.5" /> : <Volume2 className="h-3.5 w-3.5" />}
          </button>

          <button
            type="button"
            onClick={handleToggleKeyboardCapture}
            className={`inline-flex h-7 items-center gap-1 rounded-md border px-2 text-[11px] ${
              keyboardCaptured
                ? 'border-emerald-400/50 bg-emerald-500/15 text-emerald-200 hover:bg-emerald-500/25'
                : 'border-amber-400/60 bg-amber-500/20 text-amber-200 hover:bg-amber-500/30'
            }`}
            title={
              keyboardCaptured
                ? '键盘已捕获 · 双击 Win 退出焦点'
                : '键盘未捕获 · 点击画面进入焦点'
            }
          >
            <Keyboard className="h-3.5 w-3.5" />
            <span className="hidden xl:inline">
              {keyboardCaptured ? '已捕获焦点' : '未捕获焦点'}
            </span>
          </button>

          <button
            type="button"
            onClick={handleTogglePointerLock}
            className={`inline-flex h-7 items-center gap-1 rounded-md border px-2 text-[11px] ${
              pointerLocked
                ? 'border-emerald-400/60 bg-emerald-500/20 text-emerald-200'
                : 'border-white/10 bg-white/5 text-slate-200 hover:bg-white/15'
            }`}
            title="相对鼠标锁定 (Ctrl+Alt+M)"
          >
            <Crosshair className="h-3.5 w-3.5" />
            <span className="hidden xl:inline">{pointerLocked ? '已锁定' : '相对鼠标'}</span>
          </button>

          {/* Clipboard */}
          <div className="relative">
            <button
              type="button"
              onClick={() => setOpenMenu((m) => (m === 'clipboard' ? 'none' : 'clipboard'))}
              className={`inline-flex h-7 items-center gap-1 rounded-md border px-2 text-[11px] ${
                openMenu === 'clipboard'
                  ? 'border-emerald-400/50 bg-emerald-500/20 text-emerald-200'
                  : 'border-white/10 bg-white/5 text-slate-200 hover:bg-white/15'
              }`}
            >
              <Clipboard className="h-3.5 w-3.5" />
              <span className="hidden xl:inline">剪贴板</span>
            </button>
            {openMenu === 'clipboard' && (
              <div className="absolute right-0 top-9 z-40 w-80 space-y-2.5 rounded-xl border border-white/15 bg-[#101622] p-3 text-xs shadow-2xl">
                <div className="flex items-center justify-between">
                  <span className="font-semibold text-white">双向剪贴板 / 文本上屏</span>
                  <button
                    type="button"
                    onClick={() => setOpenMenu('none')}
                    className="text-slate-400 hover:text-white"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
                <textarea
                  rows={3}
                  value={clipInput}
                  onChange={(e) => setClipInput(e.target.value)}
                  placeholder="输入或粘贴文本发送到远端…"
                  className="w-full rounded-lg border border-white/15 bg-black/40 p-2 text-xs text-white placeholder:text-slate-500 focus:border-emerald-400/60 focus:outline-none"
                />
                <div className="flex items-center justify-end gap-1.5">
                  <Button
                    type="button"
                    size="sm"
                    variant="secondary"
                    className="h-7 px-2.5 text-[11px]"
                    disabled={!clipInput}
                    onClick={() => handlePushClipboard(false)}
                  >
                    仅同步
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    className="h-7 px-2.5 text-[11px]"
                    disabled={!clipInput}
                    onClick={() => handlePushClipboard(true)}
                  >
                    <Send className="h-3 w-3" /> 发送并粘贴
                  </Button>
                </div>
                <div className="border-t border-white/10 pt-2">
                  <div className="mb-1 flex items-center justify-between text-[11px] text-slate-400">
                    <span>远端剪贴板</span>
                    <button
                      type="button"
                      disabled={!remoteClip}
                      onClick={() => void handleCopyRemoteClip()}
                      className="inline-flex items-center gap-1 text-emerald-400 hover:underline disabled:opacity-40"
                    >
                      {clipCopied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                      {clipCopied ? '已复制' : '复制'}
                    </button>
                  </div>
                  <div className="max-h-20 overflow-y-auto break-all rounded-lg bg-black/35 p-2 font-mono text-[11px] text-slate-300">
                    {remoteClip || '尚无远端剪贴板内容'}
                  </div>
                </div>
              </div>
            )}
          </div>

          {/* Keys & Decoder Menu */}
          <div className="relative">
            <button
              type="button"
              onClick={() => setOpenMenu((m) => (m === 'keys' ? 'none' : 'keys'))}
              className="inline-flex h-7 items-center gap-1 rounded-md border border-white/10 bg-white/5 px-2 text-[11px] text-slate-200 hover:bg-white/15"
            >
              <Keyboard className="h-3.5 w-3.5" />
              <span className="hidden lg:inline">快捷键</span>
            </button>
            {openMenu === 'keys' && (
              <div className="absolute right-0 top-9 z-40 w-56 space-y-1 rounded-xl border border-white/15 bg-[#101622] p-1.5 text-xs shadow-2xl">
                <button
                  type="button"
                  onClick={() => sendKeyCombo([0x001d, 0x0038, 0xe053])}
                  className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left hover:bg-white/10"
                >
                  <span>Ctrl + Alt + Del</span>
                  <span className="text-[10px] text-slate-400">安全菜单</span>
                </button>
                <button
                  type="button"
                  onClick={() => sendKeyCombo([0xe05b])}
                  className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left hover:bg-white/10"
                >
                  <span>Win / Super</span>
                  <span className="text-[10px] text-slate-400">开始菜单</span>
                </button>
                <button
                  type="button"
                  onClick={() => sendKeyCombo([0x0038, 0x000f])}
                  className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left hover:bg-white/10"
                >
                  <span>Alt + Tab</span>
                  <span className="text-[10px] text-slate-400">切窗口</span>
                </button>
                <div className="my-1 border-t border-white/10 pt-1 px-2.5 py-1 text-[10px] text-slate-400">
                  画质 / 帧率 / 消除黑边请点顶栏「画质」菜单（免重连实时生效）
                </div>
              </div>
            )}
          </div>

          {onFallbackLite && (
            <button
              type="button"
              onClick={onFallbackLite}
              className="inline-flex h-7 items-center gap-1 rounded-md border border-white/10 bg-white/5 px-2 text-[11px] text-slate-200 hover:bg-white/15"
              title="切换至免编码轻量截屏点控模式"
            >
              <span>轻量点控</span>
            </button>
          )}

          {!target.isAndroid &&
            target.screenIndex === 1 &&
            target.totalScreens &&
            target.totalScreens > 1 && (
              <button
                type="button"
                onClick={() => {
                  const basePort = target.streamPort ?? DEFAULT_STREAM_UDP_PORT;
                  const baseTitle = target.title.replace(/\s*·\s*屏\s*\d+(?:\/\d+)?$/, '');
                  const total = target.totalScreens || 2;
                  let blocked = 0;
                  for (let idx = 2; idx <= total; idx++) {
                    const secTarget: StreamAssetTarget = {
                      ...target,
                      title: `${baseTitle} · 屏 ${idx}/${total}`,
                      streamPort: basePort + (idx - 1),
                      display: `@${idx}`,
                      screenIndex: idx,
                      totalScreens: total,
                      audioMode: 'host',
                    };
                    const win = window.open(buildStandaloneStreamUrl(secTarget), '_blank');
                    if (!win) blocked += 1;
                  }
                  if (blocked > 0) {
                    setNotice('浏览器拦截了副屏标签页，请在地址栏允许本站弹出式窗口后重试');
                  } else {
                    setNotice(`已在新标签页打开其余 ${total - 1} 块副屏`);
                  }
                }}
                className="inline-flex h-7 items-center gap-1 rounded-md border border-sky-400/40 bg-sky-500/15 px-2 text-[11px] text-sky-200 hover:bg-sky-500/25"
                title="在新标签页打开或重开其余副屏串流"
              >
                <Layers className="h-3.5 w-3.5" />
                <span className="hidden sm:inline">打开副屏</span>
              </button>
            )}

          {!standalone && (
            <button
              type="button"
              onClick={() => window.open(buildStandaloneStreamUrl(target), '_blank', 'noopener')}
              className="inline-flex h-7 w-7 items-center justify-center rounded-md border border-white/10 bg-white/5 text-slate-200 hover:bg-white/15"
              title="在新标签页独立打开"
            >
              <ExternalLink className="h-3.5 w-3.5" />
            </button>
          )}

          <button
            type="button"
            onClick={handleToggleFullscreen}
            className="inline-flex h-7 w-7 items-center justify-center rounded-md border border-white/10 bg-white/5 text-slate-200 hover:bg-white/15"
            title={isFullscreen ? '退出全屏' : '全屏'}
          >
            {isFullscreen ? <Minimize2 className="h-3.5 w-3.5" /> : <Maximize2 className="h-3.5 w-3.5" />}
          </button>

          <button
            type="button"
            onClick={() => setToolbarPinned((v) => !v)}
            className="inline-flex h-7 w-7 items-center justify-center rounded-md border border-white/10 bg-white/5 text-slate-200 hover:bg-white/15"
            title={toolbarPinned ? '自动隐藏顶栏' : '固定顶栏'}
          >
            {toolbarPinned ? <Pin className="h-3.5 w-3.5" /> : <PinOff className="h-3.5 w-3.5" />}
          </button>

          <button
            type="button"
            onClick={onClose}
            className="inline-flex h-7 items-center gap-1 rounded-md border border-red-500/40 bg-red-500/20 px-2.5 text-[11px] font-medium text-red-200 hover:bg-red-500/35"
          >
            <X className="h-3.5 w-3.5" />
            <span>断开</span>
          </button>
        </div>
      </header>

      {/* Main Video Stage */}
      <div
        ref={stageRef}
        tabIndex={0}
        onPointerMove={handlePointerMove}
        onPointerDown={handlePointerDown}
        onPointerUp={handlePointerUp}
        onPointerCancel={resetRemoteInputs}
        onContextMenu={(e) => e.preventDefault()}
        style={{ cursor: 'default', touchAction: 'none' }}
        className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-[#060910] outline-none"
      >
        <canvas
          ref={canvasRef}
          className={`${
            fitMode === 'cover'
              ? 'h-full w-full object-cover'
              : fitMode === 'stretch'
                ? 'h-full w-full object-fill'
                : 'h-full w-full object-contain'
          } ${activeBackend === 'webcodecs' ? 'block' : 'hidden'}`}
        />
        <video
          ref={videoRef}
          muted
          playsInline
          autoPlay
          className={`${
            fitMode === 'cover'
              ? 'h-full w-full object-cover'
              : fitMode === 'stretch'
                ? 'h-full w-full object-fill'
                : 'h-full w-full object-contain'
          } ${activeBackend === 'mse' ? 'block' : 'hidden'}`}
        />

        {(phase !== 'live' || !hasFirstFrame) && (
          <div className="absolute inset-0 z-20 flex items-center justify-center bg-[#05070b]/90 p-6">
            <div className="w-full max-w-md space-y-3 rounded-xl border border-white/10 bg-[#0d1320] p-5 text-center shadow-2xl">
              <div className="text-sm font-semibold text-white">
                {phase === 'error'
                  ? '无法建立实时远程控制'
                  : phase === 'closed'
                    ? '远控会话已断开'
                    : '正在建立加密串流…'}
              </div>
              <p className="text-xs leading-relaxed text-slate-300">
                {errorMsg || statusMsg}
              </p>
              <div className="flex flex-wrap items-center justify-center gap-2 pt-2">
                <Button
                  type="button"
                  size="sm"
                  className="h-8 text-xs"
                  onClick={() => setConnSeq((s) => s + 1)}
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  重试串流
                </Button>
                {onFallbackLite && (
                  <Button
                    type="button"
                    size="sm"
                    variant="secondary"
                    className="h-8 text-xs"
                    onClick={onFallbackLite}
                  >
                    改用轻量截屏点控
                  </Button>
                )}
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-8 text-xs text-slate-300"
                  onClick={onClose}
                >
                  关闭
                </Button>
              </div>
            </div>
          </div>
        )}

        {phase === 'live' && hasFirstFrame && !keyboardCaptured && !notice && (
          <div className="pointer-events-none absolute top-3 left-1/2 z-30 -translate-x-1/2 whitespace-nowrap rounded-full border border-sky-400/40 bg-[#0c1220]/90 px-3.5 py-1 text-xs text-sky-100 shadow-lg backdrop-blur">
            键盘未捕获 · 点击画面进入焦点
          </div>
        )}

        {notice && (
          <div className="pointer-events-none absolute bottom-14 left-1/2 z-30 -translate-x-1/2 rounded-full border border-white/15 bg-black/75 px-3.5 py-1 text-xs text-slate-100 backdrop-blur">
            {notice}
          </div>
        )}
      </div>
    </div>
  );
}
