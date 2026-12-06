import type { MysqlColumnInfo, MysqlTableInfo, OpsAssetRef } from '../../lib/opsApi';

export interface MysqlWorkbenchProps {
  asset: OpsAssetRef;
  allMysqlAssets: OpsAssetRef[];
  accessKey: string;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
  onBackToOverview?: () => void;
  onOpenVault?: () => void;
}

export type MysqlViewMode = 'query' | 'ddl' | 'diff';

export interface QuerySubTab {
  id: string;
  title: string;
  sql: string;
}

export interface SqlHistoryEntry {
  sql: string;
  at: string;
  elapsedMs: number;
  ok: boolean;
}

export type SqlDriverId = 'mysql' | 'postgres' | 'sqlite';

export interface EditingCellState {
  rowIdx: number;
  colName: string;
  draft: string;
  isNull: boolean;
}

export const PAGE_SIZE = 100;

export const SYSTEM_DATABASES = new Set([
  'information_schema',
  'performance_schema',
  'mysql',
  'sys',
]);

export const LAST_DB_STORAGE_PREFIX = 'moralink.db.lastDb:';

export function loadLastSelectedDb(assetId: string): string {
  if (!assetId) return '';
  try {
    return window.localStorage.getItem(`${LAST_DB_STORAGE_PREFIX}${assetId}`)?.trim() || '';
  } catch {
    return '';
  }
}

export function saveLastSelectedDb(assetId: string, dbName: string): void {
  const trimmed = dbName.trim();
  if (!assetId || !trimmed) return;
  try {
    window.localStorage.setItem(`${LAST_DB_STORAGE_PREFIX}${assetId}`, trimmed);
  } catch {
    // ignore storage failures
  }
}

export function pickDefaultDatabase(
  dbs: string[],
  preferredDb?: string,
  prevDb?: string,
  fallbackDb?: string,
): string {
  if (preferredDb && dbs.includes(preferredDb)) return preferredDb;
  if (fallbackDb && dbs.includes(fallbackDb)) return fallbackDb;
  if (prevDb && dbs.includes(prevDb)) return prevDb;
  const nonSys = dbs.find((d) => !SYSTEM_DATABASES.has(d.toLowerCase()));
  return nonSys ?? dbs[0] ?? '';
}

export function resolveSqlDriverId(kind?: string): SqlDriverId {
  const norm = (kind || '').trim().toLowerCase();
  if (norm === 'postgres' || norm === 'postgresql' || norm === 'pg') return 'postgres';
  if (norm === 'sqlite' || norm === 'sqlite3') return 'sqlite';
  return 'mysql';
}

export function defaultQueryForDriver(driverId: SqlDriverId): string {
  if (driverId === 'postgres') {
    return 'SELECT version() AS postgres_version, NOW() AS server_time;';
  }
  if (driverId === 'sqlite') {
    return "SELECT sqlite_version() AS sqlite_version, name, type FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name;";
  }
  return 'SELECT VERSION() AS mysql_version, NOW() AS server_time;';
}

export function escapeIdent(ident: string, quote = '`'): string {
  const escaped = ident.replaceAll(quote, `${quote}${quote}`);
  return `${quote}${escaped}${quote}`;
}

export function formatQualifiedTable(
  driverId: SqlDriverId,
  database: string,
  tableName: string,
  quote: string,
): string {
  if (driverId === 'mysql') {
    return `${escapeIdent(database, quote)}.${escapeIdent(tableName, quote)}`;
  }
  if (tableName.includes('.')) {
    return tableName
      .split('.')
      .map((part) => escapeIdent(part.trim(), quote))
      .join('.');
  }
  return escapeIdent(tableName, quote);
}

export function formatSqlQuery(raw: string): string {
  const collapsed = raw.replace(/\s+/g, ' ').trim();
  if (!collapsed) return raw;
  const keywords = [
    'SELECT',
    'FROM',
    'WHERE',
    'GROUP BY',
    'ORDER BY',
    'HAVING',
    'LIMIT',
    'SET',
    'VALUES',
    'INNER JOIN',
    'LEFT JOIN',
    'RIGHT JOIN',
  ];
  let formatted = collapsed;
  for (const kw of keywords) {
    formatted = formatted.replace(new RegExp(`\\b${kw}\\b`, 'gi'), `\n${kw}`);
  }
  return formatted.replace(/^\n+/, '').replace(/,\s*/g, ', ').trim();
}

