//! Descriptor-driven Ops API routes for:
//! - Driver Discovery (`GET /api/v1/ops/drivers`)
//! - Unified SQL Databases (`/api/v1/ops/db/{id}/*` -> MySQL / PostgreSQL / SQLite)
//! - Redis (`/api/v1/ops/redis/{id}/*`) with cached `MultiplexedConnection` reuse
//! - Docker Engine (`/api/v1/ops/docker/{id}/*`) supporting Unix/TCP/PeerLink & SSH delegation

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    backend::OpsBackend,
    config::{SaveCustomTypeInput, StoredCustomType},
    docker::{
        self, DockerContainerStats, DockerContainerSummary, DockerImageSummary, DockerSystemInfo,
    },
    driver::{
        DbDriverId, DbExecContext, SqlQueryResult, SqlRowCommitInput, SqlSchemaOverview,
        SqlTableDdl, get_sql_driver, list_driver_descriptors,
    },
    elasticsearch::{
        self, EsAnalyzeToken, EsClusterOverview, EsIndexDetail, EsIndexSummary, EsNodeSummary,
        EsRawResponse, EsSearchResult, EsShardSummary,
    },
    error::{OpsError, OpsResult},
    generic,
    policy::{self, PolicyDecision, PolicyEvalOptions},
    redis as redis_driver,
    registry::OpsDriverRegistry,
    routes::{OpsState, extract_token_pub},
    s3::{
        self, S3BucketSummary, S3ListObjectsResult, S3PresignResult, S3PutResult,
    },
    ssh,
};

fn mount_redis_routes<B: OpsBackend>(router: Router<Arc<OpsState<B>>>) -> Router<Arc<OpsState<B>>> {
    router
        .route("/api/v1/ops/redis/{id}/info", get(redis_info::<B>))
        .route("/api/v1/ops/redis/{id}/scan", get(redis_scan::<B>))
        .route(
            "/api/v1/ops/redis/{id}/key",
            get(redis_get_key::<B>)
                .post(redis_set_key::<B>)
                .delete(redis_delete_key::<B>),
        )
        .route("/api/v1/ops/redis/{id}/ttl", post(redis_update_ttl::<B>))
        .route("/api/v1/ops/redis/{id}/rename", post(redis_rename_key::<B>))
        .route(
            "/api/v1/ops/redis/{id}/keys/delete",
            post(redis_batch_delete::<B>),
        )
        .route(
            "/api/v1/ops/redis/{id}/keys/ttl",
            post(redis_batch_ttl::<B>),
        )
        .route(
            "/api/v1/ops/redis/{id}/keys/export",
            post(redis_export_keys::<B>),
        )
        .route(
            "/api/v1/ops/redis/{id}/keys/import",
            post(redis_import_keys::<B>),
        )
        .route("/api/v1/ops/redis/{id}/slowlog", get(redis_slowlog::<B>))
        .route("/api/v1/ops/redis/{id}/clients", get(redis_clients::<B>))
        .route("/api/v1/ops/redis/{id}/publish", post(redis_publish::<B>))
        .route("/api/v1/ops/redis/{id}/exec", post(redis_exec::<B>))
        .route("/ws/v1/ops/redis/{id}/pubsub", get(ws_redis_pubsub::<B>))
}

fn mount_es_routes<B: OpsBackend>(router: Router<Arc<OpsState<B>>>) -> Router<Arc<OpsState<B>>> {
    router
        .route("/api/v1/ops/es/{id}/overview", get(es_overview::<B>))
        .route("/api/v1/ops/es/{id}/nodes", get(es_nodes::<B>))
        .route(
            "/api/v1/ops/es/{id}/indices",
            get(es_list_indices::<B>).post(es_create_index::<B>),
        )
        .route(
            "/api/v1/ops/es/{id}/indices/{index}",
            get(es_get_index_detail::<B>).delete(es_delete_index::<B>),
        )
        .route(
            "/api/v1/ops/es/{id}/indices/{index}/action",
            post(es_index_action::<B>),
        )
        .route(
            "/api/v1/ops/es/{id}/indices/{index}/settings",
            post(es_update_settings::<B>),
        )
        .route(
            "/api/v1/ops/es/{id}/indices/{index}/mapping",
            post(es_update_mapping::<B>),
        )
        .route("/api/v1/ops/es/{id}/aliases", post(es_manage_aliases::<B>))
        .route("/api/v1/ops/es/{id}/shards", get(es_list_shards::<B>))
        .route("/api/v1/ops/es/{id}/search", post(es_search::<B>))
        .route(
            "/api/v1/ops/es/{id}/doc",
            get(es_get_doc::<B>)
                .post(es_index_doc::<B>)
                .delete(es_delete_doc::<B>),
        )
        .route("/api/v1/ops/es/{id}/doc/update", post(es_update_doc::<B>))
        .route("/api/v1/ops/es/{id}/analyze", post(es_analyze::<B>))
        .route("/api/v1/ops/es/{id}/cat/{endpoint}", get(es_cat::<B>))
        .route("/api/v1/ops/es/{id}/request", post(es_raw_request::<B>))
}

