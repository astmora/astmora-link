export interface AssetGroupSummary {
  id: string;
  name: string;
  topology: 'isolated' | 'mesh' | string;
  color: string;
  description: string;
  sort_order: number;
  asset_ids: string[];
  asset_count: number;
  created_at: number;
}

export interface GroupColorPreset {
  id: string;
  label: string;
  dot: string;
  badge: string;
  ring: string;
}

export const GROUP_COLOR_PRESETS: GroupColorPreset[] = [
  {
    id: 'blue',
    label: '海蓝',
    dot: 'bg-sky-500',
    badge: 'border-sky-500/30 bg-sky-500/10 text-sky-700 dark:text-sky-300',
    ring: 'ring-sky-500/40',
  },
  {
    id: 'emerald',
    label: '翡翠',
    dot: 'bg-emerald-500',
    badge: 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300',
    ring: 'ring-emerald-500/40',
  },
  {
    id: 'amber',
    label: '琥珀',
    dot: 'bg-amber-500',
    badge: 'border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300',
    ring: 'ring-amber-500/40',
  },
  {
    id: 'violet',
    label: '紫罗兰',
    dot: 'bg-violet-500',
    badge: 'border-violet-500/30 bg-violet-500/10 text-violet-700 dark:text-violet-300',
    ring: 'ring-violet-500/40',
  },
  {
    id: 'rose',
    label: '玫瑰红',
    dot: 'bg-rose-500',
    badge: 'border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300',
    ring: 'ring-rose-500/40',
  },
  {
    id: 'cyan',
    label: '青色',
    dot: 'bg-cyan-500',
    badge: 'border-cyan-500/30 bg-cyan-500/10 text-cyan-700 dark:text-cyan-300',
    ring: 'ring-cyan-500/40',
  },
  {
    id: 'orange',
    label: '暖橙',
    dot: 'bg-orange-500',
    badge: 'border-orange-500/30 bg-orange-500/10 text-orange-700 dark:text-orange-300',
    ring: 'ring-orange-500/40',
  },
  {
    id: 'slate',
    label: '石板灰',
    dot: 'bg-slate-400',
    badge: 'border-border/80 bg-muted/70 text-muted-foreground',
    ring: 'ring-slate-400/40',
  },
];

export function getGroupColorStyle(color?: string, _topology?: string): GroupColorPreset {
  const key = (color || '').trim().toLowerCase();
  if (key) {
    const found = GROUP_COLOR_PRESETS.find((c) => c.id === key);
    if (found) return found;
  }
  return GROUP_COLOR_PRESETS[0]; // blue default
}

export function isSystemPersonalMeshGroup(
  grp: { name?: string | null } | null | undefined,
): boolean {
  return (grp?.name || '').trim().toLowerCase() === 'personal-mesh';
}

/** User-visible asset group (excludes internal system-managed `personal-mesh`). */
export function isUserGroup(grp: { name?: string | null } | null | undefined): boolean {
  return !isSystemPersonalMeshGroup(grp);
}

export function assetBelongsToGroup(
  asset: { id: string; groups?: string[] },
  grp: AssetGroupSummary,
): boolean {
  return (
    (grp.asset_ids || []).includes(asset.id) ||
    (asset.groups || []).some((n) => n.toLowerCase() === grp.name.toLowerCase())
  );
}

/**
 * Returns true when an asset does not belong to any user-created group
 * (ignoring the internal system-managed `personal-mesh` group).
 */
export function isAssetInDefaultGroup(
  asset: { id: string; groups?: string[] },
  groups: AssetGroupSummary[],
): boolean {
  const userGroups = groups.filter(isUserGroup);
  if (userGroups.length === 0) {
    // If groups metadata hasn't loaded yet, treat assets only in `personal-mesh` or with no groups as default.
    if (groups.length === 0) {
      return !(asset.groups || []).some((n) => n.toLowerCase() !== 'personal-mesh');
    }
    return true;
  }
  return !userGroups.some((g) => assetBelongsToGroup(asset, g));
}

