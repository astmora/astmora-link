use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{
    Column, Either, Executor, FromRow, Row, TypeInfo,
    mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlSslMode},
};

use crate::error::{OpsError, OpsResult};

#[derive(Debug, Clone)]
pub struct MysqlEndpointConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub database: String,
    pub tls: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlColumnInfo {
    pub name: String,
    pub column_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub default_value: Option<String>,
    pub extra: String,
    pub comment: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlTableInfo {
    pub name: String,
    pub engine: String,
    pub row_estimate: i64,
    pub comment: String,
    pub columns: Vec<MysqlColumnInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlSchemaOverview {
    pub database: String,
    pub tables: Vec<MysqlTableInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlIndexInfo {
    pub key_name: String,
    pub non_unique: i64,
    pub column_name: String,
    pub index_type: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlTableDdl {
    pub database: String,
    pub table: String,
    pub create_sql: String,
    pub columns: Vec<MysqlColumnInfo>,
    pub indexes: Vec<MysqlIndexInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlResultColumn {
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlQueryResult {
    pub database: Option<String>,
    pub columns: Vec<MysqlResultColumn>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
    pub rows_affected: u64,
    pub last_insert_id: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlRowEdit {
    pub primary_keys: BTreeMap<String, Value>,
    pub changes: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlRowCommitInput {
    pub database: String,
    pub table: String,
    pub edits: Vec<MysqlRowEdit>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlSchemaDiffItem {
    pub table: String,
    pub column: String,
    pub source_def: String,
    pub target_def: String,
    pub status: String,
    pub sync_ddl: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlSchemaDiffResult {
    pub source_database: String,
    pub target_database: String,
    pub diffs: Vec<MysqlSchemaDiffItem>,
    pub migration_sql: String,
}

pub fn build_connect_options(cfg: &MysqlEndpointConfig) -> MySqlConnectOptions {
    let username = if cfg.username.trim().is_empty() {
        "root"
    } else {
        cfg.username.trim()
    };
    let mut opts = MySqlConnectOptions::new()
        .host(&cfg.host)
        .port(cfg.port)
        .username(username)
        .ssl_mode(if cfg.tls {
            MySqlSslMode::Required
        } else {
            MySqlSslMode::Preferred
        })
        .charset("utf8mb4");

    if let Some(pw) = cfg.password.as_deref()
        && !pw.is_empty()
    {
        opts = opts.password(pw);
    }
    if !cfg.database.trim().is_empty() {
        opts = opts.database(cfg.database.trim());
    }
    opts
}

pub async fn connect_pool(cfg: &MysqlEndpointConfig, max_conns: u32) -> OpsResult<MySqlPool> {
    let opts = build_connect_options(cfg);
    MySqlPoolOptions::new()
        .max_connections(max_conns)
        .acquire_timeout(Duration::from_secs(6))
        .idle_timeout(Duration::from_secs(120))
        .connect_with(opts)
        .await
        .map_err(|err| map_mysql_conn_error(&cfg.host, cfg.port, err))
}

pub async fn ping_version(pool: &MySqlPool, host: &str, port: u16) -> OpsResult<String> {
    let version: String = sqlx::query_scalar("SELECT VERSION()")
        .fetch_one(pool)
        .await
        .map_err(|err| map_mysql_conn_error(host, port, err))?;
    Ok(version)
}

pub async fn list_databases(pool: &MySqlPool) -> OpsResult<Vec<String>> {
    let rows = sqlx::query("SHOW DATABASES")
        .fetch_all(pool)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("获取数据库列表失败: {err}")))?;

    let mut dbs = Vec::with_capacity(rows.len());
    for row in rows {
        if let Ok(Some(bytes)) = row.try_get_unchecked::<Option<Vec<u8>>, usize>(0)
            && let Ok(name) = std::str::from_utf8(&bytes)
        {
            dbs.push(name.to_owned());
        }
    }
    Ok(dbs)
}

pub async fn inspect_schema(pool: &MySqlPool, database: &str) -> OpsResult<MysqlSchemaOverview> {
    let db_name = validate_ident(database, "数据库名称")?;

    #[derive(FromRow)]
    struct TableRow {
        table_name: String,
        engine: String,
        table_rows: i64,
        table_comment: String,
    }

    let table_rows = sqlx::query_as::<_, TableRow>(
        r#"
        SELECT
            CAST(TABLE_NAME AS CHAR) AS table_name,
            CAST(COALESCE(ENGINE, 'InnoDB') AS CHAR) AS engine,
            CAST(COALESCE(TABLE_ROWS, 0) AS SIGNED) AS table_rows,
            CAST(COALESCE(TABLE_COMMENT, '') AS CHAR) AS table_comment
        FROM information_schema.TABLES
        WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'VIEW')
        ORDER BY TABLE_NAME ASC
        "#,
    )
    .bind(&db_name)
    .fetch_all(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取表元数据失败: {err}")))?;

    #[derive(FromRow)]
    struct ColRow {
        table_name: String,
        column_name: String,
        column_type: String,
        is_nullable: String,
        column_key: String,
        column_default: Option<String>,
        extra: String,
        column_comment: String,
    }

    let col_rows = sqlx::query_as::<_, ColRow>(
        r#"
        SELECT
            CAST(TABLE_NAME AS CHAR) AS table_name,
            CAST(COLUMN_NAME AS CHAR) AS column_name,
            CAST(COLUMN_TYPE AS CHAR) AS column_type,
            CAST(IS_NULLABLE AS CHAR) AS is_nullable,
            CAST(COALESCE(COLUMN_KEY, '') AS CHAR) AS column_key,
            CAST(COLUMN_DEFAULT AS CHAR) AS column_default,
            CAST(COALESCE(EXTRA, '') AS CHAR) AS extra,
            CAST(COALESCE(COLUMN_COMMENT, '') AS CHAR) AS column_comment
        FROM information_schema.COLUMNS
        WHERE TABLE_SCHEMA = ?
        ORDER BY TABLE_NAME ASC, ORDINAL_POSITION ASC
        "#,
    )
    .bind(&db_name)
    .fetch_all(pool)
    .await
    .map_err(|err| OpsError::DriverQuery(format!("读取列元数据失败: {err}")))?;

    let mut cols_by_table: HashMap<String, Vec<MysqlColumnInfo>> = HashMap::new();
    for col in col_rows {
        cols_by_table
            .entry(col.table_name)
            .or_default()
            .push(MysqlColumnInfo {
                name: col.column_name,
                column_type: col.column_type,
                nullable: col.is_nullable.eq_ignore_ascii_case("YES"),
                is_primary_key: col.column_key.eq_ignore_ascii_case("PRI"),
                default_value: col.column_default,
                extra: col.extra,
                comment: col.column_comment,
            });
    }

    let tables = table_rows
        .into_iter()
        .map(|tbl| {
            let columns = cols_by_table.remove(&tbl.table_name).unwrap_or_default();
            MysqlTableInfo {
                name: tbl.table_name,
                engine: tbl.engine,
                row_estimate: tbl.table_rows,
                comment: tbl.table_comment,
                columns,
            }
        })
        .collect();

    Ok(MysqlSchemaOverview {
        database: db_name,
        tables,
    })
}

pub async fn inspect_table_ddl(
    pool: &MySqlPool,
    database: &str,
    table: &str,
) -> OpsResult<MysqlTableDdl> {
    let db_name = validate_ident(database, "数据库名称")?;
    let table_name = validate_ident(table, "数据表名称")?;

    let overview = inspect_schema(pool, &db_name).await?;
    let table_info = overview
        .tables
        .into_iter()
        .find(|t| t.name == table_name)
        .ok_or_else(|| OpsError::NotFound(format!("表 `{db_name}.{table_name}` 不存在")))?;

    let quoted_target = format!("{}.{}", quote_ident(&db_name), quote_ident(&table_name));
    let create_row = sqlx::raw_sql(&format!("SHOW CREATE TABLE {quoted_target}"))
        .fetch_one(pool)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取 SHOW CREATE TABLE 失败: {err}")))?;

    let create_sql = match create_row.try_get_unchecked::<Option<Vec<u8>>, usize>(1) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        _ => String::new(),
    };

    let idx_rows = sqlx::raw_sql(&format!("SHOW INDEX FROM {quoted_target}"))
        .fetch_all(pool)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取索引信息失败: {err}")))?;

    let mut indexes = Vec::with_capacity(idx_rows.len());
    for row in idx_rows {
        let key_name = row_cell_string(&row, "Key_name");
        let non_unique = row_cell_string(&row, "Non_unique")
            .parse::<i64>()
            .unwrap_or(1);
        let column_name = row_cell_string(&row, "Column_name");
        let index_type = row_cell_string(&row, "Index_type");
        indexes.push(MysqlIndexInfo {
            key_name,
            non_unique,
            column_name,
            index_type,
        });
    }

    Ok(MysqlTableDdl {
        database: db_name,
        table: table_name,
        create_sql,
        columns: table_info.columns,
        indexes,
    })
}

pub async fn execute_sql(
    pool: &MySqlPool,
    database: Option<&str>,
    sql: &str,
    max_rows: usize,
) -> OpsResult<MysqlQueryResult> {
    if sql.trim().is_empty() {
        return Err(OpsError::Validation("SQL 语句不能为空".to_owned()));
    }
    let started = Instant::now();
    let max_rows = max_rows.clamp(1, 2000);
    let mut conn = pool
        .acquire()
        .await
        .map_err(|err| OpsError::DriverConnection(format!("获取 MySQL 连接失败: {err}")))?;

    let selected_db = match database.map(str::trim).filter(|s| !s.is_empty()) {
        Some(db) => {
            let valid_db = validate_ident(db, "数据库名称")?;
            let use_sql = format!("USE {}", quote_ident(&valid_db));
            conn.execute(sqlx::raw_sql(&use_sql))
                .await
                .map_err(|err| OpsError::DriverQuery(format!("切换数据库 `{valid_db}` 失败: {err}")))?;
            Some(valid_db)
        }
        None => None,
    };

    let mut columns: Vec<MysqlResultColumn> = Vec::new();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut truncated = false;
    let mut rows_affected = 0u64;
    let mut last_insert_id = 0u64;

    {
        let mut stream = sqlx::raw_sql(sql).fetch_many(&mut *conn);
        while let Some(item) = stream
            .try_next()
            .await
            .map_err(|err| OpsError::DriverQuery(format!("SQL 执行失败: {err}")))?
        {
            match item {
                Either::Left(done) => {
                    rows_affected = rows_affected.saturating_add(done.rows_affected());
                    if done.last_insert_id() > 0 {
                        last_insert_id = done.last_insert_id();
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
                        let mut cells = Vec::with_capacity(row.columns().len());
                        for (idx, col) in row.columns().iter().enumerate() {
                            cells.push(decode_mysql_cell(&row, idx, col.type_info().name()));
                        }
                        rows.push(cells);
                    } else {
                        truncated = true;
                    }
                }
            }
        }
    }

    Ok(MysqlQueryResult {
        database: selected_db,
        columns,
        rows,
        truncated,
        rows_affected,
        last_insert_id,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub async fn commit_row_edits(pool: &MySqlPool, input: &MysqlRowCommitInput) -> OpsResult<u64> {
    if input.edits.is_empty() {
        return Err(OpsError::Validation("没有待提交的单元格修改".to_owned()));
    }
    if input.edits.len() > 200 {
        return Err(OpsError::Validation("单次提交修改上限为 200 行".to_owned()));
    }

    let db_name = validate_ident(&input.database, "数据库名称")?;
    let table_name = validate_ident(&input.table, "数据表名称")?;

    let overview = inspect_schema(pool, &db_name).await?;
    let table_info = overview
        .tables
        .into_iter()
        .find(|t| t.name == table_name)
        .ok_or_else(|| OpsError::NotFound(format!("表 `{db_name}.{table_name}` 不存在")))?;

    let valid_cols: HashMap<&str, &MysqlColumnInfo> = table_info
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();
    let pk_cols: Vec<&str> = table_info
        .columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.as_str())
        .collect();

    if pk_cols.is_empty() {
        return Err(OpsError::Validation(format!(
            "表 `{db_name}.{table_name}` 没有主键，无法精确定位行写回"
        )));
    }

    let mut tx = pool
        .begin()
        .await
        .map_err(|err| OpsError::DriverConnection(format!("开启 MySQL 事务失败: {err}")))?;

    let quoted_target = format!("{}.{}", quote_ident(&db_name), quote_ident(&table_name));
    let mut total_affected = 0u64;

    for edit in &input.edits {
        if edit.changes.is_empty() {
            continue;
        }

        for pk_name in &pk_cols {
            if !edit.primary_keys.contains_key(*pk_name) {
                return Err(OpsError::Validation(format!(
                    "缺少主键值 `{pk_name}`，无法精确定位行"
                )));
            }
        }
        for col in edit.primary_keys.keys().chain(edit.changes.keys()) {
            if !valid_cols.contains_key(col.as_str()) {
                return Err(OpsError::Validation(format!(
                    "字段 `{col}` 不存在于表 `{db_name}.{table_name}` 中"
                )));
            }
        }

        let mut set_clauses = Vec::with_capacity(edit.changes.len());
        let mut bindings: Vec<Option<String>> = Vec::new();
        for (col, val) in &edit.changes {
            set_clauses.push(format!("{} = ?", quote_ident(col)));
            bindings.push(json_value_to_opt_string(val)?);
        }

        let mut where_clauses = Vec::with_capacity(edit.primary_keys.len());
        for (pk, val) in &edit.primary_keys {
            if val.is_null() {
                return Err(OpsError::Validation(format!("主键值 `{pk}` 不能为空")));
            }
            where_clauses.push(format!("{} = ?", quote_ident(pk)));
            bindings.push(json_value_to_opt_string(val)?);
        }

        let sql = format!(
            "UPDATE {quoted_target} SET {} WHERE {}",
            set_clauses.join(", "),
            where_clauses.join(" AND ")
        );
        let mut query = sqlx::query(&sql);
        for val in bindings {
            query = query.bind(val);
        }

        let done = query
            .execute(&mut *tx)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("提交单元格修改失败: {err}")))?;
        total_affected = total_affected.saturating_add(done.rows_affected());
    }

    tx.commit()
        .await
        .map_err(|err| OpsError::DriverQuery(format!("提交 MySQL 事务失败: {err}")))?;

    Ok(total_affected)
}

pub async fn diff_schemas(
    source_pool: &MySqlPool,
    source_database: &str,
    target_pool: &MySqlPool,
    target_database: &str,
) -> OpsResult<MysqlSchemaDiffResult> {
    let source = inspect_schema(source_pool, source_database).await?;
    let target = inspect_schema(target_pool, target_database).await?;

    let target_tables: HashMap<String, MysqlTableInfo> = target
        .tables
        .into_iter()
        .map(|t| (t.name.clone(), t))
        .collect();

    let mut diffs = Vec::new();
    let mut ddl_statements = Vec::new();
    let target_db_q = quote_ident(&target.database);

    for src_table in &source.tables {
        let Some(tgt_table) = target_tables.get(&src_table.name) else {
            let sync_ddl = match inspect_table_ddl(source_pool, &source.database, &src_table.name).await {
                Ok(ddl) if !ddl.create_sql.trim().is_empty() => {
                    let prefix = format!("CREATE TABLE {}", quote_ident(&src_table.name));
                    let replacement = format!(
                        "CREATE TABLE IF NOT EXISTS {target_db_q}.{}",
                        quote_ident(&src_table.name)
                    );
                    let rewritten = ddl.create_sql.replacen(&prefix, &replacement, 1);
                    format!("{rewritten};")
                }
                _ => format!(
                    "-- 需在目标库 {target_db_q} 手动创建表 {}",
                    quote_ident(&src_table.name)
                ),
            };
            ddl_statements.push(sync_ddl.clone());
            diffs.push(MysqlSchemaDiffItem {
                table: src_table.name.clone(),
                column: "<TABLE>".to_owned(),
                source_def: format!("{} ({} cols)", src_table.engine, src_table.columns.len()),
                target_def: "— (缺失表)".to_owned(),
                status: "missing_in_target".to_owned(),
                sync_ddl,
            });
            continue;
        };

        let tgt_cols: HashMap<&str, &MysqlColumnInfo> = tgt_table
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();

        for col in &src_table.columns {
            let src_def = format_column_def(col);
            match tgt_cols.get(col.name.as_str()) {
                None => {
                    let sync_ddl = format!(
                        "ALTER TABLE {target_db_q}.{} ADD COLUMN {} {src_def};",
                        quote_ident(&src_table.name),
                        quote_ident(&col.name)
                    );
                    ddl_statements.push(sync_ddl.clone());
                    diffs.push(MysqlSchemaDiffItem {
                        table: src_table.name.clone(),
                        column: col.name.clone(),
                        source_def: src_def,
                        target_def: "— (缺失字段)".to_owned(),
                        status: "missing_in_target".to_owned(),
                        sync_ddl,
                    });
                }
                Some(tgt_col) => {
                    let tgt_def = format_column_def(tgt_col);
                    if !col.column_type.eq_ignore_ascii_case(&tgt_col.column_type)
                        || col.nullable != tgt_col.nullable
                    {
                        let sync_ddl = format!(
                            "ALTER TABLE {target_db_q}.{} MODIFY COLUMN {} {src_def};",
                            quote_ident(&src_table.name),
                            quote_ident(&col.name)
                        );
                        ddl_statements.push(sync_ddl.clone());
                        diffs.push(MysqlSchemaDiffItem {
                            table: src_table.name.clone(),
                            column: col.name.clone(),
                            source_def: src_def,
                            target_def: tgt_def,
                            status: "type_mismatch".to_owned(),
                            sync_ddl,
                        });
                    } else {
                        diffs.push(MysqlSchemaDiffItem {
                            table: src_table.name.clone(),
                            column: col.name.clone(),
                            source_def: src_def,
                            target_def: tgt_def,
                            status: "matched".to_owned(),
                            sync_ddl: String::new(),
                        });
                    }
                }
            }
        }
    }

    let migration_sql = if ddl_statements.is_empty() {
        "-- 源库与目标库表结构完全一致，无需执行变更".to_owned()
    } else {
        format!(
            "-- Auto-generated MySQL Schema Diff ({}.* -> {}.*)\n{}",
            source.database,
            target.database,
            ddl_statements.join("\n")
        )
    };

    Ok(MysqlSchemaDiffResult {
        source_database: source.database,
        target_database: target.database,
        diffs,
        migration_sql,
    })
}

fn format_column_def(col: &MysqlColumnInfo) -> String {
    let null_kw = if col.nullable { "NULL" } else { "NOT NULL" };
    match col.default_value.as_deref() {
        Some(def) if !def.is_empty() => format!(
            "{} {null_kw} DEFAULT '{}'",
            col.column_type,
            def.replace('\'', "''")
        ),
        _ => format!("{} {null_kw}", col.column_type),
    }
}

fn decode_mysql_cell(row: &sqlx::mysql::MySqlRow, idx: usize, type_name: &str) -> Value {
    match row.try_get_unchecked::<Option<Vec<u8>>, usize>(idx) {
        Ok(None) => Value::Null,
        Ok(Some(bytes)) => {
            let upper = type_name.to_ascii_uppercase();
            if upper.contains("BLOB") || upper.contains("BINARY") {
                return Value::String(format_hex_preview(&bytes));
            }
            match std::str::from_utf8(&bytes) {
                Ok(text) => Value::String(text.to_owned()),
                Err(_) => Value::String(format_hex_preview(&bytes)),
            }
        }
        Err(_) => Value::String("<decode_error>".to_owned()),
    }
}

fn row_cell_string(row: &sqlx::mysql::MySqlRow, col_name: &str) -> String {
    row.columns()
        .iter()
        .position(|c| c.name().eq_ignore_ascii_case(col_name))
        .and_then(|idx| {
            row.try_get_unchecked::<Option<Vec<u8>>, usize>(idx)
                .ok()
                .flatten()
        })
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn format_hex_preview(bytes: &[u8]) -> String {
    let take = bytes.len().min(64);
    let mut out = String::with_capacity(2 + take * 2 + 12);
    out.push_str("0x");
    for b in &bytes[..take] {
        out.push_str(&format!("{b:02x}"));
    }
    if bytes.len() > 64 {
        out.push_str(&format!("… ({} bytes)", bytes.len()));
    }
    out
}

fn json_value_to_opt_string(val: &Value) -> OpsResult<Option<String>> {
    match val {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        Value::Number(n) => Ok(Some(n.to_string())),
        Value::Bool(b) => Ok(Some(if *b { "1".to_owned() } else { "0".to_owned() })),
        other => Err(OpsError::Validation(format!(
            "不支持的单元格值类型: {other}"
        ))),
    }
}

pub fn validate_ident(raw: &str, label: &str) -> OpsResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 128 {
        return Err(OpsError::Validation(format!(
            "{label}不能为空且不能超过 128 个字符"
        )));
    }
    if trimmed.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(OpsError::Validation(format!("{label}包含非法控制字符")));
    }
    Ok(trimmed.to_owned())
}

pub fn quote_ident(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

fn map_mysql_conn_error(host: &str, port: u16, err: sqlx::Error) -> OpsError {
    OpsError::DriverConnection(format!("MySQL 连接失败 ({host}:{port}): {err}"))
}
