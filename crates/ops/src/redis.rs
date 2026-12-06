use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    time::Duration,
};

use base64::Engine as _;
use flate2::{
    Compression,
    read::{DeflateDecoder, GzDecoder, ZlibDecoder},
    write::{DeflateEncoder, GzEncoder, ZlibEncoder},
};
use redis::{
    AsyncConnectionConfig, ConnectionAddr, ConnectionInfo, ProtocolVersion, RedisConnectionInfo,
    Value as RedisValue, aio::MultiplexedConnection,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::{OpsError, OpsResult};

const MAX_DECODE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_BATCH_KEYS: usize = 5000;

#[derive(Debug, Clone)]
pub struct RedisEndpointConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub database: i64,
    pub tls: bool,
    pub tls_skip_verify: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RedisDbKeyspaceInfo {
    pub keys: i64,
    pub expires: i64,
    pub avg_ttl: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisServerInfo {
    pub version: String,
    pub role: String,
    pub used_memory_human: String,
    pub connected_clients: u64,
    pub uptime_in_seconds: u64,
    pub dbsize: i64,
    pub db: i64,
    pub keyspace: BTreeMap<String, i64>,
    pub databases: i64,
    pub used_memory: u64,
    pub used_memory_peak_human: String,
    pub instantaneous_ops_per_sec: u64,
    pub instantaneous_input_kbps: f64,
    pub instantaneous_output_kbps: f64,
    pub keyspace_hits: u64,
    pub keyspace_misses: u64,
    pub blocked_clients: u64,
    pub total_commands_processed: u64,
    pub os: String,
    pub redis_mode: String,
    pub tcp_port: u16,
    pub keyspace_detail: BTreeMap<String, RedisDbKeyspaceInfo>,
    pub sections: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisKeySummary {
    pub key: String,
    pub key_type: String,
    pub ttl: i64,
}

#[derive(Debug, Clone, Default)]
pub struct RedisScanOptions {
    pub pattern: String,
    pub key_type: Option<String>,
    pub exact: bool,
    pub cursor: u64,
    pub count: usize,
    pub include_meta: bool,
    pub max_rounds: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisScanPage {
    pub next_cursor: String,
    pub keys: Vec<RedisKeySummary>,
    pub done: bool,
    pub scanned_rounds: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RedisKeyDetailOptions {
    pub key: String,
    pub cursor: u64,
    pub stream_cursor: Option<String>,
    pub count: usize,
    pub match_pattern: Option<String>,
    pub decode: Option<String>,
    pub format: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisKeyDetail {
    pub key: String,
    pub exists: bool,
    pub key_type: String,
    pub ttl: i64,
    pub length: Option<usize>,
    pub value: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub is_binary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_decode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatted_value: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisSetKeyInput {
    #[serde(default)]
    pub db: Option<i64>,
    pub key: String,
    pub key_type: String,
    #[serde(default)]
    pub ttl: Option<i64>,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub old_field: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub encode: Option<String>,
    #[serde(default)]
    pub input_encoding: Option<String>,
    #[serde(default)]
    pub preserve_ttl: Option<bool>,
    #[serde(default)]
    pub index: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisCliResult {
    pub command: String,
    pub text: String,
    pub json: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisSlowLogEntry {
    pub id: i64,
    pub timestamp: i64,
    pub duration_us: i64,
    pub command: String,
    pub args: Vec<String>,
    pub client_addr: String,
    pub client_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisClientEntry {
    pub id: String,
    pub addr: String,
    pub name: String,
    pub db: String,
    pub age: String,
    pub idle: String,
    pub flags: String,
    pub cmd: String,
    pub sub: String,
    pub psub: String,
    pub qbuf: String,
    pub obl: String,
    pub oll: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisBatchDeleteResult {
    pub matched: usize,
    pub removed: i64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisExportEntry {
    pub key: String,
    pub key_type: String,
    pub ttl: i64,
    pub value: Value,
    pub is_binary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_base64: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisImportEntry {
    pub key: String,
    pub key_type: String,
    #[serde(default)]
    pub ttl: Option<i64>,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default)]
    pub raw_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisImportResult {
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

fn build_connection_info(
    cfg: &RedisEndpointConfig,
    db_override: Option<i64>,
) -> OpsResult<(ConnectionInfo, i64)> {
    let db = db_override.unwrap_or(cfg.database);
    if !(0..=1024).contains(&db) {
        return Err(OpsError::Validation(
            "Redis DB 索引必须在 0 到 1024 之间".to_owned(),
        ));
    }

    let addr = if cfg.tls {
        ConnectionAddr::TcpTls {
            host: cfg.host.clone(),
            port: cfg.port,
            insecure: cfg.tls_skip_verify,
            tls_params: None,
        }
    } else {
        ConnectionAddr::Tcp(cfg.host.clone(), cfg.port)
    };

    let username = cfg.username.trim();
    let info = ConnectionInfo {
        addr,
        redis: RedisConnectionInfo {
            db,
            username: if username.is_empty() {
                None
            } else {
                Some(username.to_owned())
            },
            password: cfg
                .password
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
            protocol: ProtocolVersion::RESP2,
        },
    };
    Ok((info, db))
}

pub async fn connect(
    cfg: &RedisEndpointConfig,
    db_override: Option<i64>,
) -> OpsResult<MultiplexedConnection> {
    let (info, _db) = build_connection_info(cfg, db_override)?;

    let client = redis::Client::open(info)
        .map_err(|err| OpsError::DriverConnection(format!("初始化 Redis 客户端失败: {err}")))?;
    let async_cfg = AsyncConnectionConfig::new()
        .set_connection_timeout(Duration::from_secs(4))
        .set_response_timeout(Duration::from_secs(6));

    client
        .get_multiplexed_async_connection_with_config(&async_cfg)
        .await
        .map_err(|err| {
            OpsError::DriverConnection(format!(
                "Redis 连接失败 ({}:{}): {err}",
                cfg.host, cfg.port
            ))
        })
}

pub async fn connect_pubsub(
    cfg: &RedisEndpointConfig,
    db_override: Option<i64>,
) -> OpsResult<redis::aio::PubSub> {
    let (info, _db) = build_connection_info(cfg, db_override)?;
    let client = redis::Client::open(info)
        .map_err(|err| OpsError::DriverConnection(format!("初始化 Redis Pub/Sub 失败: {err}")))?;

    tokio::time::timeout(Duration::from_secs(6), client.get_async_pubsub())
        .await
        .map_err(|_| {
            OpsError::DriverConnection(format!(
                "Redis Pub/Sub 连接超时 ({}:{})",
                cfg.host, cfg.port
            ))
        })?
        .map_err(|err| {
            OpsError::DriverConnection(format!(
                "Redis Pub/Sub 连接失败 ({}:{}): {err}",
                cfg.host, cfg.port
            ))
        })
}

pub fn parse_redis_info(
    info_raw: &str,
) -> (
    BTreeMap<String, BTreeMap<String, String>>,
    BTreeMap<String, i64>,
    BTreeMap<String, RedisDbKeyspaceInfo>,
) {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut keyspace: BTreeMap<String, i64> = BTreeMap::new();
    let mut keyspace_detail: BTreeMap<String, RedisDbKeyspaceInfo> = BTreeMap::new();
    let mut current_section = "Server".to_owned();

    for line in info_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(sec) = trimmed.strip_prefix('#') {
            let name = sec.trim();
            if !name.is_empty() {
                current_section = name.to_owned();
                sections.entry(current_section.clone()).or_default();
            }
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim().to_owned();
        let val = v.trim().to_owned();
        sections
            .entry(current_section.clone())
            .or_default()
            .insert(key.clone(), val.clone());

        if key.starts_with("db") && key[2..].chars().all(|c| c.is_ascii_digit()) {
            let mut keys = 0i64;
            let mut expires = 0i64;
            let mut avg_ttl = 0i64;
            let mut found_keys = false;
            for part in val.split(',') {
                if let Some(s) = part.strip_prefix("keys=")
                    && let Ok(n) = s.parse::<i64>()
                {
                    keys = n;
                    found_keys = true;
                } else if let Some(s) = part.strip_prefix("expires=")
                    && let Ok(n) = s.parse::<i64>()
                {
                    expires = n;
                } else if let Some(s) = part.strip_prefix("avg_ttl=")
                    && let Ok(n) = s.parse::<i64>()
                {
                    avg_ttl = n;
                }
            }
            if found_keys {
                keyspace.insert(key.clone(), keys);
                keyspace_detail.insert(
                    key,
                    RedisDbKeyspaceInfo {
                        keys,
                        expires,
                        avg_ttl,
                    },
                );
            }
        }
    }

    (sections, keyspace, keyspace_detail)
}

fn section_get_str(
    sections: &BTreeMap<String, BTreeMap<String, String>>,
    key: &str,
) -> Option<String> {
    for map in sections.values() {
        if let Some(v) = map.get(key) {
            return Some(v.clone());
        }
    }
    None
}

pub async fn ping_info(conn: &mut MultiplexedConnection, db: i64) -> OpsResult<RedisServerInfo> {
    let pong: String = redis::cmd("PING")
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverConnection(format!("Redis PING 失败: {err}")))?;
    if !pong.eq_ignore_ascii_case("PONG") {
        return Err(OpsError::DriverConnection(format!(
            "Redis 握手响应异常: {pong}"
        )));
    }

    let info_raw: String = redis::cmd("INFO")
        .query_async(conn)
        .await
        .unwrap_or_default();
    let dbsize: i64 = redis::cmd("DBSIZE").query_async(conn).await.unwrap_or(0);

    let (sections, keyspace, keyspace_detail) = parse_redis_info(&info_raw);

    let version =
        section_get_str(&sections, "redis_version").unwrap_or_else(|| "unknown".to_owned());
    let role = section_get_str(&sections, "role").unwrap_or_else(|| "master".to_owned());
    let used_memory_human =
        section_get_str(&sections, "used_memory_human").unwrap_or_else(|| "0B".to_owned());
    let used_memory = section_get_str(&sections, "used_memory")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let used_memory_peak_human = section_get_str(&sections, "used_memory_peak_human")
        .unwrap_or_else(|| used_memory_human.clone());
    let connected_clients = section_get_str(&sections, "connected_clients")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let blocked_clients = section_get_str(&sections, "blocked_clients")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let uptime_in_seconds = section_get_str(&sections, "uptime_in_seconds")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let instantaneous_ops_per_sec = section_get_str(&sections, "instantaneous_ops_per_sec")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let instantaneous_input_kbps = section_get_str(&sections, "instantaneous_input_kbps")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let instantaneous_output_kbps = section_get_str(&sections, "instantaneous_output_kbps")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let keyspace_hits = section_get_str(&sections, "keyspace_hits")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let keyspace_misses = section_get_str(&sections, "keyspace_misses")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let total_commands_processed = section_get_str(&sections, "total_commands_processed")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let os = section_get_str(&sections, "os").unwrap_or_default();
    let redis_mode =
        section_get_str(&sections, "redis_mode").unwrap_or_else(|| "standalone".to_owned());
    let tcp_port = section_get_str(&sections, "tcp_port")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(6379);

    let max_ks_db = keyspace
        .keys()
        .filter_map(|k| k.strip_prefix("db")?.parse::<i64>().ok())
        .max()
        .unwrap_or(0);
    let mut databases = query_databases_count(conn).await.unwrap_or(16);
    databases = databases.max(max_ks_db + 1).max(db + 1).clamp(1, 1025);

    Ok(RedisServerInfo {
        version,
        role,
        used_memory_human,
        connected_clients,
        uptime_in_seconds,
        dbsize,
        db,
        keyspace,
        databases,
        used_memory,
        used_memory_peak_human,
        instantaneous_ops_per_sec,
        instantaneous_input_kbps,
        instantaneous_output_kbps,
        keyspace_hits,
        keyspace_misses,
        blocked_clients,
        total_commands_processed,
        os,
        redis_mode,
        tcp_port,
        keyspace_detail,
        sections,
    })
}

async fn query_databases_count(conn: &mut MultiplexedConnection) -> Option<i64> {
    let val: RedisValue = redis::cmd("CONFIG")
        .arg("GET")
        .arg("databases")
        .query_async(conn)
        .await
        .ok()?;
    match val {
        RedisValue::Array(items) if items.len() >= 2 => {
            redis_value_to_plain_string(&items[1]).parse::<i64>().ok()
        }
        RedisValue::Map(pairs) => pairs.into_iter().find_map(|(k, v)| {
            if redis_value_to_plain_string(&k).eq_ignore_ascii_case("databases") {
                redis_value_to_plain_string(&v).parse::<i64>().ok()
            } else {
                None
            }
        }),
        _ => None,
    }
}

fn normalize_key_type(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("ReJSON-RL") || trimmed.eq_ignore_ascii_case("json") {
        "json".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn redis_scan_type_arg(key_type: &str) -> Option<&'static str> {
    match key_type.trim().to_ascii_lowercase().as_str() {
        "string" => Some("string"),
        "hash" => Some("hash"),
        "list" => Some("list"),
        "set" => Some("set"),
        "zset" => Some("zset"),
        "stream" => Some("stream"),
        "json" | "rejson-rl" => Some("ReJSON-RL"),
        _ => None,
    }
}

pub async fn scan_keys(
    conn: &mut MultiplexedConnection,
    pattern: &str,
    cursor: u64,
    count: usize,
) -> OpsResult<RedisScanPage> {
    scan_keys_opts(
        conn,
        &RedisScanOptions {
            pattern: pattern.to_owned(),
            key_type: None,
            exact: false,
            cursor,
            count,
            include_meta: true,
            max_rounds: 1,
        },
    )
    .await
}

pub async fn scan_keys_opts(
    conn: &mut MultiplexedConnection,
    opts: &RedisScanOptions,
) -> OpsResult<RedisScanPage> {
    let pat = {
        let trimmed = opts.pattern.trim();
        if trimmed.is_empty() { "*" } else { trimmed }
    };
    let type_filter = opts
        .key_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(normalize_key_type);

    if opts.exact && pat != "*" {
        let exists: i64 = redis::cmd("EXISTS")
            .arg(pat)
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("检查键存在性失败: {err}")))?;
        if exists == 0 {
            return Ok(RedisScanPage {
                next_cursor: "0".to_owned(),
                keys: Vec::new(),
                done: true,
                scanned_rounds: 1,
            });
        }
        let raw_type: String = redis::cmd("TYPE")
            .arg(pat)
            .query_async(conn)
            .await
            .unwrap_or_else(|_| "string".to_owned());
        let norm_type = normalize_key_type(&raw_type);
        if let Some(ref tf) = type_filter
            && &norm_type != tf
        {
            return Ok(RedisScanPage {
                next_cursor: "0".to_owned(),
                keys: Vec::new(),
                done: true,
                scanned_rounds: 1,
            });
        }
        let ttl = if opts.include_meta {
            redis::cmd("TTL").arg(pat).query_async(conn).await.unwrap_or(-1)
        } else {
            -2
        };
        return Ok(RedisScanPage {
            next_cursor: "0".to_owned(),
            keys: vec![RedisKeySummary {
                key: pat.to_owned(),
                key_type: norm_type,
                ttl,
            }],
            done: true,
            scanned_rounds: 1,
        });
    }

    let target = opts.count.clamp(10, 2000);
    let max_rounds = opts.max_rounds.clamp(1, 50);
    let scan_step = if max_rounds == 1 {
        target.clamp(10, 500)
    } else {
        500
    };
    let scan_type_arg = type_filter.as_deref().and_then(redis_scan_type_arg);
    let mut use_scan_type = scan_type_arg.is_some();

    let mut cur = opts.cursor;
    let mut rounds = 0usize;
    let mut seen = HashSet::new();
    let mut collected: Vec<String> = Vec::new();

    loop {
        rounds += 1;
        let mut cmd = redis::cmd("SCAN");
        cmd.arg(cur).arg("MATCH").arg(pat).arg("COUNT").arg(scan_step);
        if use_scan_type && let Some(st) = scan_type_arg {
            cmd.arg("TYPE").arg(st);
        }

        let scan_res: Result<(String, Vec<String>), redis::RedisError> = cmd.query_async(conn).await;
        let (next_cur_str, batch) = match scan_res {
            Ok(pair) => pair,
            Err(err) if use_scan_type => {
                // Fallback cleanly on Redis < 6.0 where SCAN ... TYPE is unsupported.
                tracing::debug!("Redis SCAN TYPE fallback: {err}");
                use_scan_type = false;
                let (next_cur_str, batch): (String, Vec<String>) = redis::cmd("SCAN")
                    .arg(cur)
                    .arg("MATCH")
                    .arg(pat)
                    .arg("COUNT")
                    .arg(scan_step)
                    .query_async(conn)
                    .await
                    .map_err(|e| OpsError::DriverQuery(format!("Redis SCAN 失败: {e}")))?;
                (next_cur_str, batch)
            }
            Err(err) => return Err(OpsError::DriverQuery(format!("Redis SCAN 失败: {err}"))),
        };

        for k in batch {
            if seen.insert(k.clone()) {
                collected.push(k);
                if collected.len() >= target {
                    break;
                }
            }
        }

        cur = next_cur_str.parse::<u64>().unwrap_or(0);
        if cur == 0 || collected.len() >= target || rounds >= max_rounds {
            break;
        }
    }

    if collected.is_empty() {
        return Ok(RedisScanPage {
            next_cursor: cur.to_string(),
            keys: Vec::new(),
            done: cur == 0,
            scanned_rounds: rounds,
        });
    }

    let need_type_filter_fallback = type_filter.is_some() && !use_scan_type;
    let keys = if opts.include_meta || need_type_filter_fallback {
        let mut out = Vec::with_capacity(collected.len());
        for chunk in collected.chunks(200) {
            let mut pipe = redis::pipe();
            for key in chunk {
                pipe.cmd("TYPE").arg(key);
                if opts.include_meta {
                    pipe.cmd("TTL").arg(key);
                }
            }
            let meta_values: Vec<RedisValue> = pipe
                .query_async(conn)
                .await
                .map_err(|err| OpsError::DriverQuery(format!("读取 Redis 键元数据失败: {err}")))?;
            let stride = if opts.include_meta { 2 } else { 1 };
            for (idx, key) in chunk.iter().enumerate() {
                let raw_t = meta_values
                    .get(idx * stride)
                    .map(redis_value_to_plain_string)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "string".to_owned());
                let key_type = normalize_key_type(&raw_t);
                if let Some(ref tf) = type_filter
                    && &key_type != tf
                {
                    continue;
                }
                let ttl = if opts.include_meta {
                    match meta_values.get(idx * stride + 1) {
                        Some(RedisValue::Int(n)) => *n,
                        _ => -1,
                    }
                } else {
                    -2
                };
                out.push(RedisKeySummary {
                    key: key.clone(),
                    key_type,
                    ttl,
                });
            }
        }
        out
    } else {
        let default_type = type_filter.unwrap_or_default();
        collected
            .into_iter()
            .map(|key| RedisKeySummary {
                key,
                key_type: default_type.clone(),
                ttl: -2,
            })
            .collect()
    };

    Ok(RedisScanPage {
        next_cursor: cur.to_string(),
        keys,
        done: cur == 0,
        scanned_rounds: rounds,
    })
}

fn read_limited_decoder<R: Read>(mut reader: R) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let mut limited = reader.by_ref().take(MAX_DECODE_BYTES + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_DECODE_BYTES {
        return None;
    }
    Some(buf)
}

fn looks_printable_utf8(bytes: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(bytes) else {
        return false;
    };
    !s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

pub fn decode_bytes(raw: &[u8], requested: Option<&str>) -> (Vec<u8>, String) {
    let req = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "auto".to_owned());

    match req.as_str() {
        "none" => (raw.to_vec(), "none".to_owned()),
        "base64" => {
            if let Ok(cleaned) = std::str::from_utf8(raw) {
                let compact: String = cleaned.chars().filter(|c| !c.is_whitespace()).collect();
                if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(compact) {
                    return (decoded, "base64".to_owned());
                }
            }
            (raw.to_vec(), "none".to_owned())
        }
        "gzip" => {
            if let Some(decoded) = read_limited_decoder(GzDecoder::new(raw)) {
                return (decoded, "gzip".to_owned());
            }
            (raw.to_vec(), "none".to_owned())
        }
        "zlib" => {
            if let Some(decoded) = read_limited_decoder(ZlibDecoder::new(raw)) {
                return (decoded, "zlib".to_owned());
            }
            (raw.to_vec(), "none".to_owned())
        }
        "deflate" => {
            if let Some(decoded) = read_limited_decoder(DeflateDecoder::new(raw)) {
                return (decoded, "deflate".to_owned());
            }
            (raw.to_vec(), "none".to_owned())
        }
        _ => {
            // Auto detection: GZip -> Zlib -> conservative Base64 -> none
            if raw.len() >= 2
                && raw[0] == 0x1f
                && raw[1] == 0x8b
                && let Some(decoded) = read_limited_decoder(GzDecoder::new(raw))
            {
                return (decoded, "gzip".to_owned());
            }
            if raw.len() >= 2
                && raw[0] == 0x78
                && matches!(raw[1], 0x01 | 0x5e | 0x9c | 0xda)
                && let Some(decoded) = read_limited_decoder(ZlibDecoder::new(raw))
            {
                return (decoded, "zlib".to_owned());
            }
            if raw.len() >= 16
                && raw.len().is_multiple_of(4)
                && raw
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                && !raw.iter().all(|b| b.is_ascii_digit())
                && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(raw)
                && !decoded.is_empty()
            {
                let has_b64_punct = raw.iter().any(|b| matches!(b, b'+' | b'/' | b'='));
                let is_structured = serde_json::from_slice::<Value>(&decoded).is_ok()
                    || (decoded.len() >= 2 && decoded[0] == 0x1f && decoded[1] == 0x8b);
                if is_structured || (has_b64_punct && looks_printable_utf8(&decoded)) {
                    return (decoded, "base64".to_owned());
                }
            }
            (raw.to_vec(), "none".to_owned())
        }
    }
}

pub fn encode_bytes(plain: &[u8], codec: &str) -> OpsResult<Vec<u8>> {
    match codec.trim().to_ascii_lowercase().as_str() {
        "" | "none" => Ok(plain.to_vec()),
        "base64" => Ok(base64::engine::general_purpose::STANDARD
            .encode(plain)
            .into_bytes()),
        "gzip" => {
            use std::io::Write;
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(plain)
                .map_err(|e| OpsError::Validation(format!("GZip 压缩失败: {e}")))?;
            enc.finish()
                .map_err(|e| OpsError::Validation(format!("GZip 结束失败: {e}")))
        }
        "zlib" => {
            use std::io::Write;
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(plain)
                .map_err(|e| OpsError::Validation(format!("Zlib 压缩失败: {e}")))?;
            enc.finish()
                .map_err(|e| OpsError::Validation(format!("Zlib 结束失败: {e}")))
        }
        "deflate" => {
            use std::io::Write;
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(plain)
                .map_err(|e| OpsError::Validation(format!("Deflate 压缩失败: {e}")))?;
            enc.finish()
                .map_err(|e| OpsError::Validation(format!("Deflate 结束失败: {e}")))
        }
        other => Err(OpsError::Validation(format!("不支持的编码格式 `{other}`"))),
    }
}

fn format_hex_dump(bytes: &[u8]) -> String {
    const LIMIT: usize = 128 * 1024;
    let slice = &bytes[..bytes.len().min(LIMIT)];
    let mut out = String::new();
    for (row_idx, chunk) in slice.chunks(16).enumerate() {
        if row_idx > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{:08x}  ", row_idx * 16));
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if let Some(b) = chunk.get(i) {
                out.push_str(&format!("{b:02x} "));
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for b in chunk {
            if b.is_ascii_graphic() || *b == b' ' {
                out.push(*b as char);
            } else {
                out.push('.');
            }
        }
        out.push('|');
    }
    if bytes.len() > LIMIT {
        out.push_str(&format!(
            "\n... (已截断，共 {} 字节，仅展示前 {} 字节)",
            bytes.len(),
            LIMIT
        ));
    }
    out
}

fn format_binary_dump(bytes: &[u8]) -> String {
    const LIMIT: usize = 16 * 1024;
    let slice = &bytes[..bytes.len().min(LIMIT)];
    let mut out = String::new();
    for (row_idx, chunk) in slice.chunks(8).enumerate() {
        if row_idx > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{:06x}  ", row_idx * 8));
        for (i, b) in chunk.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(&format!("{b:08b}"));
        }
    }
    if bytes.len() > LIMIT {
        out.push_str(&format!(
            "\n... (已截断，共 {} 字节，仅展示前 {} 字节)",
            bytes.len(),
            LIMIT
        ));
    }
    out
}

fn format_bitset_dump(bytes: &[u8]) -> String {
    let total_bits = bytes.len() * 8;
    let popcount: u32 = bytes.iter().map(|b| b.count_ones()).sum();
    let mut set_offsets = Vec::new();
    let mut truncated_offsets = false;
    for (byte_idx, byte) in bytes.iter().enumerate() {
        if *byte == 0 {
            continue;
        }
        for bit in 0..8 {
            if (byte & (0x80 >> bit)) != 0 {
                if set_offsets.len() < 512 {
                    set_offsets.push((byte_idx * 8 + bit).to_string());
                } else {
                    truncated_offsets = true;
                    break;
                }
            }
        }
        if truncated_offsets {
            break;
        }
    }

    let preview_bytes = &bytes[..bytes.len().min(512)];
    let mut bits_preview = String::new();
    for (idx, b) in preview_bytes.iter().enumerate() {
        if idx > 0 {
            bits_preview.push(if idx % 8 == 0 { '\n' } else { ' ' });
        }
        bits_preview.push_str(&format!("{b:08b}"));
    }

    let mut out = format!(
        "Total Bytes: {}\nTotal Bits: {}\nSet Bits (BITCOUNT): {}\nSet Offsets (MSB=0): [{}]",
        bytes.len(),
        total_bits,
        popcount,
        if set_offsets.is_empty() {
            "none".to_owned()
        } else if truncated_offsets {
            format!("{}, ...", set_offsets.join(", "))
        } else {
            set_offsets.join(", ")
        }
    );
    if !bits_preview.is_empty() {
        out.push_str("\n\nBit Pattern (first ");
        out.push_str(&(preview_bytes.len() * 8).to_string());
        out.push_str(" bits):\n");
        out.push_str(&bits_preview);
    }
    out
}

pub fn format_bytes_for_view(bytes: &[u8], requested: Option<&str>) -> (String, String, bool) {
    let utf8 = std::str::from_utf8(bytes).ok();
    let is_binary = utf8.is_none() || bytes.contains(&0);

    let req = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "auto".to_owned());

    let effective = match req.as_str() {
        "auto" => {
            if let Some(text) = utf8 {
                let trimmed = text.trim();
                if (trimmed.starts_with('{') || trimmed.starts_with('['))
                    && serde_json::from_str::<Value>(trimmed).is_ok()
                {
                    "json"
                } else if is_binary {
                    "hex"
                } else {
                    "raw"
                }
            } else {
                "hex"
            }
        }
        "raw" | "json" | "unicode_json" | "hex" | "binary" | "bitset" => req.as_str(),
        _ => "raw",
    };

    let formatted = match effective {
        "hex" => format_hex_dump(bytes),
        "binary" => format_binary_dump(bytes),
        "bitset" => format_bitset_dump(bytes),
        "json" | "unicode_json" => {
            if let Some(text) = utf8
                && let Ok(val) = serde_json::from_str::<Value>(text.trim())
            {
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| text.to_owned())
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };

    (formatted, effective.to_owned(), is_binary)
}

pub async fn get_key_detail(
    conn: &mut MultiplexedConnection,
    key: &str,
) -> OpsResult<RedisKeyDetail> {
    get_key_detail_opts(
        conn,
        &RedisKeyDetailOptions {
            key: key.to_owned(),
            cursor: 0,
            stream_cursor: None,
            count: 200,
            match_pattern: None,
            decode: None,
            format: None,
        },
    )
    .await
}

pub async fn get_key_detail_opts(
    conn: &mut MultiplexedConnection,
    opts: &RedisKeyDetailOptions,
) -> OpsResult<RedisKeyDetail> {
    let key = validate_key(&opts.key)?;
    let exists: i64 = redis::cmd("EXISTS")
        .arg(&key)
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("检查键存在性失败: {err}")))?;

    if exists == 0 {
        return Ok(RedisKeyDetail {
            key,
            exists: false,
            key_type: "none".to_owned(),
            ttl: -2,
            length: None,
            value: Value::Null,
            memory_bytes: None,
            encoding: None,
            next_cursor: None,
            has_more: false,
            is_binary: false,
            raw_base64: None,
            detected_decode: None,
            detected_format: None,
            formatted_value: None,
        });
    }

    let raw_type: String = redis::cmd("TYPE")
        .arg(&key)
        .query_async(conn)
        .await
        .unwrap_or_else(|_| "string".to_owned());
    let key_type = normalize_key_type(&raw_type);
    let ttl: i64 = redis::cmd("TTL")
        .arg(&key)
        .query_async(conn)
        .await
        .unwrap_or(-1);
    let memory_bytes: Option<u64> = redis::cmd("MEMORY")
        .arg("USAGE")
        .arg(&key)
        .query_async(conn)
        .await
        .ok();
    let encoding: Option<String> = redis::cmd("OBJECT")
        .arg("ENCODING")
        .arg(&key)
        .query_async(conn)
        .await
        .ok();

    let count = opts.count.clamp(10, 1000);
    let match_pat = opts
        .match_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*");

    match key_type.as_str() {
        "string" => {
            let raw: Vec<u8> = redis::cmd("GET")
                .arg(&key)
                .query_async(conn)
                .await
                .map_err(|err| OpsError::DriverQuery(format!("GET `{key}` 失败: {err}")))?;
            let len = raw.len();
            let (decoded_bytes, detected_decode) = decode_bytes(&raw, opts.decode.as_deref());
            let (formatted, detected_format, is_binary) =
                format_bytes_for_view(&decoded_bytes, opts.format.as_deref());
            let plain_text = String::from_utf8_lossy(&decoded_bytes).into_owned();
            let raw_base64 = if is_binary || detected_decode != "none" {
                Some(base64::engine::general_purpose::STANDARD.encode(&raw))
            } else {
                None
            };
            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::String(plain_text),
                memory_bytes,
                encoding,
                next_cursor: None,
                has_more: false,
                is_binary,
                raw_base64,
                detected_decode: Some(detected_decode),
                detected_format: Some(detected_format),
                formatted_value: Some(formatted),
            })
        }
        "json" => {
            let raw_str: String = match redis::cmd("JSON.GET").arg(&key).query_async(conn).await {
                Ok(s) => s,
                Err(_) => redis::cmd("JSON.GET")
                    .arg(&key)
                    .arg("$")
                    .query_async(conn)
                    .await
                    .map_err(|err| {
                        OpsError::DriverQuery(format!("JSON.GET `{key}` 失败: {err}"))
                    })?,
            };
            let formatted = serde_json::from_str::<Value>(raw_str.trim())
                .and_then(|v| serde_json::to_string_pretty(&v))
                .unwrap_or_else(|_| raw_str.clone());
            let len = raw_str.len();
            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::String(raw_str),
                memory_bytes,
                encoding,
                next_cursor: None,
                has_more: false,
                is_binary: false,
                raw_base64: None,
                detected_decode: Some("none".to_owned()),
                detected_format: Some("json".to_owned()),
                formatted_value: Some(formatted),
            })
        }
        "hash" => {
            let len: usize = redis::cmd("HLEN")
                .arg(&key)
                .query_async(conn)
                .await
                .unwrap_or(0);
            let pat = match_pat.map(wrap_glob_contains);
            let mut cur = opts.cursor;
            let mut entries = Vec::new();
            let mut rounds = 0usize;
            loop {
                rounds += 1;
                let mut cmd = redis::cmd("HSCAN");
                cmd.arg(&key).arg(cur);
                if let Some(ref p) = pat {
                    cmd.arg("MATCH").arg(p);
                }
                cmd.arg("COUNT").arg(500);
                let (next_str, flat): (String, Vec<String>) = cmd
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("HSCAN `{key}` 失败: {err}")))?;
                let mut iter = flat.into_iter();
                while let Some(field) = iter.next() {
                    let value = iter.next().unwrap_or_default();
                    entries.push(json!({ "field": field, "value": value }));
                }
                cur = next_str.parse::<u64>().unwrap_or(0);
                if cur == 0 || entries.len() >= count || rounds >= 25 {
                    break;
                }
            }
            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::Array(entries),
                memory_bytes,
                encoding,
                next_cursor: Some(cur.to_string()),
                has_more: cur != 0,
                is_binary: false,
                raw_base64: None,
                detected_decode: None,
                detected_format: None,
                formatted_value: None,
            })
        }
        "list" => {
            let len: usize = redis::cmd("LLEN")
                .arg(&key)
                .query_async(conn)
                .await
                .unwrap_or(0);
            let start = opts.cursor as usize;
            let mut out = Vec::new();
            let mut next_idx = start;

            if let Some(filter) = match_pat {
                let needle = filter.to_ascii_lowercase();
                let hard_end = len.min(start.saturating_add(10_000));
                while next_idx < hard_end && out.len() < count {
                    let batch_end = next_idx.saturating_add(499).min(hard_end - 1);
                    let chunk: Vec<String> = redis::cmd("LRANGE")
                        .arg(&key)
                        .arg(next_idx as i64)
                        .arg(batch_end as i64)
                        .query_async(conn)
                        .await
                        .map_err(|err| {
                            OpsError::DriverQuery(format!("LRANGE `{key}` 失败: {err}"))
                        })?;
                    if chunk.is_empty() {
                        next_idx = len;
                        break;
                    }
                    let chunk_len = chunk.len();
                    for (offset, item) in chunk.into_iter().enumerate() {
                        if item.to_ascii_lowercase().contains(&needle) {
                            out.push(json!({
                                "index": next_idx + offset,
                                "value": item,
                            }));
                        }
                    }
                    next_idx += chunk_len;
                }
            } else if start < len {
                let end = start.saturating_add(count - 1);
                let items: Vec<String> = redis::cmd("LRANGE")
                    .arg(&key)
                    .arg(start as i64)
                    .arg(end as i64)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("LRANGE `{key}` 失败: {err}")))?;
                next_idx = start + items.len();
                for (offset, item) in items.into_iter().enumerate() {
                    out.push(json!({
                        "index": start + offset,
                        "value": item,
                    }));
                }
            }

            let has_more = next_idx < len;
            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::Array(out),
                memory_bytes,
                encoding,
                next_cursor: Some(if has_more {
                    next_idx.to_string()
                } else {
                    "0".to_owned()
                }),
                has_more,
                is_binary: false,
                raw_base64: None,
                detected_decode: None,
                detected_format: None,
                formatted_value: None,
            })
        }
        "set" => {
            let len: usize = redis::cmd("SCARD")
                .arg(&key)
                .query_async(conn)
                .await
                .unwrap_or(0);
            let pat = match_pat.map(wrap_glob_contains);
            let mut cur = opts.cursor;
            let mut members = Vec::new();
            let mut rounds = 0usize;
            loop {
                rounds += 1;
                let mut cmd = redis::cmd("SSCAN");
                cmd.arg(&key).arg(cur);
                if let Some(ref p) = pat {
                    cmd.arg("MATCH").arg(p);
                }
                cmd.arg("COUNT").arg(500);
                let (next_str, batch): (String, Vec<String>) = cmd
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("SSCAN `{key}` 失败: {err}")))?;
                members.extend(batch.into_iter().map(Value::String));
                cur = next_str.parse::<u64>().unwrap_or(0);
                if cur == 0 || members.len() >= count || rounds >= 25 {
                    break;
                }
            }
            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::Array(members),
                memory_bytes,
                encoding,
                next_cursor: Some(cur.to_string()),
                has_more: cur != 0,
                is_binary: false,
                raw_base64: None,
                detected_decode: None,
                detected_format: None,
                formatted_value: None,
            })
        }
        "zset" => {
            let len: usize = redis::cmd("ZCARD")
                .arg(&key)
                .query_async(conn)
                .await
                .unwrap_or(0);
            let mut items = Vec::new();
            let (next_cursor, has_more) = if let Some(filter) = match_pat {
                let pat = wrap_glob_contains(filter);
                let mut cur = opts.cursor;
                let mut rounds = 0usize;
                loop {
                    rounds += 1;
                    let (next_str, raw): (String, Vec<String>) = redis::cmd("ZSCAN")
                        .arg(&key)
                        .arg(cur)
                        .arg("MATCH")
                        .arg(&pat)
                        .arg("COUNT")
                        .arg(500)
                        .query_async(conn)
                        .await
                        .map_err(|err| {
                            OpsError::DriverQuery(format!("ZSCAN `{key}` 失败: {err}"))
                        })?;
                    push_zset_pairs(&mut items, raw);
                    cur = next_str.parse::<u64>().unwrap_or(0);
                    if cur == 0 || items.len() >= count || rounds >= 25 {
                        break;
                    }
                }
                (Some(cur.to_string()), cur != 0)
            } else {
                let start = opts.cursor as usize;
                let mut next_idx = start;
                if start < len {
                    let end = start.saturating_add(count - 1);
                    let raw: Vec<String> = redis::cmd("ZRANGE")
                        .arg(&key)
                        .arg(start as i64)
                        .arg(end as i64)
                        .arg("WITHSCORES")
                        .query_async(conn)
                        .await
                        .map_err(|err| {
                            OpsError::DriverQuery(format!("ZRANGE `{key}` 失败: {err}"))
                        })?;
                    let batch_count = raw.len() / 2;
                    next_idx = start + batch_count;
                    push_zset_pairs(&mut items, raw);
                }
                let more = next_idx < len;
                (
                    Some(if more {
                        next_idx.to_string()
                    } else {
                        "0".to_owned()
                    }),
                    more,
                )
            };

            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::Array(items),
                memory_bytes,
                encoding,
                next_cursor,
                has_more,
                is_binary: false,
                raw_base64: None,
                detected_decode: None,
                detected_format: None,
                formatted_value: None,
            })
        }
        "stream" => {
            let len: usize = redis::cmd("XLEN")
                .arg(&key)
                .query_async(conn)
                .await
                .unwrap_or(0);
            let sc = opts
                .stream_cursor
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let end_arg = sc.map(|id| format!("({id}")).unwrap_or_else(|| "+".to_owned());
            let raw: RedisValue = match redis::cmd("XREVRANGE")
                .arg(&key)
                .arg(&end_arg)
                .arg("-")
                .arg("COUNT")
                .arg(count)
                .query_async(conn)
                .await
            {
                Ok(v) => v,
                Err(_) if sc.is_some() => {
                    // Fallback on Redis < 6.2 where exclusive `(` stream ID range isn't supported.
                    let inclusive = sc.unwrap_or("+");
                    redis::cmd("XREVRANGE")
                        .arg(&key)
                        .arg(inclusive)
                        .arg("-")
                        .arg("COUNT")
                        .arg(count.saturating_add(1))
                        .query_async(conn)
                        .await
                        .map_err(|err| {
                            OpsError::DriverQuery(format!("XREVRANGE `{key}` 失败: {err}"))
                        })?
                }
                Err(err) => {
                    return Err(OpsError::DriverQuery(format!(
                        "XREVRANGE `{key}` 失败: {err}"
                    )));
                }
            };

            let mut entries = parse_stream_entries(&raw);
            if let Some(prev_id) = sc {
                entries.retain(|e| e.get("id").and_then(Value::as_str) != Some(prev_id));
            }
            let raw_len = entries.len();
            let last_id = entries
                .last()
                .and_then(|e| e.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(filter) = match_pat {
                let needle = filter.to_ascii_lowercase();
                entries.retain(|entry| {
                    let id_hit = entry
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.to_ascii_lowercase().contains(&needle));
                    let field_hit = entry
                        .get("fields")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|f| {
                                f.get("field")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| s.to_ascii_lowercase().contains(&needle))
                                    || f.get("value")
                                        .and_then(Value::as_str)
                                        .is_some_and(|s| s.to_ascii_lowercase().contains(&needle))
                            })
                        });
                    id_hit || field_hit
                });
            }
            let has_more = raw_len >= count && last_id.is_some();

            Ok(RedisKeyDetail {
                key,
                exists: true,
                key_type,
                ttl,
                length: Some(len),
                value: Value::Array(entries),
                memory_bytes,
                encoding,
                next_cursor: if has_more { last_id } else { None },
                has_more,
                is_binary: false,
                raw_base64: None,
                detected_decode: None,
                detected_format: None,
                formatted_value: None,
            })
        }
        _ => Ok(RedisKeyDetail {
            key,
            exists: true,
            key_type,
            ttl,
            length: None,
            value: Value::Null,
            memory_bytes,
            encoding,
            next_cursor: None,
            has_more: false,
            is_binary: false,
            raw_base64: None,
            detected_decode: None,
            detected_format: None,
            formatted_value: None,
        }),
    }
}

