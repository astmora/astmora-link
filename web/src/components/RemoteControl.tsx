import { useEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type PointerEvent, type WheelEvent } from 'react';
import { Clipboard, Hand, Keyboard, Layers, Monitor, Play, RefreshCw, RotateCcw, Square, X } from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Input, Select } from './ui/input';
import { PlatformBadge } from './PlatformIcons';
import { WIN_DOUBLE_TAP_RELEASE_MS, isWinKeyCode } from '../lib/keyboardFocus';

export interface RemoteAsset {
  id: string;
  name: string;
  kind: string;
  online: boolean;
  host_platform?: string;
  is_primary_node: boolean;
  host_node_id?: string;
}

export type RemoteProfile = 'android' | 'harmony' | 'windows' | 'linux';

interface UiNodeItem {
  id?: string;
  shortId?: string;
  text: string;
  role?: string;
  automationId?: string;
  clickable?: boolean;
  editable?: boolean;
}

interface ControlStateInfo {
  owner: 'idle' | 'human' | 'agent' | 'paused_by_human' | string;
  human_takeover: boolean;
  stream_active: boolean;
  active_display?: string | null;
  agent_display?: string | null;
  virtual_displays?: string[];
  human_hold_ms?: number;
  pause_reason?: string | null;
}

interface DisplayInfo {
  name: string;
  width: number;
  height: number;
  primary: boolean;
  is_virtual: boolean;
}

interface InvokeResult {
  ok: boolean;
  result?: {
    mime?: string;
    image_b64?: string;
    source?: string;
    text?: string;
    nodes?: UiNodeItem[];
    window?: { title?: string; processName?: string; hwnd?: number } | null;
    controlState?: ControlStateInfo;
    displays?: DisplayInfo[];
    stdout?: string;
    stderr?: string;
    exit_code?: number;
  } | null;
  error?: string | null;
}

export function remoteProfile(asset: RemoteAsset): RemoteProfile | null {
  const terminal = ['phone', 'tablet', 'desktop', 'server', 'nas', 'router', 'edge'].includes(asset.kind);
  if (!terminal) return null;
  if (!asset.is_primary_node && !asset.host_node_id) return null;
  switch (asset.host_platform) {
    case 'android':
      return 'android';
    case 'harmonyos':
      return 'harmony';
    case 'windows':
      return 'windows';
    case 'linux':
    case 'openwrt':
      return 'linux';
    case 'macos':
      return 'linux';
    default:
      return asset.kind === 'phone' || asset.kind === 'tablet' ? 'android' : 'linux';
  }
}

function profileLabel(profile: RemoteProfile, platform?: string) {
  if (platform === 'macos') return 'macOS';
  switch (profile) {
    case 'android':
      return 'Android';
    case 'harmony':
      return '鸿蒙';
    case 'windows':
      return 'Windows';
    case 'linux':
      return 'Linux';
  }
}

function explainError(error: string) {
  if (error.includes('controller-only')) {
    return '该节点是「仅主控」，拒绝被控。在 node 上用 --inbound unattended 后才能远程控制。';
  }
  if (error.includes('confirmation')) {
    return '该节点要求本机确认后才允许被控。';
  }
  if (error.includes('AI/automated') || error.includes('AI agent')) {
    return '该节点关闭了 AI 自动化。主控台这次是人工操作，若仍看到这条，请检查节点的 allow_ai 设置。';
  }
  if (error.includes('paused_by_human')) {
    return '当前处于人工接管状态，Agent 输入已自动暂停。点击「交回 Agent」即可恢复自动化执行。';
  }
  return error;
}

function ownerLabel(owner?: string) {
  switch (owner) {
    case 'paused_by_human':
      return '人工接管（Agent 暂停）';
    case 'human':
      return '人工操作中';
    case 'agent':
      return 'Agent 控制中';
    default:
      return '空闲待命';
  }
}

