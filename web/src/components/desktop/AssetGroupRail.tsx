import { useState } from 'react';
import {
  FolderOpen,
  FolderPlus,
  Hash,
  Layers,
  Pencil,
  Tag,
  Trash2,
} from 'lucide-react';
import {
  assetBelongsToGroup,
  getGroupColorStyle,
  isAssetInDefaultGroup,
  isUserGroup,
  type AssetGroupSummary,
} from '../../lib/groupsApi';
import { getTagColorStyle, type TagSummary } from '../../lib/tagsHelper';
import { cn } from '../../lib/utils';
import type { DesktopAssetSummary } from './types';

export const ASSET_DRAG_MIME = 'application/x-moralink-asset-ids';

function extractDraggedAssetIds(dataTransfer: DataTransfer): string[] {
  const raw = dataTransfer.getData(ASSET_DRAG_MIME);
  if (!raw) return [];
  try {
    const ids = JSON.parse(raw);
    if (!Array.isArray(ids)) return [];
    return ids.filter((x): x is string => typeof x === 'string' && x.length > 0);
  } catch {
    return [];
  }
}

interface AssetGroupRailProps {
  assets: DesktopAssetSummary[];
  groups: AssetGroupSummary[];
  tags: TagSummary[];
  groupFilter: string;
  tagFilter: string | null;
  readOnly?: boolean;
  onGroupFilterChange: (next: string) => void;
  onTagFilterChange: (next: string | null) => void;
  onCreateGroup: () => void;
  onEditGroup: (group: AssetGroupSummary) => void;
  onDeleteGroup: (group: AssetGroupSummary) => void;
  onDropAssetsToGroup: (groupId: string, assetIds: string[]) => Promise<void> | void;
  onDropAssetsToDefaultGroup: (assetIds: string[]) => Promise<void> | void;
  onDropAssetsToTag?: (tag: string, assetIds: string[]) => Promise<void> | void;
  onGroupContextMenu?: (e: React.MouseEvent, group: AssetGroupSummary) => void;
  onBackgroundContextMenu?: (e: React.MouseEvent) => void;
}

