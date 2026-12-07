import * as React from 'react';
import { Loader2, Sparkles, Trash2 } from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type DriverTestResult,
  type MfaPrimaryAuth,
  type OpsAssetRef,
  type OpsCredentialView,
  type SshAuthKind,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { SshAuthFields, type SshAuthFormState } from '../SshAuthFields';
import type { HighlightRule, TriggerRule } from '../SshTerminalUtils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import type { PendingAuthChallenge } from './types';

// ── 1. SSH Connection Settings Dialog ──

export interface SshConfigDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  asset: OpsAssetRef;
  allSshAssets: OpsAssetRef[];
  accessKey: string;
  configView: AssetOpsConfigView | null;
  credentials: OpsCredentialView[];
  onLoadCredentials: () => Promise<void>;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onConfigSaved: (updated: AssetOpsConfigView) => void;
  onOpenVault?: () => void;
}

export function SshConfigDialog({
  open,
  onOpenChange,
  asset,
  allSshAssets,
  accessKey,
  configView,
  credentials,
  onLoadCredentials,
  onNotify,
  onConfigSaved,
  onOpenVault,
}: SshConfigDialogProps) {
  const [formHost, setFormHost] = React.useState('');
  const [formPort, setFormPort] = React.useState('22');
  const [formAuth, setFormAuth] = React.useState<SshAuthFormState>({
    username: 'root',
    authKind: 'password',
    password: '',
    privateKey: '',
    passphrase: '',
    mfaPrimaryAuth: 'password',
    totpSecret: '',
    oneTimeCode: '',
    credentialId: '',
  });
  const [formDefaultDir, setFormDefaultDir] = React.useState('');
  const [formJumpHostId, setFormJumpHostId] = React.useState('');
  const [testingConn, setTestingConn] = React.useState(false);
  const [testResult, setTestResult] = React.useState<DriverTestResult | null>(null);
  const [savingConfig, setSavingConfig] = React.useState(false);

  const jumpHostCandidates = React.useMemo(
    () => allSshAssets.filter((a) => a.id !== asset.id),
    [allSshAssets, asset.id],
  );

  React.useEffect(() => {
    if (!configView) return;
    setFormHost(configView.ssh.host);
    setFormPort(String(configView.ssh.port || 22));
    const ak: SshAuthKind =
      configView.ssh.authKind === 'private_key' ||
      configView.ssh.authKind === 'mfa' ||
      configView.ssh.authKind === 'credential' ||
      configView.ssh.authKind === 'none'
        ? configView.ssh.authKind
        : 'password';
    const mfaPrimary: MfaPrimaryAuth =
      configView.ssh.mfaPrimaryAuth === 'private_key' ||
      configView.ssh.mfaPrimaryAuth === 'keyboard_interactive'
        ? configView.ssh.mfaPrimaryAuth
        : 'password';
    setFormAuth({
      username: configView.ssh.username || 'root',
      authKind: ak,
      password: '',
      privateKey: '',
      passphrase: '',
      mfaPrimaryAuth: mfaPrimary,
      totpSecret: '',
      oneTimeCode: '',
      credentialId: configView.ssh.credentialId || '',
    });
    setFormDefaultDir(configView.ssh.defaultDir || '');
    setFormJumpHostId(configView.ssh.jumpHostAssetId || '');
  }, [configView]);

  React.useEffect(() => {
    if (open) setTestResult(null);
  }, [open]);

  const buildPatchFromForm = (includeOneTimeCode: boolean) => ({
    host: formHost.trim(),
    port: Number(formPort) || 22,
    username: formAuth.username.trim(),
    authKind: formAuth.authKind,
    password: formAuth.password || undefined,
    privateKey: formAuth.privateKey.trim() || undefined,
    passphrase: formAuth.passphrase || undefined,
    mfaPrimaryAuth: formAuth.mfaPrimaryAuth,
    totpSecret: formAuth.totpSecret.trim() || undefined,
    credentialId: formAuth.credentialId,
    oneTimeCode: includeOneTimeCode ? formAuth.oneTimeCode.trim() || undefined : undefined,
    defaultDir: formDefaultDir.trim(),
    jumpHostAssetId: formJumpHostId,
  });

  const handleTestSsh = async () => {
    setTestingConn(true);
    setTestResult(null);
    try {
      const res = await opsApi.testConnection(accessKey, asset.id, {
        kind: 'ssh',
        ssh: buildPatchFromForm(true),
      });
      setTestResult(res);
      onNotify(res.message);
    } catch (err) {
      const msg = formatOpsError(err);
      setTestResult({
        ok: false,
        latencyMs: 0,
        message: msg,
        viaTunnel: Boolean(asset.host_node_id || formJumpHostId),
      });
      onNotify(msg, 'error');
    } finally {
      setTestingConn(false);
    }
  };

  const handleSaveConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingConfig(true);
    try {
      const updated = await opsApi.saveConfig(accessKey, asset.id, {
        ssh: buildPatchFromForm(false),
      });
      setFormAuth((prev) => ({
        ...prev,
        password: '',
        privateKey: '',
        passphrase: '',
        totpSecret: '',
        oneTimeCode: '',
      }));
      onOpenChange(false);
      onNotify('SSH 连接配置已保存，正在重连…');
      onConfigSaved(updated);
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
      testId="dialog-ssh-config"
      title={`SSH 连接配置 · ${asset.name}`}
      description={
        asset.host_node_id
          ? '此资产经由 Link 节点代理，默认连接该节点的 127.0.0.1:22（也可配置 SSH 跳板机）'
          : '配置目标 SSH 主机地址、端口、认证方式（密码 / 私钥 / MFA/2FA / 凭据）及跳板机'
      }
      className="max-w-lg"
    >
      <form onSubmit={handleSaveConfig} className="space-y-3">
        <div className="grid gap-3 sm:grid-cols-3">
          <div className="space-y-1 sm:col-span-2">
            <Label className="text-xs">主机地址</Label>
            <Input
              value={formHost}
              onChange={(e) => setFormHost(e.target.value)}
              placeholder={asset.host_node_id ? '127.0.0.1' : '192.168.1.10'}
              className="h-8 font-mono text-xs"
              required
            />
          </div>
          <div className="space-y-1">
            <Label className="text-xs">SSH 端口</Label>
            <Input
              value={formPort}
              onChange={(e) => setFormPort(e.target.value)}
              placeholder="22"
              className="h-8 font-mono text-xs"
            />
          </div>
        </div>

        <SshAuthFields
          accessKey={accessKey}
          assetId={asset.id}
          value={formAuth}
          saved={{
            hasPassword: configView?.ssh.hasPassword,
            hasPrivateKey: configView?.ssh.hasPrivateKey,
            hasPassphrase: configView?.ssh.hasPassphrase,
            hasTotpSecret: configView?.ssh.hasTotpSecret,
          }}
          onChange={(patch) => setFormAuth((prev) => ({ ...prev, ...patch }))}
          showOneTimeCode
          onNotify={onNotify}
          credentials={credentials}
          onCredentialsReload={() => void onLoadCredentials()}
          onOpenVault={onOpenVault}
        />

        <div className="grid gap-3 sm:grid-cols-2">
          <div className="space-y-1">
            <Label className="text-xs">默认 SFTP 目录（可选）</Label>
            <Input
              value={formDefaultDir}
              onChange={(e) => setFormDefaultDir(e.target.value)}
              placeholder="留空默认家目录"
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="space-y-1">
            <Label className="text-xs">SSH 跳板机 / Bastion（可选）</Label>
            <Select
              value={formJumpHostId}
              onChange={(e) => setFormJumpHostId(e.target.value)}
              className="h-8 text-xs"
            >
              <option value="">直连 / 走资产默认路由</option>
              {jumpHostCandidates.map((cand) => (
                <option key={cand.id} value={cand.id}>
                  经由 {cand.name}
                </option>
              ))}
            </Select>
          </div>
        </div>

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
            aria-label={`测试 ${asset.name} SSH 连接`}
            data-testid="conn-test"
            onClick={() => void handleTestSsh()}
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

// ── 2. One-Click Public Key Deploy (ssh-copy-id) Dialog ──

export interface SshDeployKeyDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  asset: OpsAssetRef;
  accessKey: string;
  configView: AssetOpsConfigView | null;
  credentials: OpsCredentialView[];
  onLoadCredentials: () => Promise<void>;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onSwitchedAuth: () => Promise<void>;
}

export function SshDeployKeyDialog({
  open,
  onOpenChange,
  asset,
  accessKey,
  configView,
  credentials,
  onLoadCredentials,
  onNotify,
  onSwitchedAuth,
}: SshDeployKeyDialogProps) {
  const keyCredentials = React.useMemo(
    () => credentials.filter((c) => c.hasPrivateKey),
    [credentials],
  );
  const [deployCredId, setDeployCredId] = React.useState('');
  const [deploySwitchAuth, setDeploySwitchAuth] = React.useState(true);
  const [deployBusy, setDeployBusy] = React.useState(false);

  React.useEffect(() => {
    if (open) {
      setDeployCredId(keyCredentials[0]?.id || '');
    }
  }, [open, keyCredentials]);

  const handleDeployExistingCred = async () => {
    if (!deployCredId) {
      onNotify('请选择一个含私钥的 SSH 凭据', 'error');
      return;
    }
    setDeployBusy(true);
    try {
      const res = await opsApi.sshDeployKey(accessKey, asset.id, {
        credentialId: deployCredId,
        switchAuth: deploySwitchAuth,
      });
      onNotify(res.message);
      onOpenChange(false);
      if (deploySwitchAuth) {
        await onSwitchedAuth();
      }
    } catch (err) {
      onNotify(`部署公钥失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setDeployBusy(false);
    }
  };

  const handleGenerateAndDeploy = async () => {
    setDeployBusy(true);
    try {
      const kp = await opsApi.sshKeygen(accessKey, {
        algorithm: 'ed25519',
        comment: `${asset.name}@astmora-link`,
      });
      const created = await opsApi.createCredential(accessKey, {
        name: `${asset.name} Ed25519 免密密钥`,
        authKind: 'private_key',
        username: configView?.ssh.username || 'root',
        privateKey: kp.privateKey,
        note: `自动生成并部署 (${kp.fingerprint})`,
      });
      await onLoadCredentials();
      const res = await opsApi.sshDeployKey(accessKey, asset.id, {
        credentialId: created.id,
        switchAuth: deploySwitchAuth,
      });
      onNotify(`${res.message}（凭据「${created.name}」已保存到凭据库）`);
      onOpenChange(false);
      if (deploySwitchAuth) {
        await onSwitchedAuth();
      }
    } catch (err) {
      onNotify(`自动生成并部署失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setDeployBusy(false);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      testId="dialog-ssh-deploy-key"
      title={`一键免密部署 (ssh-copy-id) · ${asset.name}`}
      description="自动将公钥写入远端 ~/.ssh/authorized_keys（0700/0600 幂等写入），可一键切换私钥免密登录"
      className="max-w-md"
    >
      <div className="space-y-3 text-xs">
        <div className="space-y-1.5 rounded-lg border bg-emerald-500/5 p-3">
          <div className="font-medium">方式一：自动生成全新 Ed25519 密钥并部署（最省心）</div>
          <p className="text-[11px] text-muted-foreground">
            自动生成 OpenSSH Ed25519 密钥对、存入「凭据库」，并将公钥写入当前服务器。
          </p>
          <Button
            type="button"
            size="sm"
            className="h-8 text-xs"
            disabled={deployBusy}
            data-testid="ssh-deploy-generate"
            onClick={() => void handleGenerateAndDeploy()}
          >
            {deployBusy ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Sparkles className="h-3.5 w-3.5" />
            )}
            一键生成 Ed25519 并部署免密
          </Button>
        </div>

        <div className="space-y-2 rounded-lg border bg-muted/20 p-3">
          <div className="font-medium">方式二：部署「凭据库」中已有的私钥凭据</div>
          {keyCredentials.length === 0 ? (
            <div className="text-[11px] text-muted-foreground">
              凭据库中暂无含私钥的凭据，可直接使用上方「方式一」一键生成。
            </div>
          ) : (
            <div className="flex gap-2">
              <Select
                value={deployCredId}
                onChange={(e) => setDeployCredId(e.target.value)}
                className="h-8 flex-1 text-xs"
              >
                {keyCredentials.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name} ({c.username || '通用'})
                  </option>
                ))}
              </Select>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                disabled={deployBusy || !deployCredId}
                data-testid="ssh-deploy-existing"
                onClick={() => void handleDeployExistingCred()}
              >
                部署公钥
              </Button>
            </div>
          )}
        </div>

        <label className="flex cursor-pointer items-center gap-2 text-xs">
          <input
            type="checkbox"
            checked={deploySwitchAuth}
            onChange={(e) => setDeploySwitchAuth(e.target.checked)}
            className="accent-primary"
          />
          <span>部署成功后自动将此主机认证方式切换为该密钥凭据并重连</span>
        </label>
      </div>
    </Dialog>
  );
}

