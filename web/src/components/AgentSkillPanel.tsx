import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Bot,
  Check,
  CheckCircle2,
  Copy,
  Download,
  FileText,
  KeyRound,
  Loader2,
  Play,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Terminal,
  Trash2,
} from 'lucide-react';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from './ui/card';
import { Label, Select } from './ui/input';
import { cn } from '../lib/utils';
import { SshSkillReviewCard } from './SshSkillReviewCard';

export interface SkillAssetAction {
  name: string;
  description: string;
  dangerous: boolean;
  required_cap: string;
}

export interface SkillAssetSummary {
  id: string;
  kind: string;
  name: string;
  alias?: string;
  host_platform?: string;
  is_primary_node: boolean;
  online: boolean;
  virtual_ip?: string;
  actions: SkillAssetAction[];
}

interface AgentSkillTarget {
  id: string;
  label: string;
  skills_root: string;
  skill_file: string;
  device_installed?: boolean;
  device_up_to_date?: boolean;
  ops_installed?: boolean;
  ops_up_to_date?: boolean;
  detected: boolean;
  installed: boolean;
  up_to_date: boolean;
}

interface SkillPackSummary {
  id: string;
  slug: string;
  label: string;
  byte_len: number;
  preview_md: string;
}

interface SkillStatusSnapshot {
  ok: boolean;
  slug: string;
  version: string;
  byte_len: number;
  skills?: SkillPackSummary[];
  targets: AgentSkillTarget[];
  ctl_profile_ready: boolean;
  ctl_profile_server?: string | null;
  linkctl_cli_path?: string | null;
  astmora_node_path?: string | null;
  preview_md: string;
}

export interface AgentSkillPanelProps {
  accessKey: string;
  clientIsLocal: boolean;
  localToken: string;
  assets: SkillAssetSummary[];
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

function defaultParamsForAction(action: string): string {
  switch (action) {
    case 'sys.exec':
      return JSON.stringify({ program: 'uname', args: ['-a'] }, null, 2);
    case 'screen.capture':
      return JSON.stringify({ max_long_edge: 1280, quality: 78 }, null, 2);
    case 'input.action':
      return JSON.stringify({ kind: 'text', text: 'hello' }, null, 2);
    case 'clipboard.set':
      return JSON.stringify({ text: 'hello from MoraLink' }, null, 2);
    case 'desktop.control':
      return JSON.stringify({ mode: 'status' }, null, 2);
    default:
      return '{}';
  }
}

function extractImageDataUrl(result: unknown): string | null {
  if (!result || typeof result !== 'object') return null;
  const obj = result as Record<string, unknown>;
  if (typeof obj.data_url === 'string' && obj.data_url.startsWith('data:image/')) {
    return obj.data_url;
  }
  const mime =
    typeof obj.mime === 'string' && obj.mime.startsWith('image/')
      ? obj.mime
      : typeof obj.format === 'string' && obj.format.toLowerCase() === 'png'
        ? 'image/png'
        : 'image/jpeg';
  for (const key of ['image_b64', 'image_base64', 'jpeg_base64', 'png_base64', 'screenshot_base64', 'image']) {
    const val = obj[key];
    if (typeof val === 'string' && val.length > 64) {
      if (val.startsWith('data:image/')) return val;
      return `data:${mime};base64,${val}`;
    }
  }
  return null;
}

export function AgentSkillPanel({
  accessKey,
  clientIsLocal,
  localToken,
  assets,
  onNotify,
}: AgentSkillPanelProps) {
  const [status, setStatus] = useState<SkillStatusSnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [showPreview, setShowPreview] = useState(false);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  // Interactive P2P / Console Action Playground
  const controllableAssets = useMemo(
    () => assets.filter((a) => a.is_primary_node && a.actions.length > 0),
    [assets],
  );
  const [selectedAssetId, setSelectedAssetId] = useState<string>('');
  const [selectedAction, setSelectedAction] = useState<string>('node.status');
  const [paramsText, setParamsText] = useState<string>('{}');
  const [aiMode, setAiMode] = useState<boolean>(true);
  const [invoking, setInvoking] = useState<boolean>(false);
  const [invokeResult, setInvokeResult] = useState<{
    ok: boolean;
    durationMs: number;
    error?: string | null;
    result?: unknown;
  } | null>(null);

  useEffect(() => {
    if (!selectedAssetId && controllableAssets.length > 0) {
      const first = controllableAssets.find((a) => a.online) ?? controllableAssets[0];
      if (first) {
        setSelectedAssetId(first.id);
        const preferred =
          first.actions.find((x) => x.name === 'node.status')?.name || first.actions[0]?.name || '';
        setSelectedAction(preferred);
        setParamsText(defaultParamsForAction(preferred));
      }
    }
  }, [controllableAssets, selectedAssetId]);

  const activeAsset = useMemo(
    () => controllableAssets.find((a) => a.id === selectedAssetId) ?? controllableAssets[0] ?? null,
    [controllableAssets, selectedAssetId],
  );

  const localHeaders = useMemo(
    () => ({
      Authorization: `Bearer ${localToken}`,
      'Content-Type': 'application/json',
    }),
    [localToken],
  );

  const fetchSkillStatus = useCallback(async () => {
    if (!clientIsLocal || !localToken.trim()) return;
    setLoading(true);
    try {
      const resp = await fetch('/api/local/skills', { headers: localHeaders });
      if (resp.ok) {
        const data = (await resp.json()) as SkillStatusSnapshot;
        if (data.ok) setStatus(data);
      }
    } catch {
      // ignore
    } finally {
      setLoading(false);
    }
  }, [clientIsLocal, localHeaders, localToken]);

  useEffect(() => {
    void fetchSkillStatus();
  }, [fetchSkillStatus]);

  async function copyText(id: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(id);
      onNotify('已复制到剪贴板');
      window.setTimeout(() => setCopiedId((prev) => (prev === id ? null : prev)), 1500);
    } catch {
      onNotify('复制失败，请手动复制', 'error');
    }
  }

