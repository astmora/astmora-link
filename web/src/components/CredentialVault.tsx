import * as React from 'react';
import {
  Check,
  Copy,
  Database,
  Edit3,
  Eye,
  EyeOff,
  KeyRound,
  Loader2,
  Lock,
  Monitor,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  Sparkles,
  Terminal,
  Trash2,
} from 'lucide-react';
import {
  opsApi,
  type CredentialScope,
  type MfaPrimaryAuth,
  type OpsCredentialView,
  type RevealedOpsCredential,
  type SaveOpsCredentialInput,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';
import { SavedSecretReveal } from './ui/SavedSecretReveal';

export function credentialSupportsScope(
  cred: OpsCredentialView,
  scope: CredentialScope,
): boolean {
  const scopes =
    Array.isArray(cred.scopes) && cred.scopes.length > 0
      ? cred.scopes
      : cred.authKind === 'password'
        ? (['ssh', 'mysql', 'postgres', 'redis', 'rdp', 's3', 'elasticsearch'] as CredentialScope[])
        : (['ssh'] as CredentialScope[]);
  if (
    scope === 'mysql' ||
    scope === 'postgres' ||
    scope === 'redis' ||
    scope === 'rdp' ||
    scope === 's3' ||
    scope === 'elasticsearch'
  ) {
    if (cred.authKind === 'private_key' && !cred.hasPassword) return false;
  }
  return scopes.includes(scope);
}

export function formatCredentialOptionLabel(cred: OpsCredentialView): string {
  const acct = cred.domain ? `${cred.domain}\\${cred.username || '-'}` : cred.username || '-';
  const kindTag =
    cred.authKind === 'private_key'
      ? '私钥'
      : cred.authKind === 'mfa'
        ? 'MFA'
        : '密码';
  return `${cred.name} (${acct} · ${kindTag})`;
}

interface CredentialVaultProps {
  accessKey: string;
  credentials?: OpsCredentialView[];
  onCredentialsChanged?: () => void;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
}

type FilterTab = 'all' | 'ssh' | 'mysql' | 'rdp' | 'key';

const SCOPE_META: { id: CredentialScope; label: string; icon: typeof Terminal; color: string }[] = [
  { id: 'ssh', label: 'SSH', icon: Terminal, color: 'text-sky-500 bg-sky-500/[0.12] border-sky-500/25' },
  { id: 'mysql', label: 'MySQL', icon: Database, color: 'text-amber-500 bg-amber-500/[0.12] border-amber-500/25' },
  { id: 'postgres', label: 'Postgres', icon: Database, color: 'text-cyan-500 bg-cyan-500/[0.12] border-cyan-500/25' },
  { id: 'redis', label: 'Redis', icon: Database, color: 'text-rose-500 bg-rose-500/[0.12] border-rose-500/25' },
  { id: 'rdp', label: 'RDP', icon: Monitor, color: 'text-emerald-500 bg-emerald-500/[0.12] border-emerald-500/25' },
  { id: 's3', label: 'S3', icon: Database, color: 'text-indigo-500 bg-indigo-500/[0.12] border-indigo-500/25' },
  { id: 'elasticsearch', label: 'Elasticsearch', icon: Search, color: 'text-teal-500 bg-teal-500/[0.12] border-teal-500/25' },
];

export function CredentialVault({
  accessKey,
  credentials: externalList,
  onCredentialsChanged,
  onNotify,
}: CredentialVaultProps) {
  const [internalList, setInternalList] = React.useState<OpsCredentialView[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [filter, setFilter] = React.useState<FilterTab>('all');
  const [query, setQuery] = React.useState('');

  // Dialog form state
  const [dialogOpen, setDialogOpen] = React.useState(false);
  const [editing, setEditing] = React.useState<OpsCredentialView | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [generatingKey, setGeneratingKey] = React.useState(false);
  const [generatedPubKey, setGeneratedPubKey] = React.useState('');
  const [copiedPub, setCopiedPub] = React.useState(false);

  const [name, setName] = React.useState('');
  const [authKind, setAuthKind] = React.useState<'password' | 'private_key' | 'mfa'>('password');
  const [scopes, setScopes] = React.useState<CredentialScope[]>([
    'ssh',
    'mysql',
    'postgres',
    'redis',
    'rdp',
    's3',
    'elasticsearch',
  ]);
  const [username, setUsername] = React.useState('');
  const [domain, setDomain] = React.useState('');
  const [password, setPassword] = React.useState('');
  const [clearPassword, setClearPassword] = React.useState(false);
  const [privateKey, setPrivateKey] = React.useState('');
  const [clearPrivateKey, setClearPrivateKey] = React.useState(false);
  const [passphrase, setPassphrase] = React.useState('');
  const [mfaPrimaryAuth, setMfaPrimaryAuth] = React.useState<MfaPrimaryAuth>('password');
  const [totpSecret, setTotpSecret] = React.useState('');
  const [note, setNote] = React.useState('');

  // Audited on-demand plaintext reveal state (card view, auto-hides after 30s)
  const [revealedMap, setRevealedMap] = React.useState<Record<string, RevealedOpsCredential>>({});
  const [revealingId, setRevealingId] = React.useState<string | null>(null);
  const [copiedSecretKey, setCopiedSecretKey] = React.useState<string | null>(null);
  const revealTimersRef = React.useRef<Record<string, number>>({});

  React.useEffect(() => {
    return () => {
      Object.values(revealTimersRef.current).forEach((t) => window.clearTimeout(t));
    };
  }, []);

  const hideCardReveal = React.useCallback((credId: string) => {
    if (revealTimersRef.current[credId]) {
      window.clearTimeout(revealTimersRef.current[credId]);
      delete revealTimersRef.current[credId];
    }
    setRevealedMap((prev) => {
      if (!prev[credId]) return prev;
      const next = { ...prev };
      delete next[credId];
      return next;
    });
  }, []);

  async function toggleCardReveal(c: OpsCredentialView) {
    if (revealedMap[c.id]) {
      hideCardReveal(c.id);
      return;
    }
    setRevealingId(c.id);
    try {
      const res = await opsApi.revealCredential(accessKey, c.id);
      if (!res.password && !res.passphrase && !res.totpSecret) {
        onNotify?.('该凭据未保存可查看的密码/口令/TOTP 明文', 'error');
        return;
      }
      if (revealTimersRef.current[c.id]) {
        window.clearTimeout(revealTimersRef.current[c.id]);
      }
      revealTimersRef.current[c.id] = window.setTimeout(() => {
        hideCardReveal(c.id);
      }, 30000);
      setRevealedMap((prev) => ({ ...prev, [c.id]: res }));
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setRevealingId((cur) => (cur === c.id ? null : cur));
    }
  }

  async function copyRevealedSecret(key: string, val: string) {
    try {
      await navigator.clipboard.writeText(val);
      setCopiedSecretKey(key);
      onNotify?.('已复制明文到剪贴板');
      window.setTimeout(() => setCopiedSecretKey((cur) => (cur === key ? null : cur)), 1500);
    } catch {
      onNotify?.('请手动选中复制', 'error');
    }
  }

  const list = externalList ?? internalList;

  const reload = React.useCallback(async () => {
    if (!accessKey) return;
    setLoading(true);
    try {
      if (externalList && onCredentialsChanged) {
        await Promise.resolve(onCredentialsChanged());
        return;
      }
      if (onCredentialsChanged) {
        onCredentialsChanged();
      }
      const rows = await opsApi.listCredentials(accessKey);
      setInternalList(rows);
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setLoading(false);
    }
  }, [accessKey, externalList, onCredentialsChanged, onNotify]);

  React.useEffect(() => {
    if (!externalList && accessKey) {
      void reload();
    }
  }, [externalList, accessKey, reload]);

  function openCreate(defaultScope?: CredentialScope) {
    setEditing(null);
    setName('');
    setAuthKind('password');
    setScopes(
      defaultScope ? [defaultScope] : ['ssh', 'mysql', 'postgres', 'redis', 'rdp', 's3', 'elasticsearch'],
    );
    setUsername(
      defaultScope === 'postgres'
        ? 'postgres'
        : defaultScope === 'rdp'
          ? 'Administrator'
          : 'root',
    );
    setDomain('');
    setPassword('');
    setClearPassword(false);
    setPrivateKey('');
    setClearPrivateKey(false);
    setPassphrase('');
    setMfaPrimaryAuth('password');
    setTotpSecret('');
    setNote('');
    setGeneratedPubKey('');
    setDialogOpen(true);
  }

  function openEdit(c: OpsCredentialView) {
    setEditing(c);
    setName(c.name);
    setAuthKind(
      c.authKind === 'private_key' || c.authKind === 'mfa' ? c.authKind : 'password',
    );
    setScopes(
      Array.isArray(c.scopes) && c.scopes.length > 0
        ? (c.scopes as CredentialScope[])
        : c.authKind === 'password'
          ? ['ssh', 'mysql', 'postgres', 'redis', 'rdp', 's3', 'elasticsearch']
          : ['ssh'],
    );
    setUsername(c.username || '');
    setDomain(c.domain || '');
    setPassword('');
    setClearPassword(false);
    setPrivateKey('');
    setClearPrivateKey(false);
    setPassphrase('');
    setMfaPrimaryAuth(
      c.mfaPrimaryAuth === 'private_key' || c.mfaPrimaryAuth === 'keyboard_interactive'
        ? c.mfaPrimaryAuth
        : 'password',
    );
    setTotpSecret('');
    setNote(c.note || '');
    setGeneratedPubKey('');
    setDialogOpen(true);
  }

  function toggleScope(s: CredentialScope) {
    setScopes((prev) => {
      if (prev.includes(s)) {
        const next = prev.filter((x) => x !== s);
        return next.length > 0 ? next : prev;
      }
      return [...prev, s];
    });
  }

  async function handleGenerateKey() {
    if (!accessKey) return;
    setGeneratingKey(true);
    try {
      const pair = await opsApi.sshKeygen(accessKey, {
        algorithm: 'ed25519',
        comment: `${username.trim() || 'moralink'}@astmora`,
        passphrase: passphrase || undefined,
      });
      setPrivateKey(pair.privateKey);
      setGeneratedPubKey(pair.publicKey);
      setClearPrivateKey(false);
      onNotify?.(`已生成 Ed25519 密钥对 (${pair.fingerprint})`);
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setGeneratingKey(false);
    }
  }

  async function handleSave(e: React.FormEvent) {
    e.preventDefault();
    if (!name.trim()) {
      onNotify?.('请填写账号/密钥名称', 'error');
      return;
    }
    setSaving(true);
    try {
      const effScopes: CredentialScope[] =
        authKind === 'private_key' || authKind === 'mfa'
          ? Array.from(new Set<CredentialScope>(['ssh', ...scopes.filter((s) => s === 'ssh')]))
          : scopes.length > 0
            ? scopes
            : ['ssh', 'mysql', 'postgres', 'redis', 'rdp'];

      const payload: SaveOpsCredentialInput = {
        name: name.trim(),
        authKind,
        username: username.trim(),
        domain: domain.trim(),
        scopes: effScopes,
        mfaPrimaryAuth,
        password: password || undefined,
        clearPassword,
        privateKey: privateKey.trim() || undefined,
        clearPrivateKey,
        passphrase: passphrase || undefined,
        totpSecret: totpSecret.trim() || undefined,
        note: note.trim(),
      };
      if (editing) {
        await opsApi.updateCredential(accessKey, editing.id, payload);
        onNotify?.(`已更新凭据「${name.trim()}」`);
      } else {
        await opsApi.createCredential(accessKey, payload);
        onNotify?.(`已保存到账号与密钥库「${name.trim()}」`);
      }
      setDialogOpen(false);
      await reload();
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setSaving(false);
    }
  }

  async function handleDelete(c: OpsCredentialView) {
    if (!window.confirm(`确定删除凭据「${c.name}」吗？绑定了该凭据的 SSH/MySQL/RDP 连接将失效。`)) {
      return;
    }
    try {
      await opsApi.deleteCredential(accessKey, c.id);
      onNotify?.(`已删除凭据「${c.name}」`);
      await reload();
    } catch (err) {
      onNotify?.(err instanceof Error ? err.message : String(err), 'error');
    }
  }

  const counts = React.useMemo(() => {
    return {
      all: list.length,
      ssh: list.filter((c) => credentialSupportsScope(c, 'ssh')).length,
      mysql: list.filter((c) => credentialSupportsScope(c, 'mysql')).length,
      rdp: list.filter((c) => credentialSupportsScope(c, 'rdp')).length,
      key: list.filter((c) => c.authKind === 'private_key' || c.authKind === 'mfa').length,
    };
  }, [list]);

  const filtered = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return list.filter((c) => {
      if (filter === 'ssh' && !credentialSupportsScope(c, 'ssh')) return false;
      if (filter === 'mysql' && !credentialSupportsScope(c, 'mysql')) return false;
      if (filter === 'rdp' && !credentialSupportsScope(c, 'rdp')) return false;
      if (filter === 'key' && c.authKind !== 'private_key' && c.authKind !== 'mfa') return false;
      if (!q) return true;
      return (
        c.name.toLowerCase().includes(q) ||
        c.username.toLowerCase().includes(q) ||
        (c.domain || '').toLowerCase().includes(q) ||
        (c.note || '').toLowerCase().includes(q)
      );
    });
  }, [list, filter, query]);

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="flex items-center gap-2 text-lg font-semibold tracking-tight">
            <Lock className="h-[18px] w-[18px] text-primary" />
            <span>账号与密钥库</span>
            <Badge variant="secondary" className="text-[11px]">
              {list.length} 项
            </Badge>
          </h2>
          <p className="mt-0.5 text-xs text-muted-foreground">
            统一加密保管 SSH、MySQL、PostgreSQL、Redis、S3、Elasticsearch 与 RDP 的账号密码、私钥及 2FA 密钥；默认仅密态解析，查看明文需主动点击并记入操作审计。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={() => void reload()}
            disabled={loading}
          >
            <RefreshCw className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
            刷新
          </Button>
          <Button type="button" size="sm" className="h-8 text-xs" onClick={() => openCreate()}>
            <Plus className="h-3.5 w-3.5" />
            新建账号 / 密钥
          </Button>
        </div>
      </div>

      {/* Filter pills + search */}
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <div className="flex flex-wrap items-center gap-1.5">
          {(
            [
              { id: 'all', label: '全部', count: counts.all },
              { id: 'ssh', label: 'SSH', count: counts.ssh },
              { id: 'mysql', label: 'MySQL', count: counts.mysql },
              { id: 'rdp', label: 'RDP', count: counts.rdp },
              { id: 'key', label: '私钥 / 2FA', count: counts.key },
            ] as const
          ).map((tab) => {
            const active = filter === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                onClick={() => setFilter(tab.id)}
                className={cn(
                  'inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-xs font-medium transition-colors',
                  active
                    ? 'bg-primary text-primary-foreground shadow-sm'
                    : 'border border-border/70 bg-card text-muted-foreground hover:text-foreground',
                )}
              >
                <span>{tab.label}</span>
                <span className={active ? 'opacity-85' : 'opacity-60'}>{tab.count}</span>
              </button>
            );
          })}
        </div>
        <div className="relative w-full sm:w-64">
          <Search className="pointer-events-none absolute left-2.5 top-2 h-4 w-4 text-muted-foreground" />
          <Input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="搜索名称、用户名、域或备注…"
            className="h-8 pl-8 text-xs"
          />
        </div>
      </div>

      {/* Quick create shortcuts when empty */}
      {filtered.length === 0 ? (
        <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-border/80 bg-card/50 px-6 py-12 text-center">
          <KeyRound className="mb-3 h-9 w-9 text-muted-foreground/40" />
          <div className="text-sm font-medium">
            {query ? '没有匹配的账号或密钥' : '暂未保存复用账号与密钥'}
          </div>
          <p className="mt-1 max-w-md text-xs text-muted-foreground">
            把常用的 Linux SSH 账号/私钥、MySQL 数据库账号、Windows RDP 账号存进来，后续在各连接窗口一键下拉选用。
          </p>
          <div className="mt-4 flex flex-wrap justify-center gap-2">
            <Button type="button" size="sm" variant="outline" className="h-8 text-xs" onClick={() => openCreate('ssh')}>
              <Terminal className="h-3.5 w-3.5 text-sky-500" />
              添加 SSH 账号/密钥
            </Button>
            <Button type="button" size="sm" variant="outline" className="h-8 text-xs" onClick={() => openCreate('mysql')}>
              <Database className="h-3.5 w-3.5 text-amber-500" />
              添加 MySQL 账号
            </Button>
            <Button type="button" size="sm" variant="outline" className="h-8 text-xs" onClick={() => openCreate('rdp')}>
              <Monitor className="h-3.5 w-3.5 text-emerald-500" />
              添加 RDP 账号
            </Button>
          </div>
        </div>
      ) : (
        <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
          {filtered.map((c) => {
            const effScopes: CredentialScope[] =
              Array.isArray(c.scopes) && c.scopes.length > 0
                ? (c.scopes as CredentialScope[])
                : c.authKind === 'password'
                  ? ['ssh', 'mysql', 'rdp']
                  : ['ssh'];
            const acctDisplay = c.domain ? `${c.domain}\\${c.username || '-'}` : c.username || '-';

            return (
              <div
                key={c.id}
                className="flex flex-col justify-between gap-3 rounded-xl border border-border/70 bg-card p-3.5 shadow-sm transition-colors hover:border-border"
              >
                <div className="space-y-2">
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <div className="truncate text-sm font-semibold text-foreground">{c.name}</div>
                      <div className="mt-0.5 truncate font-mono text-xs text-muted-foreground">
                        {acctDisplay}
                      </div>
                    </div>
                    <Badge variant="outline" className="shrink-0 text-[10px]">
                      {c.authKind === 'private_key'
                        ? 'SSH 私钥'
                        : c.authKind === 'mfa'
                          ? 'MFA / 2FA'
                          : '账号密码'}
                    </Badge>
                  </div>

                  {/* Scope pills */}
                  <div className="flex flex-wrap items-center gap-1.5">
                    {SCOPE_META.filter((s) => effScopes.includes(s.id)).map((s) => {
                      const Icon = s.icon;
                      return (
                        <span
                          key={s.id}
                          className={cn(
                            'inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium',
                            s.color,
                          )}
                        >
                          <Icon className="h-2.5 w-2.5" />
                          {s.label}
                        </span>
                      );
                    })}
                    {c.hasPassword && (
                      <span className="rounded-md bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground">
                        已存密码
                      </span>
                    )}
                    {c.hasPrivateKey && (
                      <span className="rounded-md bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground">
                        已存私钥
                      </span>
                    )}
                    {c.hasTotpSecret && (
                      <span className="inline-flex items-center gap-0.5 rounded-md bg-violet-500/[0.12] px-1.5 py-0.5 text-[10px] text-violet-500">
                        <ShieldCheck className="h-2.5 w-2.5" />
                        TOTP
                      </span>
                    )}
                  </div>

                  {c.note && (
                    <p className="line-clamp-2 text-[11px] leading-relaxed text-muted-foreground">
                      {c.note}
                    </p>
                  )}

                  {revealedMap[c.id] && (
                    <div className="space-y-1.5 rounded-lg border border-amber-500/35 bg-amber-500/[0.08] p-2 text-[11px]">
                      {revealedMap[c.id].password && (
                        <div className="flex items-center justify-between gap-1.5">
                          <span className="shrink-0 text-[10.5px] text-muted-foreground">密码:</span>
                          <code className="min-w-0 flex-1 select-all break-all font-mono text-[11px] text-foreground">
                            {revealedMap[c.id].password}
                          </code>
                          <button
                            type="button"
                            onClick={() =>
                              void copyRevealedSecret(`${c.id}:pw`, revealedMap[c.id].password || '')
                            }
                            className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded border border-border/70 bg-background/80 px-1.5 text-[10px] text-muted-foreground hover:text-foreground"
                          >
                            {copiedSecretKey === `${c.id}:pw` ? (
                              <Check className="h-2.5 w-2.5 text-emerald-500" />
                            ) : (
                              <Copy className="h-2.5 w-2.5" />
                            )}
                            复制
                          </button>
                        </div>
                      )}
                      {revealedMap[c.id].passphrase && (
                        <div className="flex items-center justify-between gap-1.5">
                          <span className="shrink-0 text-[10.5px] text-muted-foreground">口令:</span>
                          <code className="min-w-0 flex-1 select-all break-all font-mono text-[11px] text-foreground">
                            {revealedMap[c.id].passphrase}
                          </code>
                          <button
                            type="button"
                            onClick={() =>
                              void copyRevealedSecret(`${c.id}:pp`, revealedMap[c.id].passphrase || '')
                            }
                            className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded border border-border/70 bg-background/80 px-1.5 text-[10px] text-muted-foreground hover:text-foreground"
                          >
                            {copiedSecretKey === `${c.id}:pp` ? (
                              <Check className="h-2.5 w-2.5 text-emerald-500" />
                            ) : (
                              <Copy className="h-2.5 w-2.5" />
                            )}
                            复制
                          </button>
                        </div>
                      )}
                      {revealedMap[c.id].totpSecret && (
                        <div className="flex items-center justify-between gap-1.5">
                          <span className="shrink-0 text-[10.5px] text-muted-foreground">TOTP:</span>
                          <code className="min-w-0 flex-1 select-all break-all font-mono text-[11px] text-foreground">
                            {revealedMap[c.id].totpSecret}
                          </code>
                          <button
                            type="button"
                            onClick={() =>
                              void copyRevealedSecret(`${c.id}:totp`, revealedMap[c.id].totpSecret || '')
                            }
                            className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded border border-border/70 bg-background/80 px-1.5 text-[10px] text-muted-foreground hover:text-foreground"
                          >
                            {copiedSecretKey === `${c.id}:totp` ? (
                              <Check className="h-2.5 w-2.5 text-emerald-500" />
                            ) : (
                              <Copy className="h-2.5 w-2.5" />
                            )}
                            复制
                          </button>
                        </div>
                      )}
                      <div className="text-[10px] text-muted-foreground/80">
                        已记入审计 · 30 秒后自动隐藏
                      </div>
                    </div>
                  )}
                </div>

                <div className="flex items-center justify-between border-t border-border/50 pt-2.5">
                  <span className="font-mono text-[10px] text-muted-foreground/70">
                    {c.id.slice(0, 14)}…
                  </span>
                  <div className="flex items-center gap-1">
                    {(c.hasPassword || c.hasPassphrase || c.hasTotpSecret) && (
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="h-7 px-2 text-xs"
                        disabled={revealingId === c.id}
                        onClick={() => void toggleCardReveal(c)}
                      >
                        {revealingId === c.id ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : revealedMap[c.id] ? (
                          <EyeOff className="h-3.5 w-3.5" />
                        ) : (
                          <Eye className="h-3.5 w-3.5" />
                        )}
                        {revealedMap[c.id] ? '隐藏' : '查看明文'}
                      </Button>
                    )}
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      className="h-7 px-2 text-xs"
                      onClick={() => openEdit(c)}
                    >
                      <Edit3 className="h-3.5 w-3.5" />
                      编辑
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      className="h-7 px-2 text-xs text-destructive hover:bg-destructive/10 hover:text-destructive"
                      onClick={() => void handleDelete(c)}
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                      删除
                    </Button>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* Create / Edit Dialog */}
      <Dialog
        open={dialogOpen}
        onOpenChange={setDialogOpen}
        title={editing ? `编辑凭据 · ${editing.name}` : '新建可复用账号 / 密钥'}
        description="密文加密保存在服务端控制面，SSH、MySQL、RDP 可按适用范围直接下拉选用。"
        className="max-w-lg"
      >
        <form onSubmit={(e) => void handleSave(e)} className="space-y-3.5">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <Label className="text-xs">名称 *</Label>
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="如 生产 MySQL / 办公机 RDP"
                className="h-8 text-xs"
                autoFocus
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">认证类型</Label>
              <Select
                value={authKind}
                onChange={(e) => {
                  const next = e.target.value as 'password' | 'private_key' | 'mfa';
                  setAuthKind(next);
                  if (next !== 'password') {
                    setScopes(['ssh']);
                  } else if (scopes.length === 0) {
                    setScopes(['ssh', 'mysql', 'rdp']);
                  }
                }}
                className="h-8 text-xs"
              >
                <option value="password">账号密码（通用 SSH / MySQL / RDP）</option>
                <option value="private_key">SSH 私钥</option>
                <option value="mfa">SSH MFA / 2FA (TOTP)</option>
              </Select>
            </div>
          </div>

          {/* Scope selector */}
          <div className="space-y-1.5">
            <Label className="text-xs">适用协议（决定哪些连接弹窗的下拉框展示此账号）</Label>
            <div className="flex flex-wrap gap-2">
              {SCOPE_META.map((s) => {
                const Icon = s.icon;
                const disabled = authKind !== 'password' && s.id !== 'ssh';
                const checked = !disabled && scopes.includes(s.id);
                return (
                  <button
                    key={s.id}
                    type="button"
                    disabled={disabled}
                    onClick={() => toggleScope(s.id)}
                    className={cn(
                      'inline-flex h-8 items-center gap-1.5 rounded-lg border px-3 text-xs font-medium transition-all',
                      checked
                        ? 'border-primary bg-primary/[0.12] text-primary'
                        : 'border-border/70 bg-background text-muted-foreground',
                      disabled && 'cursor-not-allowed opacity-40',
                    )}
                  >
                    <Icon className="h-3.5 w-3.5" />
                    <span>{s.label}</span>
                    {checked && <Check className="h-3 w-3" />}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <Label className="text-xs">用户名</Label>
              <Input
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                placeholder="root / ubuntu / Administrator"
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">域 / 工作组（RDP 可选）</Label>
              <Input
                value={domain}
                onChange={(e) => setDomain(e.target.value)}
                placeholder="如 CORP，非域环境留空"
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>

          {authKind === 'mfa' && (
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="space-y-1">
                <Label className="text-xs">MFA 首阶段认证</Label>
                <Select
                  value={mfaPrimaryAuth}
                  onChange={(e) => setMfaPrimaryAuth(e.target.value as MfaPrimaryAuth)}
                  className="h-8 text-xs"
                >
                  <option value="password">密码 + TOTP</option>
                  <option value="private_key">私钥 + TOTP</option>
                  <option value="keyboard_interactive">交互式 + TOTP</option>
                </Select>
              </div>
              <div className="space-y-1">
                <Label className="text-xs">
                  TOTP 密钥{editing?.hasTotpSecret ? '（已保存，留空不变）' : ''}
                </Label>
                <Input
                  type="password"
                  value={totpSecret}
                  onChange={(e) => setTotpSecret(e.target.value)}
                  placeholder="Base32 或 otpauth:// URI"
                  className="h-8 font-mono text-xs"
                />
                {editing?.hasTotpSecret && (
                  <SavedSecretReveal
                    label="查看已存 TOTP 明文"
                    resetKey={`${editing.id}:totp:${dialogOpen}`}
                    fetchSecret={() =>
                      opsApi.revealCredential(accessKey, editing.id).then((r) => r.totpSecret)
                    }
                    onNotify={onNotify}
                  />
                )}
              </div>
            </div>
          )}

          {(authKind === 'password' || (authKind === 'mfa' && mfaPrimaryAuth !== 'private_key')) && (
            <div className="space-y-1">
              <div className="flex items-center justify-between">
                <Label className="text-xs">
                  密码{editing?.hasPassword ? '（已保存，留空不变）' : ''}
                </Label>
                {editing?.hasPassword && (
                  <label className="flex cursor-pointer items-center gap-1 text-[11px] text-muted-foreground">
                    <input
                      type="checkbox"
                      checked={clearPassword}
                      onChange={(e) => setClearPassword(e.target.checked)}
                    />
                    清空已存密码
                  </label>
                )}
              </div>
              <Input
                type="password"
                value={password}
                disabled={clearPassword}
                onChange={(e) => setPassword(e.target.value)}
                placeholder={editing?.hasPassword ? '••••••••（留空保留原密码）' : '输入密码'}
                className="h-8 text-xs"
              />
              {editing?.hasPassword && !clearPassword && (
                <SavedSecretReveal
                  label="查看已存密码明文"
                  resetKey={`${editing.id}:pw:${dialogOpen}`}
                  fetchSecret={() =>
                    opsApi.revealCredential(accessKey, editing.id).then((r) => r.password)
                  }
                  onNotify={onNotify}
                />
              )}
            </div>
          )}

          {(authKind === 'private_key' || (authKind === 'mfa' && mfaPrimaryAuth === 'private_key')) && (
            <div className="space-y-2 rounded-lg border border-border/70 bg-muted/20 p-2.5">
              <div className="flex items-center justify-between">
                <Label className="text-xs">
                  SSH 私钥 (OpenSSH / PEM){editing?.hasPrivateKey ? '（已保存，留空不变）' : ''}
                </Label>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-6 px-2 text-[11px]"
                  disabled={generatingKey}
                  onClick={() => void handleGenerateKey()}
                >
                  <Sparkles className="h-3 w-3" />
                  {generatingKey ? '生成中…' : '生成 Ed25519'}
                </Button>
              </div>
              <textarea
                value={privateKey}
                onChange={(e) => {
                  setPrivateKey(e.target.value);
                  setClearPrivateKey(false);
                }}
                rows={4}
                placeholder={
                  editing?.hasPrivateKey
                    ? '已保存私钥，留空则保留原私钥…'
                    : '-----BEGIN OPENSSH PRIVATE KEY-----'
                }
                className="w-full rounded-md border border-input bg-background px-2.5 py-1.5 font-mono text-[11px] focus:outline-none focus:ring-1 focus:ring-ring"
              />
              <Input
                type="password"
                value={passphrase}
                onChange={(e) => setPassphrase(e.target.value)}
                placeholder="私钥加密口令（若无口令留空）"
                className="h-8 text-xs"
              />
              {editing?.hasPassphrase && (
                <SavedSecretReveal
                  label="查看已存私钥口令"
                  resetKey={`${editing.id}:pp:${dialogOpen}`}
                  fetchSecret={() =>
                    opsApi.revealCredential(accessKey, editing.id).then((r) => r.passphrase)
                  }
                  onNotify={onNotify}
                />
              )}
              {generatedPubKey && (
                <div className="rounded-md border border-emerald-500/30 bg-emerald-500/10 p-2 text-[11px]">
                  <div className="flex items-center justify-between font-medium text-emerald-600 dark:text-emerald-400">
                    <span>新生成公钥（可追加到目标机 ~/.ssh/authorized_keys）</span>
                    <button
                      type="button"
                      className="inline-flex items-center gap-1 underline"
                      onClick={() => {
                        void navigator.clipboard?.writeText(generatedPubKey);
                        setCopiedPub(true);
                        window.setTimeout(() => setCopiedPub(false), 1800);
                      }}
                    >
                      {copiedPub ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
                      {copiedPub ? '已复制' : '复制公钥'}
                    </button>
                  </div>
                  <div className="mt-1 truncate font-mono text-[10px] text-muted-foreground">
                    {generatedPubKey}
                  </div>
                </div>
              )}
            </div>
          )}

          <div className="space-y-1">
            <Label className="text-xs">备注（可选）</Label>
            <Input
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder="如 内网测试库只读账号 / KVM Windows 管理员"
              className="h-8 text-xs"
            />
          </div>

          <div className="flex justify-end gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setDialogOpen(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={saving}>
              {saving ? '保存中…' : editing ? '保存修改' : '保存到账号库'}
            </Button>
          </div>
        </form>
      </Dialog>
    </div>
  );
}
