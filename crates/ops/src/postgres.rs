use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::{
    Column, Either, Executor, FromRow, Row, TypeInfo, ValueRef,
    postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow, PgSslMode},
};

use crate::{
    error::{OpsError, OpsResult},
    mysql::{
        MysqlColumnInfo, MysqlIndexInfo, MysqlQueryResult, MysqlResultColumn, MysqlRowCommitInput,
        MysqlSchemaOverview, MysqlTableDdl, MysqlTableInfo,
    },
};

#[derive(Debug, Clone)]
pub struct PostgresEndpointConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub database: String,
    pub tls: bool,
}

pub fn build_connect_options(
    cfg: &PostgresEndpointConfig,
    db_override: Option<&str>,
) -> PgConnectOptions {
    let username = if cfg.username.trim().is_empty() {
        "postgres"
    } else {
        cfg.username.trim()
    };
    let database = db_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = cfg.database.trim();
            if d.is_empty() { None } else { Some(d) }
        })
        .unwrap_or("postgres");

    let mut opts = PgConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(username)
        .database(database)
        .ssl_mode(if cfg.tls {
            PgSslMode::Require
        } else {
            PgSslMode::Prefer
        });

    if let Some(pw) = cfg.password.as_deref()
        && !pw.is_empty()
    {
        opts = opts.password(pw);
    }
    opts
}

pub async fn connect_pool(
    cfg: &PostgresEndpointConfig,
    db_override: Option<&str>,
    max_conns: u32,
) -> OpsResult<PgPool> {
    let opts = build_connect_options(cfg, db_override);
    PgPoolOptions::new()
        .max_connections(max_conns)
        .acquire_timeout(Duration::from_secs(6))
        .connect_with(opts)
        .await
        .map_err(|err| {
            OpsError::DriverConnection(format!(
                "PostgreSQL 连接失败 ({}:{}): {err}",
                cfg.host, cfg.port
            ))
        })
}

pub async fn ping_version(pool: &PgPool, host: &str, port: u16) -> OpsResult<String> {
    let row: (String,) = sqlx::query_as("SHOW server_version")
        .fetch_one(pool)
        .await
        .map_err(|err| {
            OpsError::DriverConnection(format!("PostgreSQL 握手失败 ({host}:{port}): {err}"))
        })?;
    Ok(row.0)
}

pub async fn list_databases(pool: &PgPool) -> OpsResult<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取 PostgreSQL 数据库列表失败: {err}")))?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

