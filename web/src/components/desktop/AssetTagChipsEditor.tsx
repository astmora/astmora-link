import { useEffect, useMemo, useRef, useState } from 'react';
import { Check, Hash, Loader2, Plus, Tag, X } from 'lucide-react';
import { assetsApi } from '../../lib/assetsApi';
import {
  assetHasTag,
  getTagColorStyle,
  mergeTags,
  parseTagInput,
  removeTagFromList,
  type TagSummary,
} from '../../lib/tagsHelper';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label } from '../ui/input';
import type { DesktopAssetSummary } from './types';

interface AssetTagChipsEditorProps {
  asset: DesktopAssetSummary;
  allTags: TagSummary[];
  accessKey: string;
  readOnly?: boolean;
  activeTagFilter?: string | null;
  onChanged: () => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onSelectTagFilter?: (tag: string) => void;
}

export function AssetTagChipsEditor({
  asset,
  allTags,
  accessKey,
  readOnly = false,
  activeTagFilter,
  onChanged,
  onNotify,
  onSelectTagFilter,
}: AssetTagChipsEditorProps) {
  const [pickerOpen, setPickerOpen] = useState(false);
  const [quickInput, setQuickInput] = useState('');
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const pickerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!pickerOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) {
        setPickerOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setPickerOpen(false);
    };
    document.addEventListener('mousedown', onDocClick);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [pickerOpen]);

  const assetTags = useMemo(
    () => (Array.isArray(asset.tags) ? asset.tags.map((t) => t.trim()).filter(Boolean) : []),
    [asset.tags],
  );

  async function saveTags(nextTags: string[], key: string, successMessage: string) {
    if (readOnly) return;
    setBusyKey(key);
    try {
      await assetsApi.update(accessKey, asset.id, { tags: nextTags });
      onNotify(successMessage);
      await onChanged();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setBusyKey(null);
    }
  }

  async function toggleTag(tag: string) {
    const exists = assetHasTag(asset, tag);
    const next = exists ? removeTagFromList(assetTags, tag) : mergeTags(assetTags, [tag]);
    await saveTags(
      next,
      `tag:${tag.toLowerCase()}`,
      exists ? `已移除标签 #${tag}` : `已添加标签 #${tag}`,
    );
  }

  async function handleQuickAdd(e: React.FormEvent) {
    e.preventDefault();
    const parsed = parseTagInput(quickInput);
    if (parsed.length === 0 || readOnly) return;
    const next = mergeTags(assetTags, parsed);
    if (next.length === assetTags.length) {
      setQuickInput('');
      return;
    }
    setQuickInput('');
    await saveTags(
      next,
      '__create__',
      parsed.length === 1
        ? `已添加标签 #${parsed[0]}`
        : `已添加 ${parsed.length} 个标签`,
    );
  }

  const filteredSuggestions = useMemo(() => {
    const q = quickInput.trim().replace(/^#+/, '').toLowerCase();
    if (!q) return allTags;
    return allTags.filter((item) => item.tag.toLowerCase().includes(q));
  }, [allTags, quickInput]);

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[11px] font-medium text-muted-foreground">资产标签</span>
        {!readOnly && (
          <div ref={pickerRef} className="relative">
            <button
              type="button"
              onClick={() => setPickerOpen((v) => !v)}
              className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px] font-medium text-primary transition-colors hover:bg-primary/10"
            >
              <Plus className="h-3 w-3" />
              <span>添加标签</span>
            </button>
            {pickerOpen && (
              <div className="absolute right-0 top-6 z-50 w-60 rounded-lg border border-border bg-popover p-2 text-xs text-popover-foreground shadow-xl">
                <div className="mb-1.5 flex items-center justify-between px-1 text-[10.5px] font-medium text-muted-foreground">
                  <span>选择或新建标签</span>
                  <span className="font-mono">{assetTags.length}/32</span>
                </div>
                <div className="max-h-44 space-y-0.5 overflow-y-auto">
                  {filteredSuggestions.length === 0 ? (
                    <div className="px-2 py-2 text-center text-[11px] text-muted-foreground">
                      {allTags.length === 0
                        ? '暂无常用标签，在下方输入创建'
                        : '无匹配标签，回车直接创建'}
                    </div>
                  ) : (
                    filteredSuggestions.map((item) => {
                      const active = assetHasTag(asset, item.tag);
                      const style = getTagColorStyle(item.tag);
                      const key = `tag:${item.tag.toLowerCase()}`;
                      return (
                        <button
                          key={item.tag}
                          type="button"
                          disabled={busyKey !== null}
                          onClick={() => void toggleTag(item.tag)}
                          className={cn(
                            'flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent disabled:opacity-60',
                            active && 'bg-primary/[0.08]',
                          )}
                        >
                          <span
                            className={cn(
                              'flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded border',
                              active
                                ? 'border-primary bg-primary text-primary-foreground'
                                : 'border-border bg-background',
                            )}
                          >
                            {busyKey === key ? (
                              <Loader2 className="h-2.5 w-2.5 animate-spin" />
                            ) : active ? (
                              <Check className="h-2.5 w-2.5" />
                            ) : null}
                          </span>
                          <span className={cn('h-2 w-2 shrink-0 rounded-full', style.dot)} />
                          <span className="min-w-0 flex-1 truncate">#{item.tag}</span>
                          <span className="font-mono text-[10px] text-muted-foreground">
                            {item.total}
                          </span>
                        </button>
                      );
                    })
                  )}
                </div>
                <form
                  onSubmit={(e) => void handleQuickAdd(e)}
                  className="mt-2 flex items-center gap-1 border-t border-border/70 pt-2"
                >
                  <Input
                    value={quickInput}
                    onChange={(e) => setQuickInput(e.target.value)}
                    placeholder="输入标签名回车（支持空格分隔）…"
                    className="h-7 flex-1 text-[11px]"
                    maxLength={64}
                    autoFocus
                  />
                  <Button
                    type="submit"
                    size="sm"
                    variant="secondary"
                    className="h-7 shrink-0 px-2 text-[11px]"
                    disabled={!quickInput.trim() || busyKey !== null}
                  >
                    {busyKey === '__create__' ? (
                      <Loader2 className="h-3 w-3 animate-spin" />
                    ) : (
                      <Tag className="h-3 w-3" />
                    )}
                  </Button>
                </form>
              </div>
            )}
          </div>
        )}
      </div>

      {assetTags.length === 0 ? (
        <div className="text-[11px] text-muted-foreground/75">
          暂无标签{readOnly ? '' : '，可点击右上角快速打标'}
        </div>
      ) : (
        <div className="flex flex-wrap gap-1.5">
          {assetTags.map((tag) => {
            const style = getTagColorStyle(tag);
            const isActiveFilter =
              Boolean(activeTagFilter) &&
              activeTagFilter!.toLowerCase() === tag.toLowerCase();
            return (
              <span
                key={tag}
                className={cn(
                  'inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] font-medium transition-colors',
                  isActiveFilter ? style.activeBadge : style.badge,
                )}
              >
                <Hash className="h-2.5 w-2.5 shrink-0 opacity-75" />
                <button
                  type="button"
                  onClick={() => onSelectTagFilter?.(tag)}
                  className={cn(
                    'max-w-[130px] truncate',
                    onSelectTagFilter && 'hover:underline',
                  )}
                  title={`点击筛选带 #${tag} 标签的资产`}
                >
                  {tag}
                </button>
                {!readOnly && (
                  <button
                    type="button"
                    disabled={busyKey !== null}
                    onClick={() => void toggleTag(tag)}
                    title={`移除标签 #${tag}`}
                    className="ml-0.5 rounded-sm p-0.5 opacity-65 transition-opacity hover:bg-black/10 hover:opacity-100 dark:hover:bg-white/10"
                  >
                    <X className="h-2.5 w-2.5" />
                  </button>
                )}
              </span>
            );
          })}
        </div>
      )}
    </div>
  );
}

