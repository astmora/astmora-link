import * as React from 'react';
import {
  Activity,
  AlertTriangle,
  Boxes,
  Clock,
  Info,
  KeyRound,
  Loader2,
  Lock,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  Radio,
  RefreshCw,
  Settings2,
  Terminal,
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
  type RedisExportEntry,
  type RedisKeyDetail,
  type RedisKeySummary,
  type RedisServerInfo,
} from '../lib/opsApi';
import { cn } from '../lib/utils';
import { credentialSupportsScope, formatCredentialOptionLabel } from './CredentialVault';
import { RedisCliPane } from './redis/RedisCliPane';
import { RedisKeyDetailPane } from './redis/RedisKeyDetailPane';
import { RedisKeyTreePane } from './redis/RedisKeyTreePane';
import { RedisPubSubPane } from './redis/RedisPubSubPane';
import { RedisServerStatusPane } from './redis/RedisServerStatusPane';
import { RedisSlowLogPane } from './redis/RedisSlowLogPane';
import { MARK_COLOR_PRESETS, type RedisTab } from './redis/types';
import { Badge } from './ui/badge';
import { Button } from './ui/button';
import { Dialog } from './ui/dialog';
import { Input, Label, Select } from './ui/input';
import { SavedSecretReveal } from './ui/SavedSecretReveal';

interface RedisWorkbenchProps {
  asset: OpsAssetRef;
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onBackToOverview?: () => void;
  onOpenVault?: () => void;
}

const SIDEBAR_WIDTH_STORAGE_KEY = 'astmora_redis_sidebar_w';