export function AssetGroupRail({
  assets,
  groups,
  tags,
  groupFilter,
  tagFilter,
  readOnly = false,
  onGroupFilterChange,
  onTagFilterChange,
  onCreateGroup,
  onEditGroup,
  onDeleteGroup,
  onDropAssetsToGroup,
  onDropAssetsToDefaultGroup,
  onDropAssetsToTag,
  onGroupContextMenu,
  onBackgroundContextMenu,
}: AssetGroupRailProps) {
  const [dragOverGroupId, setDragOverGroupId] = useState<string | null>(null);
  const [dragOverTag, setDragOverTag] = useState<string | null>(null);

  const assetById = new Map(assets.map((a) => [a.id, a]));
  const defaultGroupAssets = assets.filter((a) => isAssetInDefaultGroup(a, groups));
  const defaultGroupOnline = defaultGroupAssets.filter((a) => a.online).length;
  const userGroups = groups.filter(isUserGroup);

  const countForGroup = (grp: AssetGroupSummary) => {
    let total = 0;
    let online = 0;
    const seen = new Set<string>();
    for (const aid of grp.asset_ids || []) {
      const a = assetById.get(aid);
      if (a && !seen.has(a.id)) {
        seen.add(a.id);
        total += 1;
        if (a.online) online += 1;
      }
    }
    if (total === 0) {
      for (const a of assets) {
        if ((a.groups || []).some((n) => n.toLowerCase() === grp.name.toLowerCase())) {
          total += 1;
          if (a.online) online += 1;
        }
      }
    }
    return { total, online };
  };

  const handleDragOver = (e: React.DragEvent, groupId: string) => {
    if (readOnly) return;
    if (e.dataTransfer.types.includes(ASSET_DRAG_MIME)) {
      e.preventDefault();
      e.dataTransfer.dropEffect = 'copy';
      if (dragOverGroupId !== groupId) setDragOverGroupId(groupId);
    }
  };

  const handleDragLeave = (e: React.DragEvent, groupId: string) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
    if (dragOverGroupId === groupId) setDragOverGroupId(null);
  };

  const handleDrop = (e: React.DragEvent, groupId: string) => {
    if (readOnly) return;
    e.preventDefault();
    setDragOverGroupId(null);
    const cleanIds = extractDraggedAssetIds(e.dataTransfer);
    if (cleanIds.length === 0) return;
    if (groupId === 'ungrouped') {
      void onDropAssetsToDefaultGroup(cleanIds);
    } else {
      void onDropAssetsToGroup(groupId, cleanIds);
    }
  };

  const handleTagDragOver = (e: React.DragEvent, tag: string) => {
    if (readOnly || !onDropAssetsToTag) return;
    if (e.dataTransfer.types.includes(ASSET_DRAG_MIME)) {
      e.preventDefault();
      e.dataTransfer.dropEffect = 'copy';
      if (dragOverTag !== tag) setDragOverTag(tag);
    }
  };

  const handleTagDragLeave = (e: React.DragEvent, tag: string) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
    if (dragOverTag === tag) setDragOverTag(null);
  };

  const handleTagDrop = (e: React.DragEvent, tag: string) => {
    if (readOnly || !onDropAssetsToTag) return;
    e.preventDefault();
    setDragOverTag(null);
    const cleanIds = extractDraggedAssetIds(e.dataTransfer);
    if (cleanIds.length === 0) return;
    void onDropAssetsToTag(tag, cleanIds);
  };

  const renderGroupRow = (grp: AssetGroupSummary) => {
    const active = groupFilter === grp.id;
    const isDropTarget = dragOverGroupId === grp.id;
    const style = getGroupColorStyle(grp.color);
    const { total, online } = countForGroup(grp);

    return (
      <div
        key={grp.id}
        onDragOver={(e) => handleDragOver(e, grp.id)}
        onDragLeave={(e) => handleDragLeave(e, grp.id)}
        onDrop={(e) => handleDrop(e, grp.id)}
        onContextMenu={(e) => {
          if (!onGroupContextMenu) return;
          e.preventDefault();
          e.stopPropagation();
          onGroupContextMenu(e, grp);
        }}
        className={cn(
          'group relative flex items-center gap-1.5 rounded-md px-2 py-1.5 text-[12px] transition-colors',
          active
            ? 'bg-accent font-medium text-foreground ring-1 ring-inset ring-border/75'
            : 'text-muted-foreground hover:bg-accent/55 hover:text-foreground',
          isDropTarget && 'bg-primary/15 text-foreground ring-2 ring-primary/60',
        )}
      >
        {active && (
          <span className="absolute bottom-1.5 left-0 top-1.5 w-[2.5px] rounded-r bg-primary" />
        )}
        <button
          type="button"
          onClick={() => onGroupFilterChange(grp.id)}
          title={
            grp.description
              ? `${grp.name} · ${grp.description}`
              : `${grp.name}${readOnly ? '' : '（可拖拽资产到此加入）'}`
          }
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
        >
          <span className={cn('h-2 w-2 shrink-0 rounded-full', style.dot)} />
          <span className="min-w-0 flex-1 truncate">{grp.name}</span>
        </button>

        {/* Member count & keyboard/touch-accessible Edit/Delete actions */}
        <div className="relative flex shrink-0 items-center justify-end">
          <span
            className={cn(
              'font-mono text-[10px] tabular-nums text-muted-foreground/80 transition-opacity',
              !readOnly && 'group-hover:opacity-0 group-focus-within:opacity-0',
            )}
          >
            {total > 0 ? `${online}/${total}` : '0'}
          </span>

          {!readOnly && (
            <div className="absolute right-0 flex items-center gap-0.5 rounded bg-sidebar/90 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100">
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onEditGroup(grp);
                }}
                title="编辑分组"
                aria-label={`编辑分组 ${grp.name}`}
                data-testid={`groups-edit-${grp.id}`}
                className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-background hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary"
              >
                <Pencil className="h-2.5 w-2.5" />
              </button>
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onDeleteGroup(grp);
                }}
                title="删除分组"
                aria-label={`删除分组 ${grp.name}`}
                data-testid={`groups-delete-${grp.id}`}
                className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground hover:bg-destructive/15 hover:text-destructive focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-destructive"
              >
                <Trash2 className="h-2.5 w-2.5" />
              </button>
            </div>
          )}
        </div>
      </div>
    );
  };

  return (
    <aside
      onContextMenu={(e) => {
        if (!onBackgroundContextMenu) return;
        e.preventDefault();
        onBackgroundContextMenu(e);
      }}
      className="desktop-chrome hidden w-[196px] shrink-0 flex-col border-r border-border/80 bg-sidebar/45 md:flex"
    >
      <div className="flex items-center justify-between gap-1 border-b border-border/60 px-2.5 py-2">
        <span className="text-[11px] font-semibold tracking-wide text-muted-foreground">
          资产分组
        </span>
        {!readOnly && (
          <button
            type="button"
            onClick={onCreateGroup}
            aria-label="新建资产分组"
            data-testid="groups-new"
            title="新建资产分组"
            className="inline-flex h-6 items-center gap-1 rounded px-1.5 text-[11px] font-medium text-primary transition-colors hover:bg-primary/10"
          >
            <FolderPlus className="h-3.5 w-3.5" />
            <span>新建</span>
          </button>
        )}
      </div>

      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-2">
        {/* Built-in virtual views */}
        <div className="space-y-0.5">
          <button
            type="button"
            onClick={() => onGroupFilterChange('all')}
            className={cn(
              'relative flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-[12px] transition-colors',
              groupFilter === 'all'
                ? 'bg-accent font-medium text-foreground ring-1 ring-inset ring-border/75'
                : 'text-muted-foreground hover:bg-accent/55 hover:text-foreground',
            )}
          >
            {groupFilter === 'all' && (
              <span className="absolute bottom-1.5 left-0 top-1.5 w-[2.5px] rounded-r bg-primary" />
            )}
            <Layers className="h-3.5 w-3.5 shrink-0 text-primary/80" />
            <span className="min-w-0 flex-1 truncate text-left">全部资产</span>
            <span className="font-mono text-[10px] tabular-nums text-muted-foreground/80">
              {assets.length}
            </span>
          </button>

          <button
            type="button"
            onClick={() => onGroupFilterChange('ungrouped')}
            onDragOver={(e) => handleDragOver(e, 'ungrouped')}
            onDragLeave={(e) => handleDragLeave(e, 'ungrouped')}
            onDrop={(e) => handleDrop(e, 'ungrouped')}
            title={
              readOnly
                ? '所有未加入自定义分组的资产均归属默认分组'
                : '所有未加入自定义分组的资产均归属默认分组；拖入此处将移出自定义分组'
            }
            className={cn(
              'relative flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-[12px] transition-colors',
              groupFilter === 'ungrouped'
                ? 'bg-accent font-medium text-foreground ring-1 ring-inset ring-border/75'
                : 'text-muted-foreground hover:bg-accent/55 hover:text-foreground',
              dragOverGroupId === 'ungrouped' &&
                'bg-primary/15 text-foreground ring-2 ring-primary/60',
            )}
          >
            {groupFilter === 'ungrouped' && (
              <span className="absolute bottom-1.5 left-0 top-1.5 w-[2.5px] rounded-r bg-primary" />
            )}
            <Tag className="h-3.5 w-3.5 shrink-0 opacity-75" />
            <span className="min-w-0 flex-1 truncate text-left">默认分组</span>
            <span className="font-mono text-[10px] tabular-nums text-muted-foreground/80">
              {defaultGroupAssets.length > 0
                ? `${defaultGroupOnline}/${defaultGroupAssets.length}`
                : '0'}
            </span>
          </button>
        </div>

        {/* Custom groups */}
        <div className="space-y-0.5">
          <div className="flex items-center justify-between px-2 pb-0.5 text-[10px] font-medium tracking-wide text-muted-foreground/75">
            <span>自定义分组</span>
            {userGroups.length > 0 && (
              <span className="font-mono">{userGroups.length}</span>
            )}
          </div>
          {userGroups.length === 0 ? (
            <div className="px-2 py-1 text-[11px] text-muted-foreground/70">暂无自定义分组</div>
          ) : (
            userGroups.map(renderGroupRow)
          )}
        </div>

        {/* Asset tags */}
        <div className="space-y-1 border-t border-border/50 pt-2.5">
          <div className="flex items-center justify-between px-2 text-[10px] font-medium tracking-wide text-muted-foreground/75">
            <span>标签</span>
            <div className="flex items-center gap-1.5">
              {tagFilter && (
                <button
                  type="button"
                  onClick={() => onTagFilterChange(null)}
                  className="text-[10px] text-primary hover:underline"
                >
                  清除
                </button>
              )}
              {tags.length > 0 && <span className="font-mono">{tags.length}</span>}
            </div>
          </div>
          {tags.length === 0 ? (
            <div className="px-2 py-1 text-[11px] text-muted-foreground/70">暂无标签</div>
          ) : (
            <div className="flex flex-wrap gap-1 px-1.5">
              {tags.map((item) => {
                const active =
                  Boolean(tagFilter) &&
                  tagFilter!.toLowerCase() === item.tag.toLowerCase();
                const isDropTarget = dragOverTag === item.tag;
                const style = getTagColorStyle(item.tag);
                return (
                  <button
                    key={item.tag}
                    type="button"
                    onClick={() => onTagFilterChange(active ? null : item.tag)}
                    onDragOver={(e) => handleTagDragOver(e, item.tag)}
                    onDragLeave={(e) => handleTagDragLeave(e, item.tag)}
                    onDrop={(e) => handleTagDrop(e, item.tag)}
                    title={
                      readOnly
                        ? `筛选标签 #${item.tag}（${item.online}/${item.total} 在线）`
                        : `点击筛选 #${item.tag}（可拖拽资产到此打标）`
                    }
                    className={cn(
                      'inline-flex max-w-full items-center gap-1 rounded-md border px-1.5 py-0.5 text-[11px] font-medium transition-colors',
                      active
                        ? style.activeBadge
                        : 'border-border/70 bg-background/60 text-muted-foreground hover:bg-accent/60 hover:text-foreground',
                      isDropTarget && 'bg-primary/15 text-foreground ring-2 ring-primary/60',
                    )}
                  >
                    <Hash className="h-2.5 w-2.5 shrink-0 opacity-70" />
                    <span className="truncate">{item.tag}</span>
                    <span className="font-mono text-[9.5px] opacity-70">{item.total}</span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {!readOnly && (
        <div className="border-t border-border/60 px-2.5 py-1.5 text-[10px] leading-relaxed text-muted-foreground/80">
          提示：支持右键快捷管理、拖拽到分组/标签，或开启「批量管理」。
        </div>
      )}
    </aside>
  );
}

/** Compact horizontal bar shown when the vertical rail is collapsed or on narrow screens. */
export function AssetGroupCompactBar({
  assets,
  groups,
  tags,
  groupFilter,
  tagFilter,
  readOnly = false,
  onGroupFilterChange,
  onTagFilterChange,
  onCreateGroup,
  onDropAssetsToGroup,
  onDropAssetsToDefaultGroup,
  onDropAssetsToTag,
  onGroupContextMenu,
  onBackgroundContextMenu,
}: {
  assets: DesktopAssetSummary[];
  groups: AssetGroupSummary[];
  tags?: TagSummary[];
  groupFilter: string;
  tagFilter?: string | null;
  readOnly?: boolean;
  onGroupFilterChange: (next: string) => void;
  onTagFilterChange?: (next: string | null) => void;
  onCreateGroup: () => void;
  onDropAssetsToGroup?: (groupId: string, assetIds: string[]) => Promise<void> | void;
  onDropAssetsToDefaultGroup?: (assetIds: string[]) => Promise<void> | void;
  onDropAssetsToTag?: (tag: string, assetIds: string[]) => Promise<void> | void;
  onGroupContextMenu?: (e: React.MouseEvent, group: AssetGroupSummary) => void;
  onBackgroundContextMenu?: (e: React.MouseEvent) => void;
}) {
  const [dragOverGroupId, setDragOverGroupId] = useState<string | null>(null);
  const [dragOverTag, setDragOverTag] = useState<string | null>(null);
  const defaultGroupCount = assets.filter((a) => isAssetInDefaultGroup(a, groups)).length;

  const handleDragOver = (e: React.DragEvent, groupId: string) => {
    if (readOnly) return;
    if (e.dataTransfer.types.includes(ASSET_DRAG_MIME)) {
      e.preventDefault();
      e.dataTransfer.dropEffect = 'copy';
      if (dragOverGroupId !== groupId) setDragOverGroupId(groupId);
    }
  };

  const handleDragLeave = (e: React.DragEvent, groupId: string) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
    if (dragOverGroupId === groupId) setDragOverGroupId(null);
  };

  const handleDrop = (e: React.DragEvent, groupId: string) => {
    if (readOnly) return;
    e.preventDefault();
    setDragOverGroupId(null);
    const cleanIds = extractDraggedAssetIds(e.dataTransfer);
    if (cleanIds.length === 0) return;
    if (groupId === 'ungrouped') {
      void onDropAssetsToDefaultGroup?.(cleanIds);
    } else {
      void onDropAssetsToGroup?.(groupId, cleanIds);
    }
  };

  return (
    <div
      onContextMenu={(e) => {
        if (!onBackgroundContextMenu) return;
        e.preventDefault();
        onBackgroundContextMenu(e);
      }}
      className="no-scrollbar flex shrink-0 items-center gap-1 overflow-x-auto border-b border-border/70 bg-sidebar/30 px-3 py-1.5 text-[11px]"
    >
      <button
        type="button"
        onClick={() => onGroupFilterChange('all')}
        className={cn(
          'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 transition-colors',
          groupFilter === 'all'
            ? 'border-primary/45 bg-primary/10 font-medium text-foreground'
            : 'border-border/70 bg-background/70 text-muted-foreground hover:text-foreground',
        )}
      >
        <FolderOpen className="h-3 w-3" />
        <span>全部 ({assets.length})</span>
      </button>
      <button
        type="button"
        onClick={() => onGroupFilterChange('ungrouped')}
        onDragOver={(e) => handleDragOver(e, 'ungrouped')}
        onDragLeave={(e) => handleDragLeave(e, 'ungrouped')}
        onDrop={(e) => handleDrop(e, 'ungrouped')}
        className={cn(
          'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 transition-colors',
          groupFilter === 'ungrouped'
            ? 'border-primary/45 bg-primary/10 font-medium text-foreground'
            : 'border-border/70 bg-background/70 text-muted-foreground hover:text-foreground',
          dragOverGroupId === 'ungrouped' && 'bg-primary/15 text-foreground ring-2 ring-primary/60',
        )}
      >
        <span>默认分组 ({defaultGroupCount})</span>
      </button>
      {groups.filter(isUserGroup).map((grp) => {
        const style = getGroupColorStyle(grp.color);
        const active = groupFilter === grp.id;
        const isDropTarget = dragOverGroupId === grp.id;
        const count = assets.filter((a) => assetBelongsToGroup(a, grp)).length;
        return (
          <button
            key={grp.id}
            type="button"
            onClick={() => onGroupFilterChange(grp.id)}
            onDragOver={(e) => handleDragOver(e, grp.id)}
            onDragLeave={(e) => handleDragLeave(e, grp.id)}
            onDrop={(e) => handleDrop(e, grp.id)}
            onContextMenu={(e) => {
              if (!onGroupContextMenu) return;
              e.preventDefault();
              e.stopPropagation();
              onGroupContextMenu(e, grp);
            }}
            className={cn(
              'inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md border px-2 transition-colors',
              active
                ? 'border-primary/50 bg-primary/10 font-medium text-foreground'
                : 'border-border/70 bg-background/70 text-muted-foreground hover:text-foreground',
              isDropTarget && 'bg-primary/15 text-foreground ring-2 ring-primary/60',
            )}
          >
            <span className={cn('h-1.5 w-1.5 rounded-full', style.dot)} />
            <span className="max-w-[120px] truncate">{grp.name}</span>
            <span className="font-mono text-[10px] opacity-75">({count})</span>
          </button>
        );
      })}
      {!readOnly && (
        <button
          type="button"
          onClick={onCreateGroup}
          className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md border border-dashed border-border/80 px-2 text-primary transition-colors hover:border-primary/50 hover:bg-primary/[0.06]"
        >
          <FolderPlus className="h-3 w-3" />
          <span>新建分组</span>
        </button>
      )}
      {tags && tags.length > 0 && onTagFilterChange && (
        <>
          <div className="mx-1 h-4 w-px shrink-0 bg-border/70" />
          {tags.map((item) => {
            const active =
              Boolean(tagFilter) &&
              tagFilter!.toLowerCase() === item.tag.toLowerCase();
            const isDropTarget = dragOverTag === item.tag;
            const style = getTagColorStyle(item.tag);
            return (
              <button
                key={`compact-tag-${item.tag}`}
                type="button"
                onClick={() => onTagFilterChange(active ? null : item.tag)}
                onDragOver={(e) => {
                  if (readOnly || !onDropAssetsToTag) return;
                  if (e.dataTransfer.types.includes(ASSET_DRAG_MIME)) {
                    e.preventDefault();
                    e.dataTransfer.dropEffect = 'copy';
                    if (dragOverTag !== item.tag) setDragOverTag(item.tag);
                  }
                }}
                onDragLeave={(e) => {
                  if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
                  if (dragOverTag === item.tag) setDragOverTag(null);
                }}
                onDrop={(e) => {
                  if (readOnly || !onDropAssetsToTag) return;
                  e.preventDefault();
                  setDragOverTag(null);
                  const cleanIds = extractDraggedAssetIds(e.dataTransfer);
                  if (cleanIds.length > 0) void onDropAssetsToTag(item.tag, cleanIds);
                }}
                className={cn(
                  'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 transition-colors',
                  active
                    ? style.activeBadge
                    : 'border-border/70 bg-background/70 text-muted-foreground hover:text-foreground',
                  isDropTarget && 'bg-primary/15 text-foreground ring-2 ring-primary/60',
                )}
              >
                <Hash className="h-2.5 w-2.5 opacity-75" />
                <span className="max-w-[100px] truncate">{item.tag}</span>
                <span className="font-mono text-[10px] opacity-70">({item.total})</span>
              </button>
            );
          })}
        </>
      )}
    </div>
  );
}
