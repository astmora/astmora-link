import type { EsDocHit, EsIndexSummary } from '../../lib/opsApi';

export type EsTab = 'indices' | 'browse' | 'search' | 'devtool' | 'dashboard';

export const ES_MARK_COLOR_PRESETS: { label: string; value: string }[] = [
  { label: '无', value: '' },
  { label: '生产红', value: '#ef4444' },
  { label: '预发橙', value: '#f59e0b' },
  { label: '测试蓝', value: '#3b82f6' },
  { label: '开发绿', value: '#10b981' },
  { label: '只读紫', value: '#8b5cf6' },
];

export interface EsIndexGroup {
  key: string;
  label: string;
  indices: EsIndexSummary[];
  totalDocs: number;
  totalBytes: number;
  worstHealth: 'green' | 'yellow' | 'red' | 'unknown';
}

export interface EsFlatField {
  path: string;
  type: string;
}

export interface DevToolBlock {
  index: number;
  method: 'GET' | 'HEAD' | 'OPTIONS' | 'POST' | 'PUT' | 'DELETE';
  path: string;
  body: string;
  startLine: number;
  endLine: number;
  startOffset: number;
  endOffset: number;
}

export function formatBytes(bytes?: number | null): string {
  if (bytes === undefined || bytes === null || !Number.isFinite(bytes) || bytes < 0) {
    return '-';
  }
  if (bytes === 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let val = bytes / 1024;
  let idx = 0;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(val >= 100 ? 0 : val >= 10 ? 1 : 2)} ${units[idx]}`;
}

export function formatNumber(n?: number | null): string {
  if (n === undefined || n === null || !Number.isFinite(n)) return '-';
  return n.toLocaleString('zh-CN');
}

export function healthBadgeClass(health?: string): string {
  switch ((health || '').toLowerCase()) {
    case 'green':
      return 'border-emerald-500/35 bg-emerald-500/12 text-emerald-600 dark:text-emerald-400';
    case 'yellow':
      return 'border-amber-500/35 bg-amber-500/12 text-amber-600 dark:text-amber-400';
    case 'red':
      return 'border-rose-500/35 bg-rose-500/12 text-rose-600 dark:text-rose-400';
    default:
      return 'border-border bg-muted text-muted-foreground';
  }
}

export function healthDotClass(health?: string): string {
  switch ((health || '').toLowerCase()) {
    case 'green':
      return 'bg-emerald-500';
    case 'yellow':
      return 'bg-amber-500';
    case 'red':
      return 'bg-rose-500';
    default:
      return 'bg-muted-foreground/50';
  }
}

function worstHealth(a: string, b: string): 'green' | 'yellow' | 'red' | 'unknown' {
  const rank = (h: string) => {
    const low = h.toLowerCase();
    if (low === 'red') return 3;
    if (low === 'yellow') return 2;
    if (low === 'green') return 1;
    return 0;
  };
  const r = Math.max(rank(a), rank(b));
  return r === 3 ? 'red' : r === 2 ? 'yellow' : r === 1 ? 'green' : 'unknown';
}

/** Groups time-series / rollover / prefixed indices (`logs-2026.12.01` -> `logs-*`) into collapsible groups. */
export function groupIndices(indices: EsIndexSummary[]): EsIndexGroup[] {
  const bucketMap = new Map<string, EsIndexSummary[]>();

  const derivePrefix = (name: string): string => {
    const stripped = name
      .replace(/[-_.]\d{4}[-_.]?\d{2}(?:[-_.]?\d{2})?(?:[-_.]\d+)?$/, '')
      .replace(/[-_]\d{6,}$/, '');
    if (stripped && stripped !== name) {
      return `${stripped}-*`;
    }
    return name;
  };

  for (const idx of indices) {
    const key = derivePrefix(idx.index);
    const list = bucketMap.get(key) ?? [];
    list.push(idx);
    bucketMap.set(key, list);
  }

  const groups: EsIndexGroup[] = [];
  for (const [key, list] of bucketMap.entries()) {
    const sorted = [...list].sort((a, b) => a.index.localeCompare(b.index));
    if (sorted.length === 1 && !key.endsWith('-*')) {
      const single = sorted[0];
      groups.push({
        key: single.index,
        label: single.index,
        indices: sorted,
        totalDocs: single.docsCount,
        totalBytes: single.storeSizeBytes,
        worstHealth: worstHealth(single.health, single.health),
      });
    } else {
      let totalDocs = 0;
      let totalBytes = 0;
      let health: 'green' | 'yellow' | 'red' | 'unknown' = 'green';
      for (const item of sorted) {
        totalDocs += item.docsCount;
        totalBytes += item.storeSizeBytes;
        health = worstHealth(health, item.health);
      }
      groups.push({
        key,
        label: sorted.length === 1 ? sorted[0].index : key,
        indices: sorted,
        totalDocs,
        totalBytes,
        worstHealth: health,
      });
    }
  }

  groups.sort((a, b) => a.label.localeCompare(b.label));
  return groups;
}

/** Flattens ES index `mappings` JSON (supporting both ES 7/8 `mappings.properties` and ES 6 `mappings.<type>.properties`). */
export function extractMappingFields(mappings: Record<string, unknown> | undefined): EsFlatField[] {
  if (!mappings || typeof mappings !== 'object') return [];
  const out: EsFlatField[] = [];
  const seen = new Set<string>();

  const walkProps = (props: Record<string, unknown>, prefix: string) => {
    for (const [field, rawSpec] of Object.entries(props)) {
      if (!rawSpec || typeof rawSpec !== 'object') continue;
      const spec = rawSpec as Record<string, unknown>;
      const fullPath = prefix ? `${prefix}.${field}` : field;
      const fieldType = typeof spec.type === 'string' ? spec.type : spec.properties ? 'object' : 'unknown';
      if (!seen.has(fullPath)) {
        seen.add(fullPath);
        out.push({ path: fullPath, type: fieldType });
      }
      if (spec.fields && typeof spec.fields === 'object') {
        for (const [subName, subRaw] of Object.entries(spec.fields as Record<string, unknown>)) {
          if (subRaw && typeof subRaw === 'object') {
            const subSpec = subRaw as Record<string, unknown>;
            const subPath = `${fullPath}.${subName}`;
            if (!seen.has(subPath)) {
              seen.add(subPath);
              out.push({
                path: subPath,
                type: typeof subSpec.type === 'string' ? subSpec.type : 'keyword',
              });
            }
          }
        }
      }
      if (spec.properties && typeof spec.properties === 'object') {
        walkProps(spec.properties as Record<string, unknown>, fullPath);
      }
    }
  };

  if (mappings.properties && typeof mappings.properties === 'object') {
    walkProps(mappings.properties as Record<string, unknown>, '');
  } else {
    // ES 6 fallback: mappings.<doc_type>.properties
    for (const val of Object.values(mappings)) {
      if (val && typeof val === 'object') {
        const sub = val as Record<string, unknown>;
        if (sub.properties && typeof sub.properties === 'object') {
          walkProps(sub.properties as Record<string, unknown>, '');
        }
      }
    }
  }

  out.sort((a, b) => a.path.localeCompare(b.path));
  return out;
}

export function flattenSourceColumns(hits: EsDocHit[]): string[] {
  const cols = new Set<string>();
  for (const h of hits) {
    if (h._source && typeof h._source === 'object') {
      for (const k of Object.keys(h._source)) {
        cols.add(k);
      }
    }
  }
  return Array.from(cols);
}

/**
 * Resolves a dot-separated field path from a document `_source` object.
 * Literal dotted keys on the root object take precedence if present.
 */
export function getNestedValue(
  obj: Record<string, unknown> | undefined,
  dotPath: string,
): unknown {
  if (!obj || !dotPath) return undefined;
  if (Object.prototype.hasOwnProperty.call(obj, dotPath)) {
    return obj[dotPath];
  }
  const parts = dotPath.split('.');
  let cur: unknown = obj;
  for (let i = 0; i < parts.length; i += 1) {
    if (cur === undefined || cur === null) return undefined;
    const part = parts[i];
    if (Array.isArray(cur)) {
      const rest = parts.slice(i).join('.');
      const collected = cur
        .map((item) =>
          item && typeof item === 'object' && !Array.isArray(item)
            ? getNestedValue(item as Record<string, unknown>, rest)
            : undefined,
        )
        .filter((v) => v !== undefined);
      return collected.length > 0 ? collected : undefined;
    }
    if (typeof cur !== 'object') return undefined;
    cur = (cur as Record<string, unknown>)[part];
  }
  return cur;
}

const NUMERIC_ES_FIELD_TYPES = new Set([
  'long',
  'integer',
  'short',
  'byte',
  'double',
  'float',
  'half_float',
  'scaled_float',
  'unsigned_long',
]);

/** Coerces a filter input string according to its ES mapping type when known. */
export function coerceEsFieldValue(raw: string, fieldType?: string): string | number | boolean {
  const trimmed = raw.trim();
  const normalizedType = (fieldType || '').toLowerCase();
  if (NUMERIC_ES_FIELD_TYPES.has(normalizedType) && trimmed !== '') {
    const num = Number(trimmed);
    if (Number.isFinite(num)) return num;
  }
  if (normalizedType === 'boolean') {
    const low = trimmed.toLowerCase();
    if (low === 'true') return true;
    if (low === 'false') return false;
  }
  return raw;
}

export function formatCellPreview(val: unknown): string {
  if (val === undefined || val === null) return '';
  if (typeof val === 'string') return val;
  if (typeof val === 'number' || typeof val === 'boolean') return String(val);
  try {
    return JSON.stringify(val);
  } catch {
    return String(val);
  }
}

function triggerDownload(filename: string, content: string, mime: string) {
  const blob = new Blob([content], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

function escapeCsvCell(raw: string): string {
  if (raw.includes(',') || raw.includes('"') || raw.includes('\n') || raw.includes('\r')) {
    return `"${raw.replace(/"/g, '""')}"`;
  }
  return raw;
}