export function RedisWorkbench({
  asset,
  accessKey,
  onNotify,
  onBackToOverview,
  onOpenVault,
}: RedisWorkbenchProps) {
  const [tab, setTab] = React.useState<RedisTab>('keys');
  const [mountedTabs, setMountedTabs] = React.useState<Set<RedisTab>>(
    () => new Set<RedisTab>(['keys']),
  );
  const [pubsubStatus, setPubsubStatus] = React.useState({ connected: false, unread: 0 });

  const [configView, setConfigView] = React.useState<AssetOpsConfigView | null>(null);
  const [db, setDb] = React.useState(0);
  const [serverInfo, setServerInfo] = React.useState<RedisServerInfo | null>(null);
  const [connError, setConnError] = React.useState('');

  // Layout / split pane
  const [sidebarOpen, setSidebarOpen] = React.useState(true);
  const [sidebarWidth, setSidebarWidth] = React.useState<number>(() => {
    try {
      const saved = Number(window.localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY));
      if (Number.isFinite(saved) && saved >= 220 && saved <= 560) return saved;
    } catch {
      // ignore
    }
    return 300;
  });
  const [mobileShowDetail, setMobileShowDetail] = React.useState(false);

  // Key scan & detail
  const [pattern, setPattern] = React.useState('*');
  const [typeFilter, setTypeFilter] = React.useState('');
  const [exactMatch, setExactMatch] = React.useState(false);
  const [fetchMeta, setFetchMeta] = React.useState(false);
  const [scanVersion, setScanVersion] = React.useState(0);
  const [keys, setKeys] = React.useState<RedisKeySummary[]>([]);
  const [knownTypes, setKnownTypes] = React.useState<Record<string, string>>({});
  const [nextCursor, setNextCursor] = React.useState('0');
  const [scanning, setScanning] = React.useState(false);
  const [selectedKey, setSelectedKey] = React.useState<string | null>(null);
  const [keyDetail, setKeyDetail] = React.useState<RedisKeyDetail | null>(null);
  const [loadingKey, setLoadingKey] = React.useState(false);
  const [loadingMoreEntries, setLoadingMoreEntries] = React.useState(false);
  const [savingKey, setSavingKey] = React.useState(false);
  const [detailDirty, setDetailDirty] = React.useState(false);
  const [pendingKeySwitch, setPendingKeySwitch] = React.useState<string | null>(null);

  // Value view state
  const [decodeMode, setDecodeMode] = React.useState('auto');
  const [formatMode, setFormatMode] = React.useState('auto');
  const [subMatch, setSubMatch] = React.useState('');

  // Delete confirm modal (replaces window.confirm)
  const [deleteConfirm, setDeleteConfirm] = React.useState<
    | { mode: 'single'; key: string }
    | { mode: 'batch'; keys: string[] }
    | null
  >(null);

  // Add new key dialog
  const [addOpen, setAddOpen] = React.useState(false);
  const [addKeyName, setAddKeyName] = React.useState('');
  const [addKeyType, setAddKeyType] = React.useState('string');
  const [addKeyField, setAddKeyField] = React.useState('');
  const [addKeyScore, setAddKeyScore] = React.useState('0');
  const [addKeyVal, setAddKeyVal] = React.useState('');
  const [addKeyTtl, setAddKeyTtl] = React.useState('');

  // Rename key dialog
  const [renameOpen, setRenameOpen] = React.useState(false);
  const [renameFrom, setRenameFrom] = React.useState('');
  const [renameTo, setRenameTo] = React.useState('');
  const [renameOverwrite, setRenameOverwrite] = React.useState(false);

  // Batch TTL / Batch Pattern Delete dialogs
  const [batchTtlOpen, setBatchTtlOpen] = React.useState(false);
  const [batchTtlKeys, setBatchTtlKeys] = React.useState<string[]>([]);
  const [batchTtlVal, setBatchTtlVal] = React.useState('3600');

  const [patternDelOpen, setPatternDelOpen] = React.useState(false);
  const [patternDelTarget, setPatternDelTarget] = React.useState('');

  // Import JSON dialog
  const [importOpen, setImportOpen] = React.useState(false);
  const [importRawText, setImportRawText] = React.useState('');
  const [importConflict, setImportConflict] = React.useState<'skip' | 'overwrite'>('skip');
  const [importTtlMode, setImportTtlMode] = React.useState<'keep' | 'persist' | 'custom'>('keep');
  const [importCustomTtl, setImportCustomTtl] = React.useState('3600');
  const [importing, setImporting] = React.useState(false);
  const [importErrors, setImportErrors] = React.useState<string[]>([]);

  // Settings Dialog
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [formHost, setFormHost] = React.useState('');
  const [formPort, setFormPort] = React.useState('6379');
  const [formAuthMode, setFormAuthMode] = React.useState<'credential' | 'manual'>('manual');
  const [formCredentialId, setFormCredentialId] = React.useState('');
  const [formUsername, setFormUsername] = React.useState('');
  const [formPassword, setFormPassword] = React.useState('');
  const [formDb, setFormDb] = React.useState('0');
  const [formTls, setFormTls] = React.useState(false);
  const [formTlsSkipVerify, setFormTlsSkipVerify] = React.useState(false);
  const [formSeparator, setFormSeparator] = React.useState(':');
  const [formReadOnly, setFormReadOnly] = React.useState(false);
  const [formMarkColor, setFormMarkColor] = React.useState('');
  const [credentials, setCredentials] = React.useState<OpsCredentialView[]>([]);
  const [testingConn, setTestingConn] = React.useState(false);
  const [testResult, setTestResult] = React.useState<DriverTestResult | null>(null);
  const [savingConfig, setSavingConfig] = React.useState(false);

  const readOnly = Boolean(configView?.redis?.readOnly);
  const keySeparator = configView?.redis?.keySeparator || ':';
  const markColor = configView?.redis?.markColor || '';

  const redisCreds = React.useMemo(
    () => credentials.filter((c) => credentialSupportsScope(c, 'redis')),
    [credentials],
  );

  const switchTab = React.useCallback((next: RedisTab) => {
    setMountedTabs((prev) => {
      if (prev.has(next)) return prev;
      const copy = new Set(prev);
      copy.add(next);
      return copy;
    });
    setTab(next);
  }, []);

  const loadCredentials = React.useCallback(async () => {
    try {
      const list = await opsApi.listCredentials(accessKey);
      setCredentials(list);
    } catch {
      // ignore
    }
  }, [accessKey]);

  const loadInfoAndScan = React.useCallback(
    async (
      targetDb: number,
      pat: string,
      cursor = 0,
      append = false,
      kType = typeFilter,
      exact = exactMatch,
      count = 300,
    ) => {
      setScanning(true);
      setConnError('');
      const currentKnownDbSize =
        serverInfo && serverInfo.db === targetDb ? serverInfo.dbsize : 0;
      const effectiveMeta =
        fetchMeta ||
        exact ||
        Boolean(kType) ||
        (cursor === 0 && count <= 300 && currentKnownDbSize <= 500);
      try {
        const [info, page] = await Promise.all([
          opsApi.redisInfo(accessKey, asset.id, targetDb),
          opsApi.redisScan(accessKey, asset.id, {
            db: targetDb,
            pattern: pat || '*',
            keyType: kType || undefined,
            exact,
            meta: effectiveMeta,
            cursor,
            count,
          }),
        ]);
        setServerInfo(info);
        setNextCursor(page.nextCursor);
        setKeys((prev) => {
          if (!append) return page.keys;
          const seen = new Set(prev.map((p) => p.key));
          const extra = page.keys.filter((k) => !seen.has(k.key));
          return [...prev, ...extra];
        });
        if (!append && cursor === 0) {
          setScanVersion((v) => v + 1);
        }
      } catch (err) {
        setConnError(formatOpsError(err));
      } finally {
        setScanning(false);
      }
    },
    [accessKey, asset.id, exactMatch, fetchMeta, serverInfo, typeFilter],
  );

  const loadConfig = React.useCallback(async () => {
    try {
      const cfg = await opsApi.getConfig(accessKey, asset.id);
      setConfigView(cfg);
      const r = cfg.redis;
      const initDb = r?.database ?? 0;
      setDb(initDb);
      setFormHost(r?.host || asset.target_host || '');
      setFormPort(String(r?.port || asset.target_port || 6379));
      const cid = r?.credentialId || '';
      setFormCredentialId(cid);
      setFormAuthMode(cid ? 'credential' : 'manual');
      setFormUsername(r?.username || '');
      setFormPassword('');
      setFormDb(String(initDb));
      setFormTls(Boolean(r?.tls));
      setFormTlsSkipVerify(Boolean(r?.tlsSkipVerify));
      setFormSeparator(r?.keySeparator || ':');
      setFormReadOnly(Boolean(r?.readOnly));
      setFormMarkColor(r?.markColor || '');
      if (r?.configured || r?.host || asset.target_host) {
        void loadInfoAndScan(initDb, '*', 0, false, '', false);
      } else {
        setSettingsOpen(true);
      }
    } catch (err) {
      onNotify(`读取 Redis 配置失败: ${formatOpsError(err)}`, 'error');
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [accessKey, asset.id, asset.target_host, asset.target_port]);

  React.useEffect(() => {
    void loadConfig();
    void loadCredentials();
  }, [loadConfig, loadCredentials]);

  const fetchKeyDetail = React.useCallback(
    async (
      keyName: string,
      opts?: {
        decode?: string;
        format?: string;
        matchPattern?: string;
        cursor?: number;
        streamCursor?: string;
        append?: boolean;
      },
    ) => {
      const effDecode = opts?.decode ?? decodeMode;
      const effFormat = opts?.format ?? formatMode;
      const effMatch = opts?.matchPattern ?? subMatch;
      if (opts?.append) setLoadingMoreEntries(true);
      else setLoadingKey(true);

      try {
        const detail = await opsApi.redisGetKey(accessKey, asset.id, keyName, db, {
          decode: effDecode,
          format: effFormat,
          matchPattern: effMatch || undefined,
          cursor: opts?.cursor,
          streamCursor: opts?.streamCursor,
          count: 200,
        });
        if (detail.exists && detail.keyType) {
          setKnownTypes((prev) =>
            prev[detail.key] === detail.keyType ? prev : { ...prev, [detail.key]: detail.keyType },
          );
        }
        if (opts?.append) {
          setKeyDetail((prev) => {
            if (!prev || prev.key !== detail.key) return detail;
            const prevArr = Array.isArray(prev.value) ? prev.value : [];
            const nextArr = Array.isArray(detail.value) ? detail.value : [];
            return {
              ...detail,
              value: [...prevArr, ...nextArr],
            };
          });
        } else {
          setKeyDetail(detail);
        }
      } catch (err) {
        onNotify(`读取 Key 失败: ${formatOpsError(err)}`, 'error');
      } finally {
        setLoadingKey(false);
        setLoadingMoreEntries(false);
      }
    },
    [accessKey, asset.id, db, decodeMode, formatMode, onNotify, subMatch],
  );

  const performSelectKey = React.useCallback(
    (keyName: string) => {
      setSelectedKey(keyName);
      setDecodeMode('auto');
      setFormatMode('auto');
      setSubMatch('');
      setKeyDetail(null);
      setDetailDirty(false);
      setMobileShowDetail(true);
      void fetchKeyDetail(keyName, { decode: 'auto', format: 'auto', matchPattern: '' });
    },
    [fetchKeyDetail],
  );

  const handleSelectKey = React.useCallback(
    (keyName: string) => {
      if (keyName === selectedKey) {
        setMobileShowDetail(true);
        return;
      }
      if (detailDirty) {
        setPendingKeySwitch(keyName);
        return;
      }
      performSelectKey(keyName);
    },
    [detailDirty, performSelectKey, selectedKey],
  );

  const handleLoadMoreEntries = React.useCallback(() => {
    if (!keyDetail || !keyDetail.hasMore || !keyDetail.nextCursor) return;
    if (keyDetail.keyType === 'stream') {
      void fetchKeyDetail(keyDetail.key, {
        streamCursor: keyDetail.nextCursor,
        append: true,
      });
    } else {
      void fetchKeyDetail(keyDetail.key, {
        cursor: Number(keyDetail.nextCursor) || 0,
        append: true,
      });
    }
  }, [fetchKeyDetail, keyDetail]);

  const handleSaveString = async (
    val: string,
    opts: { preserveTtl: boolean; encode?: string },
  ) => {
    if (!keyDetail) return;
    setSavingKey(true);
    try {
      const updated = await opsApi.redisSetKey(accessKey, asset.id, {
        db,
        key: keyDetail.key,
        keyType: keyDetail.keyType,
        value: val,
        preserveTtl: opts.preserveTtl,
        encode: opts.encode,
      });
      setKeyDetail(updated);
      setDetailDirty(false);
      onNotify(`已保存 ${keyDetail.key}`);
    } catch (err) {
      onNotify(`保存失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const handleUpdateTtl = async (ttlVal: number) => {
    if (!keyDetail) return;
    setSavingKey(true);
    try {
      const res = await opsApi.redisUpdateTtl(accessKey, asset.id, {
        db,
        key: keyDetail.key,
        ttl: ttlVal,
      });
      setKeyDetail((prev) => (prev ? { ...prev, ttl: res.ttl } : prev));
      onNotify(res.ttl < 0 ? '已移除过期时间 (PERSIST)' : `已设置 TTL = ${res.ttl}s`);
    } catch (err) {
      onNotify(`更新 TTL 失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const handleMutateCollection = async (payload: {
    op: string;
    field?: string;
    oldField?: string;
    score?: number;
    index?: number;
    value: unknown;
  }) => {
    if (!keyDetail) return;
    setSavingKey(true);
    try {
      const updated = await opsApi.redisSetKey(accessKey, asset.id, {
        db,
        key: keyDetail.key,
        keyType: keyDetail.keyType,
        field: payload.field,
        oldField: payload.oldField,
        score: payload.score,
        index: payload.index,
        value: payload.value,
        op: payload.op,
      });
      setKeyDetail(updated);
      onNotify('操作已生效');
    } catch (err) {
      onNotify(`写入失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const executeConfirmedDelete = async () => {
    if (!deleteConfirm || readOnly) return;
    setSavingKey(true);
    try {
      if (deleteConfirm.mode === 'single') {
        const keyName = deleteConfirm.key;
        await opsApi.redisDeleteKey(accessKey, asset.id, keyName, db, true);
        onNotify(`已删除 ${keyName}`);
        setKeys((prev) => prev.filter((k) => k.key !== keyName));
        if (selectedKey === keyName) {
          setSelectedKey(null);
          setKeyDetail(null);
          setDetailDirty(false);
          setMobileShowDetail(false);
        }
      } else {
        const targetKeys = deleteConfirm.keys;
        const res = await opsApi.redisBatchDelete(accessKey, asset.id, {
          db,
          keys: targetKeys,
          async: true,
        });
        const removedSet = new Set(targetKeys);
        setKeys((prev) => prev.filter((k) => !removedSet.has(k.key)));
        if (selectedKey && removedSet.has(selectedKey)) {
          setSelectedKey(null);
          setKeyDetail(null);
          setDetailDirty(false);
          setMobileShowDetail(false);
        }
        onNotify(`已删除 ${res.removed} 个键`);
      }
      setDeleteConfirm(null);
    } catch (err) {
      onNotify(`删除失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const handleRenameSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!renameTo.trim() || !renameFrom) return;
    setSavingKey(true);
    try {
      const res = await opsApi.redisRenameKey(accessKey, asset.id, {
        db,
        key: renameFrom,
        newKey: renameTo.trim(),
        overwrite: renameOverwrite,
      });
      setRenameOpen(false);
      onNotify(`已重命名为 ${res.newKey}`);
      setKeys((prev) =>
        prev.map((k) => (k.key === renameFrom ? { ...k, key: res.newKey } : k)),
      );
      if (selectedKey === renameFrom) {
        performSelectKey(res.newKey);
      }
    } catch (err) {
      onNotify(`重命名失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const handlePatternDeleteSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (readOnly || !patternDelTarget.trim()) return;
    setSavingKey(true);
    try {
      const res = await opsApi.redisBatchDelete(accessKey, asset.id, {
        db,
        pattern: patternDelTarget.trim(),
        async: true,
      });
      setPatternDelOpen(false);
      onNotify(
        `模式删除完成：匹配 ${res.matched} 个，移除 ${res.removed} 个${res.truncated ? '（已达单次 5000 上限）' : ''}`,
      );
      if (selectedKey) {
        setSelectedKey(null);
        setKeyDetail(null);
        setDetailDirty(false);
      }
      void loadInfoAndScan(db, pattern, 0, false, typeFilter, exactMatch);
    } catch (err) {
      onNotify(`按前缀删除失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const handleBatchTtlSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const ttlNum = Number(batchTtlVal);
    if (!Number.isFinite(ttlNum) || batchTtlKeys.length === 0) return;
    setSavingKey(true);
    try {
      const res = await opsApi.redisBatchTtl(accessKey, asset.id, {
        db,
        keys: batchTtlKeys,
        ttl: Math.trunc(ttlNum),
      });
      setBatchTtlOpen(false);
      onNotify(`已更新 ${res.updated} 个键的 TTL`);
      if (selectedKey && batchTtlKeys.includes(selectedKey)) {
        void fetchKeyDetail(selectedKey);
      }
    } catch (err) {
      onNotify(`批量设置 TTL 失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const handleExportKeys = async (targetKeys: string[]) => {
    if (targetKeys.length === 0) return;
    try {
      const entries = await opsApi.redisExportKeys(accessKey, asset.id, {
        db,
        keys: targetKeys.slice(0, 500),
      });
      const blob = new Blob([JSON.stringify(entries, null, 2)], {
        type: 'application/json',
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `redis-${asset.name}-db${db}-${Date.now()}.json`;
      a.click();
      URL.revokeObjectURL(url);
      onNotify(`已导出 ${entries.length} 个键`);
    } catch (err) {
      onNotify(`导出失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const parsedImportPreview = React.useMemo(() => {
    const trimmed = importRawText.trim();
    if (!trimmed) return { entries: [] as RedisExportEntry[], error: '' };
    try {
      const parsed = JSON.parse(trimmed);
      if (!Array.isArray(parsed)) {
        return { entries: [] as RedisExportEntry[], error: 'JSON 根节点必须是键条目数组' };
      }
      const valid: RedisExportEntry[] = [];
      for (const item of parsed) {
        if (item && typeof item.key === 'string' && typeof item.keyType === 'string') {
          valid.push({
            key: item.key,
            keyType: item.keyType,
            ttl: typeof item.ttl === 'number' ? item.ttl : -1,
            value: item.value ?? '',
            isBinary: Boolean(item.isBinary),
            rawBase64: item.rawBase64 ?? null,
          });
        }
      }
      if (valid.length === 0) {
        return { entries: [], error: '未识别到包含 key 与 keyType 的有效条目' };
      }
      return { entries: valid, error: '' };
    } catch (err) {
      return {
        entries: [] as RedisExportEntry[],
        error: err instanceof Error ? err.message : 'JSON 解析失败',
      };
    }
  }, [importRawText]);

  const handleImportSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (readOnly || parsedImportPreview.entries.length === 0) return;
    setImporting(true);
    setImportErrors([]);
    try {
      const customTtlNum = Number(importCustomTtl);
      const res = await opsApi.redisImportKeys(accessKey, asset.id, {
        db,
        entries: parsedImportPreview.entries.slice(0, 500),
        conflict: importConflict,
        ttlMode: importTtlMode,
        customTtl:
          importTtlMode === 'custom' && Number.isFinite(customTtlNum) && customTtlNum > 0
            ? Math.trunc(customTtlNum)
            : undefined,
      });
      onNotify(
        `导入完成：成功 ${res.imported}，跳过 ${res.skipped}，失败 ${res.failed}`,
        res.failed > 0 ? 'error' : 'default',
      );
      if (res.failed > 0) {
        setImportErrors(res.errors);
      } else {
        setImportOpen(false);
        setImportRawText('');
      }
      void loadInfoAndScan(db, pattern, 0, false, typeFilter, exactMatch);
    } catch (err) {
      onNotify(`导入失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setImporting(false);
    }
  };

  const handleCreateKey = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!addKeyName.trim()) return;
    setSavingKey(true);
    try {
      const ttlNum = addKeyTtl.trim() ? Number(addKeyTtl) : undefined;
      const valuePayload =
        addKeyType === 'stream'
          ? (() => {
              try {
                return JSON.parse(addKeyVal || '{"event":"init"}');
              } catch {
                return { message: addKeyVal || 'init' };
              }
            })()
          : addKeyVal;
      const created = await opsApi.redisSetKey(accessKey, asset.id, {
        db,
        key: addKeyName.trim(),
        keyType: addKeyType,
        field: addKeyField.trim() || (addKeyType === 'stream' ? '*' : undefined),
        score: addKeyType === 'zset' ? Number(addKeyScore) || 0 : undefined,
        value: valuePayload,
        ttl: ttlNum && ttlNum > 0 ? ttlNum : undefined,
      });
      setAddOpen(false);
      setAddKeyName('');
      setAddKeyField('');
      setAddKeyVal('');
      setAddKeyTtl('');
      setSelectedKey(created.key);
      setKeyDetail(created);
      setDetailDirty(false);
      setMobileShowDetail(true);
      setKnownTypes((prev) => ({ ...prev, [created.key]: created.keyType }));
      onNotify(`已创建键 ${created.key}`);
      void loadInfoAndScan(db, pattern, 0, false, typeFilter, exactMatch);
    } catch (err) {
      onNotify(`创建键失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingKey(false);
    }
  };

  const startResizeSidebar = (e: React.MouseEvent<HTMLDivElement>) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = sidebarWidth;
    let latestW = startW;

    const onMove = (moveEv: MouseEvent) => {
      latestW = Math.max(220, Math.min(560, startW + (moveEv.clientX - startX)));
      setSidebarWidth(latestW);
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      try {
        window.localStorage.setItem(SIDEBAR_WIDTH_STORAGE_KEY, String(latestW));
      } catch {
        // ignore
      }
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  };

  const buildPatch = () => {
    const cid = formAuthMode === 'credential' ? formCredentialId.trim() : '';
    return {
      host: formHost.trim(),
      port: Number(formPort) || 6379,
      username: cid ? undefined : formUsername.trim(),
      password: cid ? undefined : formPassword || undefined,
      credentialId: cid,
      database: Math.max(0, Math.min(1024, Number(formDb) || 0)),
      tls: formTls,
      tlsSkipVerify: formTls ? formTlsSkipVerify : false,
      keySeparator: formSeparator.trim() || ':',
      readOnly: formReadOnly,
      markColor: formMarkColor,
    };
  };

  const handleTest = async () => {
    setTestingConn(true);
    setTestResult(null);
    try {
      const res = await opsApi.testConnection(accessKey, asset.id, {
        kind: 'redis',
        redis: buildPatch(),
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
      const updated = await opsApi.saveConfig(accessKey, asset.id, { redis: buildPatch() });
      setConfigView(updated);
      const nextDb = updated.redis?.database ?? 0;
      setDb(nextDb);
      setFormPassword('');
      setSettingsOpen(false);
      onNotify('Redis 连接配置已保存');
      await loadInfoAndScan(nextDb, pattern, 0, false, typeFilter, exactMatch);
    } catch (err) {
      onNotify(`保存配置失败: ${formatOpsError(err)}`, 'error');
    } finally {
      setSavingConfig(false);
    }
  };

  const dbCount = Math.max(16, serverInfo?.databases ?? 16, db + 1);

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-background">
      {markColor && <div className="h-[3px] w-full shrink-0" style={{ backgroundColor: markColor }} />}

      {/* Row 1: Compact Asset & Connection Bar */}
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
          {tab === 'keys' && (
            <Button
              type="button"
              size="icon"
              variant="ghost"
              className="hidden h-7 w-7 md:inline-flex"
              onClick={() => setSidebarOpen((v) => !v)}
              title={sidebarOpen ? '折叠键树侧栏' : '展开键树侧栏'}
            >
              {sidebarOpen ? (
                <PanelLeftClose className="h-3.5 w-3.5" />
              ) : (
                <PanelLeftOpen className="h-3.5 w-3.5" />
              )}
            </Button>
          )}
          <Boxes className="h-3.5 w-3.5 text-rose-500" />
          <span className="font-semibold">{asset.name}</span>
          {readOnly && (
            <Badge
              variant="outline"
              className="gap-1 border-amber-500/40 bg-amber-500/10 text-[10px] text-amber-600 dark:text-amber-400"
            >
              <Lock className="h-2.5 w-2.5" />
              只读
            </Badge>
          )}
          <Badge variant="outline" className="font-mono text-[10px]">
            {configView?.redis ? `${configView.redis.host || '-'}:${configView.redis.port}` : 'Redis'}
          </Badge>
          {asset.host_node_id && (
            <Badge variant="secondary" className="text-[10px]">
              PeerLink
            </Badge>
          )}
          <Select
            value={String(db)}
            onChange={(e) => {
              const nextDb = Number(e.target.value);
              setDb(nextDb);
              setSelectedKey(null);
              setKeyDetail(null);
              setDetailDirty(false);
              setMobileShowDetail(false);
              void loadInfoAndScan(nextDb, pattern, 0, false, typeFilter, exactMatch);
            }}
            className="h-7 w-28 font-mono text-xs"
          >
            {Array.from({ length: dbCount }, (_, idx) => {
              const cnt = serverInfo?.keyspace?.[`db${idx}`];
              return (
                <option key={idx} value={String(idx)}>
                  db{idx}
                  {cnt !== undefined ? ` (${cnt})` : ''}
                </option>
              );
            })}
          </Select>
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-7 w-7"
            disabled={scanning}
            onClick={() => void loadInfoAndScan(db, pattern, 0, false, typeFilter, exactMatch)}
            title="重新扫描当前 DB"
            aria-label="重新扫描当前 DB"
            data-testid="redis-rescan"
          >
            <RefreshCw className={cn('h-3.5 w-3.5', scanning && 'animate-spin')} />
          </Button>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {serverInfo && (
            <Badge variant="secondary" className="hidden font-mono text-[10px] xl:inline-flex">
              v{serverInfo.version} · {serverInfo.usedMemoryHuman} · {serverInfo.dbsize} keys ·{' '}
              {serverInfo.instantaneousOpsPerSec ?? 0} ops/s
            </Badge>
          )}
          {!readOnly && (
            <>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                onClick={() => {
                  setAddKeyName('');
                  setAddKeyField('');
                  setAddKeyVal('');
                  setAddOpen(true);
                }}
              >
                <Plus className="h-3 w-3" />
                新建键
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                onClick={() => {
                  setImportErrors([]);
                  setImportOpen(true);
                }}
              >
                <Upload className="h-3 w-3" />
                导入
              </Button>
            </>
          )}
          <Button
            type="button"
            size="sm"
            variant={configView?.redis?.configured ? 'outline' : 'default'}
            className="h-7 text-xs"
            onClick={() => {
              setTestResult(null);
              void loadCredentials();
              setSettingsOpen(true);
            }}
            aria-label="打开 Redis 连接设置"
            data-testid="conn-settings"
          >
            <Settings2 className="h-3 w-3" />
            连接设置
          </Button>
        </div>
      </div>

      {/* Row 2: Clean Sub-Tab Strip */}
      <div className="flex items-center justify-between gap-2 border-b bg-muted/20 px-3 py-1 text-xs">
        <div className="flex items-center gap-1 overflow-x-auto">
          {(
            [
              { id: 'keys', label: '键值浏览', icon: KeyRound },
              { id: 'status', label: '状态监控', icon: Activity },
              { id: 'slowlog', label: '慢日志', icon: Clock },
              { id: 'cli', label: '安全 CLI', icon: Terminal },
              { id: 'pubsub', label: 'Pub/Sub', icon: Radio },
            ] as const
          ).map((m) => (
            <button
              key={m.id}
              type="button"
              onClick={() => switchTab(m.id)}
              className={cn(
                'inline-flex shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1 text-[11.5px] transition-colors',
                tab === m.id
                  ? 'bg-background font-medium text-foreground shadow-sm ring-1 ring-border/70'
                  : 'text-muted-foreground hover:bg-accent/50 hover:text-foreground',
              )}
            >
              <m.icon className="h-3.5 w-3.5" />
              <span>{m.label}</span>
              {m.id === 'pubsub' && pubsubStatus.connected && (
                <span
                  className="h-1.5 w-1.5 animate-pulse rounded-full bg-emerald-500"
                  title="Pub/Sub 订阅中"
                />
              )}
              {m.id === 'pubsub' && pubsubStatus.unread > 0 && (
                <span className="rounded-full bg-rose-500 px-1.5 py-0.2 font-mono text-[9.5px] font-semibold text-white">
                  {pubsubStatus.unread > 99 ? '99+' : pubsubStatus.unread}
                </span>
              )}
            </button>
          ))}
        </div>
        {serverInfo && (
          <span className="hidden font-mono text-[10.5px] text-muted-foreground sm:inline xl:hidden">
            v{serverInfo.version} · {serverInfo.usedMemoryHuman} · {serverInfo.dbsize} keys
          </span>
        )}
      </div>

      {connError && (
        <div
          data-testid="conn-error"
          role="alert"
          className="flex items-center justify-between gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive"
        >
          <span className="truncate">{connError}</span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 text-[11px]"
            aria-label="打开连接设置检查配置"
            data-testid="conn-error-settings"
            onClick={() => setSettingsOpen(true)}
          >
            检查配置
          </Button>
        </div>
      )}

      {/* Keep-Alive Mounted Tab Panes */}
      <div
        className={
          tab === 'keys' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'
        }
      >
        {sidebarOpen && (
          <RedisKeyTreePane
            keys={keys}
            knownTypes={knownTypes}
            totalDbKeys={serverInfo?.dbsize ?? 0}
            nextCursor={nextCursor}
            scanVersion={scanVersion}
            scanning={scanning}
            selectedKey={selectedKey}
            pattern={pattern}
            typeFilter={typeFilter}
            exactMatch={exactMatch}
            fetchMeta={fetchMeta}
            separator={keySeparator}
            readOnly={readOnly}
            style={{ '--redis-sidebar-w': `${sidebarWidth}px` } as React.CSSProperties}
            className={cn(
              'w-full md:w-[var(--redis-sidebar-w)]',
              mobileShowDetail ? 'hidden md:flex' : 'flex',
            )}
            onPatternChange={setPattern}
            onTypeFilterChange={setTypeFilter}
            onExactMatchChange={setExactMatch}
            onFetchMetaChange={(next) => {
              setFetchMeta(next);
              void loadInfoAndScan(db, pattern, 0, false, typeFilter, exactMatch, 300);
            }}
            onScan={(cur, append, pOverride, tOverride, eOverride) =>
              void loadInfoAndScan(
                db,
                pOverride ?? pattern,
                cur ?? 0,
                append ?? false,
                tOverride ?? typeFilter,
                eOverride ?? exactMatch,
              )
            }
            onScanBatchMore={() =>
              void loadInfoAndScan(
                db,
                pattern,
                Number(nextCursor) || 0,
                true,
                typeFilter,
                exactMatch,
                2000,
              )
            }
            onSelectKey={handleSelectKey}
            onNewKeyWithPrefix={(prefix) => {
              setAddKeyName(prefix);
              setAddKeyField('');
              setAddKeyVal('');
              setAddOpen(true);
            }}
            onRenameKeyRequest={(k) => {
              setRenameFrom(k);
              setRenameTo(k);
              setRenameOverwrite(false);
              setRenameOpen(true);
            }}
            onDeleteKey={(k) => setDeleteConfirm({ mode: 'single', key: k })}
            onDeletePattern={(pat) => {
              setPatternDelTarget(pat);
              setPatternDelOpen(true);
            }}
            onBatchDeleteKeys={(ks) => setDeleteConfirm({ mode: 'batch', keys: ks })}
            onBatchTtlKeys={(ks) => {
              setBatchTtlKeys(ks);
              setBatchTtlVal('3600');
              setBatchTtlOpen(true);
            }}
            onExportKeys={(ks) => void handleExportKeys(ks)}
            onNotify={onNotify}
          />
        )}

        {sidebarOpen && (
          <div
            onMouseDown={startResizeSidebar}
            className="hidden w-1 shrink-0 cursor-col-resize bg-border/50 transition-colors hover:bg-primary/60 md:block"
            title="拖拽调整侧栏宽度"
          />
        )}

        <div
          className={cn(
            'min-w-0 flex-1 overflow-hidden',
            mobileShowDetail ? 'flex' : 'hidden md:flex',
          )}
        >
          <RedisKeyDetailPane
            keyDetail={keyDetail}
            selectedKey={selectedKey}
            active={tab === 'keys'}
            loadingKey={loadingKey}
            loadingMore={loadingMoreEntries}
            savingKey={savingKey}
            readOnly={readOnly}
            decodeMode={decodeMode}
            formatMode={formatMode}
            subMatch={subMatch}
            onDecodeModeChange={setDecodeMode}
            onFormatModeChange={setFormatMode}
            onSubMatchChange={setSubMatch}
            onDirtyChange={setDetailDirty}
            onMobileBack={() => setMobileShowDetail(false)}
            onReloadKey={(opts) => {
              if (!selectedKey) return;
              void fetchKeyDetail(selectedKey, opts);
            }}
            onLoadMoreEntries={handleLoadMoreEntries}
            onSaveString={handleSaveString}
            onMutateCollection={handleMutateCollection}
            onUpdateTtl={handleUpdateTtl}
            onRenameKey={() => {
              if (!keyDetail) return;
              setRenameFrom(keyDetail.key);
              setRenameTo(keyDetail.key);
              setRenameOverwrite(false);
              setRenameOpen(true);
            }}
            onDeleteKey={(k) => setDeleteConfirm({ mode: 'single', key: k })}
            onNotify={onNotify}
          />
        </div>
      </div>

      {mountedTabs.has('status') && (
        <div
          className={
            tab === 'status' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'
          }
        >
          <RedisServerStatusPane
            accessKey={accessKey}
            assetId={asset.id}
            db={db}
            active={tab === 'status'}
            serverInfo={serverInfo}
            onServerInfoUpdate={setServerInfo}
            onJumpToDb={(idx) => {
              setDb(idx);
              setSelectedKey(null);
              setKeyDetail(null);
              setDetailDirty(false);
              switchTab('keys');
              void loadInfoAndScan(idx, pattern, 0, false, typeFilter, exactMatch);
            }}
            onNotify={onNotify}
          />
        </div>
      )}

      {mountedTabs.has('slowlog') && (
        <div
          className={
            tab === 'slowlog' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'
          }
        >
          <RedisSlowLogPane
            accessKey={accessKey}
            assetId={asset.id}
            db={db}
            active={tab === 'slowlog'}
            onNotify={onNotify}
          />
        </div>
      )}

      {mountedTabs.has('cli') && (
        <div
          className={tab === 'cli' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'}
        >
          <RedisCliPane
            accessKey={accessKey}
            assetId={asset.id}
            db={db}
            readOnly={readOnly}
            onNotify={onNotify}
          />
        </div>
      )}

      {mountedTabs.has('pubsub') && (
        <div
          className={
            tab === 'pubsub' ? 'flex min-h-0 flex-1 overflow-hidden' : 'hidden'
          }
        >
          <RedisPubSubPane
            accessKey={accessKey}
            assetId={asset.id}
            db={db}
            active={tab === 'pubsub'}
            readOnly={readOnly}
            onStatusChange={setPubsubStatus}
            onNotify={onNotify}
          />
        </div>
      )}

      {/* Unsaved Edit Confirmation Dialog */}
      <Dialog
        open={pendingKeySwitch !== null}
        onOpenChange={(open) => {
          if (!open) setPendingKeySwitch(null);
        }}
        title="放弃未保存的修改？"
        description={`当前正在编辑 "${selectedKey ?? ''}"，切换后未保存的内容将丢失。`}
        className="max-w-sm"
      >
        <div className="flex justify-end gap-2 pt-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={() => setPendingKeySwitch(null)}
          >
            继续编辑
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="h-8 text-xs"
            onClick={() => {
              const target = pendingKeySwitch;
              setPendingKeySwitch(null);
              if (target) performSelectKey(target);
            }}
          >
            放弃并切换
          </Button>
        </div>
      </Dialog>

      {/* Delete Key / Batch UNLINK Confirmation Dialog */}
      <Dialog
        open={deleteConfirm !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteConfirm(null);
        }}
        title={
          deleteConfirm?.mode === 'batch'
            ? `确认批量删除 ${deleteConfirm.keys.length} 个键？`
            : '确认删除 Redis Key？'
        }
        description="将通过非阻塞 UNLINK 移除目标键并写入运维审计日志。"
        className="max-w-md"
      >
        {deleteConfirm && (
          <div className="space-y-3">
            <div className="max-h-40 space-y-1 overflow-y-auto rounded-md border bg-muted/25 p-2.5 font-mono text-xs">
              {deleteConfirm.mode === 'single' ? (
                <div className="break-all font-medium">{deleteConfirm.key}</div>
              ) : (
                <>
                  {deleteConfirm.keys.slice(0, 8).map((k) => (
                    <div key={k} className="truncate">
                      • {k}
                    </div>
                  ))}
                  {deleteConfirm.keys.length > 8 && (
                    <div className="text-muted-foreground">
                      … 其余 {deleteConfirm.keys.length - 8} 个键
                    </div>
                  )}
                </>
              )}
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => setDeleteConfirm(null)}
              >
                取消
              </Button>
              <Button
                type="button"
                size="sm"
                variant="destructive"
                className="h-8 text-xs"
                disabled={savingKey}
                onClick={() => void executeConfirmedDelete()}
              >
                <Trash2 className="h-3.5 w-3.5" />
                确认删除
              </Button>
            </div>
          </div>
        )}
      </Dialog>

      {/* Import JSON Keys Dialog */}
      <Dialog
        open={importOpen}
        onOpenChange={setImportOpen}
        title={`导入 Redis 键 · db${db}`}
        description="支持导入由本工作台导出的 JSON 数组文件（单次最多 500 个键）"
        className="max-w-xl"
      >
        <form onSubmit={(e) => void handleImportSubmit(e)} className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border bg-muted/40 px-2.5 py-1.5 text-xs hover:bg-accent">
              <Upload className="h-3.5 w-3.5" />
              <span>选择 JSON 文件</span>
              <input
                type="file"
                accept=".json,application/json"
                className="hidden"
                onChange={(e) => {
                  const file = e.target.files?.[0];
                  if (!file) return;
                  const reader = new FileReader();
                  reader.onload = () => {
                    setImportRawText(typeof reader.result === 'string' ? reader.result : '');
                  };
                  reader.readAsText(file);
                  e.target.value = '';
                }}
              />
            </label>
            {parsedImportPreview.entries.length > 0 ? (
              <Badge variant="secondary" className="font-mono text-[11px]">
                已解析 {parsedImportPreview.entries.length} 个键
              </Badge>
            ) : importRawText.trim() ? (
              <span className="text-[11px] text-destructive">{parsedImportPreview.error}</span>
            ) : null}
          </div>

          <textarea
            value={importRawText}
            onChange={(e) => setImportRawText(e.target.value)}
            rows={7}
            placeholder='粘贴 JSON 数组，如 [{"key":"app:cfg","keyType":"string","ttl":-1,"value":"ok"}]'
            className="w-full rounded-md border bg-muted/20 p-2.5 font-mono text-xs outline-none focus:ring-1 focus:ring-primary"
          />

          <div className="grid gap-3 sm:grid-cols-3">
            <div className="space-y-1">
              <Label className="text-xs">冲突处理</Label>
              <Select
                value={importConflict}
                onChange={(e) => setImportConflict(e.target.value as 'skip' | 'overwrite')}
                className="h-8 text-xs"
              >
                <option value="skip">跳过已存在的键</option>
                <option value="overwrite">覆盖已存在的键</option>
              </Select>
            </div>
            <div className="space-y-1">
              <Label className="text-xs">TTL 策略</Label>
              <Select
                value={importTtlMode}
                onChange={(e) =>
                  setImportTtlMode(e.target.value as 'keep' | 'persist' | 'custom')
                }
                className="h-8 text-xs"
              >
                <option value="keep">保留导出时 TTL</option>
                <option value="persist">全部设为永不过期</option>
                <option value="custom">统一指定过期秒数</option>
              </Select>
            </div>
            {importTtlMode === 'custom' && (
              <div className="space-y-1">
                <Label className="text-xs">自定义 TTL (秒)</Label>
                <Input
                  value={importCustomTtl}
                  onChange={(e) => setImportCustomTtl(e.target.value)}
                  className="h-8 font-mono text-xs"
                />
              </div>
            )}
          </div>

          {importErrors.length > 0 && (
            <div className="max-h-28 space-y-0.5 overflow-y-auto rounded-md border border-destructive/30 bg-destructive/10 p-2 font-mono text-[11px] text-destructive">
              <div className="flex items-center gap-1 font-semibold">
                <AlertTriangle className="h-3.5 w-3.5" />
                部分键导入失败：
              </div>
              {importErrors.map((err, i) => (
                <div key={i}>{err}</div>
              ))}
            </div>
          )}

          <div className="flex justify-end gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setImportOpen(false)}
            >
              取消
            </Button>
            <Button
              type="submit"
              size="sm"
              className="h-8 text-xs"
              disabled={importing || parsedImportPreview.entries.length === 0}
            >
              {importing && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
              开始导入
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Create Key Dialog */}
      <Dialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title={`新建 Redis 键 · db${db}`}
        className="max-w-md"
      >
        <form onSubmit={(e) => void handleCreateKey(e)} className="space-y-3">
          <div className="space-y-1">
            <Label className="text-xs">Key 名称</Label>
            <Input
              value={addKeyName}
              onChange={(e) => setAddKeyName(e.target.value)}
              placeholder="例如 session:user:1001"
              className="h-8 font-mono text-xs"
              required
            />
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1">
              <Label className="text-xs">数据类型</Label>
              <Select
                value={addKeyType}
                onChange={(e) => setAddKeyType(e.target.value)}
                className="h-8 text-xs"
              >
                <option value="string">string</option>
                <option value="hash">hash</option>
                <option value="list">list</option>
                <option value="set">set</option>
                <option value="zset">zset</option>
                <option value="stream">stream</option>
                <option value="json">json (RedisJSON)</option>
              </Select>
            </div>
            <div className="space-y-1">
              <Label className="text-xs">TTL 秒（可选）</Label>
              <Input
                value={addKeyTtl}
                onChange={(e) => setAddKeyTtl(e.target.value)}
                placeholder="留空永不过期"
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>
          {(addKeyType === 'hash' || addKeyType === 'zset' || addKeyType === 'stream') && (
            <div className="grid grid-cols-2 gap-3">
              <div className={cn('space-y-1', addKeyType !== 'zset' && 'col-span-2')}>
                <Label className="text-xs">
                  {addKeyType === 'hash'
                    ? 'Field'
                    : addKeyType === 'zset'
                      ? 'Member'
                      : 'Stream ID (* 自动)'}
                </Label>
                <Input
                  value={addKeyField}
                  onChange={(e) => setAddKeyField(e.target.value)}
                  placeholder={addKeyType === 'stream' ? '*' : ''}
                  className="h-8 font-mono text-xs"
                  required={addKeyType !== 'stream'}
                />
              </div>
              {addKeyType === 'zset' && (
                <div className="space-y-1">
                  <Label className="text-xs">Score</Label>
                  <Input
                    value={addKeyScore}
                    onChange={(e) => setAddKeyScore(e.target.value)}
                    className="h-8 font-mono text-xs"
                  />
                </div>
              )}
            </div>
          )}
          {addKeyType !== 'zset' && (
            <div className="space-y-1">
              <Label className="text-xs">
                {addKeyType === 'stream'
                  ? '初始消息 JSON 对象（如 {"ev":"ping"}）'
                  : addKeyType === 'json'
                    ? 'JSON 内容'
                    : '初始值'}
              </Label>
              <textarea
                value={addKeyVal}
                onChange={(e) => setAddKeyVal(e.target.value)}
                rows={4}
                placeholder={addKeyType === 'stream' ? '{"event":"created"}' : ''}
                className="w-full rounded-md border bg-muted/20 p-2 font-mono text-xs outline-none focus:ring-1 focus:ring-primary"
              />
            </div>
          )}
          <div className="flex justify-end gap-2 pt-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setAddOpen(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingKey}>
              创建
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Rename Key Dialog */}
      <Dialog
        open={renameOpen}
        onOpenChange={setRenameOpen}
        title="重命名 Redis Key"
        className="max-w-md"
      >
        <form onSubmit={(e) => void handleRenameSubmit(e)} className="space-y-3">
          <div className="space-y-1">
            <Label className="text-xs">原 Key</Label>
            <Input value={renameFrom} disabled className="h-8 font-mono text-xs" />
          </div>
          <div className="space-y-1">
            <Label className="text-xs">新 Key 名称</Label>
            <Input
              value={renameTo}
              onChange={(e) => setRenameTo(e.target.value)}
              className="h-8 font-mono text-xs"
              required
            />
          </div>
          <label className="flex cursor-pointer items-center gap-2 text-xs">
            <input
              type="checkbox"
              checked={renameOverwrite}
              onChange={(e) => setRenameOverwrite(e.target.checked)}
              className="h-3.5 w-3.5 accent-primary"
            />
            <span>允许覆盖已存在的目标键（取消勾选使用安全 RENAMENX）</span>
          </label>
          <div className="flex justify-end gap-2 pt-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setRenameOpen(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingKey}>
              确认重命名
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Batch TTL Dialog */}
      <Dialog
        open={batchTtlOpen}
        onOpenChange={setBatchTtlOpen}
        title={`批量设置 TTL（已选 ${batchTtlKeys.length} 个键）`}
        className="max-w-sm"
      >
        <form onSubmit={(e) => void handleBatchTtlSubmit(e)} className="space-y-3">
          <div className="space-y-1">
            <Label className="text-xs">TTL 秒数（&lt;0 设为永不过期 PERSIST）</Label>
            <Input
              value={batchTtlVal}
              onChange={(e) => setBatchTtlVal(e.target.value)}
              className="h-8 font-mono text-xs"
              required
            />
          </div>
          <div className="flex justify-end gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setBatchTtlOpen(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingKey}>
              应用到选中键
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Batch Pattern Delete Dialog */}
      <Dialog
        open={patternDelOpen}
        onOpenChange={setPatternDelOpen}
        title="按前缀模式批量删除 (UNLINK)"
        description="将使用非阻塞 SCAN + UNLINK 清理匹配键，禁止裸 `*` 全库清空"
        className="max-w-md"
      >
        <form onSubmit={(e) => void handlePatternDeleteSubmit(e)} className="space-y-3">
          <div className="space-y-1">
            <Label className="text-xs">匹配模式</Label>
            <Input
              value={patternDelTarget}
              onChange={(e) => setPatternDelTarget(e.target.value)}
              className="h-8 font-mono text-xs"
              required
            />
          </div>
          <div className="flex justify-end gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setPatternDelOpen(false)}
            >
              取消
            </Button>
            <Button
              type="submit"
              size="sm"
              variant="destructive"
              className="h-8 text-xs"
              disabled={savingKey}
            >
              确认批量删除
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Connection Settings Dialog */}
      <Dialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        title={`Redis 连接配置 · ${asset.name}`}
        description={
          asset.host_node_id
            ? '经由 PeerLink 加密隧道自动连接内网 Redis 实例'
            : '配置 Redis 主机、端口、认证凭据、只读保护与命名空间分隔符'
        }
        className="max-w-lg"
      >
        <form onSubmit={(e) => void handleSaveConfig(e)} className="space-y-3">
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
                placeholder="6379"
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>

          <div className="space-y-2 rounded-md border border-border/70 bg-muted/25 p-3">
            <div className="flex items-center justify-between">
              <div className="flex gap-1.5">
                {(['credential', 'manual'] as const).map((m) => (
                  <button
                    key={m}
                    type="button"
                    onClick={() => setFormAuthMode(m)}
                    className={cn(
                      'rounded-full px-2.5 py-0.5 text-[11px] font-medium',
                      formAuthMode === m
                        ? 'bg-primary text-primary-foreground'
                        : 'bg-muted text-muted-foreground',
                    )}
                  >
                    {m === 'credential' ? '凭据库' : '手动填写'}
                  </button>
                ))}
              </div>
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
                  管理凭据库
                </button>
              )}
            </div>
            {formAuthMode === 'credential' ? (
              (() => {
                const pickedCred = formCredentialId
                  ? redisCreds.find((c) => c.id === formCredentialId) ?? null
                  : null;
                return (
                  <div className="space-y-1.5">
                    <Select
                      value={formCredentialId}
                      onChange={(e) => setFormCredentialId(e.target.value)}
                      className="h-8 text-xs"
                    >
                      <option value="">选择 Redis 凭据…</option>
                      {redisCreds.map((c) => (
                        <option key={c.id} value={c.id}>
                          {formatCredentialOptionLabel(c)}
                        </option>
                      ))}
                    </Select>
                    {pickedCred?.hasPassword && (
                      <SavedSecretReveal
                        label="查看凭据密码明文"
                        resetKey={`${pickedCred.id}:${settingsOpen}`}
                        fetchSecret={() =>
                          opsApi.revealCredential(accessKey, pickedCred.id).then((r) => r.password)
                        }
                        onNotify={onNotify}
                      />
                    )}
                  </div>
                );
              })()
            ) : (
              <div className="grid gap-2 sm:grid-cols-2">
                <div className="space-y-1">
                  <Label className="text-xs">ACL 用户名（可选）</Label>
                  <Input
                    value={formUsername}
                    onChange={(e) => setFormUsername(e.target.value)}
                    placeholder="留空无用户名"
                    className="h-8 font-mono text-xs"
                  />
                </div>
                <div className="space-y-1">
                  <Label className="text-xs">
                    密码{configView?.redis?.hasPassword ? '（已保存）' : ''}
                  </Label>
                  <Input
                    type="password"
                    value={formPassword}
                    onChange={(e) => setFormPassword(e.target.value)}
                    placeholder={configView?.redis?.hasPassword ? '••••••••' : '可选'}
                    className="h-8 text-xs"
                  />
                  {configView?.redis?.hasPassword && (
                    <SavedSecretReveal
                      resetKey={`${asset.id}:redis:${settingsOpen}`}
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
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1">
              <Label className="text-xs">默认 DB</Label>
              <Input
                value={formDb}
                onChange={(e) => setFormDb(e.target.value)}
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">命名空间分隔符</Label>
              <Input
                value={formSeparator}
                onChange={(e) => setFormSeparator(e.target.value)}
                placeholder=":"
                className="h-8 font-mono text-xs"
              />
            </div>
          </div>

          <div className="space-y-2 rounded-md border border-border/70 bg-muted/15 p-2.5 text-xs">
            <div className="flex flex-wrap items-center gap-4">
              <label className="flex cursor-pointer items-center gap-2">
                <input
                  type="checkbox"
                  checked={formTls}
                  onChange={(e) => setFormTls(e.target.checked)}
                  className="h-3.5 w-3.5 accent-primary"
                />
                <span>启用 TLS</span>
              </label>
              {formTls && (
                <label className="flex cursor-pointer items-center gap-2">
                  <input
                    type="checkbox"
                    checked={formTlsSkipVerify}
                    onChange={(e) => setFormTlsSkipVerify(e.target.checked)}
                    className="h-3.5 w-3.5 accent-primary"
                  />
                  <span>允许自签名证书</span>
                </label>
              )}
              <label className="flex cursor-pointer items-center gap-2">
                <input
                  type="checkbox"
                  checked={formReadOnly}
                  onChange={(e) => setFormReadOnly(e.target.checked)}
                  className="h-3.5 w-3.5 accent-primary"
                />
                <span>只读保护模式（禁止增删改）</span>
              </label>
            </div>

            <div className="flex items-center gap-2 pt-1">
              <span className="text-muted-foreground">环境标记色:</span>
              {MARK_COLOR_PRESETS.map((preset) => (
                <button
                  key={preset.label}
                  type="button"
                  onClick={() => setFormMarkColor(preset.value)}
                  className={cn(
                    'flex h-5 items-center gap-1 rounded border px-1.5 text-[10.5px]',
                    formMarkColor === preset.value
                      ? 'border-primary bg-primary/10 font-medium'
                      : 'border-border bg-background',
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
