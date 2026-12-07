import { useEffect, useMemo, useState } from 'react';
import { AlertTriangle, CheckCircle2, Hash, Loader2, PlugZap, Plus, Trash2, X } from 'lucide-react';
import { AssetApiError, assetsApi } from '../../lib/assetsApi';
import {
  credentialSupportsScope,
  formatCredentialOptionLabel,
} from '../../lib/consoleHelpers';
import {
  assetBelongsToGroup,
  getGroupColorStyle,
  groupsApi,
  isSystemPersonalMeshGroup,
  isUserGroup,
  type AssetGroupSummary,
} from '../../lib/groupsApi';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type MfaPrimaryAuth,
  type OpsCredentialView,
  type SshAuthKind,
  type UpdateOpsConfigInput,
} from '../../lib/opsApi';
import { getTagColorStyle, mergeTags, parseTagInput, type TagSummary } from '../../lib/tagsHelper';
import { cn } from '../../lib/utils';
import { AssetPlatformIcon, getPlatformMeta } from '../PlatformIcons';
import { SshAuthFields, type SshAuthFormState, type SshAuthSavedFlags } from '../SshAuthFields';
import { deriveEsEndpoint } from '../es/types';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { SavedSecretReveal } from '../ui/SavedSecretReveal';
import type { DesktopAssetSummary } from './types';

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

type EditableOpsKind =
  | 'ssh'
  | 'mysql'
  | 'postgres'
  | 'sqlite'
  | 'redis'
  | 'docker'
  | 's3'
  | 'elasticsearch';

function resolveEditableOpsKind(asset: DesktopAssetSummary | null): EditableOpsKind | null {
  if (!asset) return null;
  const k = asset.kind.toLowerCase();
  if (k === 'ssh') return 'ssh';
  if (k === 'mysql') return 'mysql';
  if (k === 'postgres') return 'postgres';
  if (k === 'sqlite') return 'sqlite';
  if (k === 'redis') return 'redis';
  if (k === 'docker') return 'docker';
  if (k === 's3') return 's3';
  if (k === 'elasticsearch') return 'elasticsearch';
  if (!asset.is_primary_node && k === 'server') return 'ssh';
  return null;
}

