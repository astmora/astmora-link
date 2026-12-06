import * as React from 'react';
import { Check, Copy, Eye, EyeOff, Loader2 } from 'lucide-react';
import { cn } from '../../lib/utils';

export interface SavedSecretRevealProps {
  label?: string;
  fetchSecret: () => Promise<string | null | undefined>;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  autoHideMs?: number;
  resetKey?: string | number | boolean;
  className?: string;
}

export function SavedSecretReveal({
  label = '查看已存明文',
  fetchSecret,
  onNotify,
  autoHideMs = 30000,
  resetKey,
  className,
}: SavedSecretRevealProps) {
  const [loading, setLoading] = React.useState(false);
  const [secret, setSecret] = React.useState<string | null>(null);
  const [copied, setCopied] = React.useState(false);

  React.useEffect(() => {
    setSecret(null);
    setCopied(false);
    setLoading(false);
  }, [resetKey]);

  React.useEffect(() => {
    if (secret === null) return;
    const timer = window.setTimeout(() => {
      setSecret(null);
      setCopied(false);
    }, autoHideMs);
    return () => window.clearTimeout(timer);
  }, [secret, autoHideMs]);

  async function handleReveal() {
    if (loading) return;
    setLoading(true);
    try {
      const value = await fetchSecret();
      if (!value) {
        onNotify?.('未保存该项明文', 'error');
        return;
      }
      setSecret(value);
      setCopied(false);
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setLoading(false);
    }
  }

  async function handleCopy() {
    if (!secret) return;
    try {
      await navigator.clipboard.writeText(secret);
      setCopied(true);
      onNotify?.('已复制明文到剪贴板');
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      onNotify?.('请手动选中复制', 'error');
    }
  }

  if (secret === null) {
    return (
      <div className={cn('flex items-center', className)}>
        <button
          type="button"
          onClick={() => void handleReveal()}
          disabled={loading}
          className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium text-primary transition-colors hover:bg-primary/10 disabled:opacity-50"
        >
          {loading ? (
            <Loader2 className="h-3 w-3 animate-spin" />
          ) : (
            <Eye className="h-3 w-3" />
          )}
          <span>{label}</span>
        </button>
      </div>
    );
  }

  return (
    <div
      className={cn(
        'flex items-center justify-between gap-2 rounded-md border border-amber-500/35 bg-amber-500/[0.08] px-2.5 py-1.5 text-[11px]',
        className,
      )}
    >
      <code className="min-w-0 flex-1 select-all break-all font-mono text-[11px] text-foreground">
        {secret}
      </code>
      <div className="flex shrink-0 items-center gap-1">
        <button
          type="button"
          onClick={() => void handleCopy()}
          title="复制明文"
          className="inline-flex h-6 items-center gap-1 rounded border border-border/70 bg-background/80 px-1.5 text-[10.5px] text-muted-foreground transition-colors hover:text-foreground"
        >
          {copied ? (
            <Check className="h-3 w-3 text-emerald-500" />
          ) : (
            <Copy className="h-3 w-3" />
          )}
          <span>{copied ? '已复制' : '复制'}</span>
        </button>
        <button
          type="button"
          onClick={() => {
            setSecret(null);
            setCopied(false);
          }}
          title="隐藏明文"
          className="inline-flex h-6 items-center gap-1 rounded border border-border/70 bg-background/80 px-1.5 text-[10.5px] text-muted-foreground transition-colors hover:text-foreground"
        >
          <EyeOff className="h-3 w-3" />
          <span>隐藏</span>
        </button>
      </div>
    </div>
  );
}