fn wrap_glob_contains(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains('*') || trimmed.contains('?') || trimmed.contains('[') {
        trimmed.to_owned()
    } else {
        format!("*{trimmed}*")
    }
}

fn push_zset_pairs(items: &mut Vec<Value>, raw: Vec<String>) {
    let mut iter = raw.into_iter();
    while let Some(member) = iter.next() {
        let score_raw = iter.next().unwrap_or_else(|| "0".to_owned());
        let score = score_raw.parse::<f64>().unwrap_or(0.0);
        if score.is_finite() {
            items.push(json!({ "member": member, "score": score }));
        } else {
            items.push(json!({ "member": member, "score": 0.0, "scoreText": score_raw }));
        }
    }
}

fn parse_stream_entries(val: &RedisValue) -> Vec<Value> {
    let RedisValue::Array(items) = val else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let RedisValue::Array(pair) = item else {
            continue;
        };
        if pair.len() < 2 {
            continue;
        }
        let id = redis_value_to_plain_string(&pair[0]);
        let mut fields = Vec::new();
        match &pair[1] {
            RedisValue::Array(kvs) => {
                let mut idx = 0;
                while idx < kvs.len() {
                    let f = redis_value_to_plain_string(&kvs[idx]);
                    let v = kvs
                        .get(idx + 1)
                        .map(redis_value_to_plain_string)
                        .unwrap_or_default();
                    fields.push(json!({ "field": f, "value": v }));
                    idx += 2;
                }
            }
            RedisValue::Map(kvs) => {
                for (k, v) in kvs {
                    fields.push(json!({
                        "field": redis_value_to_plain_string(k),
                        "value": redis_value_to_plain_string(v),
                    }));
                }
            }
            _ => {}
        }
        out.push(json!({ "id": id, "fields": fields }));
    }
    out
}

