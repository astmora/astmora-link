import * as React from 'react';
import { Loader2, Lock, RefreshCw } from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type CredentialScope,
  type DriverTestResult,
  type OpsAssetRef,
  type OpsCredentialView,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { credentialSupportsScope, formatCredentialOptionLabel } from '../CredentialVault';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { SavedSecretReveal } from '../ui/SavedSecretReveal';
import type { SqlDriverId } from './types';

export interface DbConfigDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  asset: OpsAssetRef;
  accessKey: string;
  driverId: SqlDriverId;
  driverLabel: string;
  defaultPort: number;
  defaultUser: string;
  credScope: CredentialScope;
  configView: AssetOpsConfigView | null;
  credentials: OpsCredentialView[];
  credsLoading: boolean;
  onLoadCredentials: () => Promise<void>;
  onOpenVault?: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onSaved: (updated: AssetOpsConfigView, nextDb?: string) => void;
}

export function DbConfigDialog({
  open,
  onOpenChange,
  asset,
  accessKey,
  driverId,
  driverLabel,
  defaultPort,
  defaultUser,
  credScope,
  configView,
  credentials,
  credsLoading,
  onLoadCredentials,
  onOpenVault,
  onNotify,
  onSaved,
}: DbConfigDialogProps) {
  const [formHost, setFormHost] = React.useState('');
  const [formPort, setFormPort] = React.useState(String(defaultPort));
  const [formAuthMode, setFormAuthMode] = React.useState<'credential' | 'manual'>('manual');
  const [formCredentialId, setFormCredentialId] = React.useState('');
  const [formUsername, setFormUsername] = React.useState(defaultUser);
  const [formPassword, setFormPassword] = React.useState('');
  const [formDatabase, setFormDatabase] = React.useState('');
  const [formTls, setFormTls] = React.useState(false);
  const [formSqlitePath, setFormSqlitePath] = React.useState('');
  const [formSqliteSshAssetId, setFormSqliteSshAssetId] = React.useState('');
  const [formSqliteReadOnly, setFormSqliteReadOnly] = React.useState(false);
  const [saveToVault, setSaveToVault] = React.useState(false);
  const [vaultCredName, setVaultCredName] = React.useState('');
  const [testingConn, setTestingConn] = React.useState(false);
  const [testResult, setTestResult] = React.useState<DriverTestResult | null>(null);
  const [savingConfig, setSavingConfig] = React.useState(false);

  const activeDbConfigView =
    driverId === 'postgres' ? configView?.postgres ?? configView?.mysql : configView?.mysql;

  const scopedCreds = React.useMemo(
    () => credentials.filter((c) => credentialSupportsScope(c, credScope)),
    [credentials, credScope],
  );

  const selectedFormCred = React.useMemo(
    () => scopedCreds.find((c) => c.id === formCredentialId) ?? null,
    [scopedCreds, formCredentialId],
  );

  // Sync form fields whenever loaded configView updates
  React.useEffect(() => {
    if (!configView) return;
    if (driverId === 'sqlite') {
      const sq = configView.sqlite;
      setFormSqlitePath(sq?.path || '');
      setFormSqliteSshAssetId(sq?.sshAssetId || '');
      setFormSqliteReadOnly(Boolean(sq?.readOnly));
    } else {
      const sub = driverId === 'postgres' ? configView.postgres ?? configView.mysql : configView.mysql;
      setFormHost(sub.host);
      setFormPort(String(sub.port || defaultPort));
      const cid = sub.credentialId || '';
      setFormCredentialId(cid);
      setFormAuthMode(cid ? 'credential' : 'manual');
      setFormUsername(sub.username || defaultUser);
      setFormDatabase(sub.database || '');
      setFormTls(sub.tls);
      setFormPassword('');
      setSaveToVault(false);
      setVaultCredName('');
    }
  }, [configView, driverId, defaultPort, defaultUser]);

  // Clear previous test result when dialog reopens
  React.useEffect(() => {
    if (open) {
      setTestResult(null);
    }
  }, [open]);

  const buildPatchFromForm = (overrideCredId?: string) => {
    const cid =
      overrideCredId !== undefined
        ? overrideCredId
        : formAuthMode === 'credential'
          ? formCredentialId.trim()
          : '';
    const picked = scopedCreds.find((c) => c.id === cid) ?? null;
    return {
      host: formHost.trim(),
      port: Number(formPort) || defaultPort,
      username: cid
        ? picked?.username || formUsername.trim() || defaultUser
        : formUsername.trim() || defaultUser,
      password: cid ? undefined : formPassword || undefined,
      credentialId: cid,
      database: formDatabase.trim(),
      tls: formTls,
    };
  };

  const buildSqlitePatchFromForm = () => ({
    path: formSqlitePath.trim(),
    sshAssetId: formSqliteSshAssetId.trim(),
    readOnly: formSqliteReadOnly,
  });

  const handleTestConnection = async () => {
    if (driverId !== 'sqlite' && formAuthMode === 'credential' && !formCredentialId.trim()) {
      onNotify(`请先从账号库选择一个 ${driverLabel} 凭据`, 'error');
      return;
    }
    setTestingConn(true);
    setTestResult(null);
    try {
      const payload =
        driverId === 'sqlite'
          ? { kind: 'sqlite' as const, sqlite: buildSqlitePatchFromForm() }
          : driverId === 'postgres'
            ? { kind: 'postgres' as const, postgres: buildPatchFromForm() }
            : { kind: 'mysql' as const, mysql: buildPatchFromForm() };
      const res = await opsApi.testConnection(accessKey, asset.id, payload);
      setTestResult(res);
      onNotify(res.message);
    } catch (err) {
      const msg = formatOpsError(err);
      setTestResult({
        ok: false,
        latencyMs: 0,
        message: msg,
        viaTunnel: Boolean(asset.host_node_id),
      });
      onNotify(msg, 'error');
    } finally {
      setTestingConn(false);
    }
  };

  const handleSaveConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    if (driverId === 'sqlite') {
      if (!formSqlitePath.trim()) {
        onNotify('请填写 SQLite 数据库文件路径', 'error');
        return;
      }
      setSavingConfig(true);
      try {
        const updated = await opsApi.saveConfig(accessKey, asset.id, {
          sqlite: buildSqlitePatchFromForm(),
        });
        onOpenChange(false);
        onNotify('SQLite 连接配置已保存');
        onSaved(updated);
      } catch (err) {
        onNotify(`保存配置失败: ${formatOpsError(err)}`, 'error');
      } finally {
        setSavingConfig(false);
      }
      return;
    }

    if (formAuthMode === 'credential' && !formCredentialId.trim()) {
      onNotify(`请先从账号库选择一个 ${driverLabel} 凭据`, 'error');
      return;
    }
    if (formAuthMode === 'manual' && saveToVault && (!formUsername.trim() || !formPassword)) {
      onNotify('保存到账号库需要填写用户名和密码', 'error');
      return;
    }
    setSavingConfig(true);
    try {
      let resolvedCredId: string | undefined = undefined;
      if (formAuthMode === 'manual' && saveToVault) {
        const created = await opsApi.createCredential(accessKey, {
          name: vaultCredName.trim() || `${driverLabel} · ${asset.name}`,
          authKind: 'password',
          username: formUsername.trim(),
          password: formPassword,
          scopes: [credScope],
        });
        resolvedCredId = created.id;
        setFormCredentialId(created.id);
        setFormAuthMode('credential');
        setSaveToVault(false);
        setVaultCredName('');
        void onLoadCredentials();
      }
      const patch = buildPatchFromForm(resolvedCredId);
      const updated = await opsApi.saveConfig(
        accessKey,
        asset.id,
        driverId === 'postgres' ? { postgres: patch } : { mysql: patch },
      );
      setFormPassword('');
      onOpenChange(false);
      onNotify(
        resolvedCredId
          ? `已保存凭据到账号库并绑定 ${driverLabel} 连接`
          : `${driverLabel} 连接配置已保存`,
      );
      const nextDb =
        driverId === 'postgres' ? updated.postgres?.database : updated.mysql.database;
      onSaved(updated, nextDb);
    } catch (err) {
      onNotify(`保存配置失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingConfig(false);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      testId={`dialog-${driverId}-config`}
      title={`${driverLabel} 连接配置 · ${asset.name}`}
      description={
        driverId === 'sqlite'
          ? '配置本机 SQLite 文件路径，或指定远端 SSH 主机资产 ID 以经 SFTP 透明拉取与回传'
          : asset.host_node_id
            ? `此资产经由 Link 节点代理，将自动通过加密 PeerLink 隧道连接内网 ${driverLabel}`
            : `配置目标 ${driverLabel} 实例地址、端口及账号密码`
      }
      className="max-w-md"
    >
      <form onSubmit={handleSaveConfig} className="space-y-3">
        {driverId === 'sqlite' ? (
          <>
            <div className="space-y-1">
              <Label className="text-xs">SQLite 文件路径</Label>
              <Input
                value={formSqlitePath}
                onChange={(e) => setFormSqlitePath(e.target.value)}
                placeholder="/var/lib/app/data.db"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">远端 SSH 主机资产 ID（可选）</Label>
              <Input
                value={formSqliteSshAssetId}
                onChange={(e) => setFormSqliteSshAssetId(e.target.value)}
                placeholder="留空为服务端本机文件；填 SSH 资产 ID 则走 SFTP 自动同步"
                className="h-8 font-mono text-xs"
              />
            </div>
            <label className="flex cursor-pointer items-center gap-2 text-xs text-foreground/90">
              <input
                type="checkbox"
                checked={formSqliteReadOnly}
                onChange={(e) => setFormSqliteReadOnly(e.target.checked)}
                className="h-3.5 w-3.5 accent-primary"
              />
              <span>以只读模式打开数据库文件</span>
            </label>
          </>
        ) : (
          <>
            <div className="grid gap-3 sm:grid-cols-3">
              <div className="space-y-1 sm:col-span-2">
                <Label className="text-xs">主机地址</Label>
                <Input
                  value={formHost}
                  onChange={(e) => setFormHost(e.target.value)}
                  placeholder="127.0.0.1"
                  className="h-8 font-mono text-xs"
                  required
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">端口</Label>
                <Input
                  value={formPort}
                  onChange={(e) => setFormPort(e.target.value)}
                  placeholder={String(defaultPort)}
                  className="h-8 font-mono text-xs"
                />
              </div>
            </div>

            <div className="space-y-2.5 rounded-md border border-border/70 bg-muted/25 p-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-1.5">
                  {(
                    [
                      { id: 'credential', label: '从账号库选择' },
                      { id: 'manual', label: '手动填写账号密码' },
                    ] as const
                  ).map((mode) => (
                    <button
                      key={mode.id}
                      type="button"
                      onClick={() => {
                        setFormAuthMode(mode.id);
                        if (mode.id === 'credential') void onLoadCredentials();
                      }}
                      className={cn(
                        'rounded-full px-3 py-1 text-[11px] font-medium transition-all',
                        formAuthMode === mode.id
                          ? 'bg-primary text-primary-foreground shadow-sm'
                          : 'bg-muted text-muted-foreground hover:text-foreground',
                      )}
                    >
                      {mode.label}
                    </button>
                  ))}
                </div>
                {onOpenVault && (
                  <button
                    type="button"
                    onClick={() => {
                      onOpenChange(false);
                      onOpenVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    管理账号库
                  </button>
                )}
              </div>

              {formAuthMode === 'credential' ? (
                <div className="space-y-2">
                  <div className="flex items-center gap-1.5">
                    <Select
                      value={formCredentialId}
                      onChange={(e) => setFormCredentialId(e.target.value)}
                      className="h-8 flex-1 text-xs"
                    >
                      <option value="">
                        {scopedCreds.length > 0
                          ? `请选择 ${driverLabel} 账号凭据…`
                          : `暂无可用 ${driverLabel} 凭据（可切回手动并勾选保存）`}
                      </option>
                      {scopedCreds.map((c) => (
                        <option key={c.id} value={c.id}>
                          {formatCredentialOptionLabel(c)}
                        </option>
                      ))}
                    </Select>
                    <Button
                      type="button"
                      size="icon"
                      variant="outline"
                      className="h-8 w-8 shrink-0"
                      onClick={() => void onLoadCredentials()}
                      title="刷新账号库"
                    >
                      <RefreshCw className={cn('h-3.5 w-3.5', credsLoading && 'animate-spin')} />
                    </Button>
                  </div>
                  {selectedFormCred && (
                    <div className="space-y-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                      <div>
                        已选凭据 <strong className="font-semibold">{selectedFormCred.name}</strong> · 账号{' '}
                        <code className="font-mono">{selectedFormCred.username || defaultUser}</code>
                        {selectedFormCred.hasPassword ? ' · 密码由服务端安全解析' : ' · 未设置密码'}
                      </div>
                      {selectedFormCred.hasPassword && (
                        <SavedSecretReveal
                          label="查看凭据密码明文"
                          resetKey={`${selectedFormCred.id}:${open}`}
                          fetchSecret={() =>
                            opsApi
                              .revealCredential(accessKey, selectedFormCred.id)
                              .then((r) => r.password)
                          }
                          onNotify={onNotify}
                        />
                      )}
                    </div>
                  )}
                </div>
              ) : (
                <div className="space-y-2.5">
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">用户名</Label>
                      <Input
                        value={formUsername}
                        onChange={(e) => setFormUsername(e.target.value)}
                        placeholder={defaultUser}
                        className="h-8 font-mono text-xs"
                        required={formAuthMode === 'manual'}
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">
                        密码{activeDbConfigView?.hasPassword ? '（已保存，留空不变）' : ''}
                      </Label>
                      <Input
                        type="password"
                        value={formPassword}
                        onChange={(e) => setFormPassword(e.target.value)}
                        placeholder={activeDbConfigView?.hasPassword ? '••••••••' : '输入数据库密码'}
                        className="h-8 text-xs"
                      />
                      {activeDbConfigView?.hasPassword && (
                        <SavedSecretReveal
                          resetKey={`${asset.id}:${driverId}:${open}`}
                          fetchSecret={() =>
                            opsApi
                              .revealAssetConfigSecrets(accessKey, asset.id)
                              .then((r) =>
                                driverId === 'postgres' ? r.postgresPassword : r.mysqlPassword,
                              )
                          }
                          onNotify={onNotify}
                        />
                      )}
                    </div>
                  </div>
                  <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                    <input
                      type="checkbox"
                      checked={saveToVault}
                      onChange={(e) => setSaveToVault(e.target.checked)}
                      className="h-3.5 w-3.5 accent-primary"
                    />
                    <span>同时保存到账号与密钥库（下次可直接选用）</span>
                  </label>
                  {saveToVault && (
                    <Input
                      value={vaultCredName}
                      onChange={(e) => setVaultCredName(e.target.value)}
                      placeholder={`凭据名称，默认：${driverLabel} · ${asset.name}`}
                      className="h-8 text-xs"
                    />
                  )}
                </div>
              )}
            </div>

            <div className="space-y-1">
              <Label className="text-xs">默认数据库（可选）</Label>
              <Input
                value={formDatabase}
                onChange={(e) => setFormDatabase(e.target.value)}
                placeholder="留空连接后可自由切换所有库"
                className="h-8 font-mono text-xs"
              />
            </div>

            <label className="flex cursor-pointer items-center gap-2 text-xs text-foreground/90">
              <input
                type="checkbox"
                checked={formTls}
                onChange={(e) => setFormTls(e.target.checked)}
                className="h-3.5 w-3.5 accent-primary"
              />
              <span>强制 TLS 加密连接</span>
            </label>
          </>
        )}

        {testResult && (
          <div
            className={cn(
              'rounded-md border px-3 py-2 text-xs',
              testResult.ok
                ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                : 'border-destructive/40 bg-destructive/10 text-destructive',
            )}
          >
            {testResult.message}
            {testResult.ok ? ` (${testResult.latencyMs}ms)` : ''}
          </div>
        )}

        <div className="flex items-center justify-between pt-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={testingConn}
            aria-label={`测试 ${asset.name} 连接`}
            data-testid="conn-test"
            onClick={() => void handleTestConnection()}
          >
            {testingConn ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
            测试连接
          </Button>
          <div className="flex gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              data-testid="conn-cancel"
              onClick={() => onOpenChange(false)}
            >
              取消
            </Button>
            <Button
              type="submit"
              size="sm"
              className="h-8 text-xs"
              data-testid="conn-save"
              disabled={savingConfig}
            >
              {savingConfig ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
              保存并连接
            </Button>
          </div>
        </div>
      </form>
    </Dialog>
  );
}