pub fn build_driver_ops_router<B: OpsBackend>(state: Arc<OpsState<B>>) -> Router {
    let router = Router::new()
        .route("/api/v1/ops/drivers", get(get_ops_drivers::<B>))
        // Custom Asset Types (`ops_custom_types`)
        .route(
            "/api/v1/ops/custom-types",
            get(list_custom_types::<B>).post(create_custom_type::<B>),
        )
        .route(
            "/api/v1/ops/custom-types/{slug}",
            get(get_custom_type::<B>)
                .put(update_custom_type::<B>)
                .delete(delete_custom_type::<B>),
        )
        // Unified SQL DB (MySQL / PostgreSQL / SQLite)
        .route("/api/v1/ops/db/{id}/databases", get(db_databases::<B>))
        .route("/api/v1/ops/db/{id}/schema", get(db_schema::<B>))
        .route("/api/v1/ops/db/{id}/ddl", get(db_ddl::<B>))
        .route("/api/v1/ops/db/{id}/query", post(db_query::<B>))
        .route("/api/v1/ops/db/{id}/rows/commit", post(db_commit_rows::<B>))
        .route("/api/v1/ops/db/{id}/refresh", post(db_refresh::<B>));
    let router = mount_redis_routes(router)
        // Docker
        .route("/api/v1/ops/docker/{id}/info", get(docker_info::<B>))
        .route(
            "/api/v1/ops/docker/{id}/containers",
            get(docker_containers::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/action",
            post(docker_container_action::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/logs",
            get(docker_container_logs::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/stats",
            get(docker_container_stats::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/inspect",
            get(docker_container_inspect::<B>),
        )
        .route("/api/v1/ops/docker/{id}/images", get(docker_images::<B>))
        .route(
            "/api/v1/ops/docker/{id}/images/{img}",
            delete(docker_remove_image::<B>),
        )
        // S3 Object Storage
        .route("/api/v1/ops/s3/{id}/buckets", get(s3_list_buckets::<B>))
        .route("/api/v1/ops/s3/{id}/objects", get(s3_list_objects::<B>))
        .route(
            "/api/v1/ops/s3/{id}/object",
            get(s3_download_object::<B>)
                .post(s3_upload_object::<B>)
                .delete(s3_delete_object::<B>)
                .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/api/v1/ops/s3/{id}/presign", post(s3_presign_object::<B>));
    mount_es_routes(router).with_state(state)
}

/// Data-plane-only driver routes mounted on local desktop/node daemons (`local-ops` feature).
/// Omits control-plane metadata routes (`/drivers`, `/custom-types*`) which remain proxied to server.
pub(crate) fn build_local_driver_ops_router<B: OpsBackend>(state: Arc<OpsState<B>>) -> Router {
    let router = Router::new()
        // Unified SQL DB (MySQL / PostgreSQL / SQLite)
        .route("/api/v1/ops/db/{id}/databases", get(db_databases::<B>))
        .route("/api/v1/ops/db/{id}/schema", get(db_schema::<B>))
        .route("/api/v1/ops/db/{id}/ddl", get(db_ddl::<B>))
        .route("/api/v1/ops/db/{id}/query", post(db_query::<B>))
        .route("/api/v1/ops/db/{id}/rows/commit", post(db_commit_rows::<B>))
        .route("/api/v1/ops/db/{id}/refresh", post(db_refresh::<B>));
    let router = mount_redis_routes(router)
        // Docker
        .route("/api/v1/ops/docker/{id}/info", get(docker_info::<B>))
        .route(
            "/api/v1/ops/docker/{id}/containers",
            get(docker_containers::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/action",
            post(docker_container_action::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/logs",
            get(docker_container_logs::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/stats",
            get(docker_container_stats::<B>),
        )
        .route(
            "/api/v1/ops/docker/{id}/containers/{cid}/inspect",
            get(docker_container_inspect::<B>),
        )
        .route("/api/v1/ops/docker/{id}/images", get(docker_images::<B>))
        .route(
            "/api/v1/ops/docker/{id}/images/{img}",
            delete(docker_remove_image::<B>),
        )
        // S3 Object Storage
        .route("/api/v1/ops/s3/{id}/buckets", get(s3_list_buckets::<B>))
        .route("/api/v1/ops/s3/{id}/objects", get(s3_list_objects::<B>))
        .route(
            "/api/v1/ops/s3/{id}/object",
            get(s3_download_object::<B>)
                .post(s3_upload_object::<B>)
                .delete(s3_delete_object::<B>)
                .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/api/v1/ops/s3/{id}/presign", post(s3_presign_object::<B>));
    mount_es_routes(router).with_state(state)
}

// ── Driver Discovery & Custom Asset Types ──────────────────────────────────

pub(crate) fn custom_type_to_driver_json(ct: &StoredCustomType) -> Value {
    let fields: Vec<Value> = ct
        .fields
        .iter()
        .map(|f| {
            json!({
                "name": f.name,
                "label": f.label,
                "fieldType": if f.secret { "password" } else { "text" },
                "required": f.required,
                "placeholder": f.placeholder,
                "defaultValue": f.default_value,
            })
        })
        .collect();
    json!({
        "id": ct.slug,
        "label": ct.name,
        "category": "http",
        "custom": true,
        "execMode": ct.exec_mode,
        "description": if ct.description.is_empty() {
            format!("自定义 HTTP 运维类型 `{}`（支持宿主机模板凭据注入与多跳代理链）", ct.name)
        } else {
            ct.description.clone()
        },
        "defaultBaseUrl": ct.default_base_url,
        "capabilities": {
            "supportsSql": false,
            "supportsMultiDatabase": false,
            "supportsSchemaInspect": false,
            "supportsDdlInspect": false,
            "supportsRowCommit": false,
            "supportsRemoteRefresh": false,
            "supportsSshDelegation": false,
            "supportsPty": false,
            "supportsSftp": false,
            "supportsTunnel": true,
            "supportsCredentialRef": true,
        },
        "fields": fields,
        "helpExamples": [
            format!("linkctl exec <asset> --type {} -- \"GET /\"", ct.slug),
            format!("linkctl help {}", ct.slug),
        ],
    })
}

async fn get_ops_drivers<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<Value>>> {
    let token = extract_token_pub(&headers, None)?;
    let custom_types = st.backend.list_custom_types(&token).await?;
    let mut out: Vec<Value> = list_driver_descriptors()
        .into_iter()
        .filter_map(|d| serde_json::to_value(d).ok())
        .collect();
    for ct in &custom_types {
        out.push(custom_type_to_driver_json(ct));
    }
    Ok(Json(out))
}

fn validate_custom_type_spec(ct: &StoredCustomType) -> OpsResult<()> {
    generic::validate_custom_type_slug(&ct.slug)?;
    if ct.name.trim().is_empty() {
        return Err(OpsError::Validation("自定义类型名称不能为空".to_owned()));
    }
    if ct.fields.len() > 32 {
        return Err(OpsError::Validation("自定义类型最多配置 32 个字段".to_owned()));
    }
    for f in &ct.fields {
        let fname = f.name.trim();
        if fname.is_empty()
            || !fname
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(OpsError::Validation(format!(
                "无效字段名 `{}`（仅允许字母、数字、`_`、`-`）",
                f.name
            )));
        }
    }
    if ct.injections.len() > 32 {
        return Err(OpsError::Validation("自定义类型最多配置 32 条注入规则".to_owned()));
    }
    for inj in &ct.injections {
        let tgt = inj.target.trim().to_ascii_lowercase();
        if !matches!(tgt.as_str(), "header" | "query") {
            return Err(OpsError::Validation(format!(
                "注入目标 `{}` 无效，仅支持 header / query",
                inj.target
            )));
        }
        if inj.name.trim().is_empty() {
            return Err(OpsError::Validation("注入规则的 Header/Query 名称不能为空".to_owned()));
        }
        if inj.template.trim().is_empty() {
            return Err(OpsError::Validation("注入规则的模板内容不能为空".to_owned()));
        }
        let opens = inj.template.matches("{{").count();
        let closes = inj.template.matches("}}").count();
        if opens != closes {
            return Err(OpsError::Validation(format!(
                "注入模板 `{}` 中 `{{{{` 与 `}}}}` 未闭合",
                inj.name
            )));
        }
    }
    Ok(())
}

async fn list_custom_types<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<StoredCustomType>>> {
    let token = extract_token_pub(&headers, None)?;
    let list = st.backend.list_custom_types(&token).await?;
    Ok(Json(list))
}

async fn get_custom_type<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> OpsResult<Json<StoredCustomType>> {
    let token = extract_token_pub(&headers, None)?;
    let norm = slug.trim().to_ascii_lowercase();
    let ct = st
        .backend
        .get_custom_type(&token, &norm)
        .await?
        .ok_or_else(|| OpsError::NotFound(format!("未找到自定义类型 `{norm}`")))?;
    Ok(Json(ct))
}

async fn create_custom_type<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<SaveCustomTypeInput>,
) -> OpsResult<Json<StoredCustomType>> {
    let token = extract_token_pub(&headers, None)?;
    let slug = generic::validate_custom_type_slug(input.slug.as_deref().unwrap_or(""))?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OpsError::Validation("自定义类型名称不能为空".to_owned()))?
        .to_owned();
    let now = chrono::Utc::now().timestamp();
    let mut item = StoredCustomType {
        slug: slug.clone(),
        name,
        exec_mode: input
            .exec_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("http")
            .to_ascii_lowercase(),
        description: input.description.unwrap_or_default().trim().to_owned(),
        default_base_url: input.default_base_url.unwrap_or_default().trim().to_owned(),
        fields: input.fields.unwrap_or_default(),
        injections: input.injections.unwrap_or_default(),
        docs_markdown: input.docs_markdown.unwrap_or_default(),
        created_at: now,
        updated_at: now,
    };
    if item.exec_mode != "http" {
        item.exec_mode = "http".to_owned();
    }
    validate_custom_type_spec(&item)?;
    let saved = st.backend.save_custom_type(&token, item).await?;
    let detail = json!({
        "slug": saved.slug,
        "name": saved.name,
        "fieldCount": saved.fields.len(),
        "injectionCount": saved.injections.len(),
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.custom_type.save", None, &detail)
        .await;
    Ok(Json(saved))
}

async fn update_custom_type<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(input): Json<SaveCustomTypeInput>,
) -> OpsResult<Json<StoredCustomType>> {
    let token = extract_token_pub(&headers, None)?;
    let norm_slug = generic::validate_custom_type_slug(&slug)?;
    let mut existing = st
        .backend
        .get_custom_type(&token, &norm_slug)
        .await?
        .ok_or_else(|| OpsError::NotFound(format!("未找到自定义类型 `{norm_slug}`")))?;
    if let Some(n) = input.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        existing.name = n.to_owned();
    }
    if let Some(d) = input.description {
        existing.description = d.trim().to_owned();
    }
    if let Some(u) = input.default_base_url {
        existing.default_base_url = u.trim().to_owned();
    }
    if let Some(f) = input.fields {
        existing.fields = f;
    }
    if let Some(inj) = input.injections {
        existing.injections = inj;
    }
    if let Some(docs) = input.docs_markdown {
        existing.docs_markdown = docs;
    }
    existing.updated_at = chrono::Utc::now().timestamp();
    validate_custom_type_spec(&existing)?;
    let saved = st.backend.save_custom_type(&token, existing).await?;
    let detail = json!({
        "slug": saved.slug,
        "name": saved.name,
        "fieldCount": saved.fields.len(),
        "injectionCount": saved.injections.len(),
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.custom_type.save", None, &detail)
        .await;
    Ok(Json(saved))
}

async fn delete_custom_type<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let norm_slug = slug.trim().to_ascii_lowercase();
    let deleted = st.backend.delete_custom_type(&token, &norm_slug).await?;
    if !deleted {
        return Err(OpsError::NotFound(format!("未找到自定义类型 `{norm_slug}`")));
    }
    let detail = json!({ "slug": norm_slug }).to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.custom_type.delete", None, &detail)
        .await;
    Ok(Json(json!({ "ok": true, "slug": norm_slug })))
}

// ── Unified SQL Database Routes ────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DbDriverQuery {
    #[serde(default)]
    driver: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DbSchemaQuery {
    #[serde(default)]
    database: Option<String>,
    #[serde(default)]
    driver: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DbDdlQuery {
    #[serde(default)]
    database: Option<String>,
    table: String,
    #[serde(default)]
    driver: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DbSqlInput {
    #[serde(default)]
    database: Option<String>,
    sql: String,
    #[serde(default)]
    max_rows: Option<usize>,
    #[serde(default)]
    driver: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DbCommitInput {
    #[serde(flatten)]
    commit: SqlRowCommitInput,
    #[serde(default)]
    driver: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DbRowCommitResponse {
    rows_affected: u64,
    driver: String,
}

async fn db_databases<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DbDriverQuery>,
) -> OpsResult<Json<Vec<String>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let db_id = DbDriverId::resolve_for_asset(&asset, query.driver.as_deref())?;
    let drv = get_sql_driver::<B>(db_id);
    let ctx = DbExecContext {
        backend: st.backend.as_ref(),
        drivers: &st.drivers,
        token: &token,
        asset: &asset,
    };
    let dbs = drv.list_databases(ctx).await?;
    Ok(Json(dbs))
}

async fn db_schema<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DbSchemaQuery>,
) -> OpsResult<Json<SqlSchemaOverview>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let db_id = DbDriverId::resolve_for_asset(&asset, query.driver.as_deref())?;
    let drv = get_sql_driver::<B>(db_id);
    let ctx = DbExecContext {
        backend: st.backend.as_ref(),
        drivers: &st.drivers,
        token: &token,
        asset: &asset,
    };
    let schema = drv.inspect_schema(ctx, query.database.as_deref()).await?;
    Ok(Json(schema))
}

async fn db_ddl<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DbDdlQuery>,
) -> OpsResult<Json<SqlTableDdl>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let db_id = DbDriverId::resolve_for_asset(&asset, query.driver.as_deref())?;
    let drv = get_sql_driver::<B>(db_id);
    let ctx = DbExecContext {
        backend: st.backend.as_ref(),
        drivers: &st.drivers,
        token: &token,
        asset: &asset,
    };
    let ddl = drv
        .inspect_ddl(ctx, query.database.as_deref(), &query.table)
        .await?;
    Ok(Json(ddl))
}

async fn db_query<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<DbSqlInput>,
) -> OpsResult<Json<SqlQueryResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let db_id = DbDriverId::resolve_for_asset(&asset, input.driver.as_deref())?;
    let drv_name = db_id.as_str();

    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, drv_name)
        .await?;
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_sql_command(&input.sql, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": drv_name,
            "assetName": asset.name,
            "database": input.database,
            "command": input.sql.chars().take(300).collect::<String>(),
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    let drv = get_sql_driver::<B>(db_id);
    let ctx = DbExecContext {
        backend: st.backend.as_ref(),
        drivers: &st.drivers,
        token: &token,
        asset: &asset,
    };
    let res = drv
        .execute_sql(
            ctx,
            input.database.as_deref(),
            &input.sql,
            input.max_rows.unwrap_or(500),
        )
        .await?;

    let detail = json!({
        "source": "web",
        "driver": drv_name,
        "assetName": asset.name,
        "database": res.database,
        "command": input.sql.chars().take(300).collect::<String>(),
        "rowsReturned": res.rows.len(),
        "rowsAffected": res.rows_affected,
        "durationMs": res.elapsed_ms,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(
            &token,
            &format!("ops.exec.{drv_name}"),
            Some(&asset.id),
            &detail,
        )
        .await;
    Ok(Json(res))
}

async fn db_commit_rows<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<DbCommitInput>,
) -> OpsResult<Json<DbRowCommitResponse>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let db_id = DbDriverId::resolve_for_asset(&asset, input.driver.as_deref())?;
    let drv_name = db_id.as_str();
    let drv = get_sql_driver::<B>(db_id);
    let ctx = DbExecContext {
        backend: st.backend.as_ref(),
        drivers: &st.drivers,
        token: &token,
        asset: &asset,
    };
    let rows_affected = drv.commit_rows(ctx, &input.commit).await?;
    let detail = json!({
        "source": "web",
        "driver": drv_name,
        "assetName": asset.name,
        "database": input.commit.database,
        "table": input.commit.table,
        "rowsAffected": rows_affected,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(
            &token,
            &format!("ops.{drv_name}.commit_rows"),
            Some(&asset.id),
            &detail,
        )
        .await;
    Ok(Json(DbRowCommitResponse {
        rows_affected,
        driver: drv_name.to_owned(),
    }))
}

async fn db_refresh<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    st.drivers.invalidate_mysql_pool(&asset.id).await;
    st.drivers.invalidate_postgres_pools(&asset.id).await;
    st.drivers.invalidate_sqlite_pool(&asset.id).await;
    Ok(Json(json!({ "ok": true, "assetId": asset.id })))
}

// ── Redis Routes (Pooled MultiplexedConnection Reuse) ──────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisDbQuery {
    #[serde(default)]
    db: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisScanQuery {
    #[serde(default)]
    db: Option<i64>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    key_type: Option<String>,
    #[serde(default)]
    exact: Option<bool>,
    #[serde(default)]
    meta: Option<bool>,
    #[serde(default)]
    cursor: Option<u64>,
    #[serde(default)]
    count: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisKeyQuery {
    #[serde(default)]
    db: Option<i64>,
    key: String,
    #[serde(default)]
    cursor: Option<u64>,
    #[serde(default)]
    stream_cursor: Option<String>,
    #[serde(default)]
    count: Option<usize>,
    #[serde(default)]
    match_pattern: Option<String>,
    #[serde(default)]
    decode: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default, rename = "async")]
    async_unlink: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisTtlInput {
    #[serde(default)]
    db: Option<i64>,
    key: String,
    ttl: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisRenameInput {
    #[serde(default)]
    db: Option<i64>,
    key: String,
    new_key: String,
    #[serde(default)]
    overwrite: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisBatchDeleteInput {
    #[serde(default)]
    db: Option<i64>,
    #[serde(default)]
    keys: Option<Vec<String>>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default, rename = "async")]
    async_unlink: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisBatchTtlInput {
    #[serde(default)]
    db: Option<i64>,
    keys: Vec<String>,
    ttl: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisKeysExportInput {
    #[serde(default)]
    db: Option<i64>,
    keys: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisKeysImportInput {
    #[serde(default)]
    db: Option<i64>,
    entries: Vec<redis_driver::RedisImportEntry>,
    #[serde(default)]
    conflict: Option<String>,
    #[serde(default)]
    ttl_mode: Option<String>,
    #[serde(default)]
    custom_ttl: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisSlowLogQuery {
    #[serde(default)]
    db: Option<i64>,
    #[serde(default)]
    count: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisPublishInput {
    #[serde(default)]
    db: Option<i64>,
    channel: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisExecInput {
    #[serde(default)]
    db: Option<i64>,
    command: String,
}

fn ensure_redis_writable(asset: &crate::backend::ResolvedOpsAsset) -> OpsResult<()> {
    if asset.config.redis.as_ref().is_some_and(|r| r.read_only) {
        return Err(OpsError::Forbidden(
            "该 Redis 资产已开启「只读保护模式」，拒绝写入/修改/删除操作".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) async fn with_cached_redis<B, T, F, Fut>(
    st: &OpsState<B>,
    token: &str,
    asset: &crate::backend::ResolvedOpsAsset,
    db: Option<i64>,
    op: F,
) -> OpsResult<T>
where
    B: OpsBackend,
    F: Fn(redis::aio::MultiplexedConnection, i64) -> Fut,
    Fut: std::future::Future<Output = OpsResult<T>>,
{
    let (conn, eff_db) = st
        .drivers
        .redis_conn(st.backend.as_ref(), token, asset, db)
        .await?;
    match op(conn, eff_db).await {
        Ok(val) => Ok(val),
        Err(OpsError::DriverConnection(_)) => {
            st.drivers.invalidate_redis_conns(&asset.id).await;
            let (fresh, eff_db2) = st
                .drivers
                .redis_conn(st.backend.as_ref(), token, asset, db)
                .await?;
            op(fresh, eff_db2).await
        }
        Err(other) => Err(other),
    }
}

async fn redis_info<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RedisDbQuery>,
) -> OpsResult<Json<redis_driver::RedisServerInfo>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let info = with_cached_redis(&st, &token, &asset, query.db, |mut conn, db| async move {
        redis_driver::ping_info(&mut conn, db).await
    })
    .await?;
    Ok(Json(info))
}

async fn redis_scan<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RedisScanQuery>,
) -> OpsResult<Json<redis_driver::RedisScanPage>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let opts = redis_driver::RedisScanOptions {
        pattern: query.pattern.unwrap_or_else(|| "*".to_owned()),
        key_type: query.key_type,
        exact: query.exact.unwrap_or(false),
        cursor: query.cursor.unwrap_or(0),
        count: query.count.unwrap_or(500),
        include_meta: query.meta.unwrap_or(false),
        max_rounds: 15,
    };
    let page = with_cached_redis(&st, &token, &asset, query.db, |mut conn, _| {
        let o = opts.clone();
        async move { redis_driver::scan_keys_opts(&mut conn, &o).await }
    })
    .await?;
    Ok(Json(page))
}

async fn redis_get_key<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RedisKeyQuery>,
) -> OpsResult<Json<redis_driver::RedisKeyDetail>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let opts = redis_driver::RedisKeyDetailOptions {
        key: query.key,
        cursor: query.cursor.unwrap_or(0),
        stream_cursor: query.stream_cursor,
        count: query.count.unwrap_or(200),
        match_pattern: query.match_pattern,
        decode: query.decode,
        format: query.format,
    };
    let detail = with_cached_redis(&st, &token, &asset, query.db, |mut conn, _| {
        let o = opts.clone();
        async move { redis_driver::get_key_detail_opts(&mut conn, &o).await }
    })
    .await?;
    Ok(Json(detail))
}

async fn redis_set_key<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<redis_driver::RedisSetKeyInput>,
) -> OpsResult<Json<redis_driver::RedisKeyDetail>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let db = input.db;
    let key_for_audit = input.key.clone();
    let kind_for_audit = input.key_type.clone();
    let op_for_audit = input.op.clone();
    let res = with_cached_redis(&st, &token, &asset, db, |mut conn, _| {
        let inp = input.clone();
        async move { redis_driver::set_key_value(&mut conn, &inp).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": op_for_audit.as_deref().unwrap_or("set_key"),
        "key": key_for_audit,
        "keyType": kind_for_audit,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.set_key", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn redis_update_ttl<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisTtlInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let key = input.key.clone();
    let ttl = input.ttl;
    let new_ttl = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let k = key.clone();
        async move { redis_driver::update_ttl(&mut conn, &k, ttl).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": "update_ttl",
        "key": input.key,
        "ttl": new_ttl,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.ttl", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "ttl": new_ttl })))
}

async fn redis_rename_key<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisRenameInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let old_key = input.key.clone();
    let new_key = input.new_key.clone();
    let overwrite = input.overwrite.unwrap_or(false);
    with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let ok = old_key.clone();
        let nk = new_key.clone();
        async move { redis_driver::rename_key(&mut conn, &ok, &nk, overwrite).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": "rename",
        "key": input.key,
        "newKey": input.new_key,
        "overwrite": overwrite,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.rename", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "newKey": input.new_key })))
}

async fn redis_delete_key<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RedisKeyQuery>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let key = query.key.clone();
    let async_unlink = query.async_unlink.unwrap_or(true);
    let removed = with_cached_redis(&st, &token, &asset, query.db, |mut conn, _| {
        let k = key.clone();
        async move { redis_driver::delete_key_ex(&mut conn, &k, async_unlink).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": if async_unlink { "unlink_key" } else { "delete_key" },
        "key": query.key,
        "removed": removed,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.del", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

async fn redis_batch_delete<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisBatchDeleteInput>,
) -> OpsResult<Json<redis_driver::RedisBatchDeleteResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let async_unlink = input.async_unlink.unwrap_or(true);

    let res = if let Some(ref pat) = input.pattern {
        let p = pat.clone();
        with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
            let pat_inner = p.clone();
            async move {
                redis_driver::delete_keys_by_pattern(&mut conn, &pat_inner, async_unlink, 5000)
                    .await
            }
        })
        .await?
    } else if let Some(ref keys) = input.keys {
        let ks = keys.clone();
        let matched = ks.len();
        let removed = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
            let keys_inner = ks.clone();
            async move { redis_driver::batch_delete_keys(&mut conn, &keys_inner, async_unlink).await }
        })
        .await?;
        redis_driver::RedisBatchDeleteResult {
            matched,
            removed,
            truncated: false,
        }
    } else {
        return Err(OpsError::Validation(
            "批量删除需要指定 `keys` 或 `pattern`".to_owned(),
        ));
    };

    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": "batch_delete",
        "pattern": input.pattern,
        "keysCount": input.keys.as_ref().map(Vec::len),
        "matched": res.matched,
        "removed": res.removed,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.batch_del", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn redis_batch_ttl<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisBatchTtlInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let keys = input.keys.clone();
    let ttl = input.ttl;
    let updated = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let ks = keys.clone();
        async move { redis_driver::batch_update_ttl(&mut conn, &ks, ttl).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": "batch_ttl",
        "count": input.keys.len(),
        "updated": updated,
        "ttl": ttl,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.batch_ttl", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "updated": updated, "ttl": ttl })))
}

async fn redis_export_keys<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisKeysExportInput>,
) -> OpsResult<Json<Vec<redis_driver::RedisExportEntry>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let keys = input.keys;
    let entries = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let ks = keys.clone();
        async move { redis_driver::export_keys(&mut conn, &ks).await }
    })
    .await?;
    Ok(Json(entries))
}

async fn redis_import_keys<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisKeysImportInput>,
) -> OpsResult<Json<redis_driver::RedisImportResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let entries = input.entries.clone();
    let conflict = input.conflict.clone().unwrap_or_else(|| "skip".to_owned());
    let ttl_mode = input.ttl_mode.clone().unwrap_or_else(|| "keep".to_owned());
    let custom_ttl = input.custom_ttl;
    let res = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let es = entries.clone();
        let conf = conflict.clone();
        let tm = ttl_mode.clone();
        async move { redis_driver::import_keys(&mut conn, &es, &conf, &tm, custom_ttl).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": "import_keys",
        "total": input.entries.len(),
        "imported": res.imported,
        "skipped": res.skipped,
        "failed": res.failed,
        "conflict": input.conflict,
        "ttlMode": input.ttl_mode,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.import", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn redis_slowlog<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RedisSlowLogQuery>,
) -> OpsResult<Json<Vec<redis_driver::RedisSlowLogEntry>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let count = query.count.unwrap_or(50);
    let logs = with_cached_redis(&st, &token, &asset, query.db, |mut conn, _| async move {
        redis_driver::get_slowlogs(&mut conn, count).await
    })
    .await?;
    Ok(Json(logs))
}

async fn redis_clients<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RedisDbQuery>,
) -> OpsResult<Json<Vec<redis_driver::RedisClientEntry>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let list = with_cached_redis(&st, &token, &asset, query.db, |mut conn, _| async move {
        redis_driver::get_client_list(&mut conn).await
    })
    .await?;
    Ok(Json(list))
}

