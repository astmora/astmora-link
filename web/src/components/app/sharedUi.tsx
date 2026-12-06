import { RefreshCw } from 'lucide-react';
import { AssetPlatformIcon } from '../PlatformIcons';

export function renderKindIcon(
  kind: string,
  className = 'h-3.5 w-3.5 shrink-0',
  platform?: string | null,
  isPrimaryNode = true,
) {
  return (
    <AssetPlatformIcon
      platform={platform}
      kind={kind}
      isPrimaryNode={isPrimaryNode}
      className={className}
      colored
    />
  );
}

export function LazyPaneFallback() {
  return (
    <div className="flex h-full min-h-[180px] items-center justify-center gap-2 text-xs text-muted-foreground">
      <RefreshCw className="h-3.5 w-3.5 animate-spin text-primary" />
      <span>正在加载模块…</span>
    </div>
  );
}
