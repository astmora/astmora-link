import * as React from 'react';
import { Check, FileCode2, Loader2, Upload } from 'lucide-react';
import { getGroupColorStyle, isUserGroup, type AssetGroupSummary } from '../lib/groupsApi';
import { formatOpsError, opsApi, type OpsAssetRef, type OpsCredentialView } from '../lib/opsApi';
import { parseTagInput } from '../lib/tagsHelper';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';

export interface ParsedSshConfigHost {
  hostAlias: string;
  hostName: string;
  port: number;
  user: string;
  identityFile?: string;
  proxyJump?: string;
  selected: boolean;
}

/**
 * Pure TypeScript parser for OpenSSH `~/.ssh/config` supporting:
 * Host blocks, Host * wildcard defaults inheritance, HostName, Port, User, IdentityFile, ProxyJump.
 */
export function parseSshConfigText(raw: string): ParsedSshConfigHost[] {
  interface RawBlock {
    patterns: string[];
    hostName?: string;
    port?: number;
    user?: string;
    identityFile?: string;
    proxyJump?: string;
  }

  const blocks: RawBlock[] = [];
  let current: RawBlock | null = null;

  for (const rawLine of raw.split(/\r?\n/)) {
    const stripped = rawLine.replace(/#.*$/, '').trim();
    if (!stripped) continue;
    const match = /^([A-Za-z][A-Za-z0-9_-]*)(?:\s*=\s*|\s+)(.+)$/.exec(stripped);
    if (!match) continue;
    const key = match[1].toLowerCase();
    const val = match[2].trim().replace(/^"(.*)"$/, '$1');

    if (key === 'host') {
      const patterns = val.split(/\s+/).filter(Boolean);
      current = { patterns };
      blocks.push(current);
      continue;
    }
    if (!current) continue;
    if (key === 'hostname') current.hostName = val;
    else if (key === 'port') {
      const p = Number(val);
      if (Number.isFinite(p) && p > 0 && p <= 65535) current.port = p;
    } else if (key === 'user') current.user = val;
    else if (key === 'identityfile') current.identityFile = val;
    else if (key === 'proxyjump') current.proxyJump = val;
  }

  // Extract wildcard (`Host *`) defaults
  const defaults = {
    port: 22,
    user: 'root',
    identityFile: undefined as string | undefined,
    proxyJump: undefined as string | undefined,
  };
  for (const b of blocks) {
    if (b.patterns.includes('*')) {
      if (b.port) defaults.port = b.port;
      if (b.user) defaults.user = b.user;
      if (b.identityFile) defaults.identityFile = b.identityFile;
      if (b.proxyJump) defaults.proxyJump = b.proxyJump;
    }
  }

  const out: ParsedSshConfigHost[] = [];
  const seen = new Set<string>();
  for (const b of blocks) {
    for (const alias of b.patterns) {
      if (alias.includes('*') || alias.includes('?') || alias.startsWith('!')) continue;
      if (seen.has(alias)) continue;
      seen.add(alias);
      out.push({
        hostAlias: alias,
        hostName: b.hostName || alias,
        port: b.port ?? defaults.port,
        user: b.user || defaults.user,
        identityFile: b.identityFile || defaults.identityFile,
        proxyJump: b.proxyJump || defaults.proxyJump,
        selected: true,
      });
    }
  }
  return out;
}

interface SshConfigImportDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  accessKey: string;
  existingAssets: OpsAssetRef[];
  groups?: AssetGroupSummary[];
  initialGroupIds?: string[];
  onImported: () => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const SAMPLE_CONFIG = `Host prod-web
  HostName 10.0.1.20
  User ubuntu
  Port 22

Host prod-db
  HostName 10.0.2.35
  User root
  ProxyJump prod-web`;

export function SshConfigImportDialog({
  open,
  onOpenChange,
  accessKey,
  existingAssets,
  groups = [],
  initialGroupIds = [],
  onImported,
  onNotify,
}: SshConfigImportDialogProps) {
  const [rawText, setRawText] = React.useState('');
  const [parsed, setParsed] = React.useState<ParsedSshConfigHost[]>([]);
  const [credentials, setCredentials] = React.useState<OpsCredentialView[]>([]);
  const [bindCredId, setBindCredId] = React.useState('');
  const [defaultPassword, setDefaultPassword] = React.useState('');
  const [targetGroupIds, setTargetGroupIds] = React.useState<string[]>([]);
  const [targetTagsInput, setTargetTagsInput] = React.useState('');
  const [importing, setImporting] = React.useState(false);

  React.useEffect(() => {
    if (!open) return;
    setTargetGroupIds(initialGroupIds.filter((id) => groups.some((g) => g.id === id)));
    setTargetTagsInput('');
    if (!accessKey.trim()) return;
    void opsApi
      .listCredentials(accessKey)
      .then(setCredentials)
      .catch(() => {});
  }, [open, accessKey]);

  React.useEffect(() => {
    setParsed(parseSshConfigText(rawText));
  }, [rawText]);

  const handleUploadFile = () => {
    const input = document.createElement('input');
    input.type = 'file';
    input.onchange = () => {
      const file = input.files?.[0];
      if (!file) return;
      const reader = new FileReader();
      reader.onload = () => {
        if (typeof reader.result === 'string') setRawText(reader.result);
      };
      reader.readAsText(file);
    };
    input.click();
  };

  const selectedHosts = parsed.filter((p) => p.selected);

  const handleImport = async () => {
    if (selectedHosts.length === 0) {
      onNotify('请至少勾选一台要导入的 SSH 主机', 'error');
      return;
    }
    setImporting(true);
    try {
      // Map host alias -> created asset ID (also pre-populated with existing assets for ProxyJump linking)
      const aliasToAssetId = new Map<string, string>();
      for (const a of existingAssets) {
        if (a.kind === 'ssh' || a.kind === 'server') {
          aliasToAssetId.set(a.name, a.id);
        }
      }

      const createdPairs: Array<{ host: ParsedSshConfigHost; assetId: string }> = [];
      let failed = 0;

      for (const item of selectedHosts) {
        const sshConfig: Record<string, unknown> = {
          host: item.hostName,
          port: item.port,
          username: item.user,
          authKind: bindCredId ? 'credential' : 'password',
          credentialId: bindCredId || null,
          password: !bindCredId && defaultPassword ? defaultPassword : null,
          defaultDir: '',
        };
        const resp = await fetch('/api/v1/assets/external', {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            ...(accessKey.trim() && accessKey.trim() !== '__lan_cookie__'
              ? { Authorization: `Bearer ${accessKey.trim()}` }
              : {}),
          },
          body: JSON.stringify({
            kind: 'ssh',
            name: item.hostAlias,
            alias: item.hostAlias,
            target_host: item.hostName,
            target_port: item.port,
            target_proto: 'tcp',
            actions: [],
            tags: parseTagInput(targetTagsInput),
            group_ids: targetGroupIds,
            ops_config: { ssh: sshConfig },
          }),
        });
        if (!resp.ok) {
          failed += 1;
          continue;
        }
        const data = (await resp.json()) as { id: string };
        aliasToAssetId.set(item.hostAlias, data.id);
        createdPairs.push({ host: item, assetId: data.id });
      }

      // Second pass: automatically link ProxyJump -> jumpHostAssetId
      let linkedJumps = 0;
      for (const { host, assetId } of createdPairs) {
        if (!host.proxyJump) continue;
        // ProxyJump may be comma-separated or user@host; take first hop alias
        const firstHop = host.proxyJump.split(',')[0].trim().split('@').pop()?.split(':')[0] || '';
        const jumpId = aliasToAssetId.get(firstHop);
        if (jumpId && jumpId !== assetId) {
          try {
            await opsApi.saveConfig(accessKey, assetId, {
              ssh: { jumpHostAssetId: jumpId },
            });
            linkedJumps += 1;
          } catch {
            // ignore link failure
          }
        }
      }

      await onImported();
      onNotify(
        `成功导入 ${createdPairs.length} 台 SSH 主机${linkedJumps > 0 ? `（自动关联 ${linkedJumps} 条跳板机链路）` : ''}${failed > 0 ? `，${failed} 台失败` : ''}`,
      );
      setRawText('');
      onOpenChange(false);
    } catch (err) {
      onNotify(`导入失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setImporting(false);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="批量导入 ~/.ssh/config"
      description="解析 OpenSSH 配置文件（支持 Host、HostName、Port、User、ProxyJump 跳板链自动关联）"
      className="max-w-2xl"
    >
      <div className="space-y-3 text-xs">
        <div className="flex items-center justify-between gap-2">
          <Label className="text-xs">粘贴 ~/.ssh/config 内容或选择本地文件</Label>
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px]"
              onClick={() => setRawText(SAMPLE_CONFIG)}
            >
              <FileCode2 className="h-3 w-3" />
              填入示例
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-6 px-2 text-[11px]"
              onClick={handleUploadFile}
            >
              <Upload className="h-3 w-3" />
              读取本地文件
            </Button>
          </div>
        </div>

        <textarea
          value={rawText}
          onChange={(e) => setRawText(e.target.value)}
          placeholder={`Host prod-box\n  HostName 192.168.1.10\n  User ubuntu\n  Port 22\n  ProxyJump bastion`}
          rows={6}
          className="w-full rounded-md border bg-background p-2 font-mono text-[11px] outline-none focus:ring-1 focus:ring-ring"
        />

        {parsed.length > 0 && (
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="font-medium">
                已解析 {parsed.length} 台主机（已选 {selectedHosts.length} 台）
              </span>
              <button
                type="button"
                className="text-[11px] text-primary hover:underline"
                onClick={() => {
                  const allOn = selectedHosts.length === parsed.length;
                  setParsed((prev) => prev.map((p) => ({ ...p, selected: !allOn })));
                }}
              >
                {selectedHosts.length === parsed.length ? '全部取消' : '全选'}
              </button>
            </div>
            <div className="max-h-48 overflow-y-auto rounded-md border">
              <table className="w-full text-left text-[11px]">
                <thead className="sticky top-0 border-b bg-muted/60 text-muted-foreground">
                  <tr>
                    <th className="w-8 px-2 py-1" />
                    <th className="px-2 py-1 font-medium">主机名</th>
                    <th className="px-2 py-1 font-medium">地址:端口</th>
                    <th className="px-2 py-1 font-medium">用户</th>
                    <th className="px-2 py-1 font-medium">ProxyJump / 密钥提示</th>
                  </tr>
                </thead>
                <tbody className="divide-y font-mono">
                  {parsed.map((item, idx) => (
                    <tr
                      key={item.hostAlias}
                      className="cursor-pointer hover:bg-muted/30"
                      onClick={() =>
                        setParsed((prev) =>
                          prev.map((p, i) => (i === idx ? { ...p, selected: !p.selected } : p)),
                        )
                      }
                    >
                      <td className="px-2 py-1.5 text-center">
                        <input
                          type="checkbox"
                          checked={item.selected}
                          onChange={() => {}}
                          className="accent-primary"
                        />
                      </td>
                      <td className="px-2 py-1.5 font-medium">{item.hostAlias}</td>
                      <td className="px-2 py-1.5">
                        {item.hostName}:{item.port}
                      </td>
                      <td className="px-2 py-1.5 text-muted-foreground">{item.user}</td>
                      <td className="px-2 py-1.5">
                        <div className="flex flex-wrap gap-1">
                          {item.proxyJump && (
                            <Badge variant="secondary" className="text-[10px]">
                              跳板: {item.proxyJump}
                            </Badge>
                          )}
                          {item.identityFile && (
                            <Badge variant="outline" className="text-[10px]">
                              {item.identityFile}
                            </Badge>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <div className="grid gap-3 rounded-md border bg-muted/20 p-2.5 sm:grid-cols-2">
              <div className="space-y-1">
                <Label className="text-xs">统一绑定已保存 SSH 凭据（推荐）</Label>
                <Select
                  value={bindCredId}
                  onChange={(e) => setBindCredId(e.target.value)}
                  className="h-8 text-xs"
                >
                  <option value="">不绑定凭据（单独配置或填下方默认密码）</option>
                  {credentials.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name} ({c.authKind})
                    </option>
                  ))}
                </Select>
              </div>
              {!bindCredId && (
                <div className="space-y-1">
                  <Label className="text-xs">默认登录密码（可选）</Label>
                  <Input
                    type="password"
                    value={defaultPassword}
                    onChange={(e) => setDefaultPassword(e.target.value)}
                    placeholder="留空则导入后在各主机设置"
                    className="h-8 text-xs"
                  />
                </div>
              )}
              {groups.filter(isUserGroup).length > 0 && (
                <div className="space-y-1.5 sm:col-span-2">
                  <Label className="text-xs">导入后自动加入分组（可选）</Label>
                  <div className="flex flex-wrap gap-1.5">
                    {groups.filter(isUserGroup).map((grp) => {
                      const active = targetGroupIds.includes(grp.id);
                      const style = getGroupColorStyle(grp.color);
                      return (
                        <button
                          key={grp.id}
                          type="button"
                          onClick={() =>
                            setTargetGroupIds((prev) =>
                              prev.includes(grp.id)
                                ? prev.filter((x) => x !== grp.id)
                                : [...prev, grp.id],
                            )
                          }
                          className={cn(
                            'inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] transition-colors',
                            active
                              ? 'border-primary bg-primary/15 font-medium text-foreground'
                              : 'border-border/75 bg-background text-muted-foreground hover:bg-accent hover:text-foreground',
                          )}
                        >
                          <span className={cn('h-1.5 w-1.5 rounded-full', style.dot)} />
                          <span>{grp.name}</span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}
              <div className="space-y-1 sm:col-span-2">
                <Label className="text-xs">导入后自动打标签（可选，空格或逗号分隔）</Label>
                <Input
                  value={targetTagsInput}
                  onChange={(e) => setTargetTagsInput(e.target.value)}
                  placeholder="例如：生产 阿里云"
                  className="h-8 text-xs"
                />
              </div>
            </div>
          </div>
        )}

        <div className="flex justify-end gap-2 pt-1">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={() => onOpenChange(false)}
          >
            取消
          </Button>
          <Button
            type="button"
            size="sm"
            className="h-8 text-xs"
            disabled={importing || selectedHosts.length === 0}
            onClick={() => void handleImport()}
          >
            {importing ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Check className="h-3.5 w-3.5" />
            )}
            批量导入 {selectedHosts.length > 0 ? `(${selectedHosts.length} 台)` : ''}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}