async fn redis_publish<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisPublishInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    ensure_redis_writable(&asset)?;
    let channel = input.channel.clone();
    let message = input.message.clone();
    let receivers = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let ch = channel.clone();
        let msg = message.clone();
        async move { redis_driver::publish_message(&mut conn, &ch, &msg).await }
    })
    .await?;
    let audit = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "op": "publish",
        "channel": input.channel,
        "receivers": receivers,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.redis.publish", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "receivers": receivers })))
}

async fn redis_exec<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<RedisExecInput>,
) -> OpsResult<Json<redis_driver::RedisCliResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    if asset.config.redis.as_ref().is_some_and(|r| r.read_only)
        && !policy::is_readonly_redis_command(&input.command)
    {
        let reason = "该 Redis 资产已开启「只读保护模式」，仅允许只读查询命令".to_owned();
        let detail = json!({
            "source": "web",
            "driver": "redis",
            "assetName": asset.name,
            "command": input.command.chars().take(300).collect::<String>(),
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "redis")
        .await?;
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_redis_command(&input.command, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": "redis",
            "assetName": asset.name,
            "command": input.command.chars().take(300).collect::<String>(),
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    let cmd_str = input.command.clone();
    let res = with_cached_redis(&st, &token, &asset, input.db, |mut conn, _| {
        let c = cmd_str.clone();
        async move { redis_driver::execute_command(&mut conn, &c).await }
    })
    .await?;
    let detail = json!({
        "source": "web",
        "driver": "redis",
        "assetName": asset.name,
        "db": input.db,
        "command": input.command.chars().take(300).collect::<String>(),
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.exec.redis", Some(&asset.id), &detail)
        .await;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
enum PubSubClientFrame {
    Subscribe { channels: Vec<String> },
    Psubscribe { channels: Vec<String> },
    Unsubscribe { channels: Vec<String> },
    Punsubscribe { channels: Vec<String> },
    Ping,
}

async fn ws_redis_pubsub<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> OpsResult<Response> {
    let token = extract_token_pub(&headers, Some(&query))?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let db = query.get("db").and_then(|s| s.parse::<i64>().ok());
    let init_channels: Vec<String> = query
        .get("channels")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let init_patterns: Vec<String> = query
        .get("patterns")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let ws = ws.map_err(|e| OpsError::Validation(e.to_string()))?;
    Ok(ws.on_upgrade(move |socket| {
        handle_redis_pubsub_socket(socket, st, token, asset, db, init_channels, init_patterns)
    }))
}

async fn handle_redis_pubsub_socket<B: OpsBackend>(
    mut socket: WebSocket,
    st: Arc<OpsState<B>>,
    token: String,
    asset: crate::backend::ResolvedOpsAsset,
    db: Option<i64>,
    init_channels: Vec<String>,
    init_patterns: Vec<String>,
) {
    let handle = match st
        .drivers
        .redis_pubsub(st.backend.as_ref(), &token, &asset, db)
        .await
    {
        Ok(h) => h,
        Err(err) => {
            let msg = json!({ "type": "error", "message": err.to_string() }).to_string();
            let _ = socket.send(Message::Text(msg.into())).await;
            return;
        }
    };

    let _lease = handle._lease;
    let (mut ps_sink, mut ps_stream) = handle.pubsub.split();

    for ch in &init_channels {
        if let Err(err) = ps_sink.subscribe(ch).await {
            let msg = json!({ "type": "error", "message": format!("订阅 `{ch}` 失败: {err}") })
                .to_string();
            let _ = socket.send(Message::Text(msg.into())).await;
        }
    }
    for pat in &init_patterns {
        if let Err(err) = ps_sink.psubscribe(pat).await {
            let msg = json!({ "type": "error", "message": format!("模式订阅 `{pat}` 失败: {err}") })
                .to_string();
            let _ = socket.send(Message::Text(msg.into())).await;
        }
    }

    let ready_msg = json!({ "type": "ready" }).to_string();
    if socket.send(Message::Text(ready_msg.into())).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            maybe_ws = socket.recv() => {
                let Some(Ok(frame)) = maybe_ws else {
                    break;
                };
                match frame {
                    Message::Close(_) => break,
                    Message::Text(text) => {
                        let Ok(cmd) = serde_json::from_str::<PubSubClientFrame>(&text) else {
                            let err_msg = json!({ "type": "error", "message": "无效的 Pub/Sub 控制指令" }).to_string();
                            if socket.send(Message::Text(err_msg.into())).await.is_err() {
                                break;
                            }
                            continue;
                        };
                        match cmd {
                            PubSubClientFrame::Ping => {
                                let pong = json!({ "type": "pong" }).to_string();
                                if socket.send(Message::Text(pong.into())).await.is_err() {
                                    break;
                                }
                            }
                            PubSubClientFrame::Subscribe { channels } => {
                                let mut ok_ch = Vec::new();
                                for ch in channels.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                                    if let Err(err) = ps_sink.subscribe(&ch).await {
                                        let err_msg = json!({ "type": "error", "message": format!("SUBSCRIBE `{ch}` 失败: {err}") }).to_string();
                                        let _ = socket.send(Message::Text(err_msg.into())).await;
                                    } else {
                                        ok_ch.push(ch);
                                    }
                                }
                                if !ok_ch.is_empty() {
                                    let ack = json!({ "type": "subscribed", "pattern": false, "channels": ok_ch }).to_string();
                                    if socket.send(Message::Text(ack.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            PubSubClientFrame::Psubscribe { channels } => {
                                let mut ok_ch = Vec::new();
                                for pat in channels.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                                    if let Err(err) = ps_sink.psubscribe(&pat).await {
                                        let err_msg = json!({ "type": "error", "message": format!("PSUBSCRIBE `{pat}` 失败: {err}") }).to_string();
                                        let _ = socket.send(Message::Text(err_msg.into())).await;
                                    } else {
                                        ok_ch.push(pat);
                                    }
                                }
                                if !ok_ch.is_empty() {
                                    let ack = json!({ "type": "subscribed", "pattern": true, "channels": ok_ch }).to_string();
                                    if socket.send(Message::Text(ack.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            PubSubClientFrame::Unsubscribe { channels } => {
                                let mut ok_ch = Vec::new();
                                for ch in channels.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                                    if ps_sink.unsubscribe(&ch).await.is_ok() {
                                        ok_ch.push(ch);
                                    }
                                }
                                if !ok_ch.is_empty() {
                                    let ack = json!({ "type": "unsubscribed", "pattern": false, "channels": ok_ch }).to_string();
                                    if socket.send(Message::Text(ack.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            PubSubClientFrame::Punsubscribe { channels } => {
                                let mut ok_ch = Vec::new();
                                for pat in channels.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                                    if ps_sink.punsubscribe(&pat).await.is_ok() {
                                        ok_ch.push(pat);
                                    }
                                }
                                if !ok_ch.is_empty() {
                                    let ack = json!({ "type": "unsubscribed", "pattern": true, "channels": ok_ch }).to_string();
                                    if socket.send(Message::Text(ack.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            maybe_msg = ps_stream.next() => {
                let Some(msg) = maybe_msg else {
                    let err_msg = json!({ "type": "error", "message": "Redis Pub/Sub 连接已断开" }).to_string();
                    let _ = socket.send(Message::Text(err_msg.into())).await;
                    break;
                };
                let channel = msg.get_channel_name().to_owned();
                let pattern = msg.get_pattern::<Option<String>>().ok().flatten();
                let payload = String::from_utf8_lossy(msg.get_payload_bytes()).into_owned();
                let ts = chrono::Utc::now().timestamp_millis();
                let frame = json!({
                    "type": "message",
                    "channel": channel,
                    "pattern": pattern,
                    "payload": payload,
                    "timestamp": ts,
                })
                .to_string();
                if socket.send(Message::Text(frame.into())).await.is_err() {
                    break;
                }
            }
        }
    }
}

// ── Docker Engine Routes ───────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DockerActionBody {
    action: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DockerLogsQuery {
    #[serde(default)]
    tail: Option<usize>,
}

async fn docker_info<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<DockerSystemInfo>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let res = ssh::exec_command(&sess, "docker info --format '{{json .}}'", 10).await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker info 失败: {}",
                res.stderr.trim()
            )));
        }
        let v: Value = serde_json::from_str(res.stdout.trim())
            .map_err(|e| OpsError::DriverQuery(format!("解析 SSH Docker info JSON 失败: {e}")))?;
        return Ok(Json(DockerSystemInfo {
            version: v["ServerVersion"].as_str().unwrap_or("").to_owned(),
            api_version: String::new(),
            os: v["OperatingSystem"].as_str().unwrap_or("").to_owned(),
            arch: v["Architecture"].as_str().unwrap_or("").to_owned(),
            kernel_version: v["KernelVersion"].as_str().unwrap_or("").to_owned(),
            containers: v["Containers"].as_i64().unwrap_or(0),
            containers_running: v["ContainersRunning"].as_i64().unwrap_or(0),
            containers_paused: v["ContainersPaused"].as_i64().unwrap_or(0),
            containers_stopped: v["ContainersStopped"].as_i64().unwrap_or(0),
            images: v["Images"].as_i64().unwrap_or(0),
            mem_total: v["MemTotal"].as_i64().unwrap_or(0),
            ncpu: v["NCPU"].as_i64().unwrap_or(0),
            server_name: v["Name"].as_str().unwrap_or("docker").to_owned(),
        }));
    }
    let info = docker::get_info(&dialed.endpoint).await?;
    Ok(Json(info))
}

async fn docker_containers<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<DockerContainerSummary>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let res = ssh::exec_command(
            &sess,
            "docker ps -a --no-trunc --format '{{json .}}'",
            10,
        )
        .await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker ps 失败: {}",
                res.stderr.trim()
            )));
        }
        let mut out = Vec::new();
        for line in res.stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                let cid = v["ID"].as_str().unwrap_or("").to_owned();
                let short_id: String = cid.chars().take(12).collect();
                let names = v["Names"]
                    .as_str()
                    .unwrap_or("")
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                out.push(DockerContainerSummary {
                    id: cid,
                    short_id,
                    names,
                    image: v["Image"].as_str().unwrap_or("").to_owned(),
                    state: v["State"].as_str().unwrap_or("unknown").to_owned(),
                    status: v["Status"].as_str().unwrap_or("").to_owned(),
                    created: 0,
                    ports: Vec::new(),
                });
            }
        }
        return Ok(Json(out));
    }
    let list = docker::list_containers(&dialed.endpoint).await?;
    Ok(Json(list))
}

async fn docker_container_action<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, cid)): Path<(String, String)>,
    Json(input): Json<DockerActionBody>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let action = input.action.trim().to_ascii_lowercase();
    let policy_cmd = format!("{action} {cid}");
    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "docker")
        .await?;
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_docker_command(&policy_cmd, &rules, PolicyEvalOptions::default())
    {
        return Err(OpsError::Forbidden(reason));
    }

    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let sub = match action.as_str() {
            "start" => "start",
            "stop" => "stop",
            "restart" => "restart",
            "pause" => "pause",
            "unpause" => "unpause",
            "remove" | "rm" => "rm -f",
            other => return Err(OpsError::Validation(format!("不支持的容器操作 `{other}`"))),
        };
        let safe_cid = cid.replace('\'', "'\\''");
        let res = ssh::exec_command(&sess, &format!("docker {sub} '{safe_cid}'"), 30).await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker `{action}` 失败: {}",
                res.stderr.trim()
            )));
        }
    } else {
        docker::container_action(&dialed.endpoint, &cid, &action).await?;
    }

    let audit = json!({
        "source": "web",
        "driver": "docker",
        "assetName": asset.name,
        "containerId": cid,
        "action": action,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.docker.action", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "containerId": cid, "action": action })))
}

async fn docker_container_logs<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, cid)): Path<(String, String)>,
    Query(query): Query<DockerLogsQuery>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let tail = query.tail.unwrap_or(200).clamp(10, 2000);
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let logs = if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let safe_cid = cid.replace('\'', "'\\''");
        let res = ssh::exec_command(
            &sess,
            &format!("docker logs --timestamps --tail {tail} '{safe_cid}' 2>&1"),
            15,
        )
        .await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker logs 失败: {}",
                res.stderr.trim()
            )));
        }
        res.stdout
    } else {
        docker::container_logs(&dialed.endpoint, &cid, tail).await?
    };
    Ok(Json(json!({ "containerId": cid, "tail": tail, "logs": logs })))
}