/** Exports generic tabular rows (e.g., `_cat` tables) as UTF-8 BOM CSV. */
export function exportRowsAsCsv(
  filename: string,
  columns: string[],
  rows: Record<string, unknown>[],
) {
  const headerLine = columns.map(escapeCsvCell).join(',');
  const dataLines = rows.map((row) =>
    columns.map((c) => escapeCsvCell(formatCellPreview(getNestedValue(row, c)))).join(','),
  );
  triggerDownload(
    filename.endsWith('.csv') ? filename : `${filename}.csv`,
    `\uFEFF${[headerLine, ...dataLines].join('\n')}`,
    'text/csv;charset=utf-8',
  );
}

/** Exports any JSON-serializable payload as a pretty `.json` file. */
export function exportJsonFile(filename: string, data: unknown) {
  triggerDownload(
    filename.endsWith('.json') ? filename : `${filename}.json`,
    JSON.stringify(data, null, 2),
    'application/json;charset=utf-8',
  );
}

export function exportDocsAsJson(filename: string, hits: EsDocHit[]) {
  exportJsonFile(filename, hits);
}

export function exportDocsAsNdjson(filename: string, hits: EsDocHit[]) {
  const lines = hits.map((h) => JSON.stringify(h._source ?? {})).join('\n');
  triggerDownload(
    filename.endsWith('.ndjson') ? filename : `${filename}.ndjson`,
    lines ? `${lines}\n` : '',
    'application/x-ndjson;charset=utf-8',
  );
}

