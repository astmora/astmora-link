import * as React from 'react';
import {
  ChevronRight,
  Cloud,
  Copy,
  Download,
  Eye,
  File,
  FileCode,
  FileText,
  Folder,
  FolderUp,
  Info,
  KeyRound,
  Link,
  Loader2,
  Lock,
  RefreshCw,
  Search,
  Settings2,
  Trash2,
  Upload,
} from 'lucide-react';
import {
  formatOpsError,
  opsApi,
  type AssetOpsConfigView,
  type DriverTestResult,
  type OpsAssetRef,
  type OpsCredentialView,
  type S3BucketSummary,
  type S3ConfigPatch,
  type S3ObjectEntry,
  type S3PresignResult,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { formatCredentialOptionLabel } from './CredentialVault';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';
import { SavedSecretReveal } from './ui/SavedSecretReveal';

export interface S3WorkbenchProps {
  asset: OpsAssetRef;
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onBackToOverview?: () => void;
  onOpenVault?: () => void;
}

const PREVIEW_MAX_BYTES = 512 * 1024;

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

function formatIsoTime(raw?: string | null): string {
  if (!raw) return '-';
  const dt = new Date(raw);
  if (Number.isNaN(dt.getTime())) return raw;
  return dt.toLocaleString('zh-CN', { hour12: false });
}

function isLikelyTextFile(key: string): boolean {
  const lower = key.toLowerCase();
  const textExts = [
    '.txt',
    '.log',
    '.json',
    '.jsonl',
    '.yaml',
    '.yml',
    '.toml',
    '.xml',
    '.csv',
    '.tsv',
    '.md',
    '.markdown',
    '.html',
    '.htm',
    '.css',
    '.js',
    '.ts',
    '.tsx',
    '.jsx',
    '.rs',
    '.py',
    '.go',
    '.sh',
    '.sql',
    '.ini',
    '.conf',
    '.cfg',
    '.env',
    '.properties',
    '.svg',
  ];
  return textExts.some((ext) => lower.endsWith(ext));
}

function isS3CompatibleCredential(cred: OpsCredentialView): boolean {
  if (cred.authKind === 'private_key' && !cred.hasPassword) return false;
  if (Array.isArray(cred.scopes) && cred.scopes.length > 0) {
    return cred.scopes.includes('s3');
  }
  return cred.authKind === 'password';
}

function displayObjectName(fullKey: string, prefix: string): string {
  if (prefix && fullKey.startsWith(prefix)) {
    const rest = fullKey.slice(prefix.length);
    if (rest) return rest;
  }
  return fullKey;
}

function displayFolderName(folderPrefix: string, currentPrefix: string): string {
  const trimmed = folderPrefix.replace(/\/+$/, '');
  if (currentPrefix && trimmed.startsWith(currentPrefix)) {
    return trimmed.slice(currentPrefix.length);
  }
  return trimmed.split('/').pop() || trimmed;
}

export function S3Workbench({
  asset,
  accessKey,
  onNotify,
  onBackToOverview,
  onOpenVault,
}: S3WorkbenchProps) {
  const [configView, setConfigView] = React.useState<AssetOpsConfigView | null>(null);
  const [buckets, setBuckets] = React.useState<S3BucketSummary[]>([]);
  const [bucket, setBucket] = React.useState('');
  const [prefix, setPrefix] = React.useState('');
  const [commonPrefixes, setCommonPrefixes] = React.useState<string[]>([]);
  const [objects, setObjects] = React.useState<S3ObjectEntry[]>([]);
  const [isTruncated, setIsTruncated] = React.useState(false);
  const [nextToken, setNextToken] = React.useState<string | null>(null);
  const [loadingBuckets, setLoadingBuckets] = React.useState(false);
  const [loadingObjects, setLoadingObjects] = React.useState(false);
  const [connError, setConnError] = React.useState('');
  const [search, setSearch] = React.useState('');

  // Upload & Drag-and-drop
  const fileInputRef = React.useRef<HTMLInputElement | null>(null);
  const [dragging, setDragging] = React.useState(false);
  const [uploadingLabel, setUploadingLabel] = React.useState('');
  const [uploadPct, setUploadPct] = React.useState(0);
  const [busyKey, setBusyKey] = React.useState<string | null>(null);

  // Preview Drawer/Dialog
  const [previewTarget, setPreviewTarget] = React.useState<S3ObjectEntry | null>(null);
  const [previewLoading, setPreviewLoading] = React.useState(false);
  const [previewContentType, setPreviewContentType] = React.useState('');
  const [previewText, setPreviewText] = React.useState<string | null>(null);
  const [previewError, setPreviewError] = React.useState('');

  // Presign Dialog
  const [presignTarget, setPresignTarget] = React.useState<S3ObjectEntry | null>(null);
  const [presignExpires, setPresignExpires] = React.useState('900');
  const [presignResult, setPresignResult] = React.useState<S3PresignResult | null>(null);
  const [presigning, setPresigning] = React.useState(false);

  // Settings Dialog
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [formEndpoint, setFormEndpoint] = React.useState('');
  const [formRegion, setFormRegion] = React.useState('us-east-1');
  const [formBucket, setFormBucket] = React.useState('');
  const [formPathStyle, setFormPathStyle] = React.useState(true);
  const [formTlsSkipVerify, setFormTlsSkipVerify] = React.useState(false);
  const [formAuthMode, setFormAuthMode] = React.useState<'credential' | 'manual'>('manual');
  const [formCredentialId, setFormCredentialId] = React.useState('');
  const [formAccessKeyId, setFormAccessKeyId] = React.useState('');
  const [formSecretAccessKey, setFormSecretAccessKey] = React.useState('');
  const [formClearSecret, setFormClearSecret] = React.useState(false);
  const [formSessionToken, setFormSessionToken] = React.useState('');
  const [formClearSession, setFormClearSession] = React.useState(false);
  const [credentials, setCredentials] = React.useState<OpsCredentialView[]>([]);
  const [testingConn, setTestingConn] = React.useState(false);
  const [testResult, setTestResult] = React.useState<DriverTestResult | null>(null);
  const [savingConfig, setSavingConfig] = React.useState(false);

  const s3Creds = React.useMemo(
    () => credentials.filter(isS3CompatibleCredential),
    [credentials],
  );

  const loadCredentials = React.useCallback(async () => {
    try {
      const list = await opsApi.listCredentials(accessKey);
      setCredentials(list);
    } catch {
      // ignore
    }
  }, [accessKey]);

  const loadObjects = React.useCallback(
    async (targetBucket: string, targetPrefix: string, continuationToken?: string) => {
      if (!targetBucket) {
        setCommonPrefixes([]);
        setObjects([]);
        setIsTruncated(false);
        setNextToken(null);
        return;
      }
      setLoadingObjects(true);
      setConnError('');
      try {
        const res = await opsApi.s3ListObjects(accessKey, asset.id, {
          bucket: targetBucket,
          prefix: targetPrefix,
          delimiter: '/',
          maxKeys: 200,
          continuationToken,
        });
        setIsTruncated(res.isTruncated);
        setNextToken(res.nextContinuationToken || null);
        if (continuationToken) {
          setCommonPrefixes((prev) => Array.from(new Set([...prev, ...res.commonPrefixes])));
          setObjects((prev) => [...prev, ...res.objects]);
        } else {
          setCommonPrefixes(res.commonPrefixes);
          setObjects(res.objects);
        }
      } catch (err) {
        setConnError(formatOpsError(err));
      } finally {
        setLoadingObjects(false);
      }
    },
    [accessKey, asset.id],
  );

  const loadBucketsAndInit = React.useCallback(
    async (defaultBucketHint?: string) => {
      setLoadingBuckets(true);
      setConnError('');
      try {
        const list = await opsApi.s3ListBuckets(accessKey, asset.id);
        setBuckets(list);
        const preferred =
          (defaultBucketHint && list.some((b) => b.name === defaultBucketHint)
            ? defaultBucketHint
            : defaultBucketHint || list[0]?.name) || '';
        setBucket(preferred);
        setPrefix('');
        if (preferred) {
          await loadObjects(preferred, '');
        }
      } catch (err) {
        // Scoped credentials may not have ListAllMyBuckets; fall back to default bucket if configured
        if (defaultBucketHint) {
          setBuckets([{ name: defaultBucketHint }]);
          setBucket(defaultBucketHint);
          setPrefix('');
          await loadObjects(defaultBucketHint, '');
        } else {
          setConnError(formatOpsError(err));
        }
      } finally {
        setLoadingBuckets(false);
      }
    },
    [accessKey, asset.id, loadObjects],
  );

  const loadConfig = React.useCallback(async () => {
    try {
      const cfg = await opsApi.getConfig(accessKey, asset.id);
      setConfigView(cfg);
      const s = cfg.s3;
      setFormEndpoint(s?.endpoint || '');
      setFormRegion(s?.region || 'us-east-1');
      setFormBucket(s?.bucket || '');
      setFormPathStyle(s?.pathStyle ?? true);
      setFormTlsSkipVerify(Boolean(s?.tlsSkipVerify));
      const cid = s?.credentialId || '';
      setFormCredentialId(cid);
      setFormAuthMode(cid ? 'credential' : 'manual');
      setFormAccessKeyId(s?.accessKeyId || '');
      setFormSecretAccessKey('');
      setFormClearSecret(false);
      setFormSessionToken('');
      setFormClearSession(false);

      if (s?.configured && s.endpoint) {
        void loadBucketsAndInit(s.bucket || undefined);
      } else {
        setSettingsOpen(true);
      }
    } catch (err) {
      onNotify(`读取 S3 配置失败: ${formatOpsError(err)}`, 'error');
    }
  }, [accessKey, asset.id, loadBucketsAndInit, onNotify]);

  React.useEffect(() => {
    void loadConfig();
    void loadCredentials();
  }, [loadConfig, loadCredentials]);

  const navigatePrefix = (nextPrefix: string) => {
    setPrefix(nextPrefix);
    setSearch('');
    void loadObjects(bucket, nextPrefix);
  };

  const navigateUp = () => {
    if (!prefix) return;
    const trimmed = prefix.replace(/\/+$/, '');
    const idx = trimmed.lastIndexOf('/');
    const parent = idx >= 0 ? `${trimmed.slice(0, idx + 1)}` : '';
    navigatePrefix(parent);
  };

  const breadcrumbs = React.useMemo(() => {
    if (!prefix) return [];
    const parts = prefix.split('/').filter(Boolean);
    const acc: { label: string; prefix: string }[] = [];
    let running = '';
    for (const part of parts) {
      running = `${running}${part}/`;
      acc.push({ label: part, prefix: running });
    }
    return acc;
  }, [prefix]);

  const filteredFolders = React.useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return commonPrefixes;
    return commonPrefixes.filter((p) => p.toLowerCase().includes(q));
  }, [commonPrefixes, search]);

  const filteredObjects = React.useMemo(() => {
    const q = search.trim().toLowerCase();
    return objects.filter((obj) => {
      // Skip self-prefix directory placeholder objects
      if (obj.key === prefix && obj.size === 0) return false;
      if (!q) return true;
      return (
        obj.key.toLowerCase().includes(q) ||
        (obj.etag && obj.etag.toLowerCase().includes(q))
      );
    });
  }, [objects, prefix, search]);

  const uploadFiles = async (fileList: FileList | File[]) => {
    if (!bucket) {
      onNotify('请先选择一个 Bucket', 'error');
      return;
    }
    const files = Array.from(fileList);
    if (files.length === 0) return;

    let uploadedCount = 0;
    for (let i = 0; i < files.length; i += 1) {
      const file = files[i];
      const objectKey = `${prefix}${file.name}`;
      setUploadingLabel(
        files.length > 1
          ? `正在上传 (${i + 1}/${files.length}): ${file.name}`
          : `正在上传: ${file.name}`,
      );
      setUploadPct(0);
      try {
        await opsApi.s3UploadObject(
          accessKey,
          asset.id,
          bucket,
          objectKey,
          file,
          file.type || undefined,
          (pct) => setUploadPct(pct),
        );
        uploadedCount += 1;
      } catch (err) {
        onNotify(`上传 ${file.name} 失败: ${formatOpsError(err)}`, 'error');
      }
    }
    setUploadingLabel('');
    setUploadPct(0);
    if (uploadedCount > 0) {
      onNotify(`已上传 ${uploadedCount} 个对象到 ${bucket}/${prefix}`);
      void loadObjects(bucket, prefix);
    }
  };

  const handleDownload = async (entry: S3ObjectEntry) => {
    setBusyKey(entry.key);
    try {
      const filename = await opsApi.s3DownloadObject(accessKey, asset.id, bucket, entry.key);
      onNotify(`已开始下载 ${filename}`);
    } catch (err) {
      onNotify(`下载失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setBusyKey(null);
    }
  };

  const handlePreview = async (entry: S3ObjectEntry) => {
    setPreviewTarget(entry);
    setPreviewText(null);
    setPreviewError('');
    setPreviewContentType('');
    if (entry.size > PREVIEW_MAX_BYTES) {
      setPreviewError(
        `对象体积 ${formatBytes(entry.size)} 超过内联预览上限 (${formatBytes(PREVIEW_MAX_BYTES)})，请直接下载查看`,
      );
      return;
    }
    setPreviewLoading(true);
    try {
      const { blob, contentType } = await opsApi.s3FetchObjectBlob(
        accessKey,
        asset.id,
        bucket,
        entry.key,
      );
      setPreviewContentType(contentType);
      const rawText = await blob.text();
      if (
        contentType.includes('json') ||
        entry.key.toLowerCase().endsWith('.json')
      ) {
        try {
          setPreviewText(JSON.stringify(JSON.parse(rawText), null, 2));
        } catch {
          setPreviewText(rawText);
        }
      } else {
        setPreviewText(rawText);
      }
    } catch (err) {
      setPreviewError(formatOpsError(err));
    } finally {
      setPreviewLoading(false);
    }
  };

  const handleQuickPresign = async (entry: S3ObjectEntry, expiresSecs = 900) => {
    setPresignTarget(entry);
    setPresignExpires(String(expiresSecs));
    setPresignResult(null);
    setPresigning(true);
    try {
      const res = await opsApi.s3PresignObject(accessKey, asset.id, {
        bucket,
        key: entry.key,
        expiresSecs,
      });
      setPresignResult(res);
      try {
        await navigator.clipboard.writeText(res.url);
        onNotify(`已生成并复制临时预签名链接（有效期 ${res.expiresSecs}s）`);
      } catch {
        onNotify(`已生成临时预签名链接（有效期 ${res.expiresSecs}s）`);
      }
    } catch (err) {
      onNotify(`生成预签名链接失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setPresigning(false);
    }
  };

  const handleDelete = async (entry: S3ObjectEntry) => {
    if (!window.confirm(`确认删除对象 s3://${bucket}/${entry.key}？此操作不可撤销。`)) {
      return;
    }
    setBusyKey(entry.key);
    try {
      await opsApi.s3DeleteObject(accessKey, asset.id, bucket, entry.key);
      onNotify(`已删除 ${entry.key}`);
      setObjects((prev) => prev.filter((o) => o.key !== entry.key));
      if (previewTarget?.key === entry.key) {
        setPreviewTarget(null);
      }
    } catch (err) {
      onNotify(`删除失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setBusyKey(null);
    }
  };

  const buildPatch = (): S3ConfigPatch => {
    const cid = formAuthMode === 'credential' ? formCredentialId.trim() : '';
    return {
      endpoint: formEndpoint.trim(),
      region: formRegion.trim() || 'us-east-1',
      bucket: formBucket.trim(),
      pathStyle: formPathStyle,
      tlsSkipVerify: formTlsSkipVerify,
      credentialId: cid,
      accessKeyId: cid ? undefined : formAccessKeyId.trim(),
      secretAccessKey: cid ? undefined : formSecretAccessKey || undefined,
      clearSecretAccessKey: cid ? false : formClearSecret,
      sessionToken: formSessionToken || undefined,
      clearSessionToken: formClearSession,
    };
  };

  const handleTest = async () => {
    setTestingConn(true);
    setTestResult(null);
    try {
      const res = await opsApi.testConnection(accessKey, asset.id, {
        kind: 's3',
        s3: buildPatch(),
      });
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
    setSavingConfig(true);
    try {
      const updated = await opsApi.saveConfig(accessKey, asset.id, { s3: buildPatch() });
      setConfigView(updated);
      setFormSecretAccessKey('');
      setFormClearSecret(false);
      setFormSessionToken('');
      setFormClearSession(false);
      setSettingsOpen(false);
      onNotify('S3 连接配置已保存');
      await loadBucketsAndInit(updated.s3?.bucket || undefined);
    } catch (err) {
      onNotify(`保存配置失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingConfig(false);
    }
  };

  return (
    <div
      className="relative flex h-full w-full flex-col overflow-hidden bg-background"
      onDragOver={(e) => {
        e.preventDefault();
        if (!dragging) setDragging(true);
      }}
      onDragLeave={(e) => {
        if (e.currentTarget === e.target) setDragging(false);
      }}
      onDrop={(e) => {
        e.preventDefault();
        setDragging(false);
        if (e.dataTransfer.files?.length) {
          void uploadFiles(e.dataTransfer.files);
        }
      }}
    >
      {/* Hidden file picker */}
      <input
        ref={fileInputRef}
        type="file"
        multiple
        className="hidden"
        onChange={(e) => {
          if (e.target.files?.length) {
            void uploadFiles(e.target.files);
            e.target.value = '';
          }
        }}
      />

      {/* Drag-and-drop overlay */}
      {dragging && (
        <div className="pointer-events-none absolute inset-0 z-30 flex flex-col items-center justify-center gap-2 border-2 border-dashed border-primary bg-primary/10 backdrop-blur-[1px]">
          <Upload className="h-8 w-8 text-primary" />
          <div className="text-sm font-semibold text-primary">
            松开鼠标即可上传到 s3://{bucket || '(未选桶)'}/{prefix}
          </div>
        </div>
      )}

      {/* Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-2">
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
          <Cloud className="h-3.5 w-3.5 text-orange-500" />
          <span className="font-semibold">{asset.name}</span>
          <Badge variant="outline" className="max-w-[220px] truncate font-mono text-[10px]">
            {configView?.s3?.endpoint || 'S3 Object Storage'}
          </Badge>
          {configView?.s3?.region && (
            <Badge variant="secondary" className="font-mono text-[10px]">
              {configView.s3.region}
            </Badge>
          )}
          {asset.host_node_id && (
            <Badge variant="secondary" className="text-[10px]">
              PeerLink 隧道
            </Badge>
          )}
          <Select
            value={bucket}
            onChange={(e) => {
              const nextB = e.target.value;
              setBucket(nextB);
              setPrefix('');
              setSearch('');
              void loadObjects(nextB, '');
            }}
            className="h-7 min-w-[150px] font-mono text-xs"
            disabled={loadingBuckets}
          >
            {buckets.length === 0 ? (
              <option value="">{loadingBuckets ? '加载 Bucket 中…' : '暂无可用 Bucket'}</option>
            ) : (
              buckets.map((b) => (
                <option key={b.name} value={b.name}>
                  {b.name}
                </option>
              ))
            )}
          </Select>
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7"
            disabled={loadingBuckets || loadingObjects}
            onClick={() => {
              if (bucket) {
                void loadObjects(bucket, prefix);
              } else {
                void loadBucketsAndInit(configView?.s3?.bucket || undefined);
              }
            }}
            title="刷新对象列表"
          >
            <RefreshCw
              className={cn('h-3.5 w-3.5', (loadingBuckets || loadingObjects) && 'animate-spin')}
            />
          </Button>
        </div>

        <div className="flex items-center gap-1.5">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            disabled={!bucket || Boolean(uploadingLabel)}
            onClick={() => fileInputRef.current?.click()}
          >
            <Upload className="h-3 w-3" />
            上传文件
          </Button>
          <Button
            type="button"
            size="sm"
            variant={configView?.s3?.configured ? 'outline' : 'default'}
            className="h-7 text-xs"
            onClick={() => {
              setTestResult(null);
              void loadCredentials();
              setSettingsOpen(true);
            }}
          >
            <Settings2 className="h-3 w-3" />
            连接设置
          </Button>
        </div>
      </div>

      {connError && (
        <div className="flex items-center justify-between gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive">
          <span className="truncate">{connError}</span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 text-[11px]"
            onClick={() => setSettingsOpen(true)}
          >
            检查配置
          </Button>
        </div>
      )}

      {uploadingLabel && (
        <div className="flex items-center gap-3 border-b bg-primary/5 px-3 py-1.5 text-xs">
          <Loader2 className="h-3.5 w-3.5 animate-spin text-primary" />
          <span className="truncate font-medium">{uploadingLabel}</span>
          <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-muted">
            <div
              className="h-full bg-primary transition-all"
              style={{ width: `${uploadPct}%` }}
            />
          </div>
          <span className="font-mono text-[11px] text-muted-foreground">{uploadPct}%</span>
        </div>
      )}

      {/* Breadcrumb & Search Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-card/50 px-3 py-2 text-xs">
        <div className="flex min-w-0 flex-wrap items-center gap-1 font-mono">
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-6 w-6"
            disabled={!prefix}
            onClick={navigateUp}
            title="返回上级前缀"
          >
            <FolderUp className="h-3.5 w-3.5" />
          </Button>
          <button
            type="button"
            onClick={() => navigatePrefix('')}
            className={cn(
              'rounded px-1.5 py-0.5 hover:bg-accent',
              !prefix ? 'font-semibold text-foreground' : 'text-muted-foreground',
            )}
          >
            s3://{bucket || '-'}
          </button>
          {breadcrumbs.map((crumb) => (
            <React.Fragment key={crumb.prefix}>
              <ChevronRight className="h-3 w-3 text-muted-foreground" />
              <button
                type="button"
                onClick={() => navigatePrefix(crumb.prefix)}
                className={cn(
                  'rounded px-1.5 py-0.5 hover:bg-accent',
                  crumb.prefix === prefix
                    ? 'font-semibold text-foreground'
                    : 'text-muted-foreground',
                )}
              >
                {crumb.label}
              </button>
            </React.Fragment>
          ))}
        </div>

        <div className="flex items-center gap-2">
          <span className="text-[11px] text-muted-foreground">
            {filteredFolders.length} 目录 · {filteredObjects.length} 对象
          </span>
          <div className="relative w-56">
            <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
            <Input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="过滤当前列表…"
              className="h-7 pl-7 text-xs"
            />
          </div>
        </div>
      </div>

      {/* Main Object Table */}
      <div className="flex-1 overflow-y-auto p-3">
        <div className="overflow-x-auto rounded-md border bg-card">
          <table className="w-full text-left text-xs">
            <thead className="border-b bg-muted/40 text-muted-foreground">
              <tr>
                <th className="px-3 py-2 font-medium">名称</th>
                <th className="w-28 px-3 py-2 font-medium">大小</th>
                <th className="w-44 px-3 py-2 font-medium">最后修改</th>
                <th className="w-36 px-3 py-2 font-medium">ETag</th>
                <th className="w-40 px-3 py-2 text-right font-medium">操作</th>
              </tr>
            </thead>
            <tbody className="divide-y">
              {loadingObjects && objects.length === 0 && commonPrefixes.length === 0 ? (
                <tr>
                  <td colSpan={5} className="py-12 text-center text-muted-foreground">
                    <span className="inline-flex items-center gap-2">
                      <Loader2 className="h-4 w-4 animate-spin" />
                      正在列举对象…
                    </span>
                  </td>
                </tr>
              ) : filteredFolders.length === 0 && filteredObjects.length === 0 ? (
                <tr>
                  <td colSpan={5} className="py-12 text-center text-muted-foreground">
                    {bucket
                      ? '当前前缀为空，拖拽文件到窗口或点击右上角「上传文件」开始使用'
                      : '请先在连接设置中配置 S3 Endpoint 与凭证'}
                  </td>
                </tr>
              ) : (
                <>
                  {filteredFolders.map((folderPrefix) => (
                    <tr
                      key={`dir:${folderPrefix}`}
                      onClick={() => navigatePrefix(folderPrefix)}
                      className="cursor-pointer transition-colors hover:bg-accent/50"
                    >
                      <td className="px-3 py-2 font-mono font-medium">
                        <div className="flex items-center gap-2">
                          <Folder className="h-3.5 w-3.5 shrink-0 text-amber-500" />
                          <span className="truncate">
                            {displayFolderName(folderPrefix, prefix)}/
                          </span>
                        </div>
                      </td>
                      <td className="px-3 py-2 text-muted-foreground">-</td>
                      <td className="px-3 py-2 text-muted-foreground">-</td>
                      <td className="px-3 py-2 text-muted-foreground">-</td>
                      <td className="px-3 py-2 text-right text-[11px] text-muted-foreground">
                        目录
                      </td>
                    </tr>
                  ))}
                  {filteredObjects.map((obj) => {
                    const textLike = isLikelyTextFile(obj.key);
                    const busy = busyKey === obj.key;
                    return (
                      <tr key={obj.key} className="hover:bg-muted/20">
                        <td className="max-w-[360px] px-3 py-2 font-mono">
                          <div className="flex items-center gap-2">
                            {textLike ? (
                              <FileCode className="h-3.5 w-3.5 shrink-0 text-sky-500" />
                            ) : (
                              <File className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                            )}
                            <span className="truncate" title={obj.key}>
                              {displayObjectName(obj.key, prefix)}
                            </span>
                          </div>
                        </td>
                        <td className="px-3 py-2 font-mono text-muted-foreground">
                          {formatBytes(obj.size)}
                        </td>
                        <td className="px-3 py-2 font-mono text-[11px] text-muted-foreground">
                          {formatIsoTime(obj.lastModified)}
                        </td>
                        <td
                          className="max-w-[140px] truncate px-3 py-2 font-mono text-[10.5px] text-muted-foreground"
                          title={obj.etag || ''}
                        >
                          {obj.etag ? obj.etag.slice(0, 14) : '-'}
                        </td>
                        <td className="px-3 py-2 text-right">
                          <div className="inline-flex items-center gap-1">
                            <Button
                              type="button"
                              size="icon"
                              variant="ghost"
                              className="h-6 w-6"
                              title="在线预览"
                              disabled={busy}
                              onClick={() => void handlePreview(obj)}
                            >
                              <Eye className="h-3 w-3 text-sky-500" />
                            </Button>
                            <Button
                              type="button"
                              size="icon"
                              variant="ghost"
                              className="h-6 w-6"
                              title="下载文件"
                              disabled={busy}
                              onClick={() => void handleDownload(obj)}
                            >
                              {busy ? (
                                <Loader2 className="h-3 w-3 animate-spin" />
                              ) : (
                                <Download className="h-3 w-3 text-emerald-500" />
                              )}
                            </Button>
                            <Button
                              type="button"
                              size="icon"
                              variant="ghost"
                              className="h-6 w-6"
                              title="生成临时预签名 URL"
                              disabled={busy}
                              onClick={() => void handleQuickPresign(obj)}
                            >
                              <Link className="h-3 w-3 text-amber-500" />
                            </Button>
                            <Button
                              type="button"
                              size="icon"
                              variant="ghost"
                              className="h-6 w-6"
                              title="删除对象"
                              disabled={busy}
                              onClick={() => void handleDelete(obj)}
                            >
                              <Trash2 className="h-3 w-3 text-destructive" />
                            </Button>
                          </div>
                        </td>
                      </tr>
                    );
                  })}
                </>
              )}
            </tbody>
          </table>
        </div>

        {isTruncated && nextToken && (
          <div className="mt-3 flex justify-center">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 text-xs"
              disabled={loadingObjects}
              onClick={() => void loadObjects(bucket, prefix, nextToken)}
            >
              {loadingObjects ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
              加载更多对象
            </Button>
          </div>
        )}
      </div>

      {/* Inline Text / JSON Preview Dialog */}
      <Dialog
        open={Boolean(previewTarget)}
        onOpenChange={(open) => !open && setPreviewTarget(null)}
        title={`对象预览 · ${previewTarget?.key || ''}`}
        className="max-w-3xl"
      >
        {previewTarget && (
          <div className="space-y-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
              <div className="flex flex-wrap items-center gap-1.5 font-mono text-[11px] text-muted-foreground">
                <Badge variant="outline">{formatBytes(previewTarget.size)}</Badge>
                {previewContentType && <Badge variant="secondary">{previewContentType}</Badge>}
                {previewTarget.etag && (
                  <Badge variant="outline">ETag: {previewTarget.etag.slice(0, 12)}</Badge>
                )}
              </div>
              <div className="flex items-center gap-1.5">
                {previewText !== null && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() => {
                      void navigator.clipboard.writeText(previewText);
                      onNotify('已复制预览内容');
                    }}
                  >
                    <Copy className="h-3 w-3" />
                    复制内容
                  </Button>
                )}
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-7 text-xs"
                  onClick={() => void handleQuickPresign(previewTarget)}
                >
                  <Link className="h-3 w-3" />
                  预签名链接
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="default"
                  className="h-7 text-xs"
                  onClick={() => void handleDownload(previewTarget)}
                >
                  <Download className="h-3 w-3" />
                  下载
                </Button>
              </div>
            </div>

            {previewLoading ? (
              <div className="flex items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
                <Loader2 className="h-4 w-4 animate-spin" />
                正在读取对象内容…
              </div>
            ) : previewError ? (
              <div className="rounded-md border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive">
                {previewError}
              </div>
            ) : (
              <pre className="max-h-[60vh] overflow-auto rounded-md border border-border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-[11.5px] leading-relaxed text-foreground">
                {previewText ?? ''}
              </pre>
            )}
          </div>
        )}
      </Dialog>

      {/* Presigned URL Dialog */}
      <Dialog
        open={Boolean(presignTarget)}
        onOpenChange={(open) => !open && setPresignTarget(null)}
        title={`临时预签名下载链接 · ${presignTarget?.key || ''}`}
        description="基于 AWS SigV4 本地签名生成，无需暴露 Secret Access Key，到期自动失效"
        className="max-w-xl"
      >
        {presignTarget && (
          <div className="space-y-3 text-xs">
            <div className="flex items-center gap-2">
              <Label className="shrink-0 text-xs">有效期:</Label>
              <Select
                value={presignExpires}
                onChange={(e) => {
                  const secs = Number(e.target.value) || 900;
                  void handleQuickPresign(presignTarget, secs);
                }}
                className="h-8 w-40 text-xs"
                disabled={presigning}
              >
                <option value="300">5 分钟 (300s)</option>
                <option value="900">15 分钟 (900s)</option>
                <option value="3600">1 小时 (3600s)</option>
                <option value="21600">6 小时 (21600s)</option>
                <option value="86400">24 小时 (86400s)</option>
              </Select>
              {presigning && <Loader2 className="h-3.5 w-3.5 animate-spin text-muted-foreground" />}
            </div>

            {presignResult && (
              <div className="space-y-2">
                <textarea
                  readOnly
                  rows={4}
                  value={presignResult.url}
                  className="w-full rounded-md border bg-muted/30 p-2 font-mono text-[11px] outline-none"
                />
                <div className="flex justify-end gap-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() => {
                      void navigator.clipboard.writeText(presignResult.url);
                      onNotify('已复制预签名 URL');
                    }}
                  >
                    <Copy className="h-3 w-3" />
                    复制链接
                  </Button>
                </div>
              </div>
            )}
          </div>
        )}
      </Dialog>

      {/* Connection Settings Dialog */}
      <Dialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        title={`S3 对象存储连接配置 · ${asset.name}`}
        description="兼容 AWS S3、MinIO、Cloudflare R2、阿里云 OSS、腾讯云 COS 与火山 TOS（支持 PeerLink/代理链）"
        className="max-w-lg"
      >
        <form onSubmit={handleSaveConfig} className="space-y-3 text-xs">
          <div className="space-y-1">
            <Label className="text-xs">Endpoint URL</Label>
            <Input
              value={formEndpoint}
              onChange={(e) => setFormEndpoint(e.target.value)}
              placeholder="http://127.0.0.1:9000 或 https://s3.us-east-1.amazonaws.com"
              className="h-8 font-mono text-xs"
              required
            />
          </div>

          <div className="grid grid-cols-2 gap-2.5">
            <div className="space-y-1">
              <Label className="text-xs">Region</Label>
              <Input
                value={formRegion}
                onChange={(e) => setFormRegion(e.target.value)}
                placeholder="us-east-1"
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">默认 Bucket（可选）</Label>
              <Input
                value={formBucket}
                onChange={(e) => setFormBucket(e.target.value)}
                placeholder="留空自动列举全部 Bucket"
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-4 pt-0.5">
            <label className="flex cursor-pointer items-center gap-1.5 text-xs">
              <input
                type="checkbox"
                checked={formPathStyle}
                onChange={(e) => setFormPathStyle(e.target.checked)}
              />
              <span>Path-Style 路径模式（MinIO / 自建推荐）</span>
            </label>
            <label className="flex cursor-pointer items-center gap-1.5 text-xs">
              <input
                type="checkbox"
                checked={formTlsSkipVerify}
                onChange={(e) => setFormTlsSkipVerify(e.target.checked)}
              />
              <span>跳过 TLS 证书校验</span>
            </label>
          </div>

          <div className="space-y-2 rounded-md border bg-muted/20 p-2.5">
            <div className="flex items-center justify-between">
              <span className="flex items-center gap-1.5 font-medium">
                <KeyRound className="h-3.5 w-3.5 text-primary" />
                访问密钥认证
              </span>
              <div className="flex items-center rounded bg-muted p-0.5 text-[11px]">
                <button
                  type="button"
                  onClick={() => setFormAuthMode('manual')}
                  className={cn(
                    'rounded px-2 py-0.5',
                    formAuthMode === 'manual'
                      ? 'bg-background font-medium text-foreground shadow-sm'
                      : 'text-muted-foreground',
                  )}
                >
                  直接填写 AK/SK
                </button>
                <button
                  type="button"
                  onClick={() => setFormAuthMode('credential')}
                  className={cn(
                    'rounded px-2 py-0.5',
                    formAuthMode === 'credential'
                      ? 'bg-background font-medium text-foreground shadow-sm'
                      : 'text-muted-foreground',
                  )}
                >
                  复用凭据库
                </button>
              </div>
            </div>

            {formAuthMode === 'credential' ? (
              <div className="space-y-1.5">
                <Select
                  value={formCredentialId}
                  onChange={(e) => setFormCredentialId(e.target.value)}
                  className="h-8 text-xs"
                >
                  <option value="">请选择 S3 凭据（用户名=AK，密码=SK）…</option>
                  {s3Creds.map((c) => (
                    <option key={c.id} value={c.id}>
                      {formatCredentialOptionLabel(c)}
                    </option>
                  ))}
                </Select>
                {(() => {
                  const pickedS3Cred = formCredentialId
                    ? s3Creds.find((c) => c.id === formCredentialId) ?? null
                    : null;
                  return pickedS3Cred?.hasPassword ? (
                    <SavedSecretReveal
                      label="查看凭据 SecretKey 明文"
                      resetKey={`${pickedS3Cred.id}:${settingsOpen}`}
                      fetchSecret={() =>
                        opsApi
                          .revealCredential(accessKey, pickedS3Cred.id)
                          .then((r) => r.password)
                      }
                      onNotify={onNotify}
                    />
                  ) : null;
                })()}
                {onOpenVault && (
                  <button
                    type="button"
                    onClick={() => {
                      setSettingsOpen(false);
                      onOpenVault();
                    }}
                    className="inline-flex items-center gap-1 text-[11px] text-primary hover:underline"
                  >
                    <Lock className="h-3 w-3" />
                    前往凭据库新增或管理密钥
                  </button>
                )}
              </div>
            ) : (
              <div className="space-y-2">
                <div className="space-y-1">
                  <Label className="text-xs">Access Key ID</Label>
                  <Input
                    value={formAccessKeyId}
                    onChange={(e) => setFormAccessKeyId(e.target.value)}
                    placeholder="AKIA... / minioadmin"
                    className="h-8 font-mono text-xs"
                  />
                </div>
                <div className="space-y-1">
                  <div className="flex items-center justify-between">
                    <Label className="text-xs">Secret Access Key</Label>
                    {configView?.s3?.hasSecretAccessKey && (
                      <label className="flex cursor-pointer items-center gap-1 text-[11px] text-muted-foreground">
                        <input
                          type="checkbox"
                          checked={formClearSecret}
                          onChange={(e) => setFormClearSecret(e.target.checked)}
                        />
                        清除已存密钥
                      </label>
                    )}
                  </div>
                  <Input
                    type="password"
                    value={formSecretAccessKey}
                    onChange={(e) => setFormSecretAccessKey(e.target.value)}
                    placeholder={
                      configView?.s3?.hasSecretAccessKey
                        ? '已保存（留空保持不变）'
                        : '输入 Secret Access Key'
                    }
                    className="h-8 font-mono text-xs"
                    disabled={formClearSecret}
                  />
                  {configView?.s3?.hasSecretAccessKey && !formClearSecret && (
                    <SavedSecretReveal
                      label="查看已存 SecretKey 明文"
                      resetKey={`${asset.id}:s3-sak:${settingsOpen}`}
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

            <div className="space-y-1 pt-1">
              <div className="flex items-center justify-between">
                <Label className="text-xs">STS Session Token（可选）</Label>
                {configView?.s3?.hasSessionToken && (
                  <label className="flex cursor-pointer items-center gap-1 text-[11px] text-muted-foreground">
                    <input
                      type="checkbox"
                      checked={formClearSession}
                      onChange={(e) => setFormClearSession(e.target.checked)}
                    />
                    清除已存 Token
                  </label>
                )}
              </div>
              <Input
                type="password"
                value={formSessionToken}
                onChange={(e) => setFormSessionToken(e.target.value)}
                placeholder={
                  configView?.s3?.hasSessionToken
                    ? '已保存（留空保持不变）'
                    : '仅临时 STS 凭证需要填写'
                }
                className="h-8 font-mono text-xs"
                disabled={formClearSession}
              />
              {configView?.s3?.hasSessionToken && !formClearSession && (
                <SavedSecretReveal
                  label="查看已存 Token 明文"
                  resetKey={`${asset.id}:s3-sts:${settingsOpen}`}
                  fetchSecret={() =>
                    opsApi
                      .revealAssetConfigSecrets(accessKey, asset.id)
                      .then((r) => r.s3SessionToken)
                  }
                  onNotify={onNotify}
                />
              )}
            </div>
          </div>

          {testResult && (
            <div
              className={cn(
                'flex items-center gap-2 rounded-md border px-3 py-2 text-xs',
                testResult.ok
                  ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                  : 'border-destructive/40 bg-destructive/10 text-destructive',
              )}
            >
              <FileText className="h-3.5 w-3.5 shrink-0" />
              <span className="break-all">
                {testResult.message}
                {testResult.ok ? ` (${testResult.latencyMs}ms)` : ''}
              </span>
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
              onClick={() => void handleTest()}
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
                onClick={() => setSettingsOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingConfig}>
                保存并连接
              </Button>
            </div>
          </div>
        </form>
      </Dialog>
    </div>
  );
}