async fn docker_container_stats<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, cid)): Path<(String, String)>,
) -> OpsResult<Json<DockerContainerStats>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if dialed.ssh_asset_id.is_some() {
        return Err(OpsError::Validation(
            "SSH 代理模式暂请使用 `linkctl exec <asset> --type docker -- stats --no-stream`"
                .to_owned(),
        ));
    }
    let stats = docker::container_stats(&dialed.endpoint, &cid).await?;
    Ok(Json(stats))
}

async fn docker_container_inspect<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, cid)): Path<(String, String)>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let safe_cid = cid.replace('\'', "'\\''");
        let res = ssh::exec_command(&sess, &format!("docker inspect '{safe_cid}'"), 10).await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker inspect 失败: {}",
                res.stderr.trim()
            )));
        }
        let v: Value = serde_json::from_str(res.stdout.trim())
            .map_err(|e| OpsError::DriverQuery(format!("解析 inspect JSON 失败: {e}")))?;
        return Ok(Json(v));
    }
    let val = docker::container_inspect(&dialed.endpoint, &cid).await?;
    Ok(Json(val))
}

async fn docker_images<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<DockerImageSummary>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let res = ssh::exec_command(&sess, "docker images --no-trunc --format '{{json .}}'", 10)
            .await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker images 失败: {}",
                res.stderr.trim()
            )));
        }
        let mut out = Vec::new();
        for line in res.stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                let repo = v["Repository"].as_str().unwrap_or("");
                let tag = v["Tag"].as_str().unwrap_or("");
                out.push(DockerImageSummary {
                    id: v["ID"].as_str().unwrap_or("").to_owned(),
                    repo_tags: vec![format!("{repo}:{tag}")],
                    size: 0,
                    created: 0,
                });
            }
        }
        return Ok(Json(out));
    }
    let imgs = docker::list_images(&dialed.endpoint).await?;
    Ok(Json(imgs))
}