export function cellToDisplay(val: unknown): string {
  if (val === null || val === undefined) return 'NULL';
  if (typeof val === 'string') return val;
  if (typeof val === 'number' || typeof val === 'boolean') return String(val);
  return JSON.stringify(val);
}

export function triggerDownload(filename: string, mime: string, content: string): void {
  const blob = new Blob([content], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}

export type SqlTypeCategory = 'num' | 'str' | 'date' | 'json' | 'bin' | 'bool' | 'other';

export function formatCompactSqlType(rawType: string): {
  short: string;
  category: SqlTypeCategory;
} {
  const normalized = (rawType || '').trim().toLowerCase().replace(/\s+/g, ' ');
  if (!normalized) return { short: '-', category: 'other' };

  let short = normalized
    .replace(/\bcharacter varying\b/g, 'varchar')
    .replace(/\btimestamp(\(\d+\))?\s+without time zone\b/g, 'timestamp$1')
    .replace(/\btimestamp(\(\d+\))?\s+with time zone\b/g, 'timestamptz$1')
    .replace(/\btime(\(\d+\))?\s+without time zone\b/g, 'time$1')
    .replace(/\bdouble precision\b/g, 'double')
    .replace(/\bboolean\b/g, 'bool');

  // Compact unsigned integers: e.g. bigint(20) unsigned -> ubigint
  const unsignedMatch = /^(bigint|mediumint|smallint|tinyint|integer|int)(?:\(\d+\))?\s+unsigned\b(.*)$/.exec(
    short,
  );
  if (unsignedMatch) {
    const base = unsignedMatch[1] === 'integer' ? 'int' : unsignedMatch[1];
    const tail = unsignedMatch[2]?.trim();
    short = `u${base}${tail ? ` ${tail}` : ''}`;
  } else {
    // Strip redundant display widths on signed integers except tinyint(1) bool convention
    if (!/^tinyint\(1\)$/.test(short)) {
      short = short
        .replace(/^(bigint|mediumint|smallint|tinyint|int)\(\d+\)$/, '$1');
    }
  }

  let category: SqlTypeCategory = 'other';
  if (/^(tinyint\(1\)|bool)$/.test(short)) {
    category = 'bool';
  } else if (
    /^u?(tinyint|smallint|mediumint|int|bigint|integer)|^(decimal|numeric|float|double|real|serial|bigserial|smallserial|bit|year)/.test(
      short,
    )
  ) {
    category = 'num';
  } else if (
    /^(varchar|char|tinytext|mediumtext|longtext|text|enum|set|citext|uuid|nvarchar|nchar)/.test(
      short,
    )
  ) {
    category = 'str';
  } else if (/^(datetime|timestamp|timestamptz|date|time|interval)/.test(short)) {
    category = 'date';
  } else if (/^jsonb?$/.test(short)) {
    category = 'json';
  } else if (/^(tinyblob|mediumblob|longblob|blob|binary|varbinary|bytea)/.test(short)) {
    category = 'bin';
  }

  return { short, category };
}

export function formatCompactRowCount(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0';
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, '')}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1).replace(/\.0$/, '')}k`;
  return String(Math.round(n));
}

export function formatSqlLiteral(val: unknown): string {
  if (val === null || val === undefined) return 'NULL';
  if (typeof val === 'number') return Number.isFinite(val) ? String(val) : 'NULL';
  if (typeof val === 'boolean') return val ? 'TRUE' : 'FALSE';
  const raw = typeof val === 'string' ? val : JSON.stringify(val);
  return `'${raw.replaceAll("'", "''")}'`;
}

function defaultPlaceholderForColumn(col: MysqlColumnInfo): string {
  if (col.nullable) return 'NULL';
  const { category, short } = formatCompactSqlType(col.columnType);
  if (category === 'num') return '0';
  if (category === 'bool') return short === 'bool' ? 'FALSE' : '0';
  if (category === 'date') return short === 'date' ? 'CURRENT_DATE' : 'NOW()';
  if (category === 'json') return "'{}'";
  return "''";
}

