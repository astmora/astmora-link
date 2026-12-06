import type { RedisKeySummary } from '../../lib/opsApi';

export type RedisTab = 'keys' | 'status' | 'slowlog' | 'cli' | 'pubsub';

export interface KeyTreeNode {
  id: string;
  kind: 'folder' | 'key';
  label: string;
  fullKey: string;
  keySummary?: RedisKeySummary;
  keyCount: number;
  children: KeyTreeNode[];
}

export interface RedisCommandCatalogItem {
  cmd: string;
  syntax: string;
  group: string;
  summary: string;
  readonly: boolean;
}

export const MARK_COLOR_PRESETS: { label: string; value: string }[] = [
  { label: '无', value: '' },
  { label: '生产红', value: '#ef4444' },
  { label: '预发橙', value: '#f59e0b' },
  { label: '测试蓝', value: '#3b82f6' },
  { label: '开发绿', value: '#10b981' },
  { label: '只读紫', value: '#8b5cf6' },
];

export const REDIS_TYPE_OPTIONS = [
  { value: '', label: '全部类型' },
  { value: 'string', label: 'string' },
  { value: 'hash', label: 'hash' },
  { value: 'list', label: 'list' },
  { value: 'set', label: 'set' },
  { value: 'zset', label: 'zset' },
  { value: 'stream', label: 'stream' },
  { value: 'json', label: 'json' },
] as const;

export function keyTypeBadgeClass(kind: string): string {
  switch (kind.toLowerCase()) {
    case 'string':
      return 'border-sky-500/30 bg-sky-500/10 text-sky-600 dark:text-sky-400';
    case 'hash':
      return 'border-amber-500/30 bg-amber-500/10 text-amber-600 dark:text-amber-400';
    case 'list':
      return 'border-emerald-500/30 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400';
    case 'set':
      return 'border-violet-500/30 bg-violet-500/10 text-violet-600 dark:text-violet-400';
    case 'zset':
      return 'border-rose-500/30 bg-rose-500/10 text-rose-600 dark:text-rose-400';
    case 'stream':
      return 'border-cyan-500/30 bg-cyan-500/10 text-cyan-600 dark:text-cyan-400';
    case 'json':
      return 'border-indigo-500/30 bg-indigo-500/10 text-indigo-600 dark:text-indigo-400';
    default:
      return 'border-border bg-muted text-muted-foreground';
  }
}

