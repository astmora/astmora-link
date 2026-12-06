import * as React from 'react';
import {
  AlertTriangle,
  Bot,
  Check,
  Clock,
  Globe,
  KeyRound,
  Lock,
  Maximize2,
  Pencil,
  Plus,
  RefreshCw,
  Save,
  ScrollText,
  Shield,
  ShieldAlert,
  ShieldCheck,
  Trash2,
  Wifi,
  X,
} from 'lucide-react';
import {
  formatOpsError,
  getOpsSettings,
  listOpsGrants,
  listPendingApprovals,
  opsApi,
  resolveOpsApproval,
  revokeOpsGrant,
  testModelReviewer,
  updateAssetOpsConfig,
  updateOpsSettings,
  type ApprovalDecision,
  type ApprovalMode,
  type CustomHttpInjectionSpec,
  type CustomTypeFieldSpec,
  type ModelReviewerTestResponse,
  type OpsAssetRef,
  type OpsAuditRecord,
  type OpsPolicyRule,
  type PendingApprovalCard,
  type SessionGrantItem,
  type ShadowedRuleNotice,
  type StoredCustomType,
} from '../lib/opsApi';
import { isUserGroup, type AssetGroupSummary } from '../lib/groupsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';
import { SshSkillReviewCard } from './SshSkillReviewCard';

