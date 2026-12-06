import {
  AlertTriangle,
  ArrowRight,
  Check,
  Monitor,
  Moon,
  Network,
  Palette,
  Power,
  RefreshCw,
  Settings,
  Shield,
  Sliders,
  Sun,
  Wifi,
  Zap,
} from 'lucide-react';
import { type ThemeColor, type useShadcnTheme } from '../ThemeCustomizer';
import { AppUpdateCard } from './AppUpdateCard';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../ui/card';
import { Label, Select } from '../ui/input';
import type {
  AudioMode,
  DisplayFitMode,
  StreamFpsOption,
  StreamQualityPreset,
  VirtualDisplayMode,
} from '../../lib/consoleHelpers';
import { cn } from '../../lib/utils';
import type {
  DesktopNodeControlPayload,
  LocalNodeStatus,
  ServerHealth,
  SystemViewId,
} from '../app/types';
import type { StreamPreferencesState } from '../app/useStreamPreferences';

export interface DesktopSettingsPanelProps {
  clientIsLocal: boolean;
  isDesktopUnified: boolean;
  isLanRemote?: boolean;
  isServerConsole: boolean;
  health?: ServerHealth | null;
  effectiveServerUrl: string;
  serverConsoleUrl?: string;
  localToken: string;
  localNodeStatus: LocalNodeStatus | null;
  desktopNodeBusy: boolean;
  onDesktopUnifiedJoin: () => void;
  onDesktopNodeControl: (payload: DesktopNodeControlPayload) => void;
  onOpenLanWebModal: () => void;
  onOpenSystemTab: (id: SystemViewId) => void;
  onOpenServerConsole: (opts?: { tab?: SystemViewId }) => void;
  onRefreshStatusAll: () => void;
  streamPrefs: StreamPreferencesState;
  virtualDisplayMode: VirtualDisplayMode;
  onVirtualDisplayModeChange: (m: VirtualDisplayMode) => void;
  streamAudioMode: AudioMode;
  onStreamAudioModeChange: (m: AudioMode) => void;
  theme: ReturnType<typeof useShadcnTheme>;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const QUALITY_OPTIONS: { id: StreamQualityPreset; label: string; sub: string }[] = [
  { id: 'auto', label: '自适应', sub: '按带宽动态调节' },
  { id: 'smooth', label: '流畅', sub: '6 Mbps' },
  { id: 'hd', label: '高清', sub: '12 Mbps' },
  { id: 'ultra', label: '超清', sub: '24 Mbps' },
];

const DISPLAY_OPTIONS: { id: VirtualDisplayMode; label: string }[] = [
  { id: 'off', label: '物理屏' },
  { id: 'exclusive', label: '专属屏' },
  { id: 'extend', label: '扩展屏' },
];

const FIT_OPTIONS: { id: DisplayFitMode; label: string }[] = [
  { id: 'contain', label: '完整适配' },
  { id: 'cover', label: '铺满裁剪' },
  { id: 'stretch', label: '拉伸填充' },
];

const AUDIO_OPTIONS: { id: AudioMode; label: string }[] = [
  { id: 'viewer', label: '仅主控听' },
  { id: 'host', label: '保留被控端' },
  { id: 'both', label: '双端同步' },
];

const THEME_SWATCHES: { id: ThemeColor; label: string; swatch: string }[] = [
  { id: 'mora', label: 'Mora Blue', swatch: 'bg-[#3b6fd8]' },
  { id: 'zinc', label: 'Zinc', swatch: 'bg-zinc-900 dark:bg-zinc-100' },
  { id: 'violet', label: 'Violet', swatch: 'bg-violet-600' },
  { id: 'green', label: 'Emerald', swatch: 'bg-emerald-600' },
  { id: 'orange', label: 'Amber', swatch: 'bg-orange-500' },
];

export function DesktopSettingsPanel({
  clientIsLocal,
  isDesktopUnified,
  isLanRemote,
  isServerConsole,
  health = null,
  effectiveServerUrl,
  localToken,
  localNodeStatus,
  desktopNodeBusy,
  onDesktopUnifiedJoin,
  onDesktopNodeControl,
  onOpenLanWebModal,
  onOpenSystemTab,
  onRefreshStatusAll,
  streamPrefs,
  virtualDisplayMode,
  onVirtualDisplayModeChange,
  streamAudioMode,
  onStreamAudioModeChange,
  theme,
  onNotify,
}: DesktopSettingsPanelProps) {
  const tunMounted = Boolean(localNodeStatus?.tun_enabled);
  const tunRequested = Boolean(localNodeStatus?.tun_requested);
  const overlayCidrDisplay =
    localNodeStatus?.overlay_cidr || health?.overlay_cidr || '10.123.45.x';
  const prioritizeUpdateCard = Boolean(
    isServerConsole || localNodeStatus?.update_available_version,
  );
  const exitSummary = localNodeStatus?.exit_tun_active
    ? `TUN 透明出口 · ${localNodeStatus.exit_active_node_name || '生效中'}`
    : localNodeStatus?.exit_proxy_active
      ? `SOCKS5/HTTP 代理出口 · ${localNodeStatus.exit_active_node_name || '生效中'}`
      : localNodeStatus?.exit_advertise
        ? '已宣告为出口节点'
        : '未开启公网出口（纯内网组网）';

  return (
    <div className="mx-auto max-w-4xl space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-4">
        <div>
          <h1 className="flex items-center gap-2 text-base font-semibold tracking-tight">
            <Settings className="h-4 w-4 text-primary" />
            设置
          </h1>
          <p className="mt-0.5 text-xs text-muted-foreground">
            管理本机节点入站策略、远程桌面串流默认参数、外观主题与应用更新
          </p>
        </div>
        <Button
          size="sm"
          variant="outline"
          disabled={desktopNodeBusy}
          onClick={onRefreshStatusAll}
        >
          <RefreshCw className="mr-1.5 h-3.5 w-3.5" />
          刷新状态
        </Button>
      </div>

      <div className="flex flex-col gap-4">
        {/* App Version & In-App Self-Update (kept permanently mounted and reordered via CSS) */}
        <div className={prioritizeUpdateCard ? 'order-first' : 'order-last'}>
          <AppUpdateCard
            clientIsLocal={clientIsLocal}
            isLanRemote={isLanRemote}
            isServerConsole={isServerConsole}
            localToken={localToken}
            localNodeStatus={localNodeStatus}
            health={health}
            onRefreshStatusAll={onRefreshStatusAll}
            onNotify={onNotify}
          />
        </div>

        {/* Concise Network Summary Card (deep config lives cleanly inside Network Center) */}
        <Card>
          <CardHeader className="pb-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <CardTitle className="flex items-center gap-2 text-sm">
                  <Network className="h-4 w-4 text-primary" />
                  网络与组网速览
                </CardTitle>
                <CardDescription className="mt-1 text-xs">
                  TUN 虚拟网卡、出口节点分流、端口映射与轻网关均已统一收敛到「网络中心」
                </CardDescription>
              </div>
              <div className="flex flex-wrap items-center gap-1.5">
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 gap-1 text-xs"
                  onClick={() => onOpenSystemTab('topology')}
                >
                  查看网络拓扑
                </Button>
                <Button
                  type="button"
                  size="sm"
                  className="h-7 gap-1 text-xs"
                  onClick={() => onOpenSystemTab(isServerConsole ? 'gateway' : 'exit')}
                >
                  {isServerConsole ? '前往网络中心' : '管理组网与出口'}
                  <ArrowRight className="h-3 w-3" />
                </Button>
              </div>
            </div>
          </CardHeader>
          <CardContent className="space-y-2.5 text-xs">
            <div className="grid gap-2.5 sm:grid-cols-2">
              <div className="flex items-center justify-between rounded-lg border border-border/70 bg-muted/20 px-3 py-2">
                <div className="min-w-0">
                  <div className="text-[10.5px] text-muted-foreground">内网 TUN 虚拟网卡</div>
                  <div className="mt-0.5 truncate font-mono text-foreground">
                    {localNodeStatus?.self_virtual_ip || overlayCidrDisplay}
                  </div>
                </div>
                <Badge variant={tunMounted ? 'success' : 'secondary'} className="shrink-0 text-[10px]">
                  {tunMounted ? '生效中' : tunRequested ? '等待挂载' : '未开启'}
                </Badge>
              </div>
              <div className="flex items-center justify-between rounded-lg border border-border/70 bg-muted/20 px-3 py-2">
                <div className="min-w-0">
                  <div className="text-[10.5px] text-muted-foreground">公网出口代理状态</div>
                  <div className="mt-0.5 truncate text-foreground">{exitSummary}</div>
                </div>
              </div>
            </div>
            {localNodeStatus?.tun_error && (
              <div className="flex items-start gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                <span>{localNodeStatus.tun_error}</span>
              </div>
            )}
          </CardContent>
        </Card>

      {/* Local Node & Security */}
      <Card>
        <CardHeader className="pb-3">
          <div>
            <CardTitle className="flex items-center gap-2 text-sm">
              <Shield className="h-4 w-4 text-primary" />
              本机节点与安全
            </CardTitle>
            <CardDescription className="mt-1 text-xs">
              控制本机设备入网状态、入站远控权限、开机自启与局域网 Web 访问
            </CardDescription>
          </div>
        </CardHeader>
        <CardContent className="space-y-3 text-xs">
          <div className="grid gap-2.5 sm:grid-cols-3">
            <div className="rounded-lg border border-border/70 bg-muted/20 px-3 py-2">
              <div className="text-[10.5px] text-muted-foreground">设备名称</div>
              <div className="mt-0.5 truncate font-semibold">
                {localNodeStatus?.self_node_name || '本机'}
              </div>
            </div>
            <div className="rounded-lg border border-border/70 bg-muted/20 px-3 py-2">
              <div className="text-[10.5px] text-muted-foreground">Mesh 虚拟 IP</div>
              <div className="mt-0.5 truncate font-mono">
                {localNodeStatus?.self_virtual_ip || '未入网 / 待分配'}
              </div>
            </div>
            <div className="rounded-lg border border-border/70 bg-muted/20 px-3 py-2">
              <div className="text-[10.5px] text-muted-foreground">控制面服务端</div>
              <div className="mt-0.5 truncate font-mono">{effectiveServerUrl}</div>
            </div>
          </div>

          {localNodeStatus && (
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1">
                <Label htmlFor="settings-inbound" className="text-xs text-muted-foreground">
                  入站主权策略（其他设备远控本机）
                </Label>
                <Select
                  id="settings-inbound"
                  value={localNodeStatus.inbound_mode || 'unattended'}
                  disabled={desktopNodeBusy}
                  onChange={(e) =>
                    onDesktopNodeControl({ action: 'set_inbound', inbound_mode: e.target.value })
                  }
                  className="h-8 text-xs"
                >
                  <option value="unattended">无人值守被控</option>
                  <option value="confirm">连接需确认</option>
                  <option value="controller-only">仅主控 (禁入站)</option>
                </Select>
              </div>

              <div className="flex flex-wrap items-end gap-2">
                {localNodeStatus.autostart_supported && (
                  <Button
                    type="button"
                    size="sm"
                    variant={localNodeStatus.autostart_enabled ? 'default' : 'outline'}
                    className="h-8 text-xs"
                    disabled={desktopNodeBusy}
                    onClick={() =>
                      onDesktopNodeControl({
                        action: 'set_autostart',
                        enabled: !localNodeStatus.autostart_enabled,
                      })
                    }
                  >
                    开机静默自启：{localNodeStatus.autostart_enabled ? '已开启' : '已关闭'}
                  </Button>
                )}
                {isDesktopUnified && (
                  <Button
                    type="button"
                    size="sm"
                    variant={localNodeStatus.lan_web?.running ? 'default' : 'outline'}
                    className="h-8 gap-1 text-xs"
                    onClick={onOpenLanWebModal}
                  >
                    <Wifi className="h-3.5 w-3.5" />
                    {localNodeStatus.lan_web?.running
                      ? `局域网 Web :${localNodeStatus.lan_web.port}`
                      : '局域网 Web 设置'}
                  </Button>
                )}
              </div>
            </div>
          )}

          {localNodeStatus && (
            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/60 pt-3">
              <span className="text-[11px] text-muted-foreground">
                {localNodeStatus.joined
                  ? localNodeStatus.node_running
                    ? '本机节点正在后台运行（关闭窗口后托盘保活）'
                    : localNodeStatus.node_connecting
                      ? '正在连接控制面…'
                      : '节点已入网，当前处于暂停状态'
                  : '尚未加入控制面节点列表，一键入网即可开启远程桌面与代理/TUN 出口'}
              </span>
              <div className="flex items-center gap-2">
                {localNodeStatus.joined ? (
                  <>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-7 gap-1 text-xs"
                      disabled={desktopNodeBusy}
                      onClick={() =>
                        onDesktopNodeControl({
                          action: localNodeStatus.node_enabled ? 'stop' : 'start',
                        })
                      }
                    >
                      <Power className="h-3 w-3" />
                      {localNodeStatus.node_enabled ? '暂停被控' : '启动节点'}
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      className="h-7 text-xs text-destructive hover:bg-destructive/10 hover:text-destructive"
                      disabled={desktopNodeBusy}
                      onClick={() => onDesktopNodeControl({ action: 'unjoin' })}
                    >
                      解绑节点
                    </Button>
                  </>
                ) : (
                  <Button
                    type="button"
                    size="sm"
                    className="h-7 gap-1 text-xs"
                    disabled={desktopNodeBusy}
                    onClick={onDesktopUnifiedJoin}
                  >
                    <Zap className="h-3 w-3" />
                    {desktopNodeBusy ? '入网中…' : '一键将本机入网'}
                  </Button>
                )}
              </div>
            </div>
          )}
        </CardContent>
      </Card>

      {/* Card 3: Remote Desktop & Streaming Defaults */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="flex items-center gap-2 text-sm">
            <Sliders className="h-4 w-4 text-primary" />
            远程桌面与串流默认设置
          </CardTitle>
          <CardDescription className="text-xs">
            全局默认参数；连接单台设备时也可在右侧检查器内按设备单独覆盖
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="grid gap-4 sm:grid-cols-2">
            <div className="space-y-1.5">
              <Label className="text-xs text-muted-foreground">默认帧率（FPS）</Label>
              <div className="grid grid-cols-5 gap-1">
                {([30, 60, 90, 120, 144] as readonly StreamFpsOption[]).map((fps) => (
                  <button
                    key={fps}
                    type="button"
                    onClick={() => streamPrefs.updateMobileTargetFps(fps)}
                    className={cn(
                      'h-8 rounded-md border font-mono text-xs font-medium transition-colors',
                      streamPrefs.mobileTargetFps === fps
                        ? 'border-primary bg-primary text-primary-foreground'
                        : 'border-border/70 bg-card text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {fps}
                  </button>
                ))}
              </div>
            </div>

            <div className="space-y-1.5">
              <Label className="text-xs text-muted-foreground">默认画质预设</Label>
              <div className="grid grid-cols-4 gap-1">
                {QUALITY_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => streamPrefs.updateMobileQualityPreset(opt.id)}
                    title={opt.sub}
                    className={cn(
                      'h-8 rounded-md border text-xs font-medium transition-colors',
                      streamPrefs.mobileQualityPreset === opt.id
                        ? 'border-primary bg-primary text-primary-foreground'
                        : 'border-border/70 bg-card text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="space-y-1.5">
              <Label className="flex items-center gap-1 text-xs text-muted-foreground">
                <Monitor className="h-3 w-3" />
                显示输出模式
              </Label>
              <div className="grid grid-cols-3 gap-1">
                {DISPLAY_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => onVirtualDisplayModeChange(opt.id)}
                    className={cn(
                      'h-8 rounded-md border text-xs font-medium transition-colors',
                      virtualDisplayMode === opt.id
                        ? 'border-primary bg-primary text-primary-foreground'
                        : 'border-border/70 bg-card text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="space-y-1.5">
              <Label className="text-xs text-muted-foreground">画面适配方式</Label>
              <div className="grid grid-cols-3 gap-1">
                {FIT_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => streamPrefs.updateStreamFitMode(opt.id)}
                    className={cn(
                      'h-8 rounded-md border text-xs font-medium transition-colors',
                      streamPrefs.streamFitMode === opt.id
                        ? 'border-primary bg-primary text-primary-foreground'
                        : 'border-border/70 bg-card text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs text-muted-foreground">声音传输路由</Label>
            <div className="grid max-w-md grid-cols-3 gap-1.5">
              {AUDIO_OPTIONS.map((opt) => (
                <button
                  key={opt.id}
                  type="button"
                  onClick={() => onStreamAudioModeChange(opt.id)}
                  className={cn(
                    'h-8 rounded-md border text-xs font-medium transition-colors',
                    streamAudioMode === opt.id
                      ? 'border-primary bg-primary text-primary-foreground'
                      : 'border-border/70 bg-card text-muted-foreground hover:text-foreground',
                  )}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>
        </CardContent>
      </Card>

      {/* Card 4: Appearance & Theme */}
      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="flex items-center gap-2 text-sm">
            <Palette className="h-4 w-4 text-primary" />
            外观与主题
          </CardTitle>
          <CardDescription className="text-xs">切换明暗模式与主题强调色</CardDescription>
        </CardHeader>
        <CardContent className="flex flex-wrap items-center justify-between gap-4">
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant={theme.mode === 'light' ? 'default' : 'outline'}
              className="h-8 gap-1.5 text-xs"
              onClick={() => theme.setMode('light')}
            >
              <Sun className="h-3.5 w-3.5" />
              浅色模式
            </Button>
            <Button
              type="button"
              size="sm"
              variant={theme.mode === 'dark' ? 'default' : 'outline'}
              className="h-8 gap-1.5 text-xs"
              onClick={() => theme.setMode('dark')}
            >
              <Moon className="h-3.5 w-3.5" />
              深色模式
            </Button>
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
            {THEME_SWATCHES.map((opt) => (
              <button
                key={opt.id}
                type="button"
                onClick={() => theme.setColor(opt.id)}
                className={cn(
                  'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-xs font-medium transition-colors hover:bg-accent',
                  theme.color === opt.id
                    ? 'border-primary bg-accent/60 text-foreground'
                    : 'border-border/70 text-muted-foreground',
                )}
              >
                <span
                  className={cn(
                    'flex h-3 w-3 shrink-0 items-center justify-center rounded-full',
                    opt.swatch,
                  )}
                >
                  {theme.color === opt.id && (
                    <Check
                      className={cn(
                        'h-2 w-2',
                        opt.id === 'zinc' && theme.mode === 'dark' ? 'text-zinc-900' : 'text-white',
                      )}
                    />
                  )}
                </span>
                <span>{opt.label}</span>
              </button>
            ))}
          </div>
        </CardContent>
      </Card>
      </div>
    </div>
  );
}