pub async fn inspect_schema(pool: &PgPool, database: &str) -> OpsResult<MysqlSchemaOverview> {
    #[derive(FromRow)]
    struct TblRow {
        table_schema: String,
        table_name: String,
        row_estimate: i64,
    }

    let tbl_rows = sqlx::query_as::<_, TblRow>(
        r#"
        SELECT
            t.table_schema,
            t.table_name,
            COALESCE(s.n_live_tup, 0)::BIGINT AS row_estimate
        FROM information_schema.tables t
        LEFT JOIN pg_stat_user_tables s
            ON s.schemaname = t.table_schema AND s.relname = t.table_name
        WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema')
          AND t.table_type = 'BASE TABLE'
        ORDER BY (t.table_schema <> 'public'), t.table_schema ASC, t.table_name ASC
        LIMIT 300
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取 PostgreSQL 表列表失败: {err}")))?;

    #[derive(FromRow)]
    struct ColRow {
        table_schema: String,
        table_name: String,
        column_name: String,
        data_type: String,
        is_nullable: String,
        column_default: Option<String>,
        is_pk: bool,
    }

    let col_rows = sqlx::query_as::<_, ColRow>(
        r#"
        SELECT
            c.table_schema,
            c.table_name,
            c.column_name,
            c.udt_name AS data_type,
            c.is_nullable,
            c.column_default,
            EXISTS (
                SELECT 1
                FROM information_schema.table_constraints tc
                JOIN information_schema.key_column_usage kcu
                    ON tc.constraint_name = kcu.constraint_name
                   AND tc.table_schema = kcu.table_schema
                WHERE tc.constraint_type = 'PRIMARY KEY'
                  AND tc.table_schema = c.table_schema
                  AND tc.table_name = c.table_name
                  AND kcu.column_name = c.column_name
            ) AS is_pk
        FROM information_schema.columns c
        WHERE c.table_schema NOT IN ('pg_catalog', 'information_schema')
        ORDER BY c.table_schema ASC, c.table_name ASC, c.ordinal_position ASC
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取 PostgreSQL 列信息失败: {err}")))?;

    let mut cols_map: HashMap<String, Vec<MysqlColumnInfo>> = HashMap::new();
    for c in col_rows {
        let key = format!("{}.{}", c.table_schema, c.table_name);
        cols_map.entry(key).or_default().push(MysqlColumnInfo {
            name: c.column_name,
            column_type: c.data_type,
            nullable: c.is_nullable.eq_ignore_ascii_case("YES"),
            is_primary_key: c.is_pk,
            default_value: c.column_default,
            extra: String::new(),
            comment: String::new(),
        });
    }

    let tables = tbl_rows
        .into_iter()
        .map(|t| {
            let display_name = if t.table_schema == "public" {
                t.table_name.clone()
            } else {
                format!("{}.{}", t.table_schema, t.table_name)
            };
            let key = format!("{}.{}", t.table_schema, t.table_name);
            MysqlTableInfo {
                name: display_name,
                engine: t.table_schema,
                row_estimate: t.row_estimate,
                comment: String::new(),
                columns: cols_map.remove(&key).unwrap_or_default(),
            }
        })
        .collect();

    Ok(MysqlSchemaOverview {
        database: database.to_owned(),
        tables,
    })
}

fn split_pg_table_name(raw: &str) -> (&str, &str) {
    if let Some((schema, table)) = raw.split_once('.') {
        (schema.trim(), table.trim())
    } else {
        ("public", raw.trim())
    }
}

pub async fn inspect_ddl(
    pool: &PgPool,
    database: &str,
    raw_table: &str,
) -> OpsResult<MysqlTableDdl> {
    let (schema, table) = split_pg_table_name(raw_table);
    let overview = inspect_schema(pool, database).await?;
    let columns = overview
        .tables
        .into_iter()
        .find(|t| t.name == raw_table || (schema == "public" && t.name == table))
        .map(|t| t.columns)
        .unwrap_or_default();

    #[derive(FromRow)]
    struct IdxRow {
        indexname: String,
        indexdef: String,
    }

    let idx_rows = sqlx::query_as::<_, IdxRow>(
        "SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = $1 AND tablename = $2 ORDER BY indexname ASC",
    )
    .bind(schema)
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let indexes: Vec<MysqlIndexInfo> = idx_rows
        .iter()
        .map(|r| MysqlIndexInfo {
            key_name: r.indexname.clone(),
            non_unique: i64::from(!r.indexdef.to_ascii_uppercase().contains("UNIQUE INDEX")),
            column_name: r.indexdef.clone(),
            index_type: "BTREE".to_owned(),
        })
        .collect();

    let mut ddl_lines = Vec::new();
    let mut pks = Vec::new();
    for col in &columns {
        let mut line = format!("  \"{}\" {}", col.name.replace('"', "\"\""), col.column_type);
        if !col.nullable {
            line.push_str(" NOT NULL");
        }
        if let Some(def) = &col.default_value {
            line.push_str(&format!(" DEFAULT {def}"));
        }
        ddl_lines.push(line);
        if col.is_primary_key {
            pks.push(format!("\"{}\"", col.name.replace('"', "\"\"")));
        }
    }
    if !pks.is_empty() {
        ddl_lines.push(format!("  PRIMARY KEY ({})", pks.join(", ")));
    }
    let mut create_sql = format!(
        "CREATE TABLE \"{}\".\"{}\" (\n{}\n);",
        schema.replace('"', "\"\""),
        table.replace('"', "\"\""),
        ddl_lines.join(",\n")
    );
    for idx in &idx_rows {
        create_sql.push_str(&format!("\n{};", idx.indexdef));
    }

    Ok(MysqlTableDdl {
        database: database.to_owned(),
        table: raw_table.to_owned(),
        create_sql,
        columns,
        indexes,
    })
}

pub async fn execute_sql(
    pool: &PgPool,
    database: Option<&str>,
    sql: &str,
    max_rows: usize,
) -> OpsResult<MysqlQueryResult> {
    let started = Instant::now();
    let max_rows = max_rows.clamp(1, 5000);

    let mut conn = pool
        .acquire()
        .await
        .map_err(|err| OpsError::DriverConnection(format!("获取 PostgreSQL 连接失败: {err}")))?;

    let mut columns: Vec<MysqlResultColumn> = Vec::new();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut truncated = false;
    let mut total_affected: u64 = 0;

    let mut stream = conn.fetch_many(sql);
    while let Some(item) = stream
        .try_next()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("PostgreSQL 执行失败: {err}")))?
    {
        match item {
            Either::Left(done) => {
                total_affected = total_affected.saturating_add(done.rows_affected());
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
                    rows.push(decode_pg_row(&row));
                } else {
                    truncated = true;
                }
            }
        }
    }

    Ok(MysqlQueryResult {
        database: database.map(str::to_owned),
        columns,
        rows,
        truncated,
        rows_affected: total_affected,
        last_insert_id: 0,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub async fn commit_rows(pool: &PgPool, input: &MysqlRowCommitInput) -> OpsResult<u64> {
    let (schema, table) = split_pg_table_name(&input.table);
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("开启 PostgreSQL 事务失败: {err}")))?;

    let mut affected: u64 = 0;
    for edit in &input.edits {
        if edit.changes.is_empty() || edit.primary_keys.is_empty() {
            return Err(OpsError::Validation(
                "行内编辑必须提供至少一个主键和修改列".to_owned(),
            ));
        }

        let mut param_idx = 1usize;
        let mut set_parts = Vec::new();
        let mut bind_vals: Vec<Option<String>> = Vec::new();

        for (col, val) in &edit.changes {
            set_parts.push(format!("\"{}\" = ${param_idx}", col.replace('"', "\"\"")));
            bind_vals.push(json_value_to_pg_text(val));
            param_idx += 1;
        }

        let mut where_parts = Vec::new();
        for (pk_col, pk_val) in &edit.primary_keys {
            where_parts.push(format!(
                "\"{}\"::text = ${param_idx}",
                pk_col.replace('"', "\"\"")
            ));
            bind_vals.push(json_value_to_pg_text(pk_val));
            param_idx += 1;
        }

        let query_str = format!(
            "UPDATE \"{}\".\"{}\" SET {} WHERE {}",
            schema.replace('"', "\"\""),
            table.replace('"', "\"\""),
            set_parts.join(", "),
            where_parts.join(" AND ")
        );

        let mut q = sqlx::query(&query_str);
        for v in bind_vals {
            q = q.bind(v);
        }
        let res = q
            .execute(&mut *tx)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("更新 PostgreSQL 行数据失败: {err}")))?;
        affected = affected.saturating_add(res.rows_affected());
    }

    tx.commit()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("提交 PostgreSQL 事务失败: {err}")))?;
    Ok(affected)
}