export function exportDocsAsCsv(filename: string, hits: EsDocHit[], columns?: string[]) {
  const cols = columns && columns.length > 0 ? columns : flattenSourceColumns(hits);
  const headers = ['_index', '_id', '_score', ...cols];
  const rows = [headers.map(escapeCsvCell).join(',')];
  for (const h of hits) {
    const vals = [
      h._index || '',
      h._id || '',
      h._score != null ? String(h._score) : '',
      ...cols.map((c) => formatCellPreview(getNestedValue(h._source, c))),
    ];
    rows.push(vals.map(escapeCsvCell).join(','));
  }
  triggerDownload(
    filename.endsWith('.csv') ? filename : `${filename}.csv`,
    `\uFEFF${rows.join('\n')}`,
    'text/csv;charset=utf-8',
  );
}

/** Builds a copy-ready `curl` command for an ES REST request. */
export function buildEsCurlCommand(
  endpointUrl: string,
  req: { method: string; path: string; body?: string },
): string {
  const base = (endpointUrl || 'http://127.0.0.1:9200').replace(/\/$/, '');
  const cleanPath = req.path.startsWith('/') ? req.path : `/${req.path}`;
  const method = req.method.toUpperCase();
  const isNdjson = cleanPath.includes('_bulk') || cleanPath.includes('_msearch');
  const lines = [`curl -X ${method} "${base}${cleanPath}"`];
  if (req.body && req.body.trim()) {
    const ct = isNdjson ? 'application/x-ndjson' : 'application/json';
    const escapedBody = req.body.trim().replace(/'/g, "'\\''");
    lines.push(`  -H "Content-Type: ${ct}"`);
    lines.push(`  -d '${escapedBody}'`);
  }
  return lines.join(' \\\n');
}

const REQUEST_LINE_RE = /^\s*(GET|HEAD|OPTIONS|POST|PUT|DELETE)\s+(\/\S*)\s*$/i;

/** Parses Kibana DevTool-style multi-request text into executable blocks. */
export function parseDevToolBlocks(text: string): DevToolBlock[] {
  const lines = text.split('\n');
  const offsets: number[] = [];
  let acc = 0;
  for (const line of lines) {
    offsets.push(acc);
    acc += line.length + 1;
  }

  const headers: {
    method: DevToolBlock['method'];
    path: string;
    line: number;
  }[] = [];

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.trimStart().startsWith('#') || line.trimStart().startsWith('//')) {
      continue;
    }
    const m = REQUEST_LINE_RE.exec(line);
    if (m) {
      headers.push({
        method: m[1].toUpperCase() as DevToolBlock['method'],
        path: m[2].trim(),
        line: i,
      });
    }
  }

  const blocks: DevToolBlock[] = [];
  for (let idx = 0; idx < headers.length; idx += 1) {
    const cur = headers[idx];
    const nextLine = idx + 1 < headers.length ? headers[idx + 1].line : lines.length;
    let endLine = nextLine - 1;
    while (endLine > cur.line && lines[endLine].trim() === '') {
      endLine -= 1;
    }
    const bodyLines = lines
      .slice(cur.line + 1, endLine + 1)
      .filter((l) => !l.trimStart().startsWith('#') && !l.trimStart().startsWith('//'));
    const body = bodyLines.join('\n').trim();
    const startOffset = offsets[cur.line] ?? 0;
    const endOffset =
      endLine + 1 < offsets.length ? Math.max(startOffset, (offsets[endLine + 1] ?? text.length) - 1) : text.length;
    blocks.push({
      index: idx,
      method: cur.method,
      path: cur.path,
      body,
      startLine: cur.line,
      endLine,
      startOffset,
      endOffset,
    });
  }

  return blocks;
}