async function invokeAsset(
  assetId: string,
  action: string,
  params: Record<string, unknown>,
  accessKey: string,
  localToken: string,
  timeoutMs = 15000,
): Promise<InvokeResult> {
  if (localToken) {
    const resp = await fetch('/api/local/invoke', {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${localToken}`,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ asset_id: assetId, action, params, ai: false, timeout_ms: timeoutMs }),
    });
    const data = await resp.json();
    if (!resp.ok) throw new Error(data.error || '调用失败');
    return (data.response || data) as InvokeResult;
  }
  const resp = await fetch(`/api/v1/assets/${encodeURIComponent(assetId)}/invoke`, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${accessKey}`,
      'Content-Type': 'application/json',
    },
    body: JSON.stringify({ action, params, ai: false, timeout_ms: timeoutMs }),
  });
  const data = await resp.json();
  if (!resp.ok) throw new Error(data.error || '调用失败');
  return data as InvokeResult;
}

export function RemoteControl({
  asset,
  accessKey,
  localToken,
  active = true,
  onClose,
}: {
  asset: RemoteAsset;
  accessKey: string;
  localToken: string;
  active?: boolean;
  onClose: () => void;
}) {
  const profile = remoteProfile(asset) ?? 'linux';
  const phone = profile === 'android' || profile === 'harmony';
  const isWindows = profile === 'windows';
  const stageRef = useRef<HTMLDivElement>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const pointerRef = useRef<{ x: number; y: number } | null>(null);
  const swallowActivateClickRef = useRef(false);
  const winHeldRef = useRef(false);
  const lastWinUpAtRef = useRef(0);
  const [keyboardCaptured, setKeyboardCaptured] = useState(true);
  const [shot, setShot] = useState<string>('');
  const [shotSource, setShotSource] = useState<string>('');
  const [live, setLive] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [text, setText] = useState('');
  const [command, setCommand] = useState('');
  const [output, setOutput] = useState('');
  const [clip, setClip] = useState('');
  const [nodes, setNodes] = useState<UiNodeItem[]>([]);
  const [activeWindow, setActiveWindow] = useState<string>('');
  const [controlState, setControlState] = useState<ControlStateInfo | null>(null);
  const [displays, setDisplays] = useState<DisplayInfo[]>([]);
  const liveRef = useRef(false);
  liveRef.current = live;

  async function call(action: string, params: Record<string, unknown>, timeoutMs = 15000) {
    setBusy(true);
    try {
      const result = await invokeAsset(asset.id, action, params, accessKey, localToken, timeoutMs);
      if (!result.ok) {
        setError(explainError(result.error || '节点拒绝了这个动作'));
        return null;
      }
      setError('');
      if (result.result?.controlState) {
        setControlState(result.result.controlState);
      }
      return result.result || {};
    } catch (err) {
      const message = explainError(err instanceof Error ? err.message : '调用失败');
      setError(message);
      return null;
    } finally {
      setBusy(false);
    }
  }

  async function refreshDesktopStatus() {
    if (phone) return;
    const result = await call('desktop.status', {}, 10000);
    if (result?.controlState) setControlState(result.controlState);
    if (Array.isArray(result?.displays)) setDisplays(result.displays);
  }

  async function capture() {
    const result = await call('screen.capture', {}, 20000);
    if (result?.image_b64) {
      setShot(`data:${result.mime || 'image/jpeg'};base64,${result.image_b64}`);
      setShotSource(result.source || '');
    }
  }

  const captureInFlightRef = useRef(false);
  const lastWheelAtRef = useRef(0);

  useEffect(() => {
    void capture();
    if (!phone) {
      void refreshDesktopStatus();
    }
  }, [asset.id]);

  useEffect(() => {
    if (!live || !active) return;
    let stop = false;
    let timer = 0;
    const tick = async () => {
      if (stop) return;
      if (!captureInFlightRef.current && (typeof document === 'undefined' || !document.hidden)) {
        captureInFlightRef.current = true;
        try {
          await capture();
        } finally {
          captureInFlightRef.current = false;
        }
      }
      if (!stop) {
        timer = window.setTimeout(() => {
          void tick();
        }, 1200);
      }
    };
    timer = window.setTimeout(() => {
      void tick();
    }, 1200);
    return () => {
      stop = true;
      window.clearTimeout(timer);
    };
  }, [live, active, asset.id]);

  function imagePoint(event: { clientX: number; clientY: number }) {
    const img = imgRef.current;
    if (!img) return null;
    const rect = img.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const naturalW = img.naturalWidth || rect.width;
    const naturalH = img.naturalHeight || rect.height;
    const x = Math.round(((event.clientX - rect.left) * naturalW) / rect.width);
    const y = Math.round(((event.clientY - rect.top) * naturalH) / rect.height);
    return {
      x: Math.max(0, Math.min(naturalW, x)),
      y: Math.max(0, Math.min(naturalH, y)),
      image_width: Math.round(naturalW),
      image_height: Math.round(naturalH),
    };
  }

  function onPointerDown(event: PointerEvent<HTMLImageElement>) {
    if (event.button !== 0) return;
    if (!keyboardCaptured && event.pointerType !== 'touch') {
      swallowActivateClickRef.current = true;
      lastWinUpAtRef.current = 0;
      winHeldRef.current = false;
      setKeyboardCaptured(true);
      stageRef.current?.focus();
      return;
    }
    pointerRef.current = imagePoint(event);
    stageRef.current?.focus();
  }

  function onPointerUp(event: PointerEvent<HTMLImageElement>) {
    if (swallowActivateClickRef.current) {
      swallowActivateClickRef.current = false;
      pointerRef.current = null;
      return;
    }
    const start = pointerRef.current;
    pointerRef.current = null;
    const end = imagePoint(event);
    if (!start || !end) return;
    const dx = end.x - start.x;
    const dy = end.y - start.y;
    if (Math.hypot(dx, dy) > 12) {
      void call('input.action', {
        kind: 'swipe',
        x: start.x,
        y: start.y,
        x2: end.x,
        y2: end.y,
        image_width: end.image_width,
        image_height: end.image_height,
        human: true,
      });
      return;
    }
    if (phone) {
      void call('input.action', { kind: 'tap', x: end.x, y: end.y });
    } else {
      void call('input.action', {
        kind: 'mouse',
        action: 'click',
        button: 'left',
        x: end.x,
        y: end.y,
        image_width: end.image_width,
        image_height: end.image_height,
        human: true,
      });
    }
  }

  function onContextMenu(event: MouseEvent<HTMLImageElement>) {
    event.preventDefault();
    if (phone) return;
    const point = imagePoint(event);
    if (!point) return;
    void call('input.action', {
      kind: 'mouse',
      action: 'click',
      button: 'right',
      x: point.x,
      y: point.y,
      image_width: point.image_width,
      image_height: point.image_height,
      human: true,
    });
  }

  function onWheel(event: WheelEvent<HTMLImageElement>) {
    if (phone) return;
    const now = Date.now();
    if (now - lastWheelAtRef.current < 120) return;
    lastWheelAtRef.current = now;
    const point = imagePoint(event);
    if (!point) return;
    void call('input.action', {
      kind: 'mouse',
      action: 'scroll',
      x: point.x,
      y: point.y,
      image_width: point.image_width,
      image_height: point.image_height,
      dy: event.deltaY > 0 ? 1 : -1,
      human: true,
    });
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (!keyboardCaptured) return;
    if (isWinKeyCode(event.code)) {
      if (event.repeat) return;
      const now = performance.now();
      if (lastWinUpAtRef.current > 0 && now - lastWinUpAtRef.current <= WIN_DOUBLE_TAP_RELEASE_MS) {
        lastWinUpAtRef.current = 0;
        winHeldRef.current = false;
        setKeyboardCaptured(false);
        stageRef.current?.blur();
        return;
      }
      winHeldRef.current = true;
      return;
    }
    if (
      event.nativeEvent.isComposing ||
      event.key === 'Process' ||
      event.keyCode === 229 ||
      event.metaKey ||
      event.ctrlKey ||
      event.altKey
    ) {
      return;
    }
    const map: Record<string, string> = {
      Enter: 'Return',
      Backspace: 'BackSpace',
      Tab: 'Tab',
      Escape: 'Escape',
      ArrowUp: 'Up',
      ArrowDown: 'Down',
      ArrowLeft: 'Left',
      ArrowRight: 'Right',
      Delete: 'Delete',
    };
    if (event.key.length === 1) {
      event.preventDefault();
      void call('input.action', { kind: 'text', text: event.key, human: true });
      return;
    }
    const key = map[event.key];
    if (!key) return;
    event.preventDefault();
    void call('input.action', { kind: 'key', key, human: true });
  }

  function onKeyUp(event: KeyboardEvent<HTMLDivElement>) {
    if (!keyboardCaptured) return;
    if (isWinKeyCode(event.code) && winHeldRef.current) {
      winHeldRef.current = false;
      lastWinUpAtRef.current = performance.now();
    }
  }

  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex max-w-6xl flex-col gap-4 px-6 py-5">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-3">
        <div>
          <div className="flex items-center gap-2">
            <h1 className="text-base font-semibold tracking-tight">{asset.name}</h1>
            <PlatformBadge
              platform={asset.host_platform}
              kind={asset.kind}
              isPrimaryNode={asset.is_primary_node}
            />
            <Badge variant={asset.online ? 'success' : 'secondary'}>{asset.online ? '在线' : '离线'}</Badge>
            <Badge
              variant={keyboardCaptured ? 'outline' : 'secondary'}
              className={
                keyboardCaptured
                  ? 'border-emerald-500/40 text-emerald-600 dark:text-emerald-300'
                  : 'border-amber-500/40 text-amber-600 dark:text-amber-300'
              }
            >
              {keyboardCaptured ? '键盘已捕获 · 双击 Win 退出' : '键盘未捕获 · 点击画面进入'}
            </Badge>
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            {phone
              ? '点击画面即触摸。Android 需在系统无障碍中开启 MoraLink 远程控制。鸿蒙可截屏和读写剪贴板。'
              : '点击、右键、滚轮和键盘会发到这台 node 的桌面会话。'}
          </p>
        </div>
        <div className="flex items-center gap-1.5">
          <Button type="button" size="sm" variant="outline" className="h-7 text-xs" onClick={() => void capture()}>
            <RefreshCw className="h-3.5 w-3.5" />
            刷新画面
          </Button>
          <Button
            type="button"
            size="sm"
            variant={live ? 'default' : 'outline'}
            className="h-7 text-xs"
            onClick={() => setLive((value) => !value)}
          >
            {live ? '停止刷新' : '实时画面'}
          </Button>
          <Button type="button" size="sm" variant="ghost" className="h-7 text-xs" onClick={onClose}>
            <X className="h-3.5 w-3.5" />
            返回
          </Button>
        </div>
      </div>

      {error && (
        <div className="rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-xs text-destructive">
          {error}
        </div>
      )}

      <div className={phone ? 'grid gap-4 lg:grid-cols-[280px_1fr]' : 'grid gap-4 lg:grid-cols-[1fr_280px]'}>
        <div
          ref={stageRef}
          tabIndex={0}
          onKeyDown={onKeyDown}
          onKeyUp={onKeyUp}
          onPointerDown={(event) => {
            if (!keyboardCaptured && event.target === stageRef.current && event.pointerType !== 'touch') {
              lastWinUpAtRef.current = 0;
              winHeldRef.current = false;
              setKeyboardCaptured(true);
              stageRef.current?.focus();
            }
          }}
          onBlur={() => {
            winHeldRef.current = false;
            lastWinUpAtRef.current = 0;
            setKeyboardCaptured(false);
          }}
          className={`flex min-h-[420px] items-center justify-center rounded-md border bg-muted/30 dark:bg-[#12141a] p-3 outline-none focus:ring-1 focus:ring-ring ${
            phone ? 'order-1 lg:order-none' : ''
          }`}
        >
          {shot ? (
            <img
              ref={imgRef}
              src={shot}
              alt={`${asset.name} 的屏幕`}
              onPointerDown={onPointerDown}
              onPointerUp={onPointerUp}
              onContextMenu={onContextMenu}
              onWheel={onWheel}
              draggable={false}
              className={`max-h-[70vh] w-auto max-w-full select-none ${phone ? 'max-w-[280px] rounded-[1.25rem] border border-border dark:border-white/10 shadow-md' : 'cursor-crosshair'}`}
            />
          ) : (
            <div className="flex flex-col items-center gap-2 text-xs text-muted-foreground">
              <Monitor className="h-5 w-5" />
              {busy ? '正在获取画面' : '还没有画面'}
            </div>
          )}
        </div>

        <div className="space-y-3">
          {phone && (
            <div className="space-y-2 rounded-md border bg-card p-3">
              <div className="text-xs font-medium">手机按键</div>
              <div className="grid grid-cols-3 gap-1.5">
                {[
                  ['back', '返回'],
                  ['recents', '多任务'],
                  ['home', '桌面'],
                ].map(([button, label]) => (
                  <Button
                    key={button}
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() => void call('input.action', { kind: 'button', button })}
                  >
                    {label}
                  </Button>
                ))}
              </div>
              <div className="flex gap-1.5">
                <Input
                  value={text}
                  onChange={(event) => setText(event.target.value)}
                  placeholder="输入并发送到焦点"
                  className="h-8 text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-8 text-xs"
                  onClick={() => {
                    if (!text) return;
                    void call('input.action', { kind: 'text', text });
                    setText('');
                  }}
                >
                  发送
                </Button>
              </div>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-7 w-full text-xs"
                onClick={() => {
                  void call('ui.snapshot', {}).then((result) => setNodes(result?.nodes || []));
                }}
              >
                读取界面文字
              </Button>
              {nodes.length > 0 && (
                <div className="max-h-40 space-y-1 overflow-y-auto">
                  {nodes.slice(0, 20).map((node, index) => (
                    <button
                      key={`${node.text}-${index}`}
                      type="button"
                      className="block w-full truncate rounded px-2 py-1 text-left text-[11px] hover:bg-accent"
                      onClick={() => void call('ui.action', { kind: 'click_text', text: node.text })}
                    >
                      {node.text}
                    </button>
                  ))}
                </div>
              )}
            </div>
          )}

          {!phone && (
            <div className="space-y-2 rounded-md border bg-card p-3">
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 text-xs font-medium">
                  <Hand className="h-3.5 w-3.5 text-muted-foreground" />
                  人机协同 & 串流状态
                </div>
                <Badge variant={controlState?.human_takeover ? 'destructive' : 'outline'} className="text-[10px]">
                  {ownerLabel(controlState?.owner)}
                </Badge>
              </div>
              <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground">
                <span>
                  {controlState?.stream_active
                    ? '实时画面在线（复用 WGC 帧）'
                    : shotSource === 'stream_wgc'
                      ? '复用串流画面'
                      : '按需单帧采集'}
                </span>
                {controlState?.active_display && <span>· {controlState.active_display}</span>}
              </div>
              <div className="flex gap-1.5">
                {controlState?.human_takeover ? (
                  <Button
                    type="button"
                    size="sm"
                    className="h-7 flex-1 text-xs"
                    onClick={() => void call('desktop.control', { mode: 'resume_agent' })}
                  >
                    <Play className="h-3 w-3" />
                    交回 Agent
                  </Button>
                ) : (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 flex-1 text-xs"
                    onClick={() =>
                      void call('desktop.control', { mode: 'human_takeover', reason: '主控台人工接管' })
                    }
                  >
                    <Hand className="h-3 w-3" />
                    人工接管
                  </Button>
                )}
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-7 px-2 text-xs"
                  title="释放所有按住的按键与鼠标键"
                  onClick={() => void call('desktop.control', { mode: 'release_inputs' })}
                >
                  <RotateCcw className="h-3 w-3" />
                </Button>
              </div>
              {displays.length > 1 && (
                <div className="flex items-center gap-1.5 pt-0.5">
                  <span className="text-[11px] text-muted-foreground">目标屏</span>
                  <Select
                    value={controlState?.agent_display || 'auto'}
                    onChange={(event) =>
                      void call('desktop.control', { mode: 'select_display', display: event.target.value })
                    }
                    className="h-7 flex-1 px-2 text-[11px]"
                  >
                    <option value="auto">跟随串流/主屏</option>
                    {controlState?.virtual_displays && controlState.virtual_displays.length > 0 && (
                      <option value="@virtual">虚拟屏 (@virtual)</option>
                    )}
                    {displays.map((d) => (
                      <option key={d.name} value={d.name}>
                        {d.name} ({d.width}×{d.height}{d.is_virtual ? ' 虚拟' : d.primary ? ' 主屏' : ''})
                      </option>
                    ))}
                  </Select>
                </div>
              )}
            </div>
          )}

          {isWindows && (
            <div className="space-y-2 rounded-md border bg-card p-3">
              <div className="flex items-center gap-1.5 text-xs font-medium">
                <Layers className="h-3.5 w-3.5 text-muted-foreground" />
                Windows 无障碍 (UIA)
              </div>
              <div className="flex gap-1.5">
                <Input
                  value={text}
                  onChange={(event) => setText(event.target.value)}
                  placeholder="Unicode 文本直输（支持中文）"
                  className="h-8 text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-8 text-xs"
                  onClick={() => {
                    if (!text) return;
                    void call('input.action', { kind: 'text', text, human: true });
                    setText('');
                  }}
                >
                  发送
                </Button>
              </div>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 w-full text-xs"
                onClick={() => {
                  void call('ui.snapshot', { limit: 120 }).then((result) => {
                    setNodes(result?.nodes || []);
                    const win = result?.window;
                    setActiveWindow(
                      win ? [win.processName, win.title].filter(Boolean).join(' · ') : '',
                    );
                  });
                }}
              >
                读取前台控件树
              </Button>
              {activeWindow && (
                <div className="truncate text-[11px] text-muted-foreground" title={activeWindow}>
                  窗口：{activeWindow}
                </div>
              )}
              {nodes.length > 0 && (
                <div className="max-h-44 space-y-1 overflow-y-auto">
                  {nodes
                    .filter((n) => n.text)
                    .slice(0, 30)
                    .map((node, index) => (
                      <button
                        key={`${node.id || node.text}-${index}`}
                        type="button"
                        className="flex w-full items-center gap-1.5 truncate rounded px-2 py-1 text-left text-[11px] hover:bg-accent"
                        onClick={() =>
                          void call('ui.action', {
                            operation: 'click',
                            target: node.id,
                            text: node.text,
                            human: true,
                          })
                        }
                      >
                        {node.role && (
                          <span className="shrink-0 rounded bg-muted px-1 py-0.5 font-mono text-[9px] text-muted-foreground">
                            {node.role}
                          </span>
                        )}
                        <span className="truncate">{node.text}</span>
                      </button>
                    ))}
                </div>
              )}
            </div>
          )}

          <div className="space-y-2 rounded-md border bg-card p-3">
            <div className="flex items-center gap-1.5 text-xs font-medium">
              <Clipboard className="h-3.5 w-3.5 text-muted-foreground" />
              剪贴板
            </div>
            <textarea
              value={clip}
              onChange={(event) => setClip(event.target.value)}
              className="min-h-16 w-full rounded-md border bg-background px-2 py-1.5 text-xs"
              placeholder="读取或写入节点剪贴板"
            />
            <div className="flex gap-1.5">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 flex-1 text-xs"
                onClick={() => {
                  void call('clipboard.get', {}).then((result) => setClip(result?.text || ''));
                }}
              >
                读取
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-7 flex-1 text-xs"
                onClick={() => void call('clipboard.set', { text: clip })}
              >
                写入
              </Button>
            </div>
          </div>

          {!phone && (
            <div className="space-y-2 rounded-md border bg-card p-3">
              <div className="flex items-center gap-1.5 text-xs font-medium">
                <Keyboard className="h-3.5 w-3.5 text-muted-foreground" />
                命令
              </div>
              <div className="flex gap-1.5">
                <Input
                  value={command}
                  onChange={(event) => setCommand(event.target.value)}
                  placeholder="uname -a"
                  className="h-8 font-mono text-xs"
                  onKeyDown={(event) => {
                    if (event.key !== 'Enter') return;
                    const parts = command.trim().split(/\s+/).filter(Boolean);
                    if (parts.length === 0) return;
                    void call('sys.exec', { program: parts[0], args: parts.slice(1) }, 30000).then((result) => {
                      if (!result) return;
                      setOutput(`${result.stdout || ''}${result.stderr || ''}`.trim() || `exit ${result.exit_code ?? 0}`);
                    });
                  }}
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-8 text-xs"
                  onClick={() => {
                    const parts = command.trim().split(/\s+/).filter(Boolean);
                    if (parts.length === 0) return;
                    void call('sys.exec', { program: parts[0], args: parts.slice(1) }, 30000).then((result) => {
                      if (!result) return;
                      setOutput(`${result.stdout || ''}${result.stderr || ''}`.trim() || `exit ${result.exit_code ?? 0}`);
                    });
                  }}
                >
                  <Square className="h-3 w-3" />
                  运行
                </Button>
              </div>
              {output && (
                <pre className="max-h-40 overflow-auto whitespace-pre-wrap rounded bg-muted px-2 py-1.5 font-mono text-[11px]">
                  {output}
                </pre>
              )}
            </div>
          )}
        </div>
      </div>
      </div>
    </div>
  );
}