async fn docker_remove_image<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, img)): Path<(String, String)>,
) -> OpsResult<StatusCode> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let dialed = st
        .drivers
        .dial_docker_endpoint(st.backend.as_ref(), &token, &asset, None)
        .await?;
    if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
        let ssh_asset = st.backend.resolve_asset(&token, ssh_id).await?;
        let sess = st
            .drivers
            .ssh_session_cached(st.backend.as_ref(), &token, &ssh_asset)
            .await?;
        let safe_img = img.replace('\'', "'\\''");
        let res = ssh::exec_command(&sess, &format!("docker rmi -f '{safe_img}'"), 20).await?;
        if res.exit_code != 0 {
            return Err(OpsError::DriverQuery(format!(
                "SSH Docker rmi 失败: {}",
                res.stderr.trim()
            )));
        }
    } else {
        docker::remove_image(&dialed.endpoint, &img).await?;
    }
    let audit = json!({
        "source": "web",
        "driver": "docker",
        "assetName": asset.name,
        "imageId": img,
        "action": "remove_image",
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.docker.remove_image", Some(&asset.id), &audit)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

// ── S3 Object Storage Routes ───────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct S3ListObjectsQuery {
    #[serde(default)]
    bucket: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    delimiter: Option<String>,
    #[serde(default)]
    continuation_token: Option<String>,
    #[serde(default)]
    max_keys: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct S3ObjectQuery {
    #[serde(default)]
    bucket: Option<String>,
    key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct S3PresignInput {
    #[serde(default)]
    bucket: Option<String>,
    key: String,
    #[serde(default)]
    expires_secs: Option<u64>,
}

fn resolve_s3_bucket(req_bucket: Option<&str>, default_bucket: Option<&str>) -> OpsResult<String> {
    req_bucket
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default_bucket.map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_owned)
        .ok_or_else(|| OpsError::Validation("缺少 bucket 参数（或在连接设置中配置默认 Bucket）".to_owned()))
}

async fn s3_list_buckets<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<S3BucketSummary>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let (buckets, _) =
        s3::list_buckets(&st.drivers, st.backend.as_ref(), &token, &asset, &cfg).await?;
    Ok(Json(buckets))
}

async fn s3_list_objects<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<S3ListObjectsQuery>,
) -> OpsResult<Json<S3ListObjectsResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let bucket = resolve_s3_bucket(query.bucket.as_deref(), cfg.default_bucket.as_deref())?;
    let prefix = query.prefix.unwrap_or_default();
    let delimiter = query.delimiter.unwrap_or_else(|| "/".to_owned());
    let page = s3::list_objects(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &bucket,
        &prefix,
        &delimiter,
        query.max_keys,
        query.continuation_token.as_deref(),
    )
    .await?;
    Ok(Json(page))
}

