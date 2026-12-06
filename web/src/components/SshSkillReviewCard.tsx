import * as React from 'react';
import {
  Check,
  Loader2,
  Lock,
  Shield,
  ShieldAlert,
  ShieldCheck,
  ShieldOff,
  SlidersHorizontal,
} from 'lucide-react';
import {
  formatOpsError,
  getOpsSettings,
  updateOpsSettings,
  type SshSkillReviewMode,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';

const SETTINGS_SYNC_EVENT = 'moralink:ops-settings-updated';

interface TierOption {
  value: SshSkillReviewMode;
  label: string;
  tag: string;
  tagVariant: 'secondary' | 'warning' | 'destructive';
  summary: string;
  detail: string;
  icon: React.ComponentType<{ className?: string }>;
}

const REVIEW_TIERS: readonly TierOption[] = [
  {
    value: 'none',
    label: '无审核',
    tag: '直接执行',
    tagVariant: 'secondary',
    summary: 'AI Skill 执行运维与文件传输操作时直接放行，不弹出人工确认弹窗。',
    detail:
      '仍保留系统级防误删硬护栏（如 rm -rf /、DROP DATABASE、FLUSHALL、混淆执行）与显式 Deny 规则，全程写入审计日志。',
    icon: ShieldOff,
  },
  {
    value: 'risk',
    label: '智能风险审核',
    tag: '推荐 · 全资产智能提示',
    tagVariant: 'warning',
    summary: '常规只读巡检自动放行；写操作、文件上传删除或智能体提示风险时主动弹窗审核。',
    detail:
      '全面覆盖 SSH、SFTP 传输、MySQL/PG/SQLite、Redis、Docker、S3 与 HTTP；当 AI Skill 主动评估存在风险或命中非只读修改规则时，均触发跨端人工确认弹窗。',
    icon: ShieldAlert,
  },
  {
    value: 'all',
    label: '全审核',
    tag: '最高安全',
    tagVariant: 'destructive',
    summary: 'Skill 发起的每一条运维或文件操作（含只读命令与查询）均必须弹窗经人工确认。',
    detail:
      '覆盖全驱动类型，无论只读还是写入、也无论是否配置放行规则或 24 小时临时授权，每次 AI 调用均强制弹窗人工确认后才执行。',
    icon: ShieldCheck,
  },
] as const;

function getTierMeta(mode: SshSkillReviewMode): TierOption {
  return REVIEW_TIERS.find((t) => t.value === mode) ?? REVIEW_TIERS[1];
}

export interface SshSkillReviewCardProps {
  accessKey: string;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  className?: string;
}

export function SshSkillReviewCard({
  accessKey,
  onNotify,
  className,
}: SshSkillReviewCardProps) {
  const [mode, setMode] = React.useState<SshSkillReviewMode>('risk');
  const [loading, setLoading] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [dialogOpen, setDialogOpen] = React.useState(false);
  const [draftMode, setDraftMode] = React.useState<SshSkillReviewMode>('risk');

  const fetchSettings = React.useCallback(async () => {
    setLoading(true);
    try {
      const resp = await getOpsSettings(accessKey);
      if (resp && (resp.sshSkillReviewMode === 'none' || resp.sshSkillReviewMode === 'risk' || resp.sshSkillReviewMode === 'all')) {
        setMode(resp.sshSkillReviewMode);
      }
    } catch {
      // Keep default state if unauthenticated or older server
    } finally {
      setLoading(false);
    }
  }, [accessKey]);

  React.useEffect(() => {
    void fetchSettings();
  }, [fetchSettings]);

  React.useEffect(() => {
    const handler = (ev: Event) => {
      const detail = (ev as CustomEvent<SshSkillReviewMode>).detail;
      if (detail === 'none' || detail === 'risk' || detail === 'all') {
        setMode(detail);
      }
    };
    window.addEventListener(SETTINGS_SYNC_EVENT, handler);
    return () => window.removeEventListener(SETTINGS_SYNC_EVENT, handler);
  }, []);

  const commitMode = async (nextMode: SshSkillReviewMode) => {
    setSaving(true);
    try {
      const saved = await updateOpsSettings(accessKey, nextMode);
      const effective = saved.sshSkillReviewMode;
      setMode(effective);
      setDialogOpen(false);
      window.dispatchEvent(new CustomEvent(SETTINGS_SYNC_EVENT, { detail: effective }));
      const meta = getTierMeta(effective);
      onNotify?.(`全资产 AI Skill 人工审核已切换为：${meta.label}`);
    } catch (err) {
      onNotify?.(`保存人工审核设置失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSaving(false);
    }
  };

  const reviewEnabled = mode !== 'none';
  const currentMeta = getTierMeta(mode);
  const CurrentIcon = currentMeta.icon;

  const handleToggleSwitch = () => {
    if (saving || loading) return;
    if (!reviewEnabled) {
      // Turning ON -> open 3-tier selector modal pre-selecting Smart Risk Review
      setDraftMode('risk');
      setDialogOpen(true);
    } else {
      // Turning OFF -> disable review directly (`none`)
      void commitMode('none');
    }
  };

  const openTierPicker = () => {
    if (saving || loading) return;
    setDraftMode(mode);
    setDialogOpen(true);
  };

  return (
    <>
      <div
        className={cn(
          'rounded-lg border px-4 py-3.5 text-xs transition-colors',
          mode === 'all'
            ? 'border-destructive/40 bg-destructive/[0.04]'
            : mode === 'risk'
              ? 'border-amber-500/40 bg-amber-500/[0.04]'
              : 'border-border/80 bg-card',
          className,
        )}
      >
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex flex-wrap items-center gap-2">
              <CurrentIcon
                className={cn(
                  'h-4 w-4 shrink-0',
                  mode === 'all'
                    ? 'text-destructive'
                    : mode === 'risk'
                      ? 'text-amber-500'
                      : 'text-muted-foreground',
                )}
              />
              <span className="text-sm font-semibold text-foreground">
                全资产 AI Skill 人工审核
              </span>
              <Badge variant={currentMeta.tagVariant} className="text-[10.5px]">
                当前：{currentMeta.label}
              </Badge>
              <Badge variant="secondary" className="text-[10px]">
                SSH / DB / SFTP / Redis / Docker / S3 / HTTP
              </Badge>
              <Badge variant="outline" className="gap-1 text-[10px] text-muted-foreground">
                <Lock className="h-2.5 w-2.5 text-amber-500" />
                仅人类可在控制台修改
              </Badge>
            </div>
            <p className="text-[11.5px] leading-relaxed text-muted-foreground">
              {currentMeta.summary}
            </p>
          </div>

          <div className="flex shrink-0 items-center gap-2.5">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 gap-1.5 text-[11px]"
              disabled={saving || loading}
              onClick={openTierPicker}
            >
              <SlidersHorizontal className="h-3 w-3" />
              选择三档模式
            </Button>

            <button
              type="button"
              role="switch"
              aria-checked={reviewEnabled}
              aria-label="开启或关闭 Skill 操作 SSH 人工审核"
              disabled={saving || loading}
              onClick={handleToggleSwitch}
              className={cn(
                'relative inline-flex h-6 w-11 shrink-0 cursor-pointer items-center rounded-full border-2 border-transparent transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-60',
                mode === 'all'
                  ? 'bg-destructive'
                  : reviewEnabled
                    ? 'bg-amber-500'
                    : 'bg-muted-foreground/30',
              )}
              title={
                reviewEnabled
                  ? '点击关闭人工审核（切为无审核）'
                  : '点击开启人工审核并弹窗选择三档级别'
              }
            >
              <span
                className={cn(
                  'pointer-events-none flex h-5 w-5 items-center justify-center rounded-full bg-background shadow-sm transition-transform',
                  reviewEnabled ? 'translate-x-5' : 'translate-x-0',
                )}
              >
                {saving && <Loader2 className="h-3 w-3 animate-spin text-muted-foreground" />}
              </span>
            </button>
          </div>
        </div>
      </div>

      <Dialog
        open={dialogOpen}
        onOpenChange={(open) => {
          if (!saving) setDialogOpen(open);
        }}
        title="选择全资产 AI Skill 人工审核级别"
        description="开启或切换 AI Skill（linkctl --ai）操作所有接入资产（SSH/SFTP、数据库、Redis、Docker、S3、HTTP）时的人工弹窗审核档位；该设置全局同步至集群并禁止 CLI/AI 篡改。"
        className="max-w-xl"
      >
        <div className="space-y-3">
          {REVIEW_TIERS.map((tier) => {
            const Icon = tier.icon;
            const selected = draftMode === tier.value;
            return (
              <button
                key={tier.value}
                type="button"
                onClick={() => setDraftMode(tier.value)}
                className={cn(
                  'flex w-full items-start gap-3 rounded-lg border p-3.5 text-left transition-all',
                  selected
                    ? tier.value === 'all'
                      ? 'border-destructive bg-destructive/[0.06] ring-1 ring-destructive/30'
                      : tier.value === 'risk'
                        ? 'border-amber-500 bg-amber-500/[0.06] ring-1 ring-amber-500/30'
                        : 'border-primary bg-primary/[0.06] ring-1 ring-primary/30'
                    : 'border-border bg-card hover:bg-muted/35',
                )}
              >
                <div
                  className={cn(
                    'mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border',
                    selected
                      ? tier.value === 'all'
                        ? 'border-destructive/40 bg-destructive/15 text-destructive'
                        : tier.value === 'risk'
                          ? 'border-amber-500/40 bg-amber-500/15 text-amber-600 dark:text-amber-400'
                          : 'border-primary/40 bg-primary/15 text-primary'
                      : 'border-border/70 bg-muted/40 text-muted-foreground',
                  )}
                >
                  <Icon className="h-4 w-4" />
                </div>

                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-sm font-semibold text-foreground">{tier.label}</span>
                      <Badge variant={tier.tagVariant} className="text-[10px]">
                        {tier.tag}
                      </Badge>
                    </div>
                    <span
                      className={cn(
                        'flex h-4 w-4 shrink-0 items-center justify-center rounded-full border',
                        selected
                          ? 'border-primary bg-primary text-primary-foreground'
                          : 'border-muted-foreground/40',
                      )}
                    >
                      {selected && <Check className="h-3 w-3" />}
                    </span>
                  </div>
                  <p className="text-xs font-medium text-foreground/90">{tier.summary}</p>
                  <p className="text-[11px] leading-relaxed text-muted-foreground">{tier.detail}</p>
                </div>
              </button>
            );
          })}

          <div className="flex items-center justify-between gap-2 border-t pt-3">
            <span className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
              <Shield className="h-3.5 w-3.5 text-primary" />
              审核触发时将在已打开的桌面端、Web 及移动端主控台实时弹窗
            </span>
            <div className="flex items-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                disabled={saving}
                onClick={() => setDialogOpen(false)}
              >
                取消
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-8 gap-1.5 text-xs"
                disabled={saving}
                onClick={() => void commitMode(draftMode)}
              >
                {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                确认保存
              </Button>
            </div>
          </div>
        </div>
      </Dialog>
    </>
  );
}
