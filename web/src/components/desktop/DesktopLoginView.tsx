import { MonitorPlay, Network, Shield, Terminal } from 'lucide-react';
import { ThemeCustomizer, type ThemeColor, type ThemeMode } from '../ThemeCustomizer';
import {
  MinimalFramelessTitleBar,
  NativeTopResizeStrip,
} from './NativeWindowChrome';
import { BrandLogo } from '../ui/brand-logo';
import { Button } from '../ui/button';
import { Input, Label } from '../ui/input';
import { cn } from '../../lib/utils';
import { DEFAULT_SERVER_URL_PLACEHOLDER } from '../../lib/ports';
import { useNativeWindowState } from '../../lib/windowChrome';
import type { DesktopLocalNodeStatus, DesktopServerHealth } from './types';

interface DesktopLoginViewProps {
  isDesktopUnified: boolean;
  localNodeStatus: DesktopLocalNodeStatus | null;
  health: DesktopServerHealth | null;
  loginTab: 'password' | 'key';
  onLoginTabChange: (tab: 'password' | 'key') => void;
  desktopServerUrl: string;
  onDesktopServerUrlChange: (v: string) => void;
  username: string;
  onUsernameChange: (v: string) => void;
  password: string;
  onPasswordChange: (v: string) => void;
  keyInput: string;
  onKeyInputChange: (v: string) => void;
  authError: string;
  submitting: boolean;
  onPasswordLogin: (e: React.FormEvent) => void;
  onKeyLogin: (e: React.FormEvent) => void;
  theme: {
    mode: ThemeMode;
    setMode: (m: ThemeMode) => void;
    color: ThemeColor;
    setColor: (c: ThemeColor) => void;
  };
}