pub async fn set_key_value(
    conn: &mut MultiplexedConnection,
    input: &RedisSetKeyInput,
) -> OpsResult<RedisKeyDetail> {
    let key = validate_key(&input.key)?;
    let kind = input.key_type.trim().to_ascii_lowercase();
    let op = input.op.as_deref().unwrap_or("set").to_ascii_lowercase();

    match kind.as_str() {
        "string" => {
            let text = match &input.value {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            let raw_bytes = match input
                .input_encoding
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("hex") => {
                    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                    hex::decode(&cleaned)
                        .map_err(|e| OpsError::Validation(format!("Hex 格式无效: {e}")))?
                }
                Some("base64") => {
                    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                    base64::engine::general_purpose::STANDARD
                        .decode(&cleaned)
                        .map_err(|e| OpsError::Validation(format!("Base64 格式无效: {e}")))?
                }
                _ => text.into_bytes(),
            };
            let payload = if let Some(ref codec) = input.encode {
                encode_bytes(&raw_bytes, codec)?
            } else {
                raw_bytes
            };

            let mut cmd = redis::cmd("SET");
            cmd.arg(&key).arg(&payload);
            if let Some(ttl) = input.ttl
                && ttl > 0
            {
                cmd.arg("EX").arg(ttl);
            } else if input.preserve_ttl.unwrap_or(false) {
                cmd.arg("KEEPTTL");
            }
            let _: String = cmd
                .query_async(conn)
                .await
                .map_err(|err| OpsError::DriverQuery(format!("SET `{key}` 失败: {err}")))?;
        }
        "json" | "rejson-rl" => {
            let json_text = match &input.value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            serde_json::from_str::<Value>(json_text.trim())
                .map_err(|err| OpsError::Validation(format!("RedisJSON 内容不是有效 JSON: {err}")))?;
            let _: String = redis::cmd("JSON.SET")
                .arg(&key)
                .arg("$")
                .arg(&json_text)
                .query_async(conn)
                .await
                .map_err(|err| OpsError::DriverQuery(format!("JSON.SET `{key}` 失败: {err}")))?;
            apply_optional_ttl(conn, &key, input.ttl).await?;
        }
        "hash" => {
            let field = input
                .field
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    OpsError::Validation("Hash 操作必须指定字段名 (field)".to_owned())
                })?;
            if op == "hdel" {
                let _: i64 = redis::cmd("HDEL")
                    .arg(&key)
                    .arg(field)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("HDEL 失败: {err}")))?;
            } else {
                let val_str = json_to_string(&input.value);
                let _: i64 = redis::cmd("HSET")
                    .arg(&key)
                    .arg(field)
                    .arg(&val_str)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("HSET 失败: {err}")))?;
                if op == "hrename"
                    && let Some(old_field) = input
                        .old_field
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != field)
                {
                    let _: i64 = redis::cmd("HDEL")
                        .arg(&key)
                        .arg(old_field)
                        .query_async(conn)
                        .await
                        .map_err(|err| OpsError::DriverQuery(format!("HDEL 旧字段失败: {err}")))?;
                }
            }
            apply_optional_ttl(conn, &key, input.ttl).await?;
        }
        "list" => {
            let val_str = json_to_string(&input.value);
            if op == "lset" {
                let idx = match input.index {
                    Some(i) => i,
                    None => {
                        let idx_str = input
                            .field
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                OpsError::Validation(
                                    "LSET 操作需要指定索引 (index 或 field)".to_owned(),
                                )
                            })?;
                        idx_str
                            .parse()
                            .map_err(|_| OpsError::Validation("List 索引必须为整数".to_owned()))?
                    }
                };
                let _: String = redis::cmd("LSET")
                    .arg(&key)
                    .arg(idx)
                    .arg(&val_str)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("LSET 失败: {err}")))?;
            } else if op == "lrem_index" {
                let idx = match input.index {
                    Some(i) => i,
                    None => input
                        .field
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            OpsError::Validation("按索引删除 List 元素需要指定 index".to_owned())
                        })?
                        .parse()
                        .map_err(|_| OpsError::Validation("List 索引必须为整数".to_owned()))?,
                };
                let sentinel = format!("__astmora_del_{}__", Uuid::now_v7());
                let _: String = redis::cmd("LSET")
                    .arg(&key)
                    .arg(idx)
                    .arg(&sentinel)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("LSET 删除标记失败: {err}")))?;
                let _: i64 = redis::cmd("LREM")
                    .arg(&key)
                    .arg(1)
                    .arg(&sentinel)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("LREM 清理失败: {err}")))?;
            } else if op == "lrem" {
                let count = input.score.map(|s| s as i64).unwrap_or(1);
                let _: i64 = redis::cmd("LREM")
                    .arg(&key)
                    .arg(count)
                    .arg(&val_str)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("LREM 失败: {err}")))?;
            } else {
                let cmd_name = if op == "lpush" { "LPUSH" } else { "RPUSH" };
                let _: i64 = redis::cmd(cmd_name)
                    .arg(&key)
                    .arg(&val_str)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("{cmd_name} 失败: {err}")))?;
            }
            apply_optional_ttl(conn, &key, input.ttl).await?;
        }
        "set" => {
            let val_str = json_to_string(&input.value);
            if op == "sreplace" {
                if let Some(old_member) = input
                    .old_field
                    .as_deref()
                    .filter(|s| !s.is_empty() && *s != val_str)
                {
                    let _: i64 = redis::cmd("SREM")
                        .arg(&key)
                        .arg(old_member)
                        .query_async(conn)
                        .await
                        .map_err(|err| OpsError::DriverQuery(format!("SREM 失败: {err}")))?;
                }
                let _: i64 = redis::cmd("SADD")
                    .arg(&key)
                    .arg(&val_str)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("SADD 失败: {err}")))?;
            } else {
                let cmd_name = if op == "srem" { "SREM" } else { "SADD" };
                let _: i64 = redis::cmd(cmd_name)
                    .arg(&key)
                    .arg(&val_str)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("{cmd_name} 失败: {err}")))?;
            }
            apply_optional_ttl(conn, &key, input.ttl).await?;
        }
        "zset" => {
            let member = input
                .field
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| json_to_string(&input.value));
            if member.is_empty() {
                return Err(OpsError::Validation("ZSet 成员不能为空".to_owned()));
            }
            if op == "zrem" {
                let _: i64 = redis::cmd("ZREM")
                    .arg(&key)
                    .arg(&member)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("ZREM 失败: {err}")))?;
            } else {
                if op == "zreplace"
                    && let Some(old_member) = input
                        .old_field
                        .as_deref()
                        .filter(|s| !s.is_empty() && *s != member)
                {
                    let _: i64 = redis::cmd("ZREM")
                        .arg(&key)
                        .arg(old_member)
                        .query_async(conn)
                        .await
                        .map_err(|err| OpsError::DriverQuery(format!("ZREM 旧成员失败: {err}")))?;
                }
                let score = input.score.unwrap_or(0.0);
                let _: i64 = redis::cmd("ZADD")
                    .arg(&key)
                    .arg(score)
                    .arg(&member)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("ZADD 失败: {err}")))?;
            }
            apply_optional_ttl(conn, &key, input.ttl).await?;
        }
        "stream" => {
            if op == "xdel" {
                let entry_id = input
                    .field
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| OpsError::Validation("XDEL 需要指定消息 ID".to_owned()))?;
                let _: i64 = redis::cmd("XDEL")
                    .arg(&key)
                    .arg(entry_id)
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("XDEL 失败: {err}")))?;
            } else {
                let stream_id = input
                    .field
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("*");
                let pairs = extract_stream_pairs(&input.value)?;
                if pairs.is_empty() {
                    return Err(OpsError::Validation(
                        "Stream XADD 至少需要一个字段-值对".to_owned(),
                    ));
                }
                let mut cmd = redis::cmd("XADD");
                cmd.arg(&key).arg(stream_id);
                for (f, v) in pairs {
                    cmd.arg(f).arg(v);
                }
                let _: String = cmd
                    .query_async(conn)
                    .await
                    .map_err(|err| OpsError::DriverQuery(format!("XADD 失败: {err}")))?;
                apply_optional_ttl(conn, &key, input.ttl).await?;
            }
        }
        other => {
            return Err(OpsError::Validation(format!("暂不支持写入类型 `{other}`")));
        }
    }

    get_key_detail(conn, &key).await
}