// ── 3. Highlight Rules Dialog ──

export interface SshHighlightRulesDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  highlightEnabled: boolean;
  onToggleHighlightEnabled: (enabled: boolean) => void;
  highlightRules: HighlightRule[];
  onChangeHighlightRules: React.Dispatch<React.SetStateAction<HighlightRule[]>>;
}

export function SshHighlightRulesDialog({
  open,
  onOpenChange,
  highlightEnabled,
  onToggleHighlightEnabled,
  highlightRules,
  onChangeHighlightRules,
}: SshHighlightRulesDialogProps) {
  const [newHlLabel, setNewHlLabel] = React.useState('');
  const [newHlPattern, setNewHlPattern] = React.useState('');
  const [newHlColor, setNewHlColor] = React.useState<HighlightRule['color']>('red');

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="日志关键词正则高亮 (Highlight Sets)"
      description="实时对终端日志流着色（自动跳过 vim / htop 等全屏 TUI 程序）"
      className="max-w-lg"
    >
      <div className="space-y-3 text-xs">
        <label className="flex cursor-pointer items-center justify-between rounded-md border bg-muted/20 px-3 py-2">
          <span className="font-medium">开启终端实时关键词高亮</span>
          <input
            type="checkbox"
            checked={highlightEnabled}
            onChange={(e) => onToggleHighlightEnabled(e.target.checked)}
            className="h-4 w-4 accent-primary"
          />
        </label>

        <div className="max-h-52 space-y-1.5 overflow-y-auto">
          {highlightRules.map((r) => (
            <div
              key={r.id}
              className="flex items-center justify-between gap-2 rounded-md border bg-card px-2.5 py-1.5"
            >
              <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-2">
                <input
                  type="checkbox"
                  checked={r.enabled}
                  onChange={(e) =>
                    onChangeHighlightRules((prev) =>
                      prev.map((x) => (x.id === r.id ? { ...x, enabled: e.target.checked } : x)),
                    )
                  }
                  className="accent-primary"
                />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <span className="font-medium">{r.label}</span>
                    <Badge variant="outline" className="text-[10px]">
                      {r.color}
                    </Badge>
                  </div>
                  <div className="truncate font-mono text-[10px] text-muted-foreground">
                    {r.pattern}
                  </div>
                </div>
              </label>
              <button
                type="button"
                onClick={() => onChangeHighlightRules((prev) => prev.filter((x) => x.id !== r.id))}
                className="rounded p-1 text-muted-foreground hover:text-destructive"
              >
                <Trash2 className="h-3.5 w-3.5" />
              </button>
            </div>
          ))}
        </div>

        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!newHlLabel.trim() || !newHlPattern.trim()) return;
            onChangeHighlightRules((prev) => [
              ...prev,
              {
                id: `hl-${Date.now()}`,
                label: newHlLabel.trim(),
                pattern: newHlPattern.trim(),
                color: newHlColor,
                enabled: true,
              },
            ]);
            setNewHlLabel('');
            setNewHlPattern('');
          }}
          className="grid gap-2 border-t pt-2.5 sm:grid-cols-6"
        >
          <Input
            value={newHlLabel}
            onChange={(e) => setNewHlLabel(e.target.value)}
            placeholder="规则名"
            className="h-7 text-xs sm:col-span-2"
          />
          <Input
            value={newHlPattern}
            onChange={(e) => setNewHlPattern(e.target.value)}
            placeholder="正则表达式"
            className="h-7 font-mono text-xs sm:col-span-2"
          />
          <Select
            value={newHlColor}
            onChange={(e) => setNewHlColor(e.target.value as HighlightRule['color'])}
            className="h-7 text-xs"
          >
            <option value="red">红</option>
            <option value="amber">黄</option>
            <option value="green">绿</option>
            <option value="cyan">青</option>
            <option value="magenta">紫</option>
            <option value="blue">蓝</option>
          </Select>
          <Button type="submit" size="sm" className="h-7 text-xs">
            添加
          </Button>
        </form>
      </div>
    </Dialog>
  );
}

