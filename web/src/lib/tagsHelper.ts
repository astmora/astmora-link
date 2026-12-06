export interface TagSummary {
  tag: string;
  total: number;
  online: number;
}

export interface TagColorStyle {
  dot: string;
  badge: string;
  activeBadge: string;
}

const TAG_PALETTE: TagColorStyle[] = [
  {
    dot: 'bg-sky-500',
    badge: 'border-sky-500/25 bg-sky-500/[0.08] text-sky-700 dark:text-sky-300',
    activeBadge: 'border-sky-500/60 bg-sky-500/20 text-sky-800 dark:text-sky-200',
  },
  {
    dot: 'bg-emerald-500',
    badge: 'border-emerald-500/25 bg-emerald-500/[0.08] text-emerald-700 dark:text-emerald-300',
    activeBadge: 'border-emerald-500/60 bg-emerald-500/20 text-emerald-800 dark:text-emerald-200',
  },
  {
    dot: 'bg-violet-500',
    badge: 'border-violet-500/25 bg-violet-500/[0.08] text-violet-700 dark:text-violet-300',
    activeBadge: 'border-violet-500/60 bg-violet-500/20 text-violet-800 dark:text-violet-200',
  },
  {
    dot: 'bg-amber-500',
    badge: 'border-amber-500/25 bg-amber-500/[0.08] text-amber-700 dark:text-amber-300',
    activeBadge: 'border-amber-500/60 bg-amber-500/20 text-amber-800 dark:text-amber-200',
  },
  {
    dot: 'bg-rose-500',
    badge: 'border-rose-500/25 bg-rose-500/[0.08] text-rose-700 dark:text-rose-300',
    activeBadge: 'border-rose-500/60 bg-rose-500/20 text-rose-800 dark:text-rose-200',
  },
  {
    dot: 'bg-cyan-500',
    badge: 'border-cyan-500/25 bg-cyan-500/[0.08] text-cyan-700 dark:text-cyan-300',
    activeBadge: 'border-cyan-500/60 bg-cyan-500/20 text-cyan-800 dark:text-cyan-200',
  },
  {
    dot: 'bg-indigo-500',
    badge: 'border-indigo-500/25 bg-indigo-500/[0.08] text-indigo-700 dark:text-indigo-300',
    activeBadge: 'border-indigo-500/60 bg-indigo-500/20 text-indigo-800 dark:text-indigo-200',
  },
  {
    dot: 'bg-teal-500',
    badge: 'border-teal-500/25 bg-teal-500/[0.08] text-teal-700 dark:text-teal-300',
    activeBadge: 'border-teal-500/60 bg-teal-500/20 text-teal-800 dark:text-teal-200',
  },
];

export const MAX_ASSET_TAGS = 32;
export const MAX_TAG_LENGTH = 32;

export function getTagColorStyle(tag: string): TagColorStyle {
  const s = tag.trim().toLowerCase();
  let h = 2166136261;
  for (let i = 0; i < s.length; i += 1) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  const idx = Math.abs(h) % TAG_PALETTE.length;
  return TAG_PALETTE[idx];
}

export function parseTagInput(raw: string): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const piece of raw.split(/[,，\s]+/)) {
    const clean = piece.trim().replace(/^#+/, '').trim();
    if (!clean || clean.length > MAX_TAG_LENGTH) continue;
    const low = clean.toLowerCase();
    if (!seen.has(low)) {
      seen.add(low);
      out.push(clean);
    }
  }
  return out;
}

export function assetHasTag(asset: { tags?: string[] | null }, tag: string): boolean {
  const target = tag.trim().toLowerCase();
  if (!target) return false;
  return (asset.tags || []).some((t) => t.trim().toLowerCase() === target);
}

export function mergeTags(existing: string[] | null | undefined, toAdd: string[]): string[] {
  const next: string[] = [];
  const seen = new Set<string>();
  for (const raw of [...(existing || []), ...toAdd]) {
    const clean = raw.trim().replace(/^#+/, '').trim();
    if (!clean || clean.length > MAX_TAG_LENGTH) continue;
    const low = clean.toLowerCase();
    if (!seen.has(low) && next.length < MAX_ASSET_TAGS) {
      seen.add(low);
      next.push(clean);
    }
  }
  return next;
}

export function removeTagFromList(existing: string[] | null | undefined, tag: string): string[] {
  const target = tag.trim().toLowerCase();
  return (existing || []).filter((t) => t.trim().toLowerCase() !== target);
}

export function collectAllTags(
  assets: Array<{ tags?: string[] | null; online?: boolean }>,
): TagSummary[] {
  const map = new Map<string, TagSummary>();
  for (const a of assets) {
    const seenInAsset = new Set<string>();
    for (const raw of a.tags || []) {
      const clean = raw.trim();
      if (!clean) continue;
      const key = clean.toLowerCase();
      if (seenInAsset.has(key)) continue;
      seenInAsset.add(key);
      const entry = map.get(key);
      if (entry) {
        entry.total += 1;
        if (a.online) entry.online += 1;
      } else {
        map.set(key, { tag: clean, total: 1, online: a.online ? 1 : 0 });
      }
    }
  }
  return Array.from(map.values()).sort(
    (a, b) => b.total - a.total || a.tag.localeCompare(b.tag, 'zh-CN'),
  );
}
