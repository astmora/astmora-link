import * as React from 'react';
import { opsApi, type SshLiveMetrics } from '../../lib/opsApi';
import { HostOpsPanel, LiveMetricsStrip, type MetricsPoint } from '../SshOpsPanels';

interface SharedMetricsChannel {
  key: string;
  accessKey: string;
  assetId: string;
  history: MetricsPoint[];
  prevRaw: SshLiveMetrics | null;
  listeners: Set<() => void>;
  timerId: number | null;
  inflight: boolean;
}

const channels = new Map<string, SharedMetricsChannel>();

function getOrCreateChannel(accessKey: string, assetId: string): SharedMetricsChannel {
  const key = `${assetId}::${accessKey}`;
  let ch = channels.get(key);
  if (!ch) {
    ch = {
      key,
      accessKey,
      assetId,
      history: [],
      prevRaw: null,
      listeners: new Set(),
      timerId: null,
      inflight: false,
    };
    channels.set(key, ch);
  }
  return ch;
}

async function pollChannel(ch: SharedMetricsChannel): Promise<void> {
  if (ch.inflight || ch.listeners.size === 0) return;
  if (typeof document !== 'undefined' && document.hidden) return;
  ch.inflight = true;
  try {
    const cur = await opsApi.sshMetrics(ch.accessKey, ch.assetId);
    if (ch.listeners.size === 0) return;
    const prev = ch.prevRaw;
    ch.prevRaw = cur;

    let cpuPct = 0;
    let netRxKBs = 0;
    let netTxKBs = 0;
    let diskReadKBs = 0;
    let diskWriteKBs = 0;

    if (prev && cur.timestampMs > prev.timestampMs) {
      const dtSecs = Math.max(0.2, (cur.timestampMs - prev.timestampMs) / 1000);
      const dTotal = Math.max(0, cur.cpuTotal - prev.cpuTotal);
      const dIdle = Math.max(0, cur.cpuIdle - prev.cpuIdle);
      if (dTotal > 0) {
        cpuPct = Math.min(100, Math.max(0, ((dTotal - dIdle) / dTotal) * 100));
      }
      netRxKBs = Math.max(0, cur.netRxBytes - prev.netRxBytes) / 1024 / dtSecs;
      netTxKBs = Math.max(0, cur.netTxBytes - prev.netTxBytes) / 1024 / dtSecs;
      diskReadKBs = Math.max(0, cur.diskReadBytes - prev.diskReadBytes) / 1024 / dtSecs;
      diskWriteKBs = Math.max(0, cur.diskWriteBytes - prev.diskWriteBytes) / 1024 / dtSecs;
    }

    const pt: MetricsPoint = {
      cpuPct: Math.round(cpuPct * 10) / 10,
      memPct: cur.memPercent,
      netRxKBs,
      netTxKBs,
      diskReadKBs,
      diskWriteKBs,
      load1: cur.load1,
      memUsedBytes: cur.memUsedBytes,
      memTotalBytes: cur.memTotalBytes,
    };
    ch.history = [...ch.history.slice(-29), pt];
    for (const listener of ch.listeners) {
      listener();
    }
  } catch {
    // transient metrics error ignored
  } finally {
    ch.inflight = false;
  }
}

/**
 * Isolated 2.5s live metrics subscription shared between the bottom sparkline strip
 * and the HostOpsPanel, so the parent SshWorkbench never re-renders on metric ticks.
 */
function useIsolatedSshLiveMetrics(accessKey: string, assetId: string, enabled: boolean) {
  const [history, setHistory] = React.useState<MetricsPoint[]>(() => {
    if (!enabled || !accessKey.trim()) return [];
    return channels.get(`${assetId}::${accessKey}`)?.history ?? [];
  });

  React.useEffect(() => {
    if (!enabled || !accessKey.trim()) {
      setHistory([]);
      return;
    }
    const ch = getOrCreateChannel(accessKey, assetId);
    const onUpdate = () => setHistory(ch.history);
    ch.listeners.add(onUpdate);
    setHistory(ch.history);

    if (ch.timerId === null) {
      void pollChannel(ch);
      ch.timerId = window.setInterval(() => void pollChannel(ch), 2500);
    }

    return () => {
      ch.listeners.delete(onUpdate);
      if (ch.listeners.size === 0 && ch.timerId !== null) {
        window.clearInterval(ch.timerId);
        ch.timerId = null;
        channels.delete(ch.key);
      }
    };
  }, [accessKey, assetId, enabled]);

  const latest = history[history.length - 1] ?? null;
  return { history, latest };
}

export interface SshLiveMetricsStripProps {
  accessKey: string;
  assetId: string;
  enabled: boolean;
  onOpenMonitor: () => void;
}

export const SshLiveMetricsStrip = React.memo(function SshLiveMetricsStrip({
  accessKey,
  assetId,
  enabled,
  onOpenMonitor,
}: SshLiveMetricsStripProps) {
  const { history, latest } = useIsolatedSshLiveMetrics(accessKey, assetId, enabled);
  if (!enabled) return null;
  return <LiveMetricsStrip history={history} latest={latest} onOpenMonitor={onOpenMonitor} />;
});

export interface SshHostOpsPaneProps {
  accessKey: string;
  assetId: string;
  enabled: boolean;
  onRunInTerminal: (cmd: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export const SshHostOpsPane = React.memo(function SshHostOpsPane({
  accessKey,
  assetId,
  enabled,
  onRunInTerminal,
  onNotify,
}: SshHostOpsPaneProps) {
  const { history, latest } = useIsolatedSshLiveMetrics(accessKey, assetId, enabled);
  return (
    <HostOpsPanel
      accessKey={accessKey}
      assetId={assetId}
      history={history}
      latest={latest}
      onRunInTerminal={onRunInTerminal}
      onNotify={onNotify}
    />
  );
});