  async function handleInstall(agents?: string[]) {
    if (!clientIsLocal || !localToken.trim()) return;
    const key = agents && agents.length === 1 ? `install:${agents[0]}` : 'install:all';
    setBusyId(key);
    try {
      const resp = await fetch('/api/local/skills/install', {
        method: 'POST',
        headers: localHeaders,
        body: JSON.stringify({
          agents: agents ?? [],
          all: false,
          access_key: accessKey.trim() || undefined,
        }),
      });
      const data = await resp.json();
      if (!resp.ok || !data.ok) {
        onNotify(data.error || '安装 Skill 失败', 'error');
        return;
      }
      if (data.status) setStatus(data.status as SkillStatusSnapshot);
      const count = Array.isArray(data.results) ? data.results.length : 0;
      onNotify(`已安装/更新 moralink-device + moralink-ops 双 Skill（共写入 ${count} 项）`);
    } catch (err) {
      onNotify(`安装失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setBusyId(null);
    }
  }

  async function handleUninstall(agents?: string[]) {
    if (!clientIsLocal || !localToken.trim()) return;
    const key = agents && agents.length === 1 ? `rm:${agents[0]}` : 'rm:all';
    setBusyId(key);
    try {
      const resp = await fetch('/api/local/skills/uninstall', {
        method: 'POST',
        headers: localHeaders,
        body: JSON.stringify({ agents: agents ?? [] }),
      });
      const data = await resp.json();
      if (!resp.ok || !data.ok) {
        onNotify(data.error || '卸载 Skill 失败', 'error');
        return;
      }
      if (data.status) setStatus(data.status as SkillStatusSnapshot);
      onNotify('已卸载 moralink Skill');
    } catch (err) {
      onNotify(`卸载失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setBusyId(null);
    }
  }

  async function handleSyncProfile() {
    if (!clientIsLocal || !localToken.trim()) return;
    if (!accessKey.trim()) {
      onNotify('当前缺少登录访问码，请先登录后再同步', 'error');
      return;
    }
    setBusyId('sync-profile');
    try {
      const resp = await fetch('/api/local/skills/sync-profile', {
        method: 'POST',
        headers: localHeaders,
        body: JSON.stringify({ access_key: accessKey.trim() }),
      });
      const data = await resp.json();
      if (!resp.ok || !data.ok) {
        onNotify(data.error || '同步本机 CLI 凭证失败', 'error');
        return;
      }
      if (data.status) setStatus(data.status as SkillStatusSnapshot);
      onNotify('已同步全局 profile.json，linkctl / astmora-node 在任意目录开箱即用');
    } catch (err) {
      onNotify(`同步失败: ${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setBusyId(null);
    }
  }

  async function handleInvokeTest() {
    if (!activeAsset || !selectedAction) return;
    if (!accessKey.trim()) {
      onNotify('请先登录后再测试设备动作', 'error');
      return;
    }
    let parsedParams: unknown = {};
    try {
      parsedParams = paramsText.trim() ? JSON.parse(paramsText) : {};
    } catch (err) {
      onNotify(`参数 JSON 格式错误: ${err instanceof Error ? err.message : String(err)}`, 'error');
      return;
    }
    setInvoking(true);
    setInvokeResult(null);
    try {
      const resp = await fetch(`/api/v1/assets/${encodeURIComponent(activeAsset.id)}/invoke`, {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${accessKey.trim()}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          action: selectedAction,
          params: parsedParams,
          timeout_ms: 25000,
          ai: aiMode,
        }),
      });
      const data = await resp.json();
      setInvokeResult({
        ok: Boolean(resp.ok && data.ok),
        durationMs: Number(data.duration_ms || 0),
        error: data.error || (!resp.ok ? `HTTP ${resp.status}` : null),
        result: data.result,
      });
    } catch (err) {
      setInvokeResult({
        ok: false,
        durationMs: 0,
        error: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setInvoking(false);
    }
  }

  const cliCommandPreview = useMemo(() => {
    if (!activeAsset || !selectedAction) return 'linkctl assets --pretty';
    const shQuote = (s: string) => `'${s.replace(/'/g, "'\\''")}'`;
    const compactParams = (() => {
      try {
        return JSON.stringify(JSON.parse(paramsText || '{}'));
      } catch {
        return paramsText.trim() || '{}';
      }
    })();
    const aiFlag = aiMode ? ' --ai' : '';
    const paramsPart = compactParams === '{}' ? '' : ` --params ${shQuote(compactParams)}`;
    return `linkctl invoke ${shQuote(activeAsset.name)} ${shQuote(selectedAction)}${paramsPart}${aiFlag} --pretty`;
  }, [activeAsset, selectedAction, paramsText, aiMode]);