export function formatBytes(bytes?: number | null): string {
  if (bytes === undefined || bytes === null || !Number.isFinite(bytes) || bytes < 0) {
    return '-';
  }
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let val = bytes / 1024;
  let idx = 0;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(val >= 100 ? 0 : val >= 10 ? 1 : 2)} ${units[idx]}`;
}

export function formatTtlHuman(ttl: number): string {
  if (ttl === -1) return '永不过期';
  if (ttl === -2) return '已过期/未知';
  if (ttl <= 0) return '0s';
  const d = Math.floor(ttl / 86400);
  const h = Math.floor((ttl % 86400) / 3600);
  const m = Math.floor((ttl % 3600) / 60);
  const s = ttl % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  if (d > 0) return `${d}d ${pad(h)}:${pad(m)}:${pad(s)}`;
  return `${pad(h)}:${pad(m)}:${pad(s)}`;
}

export function formatUptime(seconds?: number): string {
  if (!seconds || seconds <= 0) return '0s';
  const d = Math.floor(seconds / 86400);
  const h = Math.floor((seconds % 86400) / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  if (d > 0) return `${d}天 ${h}小时`;
  if (h > 0) return `${h}小时 ${m}分`;
  return `${m}分 ${seconds % 60}秒`;
}

export function formatDurationUs(us: number): string {
  if (us < 1000) return `${us} µs`;
  if (us < 1_000_000) return `${(us / 1000).toFixed(2)} ms`;
  return `${(us / 1_000_000).toFixed(2)} s`;
}

export function buildKeyTree(keys: RedisKeySummary[], separator: string): KeyTreeNode[] {
  const sep = separator || ':';
  const roots: KeyTreeNode[] = [];

  interface MutableDir {
    id: string;
    label: string;
    fullKey: string;
    dirs: Map<string, MutableDir>;
    leaves: KeyTreeNode[];
  }

  const rootDir: MutableDir = {
    id: 'dir:',
    label: '',
    fullKey: '',
    dirs: new Map(),
    leaves: [],
  };

  for (const item of keys) {
    const parts = item.key.split(sep);
    if (parts.length <= 1) {
      rootDir.leaves.push({
        id: `key:${item.key}`,
        kind: 'key',
        label: item.key,
        fullKey: item.key,
        keySummary: item,
        keyCount: 1,
        children: [],
      });
      continue;
    }

    let cur = rootDir;
    let prefixAcc = '';
    for (let i = 0; i < parts.length - 1; i += 1) {
      const seg = parts[i];
      prefixAcc = i === 0 ? seg : `${prefixAcc}${sep}${seg}`;
      let child = cur.dirs.get(seg);
      if (!child) {
        child = {
          id: `dir:${prefixAcc}`,
          label: seg || '(empty)',
          fullKey: prefixAcc,
          dirs: new Map(),
          leaves: [],
        };
        cur.dirs.set(seg, child);
      }
      cur = child;
    }

    const leafLabel = parts[parts.length - 1] || item.key;
    cur.leaves.push({
      id: `key:${item.key}`,
      kind: 'key',
      label: leafLabel,
      fullKey: item.key,
      keySummary: item,
      keyCount: 1,
      children: [],
    });
  }

  const finalize = (dir: MutableDir): KeyTreeNode[] => {
    const folders: KeyTreeNode[] = [];
    for (const sub of dir.dirs.values()) {
      const children = finalize(sub);
      const count = children.reduce((sum, c) => sum + c.keyCount, 0);
      folders.push({
        id: sub.id,
        kind: 'folder',
        label: sub.label,
        fullKey: sub.fullKey,
        keyCount: count,
        children,
      });
    }
    folders.sort((a, b) =>
      a.label.localeCompare(b.label, undefined, { numeric: true, sensitivity: 'base' }),
    );
    const leaves = [...dir.leaves].sort((a, b) =>
      a.label.localeCompare(b.label, undefined, { numeric: true, sensitivity: 'base' }),
    );
    return [...folders, ...leaves];
  };

  roots.push(...finalize(rootDir));
  return roots;
}

export function collectFolderIds(nodes: KeyTreeNode[]): string[] {
  const ids: string[] = [];
  for (const node of nodes) {
    if (node.kind === 'folder') {
      ids.push(node.id);
      ids.push(...collectFolderIds(node.children));
    }
  }
  return ids;
}

export function collectLeafKeys(node: KeyTreeNode): string[] {
  if (node.kind === 'key') return [node.fullKey];
  const out: string[] = [];
  for (const child of node.children) {
    out.push(...collectLeafKeys(child));
  }
  return out;
}

export const REDIS_COMMAND_CATALOG: RedisCommandCatalogItem[] = [
  { cmd: 'PING', syntax: 'PING [message]', group: 'Connection', summary: '测试连接是否存活', readonly: true },
  { cmd: 'ECHO', syntax: 'ECHO message', group: 'Connection', summary: '回显指定字符串', readonly: true },
  { cmd: 'INFO', syntax: 'INFO [section]', group: 'Server', summary: '获取服务器运行指标与统计', readonly: true },
  { cmd: 'DBSIZE', syntax: 'DBSIZE', group: 'Server', summary: '返回当前数据库键总数', readonly: true },
  { cmd: 'TIME', syntax: 'TIME', group: 'Server', summary: '返回服务器 Unix 时间与微秒', readonly: true },
  { cmd: 'SLOWLOG', syntax: 'SLOWLOG GET [count] | LEN', group: 'Server', summary: '查询慢查询日志', readonly: true },
  { cmd: 'CLIENT', syntax: 'CLIENT LIST | INFO | GETNAME', group: 'Server', summary: '查看当前连接的客户端', readonly: true },
  { cmd: 'CONFIG', syntax: 'CONFIG GET parameter', group: 'Server', summary: '读取服务端运行时配置（只读 GET）', readonly: true },
  { cmd: 'MEMORY', syntax: 'MEMORY USAGE key | STATS', group: 'Server', summary: '查看键或实例内存占用', readonly: true },
  { cmd: 'OBJECT', syntax: 'OBJECT ENCODING|IDLETIME|FREQ|REFCOUNT key', group: 'Key', summary: '检查键内部编码或空闲信息', readonly: true },
  { cmd: 'SCAN', syntax: 'SCAN cursor [MATCH pattern] [COUNT count] [TYPE type]', group: 'Key', summary: '非阻塞迭代数据库键空间', readonly: true },
  { cmd: 'KEYS', syntax: 'KEYS pattern', group: 'Key', summary: '按模式查找键（生产慎用）', readonly: false },
  { cmd: 'TYPE', syntax: 'TYPE key', group: 'Key', summary: '获取键的数据类型', readonly: true },
  { cmd: 'EXISTS', syntax: 'EXISTS key [key ...]', group: 'Key', summary: '检查键是否存在', readonly: true },
  { cmd: 'TTL', syntax: 'TTL key', group: 'Key', summary: '获取键剩余过期秒数', readonly: true },
  { cmd: 'PTTL', syntax: 'PTTL key', group: 'Key', summary: '获取键剩余过期毫秒数', readonly: true },
  { cmd: 'EXPIRE', syntax: 'EXPIRE key seconds', group: 'Key', summary: '设置键过期时间（秒）', readonly: false },
  { cmd: 'PERSIST', syntax: 'PERSIST key', group: 'Key', summary: '移除键过期时间使其永久', readonly: false },
  { cmd: 'RENAME', syntax: 'RENAME key newkey', group: 'Key', summary: '重命名键（覆盖目标）', readonly: false },
  { cmd: 'RENAMENX', syntax: 'RENAMENX key newkey', group: 'Key', summary: '仅当目标不存在时重命名', readonly: false },
  { cmd: 'DEL', syntax: 'DEL key [key ...]', group: 'Key', summary: '同步删除一个或多个键', readonly: false },
  { cmd: 'UNLINK', syntax: 'UNLINK key [key ...]', group: 'Key', summary: '异步非阻塞删除键', readonly: false },
  { cmd: 'GET', syntax: 'GET key', group: 'String', summary: '获取 String 键值', readonly: true },
  { cmd: 'MGET', syntax: 'MGET key [key ...]', group: 'String', summary: '批量获取多个 String 键', readonly: true },
  { cmd: 'SET', syntax: 'SET key value [EX seconds] [KEEPTTL] [NX|XX]', group: 'String', summary: '设置 String 键值', readonly: false },
  { cmd: 'SETEX', syntax: 'SETEX key seconds value', group: 'String', summary: '设置键值并附带过期时间', readonly: false },
  { cmd: 'SETNX', syntax: 'SETNX key value', group: 'String', summary: '仅当键不存在时设置值', readonly: false },
  { cmd: 'INCR', syntax: 'INCR key', group: 'String', summary: '整数值自增 1', readonly: false },
  { cmd: 'DECR', syntax: 'DECR key', group: 'String', summary: '整数值自减 1', readonly: false },
  { cmd: 'INCRBY', syntax: 'INCRBY key increment', group: 'String', summary: '整数值增加指定步长', readonly: false },
  { cmd: 'APPEND', syntax: 'APPEND key value', group: 'String', summary: '向 String 末尾追加内容', readonly: false },
  { cmd: 'STRLEN', syntax: 'STRLEN key', group: 'String', summary: '获取 String 字节长度', readonly: true },
  { cmd: 'GETBIT', syntax: 'GETBIT key offset', group: 'Bitmap', summary: '读取指定位偏移的值', readonly: true },
  { cmd: 'SETBIT', syntax: 'SETBIT key offset value', group: 'Bitmap', summary: '设置指定位偏移的 0/1', readonly: false },
  { cmd: 'BITCOUNT', syntax: 'BITCOUNT key [start end]', group: 'Bitmap', summary: '统计位图中置为 1 的位数', readonly: true },
  { cmd: 'HGET', syntax: 'HGET key field', group: 'Hash', summary: '获取 Hash 指定字段值', readonly: true },
  { cmd: 'HMGET', syntax: 'HMGET key field [field ...]', group: 'Hash', summary: '批量获取 Hash 多个字段', readonly: true },
  { cmd: 'HGETALL', syntax: 'HGETALL key', group: 'Hash', summary: '获取 Hash 全部字段与值', readonly: true },
  { cmd: 'HKEYS', syntax: 'HKEYS key', group: 'Hash', summary: '获取 Hash 所有字段名', readonly: true },
  { cmd: 'HVALS', syntax: 'HVALS key', group: 'Hash', summary: '获取 Hash 所有字段值', readonly: true },
  { cmd: 'HLEN', syntax: 'HLEN key', group: 'Hash', summary: '获取 Hash 字段数量', readonly: true },
  { cmd: 'HEXISTS', syntax: 'HEXISTS key field', group: 'Hash', summary: '判断 Hash 字段是否存在', readonly: true },
  { cmd: 'HSCAN', syntax: 'HSCAN key cursor [MATCH pattern] [COUNT count]', group: 'Hash', summary: '迭代 Hash 内部字段', readonly: true },
  { cmd: 'HSET', syntax: 'HSET key field value [field value ...]', group: 'Hash', summary: '设置 Hash 字段值', readonly: false },
  { cmd: 'HDEL', syntax: 'HDEL key field [field ...]', group: 'Hash', summary: '删除 Hash 字段', readonly: false },
  { cmd: 'HINCRBY', syntax: 'HINCRBY key field increment', group: 'Hash', summary: 'Hash 字段整数递增', readonly: false },
  { cmd: 'LRANGE', syntax: 'LRANGE key start stop', group: 'List', summary: '按区间读取 List 元素', readonly: true },
  { cmd: 'LINDEX', syntax: 'LINDEX key index', group: 'List', summary: '按索引读取 List 元素', readonly: true },
  { cmd: 'LLEN', syntax: 'LLEN key', group: 'List', summary: '获取 List 长度', readonly: true },
  { cmd: 'LPUSH', syntax: 'LPUSH key element [element ...]', group: 'List', summary: '从左侧插入 List 元素', readonly: false },
  { cmd: 'RPUSH', syntax: 'RPUSH key element [element ...]', group: 'List', summary: '从右侧插入 List 元素', readonly: false },
  { cmd: 'LPOP', syntax: 'LPOP key [count]', group: 'List', summary: '从左侧弹出元素', readonly: false },
  { cmd: 'RPOP', syntax: 'RPOP key [count]', group: 'List', summary: '从右侧弹出元素', readonly: false },
  { cmd: 'LSET', syntax: 'LSET key index element', group: 'List', summary: '修改 List 指定索引元素', readonly: false },
  { cmd: 'LREM', syntax: 'LREM key count element', group: 'List', summary: '移除指定值的 List 元素', readonly: false },
  { cmd: 'LTRIM', syntax: 'LTRIM key start stop', group: 'List', summary: '裁剪 List 只保留区间元素', readonly: false },
  { cmd: 'SMEMBERS', syntax: 'SMEMBERS key', group: 'Set', summary: '返回 Set 所有成员', readonly: true },
  { cmd: 'SCARD', syntax: 'SCARD key', group: 'Set', summary: '获取 Set 成员总数', readonly: true },
  { cmd: 'SISMEMBER', syntax: 'SISMEMBER key member', group: 'Set', summary: '判断成员是否在 Set 中', readonly: true },
  { cmd: 'SSCAN', syntax: 'SSCAN key cursor [MATCH pattern] [COUNT count]', group: 'Set', summary: '迭代 Set 成员', readonly: true },
  { cmd: 'SADD', syntax: 'SADD key member [member ...]', group: 'Set', summary: '向 Set 添加成员', readonly: false },
  { cmd: 'SREM', syntax: 'SREM key member [member ...]', group: 'Set', summary: '从 Set 移除成员', readonly: false },
  { cmd: 'ZRANGE', syntax: 'ZRANGE key start stop [WITHSCORES]', group: 'ZSet', summary: '按排名读取 ZSet 成员', readonly: true },
  { cmd: 'ZREVRANGE', syntax: 'ZREVRANGE key start stop [WITHSCORES]', group: 'ZSet', summary: '按排名倒序读取 ZSet', readonly: true },
  { cmd: 'ZRANGEBYSCORE', syntax: 'ZRANGEBYSCORE key min max [WITHSCORES]', group: 'ZSet', summary: '按分数范围读取 ZSet', readonly: true },
  { cmd: 'ZSCORE', syntax: 'ZSCORE key member', group: 'ZSet', summary: '查询 ZSet 成员分数', readonly: true },
  { cmd: 'ZRANK', syntax: 'ZRANK key member', group: 'ZSet', summary: '查询成员正序排名', readonly: true },
  { cmd: 'ZCARD', syntax: 'ZCARD key', group: 'ZSet', summary: '获取 ZSet 成员数', readonly: true },
  { cmd: 'ZCOUNT', syntax: 'ZCOUNT key min max', group: 'ZSet', summary: '统计分数区间内的成员数', readonly: true },
  { cmd: 'ZSCAN', syntax: 'ZSCAN key cursor [MATCH pattern] [COUNT count]', group: 'ZSet', summary: '迭代 ZSet 成员与分数', readonly: true },
  { cmd: 'ZADD', syntax: 'ZADD key score member [score member ...]', group: 'ZSet', summary: '添加或更新 ZSet 成员分数', readonly: false },
  { cmd: 'ZREM', syntax: 'ZREM key member [member ...]', group: 'ZSet', summary: '移除 ZSet 成员', readonly: false },
  { cmd: 'ZINCRBY', syntax: 'ZINCRBY key increment member', group: 'ZSet', summary: '增加 ZSet 成员分数', readonly: false },
  { cmd: 'XLEN', syntax: 'XLEN key', group: 'Stream', summary: '获取 Stream 消息总数', readonly: true },
  { cmd: 'XRANGE', syntax: 'XRANGE key start end [COUNT count]', group: 'Stream', summary: '正序读取 Stream 消息', readonly: true },
  { cmd: 'XREVRANGE', syntax: 'XREVRANGE key end start [COUNT count]', group: 'Stream', summary: '倒序读取 Stream 消息', readonly: true },
  { cmd: 'XADD', syntax: 'XADD key * field value [field value ...]', group: 'Stream', summary: '向 Stream 追加消息条目', readonly: false },
  { cmd: 'XDEL', syntax: 'XDEL key id [id ...]', group: 'Stream', summary: '按 ID 删除 Stream 消息', readonly: false },
  { cmd: 'JSON.GET', syntax: 'JSON.GET key [path]', group: 'JSON', summary: '读取 RedisJSON 文档', readonly: true },
  { cmd: 'JSON.SET', syntax: 'JSON.SET key path value', group: 'JSON', summary: '写入 RedisJSON 文档', readonly: false },
  { cmd: 'PUBLISH', syntax: 'PUBLISH channel message', group: 'Pub/Sub', summary: '向指定频道发布消息', readonly: false },
];