interface QuickTagDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  targetCount: number;
  allTags: TagSummary[];
  onSubmit: (tags: string[]) => Promise<void> | void;
}

export function QuickTagDialog({
  open,
  onOpenChange,
  targetCount,
  allTags,
  onSubmit,
}: QuickTagDialogProps) {
  const [input, setInput] = useState('');
  const [picked, setPicked] = useState<string[]>([]);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!open) return;
    setInput('');
    setPicked([]);
    setSubmitting(false);
  }, [open]);

  const togglePicked = (tag: string) => {
    setPicked((prev) =>
      prev.some((x) => x.toLowerCase() === tag.toLowerCase())
        ? prev.filter((x) => x.toLowerCase() !== tag.toLowerCase())
        : [...prev, tag],
    );
  };

  async function handleFormSubmit(e: React.FormEvent) {
    e.preventDefault();
    const combined = mergeTags(picked, parseTagInput(input));
    if (combined.length === 0) return;
    setSubmitting(true);
    try {
      await onSubmit(combined);
      onOpenChange(false);
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      testId="dialog-assets-quick-tag"
      title={targetCount > 1 ? `为 ${targetCount} 项资产打标签` : '为资产添加标签'}
      description="支持一次添加多个标签（用空格或逗号分隔），也可以直接点选已有常用标签。"
      className="max-w-md"
    >
      <form onSubmit={(e) => void handleFormSubmit(e)} className="space-y-3.5 text-xs">
        <div className="space-y-1.5">
          <Label htmlFor="quick-tag-input" className="text-xs">
            新标签名称
          </Label>
          <Input
            id="quick-tag-input"
            value={input}
            onChange={(e) => setInput(e.target.value)}
            placeholder="例如：生产 香港 gpu（空格或逗号分隔）"
            className="h-8 text-xs"
            maxLength={128}
            disabled={submitting}
            autoFocus
          />
        </div>

        {allTags.length > 0 && (
          <div className="space-y-1.5">
            <Label className="text-xs text-muted-foreground">快捷选择已有标签</Label>
            <div className="flex max-h-36 flex-wrap gap-1.5 overflow-y-auto rounded-md border border-border/70 bg-muted/20 p-2">
              {allTags.map((item) => {
                const active = picked.some(
                  (x) => x.toLowerCase() === item.tag.toLowerCase(),
                );
                const style = getTagColorStyle(item.tag);
                return (
                  <button
                    key={item.tag}
                    type="button"
                    onClick={() => togglePicked(item.tag)}
                    className={cn(
                      'inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] font-medium transition-colors',
                      active
                        ? style.activeBadge
                        : 'border-border/75 bg-background text-muted-foreground hover:bg-accent hover:text-foreground',
                    )}
                  >
                    <Hash className="h-2.5 w-2.5 opacity-75" />
                    <span>{item.tag}</span>
                  </button>
                );
              })}
            </div>
          </div>
        )}

        <div className="flex justify-end gap-2 border-t border-border/70 pt-3">
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-8 text-xs"
            disabled={submitting}
            data-testid="assets-tag-cancel"
            onClick={() => onOpenChange(false)}
          >
            取消
          </Button>
          <Button
            type="submit"
            size="sm"
            className="h-8 text-xs"
            data-testid="assets-tag-confirm"
            disabled={submitting || (picked.length === 0 && !input.trim())}
          >
            {submitting && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
            确认打标
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