fn extract_stream_pairs(val: &Value) -> OpsResult<Vec<(String, String)>> {
    match val {
        Value::Object(map) => Ok(map
            .iter()
            .filter(|(k, _)| !k.trim().is_empty())
            .map(|(k, v)| (k.clone(), json_to_string(v)))
            .collect()),
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let field = obj
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if field.is_empty() {
                    continue;
                }
                let value = obj.get("value").map(json_to_string).unwrap_or_default();
                out.push((field.to_owned(), value));
            }
            Ok(out)
        }
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(Vec::new());
            }
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                && (parsed.is_object() || parsed.is_array())
            {
                return extract_stream_pairs(&parsed);
            }
            Ok(vec![("message".to_owned(), trimmed.to_owned())])
        }
        _ => Err(OpsError::Validation(
            "Stream 条目值必须是对象、字段数组或文本".to_owned(),
        )),
    }
}

pub async fn update_ttl(
    conn: &mut MultiplexedConnection,
    key: &str,
    ttl: i64,
) -> OpsResult<i64> {
    let key = validate_key(key)?;
    if ttl < 0 {
        let _: i64 = redis::cmd("PERSIST")
            .arg(&key)
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("PERSIST `{key}` 失败: {err}")))?;
        Ok(-1)
    } else {
        let _: i64 = redis::cmd("EXPIRE")
            .arg(&key)
            .arg(ttl)
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("EXPIRE `{key}` 失败: {err}")))?;
        Ok(ttl)
    }
}