// ── 4. Auto-Response Triggers Dialog ──

export interface SshTriggerRulesDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  triggersEnabled: boolean;
  onToggleTriggersEnabled: (enabled: boolean) => void;
  triggerRules: TriggerRule[];
  onChangeTriggerRules: React.Dispatch<React.SetStateAction<TriggerRule[]>>;
}

export function SshTriggerRulesDialog({
  open,
  onOpenChange,
  triggersEnabled,
  onToggleTriggersEnabled,
  triggerRules,
  onChangeTriggerRules,
}: SshTriggerRulesDialogProps) {
  const [newTrigLabel, setNewTrigLabel] = React.useState('');
  const [newTrigPattern, setNewTrigPattern] = React.useState('');
  const [newTrigResp, setNewTrigResp] = React.useState('');

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="自动触发器 (Expect / Triggers)"
      description="终端输出命中正则或关键字时自动发送预设响应（每条规则内置 2.5s 防循环冷却）"
      className="max-w-lg"
    >
      <div className="space-y-3 text-xs">
        <label className="flex cursor-pointer items-center justify-between rounded-md border bg-muted/20 px-3 py-2">
          <span className="font-medium">启用终端自动触发器</span>
          <input
            type="checkbox"
            checked={triggersEnabled}
            onChange={(e) => onToggleTriggersEnabled(e.target.checked)}
            className="h-4 w-4 accent-primary"
          />
        </label>

        <div className="max-h-52 space-y-1.5 overflow-y-auto">
          {triggerRules.map((t) => (
            <div
              key={t.id}
              className="flex items-center justify-between gap-2 rounded-md border bg-card px-2.5 py-1.5"
            >
              <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-2">
                <input
                  type="checkbox"
                  checked={t.enabled}
                  onChange={(e) =>
                    onChangeTriggerRules((prev) =>
                      prev.map((x) => (x.id === t.id ? { ...x, enabled: e.target.checked } : x)),
                    )
                  }
                  className="accent-primary"
                />
                <div className="min-w-0 flex-1">
                  <div className="font-medium">{t.label}</div>
                  <div className="truncate font-mono text-[10px] text-muted-foreground">
                    匹配: {t.pattern} → 发送: {t.response || '(回车)'}
                  </div>
                </div>
              </label>
              <button
                type="button"
                onClick={() => onChangeTriggerRules((prev) => prev.filter((x) => x.id !== t.id))}
                className="rounded p-1 text-muted-foreground hover:text-destructive"
              >
                <Trash2 className="h-3.5 w-3.5" />
              </button>
            </div>
          ))}
        </div>

        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!newTrigLabel.trim() || !newTrigPattern.trim()) return;
            onChangeTriggerRules((prev) => [
              ...prev,
              {
                id: `tr-${Date.now()}`,
                label: newTrigLabel.trim(),
                pattern: newTrigPattern.trim(),
                response: newTrigResp,
                sendEnter: true,
                enabled: true,
              },
            ]);
            setNewTrigLabel('');
            setNewTrigPattern('');
            setNewTrigResp('');
          }}
          className="grid gap-2 border-t pt-2.5 sm:grid-cols-6"
        >
          <Input
            value={newTrigLabel}
            onChange={(e) => setNewTrigLabel(e.target.value)}
            placeholder="规则名"
            className="h-7 text-xs sm:col-span-2"
          />
          <Input
            value={newTrigPattern}
            onChange={(e) => setNewTrigPattern(e.target.value)}
            placeholder="匹配关键字/正则"
            className="h-7 font-mono text-xs sm:col-span-2"
          />
          <Input
            value={newTrigResp}
            onChange={(e) => setNewTrigResp(e.target.value)}
            placeholder="回复内容"
            className="h-7 font-mono text-xs"
          />
          <Button type="submit" size="sm" className="h-7 text-xs">
            添加
          </Button>
        </form>
      </div>
    </Dialog>
  );
}