async fn s3_download_object<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<S3ObjectQuery>,
) -> OpsResult<Response> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let bucket = resolve_s3_bucket(query.bucket.as_deref(), cfg.default_bucket.as_deref())?;
    let key = query.key.trim_start_matches('/');
    if key.is_empty() {
        return Err(OpsError::Validation("对象 key 不能为空".to_owned()));
    }

    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "s3")
        .await?;
    let policy_cmd = format!("cat {bucket}/{key}");
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_s3_command(&policy_cmd, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": "s3",
            "assetName": asset.name,
            "bucket": bucket,
            "key": key,
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    let (obj, _) =
        s3::get_object(&st.drivers, st.backend.as_ref(), &token, &asset, &cfg, &bucket, key)
            .await?;
    let base_name = obj.key.rsplit('/').next().unwrap_or("object");
    let safe_name = base_name.replace(['"', '\r', '\n', '\\'], "_");

    let mut resp_headers = HeaderMap::new();
    let ct_val = HeaderValue::from_str(&obj.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    resp_headers.insert(header::CONTENT_TYPE, ct_val);
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        resp_headers.insert(header::CONTENT_DISPOSITION, disp);
    }
    if let Some(etag) = obj.etag.as_deref()
        && let Ok(hv) = HeaderValue::from_str(etag)
    {
        resp_headers.insert(header::ETAG, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&obj.size.to_string()) {
        resp_headers.insert("x-object-size", hv);
    }

    Ok((StatusCode::OK, resp_headers, obj.bytes).into_response())
}

async fn s3_upload_object<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<S3ObjectQuery>,
    body: Bytes,
) -> OpsResult<Json<S3PutResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let bucket = resolve_s3_bucket(query.bucket.as_deref(), cfg.default_bucket.as_deref())?;
    let key = query.key.trim_start_matches('/');
    if key.is_empty() {
        return Err(OpsError::Validation("对象 key 不能为空".to_owned()));
    }

    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "s3")
        .await?;
    let policy_cmd = format!("put {bucket}/{key}");
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_s3_command(&policy_cmd, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": "s3",
            "assetName": asset.name,
            "bucket": bucket,
            "key": key,
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let (res, _) = s3::put_object(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &bucket,
        key,
        body.to_vec(),
        content_type.as_deref(),
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "s3",
        "assetName": asset.name,
        "op": "put_object",
        "bucket": res.bucket,
        "key": res.key,
        "size": res.size,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.s3.put", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn s3_delete_object<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<S3ObjectQuery>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let bucket = resolve_s3_bucket(query.bucket.as_deref(), cfg.default_bucket.as_deref())?;
    let key = query.key.trim_start_matches('/');
    if key.is_empty() {
        return Err(OpsError::Validation("对象 key 不能为空".to_owned()));
    }

    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "s3")
        .await?;
    let policy_cmd = format!("rm {bucket}/{key}");
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_s3_command(&policy_cmd, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": "s3",
            "assetName": asset.name,
            "bucket": bucket,
            "key": key,
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    s3::delete_object(&st.drivers, st.backend.as_ref(), &token, &asset, &cfg, &bucket, key).await?;

    let audit = json!({
        "source": "web",
        "driver": "s3",
        "assetName": asset.name,
        "op": "delete_object",
        "bucket": bucket,
        "key": key,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.s3.delete", Some(&asset.id), &audit)
        .await;
    Ok(Json(json!({ "ok": true, "bucket": bucket, "key": key })))
}

async fn s3_presign_object<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<S3PresignInput>,
) -> OpsResult<Json<S3PresignResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), &token, &asset, None)
        .await?;
    let bucket = resolve_s3_bucket(input.bucket.as_deref(), cfg.default_bucket.as_deref())?;
    let key = input.key.trim_start_matches('/');
    if key.is_empty() {
        return Err(OpsError::Validation("对象 key 不能为空".to_owned()));
    }

    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "s3")
        .await?;
    let policy_cmd = format!("presign {bucket}/{key}");
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_s3_command(&policy_cmd, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": "s3",
            "assetName": asset.name,
            "bucket": bucket,
            "key": key,
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }

    let res = s3::presign_get_url(&cfg, &bucket, key, input.expires_secs)?;

    let audit = json!({
        "source": "web",
        "driver": "s3",
        "assetName": asset.name,
        "op": "presign",
        "bucket": res.bucket,
        "key": res.key,
        "expiresSecs": res.expires_secs,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.s3.presign", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

// ── Elasticsearch / OpenSearch Routes ──────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsCreateIndexInput {
    index: String,
    #[serde(default)]
    settings: Option<Value>,
    #[serde(default)]
    mappings: Option<Value>,
    #[serde(default)]
    aliases: Option<Value>,
    #[serde(default)]
    body: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsIndexActionInput {
    action: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsShardsQuery {
    #[serde(default)]
    index: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsSearchInput {
    #[serde(default)]
    index: Option<String>,
    #[serde(default)]
    body: Value,
    #[serde(default)]
    explain: bool,
    #[serde(default)]
    profile: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsDocQuery {
    index: String,
    id: String,
    #[serde(default)]
    refresh: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsIndexDocInput {
    index: String,
    #[serde(default)]
    id: Option<String>,
    source: Value,
    #[serde(default)]
    refresh: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsUpdateDocInput {
    index: String,
    id: String,
    body: Value,
    #[serde(default)]
    refresh: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsAnalyzeInput {
    #[serde(default)]
    index: Option<String>,
    #[serde(default)]
    analyzer: Option<String>,
    #[serde(default)]
    field: Option<String>,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsCatQuery {
    #[serde(default)]
    query: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EsRawRequestInput {
    method: String,
    path: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

async fn enforce_es_web_policy<B: OpsBackend>(
    st: &Arc<OpsState<B>>,
    token: &str,
    asset: &crate::backend::ResolvedOpsAsset,
    cfg: &elasticsearch::EsEndpointConfig,
    method: &str,
    path: &str,
) -> OpsResult<()> {
    let path_only = path.split('?').next().unwrap_or(path);
    let is_ro = policy::is_es_readonly_method_path(method, path_only);
    if !is_ro && cfg.read_only {
        let msg = "当前 Elasticsearch 资产已开启只读保护模式，禁止执行写入或变更操作".to_owned();
        let detail = json!({
            "source": "web",
            "driver": "elasticsearch",
            "assetName": asset.name,
            "method": method,
            "path": path_only,
            "decision": "deny",
            "reason": msg,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(msg));
    }

    let rules = st
        .backend
        .list_effective_policy_rules(token, asset, "elasticsearch")
        .await?;
    let policy_cmd = format!("{} {path_only}", method.trim().to_ascii_uppercase());
    if let PolicyDecision::Deny { reason, .. } =
        policy::evaluate_es_command(&policy_cmd, &rules, PolicyEvalOptions::default())
    {
        let detail = json!({
            "source": "web",
            "driver": "elasticsearch",
            "assetName": asset.name,
            "method": method,
            "path": path_only,
            "decision": "deny",
            "reason": reason,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(token, "ops.exec.denied", Some(&asset.id), &detail)
            .await;
        return Err(OpsError::Forbidden(reason));
    }
    Ok(())
}

async fn es_overview<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<EsClusterOverview>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let overview = elasticsearch::get_cluster_overview(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
    )
    .await?;
    Ok(Json(overview))
}

async fn es_nodes<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<EsNodeSummary>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let nodes =
        elasticsearch::list_nodes(&st.drivers, st.backend.as_ref(), &token, &asset, &cfg).await?;
    Ok(Json(nodes))
}

async fn es_list_indices<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<EsIndexSummary>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let indices =
        elasticsearch::list_indices(&st.drivers, st.backend.as_ref(), &token, &asset, &cfg)
            .await?;
    Ok(Json(indices))
}

async fn es_create_index<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<EsCreateIndexInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&input.index)?.to_owned();
    enforce_es_web_policy(&st, &token, &asset, &cfg, "PUT", &format!("/{clean_idx}")).await?;

    let body = if let Some(b) = input.body {
        Some(b)
    } else {
        let mut obj = serde_json::Map::new();
        if let Some(s) = input.settings {
            obj.insert("settings".to_owned(), s);
        }
        if let Some(m) = input.mappings {
            obj.insert("mappings".to_owned(), m);
        }
        if let Some(a) = input.aliases {
            obj.insert("aliases".to_owned(), a);
        }
        if obj.is_empty() {
            None
        } else {
            Some(Value::Object(obj))
        }
    };

    let res = elasticsearch::create_index(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        body,
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "create_index",
        "index": clean_idx,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.index.create", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_get_index_detail<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, String)>,
) -> OpsResult<Json<EsIndexDetail>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let detail = elasticsearch::get_index_detail(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &index,
    )
    .await?;
    Ok(Json(detail))
}

async fn es_delete_index<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, String)>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&index)?.to_owned();
    enforce_es_web_policy(&st, &token, &asset, &cfg, "DELETE", &format!("/{clean_idx}")).await?;

    let res = elasticsearch::delete_index(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "delete_index",
        "index": clean_idx,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.index.delete", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_index_action<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, String)>,
    Json(input): Json<EsIndexActionInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&index)?.to_owned();
    let act = input.action.trim().to_ascii_lowercase();
    enforce_es_web_policy(
        &st,
        &token,
        &asset,
        &cfg,
        "POST",
        &format!("/{clean_idx}/_{act}"),
    )
    .await?;

    let res = elasticsearch::index_action(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        &act,
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": format!("index_{act}"),
        "index": clean_idx,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.index.action", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_update_settings<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&index)?.to_owned();
    enforce_es_web_policy(
        &st,
        &token,
        &asset,
        &cfg,
        "PUT",
        &format!("/{clean_idx}/_settings"),
    )
    .await?;

    let res = elasticsearch::update_index_settings(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        body,
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "update_settings",
        "index": clean_idx,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.index.settings", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_update_mapping<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&index)?.to_owned();
    enforce_es_web_policy(
        &st,
        &token,
        &asset,
        &cfg,
        "PUT",
        &format!("/{clean_idx}/_mapping"),
    )
    .await?;

    let res = elasticsearch::update_index_mapping(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        body,
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "update_mapping",
        "index": clean_idx,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.index.mapping", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_manage_aliases<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    enforce_es_web_policy(&st, &token, &asset, &cfg, "POST", "/_aliases").await?;

    let res = elasticsearch::manage_aliases(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        body,
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "manage_aliases",
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.aliases", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_list_shards<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<EsShardsQuery>,
) -> OpsResult<Json<Vec<EsShardSummary>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let shards = elasticsearch::list_shards(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        query.index.as_deref(),
    )
    .await?;
    Ok(Json(shards))
}

async fn es_search<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<EsSearchInput>,
) -> OpsResult<Json<EsSearchResult>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let policy_path = match input.index.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(pat) => format!("/{pat}/_search"),
        None => "/_search".to_owned(),
    };
    enforce_es_web_policy(&st, &token, &asset, &cfg, "POST", &policy_path).await?;

    let body = if input.body.is_null() {
        json!({ "size": 20 })
    } else {
        input.body
    };
    let res = elasticsearch::search(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        input.index.as_deref(),
        body,
        input.explain,
        input.profile,
    )
    .await?;
    Ok(Json(res))
}

async fn es_get_doc<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<EsDocQuery>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&query.index)?;
    let clean_id = elasticsearch::validate_doc_id(&query.id)?;
    enforce_es_web_policy(
        &st,
        &token,
        &asset,
        &cfg,
        "GET",
        &format!("/{clean_idx}/_doc/{clean_id}"),
    )
    .await?;

    let doc = elasticsearch::get_doc(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        clean_idx,
        clean_id,
    )
    .await?;
    Ok(Json(doc))
}

async fn es_index_doc<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<EsIndexDocInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&input.index)?.to_owned();
    let (method, policy_path) = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(doc_id) => {
            let clean_id = elasticsearch::validate_doc_id(doc_id)?;
            ("PUT", format!("/{clean_idx}/_doc/{clean_id}"))
        }
        None => ("POST", format!("/{clean_idx}/_doc")),
    };
    enforce_es_web_policy(&st, &token, &asset, &cfg, method, &policy_path).await?;

    let res = elasticsearch::index_doc(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        input.id.as_deref(),
        input.source,
        input.refresh.as_deref(),
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "index_doc",
        "index": clean_idx,
        "docId": input.id,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.doc.index", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_update_doc<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<EsUpdateDocInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&input.index)?.to_owned();
    let clean_id = elasticsearch::validate_doc_id(&input.id)?.to_owned();
    enforce_es_web_policy(
        &st,
        &token,
        &asset,
        &cfg,
        "POST",
        &format!("/{clean_idx}/_update/{clean_id}"),
    )
    .await?;

    let res = elasticsearch::update_doc(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        &clean_id,
        input.body,
        input.refresh.as_deref(),
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "update_doc",
        "index": clean_idx,
        "docId": clean_id,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.doc.update", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_delete_doc<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<EsDocQuery>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let clean_idx = elasticsearch::validate_single_index(&query.index)?.to_owned();
    let clean_id = elasticsearch::validate_doc_id(&query.id)?.to_owned();
    enforce_es_web_policy(
        &st,
        &token,
        &asset,
        &cfg,
        "DELETE",
        &format!("/{clean_idx}/_doc/{clean_id}"),
    )
    .await?;

    let res = elasticsearch::delete_doc(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &clean_idx,
        &clean_id,
        query.refresh.as_deref(),
    )
    .await?;

    let audit = json!({
        "source": "web",
        "driver": "elasticsearch",
        "assetName": asset.name,
        "op": "delete_doc",
        "index": clean_idx,
        "docId": clean_id,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.es.doc.delete", Some(&asset.id), &audit)
        .await;
    Ok(Json(res))
}

async fn es_analyze<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<EsAnalyzeInput>,
) -> OpsResult<Json<Vec<EsAnalyzeToken>>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let mut body = json!({ "text": input.text });
    if let Some(f) = input.field.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body.as_object_mut()
            .expect("json object")
            .insert("field".to_owned(), Value::String(f.to_owned()));
    } else if let Some(a) = input
        .analyzer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body.as_object_mut()
            .expect("json object")
            .insert("analyzer".to_owned(), Value::String(a.to_owned()));
    }
    let tokens = elasticsearch::analyze(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        input.index.as_deref(),
        body,
    )
    .await?;
    Ok(Json(tokens))
}

async fn es_cat<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, endpoint)): Path<(String, String)>,
    Query(query): Query<EsCatQuery>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let val = elasticsearch::cat_query(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &endpoint,
        query.query.as_deref(),
    )
    .await?;
    Ok(Json(val))
}