export function buildTableSelectSql(
  driverId: SqlDriverId,
  db: string,
  tbl: MysqlTableInfo,
  quote: string,
  limit = PAGE_SIZE,
): string {
  const qualified = formatQualifiedTable(driverId, db, tbl.name, quote);
  if (tbl.columns.length === 0) {
    return `SELECT * FROM ${qualified} LIMIT ${limit};`;
  }
  const cols = tbl.columns.map((c) => escapeIdent(c.name, quote));
  if (cols.length <= 6) {
    return `SELECT ${cols.join(', ')}\nFROM ${qualified}\nLIMIT ${limit};`;
  }
  return `SELECT\n  ${cols.join(',\n  ')}\nFROM ${qualified}\nLIMIT ${limit};`;
}

export function buildTableInsertSql(
  driverId: SqlDriverId,
  db: string,
  tbl: MysqlTableInfo,
  quote: string,
): string {
  const qualified = formatQualifiedTable(driverId, db, tbl.name, quote);
  const editableCols = tbl.columns.filter(
    (c) => !c.extra.toLowerCase().includes('auto_increment'),
  );
  const targetCols = editableCols.length > 0 ? editableCols : tbl.columns;
  if (targetCols.length === 0) {
    return `INSERT INTO ${qualified} () VALUES ();`;
  }
  const colList = targetCols.map((c) => escapeIdent(c.name, quote)).join(', ');
  const valList = targetCols.map((c) => defaultPlaceholderForColumn(c)).join(', ');
  return `INSERT INTO ${qualified} (${colList})\nVALUES (${valList});`;
}

export function buildTableUpdateSql(
  driverId: SqlDriverId,
  db: string,
  tbl: MysqlTableInfo,
  quote: string,
): string {
  const qualified = formatQualifiedTable(driverId, db, tbl.name, quote);
  const pkCols = tbl.columns.filter((c) => c.isPrimaryKey);
  const setCols = tbl.columns.filter((c) => !c.isPrimaryKey);
  const effectiveSet = setCols.length > 0 ? setCols : tbl.columns;
  const setExprs =
    effectiveSet.length > 0
      ? effectiveSet
          .slice(0, 8)
          .map((c) => `${escapeIdent(c.name, quote)} = ${defaultPlaceholderForColumn(c)}`)
          .join(',\n  ')
      : `${escapeIdent('col', quote)} = ''`;
  const whereClause =
    pkCols.length > 0
      ? pkCols
          .map((c) => `${escapeIdent(c.name, quote)} = ${defaultPlaceholderForColumn(c)}`)
          .join(' AND ')
      : tbl.columns[0]
        ? `${escapeIdent(tbl.columns[0].name, quote)} = ${defaultPlaceholderForColumn(tbl.columns[0])}`
        : '1 = 0';
  return `UPDATE ${qualified}\nSET\n  ${setExprs}\nWHERE ${whereClause};`;
}

export function buildTableDeleteSql(
  driverId: SqlDriverId,
  db: string,
  tbl: MysqlTableInfo,
  quote: string,
): string {
  const qualified = formatQualifiedTable(driverId, db, tbl.name, quote);
  const pkCols = tbl.columns.filter((c) => c.isPrimaryKey);
  const whereClause =
    pkCols.length > 0
      ? pkCols
          .map((c) => `${escapeIdent(c.name, quote)} = ${defaultPlaceholderForColumn(c)}`)
          .join(' AND ')
      : tbl.columns[0]
        ? `${escapeIdent(tbl.columns[0].name, quote)} = ${defaultPlaceholderForColumn(tbl.columns[0])}`
        : '1 = 0';
  return `DELETE FROM ${qualified}\nWHERE ${whereClause};`;
}

export function buildRowInsertSql(
  driverId: SqlDriverId,
  db: string,
  tableName: string,
  colNames: string[],
  row: unknown[],
  quote: string,
): string {
  const qualified = formatQualifiedTable(driverId, db, tableName, quote);
  const cols = colNames.map((c) => escapeIdent(c, quote)).join(', ');
  const vals = colNames.map((_, idx) => formatSqlLiteral(row[idx])).join(', ');
  return `INSERT INTO ${qualified} (${cols})\nVALUES (${vals});`;
}
