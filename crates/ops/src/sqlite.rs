use std::{
    path::Path,
    time::{Duration, Instant},
};

use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::{
    Column, Either, Executor, FromRow, Row, TypeInfo, ValueRef,
    sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
        SqliteSynchronous,
    },
};

use crate::{
    error::{OpsError, OpsResult},
    mysql::{
        MysqlColumnInfo, MysqlIndexInfo, MysqlQueryResult, MysqlResultColumn, MysqlRowCommitInput,
        MysqlSchemaOverview, MysqlTableDdl, MysqlTableInfo,
    },
    policy,
};

#[derive(Debug, Clone)]
pub struct SqliteEndpointConfig {
    pub path: String,
    pub ssh_asset_id: Option<String>,
    pub read_only: bool,
}

pub fn display_db_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("main")
        .to_owned()
}

/// Returns true if the SQL batch may modify schema or data (triggers remote SFTP sync-back).
pub fn sql_may_mutate(raw_sql: &str) -> bool {
    let stmts = policy::split_sql_statements(raw_sql);
    for stmt in stmts {
        let upper = stmt.trim_start().to_ascii_uppercase();
        let first = upper
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or("");
        match first {
            "SELECT" | "EXPLAIN" => {}
            "PRAGMA" => {
                if upper.contains('=') {
                    return true;
                }
            }
            "WITH" => {
                if upper.contains("INSERT")
                    || upper.contains("UPDATE")
                    || upper.contains("DELETE")
                {
                    return true;
                }
            }
            "" => {}
            _ => return true,
        }
    }
    false
}

/// Opens a SQLite pool. For remote-cached copies (`self_contained = true`), uses
/// `JournalMode::Delete` so all commits land in the single `.db` file ready for SFTP upload.
pub async fn connect_pool(
    path: &Path,
    max_conns: u32,
    read_only: bool,
    self_contained: bool,
) -> OpsResult<SqlitePool> {
    let mut opts = SqliteConnectOptions::new()
        .filename(path)
        .busy_timeout(Duration::from_secs(5));

    if read_only {
        opts = opts.read_only(true);
    } else {
        opts = opts
            .create_if_missing(true)
            .journal_mode(if self_contained {
                SqliteJournalMode::Delete
            } else {
                SqliteJournalMode::Wal
            })
            .synchronous(SqliteSynchronous::Normal);
    }

    SqlitePoolOptions::new()
        .max_connections(max_conns)
        .connect_with(opts)
        .await
        .map_err(|err| {
            OpsError::DriverConnection(format!("打开 SQLite 文件失败 ({}): {err}", path.display()))
        })
}

pub async fn ping_version(pool: &SqlitePool) -> OpsResult<String> {
    let row: (String,) = sqlx::query_as("SELECT sqlite_version()")
        .fetch_one(pool)
        .await
        .map_err(|err| OpsError::DriverConnection(format!("SQLite 探针失败: {err}")))?;
    Ok(row.0)
}

pub async fn inspect_schema(
    pool: &SqlitePool,
    file_name: &str,
) -> OpsResult<MysqlSchemaOverview> {
    #[derive(FromRow)]
    struct MasterRow {
        name: String,
        r#type: String,
    }

    let tbl_rows = sqlx::query_as::<_, MasterRow>(
        "SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取 SQLite 表列表失败: {err}")))?;

    #[derive(FromRow)]
    struct PragmaCol {
        name: String,
        r#type: String,
        notnull: i64,
        dflt_value: Option<String>,
        pk: i64,
    }

    let mut tables = Vec::new();
    for tbl in tbl_rows {
        let escaped = tbl.name.replace('"', "\"\"");
        let pragma_sql = format!("PRAGMA table_info(\"{escaped}\")");
        let cols = sqlx::query_as::<_, PragmaCol>(&pragma_sql)
            .fetch_all(pool)
            .await
            .unwrap_or_default();

        let count_sql = format!("SELECT COUNT(*) FROM \"{escaped}\"");
        let row_estimate: i64 = sqlx::query_scalar(&count_sql)
            .fetch_one(pool)
            .await
            .unwrap_or(0);

        tables.push(MysqlTableInfo {
            name: tbl.name,
            engine: tbl.r#type.to_ascii_uppercase(),
            row_estimate,
            comment: String::new(),
            columns: cols
                .into_iter()
                .map(|c| MysqlColumnInfo {
                    name: c.name,
                    column_type: if c.r#type.is_empty() {
                        "TEXT".to_owned()
                    } else {
                        c.r#type
                    },
                    nullable: c.notnull == 0 && c.pk == 0,
                    is_primary_key: c.pk > 0,
                    default_value: c.dflt_value,
                    extra: String::new(),
                    comment: String::new(),
                })
                .collect(),
        });
    }

    Ok(MysqlSchemaOverview {
        database: file_name.to_owned(),
        tables,
    })
}