interface AssetEditDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  accessKey: string;
  asset: DesktopAssetSummary | null;
  assets?: DesktopAssetSummary[];
  groups?: AssetGroupSummary[];
  existingTags?: TagSummary[];
  onSaved: () => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function AssetEditDialog({
  open,
  onOpenChange,
  accessKey,
  asset,
  assets = [],
  groups = [],
  existingTags = [],
  onSaved,
  onNotify,
}: AssetEditDialogProps) {
  const [name, setName] = useState('');
  const [alias, setAlias] = useState('');
  const [tags, setTags] = useState<string[]>([]);
  const [tagInput, setTagInput] = useState('');
  const [targetHost, setTargetHost] = useState('');
  const [targetPort, setTargetPort] = useState('');
  const [connectorNodeId, setConnectorNodeId] = useState('');
  const [selectedGroupIds, setSelectedGroupIds] = useState<string[]>([]);
  const [initialUserGroupIds, setInitialUserGroupIds] = useState<string[]>([]);

  // Ops config & vault credentials state
  const [opsLoading, setOpsLoading] = useState(false);
  const [opsLoaded, setOpsLoaded] = useState(false);
  const [vaultCredentials, setVaultCredentials] = useState<OpsCredentialView[]>([]);

  // SSH config
  const [sshAuth, setSshAuth] = useState<SshAuthFormState>(defaultSshAuth);
  const [sshSaved, setSshSaved] = useState<SshAuthSavedFlags>({});
  const [sshJumpHostId, setSshJumpHostId] = useState('');
  const [sshDefaultDir, setSshDefaultDir] = useState('');

  // MySQL / PostgreSQL config
  const [dbCredId, setDbCredId] = useState('');
  const [dbUser, setDbUser] = useState('root');
  const [dbPassword, setDbPassword] = useState('');
  const [dbHasPassword, setDbHasPassword] = useState(false);
  const [dbName, setDbName] = useState('');
  const [dbTls, setDbTls] = useState(false);

  // Redis config
  const [redisCredId, setRedisCredId] = useState('');
  const [redisUser, setRedisUser] = useState('');
  const [redisPassword, setRedisPassword] = useState('');
  const [redisHasPassword, setRedisHasPassword] = useState(false);
  const [redisDbIndex, setRedisDbIndex] = useState('0');
  const [redisTls, setRedisTls] = useState(false);

  // SQLite config
  const [sqlitePath, setSqlitePath] = useState('');
  const [sqliteSshAssetId, setSqliteSshAssetId] = useState('');
  const [sqliteReadOnly, setSqliteReadOnly] = useState(false);

  // Docker config
  const [dockerEndpoint, setDockerEndpoint] = useState('');
  const [dockerSshAssetId, setDockerSshAssetId] = useState('');

  // S3 config
  const [s3Endpoint, setS3Endpoint] = useState('');
  const [s3Region, setS3Region] = useState('us-east-1');
  const [s3Bucket, setS3Bucket] = useState('');
  const [s3CredId, setS3CredId] = useState('');
  const [s3AccessKeyId, setS3AccessKeyId] = useState('');
  const [s3SecretAccessKey, setS3SecretAccessKey] = useState('');
  const [s3HasSecret, setS3HasSecret] = useState(false);
  const [s3PathStyle, setS3PathStyle] = useState(true);

  // Elasticsearch config
  const [esEndpoint, setEsEndpoint] = useState('');
  const [esAuthType, setEsAuthType] = useState<'none' | 'basic' | 'api_key' | 'bearer'>('none');
  const [esCredId, setEsCredId] = useState('');
  const [esUser, setEsUser] = useState('elastic');
  const [esPassword, setEsPassword] = useState('');
  const [esHasPassword, setEsHasPassword] = useState(false);
  const [esApiKey, setEsApiKey] = useState('');
  const [esHasApiKey, setEsHasApiKey] = useState(false);
  const [esBearerToken, setEsBearerToken] = useState('');
  const [esHasBearerToken, setEsHasBearerToken] = useState(false);
  const [esDefaultIndex, setEsDefaultIndex] = useState('');
  const [esTlsSkipVerify, setEsTlsSkipVerify] = useState(false);
  const [esReadOnly, setEsReadOnly] = useState(false);
  const [esMarkColor, setEsMarkColor] = useState('');

  const [testing, setTesting] = useState(false);
  const [testBanner, setTestBanner] = useState<{ ok: boolean; text: string } | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const opsKind = useMemo(() => resolveEditableOpsKind(asset), [asset]);
  const userGroups = useMemo(() => groups.filter(isUserGroup), [groups]);
  const terminalNodes = useMemo(
    () => assets.filter((a) => a.is_primary_node && Boolean(a.host_node_id)),
    [assets],
  );
  const sshCandidateAssets = useMemo(
    () =>
      assets.filter(
        (a) =>
          a.id !== asset?.id &&
          (a.kind === 'ssh' || a.kind === 'server' || a.kind === 'nas' || a.kind === 'edge'),
      ),
    [assets, asset?.id],
  );

  const hydrateOpsConfig = (cfg: AssetOpsConfigView, kind: EditableOpsKind) => {
    if (kind === 'ssh') {
      const s = cfg.ssh;
      const ak = (s.authKind || (s.credentialId ? 'credential' : 'password')) as SshAuthKind;
      setSshAuth({
        username: s.username || 'root',
        authKind: ak,
        password: '',
        privateKey: '',
        passphrase: '',
        mfaPrimaryAuth: (s.mfaPrimaryAuth || 'password') as MfaPrimaryAuth,
        totpSecret: '',
        oneTimeCode: '',
        credentialId: s.credentialId || '',
      });
      setSshSaved({
        hasPassword: s.hasPassword,
        hasPrivateKey: s.hasPrivateKey,
        hasPassphrase: s.hasPassphrase,
        hasTotpSecret: s.hasTotpSecret,
      });
      setSshJumpHostId(s.jumpHostAssetId || '');
      setSshDefaultDir(s.defaultDir || '');
      if (!asset?.target_host && s.host) setTargetHost(s.host);
      if (asset?.target_port == null && s.port) setTargetPort(String(s.port));
    } else if (kind === 'mysql') {
      const m = cfg.mysql;
      setDbCredId(m.credentialId || '');
      setDbUser(m.username || 'root');
      setDbPassword('');
      setDbHasPassword(Boolean(m.hasPassword));
      setDbName(m.database || '');
      setDbTls(Boolean(m.tls));
      if (!asset?.target_host && m.host) setTargetHost(m.host);
      if (asset?.target_port == null && m.port) setTargetPort(String(m.port));
    } else if (kind === 'postgres') {
      const p = cfg.postgres;
      if (p) {
        setDbCredId(p.credentialId || '');
        setDbUser(p.username || 'postgres');
        setDbPassword('');
        setDbHasPassword(Boolean(p.hasPassword));
        setDbName(p.database || '');
        setDbTls(Boolean(p.tls));
        if (!asset?.target_host && p.host) setTargetHost(p.host);
        if (asset?.target_port == null && p.port) setTargetPort(String(p.port));
      }
    } else if (kind === 'redis') {
      const r = cfg.redis;
      if (r) {
        setRedisCredId(r.credentialId || '');
        setRedisUser(r.username || '');
        setRedisPassword('');
        setRedisHasPassword(Boolean(r.hasPassword));
        setRedisDbIndex(String(r.database ?? 0));
        setRedisTls(Boolean(r.tls));
        if (!asset?.target_host && r.host) setTargetHost(r.host);
        if (asset?.target_port == null && r.port) setTargetPort(String(r.port));
      }
    } else if (kind === 'sqlite') {
      const sq = cfg.sqlite;
      if (sq) {
        setSqlitePath(sq.path || '');
        setSqliteSshAssetId(sq.sshAssetId || '');
        setSqliteReadOnly(Boolean(sq.readOnly));
      }
    } else if (kind === 'docker') {
      const d = cfg.docker;
      if (d) {
        setDockerEndpoint(d.endpoint || '');
        setDockerSshAssetId(d.sshAssetId || '');
      }
    } else if (kind === 's3') {
      const s3 = cfg.s3;
      if (s3) {
        setS3Endpoint(s3.endpoint || '');
        setS3Region(s3.region || 'us-east-1');
        setS3Bucket(s3.bucket || '');
        setS3CredId(s3.credentialId || '');
        setS3AccessKeyId(s3.accessKeyId || '');
        setS3SecretAccessKey('');
        setS3HasSecret(Boolean(s3.hasSecretAccessKey));
        setS3PathStyle(Boolean(s3.pathStyle));
      }
    } else if (kind === 'elasticsearch') {
      const es = cfg.elasticsearch;
      if (es) {
        setEsEndpoint(es.endpoint || '');
        const at = (es.authType || 'none').toLowerCase();
        setEsAuthType(
          at === 'basic' || at === 'api_key' || at === 'bearer' ? at : 'none',
        );
        setEsCredId(es.credentialId || '');
        setEsUser(es.username || 'elastic');
        setEsPassword('');
        setEsHasPassword(Boolean(es.hasPassword));
        setEsApiKey('');
        setEsHasApiKey(Boolean(es.hasApiKey));
        setEsBearerToken('');
        setEsHasBearerToken(Boolean(es.hasBearerToken));
        setEsDefaultIndex(es.defaultIndex || '');
        setEsTlsSkipVerify(Boolean(es.tlsSkipVerify));
        setEsReadOnly(Boolean(es.readOnly));
        setEsMarkColor(es.markColor || '');
      }
    }
  };

  const reloadCredentials = () => {
    void opsApi
      .listCredentials(accessKey)
      .then((list) => setVaultCredentials(Array.isArray(list) ? list : []))
      .catch(() => {});
  };

  useEffect(() => {
    if (!open || !asset) return;
    setName(asset.name || '');
    setAlias(asset.alias || '');
    setTags(Array.isArray(asset.tags) ? [...asset.tags] : []);
    setTagInput('');
    setTargetHost(asset.target_host || '');
    setTargetPort(asset.target_port != null ? String(asset.target_port) : '');
    setConnectorNodeId(asset.is_primary_node ? '' : asset.host_node_id || '');
    const curGroupIds = userGroups
      .filter((g) => assetBelongsToGroup(asset, g))
      .map((g) => g.id);
    setSelectedGroupIds(curGroupIds);
    setInitialUserGroupIds(curGroupIds);
    setTestBanner(null);

    // Reset ops config form defaults
    setSshAuth(defaultSshAuth());
    setSshSaved({});
    setSshJumpHostId('');
    setSshDefaultDir('');
    setDbCredId('');
    setDbUser(asset.kind === 'postgres' ? 'postgres' : 'root');
    setDbPassword('');
    setDbHasPassword(false);
    setDbName('');
    setDbTls(false);
    setRedisCredId('');
    setRedisUser('');
    setRedisPassword('');
    setRedisHasPassword(false);
    setRedisDbIndex('0');
    setRedisTls(false);
    setSqlitePath('');
    setSqliteSshAssetId('');
    setSqliteReadOnly(false);
    setDockerEndpoint('');
    setDockerSshAssetId('');
    setS3Endpoint('');
    setS3Region('us-east-1');
    setS3Bucket('');
    setS3CredId('');
    setS3AccessKeyId('');
    setS3SecretAccessKey('');
    setS3HasSecret(false);
    setS3PathStyle(true);
    setEsEndpoint('');
    setEsAuthType('none');
    setEsCredId('');
    setEsUser('elastic');
    setEsPassword('');
    setEsHasPassword(false);
    setEsApiKey('');
    setEsHasApiKey(false);
    setEsBearerToken('');
    setEsHasBearerToken(false);
    setEsDefaultIndex('');
    setEsTlsSkipVerify(false);
    setEsReadOnly(false);
    setEsMarkColor('');
    setOpsLoaded(false);

    const kind = resolveEditableOpsKind(asset);
    if (!kind) {
      setOpsLoading(false);
      return;
    }

    let cancelled = false;
    setOpsLoading(true);
    void Promise.all([
      opsApi.getConfig(accessKey, asset.id).catch(() => null),
      opsApi.listCredentials(accessKey).catch(() => []),
    ]).then(([cfg, creds]) => {
      if (cancelled) return;
      setVaultCredentials(Array.isArray(creds) ? creds : []);
      if (cfg) {
        hydrateOpsConfig(cfg, kind);
        setOpsLoaded(true);
      }
      setOpsLoading(false);
    });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, asset?.id]);

  if (!asset) return null;

  const commitTagInput = (raw: string) => {
    const parts = parseTagInput(raw);
    if (parts.length === 0) return;
    setTags((prev) => mergeTags(prev, parts));
    setTagInput('');
  };

  const removeTag = (tag: string) => {
    setTags((prev) => prev.filter((t) => t !== tag));
  };

  const buildOpsPatch = (parsedHost?: string | null, parsedPort?: number | null): UpdateOpsConfigInput | null => {
    if (!opsKind) return null;
    const effHost = parsedHost ?? (targetHost.trim() || '127.0.0.1');
    const effPort = parsedPort ?? (targetPort.trim() ? Number(targetPort.trim()) : undefined);

    if (opsKind === 'ssh') {
      return {
        ssh: {
          host: effHost,
          port: effPort || 22,
          username: sshAuth.username.trim(),
          authKind: sshAuth.authKind,
          password: sshAuth.password || undefined,
          privateKey: sshAuth.privateKey.trim() || undefined,
          passphrase: sshAuth.passphrase || undefined,
          mfaPrimaryAuth: sshAuth.mfaPrimaryAuth,
          totpSecret: sshAuth.totpSecret.trim() || undefined,
          credentialId: sshAuth.authKind === 'credential' ? sshAuth.credentialId || '' : '',
          defaultDir: sshDefaultDir.trim(),
          jumpHostAssetId: sshJumpHostId || '',
        },
      };
    }
    if (opsKind === 'mysql' || opsKind === 'postgres') {
      const pickedCred = dbCredId
        ? vaultCredentials.find((c) => c.id === dbCredId) ?? null
        : null;
      const defaultPort = opsKind === 'postgres' ? 5432 : 3306;
      const defaultUser = opsKind === 'postgres' ? 'postgres' : 'root';
      const patch = {
        host: effHost,
        port: effPort || defaultPort,
        username: pickedCred?.username || dbUser.trim() || defaultUser,
        password: dbCredId ? undefined : dbPassword || undefined,
        credentialId: dbCredId || '',
        database: dbName.trim(),
        tls: dbTls,
      };
      return opsKind === 'postgres' ? { postgres: patch } : { mysql: patch };
    }
    if (opsKind === 'redis') {
      const pickedCred = redisCredId
        ? vaultCredentials.find((c) => c.id === redisCredId) ?? null
        : null;
      const dbIdx = Number.parseInt(redisDbIndex.trim() || '0', 10);
      return {
        redis: {
          host: effHost,
          port: effPort || 6379,
          username: pickedCred?.username || redisUser.trim(),
          password: redisCredId ? undefined : redisPassword || undefined,
          credentialId: redisCredId || '',
          database: Number.isFinite(dbIdx) && dbIdx >= 0 ? dbIdx : 0,
          tls: redisTls,
        },
      };
    }
    if (opsKind === 'sqlite') {
      return {
        sqlite: {
          path: sqlitePath.trim(),
          sshAssetId: sqliteSshAssetId || '',
          readOnly: sqliteReadOnly,
        },
      };
    }
    if (opsKind === 'docker') {
      return {
        docker: {
          endpoint: dockerEndpoint.trim(),
          sshAssetId: dockerSshAssetId || '',
        },
      };
    }
    if (opsKind === 's3') {
      const pickedCred = s3CredId
        ? vaultCredentials.find((c) => c.id === s3CredId) ?? null
        : null;
      return {
        s3: {
          endpoint: s3Endpoint.trim(),
          region: s3Region.trim() || 'us-east-1',
          bucket: s3Bucket.trim(),
          accessKeyId: pickedCred?.username || s3AccessKeyId.trim(),
          secretAccessKey: s3CredId ? undefined : s3SecretAccessKey || undefined,
          credentialId: s3CredId || '',
          pathStyle: s3PathStyle,
        },
      };
    }
    if (opsKind === 'elasticsearch') {
      const pickedCred = esCredId
        ? vaultCredentials.find((c) => c.id === esCredId) ?? null
        : null;
      const derivedEndpoint =
        esEndpoint.trim() || deriveEsEndpoint(effHost, effPort || 9200);
      return {
        elasticsearch: {
          endpoint: derivedEndpoint,
          authType: esAuthType,
          username:
            esAuthType === 'basic'
              ? pickedCred?.username || esUser.trim()
              : '',
          password:
            esAuthType === 'basic' && !esCredId ? esPassword || undefined : undefined,
          apiKey: esAuthType === 'api_key' ? esApiKey.trim() || undefined : undefined,
          bearerToken:
            esAuthType === 'bearer' ? esBearerToken.trim() || undefined : undefined,
          credentialId: esAuthType === 'basic' ? esCredId || '' : '',
          defaultIndex: esDefaultIndex.trim(),
          tlsSkipVerify: esTlsSkipVerify,
          readOnly: esReadOnly,
          markColor: esMarkColor.trim(),
        },
      };
    }
    return null;
  };

  async function handleTestConnection() {
    if (!asset || !opsKind) return;
    const patch = buildOpsPatch();
    if (!patch) return;
    setTesting(true);
    setTestBanner(null);
    try {
      const res = await opsApi.testConnection(accessKey, asset.id, {
        kind: opsKind,
        ...(!asset.is_primary_node
          ? { connectorNodeId: connectorNodeId.trim() ? connectorNodeId.trim() : null }
          : {}),
        ...patch,
      });
      const info = [res.version, res.message].filter(Boolean).join(' · ');
      setTestBanner({
        ok: res.ok,
        text: res.ok
          ? `连接成功（${res.latencyMs}ms${info ? ` · ${info}` : ''}）`
          : res.message || '连接测试失败',
      });
    } catch (err) {
      setTestBanner({ ok: false, text: formatOpsError(err) });
    } finally {
      setTesting(false);
    }
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!asset) return;
    const trimmedName = name.trim();
    if (!trimmedName) {
      onNotify('资产名称不能为空', 'error');
      return;
    }

    // Flush any pending tag text the user typed without pressing Enter.
    const finalTags = [...tags];
    if (tagInput.trim()) {
      const existingLower = new Set(finalTags.map((t) => t.toLowerCase()));
      for (const p of tagInput
        .split(/[,，\s]+/)
        .map((s) => s.trim().replace(/^#+/, '').trim())
        .filter(Boolean)) {
        if (p.length > 32) {
          onNotify(`标签「${p}」最长 32 个字符`, 'error');
          return;
        }
        if (!existingLower.has(p.toLowerCase()) && finalTags.length < 32) {
          existingLower.add(p.toLowerCase());
          finalTags.push(p);
        }
      }
    }

    let parsedPort: number | null | undefined;
    let parsedHost: string | null | undefined;
    if (!asset.is_primary_node) {
      const hostTrimmed = targetHost.trim();
      parsedHost = hostTrimmed ? hostTrimmed : null;
      const portTrimmed = targetPort.trim();
      if (portTrimmed) {
        const n = Number(portTrimmed);
        if (!Number.isInteger(n) || n < 1 || n > 65535) {
          onNotify('目标端口必须是 1-65535 的整数', 'error');
          return;
        }
        parsedPort = n;
      } else {
        parsedPort = null;
      }
    }

    setSubmitting(true);
    try {
      await assetsApi.update(accessKey, asset.id, {
        name: trimmedName,
        alias: alias.trim(),
        tags: finalTags,
        ...(asset.is_primary_node
          ? {}
          : {
              target_host: parsedHost,
              target_port: parsedPort,
              connector_node_id: connectorNodeId.trim() ? connectorNodeId.trim() : null,
            }),
      });

      // Sync ops driver config (auth + host/port + driver-specific fields) when applicable
      if (opsKind && opsLoaded) {
        const patch = buildOpsPatch(parsedHost, parsedPort);
        if (patch) {
          await opsApi.saveConfig(accessKey, asset.id, patch);
        }
      }

      // Sync asset groups if modified (preserving hidden internal `personal-mesh` group membership)
      const prevSet = new Set(initialUserGroupIds);
      const nextSet = new Set(selectedGroupIds);
      const groupsChanged =
        prevSet.size !== nextSet.size ||
        Array.from(nextSet).some((id) => !prevSet.has(id));
      if (groupsChanged) {
        const preservedHiddenIds = groups
          .filter((g) => isSystemPersonalMeshGroup(g) && assetBelongsToGroup(asset, g))
          .map((g) => g.id);
        await groupsApi.setAssetGroups(
          accessKey,
          asset.id,
          Array.from(new Set([...selectedGroupIds, ...preservedHiddenIds])),
        );
      }

      onNotify(`已更新资产「${trimmedName}」`);
      onOpenChange(false);
      await onSaved();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      testId="dialog-assets-edit"
      title={`编辑资产 · ${asset.name}`}
      description={
        asset.is_primary_node
          ? '修改主控端展示名称（同步更新节点名）、备注别名、所属分组与标签。'
          : '修改服务资产名称、地址端口、代理路由、认证配置、所属分组与标签。'
      }
      className="max-w-xl"
    >
      <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3.5 text-xs">
        <div className="max-h-[72vh] space-y-3.5 overflow-y-auto pr-1">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <Label htmlFor="edit-asset-name" className="text-xs">
                资产名称 *
              </Label>
              <Input
                id="edit-asset-name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="例如：主力工作站 / 生产 MySQL"
                className="h-8 text-xs"
                maxLength={80}
                disabled={submitting}
                autoFocus
                required
              />
            </div>

            <div className="space-y-1.5">
              <Label htmlFor="edit-asset-alias" className="text-xs">
                备注别名（可选）
              </Label>
              <Input
                id="edit-asset-alias"
                value={alias}
                onChange={(e) => setAlias(e.target.value)}
                placeholder="例如：书房主机 / 香港节点"
                className="h-8 text-xs"
                maxLength={80}
                disabled={submitting}
              />
            </div>
          </div>

          {!asset.is_primary_node && (
            <>
              <div className="grid gap-3 sm:grid-cols-3">
                <div className="space-y-1.5">
                  <Label className="text-xs">类型</Label>
                  <div className="flex h-8 items-center gap-1.5 rounded-md border border-border/75 bg-muted/40 px-2.5 text-xs text-muted-foreground">
                    <AssetPlatformIcon
                      platform={asset.host_platform}
                      kind={asset.kind}
                      isPrimaryNode={false}
                      className="h-3.5 w-3.5 shrink-0"
                      colored
                    />
                    <span className="truncate font-medium text-foreground">
                      {getPlatformMeta(asset.host_platform, asset.kind, false).label}
                    </span>
                  </div>
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="edit-asset-host" className="text-xs">
                    目标主机 / IP
                  </Label>
                  <Input
                    id="edit-asset-host"
                    value={targetHost}
                    onChange={(e) => setTargetHost(e.target.value)}
                    placeholder="例如：127.0.0.1 或 db.internal"
                    className="h-8 font-mono text-xs"
                    maxLength={253}
                    disabled={submitting}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label htmlFor="edit-asset-port" className="text-xs">
                    端口
                  </Label>
                  <Input
                    id="edit-asset-port"
                    value={targetPort}
                    onChange={(e) => setTargetPort(e.target.value.replace(/[^\d]/g, ''))}
                    placeholder="如 22 / 3306"
                    className="h-8 font-mono text-xs"
                    inputMode="numeric"
                    maxLength={5}
                    disabled={submitting}
                  />
                </div>
              </div>

              <div className="space-y-1.5">
                <Label htmlFor="edit-asset-conn" className="text-xs">
                  代理路由（Connector）
                </Label>
                <Select
                  id="edit-asset-conn"
                  value={connectorNodeId}
                  onChange={(e) => setConnectorNodeId(e.target.value)}
                  disabled={submitting}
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
            </>
          )}

          {/* Ops Driver Auth & Connection Config */}
          {opsKind && (
            <div className="space-y-3 rounded-md border border-border/70 bg-muted/25 p-3">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] font-medium text-muted-foreground">
                  {opsKind === 'ssh' && 'SSH 认证与连接配置（支持 密码 / 私钥 / MFA / 凭据 / 跳板机）'}
                  {opsKind === 'mysql' && 'MySQL 连接凭据与参数'}
                  {opsKind === 'postgres' && 'PostgreSQL 连接凭据与参数'}
                  {opsKind === 'redis' && 'Redis 连接凭据与参数'}
                  {opsKind === 'sqlite' && 'SQLite 数据库路径与远程委托'}
                  {opsKind === 'docker' && 'Docker 引擎端点与远程委托'}
                  {opsKind === 's3' && 'S3 对象存储配置'}
                  {opsKind === 'elasticsearch' && 'Elasticsearch / OpenSearch 连接与认证配置'}
                </span>
                {opsLoading && (
                  <span className="inline-flex items-center gap-1 text-[10.5px] text-muted-foreground">
                    <Loader2 className="h-3 w-3 animate-spin" />
                    加载配置中…
                  </span>
                )}
              </div>

              {!opsLoading && opsKind === 'ssh' && (
                <>
                  <SshAuthFields
                    accessKey={accessKey}
                    assetId={asset.id}
                    value={sshAuth}
                    saved={sshSaved}
                    onChange={(patch) => setSshAuth((prev) => ({ ...prev, ...patch }))}
                    showOneTimeCode={false}
                    onNotify={onNotify}
                    credentials={vaultCredentials}
                    onCredentialsReload={reloadCredentials}
                  />
                  <div className="grid gap-3 border-t border-border/60 pt-2.5 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">跳板机（可选）</Label>
                      <Select
                        value={sshJumpHostId}
                        onChange={(e) => setSshJumpHostId(e.target.value)}
                        disabled={submitting}
                        className="h-8 text-xs"
                      >
                        <option value="">直连（不使用跳板机）</option>
                        {sshCandidateAssets.map((cand) => (
                          <option key={cand.id} value={cand.id}>
                            {cand.name} ({cand.target_host || cand.virtual_ip || cand.kind})
                          </option>
                        ))}
                      </Select>
                    </div>
                    <div className="space-y-1">
                      <Label className="text-xs">默认工作目录（可选）</Label>
                      <Input
                        value={sshDefaultDir}
                        onChange={(e) => setSshDefaultDir(e.target.value)}
                        placeholder="如 /opt/app"
                        className="h-8 font-mono text-xs"
                        disabled={submitting}
                      />
                    </div>
                  </div>
                </>
              )}

              {!opsLoading &&
                (opsKind === 'mysql' || opsKind === 'postgres') &&
                (() => {
                  const scope = opsKind === 'postgres' ? 'postgres' : 'mysql';
                  const creds = vaultCredentials.filter((c) => credentialSupportsScope(c, scope));
                  const picked = dbCredId ? creds.find((c) => c.id === dbCredId) ?? null : null;
                  return (
                    <>
                      <div className="space-y-1">
                        <Label className="text-xs">从账号库选择（或手动填写）</Label>
                        <Select
                          value={dbCredId}
                          onChange={(e) => setDbCredId(e.target.value)}
                          disabled={submitting}
                          className="h-8 text-xs"
                        >
                          <option value="">手动填写账号密码</option>
                          {creds.map((c) => (
                            <option key={c.id} value={c.id}>
                              {formatCredentialOptionLabel(c)}
                            </option>
                          ))}
                        </Select>
                      </div>
                      {picked ? (
                        <div className="space-y-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                          <div>
                            已绑定账号库凭据 <strong>{picked.name}</strong>（
                            <code className="font-mono">
                              {picked.username || (opsKind === 'postgres' ? 'postgres' : 'root')}
                            </code>
                            ）
                          </div>
                          {picked.hasPassword && (
                            <SavedSecretReveal
                              label="查看凭据密码明文"
                              resetKey={`${picked.id}:${open}`}
                              fetchSecret={() =>
                                opsApi.revealCredential(accessKey, picked.id).then((r) => r.password)
                              }
                              onNotify={onNotify}
                            />
                          )}
                        </div>
                      ) : (
                        <div className="grid gap-3 sm:grid-cols-2">
                          <div className="space-y-1">
                            <Label className="text-xs">用户名</Label>
                            <Input
                              value={dbUser}
                              onChange={(e) => setDbUser(e.target.value)}
                              placeholder={opsKind === 'postgres' ? 'postgres' : 'root'}
                              className="h-8 font-mono text-xs"
                              disabled={submitting}
                            />
                          </div>
                          <div className="space-y-1">
                            <Label className="text-xs">
                              密码{dbHasPassword ? '（已保存，留空保持不变）' : ''}
                            </Label>
                            <Input
                              type="password"
                              value={dbPassword}
                              onChange={(e) => setDbPassword(e.target.value)}
                              placeholder={dbHasPassword ? '••••••••（留空不修改）' : '数据库密码'}
                              className="h-8 text-xs"
                              disabled={submitting}
                            />
                            {dbHasPassword && asset?.id && (
                              <SavedSecretReveal
                                resetKey={`${asset.id}:${opsKind}:${open}`}
                                fetchSecret={() =>
                                  opsApi
                                    .revealAssetConfigSecrets(accessKey, asset.id)
                                    .then((r) =>
                                      opsKind === 'postgres' ? r.postgresPassword : r.mysqlPassword,
                                    )
                                }
                                onNotify={onNotify}
                              />
                            )}
                          </div>
                        </div>
                      )}
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">默认数据库（可选）</Label>
                          <Input
                            value={dbName}
                            onChange={(e) => setDbName(e.target.value)}
                            placeholder="留空可在工作台自由切换"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                        <div className="flex items-end pb-1.5">
                          <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                            <input
                              type="checkbox"
                              checked={dbTls}
                              onChange={(e) => setDbTls(e.target.checked)}
                              className="h-3.5 w-3.5 rounded border-border accent-primary"
                            />
                            <span>启用 TLS 加密连接</span>
                          </label>
                        </div>
                      </div>
                    </>
                  );
                })()}

              {!opsLoading &&
                opsKind === 'redis' &&
                (() => {
                  const creds = vaultCredentials.filter((c) => credentialSupportsScope(c, 'redis'));
                  const picked = redisCredId
                    ? creds.find((c) => c.id === redisCredId) ?? null
                    : null;
                  return (
                    <>
                      <div className="space-y-1">
                        <Label className="text-xs">从账号库选择（或手动填写）</Label>
                        <Select
                          value={redisCredId}
                          onChange={(e) => setRedisCredId(e.target.value)}
                          disabled={submitting}
                          className="h-8 text-xs"
                        >
                          <option value="">手动填写认证信息</option>
                          {creds.map((c) => (
                            <option key={c.id} value={c.id}>
                              {formatCredentialOptionLabel(c)}
                            </option>
                          ))}
                        </Select>
                      </div>
                      {picked ? (
                        <div className="space-y-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                          <div>
                            已绑定账号库凭据 <strong>{picked.name}</strong>
                            {picked.username ? (
                              <>
                                （ACL 用户：<code className="font-mono">{picked.username}</code>）
                              </>
                            ) : (
                              <>（密码认证）</>
                            )}
                          </div>
                          {picked.hasPassword && (
                            <SavedSecretReveal
                              label="查看凭据密码明文"
                              resetKey={`${picked.id}:${open}`}
                              fetchSecret={() =>
                                opsApi.revealCredential(accessKey, picked.id).then((r) => r.password)
                              }
                              onNotify={onNotify}
                            />
                          )}
                        </div>
                      ) : (
                        <div className="grid gap-3 sm:grid-cols-2">
                          <div className="space-y-1">
                            <Label className="text-xs">用户名（ACL，可选）</Label>
                            <Input
                              value={redisUser}
                              onChange={(e) => setRedisUser(e.target.value)}
                              placeholder="默认留空"
                              className="h-8 font-mono text-xs"
                              disabled={submitting}
                            />
                          </div>
                          <div className="space-y-1">
                            <Label className="text-xs">
                              密码{redisHasPassword ? '（已保存，留空不变）' : ''}
                            </Label>
                            <Input
                              type="password"
                              value={redisPassword}
                              onChange={(e) => setRedisPassword(e.target.value)}
                              placeholder={redisHasPassword ? '••••••••（留空不修改）' : '无密码留空'}
                              className="h-8 text-xs"
                              disabled={submitting}
                            />
                            {redisHasPassword && asset?.id && (
                              <SavedSecretReveal
                                resetKey={`${asset.id}:redis:${open}`}
                                fetchSecret={() =>
                                  opsApi
                                    .revealAssetConfigSecrets(accessKey, asset.id)
                                    .then((r) => r.redisPassword)
                                }
                                onNotify={onNotify}
                              />
                            )}
                          </div>
                        </div>
                      )}
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">默认 DB 编号</Label>
                          <Input
                            value={redisDbIndex}
                            onChange={(e) => setRedisDbIndex(e.target.value.replace(/[^\d]/g, ''))}
                            placeholder="0"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                        <div className="flex items-end pb-1.5">
                          <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                            <input
                              type="checkbox"
                              checked={redisTls}
                              onChange={(e) => setRedisTls(e.target.checked)}
                              className="h-3.5 w-3.5 rounded border-border accent-primary"
                            />
                            <span>启用 TLS (rediss://)</span>
                          </label>
                        </div>
                      </div>
                    </>
                  );
                })()}

              {!opsLoading && opsKind === 'sqlite' && (
                <>
                  <div className="space-y-1">
                    <Label className="text-xs">SQLite 文件路径</Label>
                    <Input
                      value={sqlitePath}
                      onChange={(e) => setSqlitePath(e.target.value)}
                      placeholder="/var/lib/app/data.db"
                      className="h-8 font-mono text-xs"
                      disabled={submitting}
                    />
                  </div>
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label className="text-xs">远程 SSH 宿主机（可选）</Label>
                      <Select
                        value={sqliteSshAssetId}
                        onChange={(e) => setSqliteSshAssetId(e.target.value)}
                        disabled={submitting}
                        className="h-8 text-xs"
                      >
                        <option value="">服务端本地文件</option>
                        {sshCandidateAssets.map((cand) => (
                          <option key={cand.id} value={cand.id}>
                            经 SSH：{cand.name}
                          </option>
                        ))}
                      </Select>
                    </div>
                    <div className="flex items-end pb-1.5">
                      <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                        <input
                          type="checkbox"
                          checked={sqliteReadOnly}
                          onChange={(e) => setSqliteReadOnly(e.target.checked)}
                          className="h-3.5 w-3.5 rounded border-border accent-primary"
                        />
                        <span>仅只读访问</span>
                      </label>
                    </div>
                  </div>
                </>
              )}

              {!opsLoading && opsKind === 'docker' && (
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1">
                    <Label className="text-xs">Docker Endpoint</Label>
                    <Input
                      value={dockerEndpoint}
                      onChange={(e) => setDockerEndpoint(e.target.value)}
                      placeholder="unix:///var/run/docker.sock 或 tcp://..."
                      className="h-8 font-mono text-xs"
                      disabled={submitting}
                    />
                  </div>
                  <div className="space-y-1">
                    <Label className="text-xs">经 SSH 委托（可选）</Label>
                    <Select
                      value={dockerSshAssetId}
                      onChange={(e) => setDockerSshAssetId(e.target.value)}
                      disabled={submitting}
                      className="h-8 text-xs"
                    >
                      <option value="">直连 Docker Endpoint</option>
                      {sshCandidateAssets.map((cand) => (
                        <option key={cand.id} value={cand.id}>
                          经 SSH：{cand.name}
                        </option>
                      ))}
                    </Select>
                  </div>
                </div>
              )}

              {!opsLoading &&
                opsKind === 's3' &&
                (() => {
                  const creds = vaultCredentials.filter(isS3CompatibleCredential);
                  const picked = s3CredId ? creds.find((c) => c.id === s3CredId) ?? null : null;
                  return (
                    <>
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">Endpoint URL</Label>
                          <Input
                            value={s3Endpoint}
                            onChange={(e) => setS3Endpoint(e.target.value)}
                            placeholder="https://s3.amazonaws.com 或 http://127.0.0.1:9000"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                        <div className="space-y-1">
                          <Label className="text-xs">Region</Label>
                          <Input
                            value={s3Region}
                            onChange={(e) => setS3Region(e.target.value)}
                            placeholder="us-east-1"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                      </div>
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">默认 Bucket（可选）</Label>
                          <Input
                            value={s3Bucket}
                            onChange={(e) => setS3Bucket(e.target.value)}
                            placeholder="留空浏览全部桶"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                        <div className="space-y-1">
                          <Label className="text-xs">从账号库选择 AK/SK</Label>
                          <Select
                            value={s3CredId}
                            onChange={(e) => setS3CredId(e.target.value)}
                            disabled={submitting}
                            className="h-8 text-xs"
                          >
                            <option value="">手动填写 AccessKey / SecretKey</option>
                            {creds.map((c) => (
                              <option key={c.id} value={c.id}>
                                {formatCredentialOptionLabel(c)}
                              </option>
                            ))}
                          </Select>
                        </div>
                      </div>
                      {picked ? (
                        <div className="space-y-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                          <div>
                            已绑定账号库凭据 <strong>{picked.name}</strong>（AK:{' '}
                            <code className="font-mono">{picked.username || '-'}</code>）
                          </div>
                          {picked.hasPassword && (
                            <SavedSecretReveal
                              label="查看凭据 SecretKey 明文"
                              resetKey={`${picked.id}:${open}`}
                              fetchSecret={() =>
                                opsApi.revealCredential(accessKey, picked.id).then((r) => r.password)
                              }
                              onNotify={onNotify}
                            />
                          )}
                        </div>
                      ) : (
                        <div className="grid gap-3 sm:grid-cols-2">
                          <div className="space-y-1">
                            <Label className="text-xs">Access Key ID</Label>
                            <Input
                              value={s3AccessKeyId}
                              onChange={(e) => setS3AccessKeyId(e.target.value)}
                              placeholder="AKIA... / minioadmin"
                              className="h-8 font-mono text-xs"
                              disabled={submitting}
                            />
                          </div>
                          <div className="space-y-1">
                            <Label className="text-xs">
                              Secret Access Key{s3HasSecret ? '（已保存，留空不变）' : ''}
                            </Label>
                            <Input
                              type="password"
                              value={s3SecretAccessKey}
                              onChange={(e) => setS3SecretAccessKey(e.target.value)}
                              placeholder={s3HasSecret ? '••••••••（留空不修改）' : 'Secret Key'}
                              className="h-8 text-xs"
                              disabled={submitting}
                            />
                            {s3HasSecret && asset?.id && (
                              <SavedSecretReveal
                                label="查看已存 SecretKey 明文"
                                resetKey={`${asset.id}:s3:${open}`}
                                fetchSecret={() =>
                                  opsApi
                                    .revealAssetConfigSecrets(accessKey, asset.id)
                                    .then((r) => r.s3SecretAccessKey)
                                }
                                onNotify={onNotify}
                              />
                            )}
                          </div>
                        </div>
                      )}
                      <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                        <input
                          type="checkbox"
                          checked={s3PathStyle}
                          onChange={(e) => setS3PathStyle(e.target.checked)}
                          className="h-3.5 w-3.5 rounded border-border accent-primary"
                        />
                        <span>使用 Path-Style 路径风格（MinIO / 自建对象存储推荐开启）</span>
                      </label>
                    </>
                  );
                })()}

              {!opsLoading &&
                opsKind === 'elasticsearch' &&
                (() => {
                  const creds = vaultCredentials.filter((c) =>
                    credentialSupportsScope(c, 'elasticsearch'),
                  );
                  const picked = esCredId ? creds.find((c) => c.id === esCredId) ?? null : null;
                  return (
                    <>
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">Endpoint URL</Label>
                          <Input
                            value={esEndpoint}
                            onChange={(e) => setEsEndpoint(e.target.value)}
                            placeholder="https://127.0.0.1:9200 或 http://10.0.0.8:9200"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                        <div className="space-y-1">
                          <Label className="text-xs">认证方式</Label>
                          <Select
                            value={esAuthType}
                            onChange={(e) =>
                              setEsAuthType(
                                e.target.value as 'none' | 'basic' | 'api_key' | 'bearer',
                              )
                            }
                            disabled={submitting}
                            className="h-8 text-xs"
                          >
                            <option value="none">无认证（None）</option>
                            <option value="basic">Basic 用户名密码</option>
                            <option value="api_key">API Key（id:secret / Base64）</option>
                            <option value="bearer">Bearer Token</option>
                          </Select>
                        </div>
                      </div>
                      {esAuthType === 'basic' && (
                        <>
                          <div className="space-y-1">
                            <Label className="text-xs">从账号库选择</Label>
                            <Select
                              value={esCredId}
                              onChange={(e) => setEsCredId(e.target.value)}
                              disabled={submitting}
                              className="h-8 text-xs"
                            >
                              <option value="">手动填写用户名 / 密码</option>
                              {creds.map((c) => (
                                <option key={c.id} value={c.id}>
                                  {formatCredentialOptionLabel(c)}
                                </option>
                              ))}
                            </Select>
                          </div>
                          {picked ? (
                            <div className="space-y-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">
                              <div>
                                已绑定账号库凭据 <strong>{picked.name}</strong>（
                                <code className="font-mono">{picked.username || 'elastic'}</code>）
                              </div>
                              {picked.hasPassword && (
                                <SavedSecretReveal
                                  label="查看凭据密码明文"
                                  resetKey={`${picked.id}:${open}`}
                                  fetchSecret={() =>
                                    opsApi
                                      .revealCredential(accessKey, picked.id)
                                      .then((r) => r.password)
                                  }
                                  onNotify={onNotify}
                                />
                              )}
                            </div>
                          ) : (
                            <div className="grid gap-3 sm:grid-cols-2">
                              <div className="space-y-1">
                                <Label className="text-xs">用户名</Label>
                                <Input
                                  value={esUser}
                                  onChange={(e) => setEsUser(e.target.value)}
                                  placeholder="elastic"
                                  className="h-8 font-mono text-xs"
                                  disabled={submitting}
                                />
                              </div>
                              <div className="space-y-1">
                                <Label className="text-xs">
                                  密码{esHasPassword ? '（已保存，留空不变）' : ''}
                                </Label>
                                <Input
                                  type="password"
                                  value={esPassword}
                                  onChange={(e) => setEsPassword(e.target.value)}
                                  placeholder={esHasPassword ? '••••••••（留空不修改）' : 'Password'}
                                  className="h-8 text-xs"
                                  disabled={submitting}
                                />
                                {esHasPassword && asset?.id && (
                                  <SavedSecretReveal
                                    resetKey={`${asset.id}:es-pw:${open}`}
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
                          )}
                        </>
                      )}
                      {esAuthType === 'api_key' && (
                        <div className="space-y-1">
                          <Label className="text-xs">
                            API Key{esHasApiKey ? '（已保存，留空不变）' : ''}
                          </Label>
                          <Input
                            type="password"
                            value={esApiKey}
                            onChange={(e) => setEsApiKey(e.target.value)}
                            placeholder={esHasApiKey ? '••••••••（留空不修改）' : 'id:api_key 或 Base64'}
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                          {esHasApiKey && asset?.id && (
                            <SavedSecretReveal
                              label="查看已存 API Key 明文"
                              resetKey={`${asset.id}:es-ak:${open}`}
                              fetchSecret={() =>
                                opsApi
                                  .revealAssetConfigSecrets(accessKey, asset.id)
                                  .then((r) => r.esApiKey)
                              }
                              onNotify={onNotify}
                            />
                          )}
                        </div>
                      )}
                      {esAuthType === 'bearer' && (
                        <div className="space-y-1">
                          <Label className="text-xs">
                            Bearer Token{esHasBearerToken ? '（已保存，留空不变）' : ''}
                          </Label>
                          <Input
                            type="password"
                            value={esBearerToken}
                            onChange={(e) => setEsBearerToken(e.target.value)}
                            placeholder={esHasBearerToken ? '••••••••（留空不修改）' : 'Bearer token'}
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                          {esHasBearerToken && asset?.id && (
                            <SavedSecretReveal
                              label="查看已存 Bearer Token 明文"
                              resetKey={`${asset.id}:es-bt:${open}`}
                              fetchSecret={() =>
                                opsApi
                                  .revealAssetConfigSecrets(accessKey, asset.id)
                                  .then((r) => r.esBearerToken)
                              }
                              onNotify={onNotify}
                            />
                          )}
                        </div>
                      )}
                      <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label className="text-xs">默认索引 / 模式（可选）</Label>
                          <Input
                            value={esDefaultIndex}
                            onChange={(e) => setEsDefaultIndex(e.target.value)}
                            placeholder="logs-*"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                        <div className="space-y-1">
                          <Label className="text-xs">环境标记色（可选）</Label>
                          <Input
                            value={esMarkColor}
                            onChange={(e) => setEsMarkColor(e.target.value)}
                            placeholder="#10b981 / #ef4444"
                            className="h-8 font-mono text-xs"
                            disabled={submitting}
                          />
                        </div>
                      </div>
                      <div className="flex flex-wrap gap-4">
                        <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                          <input
                            type="checkbox"
                            checked={esTlsSkipVerify}
                            onChange={(e) => setEsTlsSkipVerify(e.target.checked)}
                            className="h-3.5 w-3.5 rounded border-border accent-primary"
                          />
                          <span>跳过自签名 TLS 证书校验，ES 8.x 常用</span>
                        </label>
                        <label className="flex cursor-pointer items-center gap-2 text-[11.5px] text-muted-foreground hover:text-foreground">
                          <input
                            type="checkbox"
                            checked={esReadOnly}
                            onChange={(e) => setEsReadOnly(e.target.checked)}
                            className="h-3.5 w-3.5 rounded border-border accent-primary"
                          />
                          <span>只读保护模式</span>
                        </label>
                      </div>
                    </>
                  );
                })()}

              {testBanner && (
                <div
                  className={cn(
                    'flex items-start gap-1.5 rounded-md border px-2.5 py-1.5 text-[11px]',
                    testBanner.ok
                      ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                      : 'border-destructive/40 bg-destructive/10 text-destructive',
                  )}
                >
                  {testBanner.ok ? (
                    <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                  ) : (
                    <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                  )}
                  <span className="break-all">{testBanner.text}</span>
                </div>
              )}
            </div>
          )}

          {/* Asset Groups Multi-Select */}
          {userGroups.length > 0 && (
            <div className="space-y-1.5 rounded-md border border-border/75 bg-muted/20 p-2.5">
              <div className="flex items-center justify-between text-[11px]">
                <Label className="text-xs">所属资产分组（可选，可多选）</Label>
                {selectedGroupIds.length > 0 && (
                  <button
                    type="button"
                    onClick={() => setSelectedGroupIds([])}
                    className="text-muted-foreground hover:text-foreground hover:underline"
                  >
                    移回默认分组
                  </button>
                )}
              </div>
              <div className="flex flex-wrap gap-1.5">
                {userGroups.map((grp) => {
                  const active = selectedGroupIds.includes(grp.id);
                  const style = getGroupColorStyle(grp.color);
                  return (
                    <button
                      key={grp.id}
                      type="button"
                      disabled={submitting}
                      onClick={() =>
                        setSelectedGroupIds((prev) =>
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

          {/* Asset Tags */}
          <div className="space-y-1.5">
            <Label htmlFor="edit-asset-tags" className="text-xs">
              标签（{tags.length}/32）
            </Label>
            <div className="flex flex-wrap items-center gap-1.5 rounded-md border border-border/80 bg-background/80 p-1.5">
              {tags.map((tag) => {
                const style = getTagColorStyle(tag);
                return (
                  <span
                    key={tag}
                    className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 text-[11px] font-medium ${style.badge}`}
                  >
                    <Hash className="h-2.5 w-2.5 opacity-75" />
                    <span>{tag}</span>
                    <button
                      type="button"
                      onClick={() => removeTag(tag)}
                      disabled={submitting}
                      className="opacity-70 hover:text-destructive hover:opacity-100"
                      aria-label={`移除标签 ${tag}`}
                      data-testid={`assets-tag-remove-${tag}`}
                    >
                      <X className="h-2.5 w-2.5" />
                    </button>
                  </span>
                );
              })}
              <div className="flex min-w-[140px] flex-1 items-center gap-1">
                <input
                  id="edit-asset-tags"
                  type="text"
                  value={tagInput}
                  onChange={(e) => setTagInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ',') {
                      e.preventDefault();
                      commitTagInput(tagInput);
                    } else if (e.key === 'Backspace' && !tagInput && tags.length > 0) {
                      setTags((prev) => prev.slice(0, -1));
                    }
                  }}
                  placeholder="输入标签后回车添加…"
                  disabled={submitting}
                  className="h-6 w-full bg-transparent px-1 text-xs text-foreground outline-none placeholder:text-muted-foreground/70"
                />
                {tagInput.trim() && (
                  <button
                    type="button"
                    aria-label="添加输入的标签"
                    data-testid="assets-tag-add"
                    onClick={() => commitTagInput(tagInput)}
                    className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded bg-primary/15 px-1.5 text-[10px] font-medium text-primary hover:bg-primary/25"
                  >
                    <Plus className="h-2.5 w-2.5" />
                    添加
                  </button>
                )}
              </div>
            </div>
            {existingTags.filter((item) => !tags.some((t) => t.toLowerCase() === item.tag.toLowerCase()))
              .length > 0 && (
              <div className="flex flex-wrap items-center gap-1 pt-0.5">
                <span className="text-[10.5px] text-muted-foreground">常用标签：</span>
                {existingTags
                  .filter((item) => !tags.some((t) => t.toLowerCase() === item.tag.toLowerCase()))
                  .slice(0, 12)
                  .map((item) => (
                    <button
                      key={item.tag}
                      type="button"
                      disabled={submitting}
                      onClick={() => setTags((prev) => mergeTags(prev, [item.tag]))}
                      className="inline-flex items-center gap-0.5 rounded border border-border/70 bg-muted/40 px-1.5 py-0.5 text-[10.5px] text-muted-foreground transition-colors hover:border-primary/45 hover:bg-primary/10 hover:text-foreground"
                    >
                      <Plus className="h-2.5 w-2.5 opacity-70" />
                      <span>{item.tag}</span>
                    </button>
                  ))}
              </div>
            )}
          </div>
        </div>

        <div className="flex items-center justify-between gap-2 border-t border-border/70 pt-3">
          <div>
            {opsKind && (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-8 gap-1.5 px-2.5 text-xs font-medium text-emerald-600 hover:bg-emerald-500/10 hover:text-emerald-500 dark:text-emerald-400 dark:hover:text-emerald-300"
                disabled={submitting || testing || opsLoading}
                aria-label={`测试 ${asset?.name ?? ''} 连接`}
                data-testid="conn-test"
                onClick={() => void handleTestConnection()}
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
              variant="outline"
              size="sm"
              className="h-8 text-xs"
              disabled={submitting}
              data-testid="conn-cancel"
              onClick={() => onOpenChange(false)}
            >
              取消
            </Button>
            <Button
              type="submit"
              size="sm"
              className="h-8 text-xs"
              disabled={submitting || !name.trim()}
              data-testid="conn-save"
            >
              {submitting && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
              保存修改
            </Button>
          </div>
        </div>
      </form>
    </Dialog>
  );
}

interface DeleteAssetDialogProps {
  asset: DesktopAssetSummary | null;
  onClose: () => void;
  accessKey: string;
  isSelfHost?: boolean;
  onDeleted: (assetId: string) => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function DeleteAssetDialog({
  asset,
  onClose,
  accessKey,
  isSelfHost = false,
  onDeleted,
  onNotify,
}: DeleteAssetDialogProps) {
  const [forceOnline, setForceOnline] = useState(false);
  const [needsForcePrompt, setNeedsForcePrompt] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    setForceOnline(false);
    setNeedsForcePrompt(Boolean(asset?.is_primary_node && asset?.online));
  }, [asset]);

  if (!asset) return null;

  const meta = getPlatformMeta(asset.host_platform, asset.kind, asset.is_primary_node);
  const endpoint =
    asset.virtual_ip ||
    (asset.target_host
      ? `${asset.target_host}${asset.target_port ? `:${asset.target_port}` : ''}`
      : asset.id);
  const requireForceCheck = Boolean(asset.is_primary_node && (asset.online || needsForcePrompt));

  async function handleConfirm() {
    if (!asset) return;
    setBusy(true);
    try {
      await assetsApi.remove(accessKey, asset.id, { force: forceOnline });
      onNotify(`已删除资产「${asset.name}」`);
      const deletedId = asset.id;
      onClose();
      await onDeleted(deletedId);
    } catch (err) {
      if (err instanceof AssetApiError && err.status === 409) {
        setNeedsForcePrompt(true);
      }
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={Boolean(asset)}
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
      testId="dialog-assets-delete"
      title={`删除资产 · ${asset.name}`}
      description={
        asset.is_primary_node
          ? '此操作将从控制面移除该设备节点与资产记录，且无法自动撤销。'
          : '此操作将删除该外部服务资产及其运维连接配置、分组关联与资产策略。'
      }
      className="max-w-md"
    >
      <div className="space-y-3.5 text-xs">
        <div className="flex items-center gap-2.5 rounded-lg border border-border/80 bg-sidebar/70 p-2.5">
          <span
            className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-lg ${meta.avatarClass}`}
          >
            <AssetPlatformIcon
              platform={asset.host_platform}
              kind={asset.kind}
              isPrimaryNode={asset.is_primary_node}
              className="h-4 w-4"
              colored={false}
            />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5">
              <span className="truncate font-semibold text-foreground">{asset.name}</span>
              <Badge
                variant={asset.online ? 'success' : 'secondary'}
                className="px-1.5 py-0 text-[10px]"
              >
                {asset.online ? '在线' : '离线'}
              </Badge>
            </div>
            <div className="truncate font-mono text-[10.5px] text-muted-foreground">
              {meta.label} · {endpoint}
            </div>
          </div>
        </div>

        {isSelfHost && (
          <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-2 text-[11px] leading-relaxed text-destructive">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            <span>
              <strong>注意：这是当前正在运行桌面控制台的本机节点！</strong>
              移除后当前节点将立即从控制面解绑并断开组网，需要重新入网才能恢复。
            </span>
          </div>
        )}

        {requireForceCheck && (
          <div className="space-y-2 rounded-md border border-amber-500/35 bg-amber-500/10 px-2.5 py-2 text-[11px] leading-relaxed text-amber-700 dark:text-amber-300">
            <div className="flex items-start gap-2">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>
                该设备节点当前处于<strong>在线</strong>状态。建议先在设备端停止或解绑节点；若设备已失联或确定要立即踢出，请勾选下方强制移除选项。
              </span>
            </div>
            <label className="flex cursor-pointer items-center gap-2 pt-0.5 font-medium text-foreground">
              <input
                type="checkbox"
                checked={forceOnline}
                onChange={(e) => setForceOnline(e.target.checked)}
                disabled={busy}
                className="h-3.5 w-3.5 rounded border-border accent-destructive"
              />
              <span>强制移除在线节点（立即断开控制面会话并下发撤销通知）</span>
            </label>
          </div>
        )}

        <div className="flex justify-end gap-2 border-t border-border/70 pt-3">
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-8 text-xs"
            disabled={busy}
            data-testid="assets-delete-cancel"
            onClick={onClose}
          >
            取消
          </Button>
          <Button
            type="button"
            variant="destructive"
            size="sm"
            className="h-8 text-xs"
            disabled={busy || (requireForceCheck && !forceOnline)}
            aria-label={requireForceCheck ? `强制删除资产 ${asset.name}` : `确认删除资产 ${asset.name}`}
            data-testid="assets-delete-confirm"
            onClick={() => void handleConfirm()}
          >
            {busy ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Trash2 className="h-3.5 w-3.5" />
            )}
            {requireForceCheck ? '强制删除资产' : '确认删除'}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}
