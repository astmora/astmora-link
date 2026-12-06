import * as React from 'react';
import { Copy, Plus, Save, Sparkles, Trash2 } from 'lucide-react';
import type { RedisStreamField } from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { CodeFileEditor } from '../CodeFileEditor';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label } from '../ui/input';

export type EntryEditorTarget =
  | { kind: 'hash'; mode: 'add' | 'edit'; oldField?: string; field: string; value: string }
  | { kind: 'list'; mode: 'add' | 'edit'; index?: number; value: string; position?: 'rpush' | 'lpush' }
  | { kind: 'set'; mode: 'add' | 'edit'; oldMember?: string; member: string }
  | { kind: 'zset'; mode: 'add' | 'edit'; oldMember?: string; member: string; score: string }
  | { kind: 'stream'; mode: 'add' | 'view'; id: string; fields: RedisStreamField[] };

interface RedisEntryEditorDialogProps {
  open: boolean;
  target: EntryEditorTarget | null;
  saving: boolean;
  readOnly?: boolean;
  onOpenChange: (open: boolean) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onSubmit: (payload: {
    op: string;
    field?: string;
    oldField?: string;
    score?: number;
    index?: number;
    value: unknown;
  }) => Promise<void>;
}

type InspectViewMode = 'raw' | 'base64' | 'hex';

function tryDecodeBase64Text(raw: string): string {
  try {
    const cleaned = raw.replace(/\s+/g, '');
    const bin = atob(cleaned);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) {
      bytes[i] = bin.charCodeAt(i);
    }
    return new TextDecoder('utf-8', { fatal: false }).decode(bytes);
  } catch {
    return '[当前内容不是有效的 Base64 字符串]';
  }
}

function formatHexPreview(raw: string): string {
  const bytes = new TextEncoder().encode(raw);
  const limit = Math.min(bytes.length, 32 * 1024);
  const lines: string[] = [];
  for (let offset = 0; offset < limit; offset += 16) {
    const slice = bytes.subarray(offset, Math.min(offset + 16, limit));
    let hexPart = '';
    let asciiPart = '';
    for (let i = 0; i < 16; i += 1) {
      if (i === 8) hexPart += ' ';
      if (i < slice.length) {
        const b = slice[i];
        hexPart += `${b.toString(16).padStart(2, '0')} `;
        asciiPart += b >= 32 && b <= 126 ? String.fromCharCode(b) : '.';
      } else {
        hexPart += '   ';
      }
    }
    lines.push(`${offset.toString(16).padStart(8, '0')}  ${hexPart} |${asciiPart}|`);
  }
  if (bytes.length > limit) {
    lines.push(`... (共 ${bytes.length} 字节，仅预览前 ${limit} 字节)`);
  }
  return lines.join('\n') || '(empty)';
}

function looksLikeJson(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed.startsWith('{') && !trimmed.startsWith('[')) return false;
  try {
    JSON.parse(trimmed);
    return true;
  } catch {
    return false;
  }
}