export function DesktopLoginView({
  isDesktopUnified,
  localNodeStatus,
  health,
  loginTab,
  onLoginTabChange,
  desktopServerUrl,
  onDesktopServerUrlChange,
  username,
  onUsernameChange,
  password,
  onPasswordChange,
  keyInput,
  onKeyInputChange,
  authError,
  submitting,
  onPasswordLogin,
  onKeyLogin,
  theme,
}: DesktopLoginViewProps) {
  const hostLabel = window.location.host || 'MoraLink';
  const { frameless } = useNativeWindowState();

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <NativeTopResizeStrip />
      <MinimalFramelessTitleBar
        theme={theme}
        subtitle={isDesktopUnified ? 'Desktop' : 'Console'}
      />
      <div className="desktop-window-grid relative flex min-h-0 flex-1 items-center justify-center overflow-y-auto p-4">
        {!frameless && (
          <div className="absolute right-4 top-4">
            <ThemeCustomizer {...theme} />
          </div>
        )}

      {/* Native Desktop Split Auth Window */}
      <div className="flex w-full max-w-[740px] overflow-hidden rounded-xl border border-border/90 bg-card shadow-2xl">
        {/* Left Brand & Architecture Rail (Desktop only) */}
        <div className="desktop-chrome hidden w-[276px] shrink-0 flex-col justify-between border-r border-border/80 bg-sidebar p-6 md:flex">
          <div className="space-y-5">
            <div className="flex items-center gap-2.5">
              <BrandLogo size={34} />
              <div>
                <div className="text-sm font-semibold tracking-tight text-foreground">MoraLink</div>
                <div className="font-mono text-[10.5px] text-muted-foreground">
                  {isDesktopUnified ? 'Desktop All-in-One' : 'Zero-Trust Console'}
                </div>
              </div>
            </div>

            <div className="space-y-2.5 pt-2 text-xs text-muted-foreground">
              <div className="flex items-start gap-2.5">
                <MonitorPlay className="mt-0.5 h-3.5 w-3.5 shrink-0 text-primary" />
                <div>
                  <div className="font-medium text-foreground">高清低延迟远程桌面</div>
                  <div className="text-[11px] leading-snug text-muted-foreground/85">
                    桌面客户端与浏览器均可直接连接操控
                  </div>
                </div>
              </div>
              <div className="flex items-start gap-2.5">
                <Network className="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-500" />
                <div>
                  <div className="font-medium text-foreground">Noise IK P2P 加密互联</div>
                  <div className="text-[11px] leading-snug text-muted-foreground/85">
                    无 TUN 端口映射、智能出口分流与热迁移
                  </div>
                </div>
              </div>
              <div className="flex items-start gap-2.5">
                <Terminal className="mt-0.5 h-3.5 w-3.5 shrink-0 text-sky-500" />
                <div>
                  <div className="font-medium text-foreground">SSH / MySQL / AI Skill</div>
                  <div className="text-[11px] leading-snug text-muted-foreground/85">
                    多 Tab 保活运维工作台与跨设备 AI 操控
                  </div>
                </div>
              </div>
            </div>
          </div>

          {/* Bottom Live Telemetry Pill */}
          <div className="space-y-1.5 rounded-lg border border-border/75 bg-card/80 p-2.5 font-mono text-[10.5px] text-muted-foreground">
            <div className="flex items-center gap-1.5 text-foreground">
              <Shield className="h-3 w-3 text-emerald-500" />
              <span className="truncate font-sans text-[11px] font-medium">
                {isDesktopUnified
                  ? `${localNodeStatus?.platform === 'windows' ? 'Windows' : 'Desktop'} 本地守护进程就绪`
                  : hostLabel}
              </span>
            </div>
            <div className="truncate text-[10px]">
              {isDesktopUnified
                ? localNodeStatus?.node_running
                  ? `节点在线 · ${localNodeStatus.self_virtual_ip || '10.123.45.x'}`
                  : localNodeStatus?.joined
                    ? '节点已绑定，等待上线'
                    : '登录后可一键将本机入网'
                : health?.ok
                  ? `控制面在线 · ${health.online_nodes} 节点在线`
                  : '等待连接控制面'}
            </div>
          </div>
        </div>

        {/* Right Form Panel */}
        <div className="flex flex-1 flex-col justify-center p-6 sm:p-7">
          <div className="mb-5 flex items-center gap-2.5 md:hidden">
            <BrandLogo size={32} />
            <div>
              <h1 className="text-base font-semibold tracking-tight">MoraLink</h1>
              <p className="text-[11px] text-muted-foreground">
                {isDesktopUnified ? '一体化桌面客户端' : '个人资产零信任主控台'}
              </p>
            </div>
          </div>

          <div className="mb-4 hidden md:block">
            <h1 className="text-base font-semibold tracking-tight text-foreground">
              连接到个人控制面
            </h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              使用个人账号密码或 Access Key 鉴权进入工作台
            </p>
          </div>

          <div className="mb-4 grid grid-cols-2 gap-1 rounded-md border border-border/70 bg-sidebar p-0.5">
            <button
              type="button"
              onClick={() => onLoginTabChange('password')}
              className={cn(
                'h-7 rounded text-xs font-medium transition-colors',
                loginTab === 'password'
                  ? 'bg-background text-foreground shadow-sm ring-1 ring-border/70'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              个人账号登录
            </button>
            <button
              type="button"
              onClick={() => onLoginTabChange('key')}
              className={cn(
                'h-7 rounded text-xs font-medium transition-colors',
                loginTab === 'key'
                  ? 'bg-background text-foreground shadow-sm ring-1 ring-border/70'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              访问码直连
            </button>
          </div>

          {loginTab === 'password' ? (
            <form onSubmit={onPasswordLogin} className="space-y-3">
              {isDesktopUnified && (
                <div className="space-y-1">
                  <Label htmlFor="ml-server" className="text-xs text-muted-foreground">
                    主控台服务端地址
                  </Label>
                  <Input
                    id="ml-server"
                    value={desktopServerUrl}
                    onChange={(e) => onDesktopServerUrlChange(e.target.value)}
                    placeholder={DEFAULT_SERVER_URL_PLACEHOLDER}
                    className="h-8 font-mono text-xs"
                    required
                  />
                </div>
              )}
              <div className="space-y-1">
                <Label htmlFor="ml-user" className="text-xs text-muted-foreground">
                  用户名
                </Label>
                <Input
                  id="ml-user"
                  autoFocus={!isDesktopUnified || Boolean(desktopServerUrl)}
                  autoComplete="username"
                  value={username}
                  onChange={(e) => onUsernameChange(e.target.value)}
                  placeholder="admin"
                  className="h-8 text-xs"
                  required
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="ml-pass" className="text-xs text-muted-foreground">
                  密码
                </Label>
                <Input
                  id="ml-pass"
                  type="password"
                  autoComplete="current-password"
                  value={password}
                  onChange={(e) => onPasswordChange(e.target.value)}
                  placeholder="输入主控密码"
                  className="h-8 text-xs"
                  required
                />
              </div>
              {authError && (
                <div className="rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
                  {authError}
                </div>
              )}
              <Button type="submit" aria-label="登录工作台" data-testid="login-submit" className="mt-1 h-8 w-full text-xs" disabled={submitting}>
                {submitting ? '正在验证...' : '登录工作台'}
              </Button>
            </form>
          ) : (
            <form onSubmit={onKeyLogin} className="space-y-3">
              {isDesktopUnified && (
                <div className="space-y-1">
                  <Label htmlFor="ml-server-key" className="text-xs text-muted-foreground">
                    主控台服务端地址
                  </Label>
                  <Input
                    id="ml-server-key"
                    value={desktopServerUrl}
                    onChange={(e) => onDesktopServerUrlChange(e.target.value)}
                    placeholder={DEFAULT_SERVER_URL_PLACEHOLDER}
                    className="h-8 font-mono text-xs"
                    required
                  />
                </div>
              )}
              <div className="space-y-1">
                <Label htmlFor="ml-key" className="text-xs text-muted-foreground">
                  个人访问码（Access Key）
                </Label>
                <Input
                  id="ml-key"
                  autoFocus={!isDesktopUnified || Boolean(desktopServerUrl)}
                  type="password"
                  value={keyInput}
                  onChange={(e) => onKeyInputChange(e.target.value)}
                  placeholder="amk_key_..."
                  className="h-8 font-mono text-xs"
                  required
                />
              </div>
              {authError && (
                <div className="rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
                  {authError}
                </div>
              )}
              <Button type="submit" aria-label="登录工作台" data-testid="login-submit" className="mt-1 h-8 w-full text-xs" disabled={submitting}>
                {submitting ? '正在连接...' : '使用访问码接入'}
              </Button>
            </form>
          )}
        </div>
      </div>
      </div>
    </div>
  );
}
