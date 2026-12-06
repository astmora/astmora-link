import * as React from 'react';
import {
  AlertTriangle,
  ArrowLeft,
  ArrowUpDown,
  Clock,
  Copy,
  Download,
  Edit3,
  Eye,
  KeyRound,
  Loader2,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  Sparkles,
  Trash2,
  X,
} from 'lucide-react';
import type { RedisKeyDetail, RedisListItem, RedisStreamEntry } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { CodeFileEditor } from '../CodeFileEditor';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { RedisEntryEditorDialog, type EntryEditorTarget } from './RedisEntryEditorDialog';
import { formatBytes, formatTtlHuman, keyTypeBadgeClass } from './types';

interface RedisKeyDetailPaneProps {
  keyDetail: RedisKeyDetail | null;
  selectedKey: string | null;
  active?: boolean;
  loadingKey: boolean;
  loadingMore: boolean;
  savingKey: boolean;
  readOnly: boolean;
  decodeMode: string;
  formatMode: string;
  subMatch: string;
  onDecodeModeChange: (val: string) => void;
  onFormatModeChange: (val: string) => void;
  onSubMatchChange: (val: string) => void;
  onDirtyChange?: (dirty: boolean) => void;
  onMobileBack?: () => void;
  onReloadKey: (opts?: { decode?: string; format?: string; matchPattern?: string }) => void;
  onLoadMoreEntries: () => void;
  onSaveString: (val: string, opts: { preserveTtl: boolean; encode?: string }) => Promise<void>;
  onMutateCollection: (payload: {
    op: string;
    field?: string;
    oldField?: string;
    score?: number;
    index?: number;
    value: unknown;
  }) => Promise<void>;
  onUpdateTtl: (ttl: number) => Promise<void>;
  onRenameKey: () => void;
  onDeleteKey: (key: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

const LARGE_VALUE_LIMIT = 512_000;

const DECODE_OPTIONS = [
  { value: 'auto', label: '自动识别' },
  { value: 'none', label: 'Raw (不解码)' },
  { value: 'base64', label: 'Base64' },
  { value: 'gzip', label: 'GZip' },
  { value: 'zlib', label: 'Zlib' },
  { value: 'deflate', label: 'Deflate' },
];

const FORMAT_OPTIONS = [
  { value: 'auto', label: '自动格式' },
  { value: 'raw', label: 'Plain Text' },
  { value: 'json', label: 'JSON' },
  { value: 'unicode_json', label: 'Unicode JSON' },
  { value: 'hex', label: 'Hex Dump' },
  { value: 'binary', label: 'Binary Bits' },
  { value: 'bitset', label: 'BitSet 分析' },
];

const TTL_PRESETS = [
  { label: '永不过期', value: -1 },
  { label: '1 分钟', value: 60 },
  { label: '5 分钟', value: 300 },
  { label: '10 分钟', value: 600 },
  { label: '1 小时', value: 3600 },
  { label: '24 小时', value: 86400 },
  { label: '7 天', value: 604800 },
];

function formatStreamIdTime(id: string): string {
  const msStr = id.split('-')[0];
  const ms = Number(msStr);
  if (!Number.isFinite(ms) || ms <= 1_000_000_000_000) return '';
  return new Date(ms).toLocaleString('zh-CN', { hour12: false });
}

export function RedisKeyDetailPane({
  keyDetail,
  selectedKey,
  active = true,
  loadingKey,
  loadingMore,
  savingKey,
  readOnly,
  decodeMode,
  formatMode,
  subMatch,
  onDecodeModeChange,
  onFormatModeChange,
  onSubMatchChange,
  onDirtyChange,
  onMobileBack,
  onReloadKey,
  onLoadMoreEntries,
  onSaveString,
  onMutateCollection,
  onUpdateTtl,
  onRenameKey,
  onDeleteKey,
  onNotify,
}: RedisKeyDetailPaneProps) {
  const [baselineText, setBaselineText] = React.useState('');
  const [editText, setEditText] = React.useState('');
  const [allowLargeEdit, setAllowLargeEdit] = React.useState(false);
  const [preserveTtl, setPreserveTtl] = React.useState(true);
  const [liveTtl, setLiveTtl] = React.useState(-1);
  const [autoRefreshSec, setAutoRefreshSec] = React.useState(0);

  // Quick TTL Modal
  const [ttlOpen, setTtlOpen] = React.useState(false);
  const [ttlInput, setTtlInput] = React.useState('-1');

  // Inline Collection Add Inputs
  const [newField, setNewField] = React.useState('');
  const [newVal, setNewVal] = React.useState('');
  const [newScore, setNewScore] = React.useState('0');
  const [listPushDir, setListPushDir] = React.useState<'rpush' | 'lpush'>('rpush');
  const [zsetSort, setZsetSort] = React.useState<'default' | 'asc' | 'desc'>('default');

  // Entry Drawer / Dialog Editor
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editorTarget, setEditorTarget] = React.useState<EntryEditorTarget | null>(null);

  // Sync text editor & live TTL when keyDetail arrives
  React.useEffect(() => {
    if (!keyDetail) {
      setBaselineText('');
      setEditText('');
      return;
    }
    setLiveTtl(keyDetail.ttl);
    setTtlInput(String(keyDetail.ttl));
    setPreserveTtl(keyDetail.ttl > 0);
    if (keyDetail.keyType === 'string' || keyDetail.keyType === 'json') {
      const display =
        keyDetail.formattedValue ??
        (typeof keyDetail.value === 'string'
          ? keyDetail.value
          : keyDetail.value == null
            ? ''
            : JSON.stringify(keyDetail.value, null, 2));
      setBaselineText(display);
      setEditText(display);
    } else {
      setBaselineText('');
      setEditText('');
    }
  }, [keyDetail]);

  // Reset auto refresh and inline inputs when switching keys
  React.useEffect(() => {
    setAutoRefreshSec(0);
    setAllowLargeEdit(false);
    setNewField('');
    setNewVal('');
    setNewScore('0');
    setZsetSort('default');
  }, [selectedKey]);

  const effectiveFormat = keyDetail?.detectedFormat ?? 'raw';
  const effectiveDecode = keyDetail?.detectedDecode ?? 'none';
  const isReadonlyFormatView =
    effectiveFormat === 'hex' || effectiveFormat === 'binary' || effectiveFormat === 'bitset';
  const isBinaryTextGuard =
    keyDetail?.keyType === 'string' &&
    Boolean(keyDetail?.isBinary) &&
    effectiveDecode === 'none' &&
    !isReadonlyFormatView;

  const isDirty = Boolean(
    keyDetail &&
      keyDetail.exists &&
      !readOnly &&
      !isReadonlyFormatView &&
      !isBinaryTextGuard &&
      (keyDetail.keyType === 'string' || keyDetail.keyType === 'json') &&
      editText !== baselineText,
  );

  React.useEffect(() => {
    onDirtyChange?.(isDirty);
  }, [isDirty, onDirtyChange]);

  // Local 1s TTL countdown
  React.useEffect(() => {
    if (!keyDetail || keyDetail.ttl <= 0) return;
    const timer = window.setInterval(() => {
      setLiveTtl((prev) => (prev > 0 ? prev - 1 : 0));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [keyDetail]);

  // Auto-refresh interval (pauses automatically when tab inactive or user has unsaved edits)
  React.useEffect(() => {
    if (!active || !selectedKey || autoRefreshSec <= 0 || isDirty) return;
    const timer = window.setInterval(() => {
      onReloadKey();
    }, autoRefreshSec * 1000);
    return () => window.clearInterval(timer);
  }, [active, selectedKey, autoRefreshSec, isDirty, onReloadKey]);

  const copyText = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      onNotify(`已复制${label}`);
    } catch {
      onNotify('复制失败', 'error');
    }
  };

  const downloadRawText = (filename: string, content: string) => {
    const blob = new Blob([content], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    a.click();
    URL.revokeObjectURL(url);
  };

  if (!selectedKey) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground">
        <KeyRound className="h-8 w-8 opacity-30" />
        <span>从左侧键空间树选择一个 Key 查看详情与编辑</span>
        <span className="text-[11px] opacity-75">
          支持命名空间折叠、多格式编解码（JSON / Hex / GZip / Zlib / Base64）、集合分页检索与 Stream 调试
        </span>
      </div>
    );
  }

  if (loadingKey && !keyDetail) {
    return (
      <div className="flex flex-1 items-center justify-center gap-2 text-xs text-muted-foreground">
        <Loader2 className="h-4 w-4 animate-spin" />
        正在加载 {selectedKey}…
      </div>
    );
  }

  if (!keyDetail) return null;

  if (!keyDetail.exists) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 text-xs text-muted-foreground">
        {onMobileBack && (
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-7 text-xs md:hidden"
            onClick={onMobileBack}
          >
            <ArrowLeft className="h-3.5 w-3.5" />
            返回键列表
          </Button>
        )}
        <KeyRound className="h-7 w-7 opacity-35" />
        <span>键 `{keyDetail.key}` 已不存在或已过期</span>
        <Button type="button" size="sm" variant="outline" className="h-7 text-xs" onClick={() => onReloadKey()}>
          <RefreshCw className="h-3 w-3" />
          重新检查
        </Button>
      </div>
    );
  }

  const isJsonLike =
    keyDetail.keyType === 'json' ||
    effectiveFormat === 'json' ||
    effectiveFormat === 'unicode_json';

  const isLargeValueGuarded =
    (keyDetail.keyType === 'string' || keyDetail.keyType === 'json') &&
    !isReadonlyFormatView &&
    editText.length > LARGE_VALUE_LIMIT &&
    !allowLargeEdit;

  const handleFormatJson = () => {
    try {
      const parsed = JSON.parse(editText);
      setEditText(JSON.stringify(parsed, null, 2));
    } catch {
      onNotify('当前文本不是合法 JSON', 'error');
    }
  };

  const handleMinifyJson = () => {
    try {
      const parsed = JSON.parse(editText);
      setEditText(JSON.stringify(parsed));
    } catch {
      onNotify('当前文本不是合法 JSON', 'error');
    }
  };

  const handleSaveTextKey = () => {
    if (readOnly || isReadonlyFormatView || isBinaryTextGuard || !isDirty) return;
    if (keyDetail.keyType === 'json') {
      try {
        JSON.parse(editText);
      } catch {
        onNotify('RedisJSON 内容必须是合法 JSON', 'error');
        return;
      }
    }
    const reEncode =
      keyDetail.keyType === 'string' && effectiveDecode !== 'none' ? effectiveDecode : undefined;
    void onSaveString(editText, { preserveTtl, encode: reEncode });
  };

  const openEditor = (target: EntryEditorTarget) => {
    setEditorTarget(target);
    setEditorOpen(true);
  };

  const renderCollectionSearchBar = (placeholder: string) => (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        onReloadKey({ matchPattern: subMatch });
      }}
      className="flex items-center gap-1.5"
    >
      <div className="relative flex-1">
        <Search className="pointer-events-none absolute left-2 top-2 h-3.5 w-3.5 text-muted-foreground" />
        <Input
          value={subMatch}
          onChange={(e) => onSubMatchChange(e.target.value)}
          placeholder={placeholder}
          className="h-7 pl-7 pr-7 font-mono text-xs"
        />
        {subMatch && (
          <button
            type="button"
            onClick={() => {
              onSubMatchChange('');
              onReloadKey({ matchPattern: '' });
            }}
            className="absolute right-1.5 top-1.5 text-muted-foreground hover:text-foreground"
          >
            <X className="h-3 w-3" />
          </button>
        )}
      </div>
      <Button type="submit" size="sm" variant="secondary" className="h-7 px-2.5 text-xs">
        筛选
      </Button>
    </form>
  );

  const renderPaginationFooter = (loadedCount: number) => (
    <div className="flex items-center justify-between border-t pt-2 text-xs text-muted-foreground">
      <span className="font-mono text-[11px]">
        当前已加载 {loadedCount}
        {keyDetail.length !== undefined && keyDetail.length !== null
          ? ` / 总计 ${keyDetail.length}`
          : ''}
        <span className="ml-2 opacity-70">（双击行可编辑/查看详情）</span>
      </span>
      {keyDetail.hasMore && (
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="h-7 text-xs"
          disabled={loadingMore}
          onClick={onLoadMoreEntries}
        >
          {loadingMore && <Loader2 className="h-3 w-3 animate-spin" />}
          加载更多条目
        </Button>
      )}
    </div>
  );

  const renderBody = () => {
    if (keyDetail.keyType === 'string' || keyDetail.keyType === 'json') {
      return (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          {/* Format & Decode Toolbar */}
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/25 px-2.5 py-1.5 text-xs">
            <div className="flex flex-wrap items-center gap-2">
              {keyDetail.keyType === 'string' && (
                <div className="flex items-center gap-1.5">
                  <span className="text-[11px] text-muted-foreground">解码:</span>
                  <Select
                    value={decodeMode}
                    onChange={(e) => {
                      const next = e.target.value;
                      onDecodeModeChange(next);
                      onReloadKey({ decode: next, format: formatMode });
                    }}
                    className="h-6 w-32 font-mono text-[11px]"
                  >
                    {DECODE_OPTIONS.map((o) => (
                      <option key={o.value} value={o.value}>
                        {o.label}
                      </option>
                    ))}
                  </Select>
                  {decodeMode === 'auto' && effectiveDecode !== 'none' && (
                    <Badge variant="secondary" className="font-mono text-[10px]">
                      已识别: {effectiveDecode}
                    </Badge>
                  )}
                </div>
              )}

              <div className="flex items-center gap-1.5">
                <span className="text-[11px] text-muted-foreground">视图:</span>
                <Select
                  value={formatMode}
                  onChange={(e) => {
                    const next = e.target.value;
                    onFormatModeChange(next);
                    onReloadKey({ decode: decodeMode, format: next });
                  }}
                  className="h-6 w-32 font-mono text-[11px]"
                >
                  {FORMAT_OPTIONS.map((o) => (
                    <option key={o.value} value={o.value}>
                      {o.label}
                    </option>
                  ))}
                </Select>
              </div>
            </div>

            <div className="flex items-center gap-1">
              {!isReadonlyFormatView && !isLargeValueGuarded && (
                <>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    onClick={handleFormatJson}
                  >
                    <Sparkles className="h-3 w-3" />
                    格式化 JSON
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-2 text-[11px]"
                    onClick={handleMinifyJson}
                  >
                    压缩
                  </Button>
                </>
              )}
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-2 text-[11px]"
                onClick={() => void copyText(editText, '键值')}
              >
                <Copy className="h-3 w-3" />
                复制内容
              </Button>
            </div>
          </div>

          {isBinaryTextGuard && (
            <div className="flex items-center gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
              <AlertTriangle className="h-4 w-4 shrink-0" />
              <span>
                检测到原始二进制数据，已禁止文本模式直接覆盖以防损坏数据；可切换视图为{' '}
                <strong>Hex Dump</strong> 或选择对应解码器（GZip / Zlib / Base64）。
              </span>
            </div>
          )}

          {isLargeValueGuarded ? (
            <div className="flex min-h-0 flex-1 flex-col gap-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
                <div className="flex items-center gap-2">
                  <AlertTriangle className="h-4 w-4 shrink-0" />
                  <span>
                    当前值较大（{formatBytes(editText.length)}），为防止编辑器卡顿，默认截断预览前 64 KB。
                  </span>
                </div>
                <div className="flex items-center gap-1.5">
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => downloadRawText(`${keyDetail.key}.txt`, editText)}
                  >
                    <Download className="h-3 w-3" />
                    下载完整文本
                  </Button>
                  {!readOnly && !isBinaryTextGuard && (
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      className="h-6 px-2 text-[11px]"
                      onClick={() => setAllowLargeEdit(true)}
                    >
                      仍要全量编辑
                    </Button>
                  )}
                </div>
              </div>
              <pre className="min-h-[240px] flex-1 overflow-auto rounded-md border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-xs leading-5 text-foreground">
                {editText.slice(0, 65_536)}
                {'\n... (后续内容已折叠)'}
              </pre>
            </div>
          ) : isReadonlyFormatView ? (
            <pre className="min-h-[280px] flex-1 overflow-auto rounded-md border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-xs leading-5 text-foreground">
              {editText}
            </pre>
          ) : (
            <CodeFileEditor
              filename={isJsonLike ? `${keyDetail.key}.json` : `${keyDetail.key}.txt`}
              value={editText}
              hideFormatButton
              onChange={(next) => {
                if (!readOnly && !isBinaryTextGuard) setEditText(next);
              }}
              onSave={handleSaveTextKey}
              className="min-h-[300px] flex-1"
            />
          )}

          {!readOnly && !isReadonlyFormatView && !isBinaryTextGuard && !isLargeValueGuarded && (
            <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
              <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
                {keyDetail.keyType === 'string' && (
                  <label className="flex cursor-pointer items-center gap-1.5">
                    <input
                      type="checkbox"
                      checked={preserveTtl}
                      onChange={(e) => setPreserveTtl(e.target.checked)}
                      className="h-3.5 w-3.5 accent-primary"
                    />
                    <span>保存时保留原 TTL (KEEPTTL)</span>
                  </label>
                )}
                {keyDetail.keyType === 'string' && effectiveDecode !== 'none' && (
                  <Badge variant="outline" className="font-mono text-[10px]">
                    写回编码: {effectiveDecode}
                  </Badge>
                )}
                {isDirty && autoRefreshSec > 0 && (
                  <span className="text-[11px] text-amber-600 dark:text-amber-400">
                    编辑中，已暂停自动刷新
                  </span>
                )}
              </div>
              <div className="flex items-center gap-1.5">
                {isDirty && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() => setEditText(baselineText)}
                  >
                    <RotateCcw className="h-3 w-3" />
                    撤销修改
                  </Button>
                )}
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={savingKey || !isDirty}
                  onClick={handleSaveTextKey}
                >
                  <Save className="h-3 w-3" />
                  保存修改
                </Button>
              </div>
            </div>
          )}
        </div>
      );
    }

    if (keyDetail.keyType === 'hash' && Array.isArray(keyDetail.value)) {
      const rows = keyDetail.value as { field: string; value: string }[];
      return (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="grid gap-2 sm:grid-cols-2">
            {renderCollectionSearchBar('键内筛选 Field (HSCAN MATCH)')}
            {!readOnly && (
              <div className="flex gap-1.5">
                <Input
                  value={newField}
                  onChange={(e) => setNewField(e.target.value)}
                  placeholder="Field"
                  className="h-7 w-36 font-mono text-xs"
                />
                <Input
                  value={newVal}
                  onChange={(e) => setNewVal(e.target.value)}
                  placeholder="Value"
                  className="h-7 flex-1 font-mono text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={savingKey || !newField.trim()}
                  onClick={() => {
                    void onMutateCollection({ op: 'hset', field: newField.trim(), value: newVal }).then(
                      () => {
                        setNewField('');
                        setNewVal('');
                      },
                    );
                  }}
                >
                  HSET
                </Button>
                <Button
                  type="button"
                  size="icon"
                  variant="outline"
                  className="h-7 w-7 shrink-0"
                  title="大文本弹窗新增"
                  onClick={() => openEditor({ kind: 'hash', mode: 'add', field: '', value: '' })}
                >
                  <Plus className="h-3.5 w-3.5" />
                </Button>
              </div>
            )}
          </div>

          <div className="min-h-0 flex-1 overflow-auto rounded-md border">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/80 text-muted-foreground backdrop-blur">
                <tr>
                  <th className="w-12 px-2.5 py-1.5 font-medium">#</th>
                  <th className="w-56 px-2.5 py-1.5 font-medium">Field</th>
                  <th className="px-2.5 py-1.5 font-medium">Value</th>
                  <th className="w-24 px-2.5 py-1.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {rows.length === 0 ? (
                  <tr>
                    <td colSpan={4} className="py-8 text-center text-muted-foreground">
                      暂无匹配字段
                    </td>
                  </tr>
                ) : (
                  rows.map((row, idx) => (
                    <tr
                      key={row.field}
                      onDoubleClick={() =>
                        openEditor({
                          kind: 'hash',
                          mode: 'edit',
                          oldField: row.field,
                          field: row.field,
                          value: row.value,
                        })
                      }
                      className="group cursor-pointer hover:bg-muted/30"
                      title="双击编辑"
                    >
                      <td className="px-2.5 py-1.5 text-muted-foreground">{idx + 1}</td>
                      <td className="max-w-[220px] truncate px-2.5 py-1.5 text-foreground" title={row.field}>
                        {row.field}
                      </td>
                      <td className="max-w-md truncate px-2.5 py-1.5 text-muted-foreground" title={row.value}>
                        {row.value}
                      </td>
                      <td className="px-2.5 py-1.5 text-right" onClick={(e) => e.stopPropagation()}>
                        <div className="inline-flex items-center gap-1">
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title={readOnly ? '查看' : '编辑字段'}
                            onClick={() =>
                              openEditor({
                                kind: 'hash',
                                mode: 'edit',
                                oldField: row.field,
                                field: row.field,
                                value: row.value,
                              })
                            }
                          >
                            {readOnly ? <Eye className="h-3 w-3" /> : <Edit3 className="h-3 w-3" />}
                          </button>
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title="复制值"
                            onClick={() => void copyText(row.value, '字段值')}
                          >
                            <Copy className="h-3 w-3" />
                          </button>
                          {!readOnly && (
                            <button
                              type="button"
                              className="rounded p-1 text-destructive hover:bg-destructive/10"
                              title="HDEL 删除"
                              onClick={() =>
                                void onMutateCollection({ op: 'hdel', field: row.field, value: '' })
                              }
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
          {renderPaginationFooter(rows.length)}
        </div>
      );
    }

    if (keyDetail.keyType === 'list' && Array.isArray(keyDetail.value)) {
      const rows = (keyDetail.value as Array<RedisListItem | string>).map((entry, idx) =>
        typeof entry === 'string' ? { index: idx, value: entry } : entry,
      );
      return (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="grid gap-2 sm:grid-cols-2">
            {renderCollectionSearchBar('键内关键词筛选')}
            {!readOnly && (
              <div className="flex gap-1.5">
                <Select
                  value={listPushDir}
                  onChange={(e) => setListPushDir(e.target.value as 'rpush' | 'lpush')}
                  className="h-7 w-24 font-mono text-xs"
                >
                  <option value="rpush">RPUSH</option>
                  <option value="lpush">LPUSH</option>
                </Select>
                <Input
                  value={newVal}
                  onChange={(e) => setNewVal(e.target.value)}
                  placeholder="新元素内容"
                  className="h-7 flex-1 font-mono text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={savingKey}
                  onClick={() => {
                    void onMutateCollection({ op: listPushDir, value: newVal }).then(() => {
                      setNewVal('');
                    });
                  }}
                >
                  插入
                </Button>
                <Button
                  type="button"
                  size="icon"
                  variant="outline"
                  className="h-7 w-7 shrink-0"
                  title="大文本弹窗插入"
                  onClick={() =>
                    openEditor({ kind: 'list', mode: 'add', value: '', position: listPushDir })
                  }
                >
                  <Plus className="h-3.5 w-3.5" />
                </Button>
              </div>
            )}
          </div>

          <div className="min-h-0 flex-1 overflow-auto rounded-md border">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/80 text-muted-foreground backdrop-blur">
                <tr>
                  <th className="w-20 px-2.5 py-1.5 font-medium">Index</th>
                  <th className="px-2.5 py-1.5 font-medium">Value</th>
                  <th className="w-24 px-2.5 py-1.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {rows.length === 0 ? (
                  <tr>
                    <td colSpan={3} className="py-8 text-center text-muted-foreground">
                      暂无匹配元素
                    </td>
                  </tr>
                ) : (
                  rows.map((row) => (
                    <tr
                      key={`${row.index}:${row.value}`}
                      onDoubleClick={() =>
                        openEditor({
                          kind: 'list',
                          mode: 'edit',
                          index: row.index,
                          value: row.value,
                        })
                      }
                      className="cursor-pointer hover:bg-muted/30"
                      title="双击编辑"
                    >
                      <td className="px-2.5 py-1.5 text-muted-foreground">[{row.index}]</td>
                      <td className="max-w-lg truncate px-2.5 py-1.5" title={row.value}>
                        {row.value}
                      </td>
                      <td className="px-2.5 py-1.5 text-right" onClick={(e) => e.stopPropagation()}>
                        <div className="inline-flex items-center gap-1">
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title={readOnly ? '查看' : '编辑 (LSET)'}
                            onClick={() =>
                              openEditor({
                                kind: 'list',
                                mode: 'edit',
                                index: row.index,
                                value: row.value,
                              })
                            }
                          >
                            {readOnly ? <Eye className="h-3 w-3" /> : <Edit3 className="h-3 w-3" />}
                          </button>
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title="复制"
                            onClick={() => void copyText(row.value, '元素值')}
                          >
                            <Copy className="h-3 w-3" />
                          </button>
                          {!readOnly && (
                            <button
                              type="button"
                              className="rounded p-1 text-destructive hover:bg-destructive/10"
                              title="按索引移除此元素"
                              onClick={() =>
                                void onMutateCollection({
                                  op: 'lrem_index',
                                  index: row.index,
                                  value: row.value,
                                })
                              }
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
          {renderPaginationFooter(rows.length)}
        </div>
      );
    }

    if (keyDetail.keyType === 'set' && Array.isArray(keyDetail.value)) {
      const rows = keyDetail.value as string[];
      return (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="grid gap-2 sm:grid-cols-2">
            {renderCollectionSearchBar('键内筛选 Member (SSCAN MATCH)')}
            {!readOnly && (
              <div className="flex gap-1.5">
                <Input
                  value={newVal}
                  onChange={(e) => setNewVal(e.target.value)}
                  placeholder="新成员 (SADD)"
                  className="h-7 flex-1 font-mono text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={savingKey || !newVal}
                  onClick={() => {
                    void onMutateCollection({ op: 'sadd', value: newVal }).then(() => setNewVal(''));
                  }}
                >
                  SADD
                </Button>
                <Button
                  type="button"
                  size="icon"
                  variant="outline"
                  className="h-7 w-7 shrink-0"
                  title="弹窗新增"
                  onClick={() => openEditor({ kind: 'set', mode: 'add', member: '' })}
                >
                  <Plus className="h-3.5 w-3.5" />
                </Button>
              </div>
            )}
          </div>

          <div className="min-h-0 flex-1 overflow-auto rounded-md border">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/80 text-muted-foreground backdrop-blur">
                <tr>
                  <th className="w-16 px-2.5 py-1.5 font-medium">#</th>
                  <th className="px-2.5 py-1.5 font-medium">Member</th>
                  <th className="w-24 px-2.5 py-1.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {rows.length === 0 ? (
                  <tr>
                    <td colSpan={3} className="py-8 text-center text-muted-foreground">
                      暂无匹配成员
                    </td>
                  </tr>
                ) : (
                  rows.map((member, idx) => (
                    <tr
                      key={`${idx}:${member}`}
                      onDoubleClick={() =>
                        openEditor({
                          kind: 'set',
                          mode: 'edit',
                          oldMember: member,
                          member,
                        })
                      }
                      className="cursor-pointer hover:bg-muted/30"
                      title="双击编辑"
                    >
                      <td className="px-2.5 py-1.5 text-muted-foreground">{idx + 1}</td>
                      <td className="max-w-lg truncate px-2.5 py-1.5" title={member}>
                        {member}
                      </td>
                      <td className="px-2.5 py-1.5 text-right" onClick={(e) => e.stopPropagation()}>
                        <div className="inline-flex items-center gap-1">
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title={readOnly ? '查看' : '替换编辑'}
                            onClick={() =>
                              openEditor({
                                kind: 'set',
                                mode: 'edit',
                                oldMember: member,
                                member,
                              })
                            }
                          >
                            {readOnly ? <Eye className="h-3 w-3" /> : <Edit3 className="h-3 w-3" />}
                          </button>
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title="复制"
                            onClick={() => void copyText(member, '成员')}
                          >
                            <Copy className="h-3 w-3" />
                          </button>
                          {!readOnly && (
                            <button
                              type="button"
                              className="rounded p-1 text-destructive hover:bg-destructive/10"
                              title="SREM 移除"
                              onClick={() =>
                                void onMutateCollection({ op: 'srem', value: member })
                              }
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
          {renderPaginationFooter(rows.length)}
        </div>
      );
    }

    if (keyDetail.keyType === 'zset' && Array.isArray(keyDetail.value)) {
      const rawRows = keyDetail.value as { member: string; score: number; scoreText?: string }[];
      const rows =
        zsetSort === 'default'
          ? rawRows
          : [...rawRows].sort((a, b) =>
              zsetSort === 'asc' ? a.score - b.score : b.score - a.score,
            );
      return (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="grid gap-2 sm:grid-cols-2">
            {renderCollectionSearchBar('键内筛选 Member (ZSCAN MATCH)')}
            {!readOnly && (
              <div className="flex gap-1.5">
                <Input
                  value={newField}
                  onChange={(e) => setNewField(e.target.value)}
                  placeholder="Member"
                  className="h-7 flex-1 font-mono text-xs"
                />
                <Input
                  value={newScore}
                  onChange={(e) => setNewScore(e.target.value)}
                  placeholder="Score"
                  className="h-7 w-24 font-mono text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-7 text-xs"
                  disabled={savingKey || !newField.trim()}
                  onClick={() => {
                    void onMutateCollection({
                      op: 'zadd',
                      field: newField.trim(),
                      score: Number(newScore) || 0,
                      value: newField.trim(),
                    }).then(() => {
                      setNewField('');
                    });
                  }}
                >
                  ZADD
                </Button>
                <Button
                  type="button"
                  size="icon"
                  variant="outline"
                  className="h-7 w-7 shrink-0"
                  title="多行弹窗新增"
                  onClick={() => openEditor({ kind: 'zset', mode: 'add', member: '', score: '0' })}
                >
                  <Plus className="h-3.5 w-3.5" />
                </Button>
              </div>
            )}
          </div>

          <div className="min-h-0 flex-1 overflow-auto rounded-md border">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/80 text-muted-foreground backdrop-blur">
                <tr>
                  <th className="w-12 px-2.5 py-1.5 font-medium">#</th>
                  <th className="px-2.5 py-1.5 font-medium">Member</th>
                  <th className="w-32 px-2.5 py-1.5 font-medium">
                    <button
                      type="button"
                      className="inline-flex items-center gap-1 hover:text-foreground"
                      onClick={() =>
                        setZsetSort((s) =>
                          s === 'default' ? 'desc' : s === 'desc' ? 'asc' : 'default',
                        )
                      }
                    >
                      Score
                      <ArrowUpDown className="h-3 w-3" />
                      {zsetSort !== 'default' && (
                        <span className="text-[10px] text-primary">{zsetSort}</span>
                      )}
                    </button>
                  </th>
                  <th className="w-24 px-2.5 py-1.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {rows.length === 0 ? (
                  <tr>
                    <td colSpan={4} className="py-8 text-center text-muted-foreground">
                      暂无匹配成员
                    </td>
                  </tr>
                ) : (
                  rows.map((row, idx) => (
                    <tr
                      key={row.member}
                      onDoubleClick={() =>
                        openEditor({
                          kind: 'zset',
                          mode: 'edit',
                          oldMember: row.member,
                          member: row.member,
                          score: String(row.score),
                        })
                      }
                      className="cursor-pointer hover:bg-muted/30"
                      title="双击编辑"
                    >
                      <td className="px-2.5 py-1.5 text-muted-foreground">{idx + 1}</td>
                      <td className="max-w-lg truncate px-2.5 py-1.5" title={row.member}>
                        {row.member}
                      </td>
                      <td className="px-2.5 py-1.5 text-muted-foreground">
                        {row.scoreText ?? row.score}
                      </td>
                      <td className="px-2.5 py-1.5 text-right" onClick={(e) => e.stopPropagation()}>
                        <div className="inline-flex items-center gap-1">
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title={readOnly ? '查看' : '修改 Score / Member'}
                            onClick={() =>
                              openEditor({
                                kind: 'zset',
                                mode: 'edit',
                                oldMember: row.member,
                                member: row.member,
                                score: String(row.score),
                              })
                            }
                          >
                            {readOnly ? <Eye className="h-3 w-3" /> : <Edit3 className="h-3 w-3" />}
                          </button>
                          <button
                            type="button"
                            className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                            title="复制"
                            onClick={() => void copyText(row.member, '成员')}
                          >
                            <Copy className="h-3 w-3" />
                          </button>
                          {!readOnly && (
                            <button
                              type="button"
                              className="rounded p-1 text-destructive hover:bg-destructive/10"
                              title="ZREM 移除"
                              onClick={() =>
                                void onMutateCollection({
                                  op: 'zrem',
                                  field: row.member,
                                  value: row.member,
                                })
                              }
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
          {renderPaginationFooter(rows.length)}
        </div>
      );
    }

    if (keyDetail.keyType === 'stream' && Array.isArray(keyDetail.value)) {
      const entries = keyDetail.value as RedisStreamEntry[];
      return (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="min-w-[240px] flex-1">
              {renderCollectionSearchBar('筛选消息 ID 或字段内容')}
            </div>
            {!readOnly && (
              <Button
                type="button"
                size="sm"
                className="h-7 text-xs"
                onClick={() =>
                  openEditor({
                    kind: 'stream',
                    mode: 'add',
                    id: '*',
                    fields: [{ field: 'event', value: '' }],
                  })
                }
              >
                <Plus className="h-3 w-3" />
                XADD 追加消息
              </Button>
            )}
          </div>

          <div className="min-h-0 flex-1 overflow-auto rounded-md border">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 border-b bg-muted/80 text-muted-foreground backdrop-blur">
                <tr>
                  <th className="w-48 px-2.5 py-1.5 font-medium">Message ID</th>
                  <th className="px-2.5 py-1.5 font-medium">Fields / Payload</th>
                  <th className="w-24 px-2.5 py-1.5 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y font-mono">
                {entries.length === 0 ? (
                  <tr>
                    <td colSpan={3} className="py-8 text-center text-muted-foreground">
                      暂无 Stream 消息条目
                    </td>
                  </tr>
                ) : (
                  entries.map((entry) => {
                    const idTime = formatStreamIdTime(entry.id);
                    const jsonPayload = JSON.stringify(
                      Object.fromEntries(entry.fields.map((f) => [f.field, f.value])),
                    );
                    return (
                      <tr
                        key={entry.id}
                        onDoubleClick={() =>
                          openEditor({
                            kind: 'stream',
                            mode: 'view',
                            id: entry.id,
                            fields: entry.fields,
                          })
                        }
                        className="cursor-pointer hover:bg-muted/30"
                        title="双击查看字段详情"
                      >
                        <td className="px-2.5 py-1.5 align-top">
                          <div className="font-medium text-foreground">{entry.id}</div>
                          {idTime && (
                            <div className="text-[10px] text-muted-foreground">{idTime}</div>
                          )}
                        </td>
                        <td className="max-w-lg truncate px-2.5 py-1.5 text-muted-foreground" title={jsonPayload}>
                          {jsonPayload}
                        </td>
                        <td className="px-2.5 py-1.5 text-right" onClick={(e) => e.stopPropagation()}>
                          <div className="inline-flex items-center gap-1">
                            <button
                              type="button"
                              className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                              title="查看字段详情"
                              onClick={() =>
                                openEditor({
                                  kind: 'stream',
                                  mode: 'view',
                                  id: entry.id,
                                  fields: entry.fields,
                                })
                              }
                            >
                              <Eye className="h-3 w-3" />
                            </button>
                            <button
                              type="button"
                              className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                              title="复制 JSON"
                              onClick={() => void copyText(jsonPayload, '消息 JSON')}
                            >
                              <Copy className="h-3 w-3" />
                            </button>
                            {!readOnly && (
                              <button
                                type="button"
                                className="rounded p-1 text-destructive hover:bg-destructive/10"
                                title="XDEL 删除"
                                onClick={() =>
                                  void onMutateCollection({
                                    op: 'xdel',
                                    field: entry.id,
                                    value: '',
                                  })
                                }
                              >
                                <Trash2 className="h-3 w-3" />
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          </div>
          {renderPaginationFooter(entries.length)}
        </div>
      );
    }

    return (
      <pre className="overflow-x-auto rounded-md border bg-muted/20 p-3 font-mono text-xs">
        {JSON.stringify(keyDetail.value, null, 2)}
      </pre>
    );
  };

  return (
    <div className="flex min-w-0 flex-1 flex-col gap-3 overflow-hidden p-4">
      {/* Header Meta Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b pb-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          {onMobileBack && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-xs md:hidden"
              onClick={onMobileBack}
            >
              <ArrowLeft className="h-3.5 w-3.5" />
              返回
            </Button>
          )}
          <span
            className={cn(
              'rounded border px-1.5 py-0.5 font-mono text-[10px] uppercase',
              keyTypeBadgeClass(keyDetail.keyType),
            )}
          >
            {keyDetail.keyType}
          </span>
          <code className="max-w-md truncate font-mono text-sm font-semibold" title={keyDetail.key}>
            {keyDetail.key}
          </code>
          {isDirty && (
            <Badge
              variant="outline"
              className="border-amber-500/40 bg-amber-500/10 text-[10px] text-amber-600 dark:text-amber-400"
            >
              ● 未保存
            </Badge>
          )}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="h-6 w-6"
            onClick={() => void copyText(keyDetail.key, 'Key 名')}
            title="复制 Key 名"
          >
            <Copy className="h-3 w-3" />
          </Button>
          {!readOnly && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-1.5 text-[11px] text-muted-foreground"
              onClick={onRenameKey}
              title="重命名 Key (RENAME / RENAMENX)"
            >
              重命名
            </Button>
          )}
          {keyDetail.length !== undefined && keyDetail.length !== null && (
            <Badge variant="outline" className="font-mono text-[10px]">
              len: {keyDetail.length}
            </Badge>
          )}
          {keyDetail.memoryBytes !== undefined && keyDetail.memoryBytes !== null && (
            <Badge variant="outline" className="font-mono text-[10px]" title="MEMORY USAGE">
              mem: {formatBytes(keyDetail.memoryBytes)}
            </Badge>
          )}
          {keyDetail.encoding && (
            <Badge variant="secondary" className="font-mono text-[10px]" title="OBJECT ENCODING">
              {keyDetail.encoding}
            </Badge>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={readOnly}
            onClick={() => {
              setTtlInput(String(liveTtl));
              setTtlOpen(true);
            }}
            className={cn(
              'inline-flex items-center gap-1.5 rounded border px-2 py-0.5 font-mono text-xs transition-colors',
              liveTtl > 0 && liveTtl <= 60
                ? 'border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-400'
                : 'border-border bg-muted/40 text-foreground hover:bg-accent',
            )}
            title={readOnly ? 'TTL 剩余时间' : '点击修改 TTL'}
          >
            <Clock className="h-3 w-3 text-muted-foreground" />
            <span>TTL: {formatTtlHuman(liveTtl)}</span>
          </button>

          <Select
            value={String(autoRefreshSec)}
            onChange={(e) => setAutoRefreshSec(Number(e.target.value))}
            className="h-7 w-24 text-[11px]"
            title="自动刷新间隔"
          >
            <option value="0">刷新: 手动</option>
            <option value="2">每 2s 刷新</option>
            <option value="5">每 5s 刷新</option>
            <option value="10">每 10s 刷新</option>
          </Select>

          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7 text-xs"
            disabled={loadingKey}
            onClick={() => onReloadKey()}
            title="刷新"
          >
            <RefreshCw className={cn('h-3 w-3', loadingKey && 'animate-spin')} />
          </Button>
          {!readOnly && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7 border-destructive/30 bg-destructive/5 text-xs text-destructive hover:bg-destructive hover:text-destructive-foreground"
              onClick={() => onDeleteKey(keyDetail.key)}
            >
              <Trash2 className="h-3 w-3" />
              删除
            </Button>
          )}
        </div>
      </div>

      {/* Main Content */}
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">{renderBody()}</div>

      {/* Quick TTL Modal */}
      <Dialog
        open={ttlOpen}
        onOpenChange={setTtlOpen}
        title={`设置 TTL · ${keyDetail.key}`}
        className="max-w-sm"
      >
        <form
          onSubmit={(e) => {
            e.preventDefault();
            const n = Number(ttlInput);
            if (!Number.isFinite(n)) {
              onNotify('请输入有效整数秒数（-1 表示永不过期）', 'error');
              return;
            }
            void onUpdateTtl(Math.trunc(n)).then(() => setTtlOpen(false));
          }}
          className="space-y-3"
        >
          <div className="flex flex-wrap gap-1.5">
            {TTL_PRESETS.map((p) => (
              <Button
                key={p.value}
                type="button"
                size="sm"
                variant={Number(ttlInput) === p.value ? 'default' : 'outline'}
                className="h-6 px-2 text-[11px]"
                onClick={() => setTtlInput(String(p.value))}
              >
                {p.label}
              </Button>
            ))}
          </div>
          <div className="space-y-1">
            <Label className="text-xs">过期秒数（&lt;0 设为永不过期 PERSIST）</Label>
            <Input
              value={ttlInput}
              onChange={(e) => setTtlInput(e.target.value)}
              className="h-8 font-mono text-xs"
            />
          </div>
          <div className="flex justify-end gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setTtlOpen(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={savingKey}>
              应用 TTL
            </Button>
          </div>
        </form>
      </Dialog>

      {/* Collection Entry Drawer/Modal Editor */}
      <RedisEntryEditorDialog
        open={editorOpen}
        target={editorTarget}
        saving={savingKey}
        readOnly={readOnly}
        onOpenChange={setEditorOpen}
        onNotify={onNotify}
        onSubmit={onMutateCollection}
      />
    </div>
  );
}