pub async fn inspect_ddl(
    pool: &SqlitePool,
    file_name: &str,
    table: &str,
) -> OpsResult<MysqlTableDdl> {
    let create_sql: String = sqlx::query_scalar(
        "SELECT COALESCE(sql, '') FROM sqlite_master WHERE name = ?1 AND type IN ('table', 'view')",
    )
    .bind(table)
    .fetch_optional(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取 SQLite DDL 失败: {err}")))?
    .unwrap_or_default();

    let overview = inspect_schema(pool, file_name).await?;
    let columns = overview
        .tables
        .into_iter()
        .find(|t| t.name == table)
        .map(|t| t.columns)
        .unwrap_or_default();

    #[derive(FromRow)]
    struct IdxListRow {
        name: String,
        unique: i64,
    }

    let escaped = table.replace('"', "\"\"");
    let idx_rows = sqlx::query_as::<_, IdxListRow>(&format!("PRAGMA index_list(\"{escaped}\")"))
        .fetch_all(pool)
        .await
        .unwrap_or_default();

    let indexes = idx_rows
        .into_iter()
        .map(|r| MysqlIndexInfo {
            key_name: r.name,
            non_unique: i64::from(r.unique == 0),
            column_name: String::new(),
            index_type: "BTREE".to_owned(),
        })
        .collect();

    Ok(MysqlTableDdl {
        database: file_name.to_owned(),
        table: table.to_owned(),
        create_sql,
        columns,
        indexes,
    })
}

pub async fn execute_sql(
    pool: &SqlitePool,
    file_name: &str,
    sql: &str,
    max_rows: usize,
) -> OpsResult<MysqlQueryResult> {
    let started = Instant::now();
    let max_rows = max_rows.clamp(1, 5000);

    let mut conn = pool
        .acquire()
        .await
        .map_err(|err| OpsError::DriverConnection(format!("获取 SQLite 连接失败: {err}")))?;

    let mut columns: Vec<MysqlResultColumn> = Vec::new();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut truncated = false;
    let mut total_affected: u64 = 0;
    let mut last_insert_id: u64 = 0;

    let mut stream = conn.fetch_many(sql);
    while let Some(item) = stream
        .try_next()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("SQLite 执行失败: {err}")))?
    {
        match item {
            Either::Left(done) => {
                total_affected = total_affected.saturating_add(done.rows_affected());
                if done.last_insert_rowid() > 0 {
                    last_insert_id = done.last_insert_rowid() as u64;
                }
            }
            Either::Right(row) => {
                if columns.is_empty() {
                    columns = row
                        .columns()
                        .iter()
                        .map(|c| MysqlResultColumn {
                            name: c.name().to_owned(),
                            type_name: c.type_info().name().to_owned(),
                        })
                        .collect();
                }
                if rows.len() < max_rows {
                    rows.push(decode_sqlite_row(&row));
                } else {
                    truncated = true;
                }
            }
        }
    }

    Ok(MysqlQueryResult {
        database: Some(file_name.to_owned()),
        columns,
        rows,
        truncated,
        rows_affected: total_affected,
        last_insert_id,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub async fn commit_rows(pool: &SqlitePool, input: &MysqlRowCommitInput) -> OpsResult<u64> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("开启 SQLite 事务失败: {err}")))?;

    let escaped_tbl = input.table.replace('"', "\"\"");
    let mut affected: u64 = 0;

    for edit in &input.edits {
        if edit.changes.is_empty() || edit.primary_keys.is_empty() {
            return Err(OpsError::Validation(
                "行内编辑必须提供至少一个主键和修改列".to_owned(),
            ));
        }

        let mut set_parts = Vec::new();
        let mut bind_vals: Vec<Option<String>> = Vec::new();
        for (col, val) in &edit.changes {
            set_parts.push(format!("\"{}\" = ?", col.replace('"', "\"\"")));
            bind_vals.push(json_to_opt_string(val));
        }

        let mut where_parts = Vec::new();
        for (pk_col, pk_val) in &edit.primary_keys {
            where_parts.push(format!(
                "CAST(\"{}\" AS TEXT) = ?",
                pk_col.replace('"', "\"\"")
            ));
            bind_vals.push(json_to_opt_string(pk_val));
        }

        let sql = format!(
            "UPDATE \"{escaped_tbl}\" SET {} WHERE {}",
            set_parts.join(", "),
            where_parts.join(" AND ")
        );
        let mut q = sqlx::query(&sql);
        for v in bind_vals {
            q = q.bind(v);
        }
        let res = q
            .execute(&mut *tx)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("更新 SQLite 行数据失败: {err}")))?;
        affected = affected.saturating_add(res.rows_affected());
    }

    tx.commit()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("提交 SQLite 事务失败: {err}")))?;
    Ok(affected)
}

fn json_to_opt_string(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

fn decode_sqlite_row(row: &SqliteRow) -> Vec<Value> {
    (0..row.len())
        .map(|idx| {
            let Ok(raw) = row.try_get_raw(idx) else {
                return Value::Null;
            };
            if raw.is_null() {
                return Value::Null;
            }
            if let Ok(v) = row.try_get::<i64, _>(idx) {
                return Value::String(v.to_string());
            }
            if let Ok(v) = row.try_get::<f64, _>(idx) {
                return Value::String(v.to_string());
            }
            if let Ok(s) = row.try_get::<String, _>(idx) {
                return Value::String(s);
            }
            if let Ok(bytes) = row.try_get::<Vec<u8>, _>(idx) {
                return Value::String(String::from_utf8_lossy(&bytes).into_owned());
            }
            Value::Null
        })
        .collect()
}