export function RedisEntryEditorDialog({
  open,
  target,
  saving,
  readOnly,
  onOpenChange,
  onNotify,
  onSubmit,
}: RedisEntryEditorDialogProps) {
  const [fieldStr, setFieldStr] = React.useState('');
  const [valStr, setValStr] = React.useState('');
  const [scoreStr, setScoreStr] = React.useState('0');
  const [jsonMode, setJsonMode] = React.useState(false);
  const [inspectView, setInspectView] = React.useState<InspectViewMode>('raw');
  const [streamPairs, setStreamPairs] = React.useState<RedisStreamField[]>([
    { field: '', value: '' },
  ]);

  React.useEffect(() => {
    if (!target || !open) return;
    setInspectView('raw');
    if (target.kind === 'hash') {
      setFieldStr(target.field);
      setValStr(target.value);
      setJsonMode(looksLikeJson(target.value));
    } else if (target.kind === 'list') {
      setValStr(target.value);
      setJsonMode(looksLikeJson(target.value));
    } else if (target.kind === 'set') {
      setValStr(target.member);
      setJsonMode(looksLikeJson(target.member));
    } else if (target.kind === 'zset') {
      setFieldStr(target.member);
      setScoreStr(target.score);
      setJsonMode(looksLikeJson(target.member));
    } else if (target.kind === 'stream') {
      setFieldStr(target.id || '*');
      setStreamPairs(
        target.fields.length > 0 ? target.fields.map((f) => ({ ...f })) : [{ field: '', value: '' }],
      );
    }
  }, [target, open]);

  if (!target) return null;

  const isStreamView = target.kind === 'stream' && target.mode === 'view';
  const activeEditorText = target.kind === 'zset' ? fieldStr : valStr;
  const setActiveEditorText = (next: string) => {
    if (target.kind === 'zset') setFieldStr(next);
    else setValStr(next);
  };

  const previewText =
    inspectView === 'base64'
      ? tryDecodeBase64Text(activeEditorText)
      : inspectView === 'hex'
        ? formatHexPreview(activeEditorText)
        : activeEditorText;

  const title =
    target.kind === 'hash'
      ? target.mode === 'add'
        ? '新增 Hash 字段'
        : `编辑 Hash 字段 · ${target.oldField ?? target.field}`
      : target.kind === 'list'
        ? target.mode === 'add'
          ? '新增 List 元素'
          : `编辑 List [${target.index ?? 0}]`
        : target.kind === 'set'
          ? target.mode === 'add'
            ? '新增 Set 成员'
            : '编辑 Set 成员'
          : target.kind === 'zset'
            ? target.mode === 'add'
              ? '新增 ZSet 成员'
              : '编辑 ZSet 成员'
            : target.mode === 'view'
              ? `Stream 条目详情 · ${target.id}`
              : '新增 Stream 消息 (XADD)';

  const handleFormatJson = () => {
    try {
      const parsed = JSON.parse(activeEditorText);
      setActiveEditorText(JSON.stringify(parsed, null, 2));
      setJsonMode(true);
      setInspectView('raw');
    } catch {
      onNotify('当前内容不是合法 JSON', 'error');
    }
  };

  const handleMinifyJson = () => {
    try {
      const parsed = JSON.parse(activeEditorText);
      setActiveEditorText(JSON.stringify(parsed));
      setInspectView('raw');
    } catch {
      onNotify('当前内容不是合法 JSON', 'error');
    }
  };

  const handleCopy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      onNotify('已复制到剪贴板');
    } catch {
      onNotify('复制失败', 'error');
    }
  };

  const handleSave = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (readOnly || isStreamView) return;

    if (target.kind === 'hash') {
      const f = fieldStr.trim();
      if (!f) {
        onNotify('Field 不能为空', 'error');
        return;
      }
      const renamed = target.mode === 'edit' && target.oldField && target.oldField !== f;
      await onSubmit({
        op: renamed ? 'hrename' : 'hset',
        field: f,
        oldField: renamed ? target.oldField : undefined,
        value: valStr,
      });
      onOpenChange(false);
      return;
    }

    if (target.kind === 'list') {
      if (target.mode === 'edit') {
        await onSubmit({
          op: 'lset',
          index: target.index,
          value: valStr,
        });
      } else {
        await onSubmit({
          op: target.position ?? 'rpush',
          value: valStr,
        });
      }
      onOpenChange(false);
      return;
    }

    if (target.kind === 'set') {
      if (!valStr) {
        onNotify('成员不能为空', 'error');
        return;
      }
      if (target.mode === 'edit' && target.oldMember !== undefined) {
        await onSubmit({
          op: 'sreplace',
          oldField: target.oldMember,
          value: valStr,
        });
      } else {
        await onSubmit({
          op: 'sadd',
          value: valStr,
        });
      }
      onOpenChange(false);
      return;
    }

    if (target.kind === 'zset') {
      const member = fieldStr;
      const score = Number(scoreStr);
      if (!member.trim()) {
        onNotify('Member 不能为空', 'error');
        return;
      }
      if (!Number.isFinite(score)) {
        onNotify('Score 必须是有效数字', 'error');
        return;
      }
      const renamed =
        target.mode === 'edit' && target.oldMember !== undefined && target.oldMember !== member;
      await onSubmit({
        op: renamed ? 'zreplace' : 'zadd',
        field: member,
        oldField: renamed ? target.oldMember : undefined,
        score,
        value: member,
      });
      onOpenChange(false);
      return;
    }

    if (target.kind === 'stream') {
      const validPairs = streamPairs.filter((p) => p.field.trim().length > 0);
      if (validPairs.length === 0) {
        onNotify('请至少填写一个 Field / Value 对', 'error');
        return;
      }
      await onSubmit({
        op: 'xadd',
        field: fieldStr.trim() || '*',
        value: validPairs.map((p) => ({ field: p.field.trim(), value: p.value })),
      });
      onOpenChange(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={title} className="max-w-2xl">
      <form onSubmit={(e) => void handleSave(e)} className="space-y-3">
        {target.kind === 'hash' && (
          <div className="space-y-1">
            <Label className="text-xs">Field 名称</Label>
            <Input
              value={fieldStr}
              onChange={(e) => setFieldStr(e.target.value)}
              disabled={readOnly}
              placeholder="field_name"
              className="h-8 font-mono text-xs"
              required
            />
          </div>
        )}

        {target.kind === 'zset' && (
          <div className="space-y-1">
            <Label className="text-xs">Score 分值</Label>
            <Input
              value={scoreStr}
              onChange={(e) => setScoreStr(e.target.value)}
              disabled={readOnly}
              className="h-8 w-48 font-mono text-xs"
              required
            />
          </div>
        )}

        {target.kind === 'stream' ? (
          <div className="space-y-3">
            <div className="space-y-1">
              <Label className="text-xs">消息 ID（* 为服务端自动生成）</Label>
              <Input
                value={fieldStr}
                onChange={(e) => setFieldStr(e.target.value)}
                disabled={isStreamView || readOnly}
                className="h-8 font-mono text-xs"
              />
            </div>
            <div className="space-y-2">
              <div className="flex items-center justify-between">
                <Label className="text-xs">字段列表</Label>
                {!isStreamView && !readOnly && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => setStreamPairs((p) => [...p, { field: '', value: '' }])}
                  >
                    <Plus className="h-3 w-3" />
                    增加字段
                  </Button>
                )}
              </div>
              <div className="max-h-72 space-y-1.5 overflow-y-auto pr-1">
                {streamPairs.map((pair, idx) => (
                  <div key={idx} className="flex items-center gap-2">
                    <Input
                      value={pair.field}
                      disabled={isStreamView || readOnly}
                      onChange={(e) =>
                        setStreamPairs((prev) =>
                          prev.map((row, i) => (i === idx ? { ...row, field: e.target.value } : row)),
                        )
                      }
                      placeholder="field"
                      className="h-7 w-40 font-mono text-xs"
                    />
                    <Input
                      value={pair.value}
                      disabled={isStreamView || readOnly}
                      onChange={(e) =>
                        setStreamPairs((prev) =>
                          prev.map((row, i) => (i === idx ? { ...row, value: e.target.value } : row)),
                        )
                      }
                      placeholder="value"
                      className="h-7 flex-1 font-mono text-xs"
                    />
                    {isStreamView ? (
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7"
                        onClick={() => void handleCopy(pair.value)}
                        title="复制值"
                      >
                        <Copy className="h-3 w-3" />
                      </Button>
                    ) : (
                      streamPairs.length > 1 && (
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="h-7 w-7 text-destructive"
                          onClick={() =>
                            setStreamPairs((prev) => prev.filter((_, i) => i !== idx))
                          }
                        >
                          <Trash2 className="h-3 w-3" />
                        </Button>
                      )
                    )}
                  </div>
                ))}
              </div>
            </div>
          </div>
        ) : (
          <div className="space-y-1.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <Label className="text-xs">
                  {target.kind === 'set' || target.kind === 'zset' ? 'Member 内容' : 'Value 内容'}
                </Label>
                <div className="flex items-center rounded bg-muted/60 p-0.5 text-[10.5px]">
                  {(
                    [
                      { id: 'raw', label: '原始编辑' },
                      { id: 'base64', label: 'Base64 预览' },
                      { id: 'hex', label: 'Hex 预览' },
                    ] as const
                  ).map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      onClick={() => setInspectView(m.id)}
                      className={cn(
                        'rounded px-1.5 py-0.5 transition-colors',
                        inspectView === m.id
                          ? 'bg-background font-medium text-foreground shadow-sm'
                          : 'text-muted-foreground hover:text-foreground',
                      )}
                    >
                      {m.label}
                    </button>
                  ))}
                </div>
              </div>
              <div className="flex items-center gap-1">
                {inspectView === 'raw' && (
                  <>
                    <Button
                      type="button"
                      size="sm"
                      variant={jsonMode ? 'secondary' : 'ghost'}
                      className="h-6 px-2 text-[11px]"
                      onClick={() => setJsonMode((v) => !v)}
                    >
                      JSON 高亮
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      className="h-6 px-2 text-[11px]"
                      onClick={handleFormatJson}
                    >
                      <Sparkles className="h-3 w-3" />
                      格式化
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
                  onClick={() => void handleCopy(previewText)}
                >
                  <Copy className="h-3 w-3" />
                  复制
                </Button>
              </div>
            </div>

            {inspectView === 'raw' ? (
              <CodeFileEditor
                filename={jsonMode ? 'entry.json' : 'entry.txt'}
                value={activeEditorText}
                hideFormatButton
                onChange={(next) => {
                  if (!readOnly) setActiveEditorText(next);
                }}
                onSave={() => void handleSave()}
                className="h-[300px]"
              />
            ) : (
              <pre className="h-[300px] overflow-auto rounded-md border bg-muted/25 dark:bg-[#14171d] p-3 font-mono text-xs leading-5 text-foreground">
                {previewText}
              </pre>
            )}
          </div>
        )}

        <div className="flex items-center justify-end gap-2 pt-2">
          {isStreamView && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() =>
                void handleCopy(
                  JSON.stringify(
                    Object.fromEntries(streamPairs.map((p) => [p.field, p.value])),
                    null,
                    2,
                  ),
                )
              }
            >
              <Copy className="h-3.5 w-3.5" />
              复制为 JSON
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            onClick={() => onOpenChange(false)}
          >
            {isStreamView ? '关闭' : '取消'}
          </Button>
          {!isStreamView && !readOnly && (
            <Button type="submit" size="sm" className="h-8 text-xs" disabled={saving}>
              <Save className="h-3.5 w-3.5" />
              保存
            </Button>
          )}
        </div>
      </form>
    </Dialog>
  );
}