pub async fn rename_key(
    conn: &mut MultiplexedConnection,
    key: &str,
    new_key: &str,
    overwrite: bool,
) -> OpsResult<()> {
    let key = validate_key(key)?;
    let new_key = validate_key(new_key)?;
    if key == new_key {
        return Ok(());
    }
    if overwrite {
        let _: String = redis::cmd("RENAME")
            .arg(&key)
            .arg(&new_key)
            .query_async(conn)
            .await
            .map_err(|err| {
                OpsError::DriverQuery(format!("RENAME `{key}` -> `{new_key}` 失败: {err}"))
            })?;
    } else {
        let moved: i64 = redis::cmd("RENAMENX")
            .arg(&key)
            .arg(&new_key)
            .query_async(conn)
            .await
            .map_err(|err| {
                OpsError::DriverQuery(format!("RENAMENX `{key}` -> `{new_key}` 失败: {err}"))
            })?;
        if moved == 0 {
            return Err(OpsError::Validation(format!(
                "目标键 `{new_key}` 已存在，未覆盖"
            )));
        }
    }
    Ok(())
}

pub async fn delete_key(conn: &mut MultiplexedConnection, key: &str) -> OpsResult<i64> {
    delete_key_ex(conn, key, true).await
}

pub async fn delete_key_ex(
    conn: &mut MultiplexedConnection,
    key: &str,
    async_unlink: bool,
) -> OpsResult<i64> {
    let key = validate_key(key)?;
    if async_unlink {
        match redis::cmd("UNLINK").arg(&key).query_async::<i64>(conn).await {
            Ok(n) => return Ok(n),
            Err(err) if is_unknown_command(&err) => {}
            Err(err) => return Err(OpsError::DriverQuery(format!("UNLINK `{key}` 失败: {err}"))),
        }
    }
    redis::cmd("DEL")
        .arg(&key)
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("DEL `{key}` 失败: {err}")))
}

fn is_unknown_command(err: &redis::RedisError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("unknown command") || msg.contains("err unknown")
}

pub async fn batch_delete_keys(
    conn: &mut MultiplexedConnection,
    keys: &[String],
    async_unlink: bool,
) -> OpsResult<i64> {
    if keys.is_empty() {
        return Ok(0);
    }
    if keys.len() > MAX_BATCH_KEYS {
        return Err(OpsError::Validation(format!(
            "单次最多批量删除 {MAX_BATCH_KEYS} 个键"
        )));
    }
    let mut validated = Vec::with_capacity(keys.len());
    for k in keys {
        validated.push(validate_key(k)?);
    }

    let mut total_removed = 0i64;
    let mut use_unlink = async_unlink;
    for chunk in validated.chunks(200) {
        if use_unlink {
            let mut cmd = redis::cmd("UNLINK");
            for k in chunk {
                cmd.arg(k);
            }
            match cmd.query_async::<i64>(conn).await {
                Ok(n) => {
                    total_removed += n;
                    continue;
                }
                Err(err) if is_unknown_command(&err) => {
                    use_unlink = false;
                }
                Err(err) => {
                    return Err(OpsError::DriverQuery(format!("批量 UNLINK 失败: {err}")));
                }
            }
        }
        let mut cmd = redis::cmd("DEL");
        for k in chunk {
            cmd.arg(k);
        }
        let n: i64 = cmd
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("批量 DEL 失败: {err}")))?;
        total_removed += n;
    }
    Ok(total_removed)
}