interface OpsPolicyAuditPanelProps {
  accessKey: string;
  assets: OpsAssetRef[];
  groups?: AssetGroupSummary[];
  pendingApprovals?: PendingApprovalCard[];
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

type PanelTab = 'policies' | 'approvals' | 'customTypes' | 'audit';

const BASE_DRIVER_OPTIONS = [
  { value: '', label: '全部驱动类型' },
  { value: 'ssh', label: 'SSH Shell' },
  { value: 'mysql', label: 'MySQL' },
  { value: 'postgres', label: 'PostgreSQL' },
  { value: 'sqlite', label: 'SQLite' },
  { value: 'redis', label: 'Redis' },
  { value: 'docker', label: 'Docker' },
  { value: 's3', label: 'S3 对象存储' },
  { value: 'elasticsearch', label: 'Elasticsearch' },
  { value: 'sftp', label: 'SFTP / cp' },
  { value: 'generic', label: 'Generic HTTP' },
  { value: 'node', label: 'Node' },
];

const QUICK_PATTERNS: Record<string, string[]> = {
  ssh: ['systemctl restart *', 'docker compose *', 'nginx -s reload'],
  mysql: ['INSERT *', 'UPDATE *', 'ALTER *'],
  postgres: ['INSERT *', 'UPDATE *'],
  sqlite: ['INSERT *', 'UPDATE *'],
  redis: ['SET *', 'DEL *', 'EXPIRE *'],
  docker: ['restart *', 'start *', 'stop *'],
  s3: ['rm my-bucket/*', 'put my-bucket/*', 'presign my-bucket/*'],
  elasticsearch: ['PUT /logs-*', 'POST /orders/_doc*', 'DELETE /my-index'],
  sftp: ['cp:write:/etc/myapp/*', 'cp:read:/var/log/*'],
  generic: ['POST /api/*', 'PUT /api/*', 'DELETE /api/*'],
};

function formatTs(ts: number): string {
  if (!ts) return '-';
  const d = new Date(ts > 1e12 ? ts : ts * 1000);
  return d.toLocaleString('zh-CN', { hour12: false });
}

function tryFormatDetail(raw?: string | null): string {
  if (!raw) return '-';
  try {
    const obj = JSON.parse(raw) as Record<string, unknown>;
    const parts: string[] = [];
    if (obj.driver) parts.push(`[${String(obj.driver)}]`);
    if (obj.assetName) parts.push(String(obj.assetName));
    if (obj.method && obj.url) parts.push(`${String(obj.method)} ${String(obj.url)}`);
    if (obj.command) parts.push(String(obj.command));
    if (obj.path) parts.push(String(obj.path));
    if (obj.slug) parts.push(`slug=${String(obj.slug)}`);
    if (obj.pattern) parts.push(`rule=${String(obj.pattern)}`);
    if (obj.statusCode) parts.push(`HTTP ${String(obj.statusCode)}`);
    if (obj.reason) parts.push(`原因: ${String(obj.reason)}`);
    if (parts.length > 0) return parts.join(' · ');
  } catch {
    // plain text fallback
  }
  return raw;
}

function approvalHistoryBadge(
  event: string,
  rawDetail?: string | null,
): { label: string; variant: 'success' | 'destructive' | 'warning' | 'secondary' | 'outline' } {
  let decision = '';
  try {
    const obj = rawDetail ? (JSON.parse(rawDetail) as Record<string, unknown>) : null;
    if (obj && typeof obj.decision === 'string') decision = obj.decision;
  } catch {
    // ignore
  }
  if (event === 'ops.exec.user_denied' || decision === 'user_denied') {
    return { label: '人工拒绝', variant: 'destructive' };
  }
  if (event === 'ops.exec.denied' || decision === 'deny' || decision === 'autopilot_deny') {
    return { label: '策略拦截', variant: 'destructive' };
  }
  if (event === 'ops.approval.grant_revoked') {
    return { label: '吊销免审', variant: 'outline' };
  }
  if (event === 'ops.approval.expired' || decision === 'approval_expired') {
    return { label: '审批超时', variant: 'outline' };
  }
  if (event === 'ops.approval.model_fallback' || decision === 'model_fallback_human') {
    return { label: '模型退回人工', variant: 'warning' };
  }
  if (event === 'ops.approval.model_allow') {
    return { label: '模型自动放行', variant: 'success' };
  }
  if (event === 'ops.approval.grant_hit' || decision === 'session_grant_allow') {
    return { label: '24h 免审命中', variant: 'success' };
  }
  if (decision === 'live_allow_24h' || decision === 'allow_24h') {
    return { label: '人工批准 · 24h免审', variant: 'success' };
  }
  if (
    event === 'ops.approval.approved' ||
    event === 'ops.approval.resolve' ||
    decision === 'live_allow_once' ||
    decision === 'allow_once'
  ) {
    return { label: '人工允许', variant: 'success' };
  }
  return { label: event, variant: 'secondary' };
}

export function OpsPolicyAuditPanel({
  accessKey,
  assets,
  groups = [],
  pendingApprovals,
  onNotify,
}: OpsPolicyAuditPanelProps) {
  const [tab, setTab] = React.useState<PanelTab>(() =>
    pendingApprovals && pendingApprovals.length > 0 ? 'approvals' : 'policies',
  );

  // Policy state
  const [policyAssetFilter, setPolicyAssetFilter] = React.useState('');
  const [policyTypeFilter, setPolicyTypeFilter] = React.useState('');
  const [rules, setRules] = React.useState<OpsPolicyRule[]>([]);
  const [shadowedAllows, setShadowedAllows] = React.useState<ShadowedRuleNotice[]>([]);
  const [loadingPolicies, setLoadingPolicies] = React.useState(false);

  // Create Policy Dialog
  const [createOpen, setCreateOpen] = React.useState(false);
  const [formScope, setFormScope] = React.useState<'asset' | 'group' | 'global'>('asset');
  const [formTarget, setFormTarget] = React.useState('');
  const [formKind, setFormKind] = React.useState('ssh');
  const [formEffect, setFormEffect] = React.useState<'allow' | 'deny'>('allow');
  const [formPattern, setFormPattern] = React.useState('');
  const [formNote, setFormNote] = React.useState('');
  const [savingRule, setSavingRule] = React.useState(false);

  // Audit state
  const [auditAssetFilter, setAuditAssetFilter] = React.useState('');
  const [auditEventFilter, setAuditEventFilter] = React.useState('');
  const [auditLimit, setAuditLimit] = React.useState(60);
  const [audits, setAudits] = React.useState<OpsAuditRecord[]>([]);
  const [loadingAudit, setLoadingAudit] = React.useState(false);
  const [expandedAudit, setExpandedAudit] = React.useState<OpsAuditRecord | null>(null);

  // Custom Types state
  const [customTypes, setCustomTypes] = React.useState<StoredCustomType[]>([]);
  const [loadingCustomTypes, setLoadingCustomTypes] = React.useState(false);
  const [ctDialogOpen, setCtDialogOpen] = React.useState(false);
  const [editingSlug, setEditingSlug] = React.useState<string | null>(null);
  const [ctSlug, setCtSlug] = React.useState('');
  const [ctName, setCtName] = React.useState('');
  const [ctDesc, setCtDesc] = React.useState('');
  const [ctBaseUrl, setCtBaseUrl] = React.useState('');
  const [ctDocs, setCtDocs] = React.useState('');
  const [ctFields, setCtFields] = React.useState<CustomTypeFieldSpec[]>([]);
  const [ctInjections, setCtInjections] = React.useState<CustomHttpInjectionSpec[]>([]);
  const [savingCt, setSavingCt] = React.useState(false);

  // Approval Mode, Live Queue, Global Reviewer & 24h Session Grants state
  const [selectedApprovalAssetId, setSelectedApprovalAssetId] = React.useState(
    () => assets[0]?.id || '',
  );
  const [approvalMode, setApprovalMode] = React.useState<ApprovalMode>('default');
  const [reviewerEndpoint, setReviewerEndpoint] = React.useState('');
  const [reviewerModel, setReviewerModel] = React.useState('');
  const [reviewerApiKey, setReviewerApiKey] = React.useState('');
  const [reviewerHasApiKey, setReviewerHasApiKey] = React.useState(false);
  const [clearReviewerApiKey, setClearReviewerApiKey] = React.useState(false);
  const [reviewerTimeoutSecs, setReviewerTimeoutSecs] = React.useState(15);
  const [loadingApprovalConfig, setLoadingApprovalConfig] = React.useState(false);
  const [savingApprovalConfig, setSavingApprovalConfig] = React.useState(false);
  const [testingAssetReviewer, setTestingAssetReviewer] = React.useState(false);
  const [assetReviewerTestResult, setAssetReviewerTestResult] =
    React.useState<ModelReviewerTestResponse | null>(null);

  const [globalEndpoint, setGlobalEndpoint] = React.useState('');
  const [globalModel, setGlobalModel] = React.useState('');
  const [globalApiKey, setGlobalApiKey] = React.useState('');
  const [globalHasApiKey, setGlobalHasApiKey] = React.useState(false);
  const [clearGlobalApiKey, setClearGlobalApiKey] = React.useState(false);
  const [globalTimeoutSecs, setGlobalTimeoutSecs] = React.useState(15);
  const [globalConfigured, setGlobalConfigured] = React.useState(false);
  const [savingGlobalReviewer, setSavingGlobalReviewer] = React.useState(false);
  const [testingGlobalReviewer, setTestingGlobalReviewer] = React.useState(false);
  const [globalTestResult, setGlobalTestResult] =
    React.useState<ModelReviewerTestResponse | null>(null);

  const [livePending, setLivePending] = React.useState<PendingApprovalCard[]>(
    () => pendingApprovals || [],
  );
  const [onlineApprovers, setOnlineApprovers] = React.useState<number>(0);
  const [loadingPending, setLoadingPending] = React.useState(false);
  const [inlineResolving, setInlineResolving] = React.useState<Record<string, ApprovalDecision | undefined>>({});
  const [nowSec, setNowSec] = React.useState(() => Math.floor(Date.now() / 1000));
  const [approvalHistory, setApprovalHistory] = React.useState<OpsAuditRecord[]>([]);
  const [loadingHistory, setLoadingHistory] = React.useState(false);

  const [grants, setGrants] = React.useState<SessionGrantItem[]>([]);
  const [loadingGrants, setLoadingGrants] = React.useState(false);

  const driverOptions = React.useMemo(() => {
    const customOpts = customTypes.map((ct) => ({
      value: ct.slug,
      label: `自定义: ${ct.name} (${ct.slug})`,
    }));
    return [...BASE_DRIVER_OPTIONS, ...customOpts];
  }, [customTypes]);

  const loadPolicies = React.useCallback(async () => {
    setLoadingPolicies(true);
    try {
      const res = await opsApi.listPolicies(accessKey, {
        asset: policyAssetFilter || undefined,
        type: policyTypeFilter || undefined,
      });
      setRules(res.rules);
      setShadowedAllows(res.shadowedAllows || []);
    } catch (err) {
      onNotify(`加载策略规则失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setLoadingPolicies(false);
    }
  }, [accessKey, policyAssetFilter, policyTypeFilter, onNotify]);

  const loadAudit = React.useCallback(async () => {
    setLoadingAudit(true);
    try {
      const rows = await opsApi.listAudit(accessKey, {
        assetId: auditAssetFilter || undefined,
        event: auditEventFilter.trim() || undefined,
        limit: auditLimit,
      });
      setAudits(rows);
    } catch (err) {
      onNotify(`加载审计日志失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setLoadingAudit(false);
    }
  }, [accessKey, auditAssetFilter, auditEventFilter, auditLimit, onNotify]);

  const loadCustomTypes = React.useCallback(async () => {
    setLoadingCustomTypes(true);
    try {
      const list = await opsApi.listCustomTypes(accessKey);
      setCustomTypes(list);
    } catch (err) {
      onNotify(`加载自定义类型失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setLoadingCustomTypes(false);
    }
  }, [accessKey, onNotify]);

  const loadGrants = React.useCallback(async () => {
    setLoadingGrants(true);
    try {
      const res = await listOpsGrants(accessKey);
      setGrants(res.grants || []);
    } catch (err) {
      onNotify(`加载 24 小时临时授权失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setLoadingGrants(false);
    }
  }, [accessKey, onNotify]);

  const loadPendingQueue = React.useCallback(async () => {
    setLoadingPending(true);
    try {
      const res = await listPendingApprovals(accessKey);
      setLivePending(res.pending || []);
      setOnlineApprovers(res.onlineApprovers || 0);
    } catch {
      // ignore if disconnected
    } finally {
      setLoadingPending(false);
    }
  }, [accessKey]);

  const loadAccountReviewer = React.useCallback(async () => {
    try {
      const settings = await getOpsSettings(accessKey);
      const rev = settings.defaultModelReviewer;
      setGlobalEndpoint(rev?.endpoint || '');
      setGlobalModel(rev?.model || '');
      setGlobalApiKey('');
      setGlobalHasApiKey(Boolean(rev?.hasApiKey));
      setClearGlobalApiKey(false);
      setGlobalTimeoutSecs(rev?.timeoutSecs || 15);
      setGlobalConfigured(Boolean(rev?.configured));
    } catch {
      // ignore on older server
    }
  }, [accessKey]);

  const loadApprovalHistory = React.useCallback(async () => {
    setLoadingHistory(true);
    try {
      const rows = await opsApi.listAudit(accessKey, {
        event: 'ops.',
        limit: 80,
      });
      const relevant = rows.filter(
        (r) =>
          r.event.startsWith('ops.approval.') ||
          r.event === 'ops.exec.user_denied' ||
          r.event === 'ops.exec.denied',
      );
      setApprovalHistory(relevant.slice(0, 30));
    } catch {
      // ignore
    } finally {
      setLoadingHistory(false);
    }
  }, [accessKey]);

  const loadAssetApprovalConfig = React.useCallback(
    async (assetId: string) => {
      if (!assetId) return;
      setLoadingApprovalConfig(true);
      setAssetReviewerTestResult(null);
      try {
        const cfg = await opsApi.getConfig(accessKey, assetId);
        setApprovalMode(cfg.approvalMode || 'default');
        setReviewerEndpoint(cfg.modelReviewer?.endpoint || '');
        setReviewerModel(cfg.modelReviewer?.model || '');
        setReviewerApiKey('');
        setReviewerHasApiKey(Boolean(cfg.modelReviewer?.hasApiKey));
        setClearReviewerApiKey(false);
        setReviewerTimeoutSecs(cfg.modelReviewer?.timeoutSecs || 15);
      } catch (err) {
        onNotify(`加载资产审批配置失败: ${formatOpsError(err)}`, 'error');
      } finally {
        setLoadingApprovalConfig(false);
      }
    },
    [accessKey, onNotify],
  );

  React.useEffect(() => {
    if (pendingApprovals) {
      setLivePending(pendingApprovals);
    }
  }, [pendingApprovals]);

  React.useEffect(() => {
    const onApprovalsUpdated = (ev: Event) => {
      const next = (ev as CustomEvent<{ pending?: PendingApprovalCard[] }>).detail?.pending;
      if (Array.isArray(next)) {
        setLivePending(next);
      }
    };
    window.addEventListener('moralink:ops-approvals-updated', onApprovalsUpdated);
    return () => window.removeEventListener('moralink:ops-approvals-updated', onApprovalsUpdated);
  }, []);

  React.useEffect(() => {
    if (livePending.length === 0) return;
    setNowSec(Math.floor(Date.now() / 1000));
    const timer = window.setInterval(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [livePending.length]);

  React.useEffect(() => {
    if (!selectedApprovalAssetId && assets.length > 0) {
      setSelectedApprovalAssetId(assets[0].id);
    }
  }, [assets, selectedApprovalAssetId]);

  React.useEffect(() => {
    void loadCustomTypes();
    void loadGrants();
    void loadAccountReviewer();
    void loadPendingQueue();
  }, [loadCustomTypes, loadGrants, loadAccountReviewer, loadPendingQueue]);

  React.useEffect(() => {
    if (tab === 'policies') void loadPolicies();
    else if (tab === 'audit') void loadAudit();
    else if (tab === 'approvals') {
      void loadGrants();
      void loadPendingQueue();
      void loadAccountReviewer();
      void loadApprovalHistory();
      if (selectedApprovalAssetId) void loadAssetApprovalConfig(selectedApprovalAssetId);
    } else void loadCustomTypes();
  }, [
    tab,
    loadPolicies,
    loadAudit,
    loadCustomTypes,
    loadGrants,
    loadPendingQueue,
    loadAccountReviewer,
    loadApprovalHistory,
    loadAssetApprovalConfig,
    selectedApprovalAssetId,
  ]);

  const handleSaveApprovalConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selectedApprovalAssetId) {
      onNotify('请先选择目标资产', 'error');
      return;
    }
    setSavingApprovalConfig(true);
    try {
      const saved = await updateAssetOpsConfig(accessKey, selectedApprovalAssetId, {
        approvalMode,
        modelReviewer: {
          endpoint: reviewerEndpoint.trim(),
          model: reviewerModel.trim(),
          apiKey: reviewerApiKey.trim() || undefined,
          clearApiKey: clearReviewerApiKey,
          timeoutSecs: Math.max(1, Math.min(120, Number(reviewerTimeoutSecs) || 15)),
        },
        clearModelReviewerApiKey: clearReviewerApiKey,
      });
      setApprovalMode(saved.approvalMode || 'default');
      setReviewerEndpoint(saved.modelReviewer?.endpoint || '');
      setReviewerModel(saved.modelReviewer?.model || '');
      setReviewerApiKey('');
      setReviewerHasApiKey(Boolean(saved.modelReviewer?.hasApiKey));
      setClearReviewerApiKey(false);
      setReviewerTimeoutSecs(saved.modelReviewer?.timeoutSecs || 15);
      onNotify('已保存资产审批模式与模型审核配置');
    } catch (err) {
      onNotify(`保存失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingApprovalConfig(false);
    }
  };

  const handleSaveGlobalReviewer = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingGlobalReviewer(true);
    try {
      const saved = await updateOpsSettings(accessKey, {
        defaultModelReviewer: {
          endpoint: globalEndpoint.trim(),
          model: globalModel.trim(),
          apiKey: globalApiKey.trim() || undefined,
          clearApiKey: clearGlobalApiKey,
          timeoutSecs: Math.max(1, Math.min(120, Number(globalTimeoutSecs) || 15)),
        },
        clearDefaultModelReviewerApiKey: clearGlobalApiKey,
      });
      const rev = saved.defaultModelReviewer;
      setGlobalEndpoint(rev?.endpoint || '');
      setGlobalModel(rev?.model || '');
      setGlobalApiKey('');
      setGlobalHasApiKey(Boolean(rev?.hasApiKey));
      setClearGlobalApiKey(false);
      setGlobalTimeoutSecs(rev?.timeoutSecs || 15);
      setGlobalConfigured(Boolean(rev?.configured));
      onNotify(
        rev?.configured
          ? '已保存全局默认模型审核器（未单独覆写的资产将自动继承）'
          : '已更新全局模型审核器设置',
      );
    } catch (err) {
      onNotify(`保存全局审核模型失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingGlobalReviewer(false);
    }
  };

  const handleTestReviewer = async (scope: 'account' | 'asset') => {
    const isGlobal = scope === 'account';
    if (isGlobal) {
      setTestingGlobalReviewer(true);
      setGlobalTestResult(null);
    } else {
      setTestingAssetReviewer(true);
      setAssetReviewerTestResult(null);
    }
    try {
      const res = await testModelReviewer(accessKey, {
        scope,
        assetId: !isGlobal ? selectedApprovalAssetId : undefined,
        endpoint: (isGlobal ? globalEndpoint : reviewerEndpoint).trim() || undefined,
        model: (isGlobal ? globalModel : reviewerModel).trim() || undefined,
        apiKey: (isGlobal ? globalApiKey : reviewerApiKey).trim() || undefined,
        timeoutSecs: Math.max(
          1,
          Math.min(120, Number(isGlobal ? globalTimeoutSecs : reviewerTimeoutSecs) || 15),
        ),
      });
      if (isGlobal) setGlobalTestResult(res);
      else setAssetReviewerTestResult(res);
      if (res.ok) {
        onNotify(`审核模型连通性正常 · verdict=${res.verdict} (${res.elapsedMs}ms)`);
      } else {
        onNotify(`审核模型不可用: ${res.reason}`, 'error');
      }
    } catch (err) {
      onNotify(`测试模型连通性失败: ${formatOpsError(err)}`, 'error');
    } finally {
      if (isGlobal) setTestingGlobalReviewer(false);
      else setTestingAssetReviewer(false);
    }
  };

  const handleInlineResolve = async (card: PendingApprovalCard, decision: ApprovalDecision) => {
    setInlineResolving((prev) => ({ ...prev, [card.id]: decision }));
    try {
      await resolveOpsApproval(accessKey, card.id, decision);
      setLivePending((prev) => prev.filter((p) => p.id !== card.id));
      window.dispatchEvent(
        new CustomEvent('moralink:ops-approval-resolved', { detail: { id: card.id } }),
      );
      if (decision === 'allow_once') {
        onNotify(`已放行本次操作 · ${card.assetName}`);
      } else if (decision === 'allow_24h') {
        onNotify(`已授予 24 小时临时免审 · ${card.assetName}`);
        void loadGrants();
      } else {
        onNotify(`已拒绝操作请求 · ${card.assetName}`);
      }
      void loadApprovalHistory();
    } catch (err) {
      onNotify(`审批提交失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setInlineResolving((prev) => {
        const next = { ...prev };
        delete next[card.id];
        return next;
      });
    }
  };

  const handleRevokeGrant = async (grant: SessionGrantItem) => {
    try {
      await revokeOpsGrant(accessKey, grant.id);
      setGrants((prev) => prev.filter((g) => g.id !== grant.id));
      onNotify(`已吊销 ${grant.assetName} 的 24 小时临时授权`);
    } catch (err) {
      onNotify(`吊销失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const openCreateCustomType = () => {
    setEditingSlug(null);
    setCtSlug('');
    setCtName('');
    setCtDesc('');
    setCtBaseUrl('');
    setCtDocs('');
    setCtFields([
      {
        name: 'api_token',
        label: 'API Token',
        secret: true,
        required: true,
        placeholder: '输入 Bearer Token',
      },
    ]);
    setCtInjections([
      {
        target: 'header',
        name: 'Authorization',
        template: 'Bearer {{ api_token }}',
      },
    ]);
    setCtDialogOpen(true);
  };

  const openEditCustomType = (ct: StoredCustomType) => {
    setEditingSlug(ct.slug);
    setCtSlug(ct.slug);
    setCtName(ct.name);
    setCtDesc(ct.description || '');
    setCtBaseUrl(ct.defaultBaseUrl || '');
    setCtDocs(ct.docsMarkdown || '');
    setCtFields(ct.fields.map((f) => ({ ...f })));
    setCtInjections(ct.injections.map((i) => ({ ...i })));
    setCtDialogOpen(true);
  };

  const handleSaveCustomType = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!ctName.trim() || (!editingSlug && !ctSlug.trim())) {
      onNotify('请填写类型 slug 和显示名称', 'error');
      return;
    }
    setSavingCt(true);
    try {
      const payload = {
        slug: editingSlug || ctSlug.trim().toLowerCase(),
        name: ctName.trim(),
        execMode: 'http',
        description: ctDesc.trim(),
        defaultBaseUrl: ctBaseUrl.trim(),
        fields: ctFields.filter((f) => f.name.trim()),
        injections: ctInjections.filter((i) => i.name.trim() && i.template.trim()),
        docsMarkdown: ctDocs,
      };
      if (editingSlug) {
        await opsApi.updateCustomType(accessKey, editingSlug, payload);
        onNotify(`已更新自定义类型 ${editingSlug}`);
      } else {
        await opsApi.createCustomType(accessKey, payload);
        onNotify(`已创建自定义类型 ${payload.slug}`);
      }
      setCtDialogOpen(false);
      await loadCustomTypes();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setSavingCt(false);
    }
  };

  const handleDeleteCustomType = async (ct: StoredCustomType) => {
    if (!window.confirm(`确认删除自定义类型 "${ct.name}" (${ct.slug})？`)) return;
    try {
      await opsApi.deleteCustomType(accessKey, ct.slug);
      onNotify(`已删除自定义类型 ${ct.slug}`);
      await loadCustomTypes();
    } catch (err) {
      onNotify(`删除失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const handleCreateRule = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!formPattern.trim()) return;
    if (formScope !== 'global' && !formTarget.trim()) {
      onNotify('请选择或填写目标资产 / 分组', 'error');
      return;
    }
    setSavingRule(true);
    try {
      await opsApi.createPolicy(accessKey, {
        scopeKind: formScope,
        target: formScope === 'global' ? '' : formTarget.trim(),
        type: formKind,
        effect: formEffect,
        pattern: formPattern.trim(),
        note: formNote.trim(),
        createdBy: 'web',
      });
      setCreateOpen(false);
      setFormPattern('');
      setFormNote('');
      onNotify('策略规则已写入并立即生效');
      await loadPolicies();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setSavingRule(false);
    }
  };

  const handleDeleteRule = async (rule: OpsPolicyRule) => {
    if (!window.confirm(`确认删除策略规则 "${rule.pattern}"？`)) return;
    try {
      await opsApi.deletePolicy(accessKey, rule.id);
      onNotify('已删除策略规则');
      await loadPolicies();
    } catch (err) {
      onNotify(`删除失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const quickPatternsForKind =
    QUICK_PATTERNS[formKind] || (customTypes.some((c) => c.slug === formKind) ? QUICK_PATTERNS.generic : undefined);

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-4">
        <div>
          <h1 className="flex items-center gap-2 text-base font-semibold tracking-tight">
            <Shield className="h-4 w-4 text-primary" />
            安全策略、自定义类型与审计中心
          </h1>
          <p className="mt-0.5 text-xs text-muted-foreground">
            管理分层 Allow/Deny 策略、自定义 HTTP 资产类型（宿主机模板凭据注入 + 多跳代理链）以及全链路审计流水
          </p>
        </div>

        <div className="flex items-center gap-2">
          <div className="flex items-center rounded-md bg-muted/60 p-0.5 text-xs">
            <button
              type="button"
              onClick={() => setTab('policies')}
              className={cn(
                'inline-flex items-center gap-1.5 rounded px-2.5 py-1 transition-colors',
                tab === 'policies'
                  ? 'bg-background font-medium text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              运维策略 ({rules.length})
            </button>
            <button
              type="button"
              onClick={() => setTab('approvals')}
              className={cn(
                'inline-flex items-center gap-1.5 rounded px-2.5 py-1 transition-colors',
                tab === 'approvals'
                  ? 'bg-background font-medium text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Bot className="h-3.5 w-3.5" />
              <span>审核中心</span>
              {livePending.length > 0 ? (
                <Badge variant="warning" className="px-1.5 py-0 font-mono text-[10px]">
                  待审 {livePending.length}
                </Badge>
              ) : (
                <span className="font-mono text-[10.5px] text-muted-foreground">
                  ({grants.length})
                </span>
              )}
            </button>
            <button
              type="button"
              onClick={() => setTab('customTypes')}
              className={cn(
                'inline-flex items-center gap-1.5 rounded px-2.5 py-1 transition-colors',
                tab === 'customTypes'
                  ? 'bg-background font-medium text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Globe className="h-3.5 w-3.5" />
              自定义类型 ({customTypes.length})
            </button>
            <button
              type="button"
              onClick={() => setTab('audit')}
              className={cn(
                'inline-flex items-center gap-1.5 rounded px-2.5 py-1 transition-colors',
                tab === 'audit'
                  ? 'bg-background font-medium text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <ScrollText className="h-3.5 w-3.5" />
              审计流水
            </button>
          </div>
          {tab === 'policies' && (
            <Button
              type="button"
              size="sm"
              className="h-7 text-xs"
              onClick={() => {
                setFormTarget(policyAssetFilter || assets[0]?.id || '');
                setCreateOpen(true);
              }}
            >
              <Plus className="h-3.5 w-3.5" />
              新增规则
            </Button>
          )}
          {tab === 'customTypes' && (
            <Button
              type="button"
              size="sm"
              className="h-7 text-xs"
              onClick={openCreateCustomType}
            >
              <Plus className="h-3.5 w-3.5" />
              新建类型
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            onClick={() => {
              if (tab === 'policies') void loadPolicies();
              else if (tab === 'approvals') {
                void loadGrants();
                void loadPendingQueue();
                void loadAccountReviewer();
                void loadApprovalHistory();
                if (selectedApprovalAssetId) void loadAssetApprovalConfig(selectedApprovalAssetId);
              } else if (tab === 'customTypes') void loadCustomTypes();
              else void loadAudit();
            }}
          >
            <RefreshCw
              className={cn(
                'h-3.5 w-3.5',
                (loadingPolicies ||
                  loadingAudit ||
                  loadingCustomTypes ||
                  loadingGrants ||
                  loadingApprovalConfig) &&
                  'animate-spin',
              )}
            />
            刷新
          </Button>
        </div>
      </div>

      {tab === 'policies' ? (
        <div className="space-y-3">
          {/* Filters */}
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={policyAssetFilter}
              onChange={(e) => setPolicyAssetFilter(e.target.value)}
              className="h-8 w-52 text-xs"
            >
              <option value="">全部作用域（全局 / 分组 / 资产）</option>
              {assets.map((a) => (
                <option key={a.id} value={a.id}>
                  资产生效视图：{a.name} ({a.kind})
                </option>
              ))}
            </Select>
            <Select
              value={policyTypeFilter}
              onChange={(e) => setPolicyTypeFilter(e.target.value)}
              className="h-8 w-48 text-xs"
            >
              {driverOptions.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </Select>
          </div>

          {shadowedAllows.length > 0 && (
            <div className="rounded-md border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-700 dark:text-amber-300">
              <div className="mb-1 flex items-center gap-1.5 font-semibold">
                <AlertTriangle className="h-3.5 w-3.5" />
                检测到 {shadowedAllows.length} 条 Allow 规则被更宽泛的 Deny 规则遮蔽（Deny 永远优先）
              </div>
              <ul className="list-disc space-y-0.5 pl-5 font-mono text-[11px]">
                {shadowedAllows.map((s) => (
                  <li key={s.allowRuleId}>
                    Allow `{s.allowPattern}` 被 {s.shadowedByScope} 的 Deny `{s.shadowedByPattern}` 遮蔽
                  </li>
                ))}
              </ul>
            </div>
          )}

          <div className="overflow-x-auto rounded-md border bg-card">
            <table className="w-full text-left text-xs">
              <thead className="border-b bg-muted/40 text-muted-foreground">
                <tr>
                  <th className="px-3 py-2 font-medium">效果</th>
                  <th className="px-3 py-2 font-medium">作用域</th>
                  <th className="px-3 py-2 font-medium">驱动类型</th>
                  <th className="px-3 py-2 font-medium">匹配 Pattern</th>
                  <th className="px-3 py-2 font-medium">备注 / 来源</th>
                  <th className="px-3 py-2 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y">
                {rules.length === 0 ? (
                  <tr>
                    <td colSpan={6} className="py-10 text-center text-muted-foreground">
                      {loadingPolicies
                        ? '正在加载策略规则…'
                        : '暂无自定义策略规则（默认内置只读白名单 + 灾难命令硬护栏已生效）'}
                    </td>
                  </tr>
                ) : (
                  rules.map((r) => (
                    <tr key={r.id} className="hover:bg-muted/20">
                      <td className="px-3 py-2">
                        <Badge
                          variant={r.effect === 'deny' ? 'destructive' : 'success'}
                          className="gap-1 font-mono text-[10px] uppercase"
                        >
                          {r.effect === 'deny' ? (
                            <ShieldAlert className="h-2.5 w-2.5" />
                          ) : (
                            <ShieldCheck className="h-2.5 w-2.5" />
                          )}
                          {r.effect}
                        </Badge>
                      </td>
                      <td className="px-3 py-2">
                        <span className="font-mono text-[11px]">{r.scopeName}</span>
                        <span className="ml-1.5 text-[10px] text-muted-foreground">({r.scopeKind})</span>
                      </td>
                      <td className="px-3 py-2 font-mono text-[11px]">
                        {r.resourceKind || 'any'}
                      </td>
                      <td className="px-3 py-2 font-mono text-[11px] font-medium text-foreground">
                        {r.pattern}
                      </td>
                      <td className="px-3 py-2 text-[11px] text-muted-foreground">
                        {r.note || '-'} · by {r.createdBy || 'cli'} · {formatTs(r.createdAt)}
                      </td>
                      <td className="px-3 py-2 text-right">
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="h-6 w-6"
                          title="删除规则"
                          onClick={() => void handleDeleteRule(r)}
                        >
                          <Trash2 className="h-3 w-3 text-destructive" />
                        </Button>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </div>
      ) : tab === 'approvals' ? (
        /* Approval Center: Live Pending Queue + Global Review Switch + Global/Per-Asset Model Reviewer + 24h Grants + Decision History */
        <div className="space-y-5">
          {/* 1. Embedded Live Pending Approval Queue */}
          <div className="rounded-lg border bg-card p-4 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2 border-b pb-3">
              <div className="flex flex-wrap items-center gap-2">
                <ShieldAlert
                  className={cn(
                    'h-4 w-4 shrink-0',
                    livePending.length > 0 ? 'text-amber-500' : 'text-primary',
                  )}
                />
                <h2 className="text-sm font-semibold text-foreground">实时待审核队列</h2>
                <Badge variant={livePending.length > 0 ? 'warning' : 'secondary'} className="font-mono text-[10px]">
                  {livePending.length > 0 ? `${livePending.length} 条待处理` : '暂无待审核'}
                </Badge>
                <Badge variant="outline" className="gap-1 text-[10px] text-muted-foreground">
                  <Wifi className="h-2.5 w-2.5 text-emerald-500" />
                  当前在线审批端：{onlineApprovers} 台
                </Badge>
              </div>
              <div className="flex items-center gap-1.5">
                {livePending.length > 0 && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 gap-1 text-[11px]"
                    onClick={() => window.dispatchEvent(new Event('moralink:open-approval-overlay'))}
                  >
                    <Maximize2 className="h-3 w-3" />
                    弹出大窗审核
                  </Button>
                )}
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-7 gap-1 text-[11px]"
                  disabled={loadingPending}
                  onClick={() => void loadPendingQueue()}
                >
                  <RefreshCw className={cn('h-3 w-3', loadingPending && 'animate-spin')} />
                  同步队列
                </Button>
              </div>
            </div>

            {livePending.length === 0 ? (
              <div className="py-6 text-center text-[11.5px] text-muted-foreground">
                当前没有挂起中的 AI 运维或文件传输请求。当触发风险规则、全审核模式或模型转人工时，请求将实时推送到此处及所有在线客户端。
              </div>
            ) : (
              <div className="mt-3 space-y-2.5">
                {livePending.map((card) => {
                  const remaining = Math.max(0, card.expiresAt - nowSec);
                  const lv = (card.riskLevel || 'medium').toLowerCase();
                  const isHigh = lv === 'high' || lv === 'critical';
                  const hide24h = Boolean(card.unauthorizable || card.disable24hGrant);
                  const cardBusy = Boolean(inlineResolving[card.id]);
                  return (
                    <div
                      key={card.id}
                      className={cn(
                        'space-y-2 rounded-lg border p-3',
                        isHigh
                          ? 'border-destructive/40 bg-destructive/[0.04]'
                          : 'border-amber-500/40 bg-amber-500/[0.04]',
                      )}
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="font-semibold text-foreground">{card.assetName}</span>
                          <Badge variant="secondary" className="font-mono text-[10px] uppercase">
                            {card.driverKind}
                          </Badge>
                          <Badge variant={isHigh ? 'destructive' : lv === 'low' ? 'outline' : 'warning'} className="text-[10px]">
                            {lv === 'critical' ? '极高危' : lv === 'high' ? '高风险' : lv === 'low' ? '低风险' : '中风险'}
                          </Badge>
                          {card.reviewMode === 'all' && (
                            <Badge variant="destructive" className="text-[10px]">全审核</Badge>
                          )}
                          {card.agentRiskFlagged && (
                            <Badge variant="warning" className="text-[10px]">AI 风险提示</Badge>
                          )}
                          {card.waitersCount > 1 && (
                            <Badge variant="outline" className="font-mono text-[10px]">×{card.waitersCount}</Badge>
                          )}
                        </div>
                        <span className="inline-flex items-center gap-1 font-mono text-[11px] font-semibold text-amber-600 dark:text-amber-400">
                          <Clock className="h-3 w-3" />
                          {remaining}s
                        </span>
                      </div>
                      {(card.commandSummary || card.riskDetail || card.reason) && (
                        <div className="space-y-0.5 text-[11.5px] text-muted-foreground">
                          {card.commandSummary && (
                            <div className="font-medium text-foreground">{card.commandSummary}</div>
                          )}
                          <div>{card.riskDetail || card.reason}</div>
                        </div>
                      )}
                      <pre className="max-h-24 overflow-auto whitespace-pre-wrap break-all rounded border bg-background/80 px-2.5 py-1.5 font-mono text-[11px] text-foreground">
                        {card.commandPreview}
                      </pre>
                      <div className="flex flex-wrap items-center justify-end gap-1.5">
                        <Button
                          type="button"
                          size="sm"
                          variant="destructive"
                          className="h-7 gap-1 px-2.5 text-[11px]"
                          disabled={cardBusy}
                          onClick={() => void handleInlineResolve(card, 'deny')}
                        >
                          <X className="h-3 w-3" />
                          拒绝
                        </Button>
                        {!hide24h && (
                          <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            className="h-7 gap-1 px-2.5 text-[11px]"
                            disabled={cardBusy}
                            onClick={() => void handleInlineResolve(card, 'allow_24h')}
                          >
                            <Clock className="h-3 w-3" />
                            24h 免审
                          </Button>
                        )}
                        <Button
                          type="button"
                          size="sm"
                          className="h-7 gap-1 px-3 text-[11px]"
                          disabled={cardBusy}
                          onClick={() => void handleInlineResolve(card, 'allow_once')}
                        >
                          <Check className="h-3 w-3" />
                          允许本次
                        </Button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          {/* 2. Account-level All-Driver Skill 3-Tier Human Review Switch */}
          <SshSkillReviewCard accessKey={accessKey} onNotify={onNotify} />

          {/* 3. Account-level Global Default Model Reviewer */}
          <form onSubmit={handleSaveGlobalReviewer} className="space-y-3 rounded-lg border bg-card p-4 text-xs">
            <div className="flex flex-wrap items-start justify-between gap-2 border-b pb-3">
              <div>
                <h2 className="flex items-center gap-1.5 text-sm font-semibold text-foreground">
                  <Bot className="h-4 w-4 text-primary" />
                  全局默认模型审核器（账号级 Fallback）
                </h2>
                <p className="mt-0.5 text-[11px] text-muted-foreground">
                  当任意资产开启 <code className="font-mono text-foreground">Assisted</code> 或{' '}
                  <code className="font-mono text-foreground">Autopilot</code> 且未单独配置模型审核器时，将自动继承此全局配置；仍可通过下文为单个资产单独覆写。
                </p>
              </div>
              {globalHasApiKey && !clearGlobalApiKey && (
                <Badge variant="secondary" className="gap-1 font-mono text-[10px]">
                  <KeyRound className="h-2.5 w-2.5 text-amber-500" />
                  已保存全局 Key
                </Badge>
              )}
            </div>

            <div className="grid gap-3 md:grid-cols-2">
              <div className="space-y-1">
                <Label className="text-xs">Chat Completions Endpoint</Label>
                <Input
                  value={globalEndpoint}
                  onChange={(e) => setGlobalEndpoint(e.target.value)}
                  placeholder="https://api.openai.com/v1/chat/completions"
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">默认审核模型名称 (Model)</Label>
                <Input
                  value={globalModel}
                  onChange={(e) => setGlobalModel(e.target.value)}
                  placeholder="如 gpt-4o-mini / deepseek-chat"
                  className="h-8 font-mono text-xs"
                />
              </div>
            </div>

            <div className="grid gap-3 md:grid-cols-3">
              <div className="space-y-1 md:col-span-2">
                <Label className="text-xs">API Key（可选，留空保持已保存密钥不变）</Label>
                <Input
                  type="password"
                  value={globalApiKey}
                  onChange={(e) => {
                    setGlobalApiKey(e.target.value);
                    if (e.target.value) setClearGlobalApiKey(false);
                  }}
                  placeholder={globalHasApiKey ? '••••••••（已配置，输入新密钥可覆盖）' : 'sk-...'}
                  className="h-8 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">超时时间（秒，1-120）</Label>
                <Input
                  type="number"
                  min={1}
                  max={120}
                  value={globalTimeoutSecs}
                  onChange={(e) => setGlobalTimeoutSecs(Number(e.target.value))}
                  className="h-8 font-mono text-xs"
                />
              </div>
            </div>

            {globalHasApiKey && (
              <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-muted-foreground">
                <input
                  type="checkbox"
                  checked={clearGlobalApiKey}
                  onChange={(e) => setClearGlobalApiKey(e.target.checked)}
                />
                保存时清除已存储的全局审核模型 API Key
              </label>
            )}

            {globalTestResult && (
              <div
                className={cn(
                  'rounded-md border px-3 py-2 text-[11.5px]',
                  globalTestResult.ok
                    ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-300'
                    : 'border-destructive/40 bg-destructive/10 text-destructive',
                )}
              >
                <span className="font-semibold">
                  {globalTestResult.ok ? '连通性测试通过' : '连通性测试失败'}
                </span>{' '}
                · verdict=<code className="font-mono">{globalTestResult.verdict}</code> ·{' '}
                {globalTestResult.reason} ({globalTestResult.elapsedMs}ms)
              </div>
            )}

            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 gap-1.5 text-xs"
                disabled={testingGlobalReviewer || savingGlobalReviewer}
                onClick={() => void handleTestReviewer('account')}
              >
                <Wifi className="h-3.5 w-3.5" />
                {testingGlobalReviewer ? '测试中…' : '测试连通性'}
              </Button>
              <Button
                type="submit"
                size="sm"
                className="h-8 gap-1.5 text-xs"
                disabled={savingGlobalReviewer || testingGlobalReviewer}
              >
                <Save className="h-3.5 w-3.5" />
                {savingGlobalReviewer ? '正在保存…' : '保存全局审核模型'}
              </Button>
            </div>
          </form>

          {/* 4. Asset-level Approval Mode & Per-Asset Model Reviewer Override */}
          <div className="rounded-lg border bg-card p-4 text-xs">
            <div className="flex flex-wrap items-start justify-between gap-3 border-b pb-3">
              <div>
                <h2 className="flex items-center gap-1.5 text-sm font-semibold text-foreground">
                  <ShieldCheck className="h-4 w-4 text-primary" />
                  资产级审批模式与独立模型覆写（Phase 3.3）
                </h2>
                <p className="mt-0.5 text-[11px] text-muted-foreground">
                  仅作用于规则阶段落入 <code className="font-mono text-foreground">NeedConfirm</code> 的操作，绝不绕过硬护栏或显式 Deny 规则；送审前自动执行反混淆前置拦截与结构保留凭据脱敏。
                </p>
              </div>
              <Badge variant="outline" className="gap-1 text-[10.5px]">
                <Lock className="h-3 w-3 text-amber-500" />
                仅限主控台人工修改（CLI/AI 变更返回 403）
              </Badge>
            </div>

            {assets.length === 0 ? (
              <div className="py-8 text-center text-muted-foreground">
                暂无可配置资产，请先在资产台账中新增服务器或数据库资产。
              </div>
            ) : (
              <form onSubmit={handleSaveApprovalConfig} className="mt-4 space-y-4">
                <div className="flex flex-wrap items-center gap-3">
                  <div className="space-y-1">
                    <Label className="text-xs">选择目标资产</Label>
                    <Select
                      value={selectedApprovalAssetId}
                      onChange={(e) => setSelectedApprovalAssetId(e.target.value)}
                      className="h-8 w-64 text-xs"
                    >
                      {assets.map((a) => (
                        <option key={a.id} value={a.id}>
                          {a.name} ({a.kind})
                        </option>
                      ))}
                    </Select>
                  </div>
                  {loadingApprovalConfig && (
                    <span className="mt-5 text-[11px] text-muted-foreground">
                      正在加载资产审批配置…
                    </span>
                  )}
                </div>

                {/* 3 Mode Cards */}
                <div className="grid gap-2.5 md:grid-cols-3">
                  {(
                    [
                      {
                        value: 'default' as ApprovalMode,
                        title: 'Default · 人工审批',
                        desc: '始终由人类在交互终端或在线主控台卡片确认；无在线主控台时立即返回 NEEDS AUTHORIZATION。',
                      },
                      {
                        value: 'assisted' as ApprovalMode,
                        title: 'Assisted · 模型辅助 + 人工兜底',
                        desc: '审核模型返回 approve 时自动放行；检测到混淆、模型拒绝或接口异常时自动退回人工确认。',
                      },
                      {
                        value: 'autopilot' as ApprovalMode,
                        title: 'Autopilot · 无人值守 (Fail-Closed)',
                        desc: '仅审核模型明确放行时执行；混淆、拒绝或接口故障立即硬拦截 POLICY_BLOCKED，永不挂起。',
                      },
                    ] as const
                  ).map((item) => {
                    const active = approvalMode === item.value;
                    return (
                      <button
                        key={item.value}
                        type="button"
                        onClick={() => setApprovalMode(item.value)}
                        className={cn(
                          'flex flex-col items-start rounded-md border p-3 text-left transition-colors',
                          active
                            ? 'border-primary bg-primary/5 ring-1 ring-primary/30'
                            : 'border-border bg-background hover:bg-muted/30',
                        )}
                      >
                        <div className="flex w-full items-center justify-between gap-2">
                          <span className="font-semibold text-foreground">{item.title}</span>
                          {active && (
                            <Badge variant="success" className="text-[10px]">
                              当前模式
                            </Badge>
                          )}
                        </div>
                        <p className="mt-1 text-[11px] leading-relaxed text-muted-foreground">
                          {item.desc}
                        </p>
                      </button>
                    );
                  })}
                </div>

                {/* OpenAI-Compatible Model Reviewer Config (Per-Asset Override) */}
                {approvalMode !== 'default' && !reviewerEndpoint.trim() && !reviewerModel.trim() && (
                  <div
                    className={cn(
                      'rounded-md border px-3 py-2 text-[11.5px]',
                      globalConfigured
                        ? 'border-primary/35 bg-primary/[0.06] text-foreground'
                        : 'border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-300',
                    )}
                  >
                    {globalConfigured ? (
                      <>
                        当前资产未填写独立模型审核器，将<strong>自动继承全局默认审核模型</strong>（
                        <code className="font-mono">{globalModel}</code>）。如需独立覆写，可在下方填写。
                      </>
                    ) : (
                      <>
                        当前资产未配置模型审核器且尚未设置全局默认审核模型，请在上方配置全局审核模型或在下方填写本资产专属审核模型。
                      </>
                    )}
                  </div>
                )}

                <div className="space-y-3 rounded-md border bg-muted/20 p-3.5">
                  <div className="flex items-center justify-between">
                    <span className="font-medium text-foreground">
                      按资产覆写模型审核器（可选，留空继承全局配置）
                    </span>
                    {reviewerHasApiKey && !clearReviewerApiKey && (
                      <Badge variant="secondary" className="gap-1 font-mono text-[10px]">
                        <KeyRound className="h-2.5 w-2.5 text-amber-500" />
                        已保存 API Key（绝不明文回显）
                      </Badge>
                    )}
                  </div>

                  <div className="grid gap-3 md:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">Chat Completions Endpoint</Label>
                      <Input
                        value={reviewerEndpoint}
                        onChange={(e) => setReviewerEndpoint(e.target.value)}
                        placeholder="https://api.openai.com/v1/chat/completions"
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">审核模型名称 (Model)</Label>
                      <Input
                        value={reviewerModel}
                        onChange={(e) => setReviewerModel(e.target.value)}
                        placeholder="如 gpt-4o-mini / deepseek-chat"
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                  </div>

                  <div className="grid gap-3 md:grid-cols-3">
                    <div className="space-y-1 md:col-span-2">
                      <Label className="text-xs">API Key（可选，留空保持已保存密钥不变）</Label>
                      <Input
                        type="password"
                        value={reviewerApiKey}
                        onChange={(e) => {
                          setReviewerApiKey(e.target.value);
                          if (e.target.value) setClearReviewerApiKey(false);
                        }}
                        placeholder={
                          reviewerHasApiKey ? '••••••••（已配置，输入新密钥可覆盖）' : 'sk-...'
                        }
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">超时时间（秒，1-120）</Label>
                      <Input
                        type="number"
                        min={1}
                        max={120}
                        value={reviewerTimeoutSecs}
                        onChange={(e) => setReviewerTimeoutSecs(Number(e.target.value))}
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                  </div>

                  {reviewerHasApiKey && (
                    <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-muted-foreground">
                      <input
                        type="checkbox"
                        checked={clearReviewerApiKey}
                        onChange={(e) => setClearReviewerApiKey(e.target.checked)}
                      />
                      保存时清除已存储的审核模型 API Key
                    </label>
                  )}
                </div>

                {assetReviewerTestResult && (
                  <div
                    className={cn(
                      'rounded-md border px-3 py-2 text-[11.5px]',
                      assetReviewerTestResult.ok
                        ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-300'
                        : 'border-destructive/40 bg-destructive/10 text-destructive',
                    )}
                  >
                    <span className="font-semibold">
                      {assetReviewerTestResult.ok ? '资产审核模型连通性测试通过' : '资产审核模型不可用'}
                    </span>{' '}
                    · verdict=<code className="font-mono">{assetReviewerTestResult.verdict}</code> ·{' '}
                    {assetReviewerTestResult.reason} ({assetReviewerTestResult.elapsedMs}ms)
                  </div>
                )}

                <div className="flex flex-wrap items-center justify-end gap-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-8 gap-1.5 text-xs"
                    disabled={testingAssetReviewer || savingApprovalConfig || loadingApprovalConfig}
                    onClick={() => void handleTestReviewer('asset')}
                  >
                    <Wifi className="h-3.5 w-3.5" />
                    {testingAssetReviewer ? '测试中…' : '测试模型连通性'}
                  </Button>
                  <Button
                    type="submit"
                    size="sm"
                    className="h-8 gap-1.5 text-xs"
                    disabled={savingApprovalConfig || loadingApprovalConfig}
                  >
                    <Save className="h-3.5 w-3.5" />
                    {savingApprovalConfig ? '正在保存…' : '保存审批配置'}
                  </Button>
                </div>
              </form>
            )}
          </div>

          {/* Active 24h Session Grants Table */}
          <div className="space-y-2.5">
            <div className="flex items-center justify-between">
              <div>
                <h2 className="flex items-center gap-1.5 text-sm font-semibold text-foreground">
                  <Clock className="h-4 w-4 text-primary" />
                  活跃 24 小时临时授权（Session Grants）
                </h2>
                <p className="text-[11px] text-muted-foreground">
                  在实时审批卡片中点击「24 小时内免审」后自动生成，按账号与资产隔离，到期自动失效，也可随时一键吊销。
                </p>
              </div>
              <Badge variant="secondary" className="font-mono text-[11px]">
                共 {grants.length} 条生效中
              </Badge>
            </div>

            <div className="overflow-x-auto rounded-md border bg-card">
              <table className="w-full text-left text-xs">
                <thead className="border-b bg-muted/40 text-muted-foreground">
                  <tr>
                    <th className="px-3 py-2 font-medium">目标资产</th>
                    <th className="px-3 py-2 font-medium">驱动</th>
                    <th className="px-3 py-2 font-medium">已授权操作主体</th>
                    <th className="px-3 py-2 font-medium">授权来源</th>
                    <th className="px-3 py-2 font-medium">到期时间</th>
                    <th className="px-3 py-2 text-right font-medium">操作</th>
                  </tr>
                </thead>
                <tbody className="divide-y">
                  {grants.length === 0 ? (
                    <tr>
                      <td colSpan={6} className="py-10 text-center text-muted-foreground">
                        {loadingGrants
                          ? '正在加载临时授权列表…'
                          : '当前没有活跃的 24 小时临时授权'}
                      </td>
                    </tr>
                  ) : (
                    grants.map((g) => {
                      const remainMins = Math.max(
                        0,
                        Math.floor((g.expiresAt - Date.now() / 1000) / 60),
                      );
                      const remainLabel =
                        remainMins >= 60
                          ? `剩余 ${Math.floor(remainMins / 60)}h ${remainMins % 60}m`
                          : `剩余 ${remainMins}m`;
                      return (
                        <tr key={g.id} className="hover:bg-muted/20">
                          <td className="px-3 py-2 font-medium text-foreground">{g.assetName}</td>
                          <td className="px-3 py-2">
                            <Badge variant="secondary" className="font-mono text-[10px] uppercase">
                              {g.driverKind}
                            </Badge>
                          </td>
                          <td className="max-w-md truncate px-3 py-2 font-mono text-[11px] text-foreground">
                            {g.subject}
                          </td>
                          <td className="px-3 py-2 text-[11px] text-muted-foreground">
                            {g.grantedBy}
                          </td>
                          <td className="whitespace-nowrap px-3 py-2 font-mono text-[11px] text-muted-foreground">
                            {formatTs(g.expiresAt)}{' '}
                            <span className="text-[10px] text-primary">({remainLabel})</span>
                          </td>
                          <td className="px-3 py-2 text-right">
                            <Button
                              type="button"
                              size="sm"
                              variant="outline"
                              className="h-6 gap-1 px-2 text-[11px] text-destructive hover:bg-destructive/10 hover:text-destructive"
                              onClick={() => void handleRevokeGrant(g)}
                            >
                              <Trash2 className="h-3 w-3" />
                              吊销
                            </Button>
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </div>

          {/* 6. Recent Approval Decision History */}
          <div className="space-y-2.5">
            <div className="flex items-center justify-between">
              <div>
                <h2 className="flex items-center gap-1.5 text-sm font-semibold text-foreground">
                  <ScrollText className="h-4 w-4 text-primary" />
                  近期审批决策历史
                </h2>
                <p className="text-[11px] text-muted-foreground">
                  汇集近期人工允许 / 拒绝、24 小时免审命中、模型审核放行/拦截与策略阻断记录（点击行可查看详情）。
                </p>
              </div>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-[11px]"
                onClick={() => {
                  setAuditEventFilter('ops.approval.');
                  setTab('audit');
                }}
              >
                在审计流水中查看全部
              </Button>
            </div>

            <div className="overflow-x-auto rounded-md border bg-card">
              <table className="w-full text-left text-xs">
                <thead className="border-b bg-muted/40 text-muted-foreground">
                  <tr>
                    <th className="px-3 py-2 font-medium">时间</th>
                    <th className="px-3 py-2 font-medium">审批结论</th>
                    <th className="px-3 py-2 font-medium">目标资产</th>
                    <th className="px-3 py-2 font-medium">操作与说明</th>
                  </tr>
                </thead>
                <tbody className="divide-y">
                  {approvalHistory.length === 0 ? (
                    <tr>
                      <td colSpan={4} className="py-8 text-center text-muted-foreground">
                        {loadingHistory ? '正在加载近期审批历史…' : '暂无近期审批决策记录'}
                      </td>
                    </tr>
                  ) : (
                    approvalHistory.map((row) => {
                      const badge = approvalHistoryBadge(row.event, row.detail);
                      return (
                        <tr
                          key={row.id}
                          className="cursor-pointer hover:bg-muted/25"
                          onClick={() => setExpandedAudit(row)}
                        >
                          <td className="whitespace-nowrap px-3 py-2 font-mono text-[11px] text-muted-foreground">
                            {formatTs(row.ts)}
                          </td>
                          <td className="px-3 py-2">
                            <Badge variant={badge.variant} className="text-[10.5px]">
                              {badge.label}
                            </Badge>
                          </td>
                          <td className="px-3 py-2 font-mono text-[11px]">
                            {assets.find((a) => a.id === row.asset_id)?.name || row.asset_id || '-'}
                          </td>
                          <td className="max-w-lg truncate px-3 py-2 text-[11.5px] text-muted-foreground">
                            {tryFormatDetail(row.detail)}
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      ) : tab === 'customTypes' ? (
        /* Custom HTTP Asset Types Tab */
        <div className="space-y-3">
          <div className="rounded-md border bg-muted/30 p-3 text-xs text-muted-foreground">
            自定义 HTTP 类型通过宿主机 <code className="font-mono text-foreground">authtmpl</code> 引擎注入 Header / Query（支持{' '}
            <code className="font-mono text-foreground">{'{{ field }}'}</code>、
            <code className="font-mono text-foreground">{'{{ cred.password | base64 }}'}</code>、
            <code className="font-mono text-foreground">{'{{ field | hmac_sha256:key }}'}</code>、
            <code className="font-mono text-foreground">{'{{ now.unix }}'}</code>），密钥明文永不暴露给 AI 或审计日志；自动复用资产的有序代理链（PeerLink / SSH / SOCKS5）。
          </div>

          {customTypes.length === 0 ? (
            <div className="rounded-md border bg-card py-12 text-center text-xs text-muted-foreground">
              {loadingCustomTypes
                ? '正在加载自定义类型…'
                : '尚未注册自定义 HTTP 运维类型，点击右上角「新建类型」即可扩展（如 Grafana / Prometheus / Portainer / 私有 REST API）'}
            </div>
          ) : (
            <div className="grid gap-3 md:grid-cols-2">
              {customTypes.map((ct) => (
                <div key={ct.slug} className="space-y-2 rounded-lg border bg-card p-3.5 text-xs">
                  <div className="flex items-start justify-between gap-2">
                    <div>
                      <div className="flex items-center gap-2">
                        <span className="font-semibold text-foreground">{ct.name}</span>
                        <Badge variant="secondary" className="font-mono text-[10px]">
                          {ct.slug}
                        </Badge>
                      </div>
                      {ct.description && (
                        <p className="mt-0.5 text-[11px] text-muted-foreground">{ct.description}</p>
                      )}
                      {ct.defaultBaseUrl && (
                        <p className="mt-0.5 font-mono text-[10.5px] text-muted-foreground">
                          Base URL: {ct.defaultBaseUrl}
                        </p>
                      )}
                    </div>
                    <div className="flex items-center gap-1">
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7"
                        title="编辑类型"
                        onClick={() => openEditCustomType(ct)}
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7"
                        title="删除类型"
                        onClick={() => void handleDeleteCustomType(ct)}
                      >
                        <Trash2 className="h-3.5 w-3.5 text-destructive" />
                      </Button>
                    </div>
                  </div>

                  <div className="flex flex-wrap gap-1.5">
                    {ct.fields.map((f) => (
                      <Badge
                        key={f.name}
                        variant={f.secret ? 'outline' : 'secondary'}
                        className="gap-1 font-mono text-[10px]"
                      >
                        {f.secret && <KeyRound className="h-2.5 w-2.5 text-amber-500" />}
                        {f.name}
                      </Badge>
                    ))}
                  </div>

                  {ct.injections.length > 0 && (
                    <div className="space-y-1 rounded border bg-muted/30 p-2 font-mono text-[10.5px]">
                      {ct.injections.map((inj, idx) => (
                        <div key={`${inj.name}-${idx}`} className="truncate text-muted-foreground">
                          <span className="uppercase text-primary">{inj.target}</span>{' '}
                          <span className="text-foreground">{inj.name}</span> = {inj.template}
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="font-mono text-[10.5px] text-muted-foreground">
                    CLI: <code className="text-foreground">linkctl exec &lt;asset&gt; --type {ct.slug} --ai -- &quot;GET /api/health&quot;</code>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      ) : (
        /* Audit Logs Tab */
        <div className="space-y-3">
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={auditAssetFilter}
              onChange={(e) => setAuditAssetFilter(e.target.value)}
              className="h-8 w-48 text-xs"
            >
              <option value="">全部资产</option>
              {assets.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name} ({a.kind})
                </option>
              ))}
            </Select>
            <Input
              value={auditEventFilter}
              onChange={(e) => setAuditEventFilter(e.target.value)}
              placeholder="按事件过滤，如 ops.exec.denied / ops.exec.custom"
              className="h-8 w-64 font-mono text-xs"
            />
            <Select
              value={String(auditLimit)}
              onChange={(e) => setAuditLimit(Number(e.target.value))}
              className="h-8 w-24 font-mono text-xs"
            >
              <option value="30">30 条</option>
              <option value="60">60 条</option>
              <option value="150">150 条</option>
              <option value="300">300 条</option>
            </Select>
            <Button type="button" size="sm" variant="secondary" className="h-8 text-xs" onClick={() => void loadAudit()}>
              查询
            </Button>
            <Button
              type="button"
              size="sm"
              variant={auditEventFilter === 'ops.approval.' ? 'default' : 'outline'}
              className="h-8 text-xs"
              onClick={() => {
                setAuditEventFilter((cur) => (cur === 'ops.approval.' ? '' : 'ops.approval.'));
              }}
            >
              仅看审批事件
            </Button>
          </div>

          <div className="overflow-x-auto rounded-md border bg-card">
            <table className="w-full text-left text-xs">
              <thead className="border-b bg-muted/40 text-muted-foreground">
                <tr>
                  <th className="px-3 py-2 font-medium">时间</th>
                  <th className="px-3 py-2 font-medium">事件</th>
                  <th className="px-3 py-2 font-medium">目标资产 / 节点</th>
                  <th className="px-3 py-2 font-medium">详情摘要</th>
                </tr>
              </thead>
              <tbody className="divide-y">
                {audits.length === 0 ? (
                  <tr>
                    <td colSpan={4} className="py-10 text-center text-muted-foreground">
                      {loadingAudit ? '正在加载审计记录…' : '暂无匹配审计记录'}
                    </td>
                  </tr>
                ) : (
                  audits.map((row) => {
                    const isDanger =
                      row.event.includes('deny') ||
                      row.event.includes('denied') ||
                      row.event.includes('revoke') ||
                      row.event.includes('error');
                    const isWarn = row.event.includes('need_confirm');
                    const isOk =
                      row.event.includes('allow') ||
                      row.event.includes('exec.') ||
                      row.event.includes('join') ||
                      row.event.includes('login');
                    return (
                      <tr
                        key={row.id}
                        className="cursor-pointer hover:bg-muted/25"
                        onClick={() => setExpandedAudit(row)}
                      >
                        <td className="whitespace-nowrap px-3 py-2 font-mono text-[11px] text-muted-foreground">
                          {formatTs(row.ts)}
                        </td>
                        <td className="px-3 py-2">
                          <Badge
                            variant={
                              isDanger
                                ? 'destructive'
                                : isWarn
                                  ? 'outline'
                                  : isOk
                                    ? 'success'
                                    : 'secondary'
                            }
                            className="font-mono text-[10.5px]"
                          >
                            {row.event}
                          </Badge>
                        </td>
                        <td className="px-3 py-2 font-mono text-[11px]">
                          {assets.find((a) => a.id === row.asset_id)?.name ||
                            row.asset_id ||
                            row.dst_node_id ||
                            row.key_id ||
                            '-'}
                        </td>
                        <td className="max-w-lg truncate px-3 py-2 text-[11.5px] text-muted-foreground">
                          {tryFormatDetail(row.detail)}
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {/* Create Policy Rule Dialog */}
      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title="新增运维策略规则"
        description="支持通配符 `*` 与 `?`；若 Allow 规则被已有 Deny 完全遮蔽，服务端将拒绝写入并提示。"
        className="max-w-md"
      >
        <form onSubmit={handleCreateRule} className="space-y-3">
          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1">
              <Label className="text-xs">规则效果</Label>
              <Select value={formEffect} onChange={(e) => setFormEffect(e.target.value as 'allow' | 'deny')} className="h-8 text-xs">
                <option value="allow">Allow（放行）</option>
                <option value="deny">Deny（强制拒绝）</option>
              </Select>
            </div>
            <div className="space-y-1">
              <Label className="text-xs">作用域层级</Label>
              <Select
                value={formScope}
                onChange={(e) => {
                  const next = e.target.value as 'asset' | 'group' | 'global';
                  setFormScope(next);
                  if (next === 'group') setFormTarget(groups[0]?.id || '');
                  else if (next === 'asset') setFormTarget(policyAssetFilter || assets[0]?.id || '');
                  else setFormTarget('');
                }}
                className="h-8 text-xs"
              >
                <option value="asset">指定资产</option>
                <option value="group">指定分组</option>
                <option value="global">全局默认</option>
              </Select>
            </div>
          </div>

          {formScope === 'asset' && (
            <div className="space-y-1">
              <Label className="text-xs">目标资产</Label>
              <Select value={formTarget} onChange={(e) => setFormTarget(e.target.value)} className="h-8 text-xs" required>
                <option value="">请选择资产…</option>
                {assets.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.name} ({a.kind})
                  </option>
                ))}
              </Select>
            </div>
          )}

          {formScope === 'group' && (
            <div className="space-y-1">
              <Label className="text-xs">目标分组</Label>
              {groups.filter(isUserGroup).length > 0 ? (
                <Select
                  value={formTarget}
                  onChange={(e) => setFormTarget(e.target.value)}
                  className="h-8 text-xs"
                  required
                >
                  <option value="">请选择资产分组…</option>
                  {groups.filter(isUserGroup).map((g) => (
                    <option key={g.id} value={g.id}>
                      {g.name} ({g.asset_count} 个资产)
                    </option>
                  ))}
                </Select>
              ) : (
                <Input
                  value={formTarget}
                  onChange={(e) => setFormTarget(e.target.value)}
                  placeholder="如 prod（请先在资产管理中创建分组）"
                  className="h-8 text-xs"
                  required
                />
              )}
            </div>
          )}

          <div className="space-y-1">
            <Label className="text-xs">驱动类型</Label>
            <Select value={formKind} onChange={(e) => setFormKind(e.target.value)} className="h-8 text-xs">
              {driverOptions.filter((o) => o.value !== '').map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </Select>
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">匹配 Pattern</Label>
            <Input
              value={formPattern}
              onChange={(e) => setFormPattern(e.target.value)}
              placeholder="如 systemctl restart * 或 POST /api/*"
              className="h-8 font-mono text-xs"
              required
            />
            {quickPatternsForKind && (
              <div className="flex flex-wrap gap-1">
                {quickPatternsForKind.map((tpl) => (
                  <button
                    key={tpl}
                    type="button"
                    onClick={() => setFormPattern(tpl)}
                    className="rounded border bg-muted/50 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground hover:text-foreground"
                  >
                    {tpl}
                  </button>
                ))}
              </div>
            )}
          </div>

          <div className="space-y-1">
            <Label className="text-xs">备注（可选）</Label>
            <Input value={formNote} onChange={(e) => setFormNote(e.target.value)} placeholder="审批说明或用途" className="h-8 text-xs" />
          </div>

          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" size="sm" variant="outline" className="h-8 text-xs" onClick={() => setCreateOpen(false)}>
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingRule}>
              写入规则
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Create / Edit Custom HTTP Type Dialog */}
      <Dialog
        open={ctDialogOpen}
        onOpenChange={setCtDialogOpen}
        title={editingSlug ? `编辑自定义类型 · ${editingSlug}` : '新建自定义 HTTP 运维类型'}
        description="定义字段与宿主机注入模板（authtmpl）。密钥字段值保存在资产侧，绝不会下发至 AI 上下文或审计日志。"
        className="max-w-2xl"
      >
        <form onSubmit={handleSaveCustomType} className="max-h-[75vh] space-y-3 overflow-y-auto pr-1 text-xs">
          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1">
              <Label className="text-xs">类型 Slug（创建后不可改）</Label>
              <Input
                value={ctSlug}
                onChange={(e) => setCtSlug(e.target.value)}
                disabled={Boolean(editingSlug)}
                placeholder="如 grafana-api"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">显示名称</Label>
              <Input
                value={ctName}
                onChange={(e) => setCtName(e.target.value)}
                placeholder="如 Grafana HTTP API"
                className="h-8 text-xs"
                required
              />
            </div>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1">
              <Label className="text-xs">默认 Base URL（可选）</Label>
              <Input
                value={ctBaseUrl}
                onChange={(e) => setCtBaseUrl(e.target.value)}
                placeholder="http://127.0.0.1:3000"
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">简要说明</Label>
              <Input
                value={ctDesc}
                onChange={(e) => setCtDesc(e.target.value)}
                placeholder="用于内部监控告警 API 巡检"
                className="h-8 text-xs"
              />
            </div>
          </div>

          {/* Fields */}
          <div className="space-y-1.5 rounded-md border bg-muted/20 p-2.5">
            <div className="flex items-center justify-between">
              <Label className="text-xs">资产配置字段（可标记为 Secret）</Label>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 text-[11px]"
                onClick={() =>
                  setCtFields((prev) => [
                    ...prev,
                    { name: '', label: '', secret: false, required: false, placeholder: '' },
                  ])
                }
              >
                <Plus className="h-3 w-3" />
                添加字段
              </Button>
            </div>
            {ctFields.map((f, idx) => (
              <div key={idx} className="grid grid-cols-12 items-center gap-1.5">
                <Input
                  value={f.name}
                  onChange={(e) =>
                    setCtFields((prev) =>
                      prev.map((x, i) => (i === idx ? { ...x, name: e.target.value } : x)),
                    )
                  }
                  placeholder="field_name"
                  className="col-span-3 h-7 font-mono text-xs"
                />
                <Input
                  value={f.label}
                  onChange={(e) =>
                    setCtFields((prev) =>
                      prev.map((x, i) => (i === idx ? { ...x, label: e.target.value } : x)),
                    )
                  }
                  placeholder="显示名"
                  className="col-span-3 h-7 text-xs"
                />
                <Input
                  value={f.placeholder}
                  onChange={(e) =>
                    setCtFields((prev) =>
                      prev.map((x, i) => (i === idx ? { ...x, placeholder: e.target.value } : x)),
                    )
                  }
                  placeholder="占位提示"
                  className="col-span-3 h-7 text-xs"
                />
                <label className="col-span-2 flex items-center gap-1 text-[11px] text-muted-foreground">
                  <input
                    type="checkbox"
                    checked={f.secret}
                    onChange={(e) =>
                      setCtFields((prev) =>
                        prev.map((x, i) => (i === idx ? { ...x, secret: e.target.checked } : x)),
                      )
                    }
                  />
                  Secret
                </label>
                <Button
                  type="button"
                  size="icon"
                  variant="ghost"
                  className="col-span-1 h-7 w-7"
                  onClick={() => setCtFields((prev) => prev.filter((_, i) => i !== idx))}
                >
                  <Trash2 className="h-3 w-3 text-destructive" />
                </Button>
              </div>
            ))}
          </div>

          {/* Injections */}
          <div className="space-y-1.5 rounded-md border bg-muted/20 p-2.5">
            <div className="flex items-center justify-between">
              <Label className="text-xs">宿主机凭据注入规则（authtmpl）</Label>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 text-[11px]"
                onClick={() =>
                  setCtInjections((prev) => [
                    ...prev,
                    { target: 'header', name: '', template: '' },
                  ])
                }
              >
                <Plus className="h-3 w-3" />
                添加注入
              </Button>
            </div>
            {ctInjections.map((inj, idx) => (
              <div key={idx} className="grid grid-cols-12 items-center gap-1.5">
                <Select
                  value={inj.target}
                  onChange={(e) =>
                    setCtInjections((prev) =>
                      prev.map((x, i) => (i === idx ? { ...x, target: e.target.value } : x)),
                    )
                  }
                  className="col-span-2 h-7 font-mono text-xs"
                >
                  <option value="header">header</option>
                  <option value="query">query</option>
                </Select>
                <Input
                  value={inj.name}
                  onChange={(e) =>
                    setCtInjections((prev) =>
                      prev.map((x, i) => (i === idx ? { ...x, name: e.target.value } : x)),
                    )
                  }
                  placeholder="Authorization"
                  className="col-span-3 h-7 font-mono text-xs"
                />
                <Input
                  value={inj.template}
                  onChange={(e) =>
                    setCtInjections((prev) =>
                      prev.map((x, i) => (i === idx ? { ...x, template: e.target.value } : x)),
                    )
                  }
                  placeholder="Bearer {{ api_token }}"
                  className="col-span-6 h-7 font-mono text-xs"
                />
                <Button
                  type="button"
                  size="icon"
                  variant="ghost"
                  className="col-span-1 h-7 w-7"
                  onClick={() => setCtInjections((prev) => prev.filter((_, i) => i !== idx))}
                >
                  <Trash2 className="h-3 w-3 text-destructive" />
                </Button>
              </div>
            ))}
          </div>

          <div className="space-y-1">
            <Label className="text-xs">自文档说明（Markdown，供 `linkctl help &lt;slug&gt;` 展示）</Label>
            <textarea
              value={ctDocs}
              onChange={(e) => setCtDocs(e.target.value)}
              rows={3}
              placeholder="常用端点、只读巡检命令与注意事项…"
              className="w-full rounded-md border bg-background p-2 font-mono text-xs outline-none focus:ring-1 focus:ring-ring"
            />
          </div>

          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" size="sm" variant="outline" className="h-8 text-xs" onClick={() => setCtDialogOpen(false)}>
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingCt}>
              保存类型
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Audit Detail JSON Modal */}
      <Dialog
        open={Boolean(expandedAudit)}
        onOpenChange={(open) => !open && setExpandedAudit(null)}
        title={`审计事件详情 · #${expandedAudit?.id ?? ''} ${expandedAudit?.event ?? ''}`}
        className="max-w-xl"
      >
        {expandedAudit && (
          <div className="space-y-2 text-xs">
            <div className="grid grid-cols-2 gap-2 font-mono text-[11px] text-muted-foreground">
              <div>时间: {formatTs(expandedAudit.ts)}</div>
              <div>操作者: {expandedAudit.actor_id || expandedAudit.src_node_id || '-'}</div>
              <div>目标资产: {expandedAudit.asset_id || '-'}</div>
              <div>目标节点/Key: {expandedAudit.dst_node_id || expandedAudit.key_id || '-'}</div>
            </div>
            <pre className="max-h-[55vh] overflow-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-[11px] text-foreground">
              {(() => {
                try {
                  return JSON.stringify(JSON.parse(expandedAudit.detail || '{}'), null, 2);
                } catch {
                  return expandedAudit.detail || '-';
                }
              })()}
            </pre>
          </div>
        )}
      </Dialog>
    </div>
  );
}
