import * as React from 'react';
import {
  Activity,
  CheckCircle2,
  Database,
  FolderOpen,
  Info,
  Loader2,
  Lock,
  RefreshCw,
  Search,
  Settings2,
  Terminal,
  XCircle,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type DriverTestResult,
  type EsClusterOverview,
  type EsIndexSummary,
  type OpsAssetRef,
  type OpsCredentialView,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { credentialSupportsScope, formatCredentialOptionLabel } from './CredentialVault';
import { EsBaseSearchPane } from './es/EsBaseSearchPane';
import { EsDashboardPane } from './es/EsDashboardPane';
import { EsDataBrowsePane } from './es/EsDataBrowsePane';
import { EsDevToolPane } from './es/EsDevToolPane';
import { EsIndicesPane } from './es/EsIndicesPane';
import {
  ES_MARK_COLOR_PRESETS,
  formatBytes,
  formatNumber,
  healthBadgeClass,
  type EsTab,
} from './es/types';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';
import { SavedSecretReveal } from './ui/SavedSecretReveal';

interface ElasticsearchWorkbenchProps {
  asset: OpsAssetRef;
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onBackToOverview?: () => void;
  onOpenVault?: () => void;
}

export function ElasticsearchWorkbench({
  asset,
  accessKey,
  onNotify,
  onBackToOverview,
  onOpenVault,
}: ElasticsearchWorkbenchProps) {
  const [tab, setTab] = React.useState<EsTab>('indices');
  const [mountedTabs, setMountedTabs] = React.useState<Set<EsTab>>(
    () => new Set<EsTab>(['indices']),
  );
  const [configView, setConfigView] = React.useState<AssetOpsConfigView | null>(null);
  const [overview, setOverview] = React.useState<EsClusterOverview | null>(null);
  const [indices, setIndices] = React.useState<EsIndexSummary[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [connError, setConnError] = React.useState('');

  // Cross-tab navigation state
  const [browseIndex, setBrowseIndex] = React.useState('');
  const [devToolInitialRequest, setDevToolInitialRequest] = React.useState<string | null>(null);

  // Settings Modal state
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [vaultCredentials, setVaultCredentials] = React.useState<OpsCredentialView[]>([]);
  const [fEndpoint, setFEndpoint] = React.useState('');
  const [fAuthType, setFAuthType] = React.useState<'none' | 'basic' | 'api_key' | 'bearer'>('none');
  const [fCredId, setFCredId] = React.useState('');
  const [fUser, setFUser] = React.useState('elastic');
  const [fPass, setFPass] = React.useState('');
  const [fClearPass, setFClearPass] = React.useState(false);
  const [fApiKey, setFApiKey] = React.useState('');
  const [fClearApiKey, setFClearApiKey] = React.useState(false);
  const [fBearerToken, setFBearerToken] = React.useState('');
  const [fClearBearer, setFClearBearer] = React.useState(false);
  const [fDefaultIndex, setFDefaultIndex] = React.useState('');
  const [fTimeoutSecs, setFTimeoutSecs] = React.useState('30');
  const [fTlsSkipVerify, setFTlsSkipVerify] = React.useState(false);
  const [fReadOnly, setFReadOnly] = React.useState(false);
  const [fMarkColor, setFMarkColor] = React.useState('');
  const [savingCfg, setSavingCfg] = React.useState(false);
  const [testingConn, setTestingConn] = React.useState(false);
  const [testResult, setTestResult] = React.useState<DriverTestResult | null>(null);

  const esCfg = configView?.elasticsearch;
  const isReadOnly = Boolean(esCfg?.readOnly);
  const markColor = esCfg?.markColor || '';

  const switchTab = React.useCallback((next: EsTab) => {
    setMountedTabs((prev) => {
      if (prev.has(next)) return prev;
      const copy = new Set(prev);
      copy.add(next);
      return copy;
    });
    setTab(next);
  }, []);

  const openInDevTool = React.useCallback(
    (reqText: string) => {
      setDevToolInitialRequest(reqText);
      switchTab('devtool');
    },
    [switchTab],
  );

  const hydrateForm = React.useCallback((cfg: AssetOpsConfigView) => {
    const es = cfg.elasticsearch;
    if (!es) return;
    setFEndpoint(es.endpoint || '');
    const at = (es.authType || 'none').toLowerCase();
    setFAuthType(at === 'basic' || at === 'api_key' || at === 'bearer' ? at : 'none');
    setFCredId(es.credentialId || '');
    setFUser(es.username || 'elastic');
    setFPass('');
    setFClearPass(false);
    setFApiKey('');
    setFClearApiKey(false);
    setFBearerToken('');
    setFClearBearer(false);
    setFDefaultIndex(es.defaultIndex || '');
    setFTimeoutSecs(es.timeoutSecs ? String(es.timeoutSecs) : '30');
    setFTlsSkipVerify(Boolean(es.tlsSkipVerify));
    setFReadOnly(Boolean(es.readOnly));
    setFMarkColor(es.markColor || '');
  }, []);

  const loadClusterData = React.useCallback(async () => {
    if (!accessKey) return;
    setLoading(true);
    setConnError('');
    try {
      const [cfgRes, ovRes, idxRes] = await Promise.allSettled([
        opsApi.getConfig(accessKey, asset.id),
        opsApi.esOverview(accessKey, asset.id),
        opsApi.esListIndices(accessKey, asset.id),
      ]);
      if (cfgRes.status === 'fulfilled') {
        setConfigView(cfgRes.value);
        hydrateForm(cfgRes.value);
        setBrowseIndex((cur) => cur || cfgRes.value.elasticsearch?.defaultIndex || '');
      }
      if (ovRes.status === 'fulfilled') {
        setOverview(ovRes.value);
      }
      if (idxRes.status === 'fulfilled') {
        setIndices(idxRes.value);
      }
      const errors: string[] = [];
      if (ovRes.status === 'rejected') errors.push(formatOpsError(ovRes.reason));
      if (idxRes.status === 'rejected' && ovRes.status === 'fulfilled') {
        errors.push(`索引列表加载失败: ${formatOpsError(idxRes.reason)}`);
      }
      if (errors.length > 0) {
        setConnError(errors.join('；'));
      }
    } catch (err) {
      setConnError(formatOpsError(err));
    } finally {
      setLoading(false);
    }
  }, [accessKey, asset.id, hydrateForm]);

  React.useEffect(() => {
    setTab('indices');
    setMountedTabs(new Set<EsTab>(['indices']));
    setBrowseIndex('');
    setDevToolInitialRequest(null);
    setOverview(null);
    setIndices([]);
    setConnError('');
    void loadClusterData();
  }, [asset.id, accessKey, loadClusterData]);

  function openSettings() {
    if (configView) hydrateForm(configView);
    setTestResult(null);
    setSettingsOpen(true);
    void opsApi
      .listCredentials(accessKey)
      .then((creds) => setVaultCredentials(Array.isArray(creds) ? creds : []))
      .catch(() => {});
  }

  function buildPatch() {
    const picked = fCredId ? vaultCredentials.find((c) => c.id === fCredId) ?? null : null;
    const parsedTimeout = Number.parseInt(fTimeoutSecs, 10);
    const timeoutSecs = Number.isFinite(parsedTimeout)
      ? Math.max(5, Math.min(300, parsedTimeout))
      : 30;
    return {
      endpoint: fEndpoint.trim(),
      authType: fAuthType,
      username: fAuthType === 'basic' ? picked?.username || fUser.trim() : '',
      password:
        fAuthType === 'basic' && !fCredId && !fClearPass ? fPass || undefined : undefined,
      clearPassword: fClearPass,
      apiKey:
        fAuthType === 'api_key' && !fClearApiKey ? fApiKey.trim() || undefined : undefined,
      clearApiKey: fClearApiKey,
      bearerToken:
        fAuthType === 'bearer' && !fClearBearer
          ? fBearerToken.trim() || undefined
          : undefined,
      clearBearerToken: fClearBearer,
      credentialId: fAuthType === 'basic' ? fCredId || '' : '',
      defaultIndex: fDefaultIndex.trim(),
      timeoutSecs,
      tlsSkipVerify: fTlsSkipVerify,
      readOnly: fReadOnly,
      markColor: fMarkColor.trim(),
    };
  }

  async function handleTestConnection() {
    setTestingConn(true);
    setTestResult(null);
    try {
      const res = await opsApi.testConnection(accessKey, asset.id, {
        kind: 'elasticsearch',
        elasticsearch: buildPatch(),
      });
      setTestResult(res);
    } catch (err) {
      setTestResult({
        ok: false,
        latencyMs: 0,
        message: formatOpsError(err),
        viaTunnel: false,
      });
    } finally {
      setTestingConn(false);
    }
  }

  async function handleSaveSettings(e: React.FormEvent) {
    e.preventDefault();
    setSavingCfg(true);
    try {
      const saved = await opsApi.saveConfig(accessKey, asset.id, {
        elasticsearch: buildPatch(),
      });
      setConfigView(saved);
      hydrateForm(saved);
      setSettingsOpen(false);
      onNotify('Elasticsearch 连接配置已保存');
      await loadClusterData();
    } catch (err) {
      onNotify(formatOpsError(err), 'error');
    } finally {
      setSavingCfg(false);
    }
  }

  const esCreds = React.useMemo(
    () => vaultCredentials.filter((c) => credentialSupportsScope(c, 'elasticsearch')),
    [vaultCredentials],
  );

  const unassignedCount = overview?.unassignedShards ?? 0;

  return (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-background">
      {markColor && (
        <div className="h-[3px] w-full shrink-0" style={{ backgroundColor: markColor }} />
      )}

      {/* Row 1: Compact Asset & Cluster Connection Bar (aligned with RedisWorkbench) */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-1.5">
          {onBackToOverview && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
              onClick={onBackToOverview}
              title="查看资产概览（保持当前工作台在线）"
            >
              <Info className="h-3.5 w-3.5" />
              概览
            </Button>
          )}
          <Search className="h-3.5 w-3.5 text-teal-500" />
          <span className="font-semibold">{asset.name}</span>
          {overview && (
            <Badge
              variant="outline"
              className={cn(
                'h-5 px-1.5 font-mono text-[10px] uppercase',
                healthBadgeClass(overview.status),
              )}
            >
              {overview.status} · v{overview.version}
            </Badge>
          )}
          {isReadOnly && (
            <Badge
              variant="outline"
              className="h-5 gap-1 border-amber-500/40 bg-amber-500/10 text-[10px] text-amber-600 dark:text-amber-400"
            >
              <Lock className="h-2.5 w-2.5" />
              只读
            </Badge>
          )}
          <Badge variant="outline" className="max-w-[260px] truncate font-mono text-[10px]">
            {esCfg?.endpoint || asset.target_host || '未配置 Endpoint'}
          </Badge>
          {asset.host_node_id && (
            <Badge variant="secondary" className="text-[10px]">
              PeerLink
            </Badge>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {overview && (
            <Badge variant="secondary" className="hidden font-mono text-[10px] lg:inline-flex">
              {overview.numberOfNodes} nodes · {indices.length} indices ·{' '}
              {formatNumber(overview.docsCount)} docs · {formatBytes(overview.storeSizeBytes)}
            </Badge>
          )}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7"
            aria-label="刷新集群状态与索引列表"
            data-testid="es-refresh"
            disabled={loading}
            onClick={() => void loadClusterData()}
            title="刷新集群状态与索引列表"
          >
            <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
          </Button>
          <Button
            type="button"
            size="sm"
            variant={esCfg?.configured ? 'outline' : 'default'}
            className="h-7 text-xs"
            aria-label="打开 Elasticsearch 连接设置"
            data-testid="conn-settings"
            onClick={openSettings}
          >
            <Settings2 className="h-3 w-3" />
            连接设置
          </Button>
        </div>
      </div>

      {/* Row 2: Clean Segmented Sub-Tab Strip */}
      <div className="flex items-center justify-between gap-2 border-b bg-muted/20 px-3 py-1 text-xs">
        <div className="flex items-center gap-1 overflow-x-auto">
          {(
            [
              { id: 'indices', label: '索引管理', icon: Database },
              { id: 'browse', label: '数据浏览', icon: FolderOpen },
              { id: 'search', label: '基础查询', icon: Search },
              { id: 'devtool', label: 'DevTool', icon: Terminal },
              { id: 'dashboard', label: '仪表盘', icon: Activity },
            ] as const
          ).map((item) => {
            const Icon = item.icon;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => switchTab(item.id)}
                className={cn(
                  'inline-flex shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1 text-[11.5px] transition-colors',
                  tab === item.id
                    ? 'bg-background font-medium text-foreground shadow-sm ring-1 ring-border/70'
                    : 'text-muted-foreground hover:bg-accent/50 hover:text-foreground',
                )}
              >
                <Icon className="h-3.5 w-3.5" />
                <span>{item.label}</span>
                {item.id === 'dashboard' && unassignedCount > 0 && (
                  <span
                    className="rounded-full bg-amber-500 px-1.5 py-0 font-mono text-[9.5px] font-semibold text-white"
                    title={`${unassignedCount} 个未分配分片`}
                  >
                    {unassignedCount > 99 ? '99+' : unassignedCount}
                  </span>
                )}
              </button>
            );
          })}
        </div>
        {overview && (
          <span className="hidden font-mono text-[10.5px] text-muted-foreground sm:inline lg:hidden">
            {overview.numberOfNodes} nodes · {indices.length} indices ·{' '}
            {formatBytes(overview.storeSizeBytes)}
          </span>
        )}
      </div>

      {/* Connection error banner */}
      {connError && (
        <div
          data-testid="conn-error"
          role="alert"
          className="flex items-center justify-between gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive"
        >
          <span className="truncate">连接 Elasticsearch 失败：{connError}</span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 text-[11px]"
            aria-label="打开连接设置检查配置"
            data-testid="conn-error-settings"
            onClick={openSettings}
          >
            检查连接设置
          </Button>
        </div>
      )}

      {/* Keep-Alive Mounted Tab Panes */}
      <div className={tab === 'indices' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'}>
        {mountedTabs.has('indices') && (
          <EsIndicesPane
            assetId={asset.id}
            accessKey={accessKey}
            indices={indices}
            loading={loading}
            readOnly={isReadOnly}
            onRefresh={() => void loadClusterData()}
            onBrowseIndex={(idx) => {
              setBrowseIndex(idx);
              switchTab('browse');
            }}
            onOpenInDevTool={openInDevTool}
            onNotify={onNotify}
          />
        )}
      </div>
      <div className={tab === 'browse' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'}>
        {mountedTabs.has('browse') && (
          <EsDataBrowsePane
            assetId={asset.id}
            accessKey={accessKey}
            indices={indices}
            selectedIndex={browseIndex}
            onSelectIndex={setBrowseIndex}
            readOnly={isReadOnly}
            onNotify={onNotify}
          />
        )}
      </div>
      <div className={tab === 'search' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'}>
        {mountedTabs.has('search') && (
          <EsBaseSearchPane
            assetId={asset.id}
            endpointUrl={esCfg?.endpoint || ''}
            accessKey={accessKey}
            indices={indices}
            defaultIndex={esCfg?.defaultIndex || browseIndex}
            onOpenInDevTool={openInDevTool}
            onNotify={onNotify}
          />
        )}
      </div>
      <div className={tab === 'devtool' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'}>
        {mountedTabs.has('devtool') && (
          <EsDevToolPane
            assetId={asset.id}
            accessKey={accessKey}
            readOnly={isReadOnly}
            indices={indices}
            endpointUrl={esCfg?.endpoint || ''}
            initialRequest={devToolInitialRequest}
            onConsumeInitialRequest={() => setDevToolInitialRequest(null)}
            onNotify={onNotify}
          />
        )}
      </div>
      <div className={tab === 'dashboard' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'}>
        {mountedTabs.has('dashboard') && (
          <EsDashboardPane
            assetId={asset.id}
            accessKey={accessKey}
            overview={overview}
            indices={indices}
            onRefreshOverview={() => void loadClusterData()}
            onOpenInDevTool={openInDevTool}
            onNotify={onNotify}
          />
        )}
      </div>

      {/* Settings Dialog */}
      <Dialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        title={`Elasticsearch 连接设置 · ${asset.name}`}
        className="max-w-xl"
      >
        <form onSubmit={(e) => void handleSaveSettings(e)} className="space-y-3.5">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <Label className="text-xs">Endpoint URL</Label>
              <Input
                value={fEndpoint}
                onChange={(e) => setFEndpoint(e.target.value)}
                placeholder="https://127.0.0.1:9200"
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">认证方式</Label>
              <Select
                value={fAuthType}
                onChange={(e) =>
                  setFAuthType(e.target.value as 'none' | 'basic' | 'api_key' | 'bearer')
                }
                className="h-8 text-xs"
              >
                <option value="none">无认证（None）</option>
                <option value="basic">Basic 用户名密码</option>
                <option value="api_key">API Key（id:secret / Base64）</option>
                <option value="bearer">Bearer Token</option>
              </Select>
            </div>
          </div>

          {fAuthType === 'basic' && (
            <>
              <div className="flex items-end gap-2">
                <div className="flex-1 space-y-1">
                  <Label className="text-xs">复用凭据库账号</Label>
                  <Select
                    value={fCredId}
                    onChange={(e) => setFCredId(e.target.value)}
                    className="h-8 text-xs"
                  >
                    <option value="">手动输入用户名/密码</option>
                    {esCreds.map((c) => (
                      <option key={c.id} value={c.id}>
                        {formatCredentialOptionLabel(c)}
                      </option>
                    ))}
                  </Select>
                </div>
                {onOpenVault && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-8 text-xs"
                    onClick={() => {
                      setSettingsOpen(false);
                      onOpenVault();
                    }}
                  >
                    管理凭据库
                  </Button>
                )}
              </div>
              {(() => {
                const pickedEsCred = fCredId
                  ? esCreds.find((c) => c.id === fCredId) ?? null
                  : null;
                return pickedEsCred?.hasPassword ? (
                  <SavedSecretReveal
                    label="查看凭据密码明文"
                    resetKey={`${pickedEsCred.id}:${settingsOpen}`}
                    fetchSecret={() =>
                      opsApi.revealCredential(accessKey, pickedEsCred.id).then((r) => r.password)
                    }
                    onNotify={onNotify}
                  />
                ) : null;
              })()}
              {!fCredId && (
                <div className="space-y-2">
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">用户名</Label>
                      <Input
                        value={fUser}
                        onChange={(e) => setFUser(e.target.value)}
                        placeholder="elastic"
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">
                        密码{esCfg?.hasPassword ? '（已保存，留空不变）' : ''}
                      </Label>
                      <Input
                        type="password"
                        value={fPass}
                        disabled={fClearPass}
                        onChange={(e) => setFPass(e.target.value)}
                        placeholder={esCfg?.hasPassword ? '••••••••' : 'Password'}
                        className="h-8 text-xs"
                      />
                      {esCfg?.hasPassword && !fClearPass && (
                        <SavedSecretReveal
                          resetKey={`${asset.id}:es-pw:${settingsOpen}`}
                          fetchSecret={() =>
                            opsApi
                              .revealAssetConfigSecrets(accessKey, asset.id)
                              .then((r) => r.esPassword)
                          }
                          onNotify={onNotify}
                        />
                      )}
                    </div>
                  </div>
                  {esCfg?.hasPassword && (
                    <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground hover:text-foreground">
                      <input
                        type="checkbox"
                        checked={fClearPass}
                        onChange={(e) => {
                          setFClearPass(e.target.checked);
                          if (e.target.checked) setFPass('');
                        }}
                        className="h-3.5 w-3.5 accent-primary"
                      />
                      清除已保存密码
                    </label>
                  )}
                </div>
              )}
            </>
          )}

          {fAuthType === 'api_key' && (
            <div className="space-y-1.5">
              <Label className="text-xs">
                API Key{esCfg?.hasApiKey ? '（已保存，留空不变）' : ''}
              </Label>
              <Input
                type="password"
                value={fApiKey}
                disabled={fClearApiKey}
                onChange={(e) => setFApiKey(e.target.value)}
                placeholder={esCfg?.hasApiKey ? '••••••••' : 'id:api_key 或 Base64'}
                className="h-8 font-mono text-xs"
              />
              {esCfg?.hasApiKey && !fClearApiKey && (
                <SavedSecretReveal
                  label="查看已存 API Key 明文"
                  resetKey={`${asset.id}:es-ak:${settingsOpen}`}
                  fetchSecret={() =>
                    opsApi
                      .revealAssetConfigSecrets(accessKey, asset.id)
                      .then((r) => r.esApiKey)
                  }
                  onNotify={onNotify}
                />
              )}
              {esCfg?.hasApiKey && (
                <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground hover:text-foreground">
                  <input
                    type="checkbox"
                    checked={fClearApiKey}
                    onChange={(e) => {
                      setFClearApiKey(e.target.checked);
                      if (e.target.checked) setFApiKey('');
                    }}
                    className="h-3.5 w-3.5 accent-primary"
                  />
                  清除已保存 API Key
                </label>
              )}
            </div>
          )}

          {fAuthType === 'bearer' && (
            <div className="space-y-1.5">
              <Label className="text-xs">
                Bearer Token{esCfg?.hasBearerToken ? '（已保存，留空不变）' : ''}
              </Label>
              <Input
                type="password"
                value={fBearerToken}
                disabled={fClearBearer}
                onChange={(e) => setFBearerToken(e.target.value)}
                placeholder={esCfg?.hasBearerToken ? '••••••••' : 'Bearer token'}
                className="h-8 font-mono text-xs"
              />
              {esCfg?.hasBearerToken && !fClearBearer && (
                <SavedSecretReveal
                  label="查看已存 Bearer Token 明文"
                  resetKey={`${asset.id}:es-bt:${settingsOpen}`}
                  fetchSecret={() =>
                    opsApi
                      .revealAssetConfigSecrets(accessKey, asset.id)
                      .then((r) => r.esBearerToken)
                  }
                  onNotify={onNotify}
                />
              )}
              {esCfg?.hasBearerToken && (
                <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground hover:text-foreground">
                  <input
                    type="checkbox"
                    checked={fClearBearer}
                    onChange={(e) => {
                      setFClearBearer(e.target.checked);
                      if (e.target.checked) setFBearerToken('');
                    }}
                    className="h-3.5 w-3.5 accent-primary"
                  />
                  清除已保存 Bearer Token
                </label>
              )}
            </div>
          )}

          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <Label className="text-xs">默认索引 / 模式</Label>
              <Input
                value={fDefaultIndex}
                onChange={(e) => setFDefaultIndex(e.target.value)}
                placeholder="logs-*"
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">请求超时 (秒, 5-300)</Label>
              <Input
                type="number"
                min={5}
                max={300}
                value={fTimeoutSecs}
                onChange={(e) => setFTimeoutSecs(e.target.value)}
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>

          <div className="space-y-2.5 rounded-md border border-border/70 bg-muted/15 p-2.5 text-xs">
            <div className="flex flex-wrap gap-4">
              <label className="flex cursor-pointer items-center gap-2 text-muted-foreground hover:text-foreground">
                <input
                  type="checkbox"
                  checked={fTlsSkipVerify}
                  onChange={(e) => setFTlsSkipVerify(e.target.checked)}
                  className="h-3.5 w-3.5 accent-primary"
                />
                跳过自签名 TLS 证书校验（ES 8.x 常用）
              </label>
              <label className="flex cursor-pointer items-center gap-2 text-muted-foreground hover:text-foreground">
                <input
                  type="checkbox"
                  checked={fReadOnly}
                  onChange={(e) => setFReadOnly(e.target.checked)}
                  className="h-3.5 w-3.5 accent-primary"
                />
                只读保护模式（禁止创建/修改/删除索引与文档）
              </label>
            </div>

            <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
              <span className="text-muted-foreground">环境标记色:</span>
              {ES_MARK_COLOR_PRESETS.map((preset) => (
                <button
                  key={preset.label}
                  type="button"
                  onClick={() => setFMarkColor(preset.value)}
                  className={cn(
                    'flex h-5 items-center gap-1 rounded border px-1.5 text-[10.5px] transition-colors',
                    fMarkColor === preset.value
                      ? 'border-primary bg-primary/10 font-medium text-foreground'
                      : 'border-border bg-background text-muted-foreground hover:text-foreground',
                  )}
                >
                  {preset.value && (
                    <span
                      className="h-2.5 w-2.5 rounded-full"
                      style={{ backgroundColor: preset.value }}
                    />
                  )}
                  <span>{preset.label}</span>
                </button>
              ))}
            </div>
          </div>

          {testResult && (
            <div
              className={cn(
                'flex items-start gap-2 rounded-md border px-2.5 py-2 text-xs',
                testResult.ok
                  ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                  : 'border-destructive/40 bg-destructive/10 text-destructive',
              )}
            >
              {testResult.ok ? (
                <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              ) : (
                <XCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              )}
              <span>
                {testResult.ok
                  ? `连接成功 (${testResult.latencyMs}ms) · ${testResult.version || testResult.message}`
                  : testResult.message}
              </span>
            </div>
          )}

          <div className="flex items-center justify-between pt-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={testingConn}
              aria-label={`测试 ${asset.name} 连接`}
              data-testid="conn-test"
              onClick={() => void handleTestConnection()}
            >
              {testingConn && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
              测试连接
            </Button>
            <div className="flex gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                data-testid="conn-cancel"
                onClick={() => setSettingsOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" data-testid="conn-save" disabled={savingCfg}>
                {savingCfg && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                保存设置
              </Button>
            </div>
          </div>
        </form>
      </Dialog>
    </div>
  );
}
