import * as React from 'react';
import {
  Check,
  Copy,
  Download,
  KeyRound,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Trash2,
  Upload,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type GeneratedSshKeypair,
  type MfaPrimaryAuth,
  type OpsCredentialView,
  type SaveOpsCredentialInput,
  type SshAuthKind,
  type TotpPreviewResult,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label } from './ui/input';
import { SavedSecretReveal } from './ui/SavedSecretReveal';

export interface SshAuthFormState {
  username: string;
  authKind: SshAuthKind;
  password: string;
  privateKey: string;
  passphrase: string;
  mfaPrimaryAuth: MfaPrimaryAuth;
  totpSecret: string;
  oneTimeCode: string;
  credentialId: string;
}

export interface SshAuthSavedFlags {
  hasPassword?: boolean;
  hasPrivateKey?: boolean;
  hasPassphrase?: boolean;
  hasTotpSecret?: boolean;
}

interface SshAuthFieldsProps {
  accessKey: string;
  assetId?: string;
  value: SshAuthFormState;
  saved?: SshAuthSavedFlags;
  onChange: (patch: Partial<SshAuthFormState>) => void;
  showOneTimeCode?: boolean;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  credentials?: OpsCredentialView[];
  onCredentialsReload?: () => void;
  onOpenVault?: () => void;
}

const AUTH_PILLS: Array<{ id: SshAuthKind; label: string }> = [
  { id: 'password', label: '密码' },
  { id: 'private_key', label: '私钥' },
  { id: 'mfa', label: 'MFA/2FA' },
  { id: 'credential', label: '凭据' },
];

const CRED_AUTH_PILLS: Array<{ id: 'password' | 'private_key' | 'mfa'; label: string }> = [
  { id: 'password', label: '密码' },
  { id: 'private_key', label: '私钥' },
  { id: 'mfa', label: 'MFA/2FA' },
];

function authKindBadgeLabel(kind: string, mfaPrimary?: string): string {
  if (kind === 'private_key') return '私钥';
  if (kind === 'mfa') {
    if (mfaPrimary === 'private_key') return '私钥 + 2FA';
    if (mfaPrimary === 'keyboard_interactive') return '交互式 2FA';
    return '密码 + 2FA';
  }
  return '密码';
}

function readLocalKeyFile(onRead: (text: string) => void) {
  const input = document.createElement('input');
  input.type = 'file';
  input.accept = '.pem,.key,.ppk,id_rsa,id_ed25519,id_ecdsa,*';
  input.onchange = () => {
    const file = input.files?.[0];
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === 'string') {
        onRead(reader.result);
      }
    };
    reader.readAsText(file);
  };
  input.click();
}

