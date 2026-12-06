import { useEffect, useRef, useState } from 'react';
import { Check, Copy, Download, ExternalLink, Lock, Monitor } from 'lucide-react';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { SavedSecretReveal } from '../ui/SavedSecretReveal';
import {
  credentialSupportsScope,
  formatCredentialOptionLabel,
} from '../../lib/consoleHelpers';
import { formatOpsError, opsApi, type OpsCredentialView } from '../../lib/opsApi';
import type { AssetSummary, NativeRemoteOptions, RdpModalDefaults } from './types';

interface RdpLaunchModalProps {
  asset: AssetSummary | null;
  defaults?: RdpModalDefaults;
  initialError?: string;
  accessKey: string;
  isLanRemoteMode: boolean;
  clientIsLocal: boolean;
  hasNativeRdp: boolean;
  launchingNativeId: string | null;
  copiedId: string | null;
  vaultCredentials: OpsCredentialView[];
  onClose: () => void;
  onRefreshCredentials: (key?: string) => void;
  onOpenCredentialsVault: () => void;
  onLaunchNativeRdp: (
    asset: AssetSummary,
    opts: NativeRemoteOptions,
  ) => Promise<{ ok: boolean; error?: string }>;
  onCopyText: (id: string, value: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function RdpLaunchModal({
  asset,
  defaults,
  initialError,
  accessKey,
  isLanRemoteMode,
  clientIsLocal,
  hasNativeRdp,
  launchingNativeId,
  copiedId,
  vaultCredentials,
  onClose,
  onRefreshCredentials,
  onOpenCredentialsVault,
  onLaunchNativeRdp,
  onCopyText,
  onNotify,
}: RdpLaunchModalProps) {
  const [rdpPort, setRdpPort] = useState('3389');
  const [rdpCredentialId, setRdpCredentialId] = useState('');
  const [rdpUsername, setRdpUsername] = useState('');
  const [rdpPassword, setRdpPassword] = useState('');
  const [rdpDomain, setRdpDomain] = useState('');
  const [rdpFullscreen, setRdpFullscreen] = useState(false);
  const [rdpSaveToVault, setRdpSaveToVault] = useState(false);
  const [rdpVaultName, setRdpVaultName] = useState('');
  const [rdpError, setRdpError] = useState('');
  const rdpLoadSeqRef = useRef(0);

  useEffect(() => {
    if (!asset) return;
    const savedUser = localStorage.getItem(`moralink_rdp_user:${asset.id}`) || '';
    const savedDomain = localStorage.getItem(`moralink_rdp_domain:${asset.id}`) || '';
    const savedCredId = localStorage.getItem(`moralink_rdp_cred:${asset.id}`) || '';
    setRdpPort(defaults?.port || String(asset.target_port || 3389));
    setRdpCredentialId(defaults?.credentialId ?? savedCredId);
    setRdpUsername(defaults?.username ?? savedUser);
    setRdpDomain(defaults?.domain ?? savedDomain);
    setRdpPassword('');
    setRdpSaveToVault(false);
    setRdpVaultName('');
    setRdpError(initialError || '');

    const key = accessKey.trim();
    if (!key) return;
    onRefreshCredentials(key);
    const seq = ++rdpLoadSeqRef.current;
    void opsApi
      .getConfig(key, asset.id)
      .then((cfg) => {
        if (rdpLoadSeqRef.current !== seq) return;
        const rdp = cfg.rdp;
        if (!rdp) return;
        if (!defaults?.port && rdp.port) {
          setRdpPort(String(rdp.port));
        }
        if (defaults?.credentialId === undefined && rdp.credentialId) {
          setRdpCredentialId(rdp.credentialId);
        }
        if (defaults?.username === undefined && rdp.username) {
          setRdpUsername(rdp.username);
        }
        if (defaults?.domain === undefined && rdp.domain) {
          setRdpDomain(rdp.domain);
        }
        if (rdp.fullscreen) {
          setRdpFullscreen(true);
        }
      })
      .catch(() => {
        // ignore best-effort config fetch
      });
  }, [asset?.id, defaults, initialError]);

  function persistRdpPrefs(
    assetId: string,
    override?: { credentialId?: string; username?: string; domain?: string; port?: number },
  ) {
    const cid = override?.credentialId !== undefined ? override.credentialId : rdpCredentialId;
    const uname = (override?.username ?? rdpUsername).trim();
    const dom = (override?.domain ?? rdpDomain).trim();
    const portNum = override?.port ?? (Number(rdpPort) || 3389);
    if (uname) {
      localStorage.setItem(`moralink_rdp_user:${assetId}`, uname);
    }
    if (dom) {
      localStorage.setItem(`moralink_rdp_domain:${assetId}`, dom);
    }
    if (cid) {
      localStorage.setItem(`moralink_rdp_cred:${assetId}`, cid);
    } else {
      localStorage.removeItem(`moralink_rdp_cred:${assetId}`);
    }
    const key = accessKey.trim();
    if (key) {
      void opsApi
        .saveConfig(key, assetId, {
          rdp: {
            port: portNum,
            username: uname,
            domain: dom,
            credentialId: cid,
            fullscreen: rdpFullscreen,
          },
        })
        .catch(() => {
          // non-blocking server preference sync
        });
    }
  }

  async function maybeSaveRdpCredential(target: AssetSummary): Promise<string> {
    if (rdpCredentialId.trim()) return rdpCredentialId.trim();
    if (!rdpSaveToVault) return '';
    const key = accessKey.trim();
    if (!key) return '';
    const uname = rdpUsername.trim();
    if (!uname) {
      throw new Error('保存到账号库需要先填写 RDP 用户名');
    }
    const created = await opsApi.createCredential(key, {
      name: rdpVaultName.trim() || `RDP · ${target.name}`,
      authKind: 'password',
      username: uname,
      password: rdpPassword || undefined,
      domain: rdpDomain.trim() || undefined,
      scopes: ['rdp'],
    });
    setRdpCredentialId(created.id);
    setRdpSaveToVault(false);
    setRdpVaultName('');
    onRefreshCredentials(key);
    onNotify(`已保存 RDP 账号「${created.name}」到账号与密钥库`);
    return created.id;
  }

  function downloadRdpFile(target: AssetSummary, overrideCredId?: string) {
    const key = accessKey.trim();
    if (!key) {
      setRdpError('缺少访问凭据，请重新登录后再试');
      return;
    }
    const cid = (overrideCredId !== undefined ? overrideCredId : rdpCredentialId).trim();
    const pickedCred = cid ? vaultCredentials.find((c) => c.id === cid) ?? null : null;
    persistRdpPrefs(target.id, {
      credentialId: cid,
      username: pickedCred?.username || rdpUsername,
      domain: pickedCred?.domain || rdpDomain,
    });
    const params = new URLSearchParams();
    if (!isLanRemoteMode && key && key !== '__lan_cookie__') {
      params.set('token', key);
    }
    params.set('port', String(Number(rdpPort) || 3389));
    if (cid) {
      params.set('credential_id', cid);
    } else {
      if (rdpUsername.trim()) params.set('username', rdpUsername.trim());
      if (rdpDomain.trim()) params.set('domain', rdpDomain.trim());
    }
    params.set('fullscreen', rdpFullscreen ? '1' : '0');

    const url = `/api/v1/assets/${encodeURIComponent(target.id)}/rdp?${params.toString()}`;
    const link = document.createElement('a');
    link.href = url;
    link.download = `${target.name.replace(/[^a-zA-Z0-9._-]/g, '_') || 'moralink'}.rdp`;
    document.body.appendChild(link);
    link.click();
    link.remove();
    onNotify(`已下载 ${target.name}.rdp，在 Windows 中直接打开即可拉起系统远程桌面 (mstsc.exe)`);
  }

  function openRdpViaLocalNode(target: AssetSummary, overrideCredId?: string) {
    const cid = (overrideCredId !== undefined ? overrideCredId : rdpCredentialId).trim();
    const pickedCred = cid ? vaultCredentials.find((c) => c.id === cid) ?? null : null;
    persistRdpPrefs(target.id, {
      credentialId: cid,
      username: pickedCred?.username || rdpUsername,
      domain: pickedCred?.domain || rdpDomain,
    });
    const params = new URLSearchParams();
    params.set('open_rdp', target.id);
    params.set('port', String(Number(rdpPort) || 3389));
    if (cid) {
      params.set('credential_id', cid);
    } else {
      if (rdpUsername.trim()) params.set('username', rdpUsername.trim());
      if (rdpDomain.trim()) params.set('domain', rdpDomain.trim());
    }
    window.open(`http://127.0.0.1:16889/?${params.toString()}`, '_blank', 'noopener');
    onNotify('已跳转本机 MoraLink 客户端（127.0.0.1:16889），将自动建立隧道并拉起系统 RDP');
  }

  const handleClose = () => {
    setRdpPassword('');
    setRdpSaveToVault(false);
    setRdpVaultName('');
    setRdpError('');
    onClose();
  };

  return (
    <Dialog
      open={Boolean(asset)}
      onOpenChange={(open) => {
        if (!open) handleClose();
      }}
      title={asset ? `系统 RDP 远程桌面 · ${asset.name}` : '系统 RDP 远程桌面'}
      description={
        clientIsLocal
          ? '支持从账号库直选 Windows 凭据并拉起系统 RDP（mstsc / FreeRDP），TUN 不通时自动降级无 TUN 加密隧道'
          : '支持从账号库直选 Windows 凭据并下载 .rdp 文件拉起系统 mstsc.exe'
      }
      className="max-w-md"
    >
      {asset &&
        (() => {
          const rdpCreds = vaultCredentials.filter((c) => credentialSupportsScope(c, 'rdp'));
          const pickedRdpCred = rdpCredentialId
            ? rdpCreds.find((c) => c.id === rdpCredentialId) ?? null
            : null;
          const handleRdpSubmit = async (e: React.FormEvent) => {
            e.preventDefault();
            setRdpError('');
            let activeCredId = rdpCredentialId.trim();
            try {
              activeCredId = await maybeSaveRdpCredential(asset);
            } catch (err) {
              setRdpError(formatOpsError(err));
              return;
            }
            if (clientIsLocal && hasNativeRdp) {
              persistRdpPrefs(asset.id, {
                credentialId: activeCredId,
                username: pickedRdpCred?.username || rdpUsername,
                domain: pickedRdpCred?.domain || rdpDomain,
              });
              const res = await onLaunchNativeRdp(asset, {
                port: Number(rdpPort) || 3389,
                credentialId: activeCredId || undefined,
                username: activeCredId ? undefined : rdpUsername,
                password: activeCredId ? undefined : rdpPassword,
                domain: activeCredId ? undefined : rdpDomain,
                fullscreen: rdpFullscreen,
              });
              if (res.ok) {
                handleClose();
              } else if (res.error) {
                setRdpError(res.error);
              }
            } else {
              downloadRdpFile(asset, activeCredId);
            }
          };

          return (
            <form onSubmit={(e) => void handleRdpSubmit(e)} className="space-y-3.5">
              <div className="flex items-center justify-between rounded-md border bg-muted/40 px-3 py-2 font-mono text-[11px]">
                <span className="truncate text-foreground">
                  {asset.virtual_ip || asset.target_host || '127.0.0.1'}:
                  {Number(rdpPort) || 3389}
                </span>
                <button
                  type="button"
                  className="flex shrink-0 items-center gap-1 text-muted-foreground hover:text-foreground"
                  onClick={() =>
                    onCopyText(
                      'rdp-cmd',
                      `mstsc /v:${asset.virtual_ip || asset.target_host || '127.0.0.1'}:${Number(rdpPort) || 3389}`,
                    )
                  }
                >
                  {copiedId === 'rdp-cmd' ? (
                    <Check className="h-3 w-3 text-emerald-500" />
                  ) : (
                    <Copy className="h-3 w-3" />
                  )}
                  <span>复制 mstsc 命令</span>
                </button>
              </div>

              {/* Saved Credential Vault Picker */}
              <div className="space-y-2 rounded-md border border-border/70 bg-muted/25 p-3">
                <div className="flex items-center justify-between gap-2">
                  <Label htmlFor="rdp-cred" className="text-xs font-medium">
                    RDP 账号来源
                  </Label>
                  <button
                    type="button"
                    onClick={() => {
                      handleClose();
                      onOpenCredentialsVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    管理账号库
                  </button>
                </div>
                <Select
                  id="rdp-cred"
                  value={rdpCredentialId}
                  onChange={(e) => {
                    const nextId = e.target.value;
                    setRdpCredentialId(nextId);
                    setRdpError('');
                    const matched = rdpCreds.find((c) => c.id === nextId);
                    if (matched) {
                      setRdpUsername(matched.username || '');
                      setRdpDomain(matched.domain || '');
                      setRdpPassword('');
                      setRdpSaveToVault(false);
                    }
                  }}
                  className="h-8 text-xs"
                >
                  <option value="">手动输入账号密码</option>
                  {rdpCreds.map((c) => (
                    <option key={c.id} value={c.id}>
                      {formatCredentialOptionLabel(c)}
                    </option>
                  ))}
                </Select>

                {pickedRdpCred ? (
                  <div className="space-y-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-2 text-[11px] leading-relaxed text-emerald-700 dark:text-emerald-300">
                    <div>
                      已选账号：
                      <code className="font-mono font-semibold">
                        {pickedRdpCred.domain
                          ? `${pickedRdpCred.domain}\\${pickedRdpCred.username || '-'}`
                          : pickedRdpCred.username || '-'}
                      </code>
                      {pickedRdpCred.hasPassword ? ' · 已安全保存密码' : ' · 未保存密码'}
                    </div>
                    {pickedRdpCred.hasPassword && (
                      <SavedSecretReveal
                        label="查看已存密码明文"
                        resetKey={`${pickedRdpCred.id}:${asset?.id || ''}`}
                        fetchSecret={() =>
                          opsApi
                            .revealCredential(accessKey, pickedRdpCred.id)
                            .then((r) => r.password)
                        }
                        onNotify={onNotify}
                      />
                    )}
                    <div className="text-[10.5px] opacity-85">
                      {clientIsLocal && hasNativeRdp
                        ? '本机节点启动 RDP 时将向服务端安全解析密码，不经浏览器明文留存'
                        : '下载 .rdp 将自动预填域与用户名（Windows mstsc 打开后输入密码或走凭据管理器）'}
                    </div>
                  </div>
                ) : (
                  <div className="space-y-2.5 pt-1">
                    <div className="grid gap-3 sm:grid-cols-2">
                      <div className="space-y-1.5">
                        <Label htmlFor="rdp-user" className="text-xs">
                          用户名
                          {clientIsLocal && hasNativeRdp ? '（Linux FreeRDP 必填）' : '（可选）'}
                        </Label>
                        <Input
                          id="rdp-user"
                          value={rdpUsername}
                          onChange={(e) => setRdpUsername(e.target.value)}
                          placeholder="如 Administrator 或 dev"
                          className="h-8 text-xs"
                          autoFocus
                        />
                      </div>
                      <div className="space-y-1.5">
                        <Label htmlFor="rdp-pass" className="text-xs">
                          密码{rdpSaveToVault ? '（将加密存入账号库）' : '（不勾选保存则不落盘）'}
                        </Label>
                        <Input
                          id="rdp-pass"
                          type="password"
                          value={rdpPassword}
                          onChange={(e) => setRdpPassword(e.target.value)}
                          placeholder="Windows mstsc 可留空"
                          className="h-8 text-xs"
                        />
                      </div>
                    </div>
                    <div className="space-y-1.5">
                      <Label htmlFor="rdp-domain" className="text-xs">
                        域 / 工作组（可选）
                      </Label>
                      <Input
                        id="rdp-domain"
                        value={rdpDomain}
                        onChange={(e) => setRdpDomain(e.target.value)}
                        placeholder="如 WORKGROUP 或 CORP"
                        className="h-8 text-xs"
                      />
                    </div>
                    {accessKey.trim() && (
                      <div className="space-y-1.5 pt-0.5">
                        <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                          <input
                            type="checkbox"
                            checked={rdpSaveToVault}
                            onChange={(e) => setRdpSaveToVault(e.target.checked)}
                            className="h-3.5 w-3.5 rounded border-border accent-primary"
                          />
                          <span>同时保存到账号与密钥库（下次可直接选用）</span>
                        </label>
                        {rdpSaveToVault && (
                          <Input
                            value={rdpVaultName}
                            onChange={(e) => setRdpVaultName(e.target.value)}
                            placeholder={`凭据名称，默认：RDP · ${asset.name}`}
                            className="h-8 text-xs"
                          />
                        )}
                      </div>
                    )}
                  </div>
                )}
              </div>

              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1.5">
                  <Label htmlFor="rdp-port" className="text-xs">
                    RDP 端口
                  </Label>
                  <Input
                    id="rdp-port"
                    value={rdpPort}
                    onChange={(e) => setRdpPort(e.target.value)}
                    placeholder="3389"
                    className="h-8 font-mono text-xs"
                  />
                </div>
                <div className="flex items-end pb-1.5">
                  <label className="flex cursor-pointer items-center gap-2 text-xs text-foreground/90">
                    <input
                      type="checkbox"
                      checked={rdpFullscreen}
                      onChange={(e) => setRdpFullscreen(e.target.checked)}
                      className="h-3.5 w-3.5 rounded border-border accent-primary"
                    />
                    <span>全屏启动（动态分辨率 + 剪贴板）</span>
                  </label>
                </div>
              </div>

              {rdpError && (
                <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
                  {rdpError}
                </div>
              )}

              {!clientIsLocal && (
                <p className="rounded-md bg-muted/50 px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
                  Windows 浏览器下载 <code className="font-mono">.rdp</code> 后点击打开即可拉起系统{' '}
                  <strong className="text-foreground">远程桌面连接 (mstsc.exe)</strong>；若当前电脑未开 TUN
                  虚拟网卡，可点击下方「经本机节点拉起」自动走加密隧道。
                </p>
              )}

              <div className="flex flex-wrap items-center justify-end gap-2 pt-1">
                {clientIsLocal && hasNativeRdp ? (
                  <>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 text-xs"
                      onClick={() => {
                        void maybeSaveRdpCredential(asset)
                          .then((cid) => downloadRdpFile(asset, cid))
                          .catch((err) => setRdpError(formatOpsError(err)));
                      }}
                    >
                      <Download className="h-3.5 w-3.5" />
                      下载 .rdp 文件
                    </Button>
                    <Button
                      type="submit"
                      size="sm"
                      className="h-8 text-xs"
                      disabled={launchingNativeId !== null}
                    >
                      <Monitor className="h-3.5 w-3.5" />
                      {launchingNativeId === `${asset.id}:rdp` ? '正在连接…' : '直接拉起系统 RDP'}
                    </Button>
                  </>
                ) : (
                  <>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 text-xs"
                      onClick={() => {
                        void maybeSaveRdpCredential(asset)
                          .then((cid) => openRdpViaLocalNode(asset, cid))
                          .catch((err) => setRdpError(formatOpsError(err)));
                      }}
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                      经本机节点拉起（无 TUN）
                    </Button>
                    <Button type="submit" size="sm" className="h-8 text-xs">
                      <Download className="h-3.5 w-3.5" />
                      拉起 Windows 系统 RDP (.rdp)
                    </Button>
                  </>
                )}
              </div>
            </form>
          );
        })()}
    </Dialog>
  );
}
