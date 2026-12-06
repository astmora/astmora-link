import { useEffect, useState } from 'react';
import {
  Check,
  Copy,
  Globe,
  KeyRound,
  LogOut,
  Power,
  ShieldCheck,
  Wifi,
} from 'lucide-react';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label } from '../ui/input';
import { cn } from '../../lib/utils';
import { DEFAULT_LAN_WEB_PORT } from '../../lib/ports';
import type { DesktopLanWebStatus } from './types';

interface DesktopLanWebDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  status: DesktopLanWebStatus | null | undefined;
  hostName: string;
  busy: boolean;
  copiedId: string | null;
  onCopyText: (id: string, value: string) => void;
  onUpdate: (payload: {
    enabled?: boolean;
    port?: number;
    password?: string;
    revoke_sessions?: boolean;
  }) => Promise<boolean>;
}

export function DesktopLanWebDialog({
  open,
  onOpenChange,
  status,
  hostName,
  busy,
  copiedId,
  onCopyText,
  onUpdate,
}: DesktopLanWebDialogProps) {
  const [portInput, setPortInput] = useState(String(status?.port || DEFAULT_LAN_WEB_PORT));
  const [passwordInput, setPasswordInput] = useState('');
  const [errorMsg, setErrorMsg] = useState('');

  useEffect(() => {
    if (open) {
      setPortInput(String(status?.port || DEFAULT_LAN_WEB_PORT));
      setPasswordInput('');
      setErrorMsg('');
    }
  }, [open, status?.port]);

  const enabled = Boolean(status?.enabled);
  const running = Boolean(status?.running);
  const hasPassword = Boolean(status?.has_password);
  const urls = status?.urls ?? [];
  const activeSessions = status?.active_sessions ?? 0;

  async function handleToggle() {
    setErrorMsg('');
    const nextEnabled = !enabled;
    const parsedPort = Number(portInput);
    if (!Number.isInteger(parsedPort) || parsedPort < 1024 || parsedPort > 65535) {
      setErrorMsg('端口必须在 1024 ~ 65535 之间');
      return;
    }
    if (nextEnabled && !hasPassword && passwordInput.trim().length < 4) {
      setErrorMsg('首次开启前，请先在下方设置至少 4 位的局域网访问密码');
      return;
    }
    const ok = await onUpdate({
      enabled: nextEnabled,
      port: parsedPort,
      password: passwordInput.trim() || undefined,
    });
    if (ok) {
      setPasswordInput('');
    }
  }

  async function handleSaveForm(e: React.FormEvent) {
    e.preventDefault();
    setErrorMsg('');
    const parsedPort = Number(portInput);
    if (!Number.isInteger(parsedPort) || parsedPort < 1024 || parsedPort > 65535) {
      setErrorMsg('端口必须在 1024 ~ 65535 之间');
      return;
    }
    const trimmedPw = passwordInput.trim();
    if (trimmedPw.length > 0 && trimmedPw.length < 4) {
      setErrorMsg('局域网访问密码至少需要 4 位字符');
      return;
    }
    if (!enabled && !hasPassword && trimmedPw.length < 4) {
      setErrorMsg('请先设置至少 4 位的局域网访问密码');
      return;
    }
    const ok = await onUpdate({
      enabled: true,
      port: parsedPort,
      password: trimmedPw || undefined,
    });
    if (ok) {
      setPasswordInput('');
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="局域网 Web 控制台"
      description={`开启后，局域网内其他电脑/手机浏览器打开下方地址并输入密码，即可远程控制本机（${hostName}）及其他全部设备；本机自身自动拦截防自控死循环。`}
      className="max-w-md"
    >
      <div className="space-y-4">
        {/* Master Toggle Row */}
        <div className="flex items-center justify-between gap-3 rounded-lg border border-border/80 bg-sidebar/60 px-3 py-2.5">
          <div className="min-w-0">
            <div className="flex items-center gap-2 text-xs font-medium text-foreground">
              <Wifi className={cn('h-3.5 w-3.5', running ? 'text-emerald-500' : 'text-muted-foreground')} />
              <span>开放局域网浏览器访问</span>
              {running ? (
                <Badge variant="success" className="font-mono text-[10px]">
                  已开放 :{status?.port || DEFAULT_LAN_WEB_PORT}
                </Badge>
              ) : (
                <Badge variant="outline" className="text-[10px]">
                  已关闭
                </Badge>
              )}
            </div>
            <div className="mt-1 text-[11px] text-muted-foreground">
              {running
                ? `监听 0.0.0.0:${status?.port} · 在线局域网会话 ${activeSessions} 个`
                : '关闭时仅本机 127.0.0.1 可访问，局域网零端口暴露'}
            </div>
          </div>
          <Button
            type="button"
            size="sm"
            variant={enabled ? 'destructive' : 'default'}
            className="h-7 shrink-0 px-3 text-xs"
            disabled={busy}
            onClick={() => void handleToggle()}
          >
            <Power className="h-3.5 w-3.5" />
            {enabled ? '立即关闭' : '开启开放'}
          </Button>
        </div>

        {/* Active LAN URLs */}
        {running && urls.length > 0 && (
          <div className="space-y-1.5">
            <div className="flex items-center justify-between text-[11px] font-medium text-muted-foreground">
              <span className="flex items-center gap-1">
                <Globe className="h-3 w-3 text-emerald-500" />
                局域网访问地址（其他电脑浏览器打开）
              </span>
              {activeSessions > 0 && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void onUpdate({ revoke_sessions: true })}
                  className="inline-flex items-center gap-1 text-[10.5px] text-destructive hover:underline disabled:opacity-50"
                >
                  <LogOut className="h-2.5 w-2.5" />
                  踢出全部 ({activeSessions})
                </button>
              )}
            </div>
            <div className="space-y-1">
              {urls.map((url) => (
                <div
                  key={url}
                  className="flex items-center justify-between gap-2 rounded-md border border-emerald-500/30 bg-emerald-500/[0.06] px-2.5 py-1.5 font-mono text-xs text-foreground"
                >
                  <span className="min-w-0 flex-1 truncate">{url}</span>
                  <button
                    type="button"
                    onClick={() => onCopyText(`lan-url:${url}`, url)}
                    className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-emerald-600 transition-colors hover:bg-emerald-500/15 dark:text-emerald-400"
                  >
                    {copiedId === `lan-url:${url}` ? (
                      <>
                        <Check className="h-3 w-3" />
                        已复制
                      </>
                    ) : (
                      <>
                        <Copy className="h-3 w-3" />
                        复制
                      </>
                    )}
                  </button>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* Password & Port Configuration Form */}
        <form onSubmit={(e) => void handleSaveForm(e)} className="space-y-3 border-t border-border/70 pt-3">
          <div className="grid grid-cols-3 gap-2.5">
            <div className="col-span-2 space-y-1">
              <Label htmlFor="lan-web-password" className="flex items-center gap-1 text-xs">
                <KeyRound className="h-3 w-3 text-muted-foreground" />
                局域网访问密码
                {hasPassword && (
                  <span className="ml-1 rounded bg-emerald-500/[0.12] px-1 py-0 text-[9.5px] text-emerald-600 dark:text-emerald-400">
                    已设置
                  </span>
                )}
              </Label>
              <Input
                id="lan-web-password"
                type="password"
                autoComplete="new-password"
                value={passwordInput}
                onChange={(e) => setPasswordInput(e.target.value)}
                placeholder={hasPassword ? '留空保持原密码，输入可重置' : '至少 4 位字符'}
                className="h-8 text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label htmlFor="lan-web-port" className="text-xs">
                端口
              </Label>
              <Input
                id="lan-web-port"
                type="number"
                min={1024}
                max={65535}
                value={portInput}
                onChange={(e) => setPortInput(e.target.value)}
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>

          {(errorMsg || status?.error) && (
            <div className="rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
              {errorMsg || status?.error}
            </div>
          )}

          <div className="flex items-center justify-between gap-2 pt-0.5">
            <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
              <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-emerald-500" />
              <span>Argon2 哈希存储 · 改密自动踢旧会话</span>
            </div>
            <Button
              type="submit"
              size="sm"
              className="h-7 shrink-0 px-3 text-xs"
              disabled={busy}
            >
              {busy ? '应用中…' : enabled ? '保存修改' : '保存并开启'}
            </Button>
          </div>
        </form>
      </div>
    </Dialog>
  );
}
