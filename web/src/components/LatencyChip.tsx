import { cn } from '../lib/utils';

export interface LatencyReading {
  state?: 'ok' | 'probing' | 'denied' | 'unreachable' | string | null;
  rtt_ms?: number | null;
  path_kind?: string | null;
  detail?: string | null;
}

const DENIED_HINT = '控制端没有放行到这台节点的连接：双方不在同一个互联分组，也没有互通规则';
const UNREACHABLE_HINT = '对方没有应答';
const PROBING_HINT = '正在建立连接测量延迟';

const PATH_LABEL: Record<string, string> = { direct: '直连', relay: '中继' };

/** Colour for a reading: green up to 50 ms, amber up to 150 ms, red beyond. */
export function latencyTone(rttMs: number) {
  if (rttMs <= 50) return 'text-emerald-600 dark:text-emerald-400';
  if (rttMs <= 150) return 'text-amber-600 dark:text-amber-400';
  return 'text-rose-600 dark:text-rose-400';
}

/**
 * Latency from this device to a peer. Without a reading it shows a dash; a reading that is
 * still being taken shows `测量中`.
 */
export function LatencyChip({
  reading,
  showPath = false,
  className,
}: {
  reading?: LatencyReading | null;
  /** Append `直连` / `中继` after the number. */
  showPath?: boolean;
  className?: string;
}) {
  if (!reading) {
    return (
      <span className={cn('inline-flex items-center text-[11px] text-muted-foreground/60', className)}>
        —
      </span>
    );
  }
  if (reading.state === 'probing') {
    return (
      <span
        title={PROBING_HINT}
        className={cn('inline-flex items-center text-[11px] tabular-nums text-muted-foreground/70', className)}
      >
        测量中
      </span>
    );
  }
  if (reading.state === 'denied') {
    return (
      <span
        title={reading.detail || DENIED_HINT}
        className={cn('inline-flex cursor-help items-center text-[11px] text-muted-foreground/70', className)}
      >
        无权限
      </span>
    );
  }
  if (reading.state === 'unreachable' || typeof reading.rtt_ms !== 'number') {
    return (
      <span
        title={reading.detail || UNREACHABLE_HINT}
        className={cn('inline-flex cursor-help items-center text-[11px] text-muted-foreground/70', className)}
      >
        不可达
      </span>
    );
  }
  const path = reading.path_kind ? PATH_LABEL[reading.path_kind] || reading.path_kind : '';
  return (
    <span
      title={[path, reading.detail].filter(Boolean).join(' · ') || `${reading.rtt_ms} ms`}
      className={cn(
        'inline-flex items-center gap-1 text-[11px] font-medium tabular-nums',
        latencyTone(reading.rtt_ms),
        className,
      )}
    >
      {reading.rtt_ms}ms
      {showPath && path && <span className="font-normal text-muted-foreground/70">{path}</span>}
    </span>
  );
}
