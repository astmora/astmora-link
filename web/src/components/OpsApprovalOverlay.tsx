import * as React from 'react';
import {
  Bot,
  Check,
  ChevronLeft,
  ChevronRight,
  Clock,
  Maximize2,
  Minimize2,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  Users,
  X,
} from 'lucide-react';
import {
  buildOpsApprovalsWsUrl,
  formatOpsError,
  resolveOpsApproval,
  type ApprovalDecision,
  type ApprovalWsMessage,
  type PendingApprovalCard,
  type SessionGrantItem,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { getNativeMobileBridge } from './app/types';
import { Badge } from './ui/badge';
import { Button } from './ui/button';

export const OPS_APPROVALS_UPDATED_EVENT = 'moralink:ops-approvals-updated';
export const OPEN_APPROVAL_OVERLAY_EVENT = 'moralink:open-approval-overlay';

interface OpsApprovalOverlayProps {
  accessKey: string;
  /** True in Desktop Unified / LAN Remote modes where the local proxy injects the server token. */
  proxyAuth?: boolean;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  onGrantsChange?: (grants: SessionGrantItem[]) => void;
  onPendingChange?: (pending: PendingApprovalCard[]) => void;
}

export function OpsApprovalOverlay({
  accessKey,
  proxyAuth = false,
  onNotify,
  onGrantsChange,
  onPendingChange,
}: OpsApprovalOverlayProps) {
  const [pending, setPending] = React.useState<PendingApprovalCard[]>([]);
  const [resolving, setResolving] = React.useState<Record<string, ApprovalDecision | undefined>>({});
  const [batchResolving, setBatchResolving] = React.useState<'deny' | 'allow_once' | null>(null);
  const [activeIndex, setActiveIndex] = React.useState(0);
  const [nowSec, setNowSec] = React.useState(() => Math.floor(Date.now() / 1000));
  const [minimized, setMinimized] = React.useState(false);

  const onNotifyRef = React.useRef(onNotify);
  const onGrantsChangeRef = React.useRef(onGrantsChange);
  const onPendingChangeRef = React.useRef(onPendingChange);
  const originalTitleRef = React.useRef<string | null>(null);
  const lastBrowserNotifyAtRef = React.useRef<number>(0);
  onNotifyRef.current = onNotify;
  onGrantsChangeRef.current = onGrantsChange;
  onPendingChangeRef.current = onPendingChange;

  const fireApprovalNotifications = React.useCallback(
    (assetName: string, commandPreview: string, count: number) => {
      const title =
        count > 1
          ? `MoraLink · 有 ${count} 条 AI 操作待审核`
          : `MoraLink · AI 操作待审核 (${assetName})`;
      const body = `${assetName}: ${commandPreview.slice(0, 120)}`;
      try {
        getNativeMobileBridge()?.notifyApproval?.(title, body, count);
      } catch {
        // ignore mobile bridge notification errors
      }
      if (typeof window === 'undefined' || !('Notification' in window)) return;
      if (!document.hidden || Notification.permission !== 'granted') return;
      const now = Date.now();
      if (now - lastBrowserNotifyAtRef.current < 2500) return;
      lastBrowserNotifyAtRef.current = now;
      try {
        const n = new Notification(title, {
          body,
          tag: 'moralink-ops-approval',
          requireInteraction: true,
        });
        n.onclick = () => {
          window.focus();
          setMinimized(false);
          n.close();
        };
      } catch {
        // ignore notification errors on unsupported webviews
      }
    },
    [],
  );

  // Connect to `/ws/v1/ops/approvals` with exponential backoff auto-reconnect + heartbeat
  React.useEffect(() => {
    const trimmedKey = accessKey.trim();
    if (!trimmedKey && !proxyAuth) {
      setPending([]);
      return;
    }

    let closed = false;
    let ws: WebSocket | null = null;
    let reconnectTimer: number | null = null;
    let pingTimer: number | null = null;
    let attempt = 0;

    const clearTimers = () => {
      if (reconnectTimer !== null) {
        window.clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (pingTimer !== null) {
        window.clearInterval(pingTimer);
        pingTimer = null;
      }
    };

    const connect = () => {
      if (closed) return;
      try {
        ws = new WebSocket(buildOpsApprovalsWsUrl(trimmedKey));
      } catch {
        scheduleReconnect();
        return;
      }

      ws.onopen = () => {
        attempt = 0;
        if (pingTimer !== null) window.clearInterval(pingTimer);
        pingTimer = window.setInterval(() => {
          if (ws && ws.readyState === WebSocket.OPEN) {
            try {
              ws.send(JSON.stringify({ type: 'ping' }));
            } catch {
              // ignore
            }
          }
        }, 25_000);
      };

      ws.onmessage = (ev) => {
        if (typeof ev.data !== 'string') return;
        let msg: ApprovalWsMessage;
        try {
          msg = JSON.parse(ev.data) as ApprovalWsMessage;
        } catch {
          return;
        }
        switch (msg.type) {
          case 'snapshot': {
            const snapPending = msg.pending || [];
            setPending(snapPending);
            if (snapPending.length > 0) {
              setMinimized(false);
              fireApprovalNotifications(
                snapPending[0].assetName,
                snapPending[0].commandPreview,
                snapPending.length,
              );
            }
            onGrantsChangeRef.current?.(msg.grants || []);
            break;
          }
          case 'pending': {
            const card: PendingApprovalCard = {
              id: msg.id,
              accountId: msg.accountId,
              assetId: msg.assetId,
              assetName: msg.assetName,
              driverKind: msg.driverKind,
              commandPreview: msg.commandPreview,
              normalizedSubject: msg.normalizedSubject,
              reason: msg.reason,
              suggestedPattern: msg.suggestedPattern,
              unauthorizable: msg.unauthorizable,
              createdAt: msg.createdAt,
              expiresAt: msg.expiresAt,
              waitersCount: msg.waitersCount,
              reviewMode: msg.reviewMode,
              agentRiskFlagged: msg.agentRiskFlagged,
              disable24hGrant: msg.disable24hGrant,
              riskLevel: msg.riskLevel,
              commandSummary: msg.commandSummary,
              riskDetail: msg.riskDetail,
              recommendation: msg.recommendation,
            };
            setMinimized(false);
            setPending((prev) => {
              const idx = prev.findIndex((p) => p.id === card.id);
              if (idx >= 0) {
                const next = [...prev];
                next[idx] = card;
                return next;
              }
              const next = [...prev, card];
              fireApprovalNotifications(card.assetName, card.commandPreview, next.length);
              return next;
            });
            break;
          }
          case 'resolved':
          case 'expired':
            setPending((prev) => prev.filter((p) => p.id !== msg.id));
            setResolving((prev) => {
              if (!(msg.id in prev)) return prev;
              const next = { ...prev };
              delete next[msg.id];
              return next;
            });
            break;
          case 'grants_updated':
            onGrantsChangeRef.current?.(msg.grants || []);
            break;
          case 'pong':
          default:
            break;
        }
      };

      ws.onclose = () => {
        if (pingTimer !== null) {
          window.clearInterval(pingTimer);
          pingTimer = null;
        }
        if (!closed) {
          scheduleReconnect();
        }
      };

      ws.onerror = () => {
        // onclose will trigger reconnect
      };
    };

    const scheduleReconnect = () => {
      if (closed) return;
      const delayMs = Math.min(15_000, 1000 * Math.pow(2, Math.min(attempt, 4)));
      attempt += 1;
      reconnectTimer = window.setTimeout(connect, delayMs);
    };

    connect();

    return () => {
      closed = true;
      clearTimers();
      if (ws) {
        try {
          ws.close();
        } catch {
          // ignore
        }
      }
    };
  }, [accessKey, proxyAuth, fireApprovalNotifications]);

  // Broadcast live pending queue updates to navbar badges, Approval Center tab, and native tray
  React.useEffect(() => {
    onPendingChangeRef.current?.(pending);
    if (typeof window !== 'undefined') {
      window.dispatchEvent(
        new CustomEvent(OPS_APPROVALS_UPDATED_EVENT, { detail: { pending } }),
      );
    }
    if (pending.length === 0) {
      try {
        getNativeMobileBridge()?.notifyApproval?.('', '', 0);
      } catch {
        // ignore
      }
    }
  }, [pending]);

  React.useEffect(() => {
    const onOpen = () => setMinimized(false);
    const onExternalResolved = (ev: Event) => {
      const id = (ev as CustomEvent<{ id?: string }>).detail?.id;
      if (id) {
        setPending((prev) => prev.filter((p) => p.id !== id));
      }
    };
    window.addEventListener(OPEN_APPROVAL_OVERLAY_EVENT, onOpen);
    window.addEventListener('moralink:ops-approval-resolved', onExternalResolved);
    return () => {
      window.removeEventListener(OPEN_APPROVAL_OVERLAY_EVENT, onOpen);
      window.removeEventListener('moralink:ops-approval-resolved', onExternalResolved);
    };
  }, []);

  // Live 1s countdown ticker + window title alert while approval cards are visible
  React.useEffect(() => {
    if (pending.length === 0) {
      if (originalTitleRef.current !== null) {
        document.title = originalTitleRef.current;
        originalTitleRef.current = null;
      }
      return;
    }
    if (originalTitleRef.current === null) {
      originalTitleRef.current = document.title;
    }
    document.title = `【待审核 (${pending.length})】${originalTitleRef.current}`;

    setNowSec(Math.floor(Date.now() / 1000));
    const timer = window.setInterval(() => {
      const ts = Math.floor(Date.now() / 1000);
      setNowSec(ts);
      setPending((prev) => prev.filter((c) => c.expiresAt > ts - 2));
    }, 1000);
    return () => {
      window.clearInterval(timer);
    };
  }, [pending.length]);

  React.useEffect(() => {
    return () => {
      if (originalTitleRef.current !== null) {
        document.title = originalTitleRef.current;
        originalTitleRef.current = null;
      }
    };
  }, []);

  const handleDecision = async (card: PendingApprovalCard, decision: ApprovalDecision) => {
    setResolving((prev) => ({ ...prev, [card.id]: decision }));
    try {
      await resolveOpsApproval(accessKey, card.id, decision);
      setPending((prev) => prev.filter((p) => p.id !== card.id));
      if (decision === 'allow_once') {
        onNotifyRef.current?.(`已放行本次操作 · ${card.assetName}`);
      } else if (decision === 'allow_24h') {
        onNotifyRef.current?.(`已授予 24 小时临时免审 · ${card.assetName}`);
      } else {
        onNotifyRef.current?.(`已拒绝操作请求 · ${card.assetName}`);
      }
    } catch (err) {
      onNotifyRef.current?.(`审批提交失败: ${formatOpsError(err)}`, 'error');
      setResolving((prev) => {
        const next = { ...prev };
        delete next[card.id];
        return next;
      });
    }
  };

  const handleBatchDecision = async (decision: 'deny' | 'allow_once') => {
    if (pending.length === 0 || batchResolving) return;
    setBatchResolving(decision);
    const snapshot = [...pending];
    let okCount = 0;
    let failCount = 0;
    try {
      await Promise.all(
        snapshot.map(async (item) => {
          try {
            await resolveOpsApproval(accessKey, item.id, decision);
            okCount += 1;
            setPending((prev) => prev.filter((p) => p.id !== item.id));
          } catch {
            failCount += 1;
          }
        }),
      );
      if (okCount > 0) {
        onNotifyRef.current?.(
          decision === 'deny'
            ? `已批量拒绝 ${okCount} 条待审核操作${failCount > 0 ? `（${failCount} 条已过期或已处理）` : ''}`
            : `已批量放行本次 ${okCount} 条操作${failCount > 0 ? `（${failCount} 条已过期或已处理）` : ''}`,
        );
      } else if (failCount > 0) {
        onNotifyRef.current?.('批量处理失败或请求已过期', 'error');
      }
    } finally {
      setBatchResolving(null);
    }
  };

  React.useEffect(() => {
    if (pending.length === 0) {
      setActiveIndex(0);
    } else if (activeIndex >= pending.length) {
      setActiveIndex(pending.length - 1);
    }
  }, [pending.length, activeIndex]);

  if (pending.length === 0) return null;

  const safeIndex = Math.min(activeIndex, pending.length - 1);
  const card = pending[safeIndex];
  const totalSecs = Math.max(1, card.expiresAt - card.createdAt);
  const remainingSecs = Math.max(0, card.expiresAt - nowSec);
  const progressPct = Math.max(0, Math.min(100, (remainingSecs / totalSecs) * 100));
  const busy = Boolean(resolving[card.id]) || batchResolving !== null;
  const isAllMode = card.reviewMode === 'all';
  const isAgentRisk = Boolean(card.agentRiskFlagged);
  const hide24hGrant = Boolean(card.unauthorizable || card.disable24hGrant);

  if (minimized) {
    const soonestRemaining = Math.min(
      ...pending.map((c) => Math.max(0, c.expiresAt - nowSec)),
    );
    return (
      <div className="fixed bottom-20 right-3 z-50 sm:bottom-4 sm:right-4" aria-live="polite">
        <button
          type="button"
          onClick={() => setMinimized(false)}
          className="flex items-center gap-2.5 rounded-full border border-amber-500/60 bg-card/95 px-4 py-2.5 text-xs font-medium text-foreground shadow-xl backdrop-blur-md transition-transform hover:scale-[1.02]"
        >
          <span className="relative flex h-2.5 w-2.5 shrink-0">
            <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-amber-400 opacity-75" />
            <span className="relative inline-flex h-2.5 w-2.5 rounded-full bg-amber-500" />
          </span>
          <span>有 {pending.length} 条 AI 操作待人工审核</span>
          <Badge variant="warning" className="font-mono text-[10px]">
            {soonestRemaining}s
          </Badge>
          <Maximize2 className="h-3.5 w-3.5 text-muted-foreground" />
        </button>
      </div>
    );
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-3 backdrop-blur-[2px] sm:p-4"
      role="dialog"
      aria-modal="true"
      aria-live="assertive"
      aria-label="AI 操作人工审核弹窗"
    >
      <div className="flex max-h-[90dvh] w-full max-w-xl flex-col gap-2.5">
        {/* Multi-request queue bar: keeps screen clean with 1 focused card at a time */}
        {pending.length > 1 && (
          <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 rounded-xl border border-amber-500/40 bg-background/95 px-3.5 py-2 text-xs shadow-lg">
            <div className="flex items-center gap-1.5">
              <Button
                type="button"
                size="icon"
                variant="ghost"
                className="h-6 w-6"
                disabled={safeIndex <= 0}
                onClick={() => setActiveIndex((i) => Math.max(0, i - 1))}
                title="上一条"
              >
                <ChevronLeft className="h-3.5 w-3.5" />
              </Button>
              <span className="font-medium text-foreground">
                待审核队列{' '}
                <span className="font-mono text-amber-500">
                  {safeIndex + 1} / {pending.length}
                </span>
              </span>
              <Button
                type="button"
                size="icon"
                variant="ghost"
                className="h-6 w-6"
                disabled={safeIndex >= pending.length - 1}
                onClick={() => setActiveIndex((i) => Math.min(pending.length - 1, i + 1))}
                title="下一条"
              >
                <ChevronRight className="h-3.5 w-3.5" />
              </Button>
            </div>
            <div className="flex items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                variant="destructive"
                className="h-6 px-2.5 text-[11px]"
                disabled={batchResolving !== null}
                onClick={() => void handleBatchDecision('deny')}
              >
                全部拒绝 ({pending.length})
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 px-2.5 text-[11px]"
                disabled={batchResolving !== null}
                onClick={() => void handleBatchDecision('allow_once')}
              >
                全部批准本次
              </Button>
            </div>
          </div>
        )}

        {/* Single focused approval card: flex-col with scrollable body & sticky footer buttons */}
        <div
          key={card.id}
          className={cn(
            'flex min-h-0 flex-col overflow-hidden rounded-xl border bg-background shadow-2xl',
            isAllMode ? 'border-destructive/50' : 'border-amber-500/50',
          )}
        >
          {/* Countdown top bar */}
          <div className="h-1.5 w-full shrink-0 bg-muted/60">
            <div
              className={cn(
                'h-full transition-all duration-1000 ease-linear',
                remainingSecs <= 10 || isAllMode ? 'bg-destructive' : 'bg-amber-500',
              )}
              style={{ width: `${progressPct}%` }}
            />
          </div>

          {/* Scrollable content body */}
          <div className="min-h-0 flex-1 space-y-3.5 overflow-y-auto p-5 text-xs">
            {/* Modal Title Bar */}
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0 flex-1 space-y-1.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="relative flex h-2.5 w-2.5 shrink-0">
                    <span
                      className={cn(
                        'absolute inline-flex h-full w-full animate-ping rounded-full opacity-75',
                        isAllMode ? 'bg-destructive' : 'bg-amber-400',
                      )}
                    />
                    <span
                      className={cn(
                        'relative inline-flex h-2.5 w-2.5 rounded-full',
                        isAllMode ? 'bg-destructive' : 'bg-amber-500',
                      )}
                    />
                  </span>
                  <span className="text-sm font-semibold text-foreground">
                    AI Skill 操作人工审核
                  </span>
                  {isAllMode && (
                    <Badge variant="destructive" className="gap-1 text-[10px]">
                      <ShieldCheck className="h-2.5 w-2.5" />
                      全审核模式
                    </Badge>
                  )}
                  {isAgentRisk && (
                    <Badge variant="warning" className="gap-1 text-[10px]">
                      <Bot className="h-2.5 w-2.5" />
                      智能体主动提示风险
                    </Badge>
                  )}
                  {card.waitersCount > 1 && (
                    <Badge
                      variant="outline"
                      className="gap-1 border-amber-500/50 bg-amber-500/10 font-mono text-[10px] text-amber-600 dark:text-amber-300"
                      title="多个相同并发请求已自动合并为同一张审批卡片"
                    >
                      <Users className="h-2.5 w-2.5" />×{card.waitersCount}
                    </Badge>
                  )}
                  {card.unauthorizable && (
                    <Badge variant="destructive" className="text-[10px]">
                      不可预授权
                    </Badge>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-1.5 text-muted-foreground">
                  <Terminal className="h-3.5 w-3.5 shrink-0 text-primary" />
                  <span>目标资产：</span>
                  <span className="font-semibold text-foreground">{card.assetName}</span>
                  <Badge variant="secondary" className="font-mono text-[10px] uppercase">
                    {card.driverKind}
                  </Badge>
                </div>
              </div>

              <div className="flex shrink-0 items-center gap-1.5">
                <span
                  className={cn(
                    'inline-flex items-center gap-1 rounded-md px-2 py-1 font-mono text-[11px] font-semibold',
                    remainingSecs <= 10
                      ? 'bg-destructive/15 text-destructive'
                      : 'bg-muted text-muted-foreground',
                  )}
                >
                  <Clock className="h-3 w-3" />
                  {remainingSecs}s
                </span>
                <Button
                  type="button"
                  size="icon"
                  variant="ghost"
                  className="h-7 w-7 text-muted-foreground"
                  title="暂时收起到右下角查看背景页面"
                  onClick={() => setMinimized(true)}
                >
                  <Minimize2 className="h-3.5 w-3.5" />
                </Button>
              </div>
            </div>

            {/* Structured Command Advisory: What it does / Risk Analysis / Review Recommendation */}
            {(() => {
              const lv = (card.riskLevel || 'medium').toLowerCase();
              const isLow = lv === 'low';
              const isHigh = lv === 'high' || lv === 'critical';
              const riskBadgeText =
                lv === 'low'
                  ? '低风险 · 建议允许'
                  : lv === 'critical'
                    ? '极高危 · 强烈建议拒绝'
                    : lv === 'high'
                      ? '高风险 · 谨慎/拒绝'
                      : '中风险 · 请核对参数';
              const summaryText =
                card.commandSummary?.trim() || '执行远端运维命令（请查看下方完整命令）';
              const riskText = card.riskDetail?.trim() || card.reason;
              const recText =
                card.recommendation?.trim() ||
                (isLow
                  ? '建议允许：只读检查命令，无破坏性影响'
                  : isHigh
                    ? '高危预警：请仔细核对影响面，非必要请拒绝'
                    : '谨慎确认：核对目标资产与参数后再决定');
              return (
                <div
                  className={cn(
                    'space-y-2.5 rounded-xl border p-3.5 text-xs leading-relaxed',
                    isLow
                      ? 'border-emerald-500/35 bg-emerald-500/[0.06]'
                      : isHigh
                        ? 'border-destructive/40 bg-destructive/[0.07]'
                        : 'border-amber-500/35 bg-amber-500/[0.07]',
                  )}
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-1.5 font-semibold text-foreground">
                      <ShieldAlert
                        className={cn(
                          'h-4 w-4 shrink-0',
                          isLow
                            ? 'text-emerald-500'
                            : isHigh
                              ? 'text-destructive'
                              : 'text-amber-500',
                        )}
                      />
                      <span>命令智能解读与风险建议</span>
                    </div>
                    <Badge
                      variant={isLow ? 'outline' : isHigh ? 'destructive' : 'warning'}
                      className={cn(
                        'text-[10px] font-semibold',
                        isLow &&
                          'border-emerald-500/50 bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
                      )}
                    >
                      {riskBadgeText}
                    </Badge>
                  </div>

                  <div className="grid grid-cols-[64px_1fr] gap-x-2 gap-y-1.5">
                    <span className="text-muted-foreground">命令用途</span>
                    <span className="font-medium text-foreground">{summaryText}</span>

                    <span className="text-muted-foreground">风险评估</span>
                    <span className="break-words text-foreground/90">{riskText}</span>

                    <span className="text-muted-foreground">审核建议</span>
                    <span
                      className={cn(
                        'font-semibold',
                        isLow
                          ? 'text-emerald-600 dark:text-emerald-400'
                          : isHigh
                            ? 'text-destructive'
                            : 'text-amber-600 dark:text-amber-400',
                      )}
                    >
                      {recText}
                    </span>
                  </div>

                  {card.reason && card.reason !== riskText && (
                    <div className="border-t border-border/50 pt-1.5 text-[11px] text-muted-foreground">
                      触发规则：{card.reason}
                    </div>
                  )}
                </div>
              );
            })()}

            {/* Redacted command preview */}
            <div className="space-y-1">
              <div className="text-[11px] font-medium text-muted-foreground">
                待执行命令（已自动脱敏敏感凭据）
              </div>
              <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-all rounded-lg border border-border bg-muted/30 dark:bg-[#14171d] px-3 py-2.5 font-mono text-[11.5px] leading-relaxed text-foreground">
                {card.commandPreview}
              </pre>
            </div>
          </div>

          {/* Sticky footer action bar — ALWAYS visible, never clipped */}
          <div className="flex shrink-0 flex-wrap items-center justify-end gap-2 border-t bg-muted/20 px-5 py-3">
            <Button
              type="button"
              size="sm"
              variant="destructive"
              className="h-8 gap-1.5 px-3.5 text-xs"
              disabled={busy}
              aria-label="拒绝执行该 AI 操作"
              data-testid="ops-approve-deny"
              onClick={() => void handleDecision(card, 'deny')}
            >
              <X className="h-3.5 w-3.5" />
              拒绝执行
            </Button>
            {!hide24hGrant && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 gap-1.5 px-3 text-xs"
                disabled={busy}
                title="放行本次操作并在 24 小时内对同一资产的相同命令自动免审"
                aria-label="放行本次并在 24 小时内免审"
                data-testid="ops-approve-24h"
                onClick={() => void handleDecision(card, 'allow_24h')}
              >
                <Clock className="h-3.5 w-3.5" />
                24 小时内免审
              </Button>
            )}
            <Button
              type="button"
              size="sm"
              className="h-8 gap-1.5 px-4 text-xs"
              disabled={busy}
              aria-label="允许本次执行该 AI 操作"
              data-testid="ops-approve-once"
              onClick={() => void handleDecision(card, 'allow_once')}
            >
              <Check className="h-3.5 w-3.5" />
              允许本次执行
            </Button>
          </div>
        </div>
      </div>
    </div>
  );
}
