import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  FolderPlus,
  Loader2,
  Plus,
  Search,
  Tag,
  X,
} from 'lucide-react';
import {
  GROUP_COLOR_PRESETS,
  getGroupColorStyle,
  groupsApi,
  isUserGroup,
  type AssetGroupSummary,
} from '../../lib/groupsApi';
import { cn } from '../../lib/utils';
import { AssetPlatformIcon } from '../PlatformIcons';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label } from '../ui/input';
import type { DesktopAssetSummary } from './types';

interface GroupEditorDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  accessKey: string;
  editingGroup: AssetGroupSummary | null;
  initialAssetIds?: string[];
  assets: DesktopAssetSummary[];
  onSaved: (group: AssetGroupSummary) => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function GroupEditorDialog({
  open,
  onOpenChange,
  accessKey,
  editingGroup,
  initialAssetIds,
  assets,
  onSaved,
  onNotify,
}: GroupEditorDialogProps) {
  const [name, setName] = useState('');
  const [color, setColor] = useState('blue');
  const [description, setDescription] = useState('');
  const [selectedAssetIds, setSelectedAssetIds] = useState<string[]>([]);
  const [memberSearch, setMemberSearch] = useState('');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!open) return;
    if (editingGroup) {
      setName(editingGroup.name);
      setColor(editingGroup.color || 'blue');
      setDescription(editingGroup.description || '');
      setSelectedAssetIds(editingGroup.asset_ids || []);
    } else {
      setName('');
      setColor('blue');
      setDescription('');
      setSelectedAssetIds(initialAssetIds ? [...initialAssetIds] : []);
    }
    setMemberSearch('');
  }, [open, editingGroup, initialAssetIds]);

  const filteredAssets = useMemo(() => {
    const q = memberSearch.trim().toLowerCase();
    if (!q) return assets;
    return assets.filter(
      (a) =>
        a.name.toLowerCase().includes(q) ||
        (a.alias || '').toLowerCase().includes(q) ||
        (a.virtual_ip || '').toLowerCase().includes(q) ||
        (a.target_host || '').toLowerCase().includes(q) ||
        a.kind.toLowerCase().includes(q),
    );
  }, [assets, memberSearch]);

  const toggleAsset = (id: string) => {
    setSelectedAssetIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  };

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = name.trim();
    if (!trimmed) return;
    setSubmitting(true);
    let mutated = false;
    let saved: AssetGroupSummary | null = null;
    try {
      if (editingGroup) {
        mutated = true;
        saved = await groupsApi.update(accessKey, editingGroup.id, {
          name: trimmed,
          color,
          description: description.trim(),
        });
        const prevIds = new Set(editingGroup.asset_ids || []);
        const nextIds = new Set(selectedAssetIds);
        const toAdd = selectedAssetIds.filter((id) => !prevIds.has(id));
        const toRemove = (editingGroup.asset_ids || []).filter((id) => !nextIds.has(id));
        if (toAdd.length > 0) {
          await groupsApi.attachAssets(accessKey, editingGroup.id, toAdd);
        }
        for (const rid of toRemove) {
          await groupsApi.detachAsset(accessKey, editingGroup.id, rid);
        }
        onNotify(`已更新分组「${saved.name}」`);
      } else {
        mutated = true;
        saved = await groupsApi.create(accessKey, {
          name: trimmed,
          topology: 'isolated',
          color,
          description: description.trim(),
          asset_ids: selectedAssetIds,
        });
        onNotify(`已创建分组「${saved.name}」`);
      }
      onOpenChange(false);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      if (mutated && (saved || editingGroup)) {
        try {
          await onSaved(saved ?? editingGroup!);
        } catch {
          // ignore refresh errors
        }
      }
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      testId={editingGroup ? 'dialog-groups-edit' : 'dialog-groups-new'}
      title={editingGroup ? `编辑分组 · ${editingGroup.name}` : '新建资产分组'}
      description="资产可同时属于多个分组，用于分类管理、快速筛选、批量运维与绑定策略作用域。"
      className="max-w-xl"
    >
      <form onSubmit={(e) => void handleSubmit(e)} className="space-y-4 text-xs">
        <div className="space-y-1.5">
          <Label htmlFor="asset-grp-name" className="text-xs">
            分组名称
          </Label>
          <Input
            id="asset-grp-name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="例如：生产环境 / 家庭设备 / 数据库"
            className="h-8 text-xs"
            maxLength={64}
            disabled={submitting}
            autoFocus
            required
          />
        </div>

        <div className="space-y-1.5">
          <Label className="text-xs">标识色</Label>
          <div className="flex flex-wrap items-center gap-2">
            {GROUP_COLOR_PRESETS.map((preset) => {
              const active = color === preset.id;
              return (
                <button
                  key={preset.id}
                  type="button"
                  onClick={() => setColor(preset.id)}
                  className={cn(
                    'inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] transition-colors',
                    active
                      ? 'border-primary bg-primary/10 font-medium text-foreground ring-1 ring-primary/30'
                      : 'border-border/70 bg-card text-muted-foreground hover:bg-accent hover:text-foreground',
                  )}
                >
                  <span className={cn('h-2.5 w-2.5 rounded-full', preset.dot)} />
                  <span>{preset.label}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="space-y-1.5">
          <Label htmlFor="asset-grp-desc" className="text-xs">
            备注说明（可选）
          </Label>
          <Input
            id="asset-grp-desc"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="例如：核心业务集群，受生产只读策略保护"
            className="h-8 text-xs"
            maxLength={256}
          />
        </div>

        {assets.length > 0 && (
          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <Label className="text-xs">
                分组成员（已选 {selectedAssetIds.length}/{assets.length}）
              </Label>
              <div className="flex items-center gap-2 text-[11px]">
                <button
                  type="button"
                  onClick={() =>
                    setSelectedAssetIds((prev) =>
                      Array.from(new Set([...prev, ...filteredAssets.map((a) => a.id)])),
                    )
                  }
                  className="text-primary hover:underline"
                >
                  全选当前
                </button>
                {selectedAssetIds.length > 0 && (
                  <button
                    type="button"
                    onClick={() => setSelectedAssetIds([])}
                    className="text-muted-foreground hover:text-foreground hover:underline"
                  >
                    清空
                  </button>
                )}
              </div>
            </div>
            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-muted-foreground/70" />
              <Input
                value={memberSearch}
                onChange={(e) => setMemberSearch(e.target.value)}
                placeholder="筛选要加入的资产…"
                className="h-7.5 pl-8 text-xs"
              />
            </div>
            <div className="max-h-48 divide-y divide-border/50 overflow-y-auto rounded-md border border-border/80 bg-card/60">
              {filteredAssets.length === 0 ? (
                <div className="p-4 text-center text-[11px] text-muted-foreground">
                  没有匹配的资产
                </div>
              ) : (
                filteredAssets.map((a) => {
                  const checked = selectedAssetIds.includes(a.id);
                  return (
                    <label
                      key={a.id}
                      className={cn(
                        'flex cursor-pointer items-center gap-2.5 px-2.5 py-1.5 transition-colors hover:bg-accent/50',
                        checked && 'bg-primary/[0.06]',
                      )}
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => toggleAsset(a.id)}
                        className="h-3.5 w-3.5 rounded border-border accent-primary"
                      />
                      <AssetPlatformIcon
                        platform={a.host_platform}
                        kind={a.kind}
                        isPrimaryNode={a.is_primary_node}
                        className="h-3.5 w-3.5 shrink-0"
                        colored
                      />
                      <span className="min-w-0 flex-1 truncate font-medium text-foreground">
                        {a.name}
                      </span>
                      <span className="shrink-0 font-mono text-[10.5px] text-muted-foreground">
                        {a.virtual_ip || a.target_host || a.kind}
                      </span>
                      <span
                        className={cn(
                          'h-1.5 w-1.5 shrink-0 rounded-full',
                          a.online ? 'bg-emerald-500' : 'bg-muted-foreground/40',
                        )}
                      />
                    </label>
                  );
                })
              )}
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
            data-testid="groups-cancel"
            onClick={() => onOpenChange(false)}
          >
            取消
          </Button>
          <Button
            type="submit"
            size="sm"
            className="h-8 text-xs"
            data-testid="groups-save"
            disabled={submitting}
          >
            {submitting && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
            {editingGroup ? '保存分组' : '创建分组'}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

interface DeleteGroupDialogProps {
  group: AssetGroupSummary | null;
  onOpenChange: (open: boolean) => void;
  accessKey: string;
  onDeleted: (groupId: string) => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function DeleteGroupDialog({
  group,
  onOpenChange,
  accessKey,
  onDeleted,
  onNotify,
}: DeleteGroupDialogProps) {
  const [busy, setBusy] = useState(false);

  async function handleConfirm() {
    if (!group) return;
    setBusy(true);
    try {
      await groupsApi.remove(accessKey, group.id);
      onNotify(`已删除分组「${group.name}」`);
      await onDeleted(group.id);
      onOpenChange(false);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={Boolean(group)}
      onOpenChange={onOpenChange}
      testId="dialog-groups-delete"
      title={group ? `删除分组「${group.name}」` : '删除分组'}
      className="max-w-md"
    >
      {group && (
        <div className="space-y-4 text-xs">
          <p className="leading-relaxed text-muted-foreground">
            确定要删除分组 <strong className="text-foreground">{group.name}</strong>（当前包含{' '}
            <strong className="text-foreground">{group.asset_count}</strong> 个资产）吗？
            删除分组只会移除分组关系，<strong className="text-foreground">不会删除任何资产</strong>。
          </p>
          <div className="flex justify-end gap-2 border-t border-border/70 pt-3">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              disabled={busy}
              data-testid="groups-delete-cancel"
              onClick={() => onOpenChange(false)}
            >
              取消
            </Button>
            <Button
              type="button"
              size="sm"
              variant="destructive"
              className="h-8 text-xs"
              disabled={busy}
              data-testid="groups-delete-confirm"
              onClick={() => void handleConfirm()}
            >
              {busy && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
              确认删除
            </Button>
          </div>
        </div>
      )}
    </Dialog>
  );
}

interface AssetGroupChipsEditorProps {
  asset: DesktopAssetSummary;
  groups: AssetGroupSummary[];
  accessKey: string;
  readOnly?: boolean;
  onChanged: () => Promise<void> | void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onSelectGroupFilter?: (groupId: string) => void;
}

export function AssetGroupChipsEditor({
  asset,
  groups,
  accessKey,
  readOnly = false,
  onChanged,
  onNotify,
  onSelectGroupFilter,
}: AssetGroupChipsEditorProps) {
  const [pickerOpen, setPickerOpen] = useState(false);
  const [quickName, setQuickName] = useState('');
  const [busyId, setBusyId] = useState<string | null>(null);
  const pickerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!pickerOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) {
        setPickerOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setPickerOpen(false);
      }
    };
    document.addEventListener('mousedown', onDocClick);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [pickerOpen]);

  const visibleGroups = useMemo(() => groups.filter(isUserGroup), [groups]);

  const assetGroups = useMemo(() => {
    const byId = visibleGroups.filter((g) => g.asset_ids.includes(asset.id));
    if (byId.length > 0) return byId;
    const names = new Set((asset.groups || []).map((n) => n.toLowerCase()));
    return visibleGroups.filter((g) => names.has(g.name.toLowerCase()));
  }, [visibleGroups, asset.id, asset.groups]);

  const memberGroupIds = useMemo(() => new Set(assetGroups.map((g) => g.id)), [assetGroups]);

  async function toggleMembership(grp: AssetGroupSummary) {
    if (readOnly) return;
    const currentlyIn = memberGroupIds.has(grp.id);
    setBusyId(grp.id);
    try {
      if (currentlyIn) {
        await groupsApi.detachAsset(accessKey, grp.id, asset.id);
        onNotify(`已将「${asset.name}」移出「${grp.name}」`);
      } else {
        await groupsApi.attachAssets(accessKey, grp.id, [asset.id]);
        onNotify(`已将「${asset.name}」加入「${grp.name}」`);
      }
      await onChanged();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setBusyId(null);
    }
  }

  async function handleQuickCreate(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = quickName.trim();
    if (!trimmed || readOnly) return;
    setBusyId('__create__');
    try {
      const created = await groupsApi.create(accessKey, {
        name: trimmed,
        topology: 'isolated',
        color: 'blue',
        asset_ids: [asset.id],
      });
      setQuickName('');
      onNotify(`已创建分组「${created.name}」并加入「${asset.name}」`);
      await onChanged();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : String(err), 'error');
    } finally {
      setBusyId(null);
    }
  }

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[11px] font-medium text-muted-foreground">所属分组</span>
        {!readOnly && (
          <div ref={pickerRef} className="relative">
            <button
              type="button"
              onClick={() => setPickerOpen((v) => !v)}
              className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px] font-medium text-primary transition-colors hover:bg-primary/10"
            >
              <Plus className="h-3 w-3" />
              <span>分配分组</span>
            </button>
            {pickerOpen && (
              <div className="absolute right-0 top-6 z-50 w-60 rounded-lg border border-border bg-popover p-2 text-xs text-popover-foreground shadow-xl">
                <div className="mb-1.5 flex items-center justify-between px-1 text-[10.5px] font-medium text-muted-foreground">
                  <span>选择所属分组</span>
                  <span className="font-mono">{assetGroups.length} 已选</span>
                </div>
                <div className="max-h-48 space-y-0.5 overflow-y-auto">
                  {visibleGroups.length === 0 ? (
                    <div className="px-2 py-2 text-center text-[11px] text-muted-foreground">
                      暂无分组，在下方快速创建
                    </div>
                  ) : (
                    visibleGroups.map((grp) => {
                      const active = memberGroupIds.has(grp.id);
                      const style = getGroupColorStyle(grp.color);
                      return (
                        <button
                          key={grp.id}
                          type="button"
                          disabled={busyId !== null}
                          onClick={() => void toggleMembership(grp)}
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
                            {busyId === grp.id ? (
                              <Loader2 className="h-2.5 w-2.5 animate-spin" />
                            ) : active ? (
                              <Check className="h-2.5 w-2.5" />
                            ) : null}
                          </span>
                          <span className={cn('h-2 w-2 shrink-0 rounded-full', style.dot)} />
                          <span className="min-w-0 flex-1 truncate">{grp.name}</span>
                        </button>
                      );
                    })
                  )}
                </div>
                <form
                  onSubmit={(e) => void handleQuickCreate(e)}
                  className="mt-2 flex items-center gap-1 border-t border-border/70 pt-2"
                >
                  <Input
                    value={quickName}
                    onChange={(e) => setQuickName(e.target.value)}
                    placeholder="快速新建并加入…"
                    className="h-7 flex-1 text-[11px]"
                    maxLength={64}
                  />
                  <Button
                    type="submit"
                    size="sm"
                    variant="secondary"
                    className="h-7 shrink-0 px-2 text-[11px]"
                    disabled={!quickName.trim() || busyId !== null}
                  >
                    {busyId === '__create__' ? (
                      <Loader2 className="h-3 w-3 animate-spin" />
                    ) : (
                      <FolderPlus className="h-3 w-3" />
                    )}
                  </Button>
                </form>
              </div>
            )}
          </div>
        )}
      </div>

      <div className="flex flex-wrap gap-1.5">
        {assetGroups.length === 0 && (
          <span
            className="inline-flex items-center gap-1 rounded-md border border-border/80 bg-muted/60 px-2 py-0.5 text-[11px] font-medium text-muted-foreground"
            title="未加入任何自定义分组时自动归属默认分组"
          >
            <Tag className="h-2.5 w-2.5 shrink-0 opacity-70" />
            <button
              type="button"
              onClick={() => onSelectGroupFilter?.('ungrouped')}
              className={cn(onSelectGroupFilter && 'hover:underline')}
            >
              默认分组
            </button>
          </span>
        )}
        {assetGroups.map((grp) => {
          const style = getGroupColorStyle(grp.color);
          return (
            <span
              key={grp.id}
              className={cn(
                'inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] font-medium',
                style.badge,
              )}
            >
              <span className={cn('h-1.5 w-1.5 shrink-0 rounded-full', style.dot)} />
              <button
                type="button"
                onClick={() => onSelectGroupFilter?.(grp.id)}
                className={cn(
                  'max-w-[140px] truncate',
                  onSelectGroupFilter && 'hover:underline',
                )}
                title={grp.description || grp.name}
              >
                {grp.name}
              </button>
              {!readOnly && (
                <button
                  type="button"
                  disabled={busyId !== null}
                  onClick={() => void toggleMembership(grp)}
                  title={`移出「${grp.name}」`}
                  className="ml-0.5 rounded-sm p-0.5 opacity-65 transition-opacity hover:bg-black/10 hover:opacity-100 dark:hover:bg-white/10"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </span>
          );
        })}
      </div>
    </div>
  );
}