function buildAuthHeaders(accessKey: string, jsonBody = false): Record<string, string> {
  const headers: Record<string, string> = {};
  if (jsonBody) headers['Content-Type'] = 'application/json';
  const trimmed = accessKey.trim();
  if (trimmed && trimmed !== '__lan_cookie__') {
    headers.Authorization = `Bearer ${trimmed}`;
  }
  return headers;
}

async function readJsonOrThrow<T>(resp: Response, fallbackMsg: string): Promise<T> {
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok || data?.ok === false) {
    throw new Error(data?.error || fallbackMsg);
  }
  return data as T;
}

export const groupsApi = {
  async list(
    accessKey: string,
    opts?: { isLocalMobileMode?: boolean; localToken?: string },
  ): Promise<AssetGroupSummary[]> {
    const url = opts?.isLocalMobileMode ? '/api/local/groups' : '/api/v1/groups';
    const headers = opts?.isLocalMobileMode
      ? { Authorization: `Bearer ${(opts.localToken || '').trim()}` }
      : buildAuthHeaders(accessKey);
    const resp = await fetch(url, { headers, cache: 'no-store' });
    const data = await readJsonOrThrow<{ groups?: AssetGroupSummary[] }>(resp, '获取资产分组失败');
    return Array.isArray(data.groups) ? data.groups : [];
  },

  async create(
    accessKey: string,
    payload: {
      name: string;
      topology?: 'isolated' | 'mesh';
      color?: string;
      description?: string;
      sort_order?: number;
      asset_ids?: string[];
    },
  ): Promise<AssetGroupSummary> {
    const resp = await fetch('/api/v1/groups', {
      method: 'POST',
      headers: buildAuthHeaders(accessKey, true),
      body: JSON.stringify(payload),
    });
    return readJsonOrThrow<AssetGroupSummary>(resp, '创建分组失败');
  },

  async update(
    accessKey: string,
    groupId: string,
    payload: {
      name?: string;
      topology?: 'isolated' | 'mesh';
      color?: string;
      description?: string;
      sort_order?: number;
    },
  ): Promise<AssetGroupSummary> {
    const resp = await fetch(`/api/v1/groups/${encodeURIComponent(groupId)}`, {
      method: 'PATCH',
      headers: buildAuthHeaders(accessKey, true),
      body: JSON.stringify(payload),
    });
    return readJsonOrThrow<AssetGroupSummary>(resp, '更新分组失败');
  },

  async remove(accessKey: string, groupId: string): Promise<void> {
    const resp = await fetch(`/api/v1/groups/${encodeURIComponent(groupId)}`, {
      method: 'DELETE',
      headers: buildAuthHeaders(accessKey),
    });
    await readJsonOrThrow(resp, '删除分组失败');
  },

  async attachAssets(accessKey: string, groupId: string, assetIds: string[]): Promise<void> {
    if (assetIds.length === 0) return;
    const resp = await fetch(`/api/v1/groups/${encodeURIComponent(groupId)}/assets`, {
      method: 'POST',
      headers: buildAuthHeaders(accessKey, true),
      body: JSON.stringify({ asset_ids: assetIds }),
    });
    await readJsonOrThrow(resp, '添加资产到分组失败');
  },

  async detachAsset(accessKey: string, groupId: string, assetId: string): Promise<void> {
    const resp = await fetch(
      `/api/v1/groups/${encodeURIComponent(groupId)}/assets/${encodeURIComponent(assetId)}`,
      {
        method: 'DELETE',
        headers: buildAuthHeaders(accessKey),
      },
    );
    await readJsonOrThrow(resp, '从分组移出资产失败');
  },

  async setAssetGroups(
    accessKey: string,
    assetId: string,
    groupIds: string[],
  ): Promise<{ group_ids: string[]; groups: string[] }> {
    const resp = await fetch(`/api/v1/assets/${encodeURIComponent(assetId)}/groups`, {
      method: 'PUT',
      headers: buildAuthHeaders(accessKey, true),
      body: JSON.stringify({ group_ids: groupIds }),
    });
    return readJsonOrThrow<{ group_ids: string[]; groups: string[] }>(resp, '更新资产分组失败');
  },
};