fn json_value_to_pg_text(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

fn decode_pg_row(row: &PgRow) -> Vec<Value> {
    (0..row.len())
        .map(|idx| {
            let Ok(raw) = row.try_get_raw(idx) else {
                return Value::Null;
            };
            if raw.is_null() {
                return Value::Null;
            }
            let type_name = row.column(idx).type_info().name().to_ascii_uppercase();
            if type_name == "BOOL"
                && let Ok(v) = row.try_get::<bool, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "INT2")
                && let Ok(v) = row.try_get::<i16, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "INT4")
                && let Ok(v) = row.try_get::<i32, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "INT8")
                && let Ok(v) = row.try_get::<i64, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "FLOAT4")
                && let Ok(v) = row.try_get::<f32, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "FLOAT8")
                && let Ok(v) = row.try_get::<f64, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "NUMERIC")
                && let Ok(v) = row.try_get::<sqlx::types::Decimal, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "UUID")
                && let Ok(v) = row.try_get::<uuid::Uuid, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "JSON" | "JSONB")
                && let Ok(v) = row.try_get::<Value, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "TIMESTAMPTZ")
                && let Ok(v) = row.try_get::<chrono::DateTime<chrono::Utc>, _>(idx)
            {
                return Value::String(v.to_rfc3339());
            }
            if matches!(type_name.as_str(), "TIMESTAMP")
                && let Ok(v) = row.try_get::<chrono::NaiveDateTime, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "DATE")
                && let Ok(v) = row.try_get::<chrono::NaiveDate, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if matches!(type_name.as_str(), "TIME")
                && let Ok(v) = row.try_get::<chrono::NaiveTime, _>(idx)
            {
                return Value::String(v.to_string());
            }
            if let Ok(s) = row.try_get::<String, _>(idx) {
                return Value::String(s);
            }
            if let Ok(bytes) = row.try_get::<Vec<u8>, _>(idx) {
                return Value::String(String::from_utf8_lossy(&bytes).into_owned());
            }
            Value::String(format!("<{type_name}>"))
        })
        .collect()
}
