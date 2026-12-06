import { useState } from 'react';
import { AlertTriangle, Lock, MonitorPlay, Shield, Wifi } from 'lucide-react';
import { ThemeCustomizer, type ThemeColor, type ThemeMode } from '../ThemeCustomizer';
import {
  MinimalFramelessTitleBar,
  NativeTopResizeStrip,
} from './NativeWindowChrome';
import { BrandLogo } from '../ui/brand-logo';
import { Button } from '../ui/button';
import { Input, Label } from '../ui/input';
import { useNativeWindowState } from '../../lib/windowChrome';

interface DesktopLanUnlockViewProps {
  hostName: string;
  sameHost: boolean;
  authError: string;
  submitting: boolean;
  onUnlock: (password: string) => Promise<void>;
  theme: {
    mode: ThemeMode;
    setMode: (m: ThemeMode) => void;
    color: ThemeColor;
    setColor: (c: ThemeColor) => void;
  };
}

export function DesktopLanUnlockView({
  hostName,
  sameHost,
  authError,
  submitting,
  onUnlock,
  theme,
}: DesktopLanUnlockViewProps) {
  const [password, setPassword] = useState('');
  const { frameless } = useNativeWindowState();

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!password.trim()) return;
    await onUnlock(password);
  }

  return (
    <div className="flex h-full flex-col overflow-hidden bg-background">
      <NativeTopResizeStrip />
      <MinimalFramelessTitleBar theme={theme} subtitle={`LAN · ${hostName}`} />
      <div className="desktop-window-grid relative flex min-h-0 flex-1 items-center justify-center overflow-y-auto p-4">
        {!frameless && (
          <div className="absolute right-4 top-4">
            <ThemeCustomizer {...theme} />
          </div>
        )}

      <div className="flex w-full max-w-[680px] overflow-hidden rounded-xl border border-border/90 bg-card shadow-2xl">
        {/* Left Host Info Rail */}
        <div className="desktop-chrome hidden w-[260px] shrink-0 flex-col justify-between border-r border-border/80 bg-sidebar p-6 md:flex">
          <div className="space-y-5">
            <div className="flex items-center gap-2.5">
              <BrandLogo size={34} />
              <div>
                <div className="text-sm font-semibold tracking-tight text-foreground">MoraLink</div>
                <div className="font-mono text-[10.5px] text-emerald-600 dark:text-emerald-400">
                  LAN Web Console
                </div>
              </div>
            </div>

            <div className="space-y-3 pt-1 text-xs text-muted-foreground">
              <div className="flex items-start gap-2.5">
                <Wifi className="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-500" />
                <div>
                  <div className="font-medium text-foreground">局域网免安装直连</div>
                  <div className="text-[11px] leading-snug text-muted-foreground/85">
                    通过宿主机 <span className="font-mono text-foreground">{hostName}</span> 代理接入，浏览器直接远控
                  </div>
                </div>
              </div>
              <div className="flex items-start gap-2.5">
                <MonitorPlay className="mt-0.5 h-3.5 w-3.5 shrink-0 text-primary" />
                <div>
                  <div className="font-medium text-foreground">实时远控本机与其他资产</div>
                  <div className="text-[11px] leading-snug text-muted-foreground/85">
                    支持低延迟远程桌面、手机小窗与 SSH / MySQL 运维
                  </div>
                </div>
              </div>
              <div className="flex items-start gap-2.5">
                <Shield className="mt-0.5 h-3.5 w-3.5 shrink-0 text-sky-500" />
                <div>
                  <div className="font-medium text-foreground">主密钥零暴露</div>
                  <div className="text-[11px] leading-snug text-muted-foreground/85">
                    仅使用局域网临时会话，宿主机关闭开关或改密即秒级吊销
                  </div>
                </div>
              </div>
            </div>
          </div>

          <div className="rounded-lg border border-border/75 bg-card/80 p-2.5 font-mono text-[10.5px] text-muted-foreground">
            <div className="truncate font-sans text-[11px] font-medium text-foreground">
              宿主机：{hostName}
            </div>
            <div className="mt-0.5 truncate text-[10px]">{window.location.host}</div>
          </div>
        </div>

        {/* Right Unlock Form */}
        <div className="flex flex-1 flex-col justify-center p-6 sm:p-7">
          <div className="mb-4 flex items-center gap-2.5 md:hidden">
            <BrandLogo size={30} />
            <div>
              <h1 className="text-base font-semibold tracking-tight">MoraLink 局域网控制台</h1>
              <p className="font-mono text-[11px] text-muted-foreground">宿主机：{hostName}</p>
            </div>
          </div>

          <div className="mb-4 hidden md:block">
            <h1 className="flex items-center gap-2 text-base font-semibold tracking-tight text-foreground">
              <Lock className="h-4 w-4 text-primary" />
              解锁局域网 Web 控制台
            </h1>
            <p className="mt-1 text-xs text-muted-foreground">
              输入宿主机 <span className="font-mono font-medium text-foreground">{hostName}</span>{' '}
              设置的局域网访问密码
            </p>
          </div>

          {sameHost && (
            <div className="mb-3 flex items-start gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-2.5 py-2 text-[11.5px] text-amber-700 dark:text-amber-300">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>
                检测到当前浏览器与宿主机为同一台电脑，解锁后将自动禁用对「{hostName}」自身的远程控制，防止陷入自控循环。
              </span>
            </div>
          )}

          <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3">
            <div className="space-y-1">
              <Label htmlFor="lan-unlock-pw" className="text-xs text-muted-foreground">
                局域网访问密码
              </Label>
              <Input
                id="lan-unlock-pw"
                type="password"
                autoFocus
                autoComplete="current-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="输入宿主机设置的访问密码"
                className="h-8 text-xs"
                required
              />
            </div>

            {authError && (
              <div className="rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
                {authError}
              </div>
            )}

            <Button type="submit" className="h-8 w-full text-xs" disabled={submitting}>
              {submitting ? '正在验证…' : '解锁进入控制台'}
            </Button>
          </form>
        </div>
      </div>
      </div>
    </div>
  );
}