pub fn validate_batch_delete_pattern(raw: &str) -> OpsResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OpsError::Validation("按模式删除必须指定非空匹配模式".to_owned()));
    }
    if trimmed.chars().all(|c| c == '*') {
        return Err(OpsError::Validation(
            "安全保护：禁止使用全库通配模式 `*` 批量删除，请至少指定键前缀（如 `cache:*`）"
                .to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

pub async fn delete_keys_by_pattern(
    conn: &mut MultiplexedConnection,
    pattern: &str,
    async_unlink: bool,
    max_keys: usize,
) -> OpsResult<RedisBatchDeleteResult> {
    let pat = validate_batch_delete_pattern(pattern)?;
    let cap = max_keys.clamp(1, MAX_BATCH_KEYS);
    let mut cur = 0u64;
    let mut seen = HashSet::new();
    let mut matched_keys = Vec::new();
    let mut truncated = false;

    for _ in 0..200 {
        let (next_str, batch): (String, Vec<String>) = redis::cmd("SCAN")
            .arg(cur)
            .arg("MATCH")
            .arg(&pat)
            .arg("COUNT")
            .arg(500)
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("SCAN `{pat}` 失败: {err}")))?;
        for k in batch {
            if seen.insert(k.clone()) {
                if matched_keys.len() >= cap {
                    truncated = true;
                    break;
                }
                matched_keys.push(k);
            }
        }
        cur = next_str.parse::<u64>().unwrap_or(0);
        if cur == 0 || truncated {
            break;
        }
    }
    if cur != 0 {
        truncated = true;
    }

    let matched = matched_keys.len();
    let removed = batch_delete_keys(conn, &matched_keys, async_unlink).await?;
    Ok(RedisBatchDeleteResult {
        matched,
        removed,
        truncated,
    })
}

pub async fn batch_update_ttl(
    conn: &mut MultiplexedConnection,
    keys: &[String],
    ttl: i64,
) -> OpsResult<usize> {
    if keys.is_empty() {
        return Ok(0);
    }
    if keys.len() > MAX_BATCH_KEYS {
        return Err(OpsError::Validation(format!(
            "单次最多批量更新 {MAX_BATCH_KEYS} 个键的 TTL"
        )));
    }
    let mut validated = Vec::with_capacity(keys.len());
    for k in keys {
        validated.push(validate_key(k)?);
    }

    let mut applied = 0usize;
    for chunk in validated.chunks(200) {
        let mut pipe = redis::pipe();
        for k in chunk {
            if ttl < 0 {
                pipe.cmd("PERSIST").arg(k);
            } else {
                pipe.cmd("EXPIRE").arg(k).arg(ttl);
            }
        }
        let res: Vec<i64> = pipe
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("批量设置 TTL 失败: {err}")))?;
        applied += res.into_iter().filter(|&n| n > 0).count();
    }
    Ok(applied)
}

pub async fn export_keys(
    conn: &mut MultiplexedConnection,
    keys: &[String],
) -> OpsResult<Vec<RedisExportEntry>> {
    if keys.len() > 500 {
        return Err(OpsError::Validation(
            "单次最多导出 500 个键".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let detail = get_key_detail_opts(
            conn,
            &RedisKeyDetailOptions {
                key: k.clone(),
                cursor: 0,
                stream_cursor: None,
                count: 1000,
                match_pattern: None,
                decode: Some("none".to_owned()),
                format: Some("raw".to_owned()),
            },
        )
        .await?;
        if !detail.exists {
            continue;
        }
        out.push(RedisExportEntry {
            key: detail.key,
            key_type: detail.key_type,
            ttl: detail.ttl,
            value: detail.value,
            is_binary: detail.is_binary,
            raw_base64: detail.raw_base64,
        });
    }
    Ok(out)
}

pub async fn import_keys(
    conn: &mut MultiplexedConnection,
    entries: &[RedisImportEntry],
    conflict: &str,
    ttl_mode: &str,
    custom_ttl: Option<i64>,
) -> OpsResult<RedisImportResult> {
    if entries.len() > 500 {
        return Err(OpsError::Validation(
            "单次最多导入 500 个键".to_owned(),
        ));
    }

    let overwrite = conflict.trim().eq_ignore_ascii_case("overwrite");
    let ttl_strategy = ttl_mode.trim().to_ascii_lowercase();
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut errors = Vec::new();

    for entry in entries {
        let key = match validate_key(&entry.key) {
            Ok(k) => k,
            Err(e) => {
                failed += 1;
                if errors.len() < 20 {
                    errors.push(format!("{}: {e}", entry.key));
                }
                continue;
            }
        };

        let exists: i64 = match redis::cmd("EXISTS").arg(&key).query_async(conn).await {
            Ok(n) => n,
            Err(e) => {
                failed += 1;
                if errors.len() < 20 {
                    errors.push(format!("{key}: EXISTS 失败: {e}"));
                }
                continue;
            }
        };

        if exists > 0 {
            if !overwrite {
                skipped += 1;
                continue;
            }
            if let Err(e) = delete_key_ex(conn, &key, true).await {
                failed += 1;
                if errors.len() < 20 {
                    errors.push(format!("{key}: 清理旧键失败: {e}"));
                }
                continue;
            }
        }

        let eff_ttl: Option<i64> = match ttl_strategy.as_str() {
            "persist" => None,
            "custom" => custom_ttl.filter(|&t| t > 0),
            _ => entry.ttl.filter(|&t| t > 0),
        };

        let kind = normalize_key_type(&entry.key_type);
        let write_res: OpsResult<()> = async {
            match kind.as_str() {
                "string" => {
                    let bytes = if entry.is_binary
                        && let Some(ref b64) = entry.raw_base64
                        && !b64.trim().is_empty()
                    {
                        base64::engine::general_purpose::STANDARD
                            .decode(b64.trim())
                            .map_err(|e| OpsError::Validation(format!("Base64 解码失败: {e}")))?
                    } else {
                        json_to_string(&entry.value).into_bytes()
                    };
                    let mut cmd = redis::cmd("SET");
                    cmd.arg(&key).arg(&bytes);
                    if let Some(ttl) = eff_ttl {
                        cmd.arg("EX").arg(ttl);
                    }
                    let _: String = cmd
                        .query_async(conn)
                        .await
                        .map_err(|e| OpsError::DriverQuery(format!("SET 失败: {e}")))?;
                    Ok(())
                }
                "json" => {
                    let json_str = json_to_string(&entry.value);
                    serde_json::from_str::<Value>(json_str.trim())
                        .map_err(|e| OpsError::Validation(format!("JSON 格式无效: {e}")))?;
                    let _: String = redis::cmd("JSON.SET")
                        .arg(&key)
                        .arg("$")
                        .arg(&json_str)
                        .query_async(conn)
                        .await
                        .map_err(|e| OpsError::DriverQuery(format!("JSON.SET 失败: {e}")))?;
                    apply_optional_ttl(conn, &key, eff_ttl).await
                }
                "hash" => {
                    let pairs = extract_hash_pairs(&entry.value)?;
                    if !pairs.is_empty() {
                        for chunk in pairs.chunks(100) {
                            let mut cmd = redis::cmd("HSET");
                            cmd.arg(&key);
                            for (f, v) in chunk {
                                cmd.arg(f).arg(v);
                            }
                            let _: i64 = cmd
                                .query_async(conn)
                                .await
                                .map_err(|e| OpsError::DriverQuery(format!("HSET 失败: {e}")))?;
                        }
                        apply_optional_ttl(conn, &key, eff_ttl).await?;
                    }
                    Ok(())
                }
                "list" => {
                    let items = extract_list_items(&entry.value)?;
                    if !items.is_empty() {
                        for chunk in items.chunks(200) {
                            let mut cmd = redis::cmd("RPUSH");
                            cmd.arg(&key);
                            for it in chunk {
                                cmd.arg(it);
                            }
                            let _: i64 = cmd
                                .query_async(conn)
                                .await
                                .map_err(|e| OpsError::DriverQuery(format!("RPUSH 失败: {e}")))?;
                        }
                        apply_optional_ttl(conn, &key, eff_ttl).await?;
                    }
                    Ok(())
                }
                "set" => {
                    let members = extract_list_items(&entry.value)?;
                    if !members.is_empty() {
                        for chunk in members.chunks(200) {
                            let mut cmd = redis::cmd("SADD");
                            cmd.arg(&key);
                            for m in chunk {
                                cmd.arg(m);
                            }
                            let _: i64 = cmd
                                .query_async(conn)
                                .await
                                .map_err(|e| OpsError::DriverQuery(format!("SADD 失败: {e}")))?;
                        }
                        apply_optional_ttl(conn, &key, eff_ttl).await?;
                    }
                    Ok(())
                }
                "zset" => {
                    let items = extract_zset_items(&entry.value)?;
                    if !items.is_empty() {
                        for chunk in items.chunks(100) {
                            let mut cmd = redis::cmd("ZADD");
                            cmd.arg(&key);
                            for (score, member) in chunk {
                                cmd.arg(*score).arg(member);
                            }
                            let _: i64 = cmd
                                .query_async(conn)
                                .await
                                .map_err(|e| OpsError::DriverQuery(format!("ZADD 失败: {e}")))?;
                        }
                        apply_optional_ttl(conn, &key, eff_ttl).await?;
                    }
                    Ok(())
                }
                "stream" => {
                    let entries_arr = entry.value.as_array().ok_or_else(|| {
                        OpsError::Validation("Stream 导入值必须是条目数组".to_owned())
                    })?;
                    // `export_keys` exports Stream entries newest-first (XREVRANGE); reverse to preserve chronological append order.
                    for item in entries_arr.iter().rev() {
                        let Some(obj) = item.as_object() else {
                            continue;
                        };
                        let pairs = if let Some(fields_val) = obj.get("fields") {
                            extract_stream_pairs(fields_val)?
                        } else {
                            extract_stream_pairs(item)?
                        };
                        if pairs.is_empty() {
                            continue;
                        }
                        let mut cmd = redis::cmd("XADD");
                        cmd.arg(&key).arg("*");
                        for (f, v) in pairs {
                            cmd.arg(f).arg(v);
                        }
                        let _: String = cmd
                            .query_async(conn)
                            .await
                            .map_err(|e| OpsError::DriverQuery(format!("XADD 失败: {e}")))?;
                    }
                    apply_optional_ttl(conn, &key, eff_ttl).await
                }
                other => Err(OpsError::Validation(format!(
                    "暂不支持导入类型 `{other}`"
                ))),
            }
        }
        .await;

        match write_res {
            Ok(()) => imported += 1,
            Err(e) => {
                failed += 1;
                if errors.len() < 20 {
                    errors.push(format!("{key}: {e}"));
                }
            }
        }
    }

    Ok(RedisImportResult {
        imported,
        skipped,
        failed,
        errors,
    })
}

fn extract_hash_pairs(val: &Value) -> OpsResult<Vec<(String, String)>> {
    match val {
        Value::Array(items) => {
            let mut pairs = Vec::with_capacity(items.len());
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                if let Some(f) = obj.get("field").and_then(Value::as_str) {
                    let v = obj.get("value").map(json_to_string).unwrap_or_default();
                    pairs.push((f.to_owned(), v));
                }
            }
            Ok(pairs)
        }
        Value::Object(map) => Ok(map
            .iter()
            .map(|(k, v)| (k.clone(), json_to_string(v)))
            .collect()),
        _ => Err(OpsError::Validation(
            "Hash 导入值必须是字段数组或对象".to_owned(),
        )),
    }
}

fn extract_list_items(val: &Value) -> OpsResult<Vec<String>> {
    let arr = val
        .as_array()
        .ok_or_else(|| OpsError::Validation("List/Set 导入值必须是数组".to_owned()))?;
    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        if let Some(obj) = entry.as_object()
            && let Some(v) = obj.get("value")
        {
            items.push(json_to_string(v));
        } else {
            items.push(json_to_string(entry));
        }
    }
    Ok(items)
}

fn extract_zset_items(val: &Value) -> OpsResult<Vec<(f64, String)>> {
    let arr = val
        .as_array()
        .ok_or_else(|| OpsError::Validation("ZSet 导入值必须是数组".to_owned()))?;
    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let member = obj.get("member").map(json_to_string).unwrap_or_default();
        if member.is_empty() {
            continue;
        }
        let score = obj.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        items.push((score, member));
    }
    Ok(items)
}