export function findActiveBlock(blocks: DevToolBlock[], cursorOffset: number): DevToolBlock | null {
  if (blocks.length === 0) return null;
  for (const b of blocks) {
    if (cursorOffset >= b.startOffset && cursorOffset <= b.endOffset + 1) {
      return b;
    }
  }
  // Fallback to the nearest preceding block before cursor
  let prev = blocks[0];
  for (const b of blocks) {
    if (b.startOffset <= cursorOffset) {
      prev = b;
    }
  }
  return prev;
}

/** Derives an Elasticsearch HTTP endpoint URL from host and optional target port. */
export function deriveEsEndpoint(host: string, port?: number | string | null): string {
  const raw = host.trim();
  if (!raw) return '';
  const parsedPort = typeof port === 'number' ? port : Number.parseInt(String(port ?? ''), 10);
  const validPort = Number.isFinite(parsedPort) && parsedPort > 0 && parsedPort <= 65535 ? parsedPort : undefined;

  const hasExplicitPort = (authority: string): boolean => {
    const atIdx = authority.lastIndexOf('@');
    const hp = atIdx >= 0 ? authority.slice(atIdx + 1) : authority;
    return hp.startsWith('[') ? hp.includes(']:') : hp.includes(':');
  };

  if (raw.startsWith('http://') || raw.startsWith('https://')) {
    const scheme = raw.startsWith('https://') ? 'https' : 'http';
    const rest = raw.slice(scheme.length + 3);
    const slashIdx = rest.indexOf('/');
    const authority = slashIdx >= 0 ? rest.slice(0, slashIdx) : rest;
    const suffix = slashIdx >= 0 ? rest.slice(slashIdx) : '';
    if (!authority || hasExplicitPort(authority)) {
      return raw;
    }
    const defaultPort = scheme === 'https' ? 443 : 80;
    if (validPort && validPort !== defaultPort) {
      return `${scheme}://${authority}:${validPort}${suffix}`;
    }
    return `${scheme}://${authority}${suffix}`;
  }

  const slashIdx = raw.indexOf('/');
  const authority = slashIdx >= 0 ? raw.slice(0, slashIdx) : raw;
  const suffix = slashIdx >= 0 ? raw.slice(slashIdx) : '';
  const effPort = validPort ?? 9200;
  const scheme = effPort === 443 ? 'https' : 'http';
  if (hasExplicitPort(authority)) {
    return `${scheme}://${raw}`;
  }
  return effPort === 443
    ? `https://${authority}${suffix}`
    : `http://${authority}:${effPort}${suffix}`;
}