export function SshAuthFields({
  accessKey,
  assetId,
  value,
  saved,
  onChange,
  showOneTimeCode = true,
  onNotify,
  credentials: externalCreds,
  onCredentialsReload,
  onOpenVault,
}: SshAuthFieldsProps) {
  const [internalCreds, setInternalCreds] = React.useState<OpsCredentialView[]>([]);
  const [credsLoading, setCredsLoading] = React.useState(false);
  const [managerOpen, setManagerOpen] = React.useState(false);
  const [managerInitialCreate, setManagerInitialCreate] = React.useState(false);

  // Live TOTP preview
  const [totpPreview, setTotpPreview] = React.useState<TotpPreviewResult | null>(null);
  const [totpError, setTotpError] = React.useState('');
  const [copiedTotp, setCopiedTotp] = React.useState(false);

  const creds = externalCreds ?? internalCreds;

  const fetchCreds = React.useCallback(async () => {
    if (!accessKey.trim()) return;
    if (onCredentialsReload) {
      onCredentialsReload();
      return;
    }
    setCredsLoading(true);
    try {
      const list = await opsApi.listCredentials(accessKey);
      setInternalCreds(list);
    } catch {
      // ignore
    } finally {
      setCredsLoading(false);
    }
  }, [accessKey, onCredentialsReload]);

  React.useEffect(() => {
    if (!externalCreds && accessKey.trim()) {
      void fetchCreds();
    }
  }, [externalCreds, accessKey, fetchCreds]);

  // Live TOTP code generator preview when in MFA tab and secret is entered or saved
  const canPreviewTotp =
    value.authKind === 'mfa' &&
    (Boolean(value.totpSecret.trim()) || (Boolean(saved?.hasTotpSecret) && Boolean(assetId)));

  const refreshTotpPreview = React.useCallback(async () => {
    if (!accessKey.trim() || !canPreviewTotp) {
      setTotpPreview(null);
      setTotpError('');
      return;
    }
    try {
      const res = await opsApi.previewTotp(
        accessKey,
        value.totpSecret.trim() ? { totpSecret: value.totpSecret.trim() } : { assetId },
      );
      setTotpPreview(res);
      setTotpError('');
    } catch (err) {
      setTotpPreview(null);
      setTotpError(formatOpsError(err));
    }
  }, [accessKey, assetId, canPreviewTotp, value.totpSecret]);

  React.useEffect(() => {
    if (!canPreviewTotp) {
      setTotpPreview(null);
      setTotpError('');
      return;
    }
    const debounce = window.setTimeout(() => {
      void refreshTotpPreview();
    }, 220);
    return () => window.clearTimeout(debounce);
  }, [canPreviewTotp, refreshTotpPreview]);

  React.useEffect(() => {
    if (!totpPreview || !canPreviewTotp) return;
    const timer = window.setInterval(() => {
      setTotpPreview((prev) => {
        if (!prev) return null;
        if (prev.remainingSeconds <= 1) {
          void refreshTotpPreview();
          return prev;
        }
        return { ...prev, remainingSeconds: prev.remainingSeconds - 1 };
      });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [totpPreview !== null, canPreviewTotp, refreshTotpPreview]);

  const selectedCred = creds.find((c) => c.id === value.credentialId) || null;

  return (
    <div className="space-y-3">
      {/* Username Field */}
      <div className="space-y-1.5">
        <Label className="text-xs">用户名</Label>
        <Input
          value={value.username}
          onChange={(e) => onChange({ username: e.target.value })}
          placeholder={
            value.authKind === 'credential' && selectedCred?.username
              ? `留空将使用凭据用户名 (${selectedCred.username})`
              : 'root'
          }
          className="h-8 font-mono text-xs"
        />
      </div>

      {/* 4-Pill Auth Mode Selector: 密码 | 私钥 | MFA/2FA | 凭据 */}
      <div className="flex flex-wrap items-center gap-2">
        {AUTH_PILLS.map((pill) => {
          const active = value.authKind === pill.id;
          return (
            <button
              key={pill.id}
              type="button"
              onClick={() => onChange({ authKind: pill.id })}
              className={cn(
                'rounded-full px-3.5 py-1 text-xs font-medium transition-all',
                active
                  ? 'bg-blue-500/15 text-blue-600 ring-1 ring-blue-500/45 shadow-sm dark:bg-blue-500/25 dark:text-blue-300 dark:ring-blue-400/50'
                  : 'bg-muted/80 text-muted-foreground hover:bg-muted hover:text-foreground',
              )}
            >
              {pill.label}
            </button>
          );
        })}
      </div>

      {/* Mode 1: Password */}
      {value.authKind === 'password' && (
        <div className="space-y-1">
          <Label className="text-xs">
            登录密码{saved?.hasPassword ? '（已保存，留空则保持不变）' : ''}
          </Label>
          <Input
            type="password"
            value={value.password}
            onChange={(e) => onChange({ password: e.target.value })}
            placeholder={saved?.hasPassword ? '••••••••' : '输入 SSH 密码'}
            className="h-8 text-xs"
          />
          {assetId && saved?.hasPassword && (
            <SavedSecretReveal
              label="查看已存密码明文"
              resetKey={`${assetId}:ssh-pw`}
              fetchSecret={() =>
                opsApi.revealAssetConfigSecrets(accessKey, assetId).then((r) => r.sshPassword)
              }
              onNotify={onNotify}
            />
          )}
        </div>
      )}

      {/* Mode 2: Private Key */}
      {value.authKind === 'private_key' && (
        <div className="space-y-2.5">
          <div className="space-y-1">
            <div className="flex items-center justify-between gap-2">
              <Label className="text-xs">
                SSH 私钥 (OpenSSH / PEM)
                {saved?.hasPrivateKey ? '（已保存，留空保持不变）' : ''}
              </Label>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-2 text-[11px]"
                onClick={() => readLocalKeyFile((text) => onChange({ privateKey: text }))}
              >
                <Upload className="h-3 w-3" />
                导入密钥文件
              </Button>
            </div>
            <textarea
              value={value.privateKey}
              onChange={(e) => onChange({ privateKey: e.target.value })}
              placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
              rows={4}
              className="w-full rounded-md border bg-background p-2 font-mono text-[11px] outline-none focus:ring-1 focus:ring-ring"
            />
          </div>
          <div className="space-y-1">
            <Label className="text-xs">
              私钥口令 Passphrase（可选）
              {saved?.hasPassphrase ? '（已保存，留空保持不变）' : ''}
            </Label>
            <Input
              type="password"
              value={value.passphrase}
              onChange={(e) => onChange({ passphrase: e.target.value })}
              placeholder={saved?.hasPassphrase ? '••••••••' : '无口令可留空'}
              className="h-8 text-xs"
            />
            {assetId && saved?.hasPassphrase && (
              <SavedSecretReveal
                label="查看已存私钥口令"
                resetKey={`${assetId}:ssh-pp`}
                fetchSecret={() =>
                  opsApi.revealAssetConfigSecrets(accessKey, assetId).then((r) => r.sshPassphrase)
                }
                onNotify={onNotify}
              />
            )}
          </div>
        </div>
      )}

      {/* Mode 3: MFA / 2FA */}
      {value.authKind === 'mfa' && (
        <div className="space-y-2.5 rounded-lg border border-blue-500/20 bg-blue-500/[0.03] p-3">
          <div className="space-y-1">
            <Label className="text-xs">首阶段认证方式</Label>
            <div className="flex flex-wrap gap-1.5">
              {(
                [
                  { id: 'password', label: '密码 + 2FA' },
                  { id: 'private_key', label: '私钥 + 2FA' },
                  { id: 'keyboard_interactive', label: '纯 Keyboard-Interactive' },
                ] as const
              ).map((opt) => (
                <button
                  key={opt.id}
                  type="button"
                  onClick={() => onChange({ mfaPrimaryAuth: opt.id })}
                  className={cn(
                    'rounded-md border px-2.5 py-1 text-[11px] transition-colors',
                    value.mfaPrimaryAuth === opt.id
                      ? 'border-blue-500/50 bg-blue-500/10 font-medium text-blue-600 dark:text-blue-300'
                      : 'border-border bg-background text-muted-foreground hover:text-foreground',
                  )}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>

          {value.mfaPrimaryAuth !== 'private_key' && (
            <div className="space-y-1">
              <Label className="text-xs">
                {value.mfaPrimaryAuth === 'keyboard_interactive'
                  ? '登录密码（可选，如服务器同时要求密码与动态码可填写）'
                  : `登录密码${saved?.hasPassword ? '（已保存，留空保持不变）' : ''}`}
              </Label>
              <Input
                type="password"
                value={value.password}
                onChange={(e) => onChange({ password: e.target.value })}
                placeholder={saved?.hasPassword ? '••••••••' : '输入 SSH 登录密码'}
                className="h-8 text-xs"
              />
              {assetId && saved?.hasPassword && (
                <SavedSecretReveal
                  label="查看已存密码明文"
                  resetKey={`${assetId}:ssh-mfa-pw`}
                  fetchSecret={() =>
                    opsApi.revealAssetConfigSecrets(accessKey, assetId).then((r) => r.sshPassword)
                  }
                  onNotify={onNotify}
                />
              )}
            </div>
          )}

          {value.mfaPrimaryAuth === 'private_key' && (
            <>
              <div className="space-y-1">
                <div className="flex items-center justify-between gap-2">
                  <Label className="text-xs">
                    SSH 私钥{saved?.hasPrivateKey ? '（已保存，留空保持不变）' : ''}
                  </Label>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => readLocalKeyFile((text) => onChange({ privateKey: text }))}
                  >
                    <Upload className="h-3 w-3" />
                    导入密钥文件
                  </Button>
                </div>
                <textarea
                  value={value.privateKey}
                  onChange={(e) => onChange({ privateKey: e.target.value })}
                  placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                  rows={3}
                  className="w-full rounded-md border bg-background p-2 font-mono text-[11px] outline-none focus:ring-1 focus:ring-ring"
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">私钥口令 Passphrase（可选）</Label>
                <Input
                  type="password"
                  value={value.passphrase}
                  onChange={(e) => onChange({ passphrase: e.target.value })}
                  placeholder={saved?.hasPassphrase ? '••••••••' : '无口令可留空'}
                  className="h-8 text-xs"
                />
                {assetId && saved?.hasPassphrase && (
                  <SavedSecretReveal
                    label="查看已存私钥口令"
                    resetKey={`${assetId}:ssh-mfa-pp`}
                    fetchSecret={() =>
                      opsApi
                        .revealAssetConfigSecrets(accessKey, assetId)
                        .then((r) => r.sshPassphrase)
                    }
                    onNotify={onNotify}
                  />
                )}
              </div>
            </>
          )}

          <div className="space-y-1">
            <Label className="text-xs">
              TOTP 密钥（可选，支持 Base32 或 otpauth:// 链接）
              {saved?.hasTotpSecret ? '（已保存，留空保持不变）' : ''}
            </Label>
            <Input
              value={value.totpSecret}
              onChange={(e) => onChange({ totpSecret: e.target.value })}
              placeholder={
                saved?.hasTotpSecret
                  ? '已保存 TOTP 密钥 · 留空保持不变或粘贴新密钥替换'
                  : '如 JBSWY3DPEHPK3PXP 或 otpauth://totp/...'
              }
              className="h-8 font-mono text-xs"
            />
            {assetId && saved?.hasTotpSecret && (
              <SavedSecretReveal
                label="查看已存 TOTP 明文"
                resetKey={`${assetId}:ssh-totp`}
                fetchSecret={() =>
                  opsApi.revealAssetConfigSecrets(accessKey, assetId).then((r) => r.sshTotpSecret)
                }
                onNotify={onNotify}
              />
            )}
            <p className="text-[10.5px] leading-relaxed text-muted-foreground">
              配置 TOTP 密钥后，终端 / SFTP / 监控 / 隧道将自动计算动态验证码；若留空（如使用短信或硬件令牌），打开终端时将自动弹出实时 2FA 输入框。
            </p>
          </div>

          {totpPreview && (
            <div className="flex items-center justify-between rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-xs">
              <div className="flex items-center gap-2">
                <ShieldCheck className="h-3.5 w-3.5 text-emerald-600 dark:text-emerald-400" />
                <span className="text-[11px] text-muted-foreground">当前 TOTP 动态码</span>
                <span className="font-mono text-sm font-semibold tracking-widest text-emerald-700 dark:text-emerald-300">
                  {totpPreview.code}
                </span>
              </div>
              <div className="flex items-center gap-2">
                <span className="font-mono text-[10.5px] text-muted-foreground">
                  {totpPreview.remainingSeconds}s
                </span>
                <button
                  type="button"
                  onClick={() => {
                    void navigator.clipboard.writeText(totpPreview.code);
                    setCopiedTotp(true);
                    window.setTimeout(() => setCopiedTotp(false), 1500);
                  }}
                  className="rounded p-1 text-muted-foreground hover:bg-background/60 hover:text-foreground"
                  title="复制当前动态码"
                >
                  {copiedTotp ? (
                    <Check className="h-3 w-3 text-emerald-500" />
                  ) : (
                    <Copy className="h-3 w-3" />
                  )}
                </button>
              </div>
            </div>
          )}

          {totpError && (
            <div className="rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-1 text-[11px] text-destructive">
              {totpError}
            </div>
          )}

          {showOneTimeCode && (
            <div className="space-y-1">
              <Label className="text-xs">本次测试动态验证码 OTP（可选，不保存）</Label>
              <Input
                value={value.oneTimeCode}
                onChange={(e) => onChange({ oneTimeCode: e.target.value })}
                placeholder="未配置 TOTP 密钥时，可在此输入当前 6 位动态码用于「测试连接」"
                className="h-8 font-mono text-xs"
              />
            </div>
          )}
        </div>
      )}

      {/* Mode 4: Reusable Saved Credential */}
      {value.authKind === 'credential' && (
        <div className="space-y-2 rounded-lg border bg-muted/20 p-3">
          <div className="flex items-center justify-between gap-2">
            <Label className="text-xs">选择已保存的 SSH 凭据</Label>
            <div className="flex items-center gap-1">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-6 px-2 text-[11px]"
                onClick={() => {
                  if (onOpenVault) {
                    onOpenVault();
                    return;
                  }
                  setManagerInitialCreate(true);
                  setManagerOpen(true);
                }}
              >
                <Plus className="h-3 w-3" />
                新建凭据
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-2 text-[11px]"
                onClick={() => {
                  if (onOpenVault) {
                    onOpenVault();
                    return;
                  }
                  setManagerInitialCreate(false);
                  setManagerOpen(true);
                }}
              >
                管理凭据
              </Button>
            </div>
          </div>

          {credsLoading && creds.length === 0 ? (
            <div className="flex items-center gap-2 py-3 text-xs text-muted-foreground">
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
              加载凭据库…
            </div>
          ) : creds.length === 0 ? (
            <div className="rounded-md border border-dashed bg-background/60 px-3 py-4 text-center text-xs text-muted-foreground">
              <div>暂无可复用的 SSH 凭据</div>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="mt-2 h-7 text-xs"
                onClick={() => {
                  if (onOpenVault) {
                    onOpenVault();
                    return;
                  }
                  setManagerInitialCreate(true);
                  setManagerOpen(true);
                }}
              >
                <Plus className="h-3 w-3" />
                创建第一个凭据
              </Button>
            </div>
          ) : (
            <div className="max-h-40 space-y-1.5 overflow-y-auto pr-0.5">
              {creds.map((cred) => {
                const selected = value.credentialId === cred.id;
                return (
                  <button
                    key={cred.id}
                    type="button"
                    onClick={() => {
                      const patch: Partial<SshAuthFormState> = { credentialId: cred.id };
                      if (cred.username && (!value.username.trim() || value.username === 'root')) {
                        patch.username = cred.username;
                      }
                      onChange(patch);
                    }}
                    className={cn(
                      'flex w-full items-center justify-between gap-2 rounded-md border px-2.5 py-2 text-left text-xs transition-colors',
                      selected
                        ? 'border-blue-500/60 bg-blue-500/10 text-foreground'
                        : 'border-border bg-background hover:bg-muted/50',
                    )}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <KeyRound className="h-3 w-3 shrink-0 text-blue-500" />
                        <span className="truncate font-medium">{cred.name}</span>
                        <Badge variant="secondary" className="text-[10px]">
                          {authKindBadgeLabel(cred.authKind, cred.mfaPrimaryAuth)}
                        </Badge>
                        {cred.hasTotpSecret && (
                          <Badge variant="outline" className="text-[10px] text-emerald-600 dark:text-emerald-400">
                            TOTP
                          </Badge>
                        )}
                      </div>
                      <div className="mt-0.5 truncate font-mono text-[10.5px] text-muted-foreground">
                        {cred.username ? `用户: ${cred.username}` : '未限定用户名'}
                        {cred.note ? ` · ${cred.note}` : ''}
                      </div>
                    </div>
                    {selected && <Check className="h-3.5 w-3.5 shrink-0 text-blue-500" />}
                  </button>
                );
              })}
            </div>
          )}

          {selectedCred && (selectedCred.hasPassword || selectedCred.hasPassphrase || selectedCred.hasTotpSecret) && (
            <div className="space-y-1.5 rounded-md border border-border/70 bg-background/70 px-2.5 py-2">
              {selectedCred.hasPassword && (
                <SavedSecretReveal
                  label={`查看凭据「${selectedCred.name}」密码明文`}
                  resetKey={`${selectedCred.id}:pw`}
                  fetchSecret={() =>
                    opsApi.revealCredential(accessKey, selectedCred.id).then((r) => r.password)
                  }
                  onNotify={onNotify}
                />
              )}
              {selectedCred.hasPassphrase && (
                <SavedSecretReveal
                  label={`查看凭据「${selectedCred.name}」私钥口令`}
                  resetKey={`${selectedCred.id}:pp`}
                  fetchSecret={() =>
                    opsApi.revealCredential(accessKey, selectedCred.id).then((r) => r.passphrase)
                  }
                  onNotify={onNotify}
                />
              )}
              {selectedCred.hasTotpSecret && (
                <SavedSecretReveal
                  label={`查看凭据「${selectedCred.name}」TOTP 密钥`}
                  resetKey={`${selectedCred.id}:totp`}
                  fetchSecret={() =>
                    opsApi.revealCredential(accessKey, selectedCred.id).then((r) => r.totpSecret)
                  }
                  onNotify={onNotify}
                />
              )}
            </div>
          )}

          {showOneTimeCode && selectedCred?.authKind === 'mfa' && !selectedCred.hasTotpSecret && (
            <div className="space-y-1 pt-1">
              <Label className="text-xs">本次测试动态验证码 OTP（可选，不保存）</Label>
              <Input
                value={value.oneTimeCode}
                onChange={(e) => onChange({ oneTimeCode: e.target.value })}
                placeholder="该凭据未保存 TOTP 密钥，测试连接时可输入当前 6 位动态码"
                className="h-8 font-mono text-xs"
              />
            </div>
          )}
        </div>
      )}

      {/* Embedded Reusable Credential Vault Manager Dialog (Server mode only) */}
      {!onOpenVault && (
        <SshCredentialManagerDialog
          open={managerOpen}
          onOpenChange={setManagerOpen}
          accessKey={accessKey}
          initialCreate={managerInitialCreate}
          credentials={creds}
          onChanged={async (createdOrUpdatedId) => {
            if (onCredentialsReload) {
              onCredentialsReload();
            } else {
              await fetchCreds();
            }
            if (createdOrUpdatedId) {
              onChange({ authKind: 'credential', credentialId: createdOrUpdatedId });
            }
          }}
          onNotify={onNotify}
        />
      )}
    </div>
  );
}

interface SshCredentialManagerDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  accessKey: string;
  initialCreate?: boolean;
  credentials: OpsCredentialView[];
  onChanged: (selectedId?: string) => void | Promise<void>;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
}

export function SshCredentialManagerDialog({
  open,
  onOpenChange,
  accessKey,
  initialCreate = false,
  credentials,
  onChanged,
  onNotify,
}: SshCredentialManagerDialogProps) {
  const [editingId, setEditingId] = React.useState<string | null>(null);
  const [creating, setCreating] = React.useState(false);

  const [name, setName] = React.useState('');
  const [username, setUsername] = React.useState('root');
  const [authKind, setAuthKind] = React.useState<'password' | 'private_key' | 'mfa'>('password');
  const [mfaPrimaryAuth, setMfaPrimaryAuth] = React.useState<MfaPrimaryAuth>('password');
  const [password, setPassword] = React.useState('');
  const [privateKey, setPrivateKey] = React.useState('');
  const [passphrase, setPassphrase] = React.useState('');
  const [totpSecret, setTotpSecret] = React.useState('');
  const [note, setNote] = React.useState('');
  const [saving, setSaving] = React.useState(false);
  const [errorText, setErrorText] = React.useState('');
  const [generatingKey, setGeneratingKey] = React.useState(false);
  const [generatedKp, setGeneratedKp] = React.useState<GeneratedSshKeypair | null>(null);
  const [copiedPub, setCopiedPub] = React.useState(false);

  const handleGenerateKeypair = async (algorithm: 'ed25519' | 'rsa4096') => {
    setGeneratingKey(true);
    setErrorText('');
    try {
      const kp = await opsApi.sshKeygen(accessKey, {
        algorithm,
        comment: `${username.trim() || 'mora'}@astmora-link`,
        passphrase: passphrase || undefined,
      });
      setPrivateKey(kp.privateKey);
      setGeneratedKp(kp);
      onNotify?.(`已生成 ${algorithm.toUpperCase()} 密钥对 (${kp.fingerprint})`);
    } catch (err) {
      setErrorText(formatOpsError(err));
    } finally {
      setGeneratingKey(false);
    }
  };

  const downloadPublicKey = (pub: string) => {
    const blob = new Blob([`${pub}\n`], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${(name.trim() || 'id_ed25519').replace(/\s+/g, '_')}.pub`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
  };

  const editingCred = credentials.find((c) => c.id === editingId) || null;

  const resetFormForCreate = React.useCallback(() => {
    setEditingId(null);
    setCreating(true);
    setName('');
    setUsername('root');
    setAuthKind('password');
    setMfaPrimaryAuth('password');
    setPassword('');
    setPrivateKey('');
    setPassphrase('');
    setTotpSecret('');
    setNote('');
    setErrorText('');
  }, []);

  const loadCredIntoForm = (cred: OpsCredentialView) => {
    setCreating(false);
    setEditingId(cred.id);
    setName(cred.name);
    setUsername(cred.username || '');
    setAuthKind(
      cred.authKind === 'private_key' || cred.authKind === 'mfa' ? cred.authKind : 'password',
    );
    setMfaPrimaryAuth(
      cred.mfaPrimaryAuth === 'private_key' || cred.mfaPrimaryAuth === 'keyboard_interactive'
        ? cred.mfaPrimaryAuth
        : 'password',
    );
    setPassword('');
    setPrivateKey('');
    setPassphrase('');
    setTotpSecret('');
    setNote(cred.note || '');
    setErrorText('');
  };

  React.useEffect(() => {
    if (!open) return;
    setErrorText('');
    if (initialCreate || credentials.length === 0) {
      resetFormForCreate();
    } else {
      setCreating(false);
      setEditingId(null);
    }
  }, [open, initialCreate, credentials.length, resetFormForCreate]);

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) {
      setErrorText('请填写凭据名称');
      return;
    }
    setSaving(true);
    setErrorText('');
    try {
      const payload: SaveOpsCredentialInput = {
        name: name.trim(),
        authKind,
        username: username.trim(),
        mfaPrimaryAuth,
        password: password || undefined,
        privateKey: privateKey.trim() || undefined,
        passphrase: passphrase || undefined,
        totpSecret: totpSecret.trim() || undefined,
        note: note.trim(),
      };
      const saved = editingId
        ? await opsApi.updateCredential(accessKey, editingId, payload)
        : await opsApi.createCredential(accessKey, payload);
      onNotify?.(editingId ? `已更新凭据「${saved.name}」` : `已创建凭据「${saved.name}」`);
      await onChanged(saved.id);
      setCreating(false);
      setEditingId(null);
      if (initialCreate) {
        onOpenChange(false);
      }
    } catch (err) {
      setErrorText(formatOpsError(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (cred: OpsCredentialView) => {
    if (!window.confirm(`确定删除凭据「${cred.name}」？引用该凭据的 SSH 主机需要重新选择认证方式。`)) {
      return;
    }
    try {
      await opsApi.deleteCredential(accessKey, cred.id);
      onNotify?.(`已删除凭据「${cred.name}」`);
      if (editingId === cred.id) {
        setEditingId(null);
      }
      await onChanged();
    } catch (err) {
      onNotify?.(`删除失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const showEditor = creating || Boolean(editingId);

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="SSH 凭据库"
      description="统一保存可复用的密码、私钥或 MFA/2FA 凭据，多台主机可一键引用"
      className="max-w-lg"
    >
      <div className="space-y-3 text-xs">
        {!showEditor ? (
          <>
            <div className="flex items-center justify-between">
              <span className="text-muted-foreground">共 {credentials.length} 条已保存凭据</span>
              <div className="flex items-center gap-1.5">
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-7 px-2 text-xs"
                  onClick={() => void onChanged()}
                >
                  <RefreshCw className="h-3 w-3" />
                </Button>
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  onClick={resetFormForCreate}
                >
                  <Plus className="h-3.5 w-3.5" />
                  新建凭据
                </Button>
              </div>
            </div>

            {credentials.length === 0 ? (
              <div className="rounded-lg border border-dashed py-8 text-center text-muted-foreground">
                暂无已保存凭据，点击右上角「新建凭据」添加
              </div>
            ) : (
              <div className="max-h-72 space-y-1.5 overflow-y-auto">
                {credentials.map((cred) => (
                  <div
                    key={cred.id}
                    className="flex items-center justify-between gap-2 rounded-md border bg-card px-3 py-2"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate font-medium">{cred.name}</span>
                        <Badge variant="secondary" className="text-[10px]">
                          {authKindBadgeLabel(cred.authKind, cred.mfaPrimaryAuth)}
                        </Badge>
                        {cred.hasTotpSecret && (
                          <Badge variant="outline" className="text-[10px] text-emerald-600 dark:text-emerald-400">
                            自动 TOTP
                          </Badge>
                        )}
                      </div>
                      <div className="mt-0.5 truncate font-mono text-[10.5px] text-muted-foreground">
                        {cred.username || '(未限定用户)'}
                        {cred.note ? ` · ${cred.note}` : ''}
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7"
                        onClick={() => loadCredIntoForm(cred)}
                        title="编辑凭据"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7 text-destructive hover:text-destructive"
                        onClick={() => void handleDelete(cred)}
                        title="删除凭据"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </>
        ) : (
          <form onSubmit={handleSave} className="space-y-3">
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1">
                <Label className="text-xs">凭据名称</Label>
                <Input
                  autoFocus
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="如：生产通用 Root 密钥"
                  className="h-8 text-xs"
                  required
                />
              </div>
              <div className="space-y-1">
                <Label className="text-xs">默认用户名（可选）</Label>
                <Input
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                  placeholder="root / ubuntu"
                  className="h-8 font-mono text-xs"
                />
              </div>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              {CRED_AUTH_PILLS.map((pill) => {
                const active = authKind === pill.id;
                return (
                  <button
                    key={pill.id}
                    type="button"
                    onClick={() => setAuthKind(pill.id)}
                    className={cn(
                      'rounded-full px-3.5 py-1 text-xs font-medium transition-all',
                      active
                        ? 'bg-blue-500/15 text-blue-600 ring-1 ring-blue-500/45 dark:bg-blue-500/25 dark:text-blue-300'
                        : 'bg-muted/80 text-muted-foreground hover:bg-muted hover:text-foreground',
                    )}
                  >
                    {pill.label}
                  </button>
                );
              })}
            </div>

            {authKind === 'mfa' && (
              <div className="flex flex-wrap gap-1.5">
                {(
                  [
                    { id: 'password', label: '密码 + 2FA' },
                    { id: 'private_key', label: '私钥 + 2FA' },
                    { id: 'keyboard_interactive', label: '纯 Keyboard-Interactive' },
                  ] as const
                ).map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => setMfaPrimaryAuth(opt.id)}
                    className={cn(
                      'rounded-md border px-2.5 py-1 text-[11px]',
                      mfaPrimaryAuth === opt.id
                        ? 'border-blue-500/50 bg-blue-500/10 font-medium text-blue-600 dark:text-blue-300'
                        : 'border-border bg-background text-muted-foreground',
                    )}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            )}

            {(authKind === 'password' ||
              (authKind === 'mfa' && mfaPrimaryAuth !== 'private_key')) && (
              <div className="space-y-1">
                <Label className="text-xs">
                  密码{editingCred?.hasPassword ? '（已保存，留空保持不变）' : ''}
                </Label>
                <Input
                  type="password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  placeholder={editingCred?.hasPassword ? '••••••••' : '输入 SSH 登录密码'}
                  className="h-8 text-xs"
                />
                {editingCred?.hasPassword && (
                  <SavedSecretReveal
                    label="查看已存密码明文"
                    resetKey={`${editingCred.id}:pw:${open}`}
                    fetchSecret={() =>
                      opsApi.revealCredential(accessKey, editingCred.id).then((r) => r.password)
                    }
                    onNotify={onNotify}
                  />
                )}
              </div>
            )}

            {(authKind === 'private_key' ||
              (authKind === 'mfa' && mfaPrimaryAuth === 'private_key')) && (
              <>
                <div className="space-y-1">
                  <div className="flex flex-wrap items-center justify-between gap-1">
                    <Label className="text-xs">
                      SSH 私钥{editingCred?.hasPrivateKey ? '（已保存，留空保持不变）' : ''}
                    </Label>
                    <div className="flex items-center gap-1">
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-6 px-2 text-[11px]"
                        disabled={generatingKey}
                        onClick={() => void handleGenerateKeypair('ed25519')}
                        title="纯 Rust 一键生成 Ed25519 OpenSSH 密钥对"
                      >
                        {generatingKey ? (
                          <Loader2 className="h-3 w-3 animate-spin" />
                        ) : (
                          <Sparkles className="h-3 w-3 text-sky-500" />
                        )}
                        Ed25519
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="h-6 px-2 text-[11px]"
                        disabled={generatingKey}
                        onClick={() => void handleGenerateKeypair('rsa4096')}
                        title="一键生成 RSA 4096 OpenSSH 密钥对"
                      >
                        RSA4096
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-6 px-2 text-[11px]"
                        onClick={() => readLocalKeyFile((text) => setPrivateKey(text))}
                      >
                        <Upload className="h-3 w-3" />
                        导入文件
                      </Button>
                    </div>
                  </div>
                  <textarea
                    value={privateKey}
                    onChange={(e) => setPrivateKey(e.target.value)}
                    placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                    rows={4}
                    className="w-full rounded-md border bg-background p-2 font-mono text-[11px] outline-none focus:ring-1 focus:ring-ring"
                  />
                  {generatedKp && (
                    <div className="space-y-1 rounded-md border border-emerald-500/30 bg-emerald-500/10 p-2 text-[11px]">
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-medium text-emerald-700 dark:text-emerald-300">
                          对应公钥 ({generatedKp.fingerprint})
                        </span>
                        <div className="flex items-center gap-1">
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            className="h-5 px-1.5 text-[10.5px]"
                            onClick={() => {
                              void navigator.clipboard.writeText(generatedKp.publicKey);
                              setCopiedPub(true);
                              window.setTimeout(() => setCopiedPub(false), 1500);
                            }}
                          >
                            {copiedPub ? <Check className="h-3 w-3 text-emerald-500" /> : <Copy className="h-3 w-3" />}
                            复制公钥
                          </Button>
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            className="h-5 px-1.5 text-[10.5px]"
                            onClick={() => downloadPublicKey(generatedKp.publicKey)}
                          >
                            <Download className="h-3 w-3" />
                            .pub
                          </Button>
                        </div>
                      </div>
                      <div className="truncate font-mono text-[10px] text-muted-foreground">
                        {generatedKp.publicKey}
                      </div>
                    </div>
                  )}
                </div>
                <div className="space-y-1">
                  <Label className="text-xs">私钥口令 Passphrase（可选）</Label>
                  <Input
                    type="password"
                    value={passphrase}
                    onChange={(e) => setPassphrase(e.target.value)}
                    placeholder={editingCred?.hasPassphrase ? '••••••••' : '无口令可留空'}
                    className="h-8 text-xs"
                  />
                  {editingCred?.hasPassphrase && (
                    <SavedSecretReveal
                      label="查看已存私钥口令"
                      resetKey={`${editingCred.id}:pp:${open}`}
                      fetchSecret={() =>
                        opsApi
                          .revealCredential(accessKey, editingCred.id)
                          .then((r) => r.passphrase)
                      }
                      onNotify={onNotify}
                    />
                  )}
                </div>
              </>
            )}

            {authKind === 'mfa' && (
              <div className="space-y-1">
                <Label className="text-xs">
                  TOTP 密钥（可选，Base32 或 otpauth://）
                  {editingCred?.hasTotpSecret ? '（已保存，留空保持不变）' : ''}
                </Label>
                <Input
                  value={totpSecret}
                  onChange={(e) => setTotpSecret(e.target.value)}
                  placeholder="JBSWY3DPEHPK3PXP 或 otpauth://totp/..."
                  className="h-8 font-mono text-xs"
                />
                {editingCred?.hasTotpSecret && (
                  <SavedSecretReveal
                    label="查看已存 TOTP 明文"
                    resetKey={`${editingCred.id}:totp:${open}`}
                    fetchSecret={() =>
                      opsApi.revealCredential(accessKey, editingCred.id).then((r) => r.totpSecret)
                    }
                    onNotify={onNotify}
                  />
                )}
              </div>
            )}

            <div className="space-y-1">
              <Label className="text-xs">备注（可选）</Label>
              <Input
                value={note}
                onChange={(e) => setNote(e.target.value)}
                placeholder="如：阿里云北京生产区通用"
                className="h-8 text-xs"
              />
            </div>

            {errorText && (
              <div className="rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-1.5 text-destructive">
                {errorText}
              </div>
            )}

            <div className="flex justify-end gap-2 pt-1">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => {
                  setCreating(false);
                  setEditingId(null);
                  if (initialCreate && credentials.length === 0) {
                    onOpenChange(false);
                  }
                }}
              >
                返回列表
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs" disabled={saving}>
                {saving ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
                {editingId ? '保存修改' : '创建并选用'}
              </Button>
            </div>
          </form>
        )}
      </div>
    </Dialog>
  );
}