  const resultImageUrl = useMemo(
    () => (invokeResult?.ok ? extractImageDataUrl(invokeResult.result) : null),
    [invokeResult],
  );

  const detectedCount = status?.targets.filter((t) => t.detected).length ?? 0;
  const installedCount = status?.targets.filter((t) => t.installed).length ?? 0;

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      {/* Page Header */}
      <div className="flex flex-wrap items-start justify-between gap-3 border-b border-border/70 pb-4">
        <div>
          <div className="flex items-center gap-2">
            <Bot className="h-[18px] w-[18px] text-primary" />
            <h1 className="text-base font-semibold tracking-tight">
              AI Skill 与设备控制中心（Skill + P2P CTL）
            </h1>
            {status && (
              <Badge variant="secondary" className="font-mono text-[10.5px]">
                v{status.version}
              </Badge>
            )}
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            每台装有 linkctl / astmora-node 的设备都可作为零信任控制中心；一键安装{' '}
            <code className="font-mono">moralink-device</code>（设备操控）+{' '}
            <code className="font-mono">moralink-ops</code>（服务器/数据库运维）双 Skill 到本机所有 AI Agent
          </p>
        </div>
        {clientIsLocal && (
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              disabled={loading}
              onClick={() => void fetchSkillStatus()}
            >
              <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
              刷新检测
            </Button>
            <Button
              type="button"
              size="sm"
              className="h-8 text-xs"
              disabled={busyId !== null}
              onClick={() => void handleInstall()}
            >
              {busyId === 'install:all' ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Download className="h-3.5 w-3.5" />
              )}
              一键安装到全部检测到的 Agent
            </Button>
          </div>
        )}
      </div>

      {/* Section 0: Skill SSH 3-Tier Human Review Switch */}
      <SshSkillReviewCard accessKey={accessKey} onNotify={onNotify} />

      {/* Section 1: Local Skill Installer & Global CLI Profile */}
      <Card className="border-border/80">
        <CardHeader className="pb-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <CardTitle className="flex items-center gap-2 text-sm">
                <Sparkles className="h-4 w-4 text-emerald-500" />
                <span>本机 AI Agent Skill 管理</span>
                {status && (
                  <Badge variant="outline" className="text-[10.5px]">
                    已检测 {detectedCount} · 已安装 {installedCount}
                  </Badge>
                )}
              </CardTitle>
              <CardDescription className="mt-0.5 text-xs">
                等价命令行：<code className="font-mono">linkctl skill install</code> 或{' '}
                <code className="font-mono">astmora-node skill install</code>
              </CardDescription>
            </div>
            {status && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-[11px]"
                onClick={() => setShowPreview((v) => !v)}
              >
                <FileText className="h-3 w-3" />
                {showPreview ? '收起 SKILL.md' : '预览 SKILL.md'}
              </Button>
            )}
          </div>
        </CardHeader>

        <CardContent className="space-y-4">
          {!clientIsLocal ? (
            <div className="space-y-2.5 rounded-lg border border-border/70 bg-muted/30 p-3.5 text-xs">
              <div className="font-medium text-foreground">
                当前为纯 Web 浏览器模式（未连接本机 node），可在任意已装设备终端直接执行：
              </div>
              <div className="flex items-center justify-between gap-2 rounded-md border bg-background px-3 py-2 font-mono text-[11px]">
                <span className="truncate">
                  linkctl auth --server {window.location.origin} --key &lt;你的访问码&gt; &amp;&amp;
                  linkctl skill install
                </span>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-6 shrink-0 px-2 text-[11px]"
                  onClick={() =>
                    void copyText(
                      'web-skill-cmd',
                      `linkctl auth --server ${window.location.origin} --key ${accessKey || '<YOUR_KEY>'} && linkctl skill install`,
                    )
                  }
                >
                  {copiedId === 'web-skill-cmd' ? (
                    <Check className="h-3 w-3 text-emerald-500" />
                  ) : (
                    <Copy className="h-3 w-3" />
                  )}
                  复制
                </Button>
              </div>
              <div className="text-[11px] text-muted-foreground">
                若在本机打开 <code className="font-mono">http://127.0.0.1:16889/</code>，可直接点击按钮可视化一键安装到本机全部 Agent。
              </div>
            </div>
          ) : (
            <>
              {/* Global CLI Readiness Banner */}
              <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border/70 bg-muted/25 px-3.5 py-2.5 text-xs">
                <div className="space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <KeyRound className="h-3.5 w-3.5 text-primary" />
                    <span className="font-medium">本机 CLI 全局凭证（P2P 免配置直连）</span>
                    <Badge
                      variant={status?.ctl_profile_ready ? 'success' : 'warning'}
                      className="text-[10px]"
                    >
                      {status?.ctl_profile_ready ? '已就绪' : '未同步'}
                    </Badge>
                  </div>
                  <div className="flex flex-wrap gap-x-3 gap-y-0.5 font-mono text-[10.5px] text-muted-foreground">
                    <span>linkctl: {status?.linkctl_cli_path || '未检测到（可用 astmora-node 替代）'}</span>
                    <span>node: {status?.astmora_node_path || '运行中'}</span>
                    {status?.ctl_profile_server && <span>server: {status.ctl_profile_server}</span>}
                  </div>
                </div>
                <Button
                  type="button"
                  size="sm"
                  variant={status?.ctl_profile_ready ? 'outline' : 'default'}
                  className="h-7 shrink-0 text-xs"
                  disabled={busyId !== null}
                  onClick={() => void handleSyncProfile()}
                >
                  {busyId === 'sync-profile' ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <ShieldCheck className="h-3 w-3" />
                  )}
                  {status?.ctl_profile_ready ? '重新同步凭证' : '一键同步登录凭证到本机 CLI'}
                </Button>
              </div>

              {/* Agent Targets Grid */}
              <div className="grid gap-2.5 sm:grid-cols-2">
                {(status?.targets ?? []).map((t) => (
                  <div
                    key={t.id}
                    className={cn(
                      'flex items-center justify-between gap-3 rounded-lg border px-3.5 py-2.5 text-xs transition-colors',
                      t.installed
                        ? 'border-emerald-500/35 bg-emerald-500/[0.04]'
                        : t.detected
                          ? 'border-border/80 bg-card'
                          : 'border-border/50 bg-muted/15 opacity-75',
                    )}
                  >
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="font-medium text-foreground">{t.label}</span>
                        {t.installed ? (
                          <Badge
                            variant={t.up_to_date ? 'success' : 'warning'}
                            className="text-[10px]"
                          >
                            {t.up_to_date ? '已安装最新' : '可更新'}
                          </Badge>
                        ) : t.detected ? (
                          <Badge variant="secondary" className="text-[10px]">
                            已检测到
                          </Badge>
                        ) : (
                          <Badge variant="outline" className="text-[10px]">
                            未安装该 Agent
                          </Badge>
                        )}
                      </div>
                      <div className="truncate font-mono text-[10px] text-muted-foreground" title={t.skill_file}>
                        {t.skill_file}
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      <Button
                        type="button"
                        size="sm"
                        variant={t.installed && t.up_to_date ? 'outline' : 'default'}
                        className="h-7 px-2.5 text-[11px]"
                        disabled={busyId !== null}
                        onClick={() => void handleInstall([t.id])}
                      >
                        {busyId === `install:${t.id}` ? (
                          <Loader2 className="h-3 w-3 animate-spin" />
                        ) : t.installed && t.up_to_date ? (
                          <CheckCircle2 className="h-3 w-3 text-emerald-500" />
                        ) : (
                          <Download className="h-3 w-3" />
                        )}
                        {t.installed ? (t.up_to_date ? '重装' : '更新') : '安装'}
                      </Button>
                      {t.installed && (
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="h-7 w-7 text-muted-foreground hover:text-destructive"
                          disabled={busyId !== null}
                          title="卸载该目录的 moralink Skill"
                          onClick={() => void handleUninstall([t.id])}
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </Button>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            </>
          )}

          {showPreview && status?.preview_md && (
            <div className="space-y-1.5 rounded-lg border bg-muted/30 p-3">
              <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                <span className="font-mono">
                  skills/&#123;moralink-device,moralink-ops&#125;/SKILL.md ({status.byte_len} bytes)
                </span>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-6 px-2 text-[11px]"
                  onClick={() => void copyText('skill-md', status.preview_md)}
                >
                  {copiedId === 'skill-md' ? (
                    <Check className="h-3 w-3 text-emerald-500" />
                  ) : (
                    <Copy className="h-3 w-3" />
                  )}
                  复制全文
                </Button>
              </div>
              <pre className="max-h-72 overflow-auto whitespace-pre-wrap rounded bg-background p-2.5 font-mono text-[11px] leading-relaxed">
                {status.preview_md}
              </pre>
            </div>
          )}
        </CardContent>
      </Card>

      {/* Section 2: Visual P2P Device Action Console (Matches `linkctl invoke`) */}
      <Card className="border-border/80">
        <CardHeader className="pb-3">
          <CardTitle className="flex items-center gap-2 text-sm">
            <Terminal className="h-4 w-4 text-sky-500" />
            <span>可视化设备动作调试台（实时同步等价 CLI 命令）</span>
          </CardTitle>
          <CardDescription className="text-xs">
            选择任意在线设备（Linux / Windows / Android）测试 AI Agent 可调用动作，直接查看返回 JSON /
            截图并一键复制等价 <code className="font-mono">linkctl</code> 命令
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-3.5">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <Label className="text-xs">目标设备</Label>
              <Select
                value={activeAsset?.id || ''}
                onChange={(e) => {
                  const next = controllableAssets.find((a) => a.id === e.target.value);
                  setSelectedAssetId(e.target.value);
                  if (next) {
                    const act =
                      next.actions.find((x) => x.name === selectedAction)?.name ||
                      next.actions.find((x) => x.name === 'node.status')?.name ||
                      next.actions[0]?.name ||
                      '';
                    setSelectedAction(act);
                    setParamsText(defaultParamsForAction(act));
                  }
                }}
                className="h-8 text-xs"
              >
                {controllableAssets.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.online ? '● ' : '○ '}
                    {a.alias || a.name} ({a.host_platform || a.kind} · {a.virtual_ip || a.id.slice(0, 10)})
                  </option>
                ))}
              </Select>
            </div>

            <div className="space-y-1">
              <Label className="text-xs">
                声明式动作（共 {activeAsset?.actions.length ?? 0} 项）
              </Label>
              <Select
                value={selectedAction}
                onChange={(e) => {
                  setSelectedAction(e.target.value);
                  setParamsText(defaultParamsForAction(e.target.value));
                }}
                className="h-8 font-mono text-xs"
              >
                {(activeAsset?.actions ?? []).map((act) => (
                  <option key={act.name} value={act.name}>
                    {act.name} — {act.description.slice(0, 42)}
                  </option>
                ))}
              </Select>
            </div>
          </div>

          <div className="space-y-1">
            <div className="flex items-center justify-between">
              <Label className="text-xs">参数 JSON (`--params`)</Label>
              <label className="flex cursor-pointer items-center gap-1.5 text-[11px] text-muted-foreground">
                <input
                  type="checkbox"
                  checked={aiMode}
                  onChange={(e) => setAiMode(e.target.checked)}
                  className="h-3.5 w-3.5 accent-primary"
                />
                <span>携带 `--ai` 护栏标记（验证目标机 AI 策略与虚拟屏隔离）</span>
              </label>
            </div>
            <textarea
              value={paramsText}
              onChange={(e) => setParamsText(e.target.value)}
              rows={3}
              className="w-full rounded-md border border-input bg-background px-3 py-2 font-mono text-xs outline-none focus:ring-1 focus:ring-ring"
            />
          </div>

          {/* Equivalent CLI Command Preview */}
          <div className="flex items-center justify-between gap-2 rounded-md border bg-muted/35 px-3 py-2 font-mono text-[11px]">
            <span className="truncate text-foreground/90">{cliCommandPreview}</span>
            <div className="flex shrink-0 items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 px-2 text-[11px]"
                onClick={() => void copyText('ctl-cmd', cliCommandPreview)}
              >
                {copiedId === 'ctl-cmd' ? (
                  <Check className="h-3 w-3 text-emerald-500" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                复制命令
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-7 px-3 text-[11px]"
                disabled={invoking || !activeAsset || !activeAsset.online}
                onClick={() => void handleInvokeTest()}
              >
                {invoking ? (
                  <Loader2 className="h-3 w-3 animate-spin" />
                ) : (
                  <Play className="h-3 w-3" />
                )}
                执行测试
              </Button>
            </div>
          </div>

          {/* Result Output */}
          {invokeResult && (
            <div
              className={cn(
                'space-y-2.5 rounded-lg border p-3 text-xs',
                invokeResult.ok
                  ? 'border-emerald-500/35 bg-emerald-500/[0.04]'
                  : 'border-destructive/40 bg-destructive/10',
              )}
            >
              <div className="flex items-center justify-between">
                <div className="flex items-center gap-2 font-medium">
                  <Badge variant={invokeResult.ok ? 'success' : 'destructive'} className="text-[10px]">
                    {invokeResult.ok ? '执行成功' : '执行失败'}
                  </Badge>
                  <span className="font-mono text-[11px] text-muted-foreground">
                    耗时 {invokeResult.durationMs} ms
                  </span>
                </div>
                {invokeResult.error && (
                  <span className="text-xs text-destructive">{invokeResult.error}</span>
                )}
              </div>
              {resultImageUrl && (
                <div className="overflow-hidden rounded-md border bg-black/40 p-1">
                  <img
                    src={resultImageUrl}
                    alt="设备截图返回结果"
                    className="max-h-72 w-full object-contain"
                  />
                </div>
              )}
              {invokeResult.result !== undefined && (
                <pre className="max-h-64 overflow-auto whitespace-pre-wrap rounded bg-background/90 p-2.5 font-mono text-[11px] leading-relaxed">
                  {JSON.stringify(
                    invokeResult.result,
                    (k, v) =>
                      typeof v === 'string' &&
                      v.length > 400 &&
                      (k.includes('base64') || k.includes('image') || v.startsWith('data:image/'))
                        ? `<image ${v.length} chars>`
                        : v,
                    2,
                  )}
                </pre>
              )}
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