async fn es_raw_request<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<EsRawRequestInput>,
) -> OpsResult<Json<EsRawResponse>> {
    let token = extract_token_pub(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
        st.backend.as_ref(),
        &token,
        &asset,
        None,
    )
    .await?;
    let method = input.method.trim().to_ascii_uppercase();
    let trimmed_path = input.path.trim();
    if !trimmed_path.starts_with('/') {
        return Err(OpsError::Validation(format!(
            "安全约束：Elasticsearch 请求路径必须以 `/` 开头（收到 `{trimmed_path}`）"
        )));
    }
    enforce_es_web_policy(&st, &token, &asset, &cfg, &method, trimmed_path).await?;

    let resp = elasticsearch::raw_request(
        &st.drivers,
        st.backend.as_ref(),
        &token,
        &asset,
        &cfg,
        &method,
        trimmed_path,
        input.body,
        input.timeout_secs,
    )
    .await?;

    let path_only = trimmed_path.split('?').next().unwrap_or(trimmed_path);
    if !policy::is_es_readonly_method_path(&method, path_only) {
        let audit = json!({
            "source": "web",
            "driver": "elasticsearch",
            "assetName": asset.name,
            "op": "raw_request",
            "method": resp.method,
            "path": path_only,
            "statusCode": resp.status_code,
            "durationMs": resp.elapsed_ms,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(&token, "ops.es.request", Some(&asset.id), &audit)
            .await;
    }

    Ok(Json(resp))
}
