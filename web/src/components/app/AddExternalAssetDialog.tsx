import { useEffect, useState } from 'react';
import { CheckCircle2, Hash, Loader2, Lock, PlugZap, Plus, X, XCircle } from 'lucide-react';
import { SshAuthFields, type SshAuthFormState } from '../SshAuthFields';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import {
  credentialSupportsScope,
  formatCredentialOptionLabel,
} from '../../lib/consoleHelpers';
import { getGroupColorStyle, isUserGroup, type AssetGroupSummary } from '../../lib/groupsApi';
import { formatOpsError, opsApi, type OpsCredentialView } from '../../lib/opsApi';
import { getTagColorStyle, mergeTags, parseTagInput, type TagSummary } from '../../lib/tagsHelper';
import { cn } from '../../lib/utils';
import { deriveEsEndpoint } from '../es/types';
import { QUICK_SERVICES, type AssetSummary } from './types';

function defaultSshAuth(): SshAuthFormState {
  return {
    username: 'root',
    authKind: 'password',
    password: '',
    privateKey: '',
    passphrase: '',
    mfaPrimaryAuth: 'password',
    totpSecret: '',
    oneTimeCode: '',
    credentialId: '',
  };
}

function isS3CompatibleCredential(cred: OpsCredentialView): boolean {
  if (cred.authKind === 'private_key' && !cred.hasPassword) return false;
  if (Array.isArray(cred.scopes) && cred.scopes.length > 0) {
    return cred.scopes.includes('s3');
  }
  return cred.authKind === 'password';
}