pub fn parse_slowlogs(val: &RedisValue) -> Vec<RedisSlowLogEntry> {
    let RedisValue::Array(rows) = val else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let RedisValue::Array(cols) = row else {
            continue;
        };
        if cols.len() < 4 {
            continue;
        }
        let id = redis_value_to_i64(&cols[0]).unwrap_or(0);
        let timestamp = redis_value_to_i64(&cols[1]).unwrap_or(0);
        let duration_us = redis_value_to_i64(&cols[2]).unwrap_or(0);
        let args = match &cols[3] {
            RedisValue::Array(parts) => parts
                .iter()
                .map(redis_value_to_plain_string)
                .collect::<Vec<_>>(),
            other => vec![redis_value_to_plain_string(other)],
        };
        let command = args.join(" ");
        let client_addr = cols
            .get(4)
            .map(redis_value_to_plain_string)
            .unwrap_or_default();
        let client_name = cols
            .get(5)
            .map(redis_value_to_plain_string)
            .unwrap_or_default();
        out.push(RedisSlowLogEntry {
            id,
            timestamp,
            duration_us,
            command,
            args,
            client_addr,
            client_name,
        });
    }
    out
}

pub async fn get_slowlogs(
    conn: &mut MultiplexedConnection,
    count: usize,
) -> OpsResult<Vec<RedisSlowLogEntry>> {
    let cap = count.clamp(1, 500);
    let val: RedisValue = redis::cmd("SLOWLOG")
        .arg("GET")
        .arg(cap)
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取 SLOWLOG 失败: {err}")))?;
    Ok(parse_slowlogs(&val))
}

pub fn parse_client_list(raw: &str) -> Vec<RedisClientEntry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut entry = RedisClientEntry {
            id: String::new(),
            addr: String::new(),
            name: String::new(),
            db: String::new(),
            age: String::new(),
            idle: String::new(),
            flags: String::new(),
            cmd: String::new(),
            sub: String::new(),
            psub: String::new(),
            qbuf: String::new(),
            obl: String::new(),
            oll: String::new(),
        };
        for token in trimmed.split_whitespace() {
            let Some((k, v)) = token.split_once('=') else {
                continue;
            };
            match k {
                "id" => entry.id = v.to_owned(),
                "addr" => entry.addr = v.to_owned(),
                "name" => entry.name = v.to_owned(),
                "db" => entry.db = v.to_owned(),
                "age" => entry.age = v.to_owned(),
                "idle" => entry.idle = v.to_owned(),
                "flags" => entry.flags = v.to_owned(),
                "cmd" => entry.cmd = v.to_owned(),
                "sub" => entry.sub = v.to_owned(),
                "psub" => entry.psub = v.to_owned(),
                "qbuf" => entry.qbuf = v.to_owned(),
                "obl" => entry.obl = v.to_owned(),
                "oll" => entry.oll = v.to_owned(),
                _ => {}
            }
        }
        out.push(entry);
    }
    out
}

pub async fn get_client_list(conn: &mut MultiplexedConnection) -> OpsResult<Vec<RedisClientEntry>> {
    let raw: String = redis::cmd("CLIENT")
        .arg("LIST")
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取 CLIENT LIST 失败: {err}")))?;
    Ok(parse_client_list(&raw))
}

pub async fn publish_message(
    conn: &mut MultiplexedConnection,
    channel: &str,
    message: &str,
) -> OpsResult<i64> {
    let ch = channel.trim();
    if ch.is_empty() {
        return Err(OpsError::Validation("Pub/Sub 频道名不能为空".to_owned()));
    }
    redis::cmd("PUBLISH")
        .arg(ch)
        .arg(message)
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("PUBLISH `{ch}` 失败: {err}")))
}

/// Executes a pre-authorized Redis CLI command line against an active connection.
/// Policy & hard-guard checks are enforced by the caller via `policy::evaluate_redis_command`.
pub async fn execute_command(
    conn: &mut MultiplexedConnection,
    raw_line: &str,
) -> OpsResult<RedisCliResult> {
    let args = split_redis_args(raw_line)?;
    let op = args[0].to_ascii_uppercase();

    let mut cmd = redis::cmd(&op);
    for arg in &args[1..] {
        cmd.arg(arg);
    }

    let val: RedisValue = cmd
        .query_async(conn)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("Redis 命令 `{op}` 执行失败: {err}")))?;

    let text = format_redis_cli_value(&val, 0);
    let json_val = redis_value_to_json(&val);

    Ok(RedisCliResult {
        command: args.join(" "),
        text,
        json: json_val,
    })
}

pub fn split_redis_args(raw: &str) -> OpsResult<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.trim().chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    current.push(match escaped {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => other,
                    });
                }
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }

        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            other => {
                current.push(other);
                in_token = true;
            }
        }
    }

    if quote.is_some() {
        return Err(OpsError::Validation("Redis 命令存在未闭合的引号".to_owned()));
    }
    if in_token {
        args.push(current);
    }
    if args.is_empty() {
        return Err(OpsError::Validation("Redis 命令不能为空".to_owned()));
    }
    Ok(args)
}

async fn apply_optional_ttl(
    conn: &mut MultiplexedConnection,
    key: &str,
    ttl: Option<i64>,
) -> OpsResult<()> {
    if let Some(secs) = ttl
        && secs > 0
    {
        let _: i64 = redis::cmd("EXPIRE")
            .arg(key)
            .arg(secs)
            .query_async(conn)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("设置 TTL 失败: {err}")))?;
    }
    Ok(())
}