// ── 5. Real-Time Interactive MFA/2FA Challenge Dialog ──

export interface SshMfaChallengeDialogProps {
  assetName: string;
  pendingChallenge: PendingAuthChallenge | null;
}

export function SshMfaChallengeDialog({
  assetName,
  pendingChallenge,
}: SshMfaChallengeDialogProps) {
  const [challengeAnswers, setChallengeAnswers] = React.useState<string[]>([]);

  React.useEffect(() => {
    setChallengeAnswers(pendingChallenge ? pendingChallenge.prompts.map(() => '') : []);
  }, [pendingChallenge]);

  return (
    <Dialog
      open={Boolean(pendingChallenge)}
      onOpenChange={(open) => {
        if (!open && pendingChallenge) pendingChallenge.cancel();
      }}
      title={pendingChallenge?.name || 'SSH MFA/2FA 二次验证'}
      description={
        pendingChallenge?.instructions ||
        `目标主机 ${assetName} 要求输入动态验证码（Keyboard-Interactive）`
      }
      className="max-w-sm"
    >
      {pendingChallenge && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            pendingChallenge.submit(challengeAnswers);
          }}
          className="space-y-3"
        >
          {pendingChallenge.prompts.map((p, idx) => (
            <div key={idx} className="space-y-1">
              <Label className="font-mono text-xs">
                {p.prompt.trim() || `验证输入 #${idx + 1}`}
              </Label>
              <Input
                autoFocus={idx === 0}
                type={p.echo ? 'text' : 'password'}
                value={challengeAnswers[idx] || ''}
                onChange={(e) => {
                  const val = e.target.value;
                  setChallengeAnswers((prev) => {
                    const next = [...prev];
                    next[idx] = val;
                    return next;
                  });
                }}
                placeholder="请输入 6 位动态码或验证响应"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
          ))}
          <div className="flex justify-end gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              data-testid="ssh-mfa-cancel"
              onClick={() => pendingChallenge.cancel()}
            >
              取消连接
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" data-testid="ssh-mfa-submit">
              提交验证
            </Button>
          </div>
        </form>
      )}
    </Dialog>
  );
}