interface AddExternalAssetDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  initialKind: string;
  initialPort: string;
  initialGroupIds?: string[];
  accessKey: string;
  terminalNodes: AssetSummary[];
  groups?: AssetGroupSummary[];
  existingTags?: TagSummary[];
  vaultCredentials: OpsCredentialView[];
  onRefreshCredentials: () => void;
  onOpenCredentialsVault: () => void;
  onCreated: (created: { id?: string; name: string; kind: string }) => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function AddExternalAssetDialog({
  open,
  onOpenChange,
  initialKind,
  initialPort,
  initialGroupIds = [],
  accessKey,
  terminalNodes,
  groups = [],
  existingTags = [],
  vaultCredentials,
  onRefreshCredentials,
  onOpenCredentialsVault,
  onCreated,
  onNotify,
}: AddExternalAssetDialogProps) {
  const [extName, setExtName] = useState('');
  const [extAlias, setExtAlias] = useState('');
  const [extKind, setExtKind] = useState(initialKind || 'mysql');
  const [extHost, setExtHost] = useState('127.0.0.1');
  const [extPort, setExtPort] = useState(initialPort || '3306');
  const [extConnector, setExtConnector] = useState('');
  const [extGroupIds, setExtGroupIds] = useState<string[]>([]);
  const [extTags, setExtTags] = useState<string[]>([]);
  const [extTagInput, setExtTagInput] = useState('');

  // MySQL / PostgreSQL config state
  const [extDbCredId, setExtDbCredId] = useState('');
  const [extOpsUser, setExtOpsUser] = useState('root');
  const [extOpsPass, setExtOpsPass] = useState('');
  const [extOpsDb, setExtOpsDb] = useState('');

  // Redis config state
  const [extRedisCredId, setExtRedisCredId] = useState('');
  const [extRedisUser, setExtRedisUser] = useState('');
  const [extRedisPass, setExtRedisPass] = useState('');
  const [extRedisDb, setExtRedisDb] = useState('0');
  const [extRedisTls, setExtRedisTls] = useState(false);

  // SSH config state
  const [extSshAuth, setExtSshAuth] = useState<SshAuthFormState>(defaultSshAuth);

  // S3 config state
  const [extS3Endpoint, setExtS3Endpoint] = useState('');
  const [extS3Region, setExtS3Region] = useState('us-east-1');
  const [extS3Bucket, setExtS3Bucket] = useState('');
  const [extS3CredId, setExtS3CredId] = useState('');
  const [extS3AccessKeyId, setExtS3AccessKeyId] = useState('');
  const [extS3SecretAccessKey, setExtS3SecretAccessKey] = useState('');
  const [extS3PathStyle, setExtS3PathStyle] = useState(true);

  // Elasticsearch config state
  const [extEsEndpoint, setExtEsEndpoint] = useState('');
  const [extEsAuthType, setExtEsAuthType] = useState<'none' | 'basic' | 'api_key' | 'bearer'>('none');
  const [extEsCredId, setExtEsCredId] = useState('');
  const [extEsUser, setExtEsUser] = useState('elastic');
  const [extEsPass, setExtEsPass] = useState('');
  const [extEsApiKey, setExtEsApiKey] = useState('');
  const [extEsBearerToken, setExtEsBearerToken] = useState('');
  const [extEsDefaultIndex, setExtEsDefaultIndex] = useState('');
  const [extEsTlsSkipVerify, setExtEsTlsSkipVerify] = useState(false);
  const [extEsReadOnly, setExtEsReadOnly] = useState(false);
  const [extEsMarkColor, setExtEsMarkColor] = useState('');

  const [testing, setTesting] = useState(false);
  const [testBanner, setTestBanner] = useState<{ ok: boolean; text: string } | null>(null);

  const canTestConnection = [
    'ssh',
    'mysql',
    'postgres',
    'redis',
    'docker',
    's3',
    'elasticsearch',
  ].includes(extKind);

  useEffect(() => {
    if (!open) return;
    setExtKind(initialKind || 'mysql');
    setExtPort(initialPort);
    setExtDbCredId('');
    setExtOpsUser(initialKind === 'postgres' ? 'postgres' : 'root');
    setExtOpsPass('');
    setExtOpsDb('');
    setExtRedisCredId('');
    setExtRedisUser('');
    setExtRedisPass('');
    setExtRedisDb('0');
    setExtRedisTls(false);
    setExtSshAuth(defaultSshAuth());
    setExtS3Endpoint('');
    setExtS3Region('us-east-1');
    setExtS3Bucket('');
    setExtS3CredId('');
    setExtS3AccessKeyId('');
    setExtS3SecretAccessKey('');
    setExtS3PathStyle(true);
    setExtEsEndpoint('');
    setExtEsAuthType('none');
    setExtEsCredId('');
    setExtEsUser('elastic');
    setExtEsPass('');
    setExtEsApiKey('');
    setExtEsBearerToken('');
    setExtEsDefaultIndex('');
    setExtEsTlsSkipVerify(false);
    setExtEsReadOnly(false);
    setExtEsMarkColor('');
    setExtGroupIds(initialGroupIds.filter((id) => groups.some((g) => g.id === id)));
    setExtTags([]);
    setExtTagInput('');
    setTesting(false);
    setTestBanner(null);
    onRefreshCredentials();
  }, [open, initialKind, initialPort]);

  async function handleTestConnection() {
    if (!canTestConnection) return;
    const hostVal = extHost.trim() || '127.0.0.1';
    const portNum = Number(extPort) || undefined;
    const connectorNodeId = extConnector.trim() ? extConnector.trim() : null;

    setTesting(true);
    setTestBanner(null);
    try {
      let res;
      if (extKind === 'ssh') {
        res = await opsApi.testPreviewConnection(accessKey, {
          kind: 'ssh',
          connectorNodeId,
          targetHost: hostVal,
          targetPort: portNum || 22,
          ssh: {
            host: hostVal,
            port: portNum || 22,
            username: extSshAuth.username.trim() || 'root',
            authKind: extSshAuth.authKind,
            password: extSshAuth.password || undefined,
            privateKey: extSshAuth.privateKey.trim() || undefined,
            passphrase: extSshAuth.passphrase || undefined,
            mfaPrimaryAuth: extSshAuth.mfaPrimaryAuth,
            totpSecret: extSshAuth.totpSecret.trim() || undefined,
            oneTimeCode: extSshAuth.oneTimeCode.trim() || undefined,
            credentialId: extSshAuth.credentialId || '',
          },
        });
      } else if (extKind === 'mysql' || extKind === 'postgres') {
        const pickedCred = extDbCredId
          ? vaultCredentials.find((c) => c.id === extDbCredId) ?? null
          : null;
        const defaultPort = extKind === 'postgres' ? 5432 : 3306;
        const defaultUser = extKind === 'postgres' ? 'postgres' : 'root';
        const patch = {
          host: hostVal,
          port: portNum || defaultPort,
          username: pickedCred?.username || extOpsUser.trim() || defaultUser,
          password: extDbCredId ? undefined : extOpsPass || undefined,
          credentialId: extDbCredId || '',
          database: extOpsDb.trim(),
          tls: false,
        };
        res = await opsApi.testPreviewConnection(accessKey, {
          kind: extKind,
          connectorNodeId,
          targetHost: hostVal,
          targetPort: portNum || defaultPort,
          ...(extKind === 'mysql' ? { mysql: patch } : { postgres: patch }),
        });
      } else if (extKind === 'redis') {
        const parsedDb = Math.max(0, Math.min(15, Number(extRedisDb) || 0));
        res = await opsApi.testPreviewConnection(accessKey, {
          kind: 'redis',
          connectorNodeId,
          targetHost: hostVal,
          targetPort: portNum || 6379,
          redis: {
            host: hostVal,
            port: portNum || 6379,
            username: extRedisCredId ? undefined : extRedisUser.trim(),
            password: extRedisCredId ? undefined : extRedisPass || undefined,
            credentialId: extRedisCredId || '',
            database: parsedDb,
            tls: extRedisTls,
          },
        });
      } else if (extKind === 'docker') {
        res = await opsApi.testPreviewConnection(accessKey, {
          kind: 'docker',
          connectorNodeId,
          targetHost: hostVal,
          targetPort: portNum || 2375,
          docker: {
            endpoint: `tcp://${hostVal}:${portNum || 2375}`,
          },
        });
      } else if (extKind === 's3') {
        const pickedS3Cred = extS3CredId
          ? vaultCredentials.find((c) => c.id === extS3CredId) ?? null
          : null;
        res = await opsApi.testPreviewConnection(accessKey, {
          kind: 's3',
          connectorNodeId,
          targetHost: hostVal,
          targetPort: portNum || 9000,
          s3: {
            endpoint: extS3Endpoint.trim(),
            region: extS3Region.trim() || 'us-east-1',
            bucket: extS3Bucket.trim(),
            accessKeyId: pickedS3Cred?.username || extS3AccessKeyId.trim(),
            secretAccessKey: extS3CredId ? undefined : extS3SecretAccessKey || undefined,
            credentialId: extS3CredId || '',
            pathStyle: extS3PathStyle,
          },
        });
      } else if (extKind === 'elasticsearch') {
        const pickedEsCred = extEsCredId
          ? vaultCredentials.find((c) => c.id === extEsCredId) ?? null
          : null;
        const derivedEndpoint =
          extEsEndpoint.trim() || deriveEsEndpoint(hostVal, portNum || 9200);
        res = await opsApi.testPreviewConnection(accessKey, {
          kind: 'elasticsearch',
          connectorNodeId,
          targetHost: hostVal,
          targetPort: portNum || 9200,
          elasticsearch: {
            endpoint: derivedEndpoint,
            authType: extEsAuthType,
            username:
              extEsAuthType === 'basic'
                ? pickedEsCred?.username || extEsUser.trim()
                : undefined,
            password:
              extEsAuthType === 'basic' && !extEsCredId ? extEsPass || undefined : undefined,
            apiKey: extEsAuthType === 'api_key' ? extEsApiKey.trim() || undefined : undefined,
            bearerToken:
              extEsAuthType === 'bearer' ? extEsBearerToken.trim() || undefined : undefined,
            credentialId: extEsAuthType === 'basic' ? extEsCredId || '' : '',
            defaultIndex: extEsDefaultIndex.trim(),
            tlsSkipVerify: extEsTlsSkipVerify,
            readOnly: extEsReadOnly,
          },
        });
      }
      if (res) {
        const info = [res.version, res.message].filter(Boolean).join(' · ');
        setTestBanner({
          ok: res.ok,
          text: res.ok
            ? `连接成功（${res.latencyMs}ms${info ? ` · ${info}` : ''}）`
            : res.message || '连接测试失败',
        });
      }
    } catch (err) {
      setTestBanner({ ok: false, text: formatOpsError(err) });
    } finally {
      setTesting(false);
    }
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    let opsConfig: Record<string, unknown> | null = null;

    if (extKind === 'mysql' || extKind === 'postgres') {
      const pickedCred = extDbCredId
        ? vaultCredentials.find((c) => c.id === extDbCredId) ?? null
        : null;
      const defaultPort = extKind === 'postgres' ? 5432 : 3306;
      const defaultUser = extKind === 'postgres' ? 'postgres' : 'root';
      opsConfig = {
        [extKind]: {
          host: extHost.trim() || '127.0.0.1',
          port: Number(extPort) || defaultPort,
          username: pickedCred?.username || extOpsUser.trim() || defaultUser,
          password: extDbCredId ? null : extOpsPass || null,
          credentialId: extDbCredId || null,
          database: extOpsDb.trim(),
          tls: false,
        },
      };
    } else if (extKind === 'redis') {
      const parsedDb = Math.max(0, Math.min(15, Number(extRedisDb) || 0));
      opsConfig = {
        redis: {
          host: extHost.trim() || '127.0.0.1',
          port: Number(extPort) || 6379,
          username: extRedisCredId ? '' : extRedisUser.trim(),
          password: extRedisCredId ? null : extRedisPass || null,
          credentialId: extRedisCredId || null,
          database: parsedDb,
          tls: extRedisTls,
        },
      };
    } else if (extKind === 'ssh') {
      opsConfig = {
        ssh: {
          host: extHost.trim() || '127.0.0.1',
          port: Number(extPort) || 22,
          username: extSshAuth.username.trim(),
          authKind: extSshAuth.authKind,
          password: extSshAuth.password || null,
          privateKey: extSshAuth.privateKey.trim() || null,
          passphrase: extSshAuth.passphrase || null,
          mfaPrimaryAuth: extSshAuth.mfaPrimaryAuth,
          totpSecret: extSshAuth.totpSecret.trim() || null,
          credentialId: extSshAuth.credentialId || null,
          defaultDir: '',
        },
      };
    } else if (extKind === 's3') {
      const pickedS3Cred = extS3CredId
        ? vaultCredentials.find((c) => c.id === extS3CredId) ?? null
        : null;
      const endpoint = extS3Endpoint.trim();
      const bucket = extS3Bucket.trim();
      const ak = pickedS3Cred?.username || extS3AccessKeyId.trim();
      if (endpoint || bucket || ak || extS3CredId) {
        opsConfig = {
          s3: {
            endpoint,
            region: extS3Region.trim() || 'us-east-1',
            bucket,
            accessKeyId: ak,
            secretAccessKey: extS3CredId ? null : extS3SecretAccessKey || null,
            credentialId: extS3CredId || null,
            pathStyle: extS3PathStyle,
            tlsSkipVerify: false,
          },
        };
      }
    } else if (extKind === 'elasticsearch') {
      const pickedEsCred = extEsCredId
        ? vaultCredentials.find((c) => c.id === extEsCredId) ?? null
        : null;
      const hostVal = extHost.trim() || '127.0.0.1';
      const portNum = Number(extPort) || 9200;
      const endpoint = extEsEndpoint.trim() || deriveEsEndpoint(hostVal, portNum);
      opsConfig = {
        elasticsearch: {
          endpoint,
          authType: extEsAuthType,
          username:
            extEsAuthType === 'basic'
              ? pickedEsCred?.username || extEsUser.trim()
              : '',
          password:
            extEsAuthType === 'basic' && !extEsCredId ? extEsPass || null : null,
          apiKey: extEsAuthType === 'api_key' ? extEsApiKey.trim() || null : null,
          bearerToken:
            extEsAuthType === 'bearer' ? extEsBearerToken.trim() || null : null,
          credentialId: extEsAuthType === 'basic' ? extEsCredId || null : null,
          defaultIndex: extEsDefaultIndex.trim(),
          tlsSkipVerify: extEsTlsSkipVerify,
          readOnly: extEsReadOnly,
          markColor: extEsMarkColor.trim() || null,
        },
      };
    }

    const finalTags = mergeTags(extTags, parseTagInput(extTagInput));

    try {
      const resp = await fetch('/api/v1/assets/external', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...(accessKey.trim() && accessKey.trim() !== '__lan_cookie__'
            ? { Authorization: `Bearer ${accessKey.trim()}` }
            : {}),
        },
        body: JSON.stringify({
          connector_node_id: extConnector.trim() || null,
          kind: extKind,
          name: extName.trim(),
          alias: extAlias.trim(),
          target_host: extHost.trim() || null,
          target_port: extPort ? Number(extPort) : null,
          target_proto: 'tcp',
          actions: [],
          tags: finalTags,
          group_ids: extGroupIds,
          ops_config: opsConfig,
        }),
      });
      const data = await resp.json();
      if (!resp.ok) {
        onNotify(data.error || '登记外部资产失败', 'error');
        return;
      }
      const createdKind = extKind;
      setExtName('');
      setExtAlias('');
      setExtDbCredId('');
      setExtOpsPass('');
      setExtRedisCredId('');
      setExtRedisUser('');
      setExtRedisPass('');
      setExtRedisDb('0');
      setExtRedisTls(false);
      setExtSshAuth(defaultSshAuth());
      setExtOpsDb('');
      setExtS3Endpoint('');
      setExtS3Bucket('');
      setExtS3CredId('');
      setExtS3AccessKeyId('');
      setExtS3SecretAccessKey('');
      onOpenChange(false);
      onNotify(`已登记资产 · ${data.name}`);
      await onCreated({ id: data.id, name: data.name, kind: createdKind });
    } catch (err) {
      onNotify(String(err), 'error');
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="接入服务端点"
      description="接入 SSH、MySQL、PostgreSQL、SQLite、Redis、Docker、S3 对象存储、HTTP 或 IoT 端点；默认本机直连，按需选择内网节点代理"
    >
      <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3.5">
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="space-y-1.5">
            <Label htmlFor="ext-name" className="text-xs">
              资产名称 *
            </Label>
            <Input
              id="ext-name"
              required
              value={extName}
              onChange={(e) => setExtName(e.target.value)}
              placeholder={
                extKind === 's3'
                  ? '如 prod-minio'
                  : extKind === 'elasticsearch'
                    ? '如 prod-es'
                    : extKind === 'redis'
                      ? '如 prod-redis'
                      : '如 prod-mysql'
              }
              className="h-8 text-xs"
            />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="ext-alias" className="text-xs">
              备注别名
            </Label>
            <Input
              id="ext-alias"
              value={extAlias}
              onChange={(e) => setExtAlias(e.target.value)}
              placeholder={
                extKind === 's3'
                  ? '如 归档对象存储'
                  : extKind === 'elasticsearch'
                    ? '如 日志检索集群'
                    : extKind === 'redis'
                      ? '如 业务缓存'
                      : '如 内网业务库'
              }
              className="h-8 text-xs"
            />
          </div>
        </div>

        <div className="grid gap-3 sm:grid-cols-3">
          <div className="space-y-1.5">
            <Label htmlFor="ext-kind" className="text-xs">
              类型
            </Label>
            <Select
              id="ext-kind"
              value={extKind}
              onChange={(e) => {
                const next = e.target.value;
                setExtKind(next);
                setTestBanner(null);
                const found = QUICK_SERVICES.find((q) => q.kind === next);
                if (found) setExtPort(found.port);
                if (next === 'postgres') setExtOpsUser('postgres');
                else if (next === 'mysql') setExtOpsUser('root');
              }}
              className="h-8 text-xs"
            >
              {QUICK_SERVICES.map((q) => (
                <option key={q.kind} value={q.kind}>
                  {q.label}
                </option>
              ))}
            </Select>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="ext-host" className="text-xs">
              目标主机
            </Label>
            <Input
              id="ext-host"
              value={extHost}
              onChange={(e) => setExtHost(e.target.value)}
              placeholder="127.0.0.1"
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="ext-port" className="text-xs">
              目标端口
            </Label>
            <Input
              id="ext-port"
              value={extPort}
              onChange={(e) => setExtPort(e.target.value)}
              placeholder={
                extKind === 's3'
                  ? '9000'
                  : extKind === 'elasticsearch'
                    ? '9200'
                    : extKind === 'redis'
                      ? '6379'
                      : '3306'
              }
              className="h-8 font-mono text-xs"
            />
          </div>
        </div>

        <div className="space-y-1.5">
          <Label htmlFor="ext-conn" className="text-xs">
            代理路由（Connector）
          </Label>
          <Select
            id="ext-conn"
            value={extConnector}
            onChange={(e) => setExtConnector(e.target.value)}
            className="h-8 text-xs"
          >
            <option value="">本地直连（不走代理，优先由当前本机直连）</option>
            {terminalNodes.map((n) => (
              <option key={n.host_node_id} value={n.host_node_id}>
                经节点代理：{n.name} ({n.virtual_ip || n.host_node_id})
              </option>
            ))}
          </Select>
        </div>

        {(extKind === 'mysql' || extKind === 'postgres') &&
          (() => {
            const dbScope = extKind === 'postgres' ? 'postgres' : 'mysql';
            const dbLabel = extKind === 'postgres' ? 'PostgreSQL' : 'MySQL';
            const dbVaultCreds = vaultCredentials.filter((c) =>
              credentialSupportsScope(c, dbScope),
            );
            const pickedDbCred = extDbCredId
              ? dbVaultCreds.find((c) => c.id === extDbCredId) ?? null
              : null;
            return (
              <div className="space-y-3 rounded-md border border-border/70 bg-muted/25 p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[11px] font-medium text-muted-foreground">
                    {dbLabel} 连接凭据（可选，保存后也可随时修改）
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      onOpenChange(false);
                      onOpenCredentialsVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    管理账号库
                  </button>
                </div>
                <div className="space-y-1">
                  <Label className="text-xs">从账号库选择（或手动填写）</Label>
                  <Select
                    value={extDbCredId}
                    onChange={(e) => setExtDbCredId(e.target.value)}
                    className="h-8 text-xs"
                  >
                    <option value="">手动填写账号密码</option>
                    {dbVaultCreds.map((c) => (
                      <option key={c.id} value={c.id}>
                        {formatCredentialOptionLabel(c)}
                      </option>
                    ))}
                  </Select>
                </div>
                {pickedDbCred ? (
                  <div className="rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                    将绑定账号库凭据 <strong>{pickedDbCred.name}</strong>（
                    <code className="font-mono">
                      {pickedDbCred.username || (extKind === 'postgres' ? 'postgres' : 'root')}
                    </code>
                    ），密码由服务端安全解析
                  </div>
                ) : (
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">用户名</Label>
                      <Input
                        value={extOpsUser}
                        onChange={(e) => setExtOpsUser(e.target.value)}
                        placeholder={extKind === 'postgres' ? 'postgres' : 'root'}
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">密码</Label>
                      <Input
                        type="password"
                        value={extOpsPass}
                        onChange={(e) => setExtOpsPass(e.target.value)}
                        placeholder="数据库密码"
                        className="h-8 text-xs"
                      />
                    </div>
                  </div>
                )}
                <div className="space-y-1">
                  <Label className="text-xs">默认数据库（可选）</Label>
                  <Input
                    value={extOpsDb}
                    onChange={(e) => setExtOpsDb(e.target.value)}
                    placeholder="留空可在工作台自由切换所有库"
                    className="h-8 font-mono text-xs"
                  />
                </div>
              </div>
            );
          })()}

        {extKind === 'redis' &&
          (() => {
            const redisVaultCreds = vaultCredentials.filter((c) =>
              credentialSupportsScope(c, 'redis'),
            );
            const pickedRedisCred = extRedisCredId
              ? redisVaultCreds.find((c) => c.id === extRedisCredId) ?? null
              : null;
            return (
              <div className="space-y-3 rounded-md border border-border/70 bg-muted/25 p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[11px] font-medium text-muted-foreground">
                    Redis 连接凭据（可选，保存后也可随时修改）
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      onOpenChange(false);
                      onOpenCredentialsVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    管理账号库
                  </button>
                </div>
                <div className="space-y-1">
                  <Label className="text-xs">从账号库选择（或手动填写）</Label>
                  <Select
                    value={extRedisCredId}
                    onChange={(e) => setExtRedisCredId(e.target.value)}
                    className="h-8 text-xs"
                  >
                    <option value="">手动填写密码（或无密码直连）</option>
                    {redisVaultCreds.map((c) => (
                      <option key={c.id} value={c.id}>
                        {formatCredentialOptionLabel(c)}
                      </option>
                    ))}
                  </Select>
                </div>
                {pickedRedisCred ? (
                  <div className="rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                    将绑定账号库凭据 <strong>{pickedRedisCred.name}</strong>
                    {pickedRedisCred.username ? (
                      <>
                        （ACL 用户：<code className="font-mono">{pickedRedisCred.username}</code>）
                      </>
                    ) : (
                      <>（密码认证）</>
                    )}
                    ，密码由服务端安全解析
                  </div>
                ) : (
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">密码（可选）</Label>
                      <Input
                        type="password"
                        value={extRedisPass}
                        onChange={(e) => setExtRedisPass(e.target.value)}
                        placeholder="无密码可留空"
                        className="h-8 text-xs"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">ACL 用户名（可选，Redis 6+）</Label>
                      <Input
                        value={extRedisUser}
                        onChange={(e) => setExtRedisUser(e.target.value)}
                        placeholder="默认留空"
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                  </div>
                )}
                <div className="grid items-center gap-3 sm:grid-cols-2">
                  <div className="space-y-1">
                    <Label className="text-xs">默认 DB (0-15)</Label>
                    <Input
                      type="number"
                      min={0}
                      max={15}
                      value={extRedisDb}
                      onChange={(e) => setExtRedisDb(e.target.value)}
                      placeholder="0"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <label className="mt-4 flex cursor-pointer items-center gap-2 text-xs text-muted-foreground hover:text-foreground">
                    <input
                      type="checkbox"
                      checked={extRedisTls}
                      onChange={(e) => setExtRedisTls(e.target.checked)}
                      className="h-3.5 w-3.5 rounded border-border accent-primary"
                    />
                    <span>启用 TLS 加密连接</span>
                  </label>
                </div>
              </div>
            );
          })()}

        {extKind === 'ssh' && (
          <div className="space-y-3 rounded-md border border-border/70 bg-muted/25 p-3">
            <div className="text-[11px] font-medium text-muted-foreground">
              SSH 认证配置（支持 密码 / 私钥 / MFA/2FA / 凭据）
            </div>
            <SshAuthFields
              accessKey={accessKey}
              value={extSshAuth}
              onChange={(patch) => setExtSshAuth((prev) => ({ ...prev, ...patch }))}
              showOneTimeCode={false}
              onNotify={onNotify}
              credentials={vaultCredentials}
              onCredentialsReload={onRefreshCredentials}
            />
          </div>
        )}

        {extKind === 's3' &&
          (() => {
            const s3VaultCreds = vaultCredentials.filter(isS3CompatibleCredential);
            const pickedS3Cred = extS3CredId
              ? s3VaultCreds.find((c) => c.id === extS3CredId) ?? null
              : null;
            return (
              <div className="space-y-3 rounded-md border border-border/70 bg-muted/25 p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[11px] font-medium text-muted-foreground">
                    S3 对象存储配置（可选，保存后也可在工作台随时调整）
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      onOpenChange(false);
                      onOpenCredentialsVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    管理账号库
                  </button>
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1">
                    <Label className="text-xs">Endpoint URL</Label>
                    <Input
                      value={extS3Endpoint}
                      onChange={(e) => setExtS3Endpoint(e.target.value)}
                      placeholder="https://s3.amazonaws.com 或 http://127.0.0.1:9000"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">Region</Label>
                    <Input
                      value={extS3Region}
                      onChange={(e) => setExtS3Region(e.target.value)}
                      placeholder="us-east-1"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1">
                    <Label className="text-xs">默认 Bucket（可选）</Label>
                    <Input
                      value={extS3Bucket}
                      onChange={(e) => setExtS3Bucket(e.target.value)}
                      placeholder="留空可在工作台浏览全部桶"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">从账号库选择 AK/SK</Label>
                    <Select
                      value={extS3CredId}
                      onChange={(e) => setExtS3CredId(e.target.value)}
                      className="h-8 text-xs"
                    >
                      <option value="">手动填写 AccessKey / SecretKey</option>
                      {s3VaultCreds.map((c) => (
                        <option key={c.id} value={c.id}>
                          {formatCredentialOptionLabel(c)}
                        </option>
                      ))}
                    </Select>
                  </div>
                </div>
                {pickedS3Cred ? (
                  <div className="rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                    将绑定账号库凭据 <strong>{pickedS3Cred.name}</strong>（AK:{' '}
                    <code className="font-mono">{pickedS3Cred.username || '-'}</code>
                    ），SK 由服务端安全解析
                  </div>
                ) : (
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">Access Key ID</Label>
                      <Input
                        value={extS3AccessKeyId}
                        onChange={(e) => setExtS3AccessKeyId(e.target.value)}
                        placeholder="AKIA... / minioadmin"
                        className="h-8 font-mono text-xs"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">Secret Access Key</Label>
                      <Input
                        type="password"
                        value={extS3SecretAccessKey}
                        onChange={(e) => setExtS3SecretAccessKey(e.target.value)}
                        placeholder="Secret Key"
                        className="h-8 text-xs"
                      />
                    </div>
                  </div>
                )}
                <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                  <input
                    type="checkbox"
                    checked={extS3PathStyle}
                    onChange={(e) => setExtS3PathStyle(e.target.checked)}
                    className="h-3.5 w-3.5 rounded border-border accent-primary"
                  />
                  <span>使用 Path-Style 路径风格（MinIO / 自建对象存储推荐开启）</span>
                </label>
              </div>
            );
          })()}

        {extKind === 'elasticsearch' &&
          (() => {
            const esVaultCreds = vaultCredentials.filter((c) =>
              credentialSupportsScope(c, 'elasticsearch'),
            );
            const pickedEsCred = extEsCredId
              ? esVaultCreds.find((c) => c.id === extEsCredId) ?? null
              : null;
            return (
              <div className="space-y-3 rounded-md border border-border/70 bg-muted/25 p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[11px] font-medium text-muted-foreground">
                    Elasticsearch / OpenSearch 连接与认证配置
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      onOpenChange(false);
                      onOpenCredentialsVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    管理账号库
                  </button>
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1">
                    <Label className="text-xs">Endpoint URL（留空按主机端口自动拼接）</Label>
                    <Input
                      value={extEsEndpoint}
                      onChange={(e) => setExtEsEndpoint(e.target.value)}
                      placeholder="https://127.0.0.1:9200 或 http://10.0.0.8:9200"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">认证方式</Label>
                    <Select
                      value={extEsAuthType}
                      onChange={(e) =>
                        setExtEsAuthType(
                          e.target.value as 'none' | 'basic' | 'api_key' | 'bearer',
                        )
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
                {extEsAuthType === 'basic' && (
                  <>
                    <div className="space-y-1">
                      <Label className="text-xs">从账号库选择</Label>
                      <Select
                        value={extEsCredId}
                        onChange={(e) => setExtEsCredId(e.target.value)}
                        className="h-8 text-xs"
                      >
                        <option value="">手动填写用户名 / 密码</option>
                        {esVaultCreds.map((c) => (
                          <option key={c.id} value={c.id}>
                            {formatCredentialOptionLabel(c)}
                          </option>
                        ))}
                      </Select>
                    </div>
                    {pickedEsCred ? (
                      <div className="rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                        将绑定账号库凭据 <strong>{pickedEsCred.name}</strong>（用户:{' '}
                        <code className="font-mono">{pickedEsCred.username || '-'}</code>）
                      </div>
                    ) : (
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">用户名</Label>
                          <Input
                            value={extEsUser}
                            onChange={(e) => setExtEsUser(e.target.value)}
                            placeholder="elastic"
                            className="h-8 font-mono text-xs"
                          />
                        </div>
                        <div className="space-y-1">
                          <Label className="text-xs">密码</Label>
                          <Input
                            type="password"
                            value={extEsPass}
                            onChange={(e) => setExtEsPass(e.target.value)}
                            placeholder="Password"
                            className="h-8 text-xs"
                          />
                        </div>
                      </div>
                    )}
                  </>
                )}
                {extEsAuthType === 'api_key' && (
                  <div className="space-y-1">
                    <Label className="text-xs">API Key</Label>
                    <Input
                      type="password"
                      value={extEsApiKey}
                      onChange={(e) => setExtEsApiKey(e.target.value)}
                      placeholder="id:api_key 或 Base64 编码串"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                )}
                {extEsAuthType === 'bearer' && (
                  <div className="space-y-1">
                    <Label className="text-xs">Bearer Token</Label>
                    <Input
                      type="password"
                      value={extEsBearerToken}
                      onChange={(e) => setExtEsBearerToken(e.target.value)}
                      placeholder="Bearer token"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                )}
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1">
                    <Label className="text-xs">默认索引 / 模式（可选）</Label>
                    <Input
                      value={extEsDefaultIndex}
                      onChange={(e) => setExtEsDefaultIndex(e.target.value)}
                      placeholder="logs-*"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">环境标记色（可选）</Label>
                    <Input
                      value={extEsMarkColor}
                      onChange={(e) => setExtEsMarkColor(e.target.value)}
                      placeholder="#10b981 / #ef4444"
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                </div>
                <div className="flex flex-wrap gap-4">
                  <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                    <input
                      type="checkbox"
                      checked={extEsTlsSkipVerify}
                      onChange={(e) => setExtEsTlsSkipVerify(e.target.checked)}
                      className="h-3.5 w-3.5 rounded border-border accent-primary"
                    />
                    <span>跳过自签名 TLS 证书校验，ES 8.x 常用</span>
                  </label>
                  <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                    <input
                      type="checkbox"
                      checked={extEsReadOnly}
                      onChange={(e) => setExtEsReadOnly(e.target.checked)}
                      className="h-3.5 w-3.5 rounded border-border accent-primary"
                    />
                    <span>只读保护模式</span>
                  </label>
                </div>
              </div>
            );
          })()}

        {groups.filter(isUserGroup).length > 0 && (
          <div className="space-y-1.5 rounded-md border border-border/75 bg-muted/20 p-2.5">
            <div className="flex items-center justify-between text-[11px]">
              <Label className="text-xs">加入资产分组（可选，可多选）</Label>
              {extGroupIds.length > 0 && (
                <button
                  type="button"
                  onClick={() => setExtGroupIds([])}
                  className="text-muted-foreground hover:text-foreground hover:underline"
                >
                  清空已选
                </button>
              )}
            </div>
            <div className="flex flex-wrap gap-1.5">
              {groups.filter(isUserGroup).map((grp) => {
                const active = extGroupIds.includes(grp.id);
                const style = getGroupColorStyle(grp.color);
                return (
                  <button
                    key={grp.id}
                    type="button"
                    onClick={() =>
                      setExtGroupIds((prev) =>
                        prev.includes(grp.id)
                          ? prev.filter((x) => x !== grp.id)
                          : [...prev, grp.id],
                      )
                    }
                    className={cn(
                      'inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] transition-colors',
                      active
                        ? 'border-primary bg-primary/15 font-medium text-foreground ring-1 ring-primary/35'
                        : 'border-border/75 bg-background text-muted-foreground hover:bg-accent hover:text-foreground',
                    )}
                  >
                    <span className={cn('h-2 w-2 rounded-full', style.dot)} />
                    <span>{grp.name}</span>
                  </button>
                );
              })}
            </div>
          </div>
        )}

        <div className="space-y-1.5 rounded-md border border-border/75 bg-muted/20 p-2.5">
          <div className="flex items-center justify-between text-[11px]">
            <Label htmlFor="ext-asset-tags" className="text-xs">
              资产标签（可选，{extTags.length}/32）
            </Label>
            {extTags.length > 0 && (
              <button
                type="button"
                onClick={() => setExtTags([])}
                className="text-muted-foreground hover:text-foreground hover:underline"
              >
                清空标签
              </button>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-1.5 rounded-md border border-border/80 bg-background/80 p-1.5">
            {extTags.map((tag) => {
              const style = getTagColorStyle(tag);
              return (
                <span
                  key={tag}
                  className={cn(
                    'inline-flex items-center gap-1 rounded border px-2 py-0.5 text-[11px] font-medium',
                    style.badge,
                  )}
                >
                  <Hash className="h-2.5 w-2.5 opacity-75" />
                  <span>{tag}</span>
                  <button
                    type="button"
                    onClick={() => setExtTags((prev) => prev.filter((t) => t !== tag))}
                    className="opacity-70 hover:text-destructive hover:opacity-100"
                    aria-label={`移除标签 ${tag}`}
                  >
                    <X className="h-2.5 w-2.5" />
                  </button>
                </span>
              );
            })}
            <div className="flex min-w-[140px] flex-1 items-center gap-1">
              <input
                id="ext-asset-tags"
                type="text"
                value={extTagInput}
                onChange={(e) => setExtTagInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ',') {
                    e.preventDefault();
                    const parsed = parseTagInput(extTagInput);
                    if (parsed.length > 0) {
                      setExtTags((prev) => mergeTags(prev, parsed));
                      setExtTagInput('');
                    }
                  } else if (e.key === 'Backspace' && !extTagInput && extTags.length > 0) {
                    setExtTags((prev) => prev.slice(0, -1));
                  }
                }}
                placeholder="输入标签后回车（如：生产 香港）…"
                className="h-6 w-full bg-transparent px-1 text-xs text-foreground outline-none placeholder:text-muted-foreground/70"
              />
              {extTagInput.trim() && (
                <button
                  type="button"
                  onClick={() => {
                    const parsed = parseTagInput(extTagInput);
                    if (parsed.length > 0) {
                      setExtTags((prev) => mergeTags(prev, parsed));
                      setExtTagInput('');
                    }
                  }}
                  className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded bg-primary/15 px-1.5 text-[10px] font-medium text-primary hover:bg-primary/25"
                >
                  <Plus className="h-2.5 w-2.5" />
                  添加
                </button>
              )}
            </div>
          </div>
          {existingTags.filter(
            (item) => !extTags.some((t) => t.toLowerCase() === item.tag.toLowerCase()),
          ).length > 0 && (
            <div className="flex flex-wrap items-center gap-1 pt-0.5">
              <span className="text-[10.5px] text-muted-foreground">常用标签：</span>
              {existingTags
                .filter((item) => !extTags.some((t) => t.toLowerCase() === item.tag.toLowerCase()))
                .slice(0, 10)
                .map((item) => (
                  <button
                    key={item.tag}
                    type="button"
                    onClick={() => setExtTags((prev) => mergeTags(prev, [item.tag]))}
                    className="inline-flex items-center gap-0.5 rounded border border-border/70 bg-background px-1.5 py-0.5 text-[10.5px] text-muted-foreground transition-colors hover:border-primary/45 hover:bg-primary/10 hover:text-foreground"
                  >
                    <Plus className="h-2.5 w-2.5 opacity-70" />
                    <span>{item.tag}</span>
                  </button>
                ))}
            </div>
          )}
        </div>

        {testBanner && (
          <div
            className={cn(
              'flex items-start gap-2 rounded-md border px-2.5 py-2 text-[11.5px] leading-relaxed',
              testBanner.ok
                ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-600 dark:text-emerald-300'
                : 'border-destructive/35 bg-destructive/10 text-destructive',
            )}
          >
            {testBanner.ok ? (
              <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            ) : (
              <XCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            )}
            <span className="break-all">{testBanner.text}</span>
          </div>
        )}

        <div className="flex items-center justify-between gap-2 border-t border-border/70 pt-3">
          <div>
            {canTestConnection && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={testing}
                onClick={() => void handleTestConnection()}
                className="h-8 gap-1.5 px-2.5 text-xs font-medium text-emerald-600 hover:bg-emerald-500/10 hover:text-emerald-500 dark:text-emerald-400 dark:hover:text-emerald-300"
              >
                {testing ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <PlugZap className="h-3.5 w-3.5" />
                )}
                测试连接
              </Button>
            )}
          </div>
          <div className="flex items-center gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => onOpenChange(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs">
              保存资产
            </Button>
          </div>
        </div>
      </form>
    </Dialog>
  );
}