fn validate_key(raw: &str) -> OpsResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(OpsError::Validation(
            "Redis Key 不能为空且长度不能超过 512 字节".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn json_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn redis_value_to_i64(val: &RedisValue) -> Option<i64> {
    match val {
        RedisValue::Int(n) => Some(*n),
        RedisValue::BulkString(b) => std::str::from_utf8(b).ok()?.trim().parse::<i64>().ok(),
        RedisValue::SimpleString(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn redis_value_to_plain_string(val: &RedisValue) -> String {
    match val {
        RedisValue::Nil => String::new(),
        RedisValue::Int(n) => n.to_string(),
        RedisValue::BulkString(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        RedisValue::SimpleString(s) => s.clone(),
        RedisValue::Okay => "OK".to_owned(),
        RedisValue::Double(d) => d.to_string(),
        RedisValue::Boolean(b) => b.to_string(),
        RedisValue::VerbatimString { text, .. } => text.clone(),
        RedisValue::BigNumber(n) => n.to_string(),
        _ => format_redis_cli_value(val, 0),
    }
}

fn redis_value_to_json(val: &RedisValue) -> Value {
    match val {
        RedisValue::Nil => Value::Null,
        RedisValue::Int(n) => json!(n),
        RedisValue::BulkString(bytes) => {
            Value::String(String::from_utf8_lossy(bytes).into_owned())
        }
        RedisValue::Array(items)
        | RedisValue::Set(items)
        | RedisValue::Push { data: items, .. } => {
            Value::Array(items.iter().map(redis_value_to_json).collect())
        }
        RedisValue::SimpleString(s) => Value::String(s.clone()),
        RedisValue::Okay => Value::String("OK".to_owned()),
        RedisValue::Map(pairs) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in pairs {
                obj.insert(redis_value_to_plain_string(k), redis_value_to_json(v));
            }
            Value::Object(obj)
        }
        RedisValue::Attribute { data, .. } => redis_value_to_json(data),
        RedisValue::Double(d) => json!(d),
        RedisValue::Boolean(b) => Value::Bool(*b),
        RedisValue::VerbatimString { text, .. } => Value::String(text.clone()),
        RedisValue::BigNumber(n) => Value::String(n.to_string()),
        RedisValue::ServerError(err) => json!({ "error": format!("{err:?}") }),
    }
}

fn format_redis_cli_value(val: &RedisValue, indent: usize) -> String {
    let pad = "  ".repeat(indent);
    match val {
        RedisValue::Nil => "(nil)".to_owned(),
        RedisValue::Int(n) => format!("(integer) {n}"),
        RedisValue::BulkString(bytes) => {
            let s = String::from_utf8_lossy(bytes);
            if s.contains('\n') {
                s.into_owned()
            } else {
                format!("\"{s}\"")
            }
        }
        RedisValue::SimpleString(s) => s.clone(),
        RedisValue::Okay => "OK".to_owned(),
        RedisValue::Double(d) => format!("(double) {d}"),
        RedisValue::Boolean(b) => format!("(bool) {b}"),
        RedisValue::VerbatimString { text, .. } => text.clone(),
        RedisValue::BigNumber(n) => n.to_string(),
        RedisValue::Array(items)
        | RedisValue::Set(items)
        | RedisValue::Push { data: items, .. } => {
            if items.is_empty() {
                return "(empty array)".to_owned();
            }
            items
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    format!("{pad}{}) {}", i + 1, format_redis_cli_value(v, indent + 1))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        RedisValue::Map(pairs) => {
            if pairs.is_empty() {
                return "(empty map)".to_owned();
            }
            pairs
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{pad}{} => {}",
                        format_redis_cli_value(k, indent + 1),
                        format_redis_cli_value(v, indent + 1)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        RedisValue::Attribute { data, .. } => format_redis_cli_value(data, indent),
        RedisValue::ServerError(err) => format!("(error) {err:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_roundtrip_and_auto_detect() {
        let sample = br#"{"user":"alice","roles":["admin","ops"],"active":true}"#;
        for codec in ["gzip", "zlib", "deflate", "base64"] {
            let encoded = encode_bytes(sample, codec).expect("encode");
            let (decoded, detected) = decode_bytes(&encoded, Some(codec));
            assert_eq!(detected, codec);
            assert_eq!(decoded, sample);

            if codec != "deflate" {
                let (auto_decoded, auto_det) = decode_bytes(&encoded, Some("auto"));
                assert_eq!(auto_det, codec);
                assert_eq!(auto_decoded, sample);
            }
        }

        // Plain digits must not falsely match base64
        let digits = b"1234567890123456";
        let (d, kind) = decode_bytes(digits, Some("auto"));
        assert_eq!(kind, "none");
        assert_eq!(d, digits);

        // Raw non-UTF8 binary passes through safely without lossy replacement
        let bin = vec![0xff, 0x00, 0xfe, 0x01, 0x80];
        let (out, kind) = decode_bytes(&bin, Some("auto"));
        assert_eq!(kind, "none");
        assert_eq!(out, bin);
    }

    #[test]
    fn format_bytes_modes() {
        let json_raw = br#"{"a":1,"b":"hello"}"#;
        let (txt, fmt, is_bin) = format_bytes_for_view(json_raw, Some("auto"));
        assert_eq!(fmt, "json");
        assert!(!is_bin);
        assert!(txt.contains("{\n"));

        let bin = [0x41u8, 0x00, 0xff];
        let (hex_txt, hex_fmt, hex_bin) = format_bytes_for_view(&bin, Some("auto"));
        assert_eq!(hex_fmt, "hex");
        assert!(hex_bin);
        assert!(hex_txt.contains("41 00 ff"));

        let (b_txt, b_fmt, _) = format_bytes_for_view(&[0b1010_0001], Some("binary"));
        assert_eq!(b_fmt, "binary");
        assert!(b_txt.contains("10100001"));

        let (bs_txt, bs_fmt, _) = format_bytes_for_view(&[0b1000_0001], Some("bitset"));
        assert_eq!(bs_fmt, "bitset");
        assert!(bs_txt.contains("Set Bits (BITCOUNT): 2"));
        assert!(bs_txt.contains("[0, 7]"));
    }

    #[test]
    fn parse_info_and_clients_and_slowlog() {
        let info = "\
# Server
redis_version:7.2.4
redis_mode:standalone
tcp_port:6379
uptime_in_seconds:4200
# Clients
connected_clients:12
blocked_clients:1
# Memory
used_memory:2097152
used_memory_human:2.00M
# Keyspace
db0:keys=42,expires=5,avg_ttl=12000
db3:keys=7,expires=0,avg_ttl=0
";
        let (sections, ks, detail) = parse_redis_info(info);
        assert_eq!(sections["Server"]["redis_version"], "7.2.4");
        assert_eq!(sections["Clients"]["blocked_clients"], "1");
        assert_eq!(ks["db0"], 42);
        assert_eq!(
            detail["db0"],
            RedisDbKeyspaceInfo {
                keys: 42,
                expires: 5,
                avg_ttl: 12000
            }
        );

        let clients = parse_client_list(
            "id=15 addr=127.0.0.1:50122 laddr=127.0.0.1:6379 fd=9 name=worker age=100 idle=2 flags=N db=0 sub=1 psub=0 qbuf=0 obl=0 oll=0 cmd=subscribe\n",
        );
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].id, "15");
        assert_eq!(clients[0].name, "worker");
        assert_eq!(clients[0].cmd, "subscribe");

        let slow_val = RedisValue::Array(vec![RedisValue::Array(vec![
            RedisValue::Int(7),
            RedisValue::Int(1700000000),
            RedisValue::Int(14500),
            RedisValue::Array(vec![
                RedisValue::BulkString(b"KEYS".to_vec()),
                RedisValue::BulkString(b"session:*".to_vec()),
            ]),
            RedisValue::BulkString(b"127.0.0.1:55555".to_vec()),
            RedisValue::BulkString(b"app".to_vec()),
        ])]);
        let logs = parse_slowlogs(&slow_val);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].id, 7);
        assert_eq!(logs[0].duration_us, 14500);
        assert_eq!(logs[0].command, "KEYS session:*");
        assert_eq!(logs[0].client_addr, "127.0.0.1:55555");
    }

    #[test]
    fn batch_delete_pattern_guards_wildcard() {
        assert!(validate_batch_delete_pattern("").is_err());
        assert!(validate_batch_delete_pattern("*").is_err());
        assert!(validate_batch_delete_pattern("***").is_err());
        assert_eq!(
            validate_batch_delete_pattern(" session:* ").unwrap(),
            "session:*"
        );
    }

    #[tokio::test]
    async fn live_redis_server_e2e_roundtrip() {
        let Some(bin) = ["/usr/bin/redis-server", "/usr/local/bin/redis-server"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
        else {
            eprintln!("skipping live_redis_server_e2e_roundtrip: redis-server not found");
            return;
        };

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let child = std::process::Command::new(bin)
            .args([
                "--port",
                &port.to_string(),
                "--bind",
                "127.0.0.1",
                "--save",
                "",
                "--appendonly",
                "no",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn redis-server");

        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _guard = KillOnDrop(child);

        let cfg = RedisEndpointConfig {
            host: "127.0.0.1".to_owned(),
            port,
            username: String::new(),
            password: None,
            database: 0,
            tls: false,
            tls_skip_verify: false,
        };

        let mut conn = None;
        for _ in 0..30 {
            if let Ok(c) = connect(&cfg, Some(0)).await {
                conn = Some(c);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut conn = conn.expect("connect to ephemeral redis-server");

        // String with gzip encode/decode + KEEPTTL
        set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "user:1:profile".to_owned(),
                key_type: "string".to_owned(),
                ttl: Some(120),
                value: json!(r#"{"name":"neo"}"#),
                field: None,
                old_field: None,
                score: None,
                op: None,
                encode: Some("gzip".to_owned()),
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();

        let str_detail = get_key_detail(&mut conn, "user:1:profile").await.unwrap();
        assert_eq!(str_detail.detected_decode.as_deref(), Some("gzip"));
        assert_eq!(str_detail.detected_format.as_deref(), Some("json"));
        assert!(str_detail.ttl > 0 && str_detail.ttl <= 120);

        // Preserve TTL on update
        set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "user:1:profile".to_owned(),
                key_type: "string".to_owned(),
                ttl: None,
                value: json!("updated"),
                field: None,
                old_field: None,
                score: None,
                op: None,
                encode: None,
                input_encoding: None,
                preserve_ttl: Some(true),
                index: None,
            },
        )
        .await
        .unwrap();
        let after_keepttl = get_key_detail(&mut conn, "user:1:profile").await.unwrap();
        assert!(after_keepttl.ttl > 0);

        // Hash hset + hrename + hdel
        set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "user:1:meta".to_owned(),
                key_type: "hash".to_owned(),
                ttl: None,
                value: json!("v1"),
                field: Some("f1".to_owned()),
                old_field: None,
                score: None,
                op: Some("hset".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();
        let h_renamed = set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "user:1:meta".to_owned(),
                key_type: "hash".to_owned(),
                ttl: None,
                value: json!("v2"),
                field: Some("f2".to_owned()),
                old_field: Some("f1".to_owned()),
                score: None,
                op: Some("hrename".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();
        let entries = h_renamed.value.as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["field"], "f2");
        assert_eq!(entries[0]["value"], "v2");

        // List rpush + lset + lrem_index
        for v in ["a", "b", "c"] {
            set_key_value(
                &mut conn,
                &RedisSetKeyInput {
                    db: Some(0),
                    key: "queue:jobs".to_owned(),
                    key_type: "list".to_owned(),
                    ttl: None,
                    value: json!(v),
                    field: None,
                    old_field: None,
                    score: None,
                    op: Some("rpush".to_owned()),
                    encode: None,
                    input_encoding: None,
                    preserve_ttl: None,
                    index: None,
                },
            )
            .await
            .unwrap();
        }
        set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "queue:jobs".to_owned(),
                key_type: "list".to_owned(),
                ttl: None,
                value: json!("B2"),
                field: None,
                old_field: None,
                score: None,
                op: Some("lset".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: Some(1),
            },
        )
        .await
        .unwrap();
        let list_after = set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "queue:jobs".to_owned(),
                key_type: "list".to_owned(),
                ttl: None,
                value: Value::Null,
                field: None,
                old_field: None,
                score: None,
                op: Some("lrem_index".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: Some(1),
            },
        )
        .await
        .unwrap();
        let list_arr = list_after.value.as_array().unwrap();
        assert_eq!(list_arr.len(), 2);
        assert_eq!(list_arr[0]["value"], "a");
        assert_eq!(list_arr[1]["value"], "c");

        // Set + ZSet + Stream
        set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "tags:1".to_owned(),
                key_type: "set".to_owned(),
                ttl: None,
                value: json!("rust"),
                field: None,
                old_field: None,
                score: None,
                op: Some("sadd".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();
        set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "rank:1".to_owned(),
                key_type: "zset".to_owned(),
                ttl: None,
                value: json!("bob"),
                field: Some("bob".to_owned()),
                old_field: None,
                score: Some(99.5),
                op: Some("zadd".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();
        let stream_detail = set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "events:1".to_owned(),
                key_type: "stream".to_owned(),
                ttl: None,
                value: json!({"ev": "login", "uid": "42"}),
                field: Some("*".to_owned()),
                old_field: None,
                score: None,
                op: Some("xadd".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();
        let s_entries = stream_detail.value.as_array().unwrap();
        assert_eq!(s_entries.len(), 1);
        let entry_id = s_entries[0]["id"].as_str().unwrap().to_owned();
        let stream_after_del = set_key_value(
            &mut conn,
            &RedisSetKeyInput {
                db: Some(0),
                key: "events:1".to_owned(),
                key_type: "stream".to_owned(),
                ttl: None,
                value: Value::Null,
                field: Some(entry_id),
                old_field: None,
                score: None,
                op: Some("xdel".to_owned()),
                encode: None,
                input_encoding: None,
                preserve_ttl: None,
                index: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(stream_after_del.length, Some(0));

        // Scan opts: type filter & exact match & rename
        let page = scan_keys_opts(
            &mut conn,
            &RedisScanOptions {
                pattern: "user:*".to_owned(),
                key_type: Some("hash".to_owned()),
                exact: false,
                cursor: 0,
                count: 100,
                include_meta: false,
                max_rounds: 10,
            },
        )
        .await
        .unwrap();
        assert_eq!(page.keys.len(), 1);
        assert_eq!(page.keys[0].key, "user:1:meta");

        let exact = scan_keys_opts(
            &mut conn,
            &RedisScanOptions {
                pattern: "tags:1".to_owned(),
                key_type: None,
                exact: true,
                cursor: 0,
                count: 50,
                include_meta: true,
                max_rounds: 1,
            },
        )
        .await
        .unwrap();
        assert_eq!(exact.keys.len(), 1);

        rename_key(&mut conn, "tags:1", "tags:renamed", false)
            .await
            .unwrap();
        let exported = export_keys(
            &mut conn,
            &[
                "tags:renamed".to_owned(),
                "user:1:meta".to_owned(),
                "queue:jobs".to_owned(),
                "rank:1".to_owned(),
            ],
        )
        .await
        .unwrap();
        assert_eq!(exported.len(), 4);

        let import_entries: Vec<RedisImportEntry> = exported
            .iter()
            .map(|e| RedisImportEntry {
                key: e.key.clone(),
                key_type: e.key_type.clone(),
                ttl: Some(e.ttl),
                value: e.value.clone(),
                is_binary: e.is_binary,
                raw_base64: e.raw_base64.clone(),
            })
            .collect();

        // Skip mode skips all existing keys
        let skipped_res = import_keys(&mut conn, &import_entries, "skip", "keep", None)
            .await
            .unwrap();
        assert_eq!(skipped_res.imported, 0);
        assert_eq!(skipped_res.skipped, 4);

        // Overwrite with custom TTL restores all 4 keys with TTL
        let overwrite_res =
            import_keys(&mut conn, &import_entries, "overwrite", "custom", Some(900))
                .await
                .unwrap();
        assert_eq!(overwrite_res.imported, 4);
        assert_eq!(overwrite_res.failed, 0);
        let restored = get_key_detail(&mut conn, "tags:renamed").await.unwrap();
        assert!(restored.ttl > 0 && restored.ttl <= 900);

        // Info, slowlog, client list, pubsub
        let info = ping_info(&mut conn, 0).await.unwrap();
        assert!(info.databases >= 16);
        assert!(info.sections.contains_key("Server"));

        let clients = get_client_list(&mut conn).await.unwrap();
        assert!(!clients.is_empty());

        let _slow = get_slowlogs(&mut conn, 10).await.unwrap();

        let mut pubsub = connect_pubsub(&cfg, Some(0)).await.unwrap();
        pubsub.subscribe("chan:test").await.unwrap();
        let receivers = publish_message(&mut conn, "chan:test", "hello-pubsub")
            .await
            .unwrap();
        assert_eq!(receivers, 1);

        // Batch TTL + batch delete by pattern
        let ttl_updated = batch_update_ttl(&mut conn, &["user:1:meta".to_owned()], 600)
            .await
            .unwrap();
        assert_eq!(ttl_updated, 1);

        let pat_del = delete_keys_by_pattern(&mut conn, "user:1:*", true, 100)
            .await
            .unwrap();
        assert_eq!(pat_del.matched, 2);
        assert_eq!(pat_del.removed, 2);
    }
}
