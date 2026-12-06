use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{
        DefaultBodyLimit, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use futures_util::{SinkExt, StreamExt};
use russh::ChannelMsg;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    backend::OpsBackend,
    config::{
        AssetOpsConfigView, CustomConfigPatch, DockerConfigPatch, ElasticsearchConfigPatch,
        MysqlConfigPatch, OpsCredentialSecret, OpsCredentialView, PostgresConfigPatch,
        RedisConfigPatch, S3ConfigPatch, SaveOpsCredentialInput, SaveOpsSnippetInput,
        SqliteConfigPatch, SshConfigPatch, StoredOpsCredential, StoredOpsSnippet,
        UpdateOpsConfigInput, normalize_mfa_primary,
    },
    error::{OpsError, OpsResult},
    mysql::{
        self, MysqlQueryResult, MysqlRowCommitInput, MysqlSchemaDiffResult, MysqlSchemaOverview,
        MysqlTableDdl,
    },
    registry::{DriverTestResult, OpsDriverRegistry, SshTunnelSummary, default_config_view},
    ssh::{
        self, InteractiveChallengeResponder, SftpDirListing, SftpFileContent, SshExecResult,
        SshHostTelemetry,
    },
    ssh_ops::{
        self, DeployKeyResult, GeneratedSshKeypair, SshDockerListResult, SshLiveMetrics,
        SshProcessDetail, SshSystemdListResult,
    },
    totp,
};

pub struct OpsState<B: OpsBackend> {
    pub backend: Arc<B>,
    pub drivers: Arc<OpsDriverRegistry>,
    pub approvals: Arc<crate::approval::ApprovalCoordinator>,
}

impl<B: OpsBackend> OpsState<B> {
    pub fn new(backend: Arc<B>) -> Arc<Self> {
        Arc::new(Self {
            backend,
            drivers: Arc::new(OpsDriverRegistry::new()),
            approvals: Arc::new(crate::approval::ApprovalCoordinator::new()),
        })
    }
}

pub fn build_ops_router<B: OpsBackend>(state: Arc<OpsState<B>>) -> Router {
    Router::new()
        .route(
            "/api/v1/ops/assets/{id}/config",
            get(get_asset_config::<B>).put(update_asset_config::<B>),
        )
        .route(
            "/api/v1/ops/assets/{id}/config/reveal",
            post(reveal_asset_config_secrets::<B>),
        )
        .route("/api/v1/ops/assets/{id}/test", post(test_asset_ops::<B>))
        .route("/api/v1/ops/test-connection", post(test_preview_ops::<B>))
        // Reusable Unified Credentials (SSH / MySQL / RDP) & TOTP Preview
        .route(
            "/api/v1/ops/credentials",
            get(list_ops_credentials::<B>).post(create_ops_credential::<B>),
        )
        .route(
            "/api/v1/ops/credentials/{cred_id}",
            put(update_ops_credential::<B>).delete(delete_ops_credential::<B>),
        )
        .route(
            "/api/v1/ops/credentials/{cred_id}/reveal",
            post(reveal_ops_credential::<B>),
        )
        .route(
            "/api/v1/ops/credentials/{cred_id}/resolve-rdp",
            post(resolve_rdp_credential::<B>),
        )
        .route("/api/v1/ops/totp/preview", post(preview_totp::<B>))
        // Cloud-synced Parameterized Snippets
        .route(
            "/api/v1/ops/snippets",
            get(list_ops_snippets::<B>).post(create_ops_snippet::<B>),
        )
        .route(
            "/api/v1/ops/snippets/{snippet_id}",
            put(update_ops_snippet::<B>).delete(delete_ops_snippet::<B>),
        )
        // Global SSH Utilities (Keygen & Multi-Host Batch Exec)
        .route("/api/v1/ops/ssh/keygen", post(ssh_keygen::<B>))
        .route("/api/v1/ops/ssh/batch-exec", post(ssh_batch_exec::<B>))
        // SSH & SFTP
        .route("/api/v1/ops/ssh/{id}/telemetry", get(ssh_telemetry::<B>))
        .route("/api/v1/ops/ssh/{id}/metrics", get(ssh_metrics::<B>))
        .route("/api/v1/ops/ssh/{id}/processes", get(ssh_processes::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/processes/kill",
            post(ssh_kill_process::<B>),
        )
        .route("/api/v1/ops/ssh/{id}/services", get(ssh_services::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/services/action",
            post(ssh_service_action::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/docker/containers",
            get(ssh_docker_containers::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/docker/action",
            post(ssh_docker_action::<B>),
        )
        .route("/api/v1/ops/ssh/{id}/deploy-key", post(ssh_deploy_key::<B>))
        .route("/api/v1/ops/ssh/{id}/exec", post(ssh_exec::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/list", get(sftp_list::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/read", get(sftp_read::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/write", post(sftp_write::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/sftp/upload",
            post(sftp_upload::<B>).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/ops/ssh/{id}/sftp/download",
            get(sftp_download::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/sftp/archive",
            post(sftp_archive::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/sftp/extract",
            post(sftp_extract::<B>),
        )
        .route("/api/v1/ops/ssh/{id}/sftp/mkdir", post(sftp_mkdir::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/rename", post(sftp_rename::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/chmod", post(sftp_chmod::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/sftp/entry",
            delete(sftp_delete::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/tunnels",
            get(ssh_list_tunnels::<B>).post(ssh_create_tunnel::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/tunnels/{tunnel_id}",
            delete(ssh_stop_tunnel::<B>),
        )
        .route("/ws/v1/ops/ssh/{id}/pty", get(ws_ssh_pty::<B>))
        // MySQL
        .route(
            "/api/v1/ops/mysql/{id}/databases",
            get(mysql_databases::<B>),
        )
        .route("/api/v1/ops/mysql/{id}/schema", get(mysql_schema::<B>))
        .route("/api/v1/ops/mysql/{id}/ddl", get(mysql_ddl::<B>))
        .route("/api/v1/ops/mysql/{id}/query", post(mysql_query::<B>))
        .route(
            "/api/v1/ops/mysql/{id}/rows/commit",
            post(mysql_commit_rows::<B>),
        )
        .route(
            "/api/v1/ops/mysql/schema-diff",
            post(mysql_schema_diff::<B>),
        )
        .with_state(state.clone())
        .merge(crate::driver_routes::build_driver_ops_router(state.clone()))
        .merge(crate::unified::build_unified_ops_router(state))
}

/// Builds ONLY the data-plane Ops routes that dial target services (SSH/SFTP/PTY,
/// MySQL/PostgreSQL/SQLite, Redis, Docker, S3, HTTP/custom `exec`/`batch`, and connectivity `test`).
///
/// Mounted locally inside desktop/node `moralink-node` (`local-ops` feature) so assets without a
/// proxy Connector dial directly from the local machine's network stack (zero bounce through the
/// control server), while assets with a Connector open a direct P2P PeerLink tunnel to that peer.
/// Pure control-plane CRUD (configs, credentials, snippets, policies, approvals, grants, settings)
/// remains proxied to the central control server as the single source of truth.
pub fn build_local_data_ops_router<B: OpsBackend>(state: Arc<OpsState<B>>) -> Router {
    Router::new()
        .route("/api/v1/ops/assets/{id}/test", post(test_asset_ops::<B>))
        .route("/api/v1/ops/test-connection", post(test_preview_ops::<B>))
        .route("/api/v1/ops/ssh/batch-exec", post(ssh_batch_exec::<B>))
        // SSH & SFTP
        .route("/api/v1/ops/ssh/{id}/telemetry", get(ssh_telemetry::<B>))
        .route("/api/v1/ops/ssh/{id}/metrics", get(ssh_metrics::<B>))
        .route("/api/v1/ops/ssh/{id}/processes", get(ssh_processes::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/processes/kill",
            post(ssh_kill_process::<B>),
        )
        .route("/api/v1/ops/ssh/{id}/services", get(ssh_services::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/services/action",
            post(ssh_service_action::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/docker/containers",
            get(ssh_docker_containers::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/docker/action",
            post(ssh_docker_action::<B>),
        )
        .route("/api/v1/ops/ssh/{id}/deploy-key", post(ssh_deploy_key::<B>))
        .route("/api/v1/ops/ssh/{id}/exec", post(ssh_exec::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/list", get(sftp_list::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/read", get(sftp_read::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/write", post(sftp_write::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/sftp/upload",
            post(sftp_upload::<B>).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/ops/ssh/{id}/sftp/download",
            get(sftp_download::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/sftp/archive",
            post(sftp_archive::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/sftp/extract",
            post(sftp_extract::<B>),
        )
        .route("/api/v1/ops/ssh/{id}/sftp/mkdir", post(sftp_mkdir::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/rename", post(sftp_rename::<B>))
        .route("/api/v1/ops/ssh/{id}/sftp/chmod", post(sftp_chmod::<B>))
        .route(
            "/api/v1/ops/ssh/{id}/sftp/entry",
            delete(sftp_delete::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/tunnels",
            get(ssh_list_tunnels::<B>).post(ssh_create_tunnel::<B>),
        )
        .route(
            "/api/v1/ops/ssh/{id}/tunnels/{tunnel_id}",
            delete(ssh_stop_tunnel::<B>),
        )
        .route("/ws/v1/ops/ssh/{id}/pty", get(ws_ssh_pty::<B>))
        // MySQL
        .route(
            "/api/v1/ops/mysql/{id}/databases",
            get(mysql_databases::<B>),
        )
        .route("/api/v1/ops/mysql/{id}/schema", get(mysql_schema::<B>))
        .route("/api/v1/ops/mysql/{id}/ddl", get(mysql_ddl::<B>))
        .route("/api/v1/ops/mysql/{id}/query", post(mysql_query::<B>))
        .route(
            "/api/v1/ops/mysql/{id}/rows/commit",
            post(mysql_commit_rows::<B>),
        )
        .route(
            "/api/v1/ops/mysql/schema-diff",
            post(mysql_schema_diff::<B>),
        )
        .with_state(state.clone())
        .merge(crate::driver_routes::build_local_driver_ops_router(
            state.clone(),
        ))
        .merge(crate::unified::build_local_unified_ops_router(state))
}

pub(crate) fn extract_token_pub(
    headers: &HeaderMap,
    query: Option<&HashMap<String, String>>,
) -> OpsResult<String> {
    extract_token(headers, query)
}

/// Returns true if the request carries AI or CLI caller markers (`X-MoraLink-AI: 1`,
/// `X-MoraLink-Client: cli|ai`, or `body_ai == true`).
/// Used to enforce §3.3 fail-closed invariants that restrict sensitive approval actions to human Console UI.
pub(crate) fn is_ai_or_cli_caller(headers: &HeaderMap, body_ai: bool) -> bool {
    if body_ai {
        return true;
    }
    if headers
        .get("x-moralink-ai")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    headers
        .get("x-moralink-client")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("cli") || v.eq_ignore_ascii_case("ai"))
}

pub(crate) fn has_ai_header(headers: &HeaderMap) -> bool {
    headers
        .get("x-moralink-ai")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        || headers
            .get("x-moralink-client")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|v| v.eq_ignore_ascii_case("ai"))
}

fn extract_token(headers: &HeaderMap, query: Option<&HashMap<String, String>>) -> OpsResult<String> {
    if let Some(q) = query
        && let Some(t) = q.get("token").map(String::as_str).map(str::trim)
        && !t.is_empty()
    {
        return Ok(t.to_owned());
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| OpsError::Unauthorized("缺少访问码鉴权凭据".to_owned()))
}

// ── Config & Test ──────────────────────────────────────────────────────────

async fn get_asset_config<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<AssetOpsConfigView>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    Ok(Json(default_config_view(&asset)))
}

async fn update_asset_config<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(patch): Json<UpdateOpsConfigInput>,
) -> OpsResult<Json<AssetOpsConfigView>> {
    let token = extract_token(&headers, None)?;
    // Hard security invariant (§3.3): `approval_mode` and `model_reviewer` can ONLY be modified
    // by humans from the Console Web/Desktop UI, never by CLI or AI callers.
    let modifies_approval_settings = patch.approval_mode.is_some()
        || patch.model_reviewer.is_some()
        || patch.clear_model_reviewer_api_key;
    if modifies_approval_settings && is_ai_or_cli_caller(&headers, patch.ai) {
        return Err(OpsError::Forbidden(
            "安全限制：审批模式 (approvalMode) 与模型审核配置 (modelReviewer) 仅允许人类在主控台 UI 修改，禁止通过 CLI 或 AI 变更".to_owned(),
        ));
    }

    let mut asset = st.backend.resolve_asset(&token, &id).await?;
    let merged = asset.config.merge_patch(patch);
    if let Some(rev) = merged.model_reviewer.as_ref() {
        let ep = rev.endpoint.trim();
        if !ep.is_empty() && !ep.starts_with("http://") && !ep.starts_with("https://") {
            return Err(OpsError::Validation(
                "模型审核器 endpoint 必须以 http:// 或 https:// 开头".to_owned(),
            ));
        }
    }
    if let Some(totp_s) = merged
        .ssh
        .as_ref()
        .and_then(|s| s.totp_secret.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        totp::parse_totp_secret(totp_s)?;
    }
    let saved = st.backend.save_asset_config(&token, &id, merged).await?;
    st.drivers.invalidate_asset_drivers(&id).await;
    asset.config = saved;
    Ok(Json(default_config_view(&asset)))
}

// ── Reusable Credentials & TOTP Preview ────────────────────────────────────

async fn list_ops_credentials<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<OpsCredentialView>>> {
    let token = extract_token(&headers, None)?;
    let list = st.backend.list_credentials(&token).await?;
    Ok(Json(list.into_iter().map(|c| c.to_view()).collect()))
}

async fn create_ops_credential<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<SaveOpsCredentialInput>,
) -> OpsResult<Json<OpsCredentialView>> {
    let token = extract_token(&headers, None)?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OpsError::Validation("凭据名称不能为空".to_owned()))?
        .to_owned();
    let now = chrono::Utc::now().timestamp();
    let base = StoredOpsCredential {
        id: format!("cred_{}", uuid::Uuid::now_v7().simple()),
        name,
        auth_kind: "password".to_owned(),
        username: String::new(),
        secret: OpsCredentialSecret {
            mfa_primary_auth: normalize_mfa_primary("password").to_owned(),
            ..Default::default()
        },
        note: String::new(),
        created_at: now,
        updated_at: now,
    };
    let merged = base.apply_input(input, now);
    validate_credential_secrets(&merged)?;
    let saved = st.backend.save_credential(&token, merged).await?;
    Ok(Json(saved.to_view()))
}

async fn update_ops_credential<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(cred_id): Path<String>,
    Json(input): Json<SaveOpsCredentialInput>,
) -> OpsResult<Json<OpsCredentialView>> {
    let token = extract_token(&headers, None)?;
    let existing = st.backend.get_credential(&token, &cred_id).await?;
    let now = chrono::Utc::now().timestamp();
    let updated = existing.apply_input(input, now);
    validate_credential_secrets(&updated)?;
    let saved = st.backend.save_credential(&token, updated).await?;
    st.drivers.invalidate_all_drivers().await;
    Ok(Json(saved.to_view()))
}

async fn delete_ops_credential<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(cred_id): Path<String>,
) -> OpsResult<Json<serde_json::Value>> {
    let token = extract_token(&headers, None)?;
    let deleted = st.backend.delete_credential(&token, &cred_id).await?;
    if !deleted {
        return Err(OpsError::NotFound("未找到目标凭据".to_owned()));
    }
    st.drivers.invalidate_all_drivers().await;
    Ok(Json(json!({ "ok": true, "id": cred_id })))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ResolvedRdpCredential {
    id: String,
    name: String,
    username: String,
    password: Option<String>,
    domain: String,
}

async fn resolve_rdp_credential<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(cred_id): Path<String>,
) -> OpsResult<Json<ResolvedRdpCredential>> {
    let token = extract_token(&headers, None)?;
    let cred = st.backend.get_credential(&token, &cred_id).await?;
    Ok(Json(ResolvedRdpCredential {
        id: cred.id,
        name: cred.name,
        username: cred.username,
        password: cred.secret.password.filter(|s| !s.is_empty()),
        domain: cred.secret.domain.unwrap_or_default(),
    }))
}

fn non_empty_secret(opt: Option<&str>) -> Option<String> {
    opt.filter(|s| !s.is_empty()).map(str::to_owned)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RevealedOpsCredential {
    id: String,
    name: String,
    username: String,
    domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    passphrase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    private_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    totp_secret: Option<String>,
}

/// On-demand audited plaintext reveal for a stored reusable credential.
/// Guarded so AI / CLI callers can never retrieve stored plaintext.
async fn reveal_ops_credential<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(cred_id): Path<String>,
) -> OpsResult<impl IntoResponse> {
    let token = extract_token(&headers, None)?;
    if is_ai_or_cli_caller(&headers, false) {
        return Err(OpsError::Forbidden(
            "安全限制：凭据明文仅允许人类在主控台 UI 查看，禁止 CLI 或 AI 调用".to_owned(),
        ));
    }
    let cred = st.backend.get_credential(&token, &cred_id).await?;
    let detail = json!({
        "source": "web",
        "credentialId": cred.id,
        "credentialName": cred.name,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.credential.reveal", None, &detail)
        .await;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(RevealedOpsCredential {
            id: cred.id,
            name: cred.name,
            username: cred.username,
            domain: cred.secret.domain.unwrap_or_default(),
            password: non_empty_secret(cred.secret.password.as_deref()),
            passphrase: non_empty_secret(cred.secret.passphrase.as_deref()),
            private_key: non_empty_secret(cred.secret.private_key.as_deref()),
            totp_secret: non_empty_secret(cred.secret.totp_secret.as_deref()),
        }),
    ))
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct RevealedAssetConfigSecrets {
    asset_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_passphrase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_private_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_totp_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mysql_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    postgres_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    redis_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    s3_secret_access_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    s3_session_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    es_password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    es_api_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    es_bearer_token: Option<String>,
}

/// On-demand audited plaintext reveal for inline asset connection secrets.
/// Guarded so AI / CLI callers can never retrieve stored plaintext.
async fn reveal_asset_config_secrets<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<impl IntoResponse> {
    let token = extract_token(&headers, None)?;
    if is_ai_or_cli_caller(&headers, false) {
        return Err(OpsError::Forbidden(
            "安全限制：资产连接明文仅允许人类在主控台 UI 查看，禁止 CLI 或 AI 调用".to_owned(),
        ));
    }
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let cfg = &asset.config;
    let payload = RevealedAssetConfigSecrets {
        asset_id: asset.id.clone(),
        ssh_password: cfg
            .ssh
            .as_ref()
            .and_then(|c| non_empty_secret(c.password.as_deref())),
        ssh_passphrase: cfg
            .ssh
            .as_ref()
            .and_then(|c| non_empty_secret(c.passphrase.as_deref())),
        ssh_private_key: cfg
            .ssh
            .as_ref()
            .and_then(|c| non_empty_secret(c.private_key.as_deref())),
        ssh_totp_secret: cfg
            .ssh
            .as_ref()
            .and_then(|c| non_empty_secret(c.totp_secret.as_deref())),
        mysql_password: cfg
            .mysql
            .as_ref()
            .and_then(|c| non_empty_secret(c.password.as_deref())),
        postgres_password: cfg
            .postgres
            .as_ref()
            .and_then(|c| non_empty_secret(c.password.as_deref())),
        redis_password: cfg
            .redis
            .as_ref()
            .and_then(|c| non_empty_secret(c.password.as_deref())),
        s3_secret_access_key: cfg
            .s3
            .as_ref()
            .and_then(|c| non_empty_secret(c.secret_access_key.as_deref())),
        s3_session_token: cfg
            .s3
            .as_ref()
            .and_then(|c| non_empty_secret(c.session_token.as_deref())),
        es_password: cfg
            .elasticsearch
            .as_ref()
            .and_then(|c| non_empty_secret(c.password.as_deref())),
        es_api_key: cfg
            .elasticsearch
            .as_ref()
            .and_then(|c| non_empty_secret(c.api_key.as_deref())),
        es_bearer_token: cfg
            .elasticsearch
            .as_ref()
            .and_then(|c| non_empty_secret(c.bearer_token.as_deref())),
    };
    let detail = json!({
        "source": "web",
        "assetName": asset.name,
        "kind": format!("{:?}", asset.kind),
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.asset_config.reveal", Some(&asset.id), &detail)
        .await;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(payload)))
}

fn validate_credential_secrets(cred: &StoredOpsCredential) -> OpsResult<()> {
    if cred.name.trim().is_empty() {
        return Err(OpsError::Validation("凭据名称不能为空".to_owned()));
    }
    if let Some(totp_s) = cred
        .secret
        .totp_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        totp::parse_totp_secret(totp_s)?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TotpPreviewInput {
    #[serde(default)]
    totp_secret: Option<String>,
    #[serde(default)]
    asset_id: Option<String>,
    #[serde(default)]
    credential_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TotpPreviewResponse {
    code: String,
    remaining_seconds: u64,
    period: u64,
    digits: u32,
}

async fn preview_totp<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<TotpPreviewInput>,
) -> OpsResult<Json<TotpPreviewResponse>> {
    let token = extract_token(&headers, None)?;
    let raw_secret = if let Some(s) = input
        .totp_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        s.to_owned()
    } else if let Some(cid) = input
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let cred = st.backend.get_credential(&token, cid).await?;
        cred.secret
            .totp_secret
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| OpsError::Validation("该凭据尚未配置 TOTP 密钥".to_owned()))?
    } else if let Some(aid) = input
        .asset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let asset = st.backend.resolve_asset(&token, aid).await?;
        let ssh = asset.config.ssh.unwrap_or_default();
        if ssh.auth_kind == "credential"
            && let Some(cid) = ssh.credential_id.as_deref().filter(|s| !s.trim().is_empty())
        {
            let cred = st.backend.get_credential(&token, cid).await?;
            cred.secret
                .totp_secret
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| OpsError::Validation("所选凭据尚未配置 TOTP 密钥".to_owned()))?
        } else {
            ssh.totp_secret
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| OpsError::Validation("当前主机尚未配置 TOTP 密钥".to_owned()))?
        }
    } else {
        return Err(OpsError::Validation("请提供 TOTP 密钥、资产 ID 或凭据 ID".to_owned()));
    };

    let code = totp::generate_totp_now(&raw_secret)?;
    Ok(Json(TotpPreviewResponse {
        code: code.code,
        remaining_seconds: code.remaining_seconds,
        period: code.period,
        digits: code.digits,
    }))
}

fn deserialize_optional_connector<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestOpsInput {
    /// `"ssh"` | `"mysql"` | `"postgres"` | `"sqlite"` | `"redis"` | `"docker"` | `"s3"` | `"http"` | `<custom_slug>`
    kind: String,
    /// Optional unsaved proxy/Connector override (`Some(None)` / `Some(Some(""))` forces direct;
    /// `Some(Some("node_..."))` tests dialing via that Connector; `None` keeps the saved Connector).
    #[serde(default, deserialize_with = "deserialize_optional_connector")]
    connector_node_id: Option<Option<String>>,
    /// Optional target host/port used by stateless pre-save `POST /api/v1/ops/test-connection`.
    #[serde(default)]
    target_host: Option<String>,
    #[serde(default)]
    target_port: Option<u16>,
    #[serde(default)]
    ssh: Option<SshConfigPatch>,
    #[serde(default)]
    mysql: Option<MysqlConfigPatch>,
    #[serde(default)]
    postgres: Option<PostgresConfigPatch>,
    #[serde(default)]
    sqlite: Option<SqliteConfigPatch>,
    #[serde(default)]
    redis: Option<RedisConfigPatch>,
    #[serde(default)]
    docker: Option<DockerConfigPatch>,
    #[serde(default)]
    s3: Option<S3ConfigPatch>,
    #[serde(default)]
    elasticsearch: Option<ElasticsearchConfigPatch>,
    #[serde(default)]
    custom: Option<CustomConfigPatch>,
}

async fn test_asset_ops<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<TestOpsInput>,
) -> Response {
    let dial_origin = st.backend.dial_origin();
    let res: OpsResult<DriverTestResult> = async {
        let token = extract_token(&headers, None)?;
        let mut asset = st.backend.resolve_asset(&token, &id).await?;
        if let Some(conn_opt) = input.connector_node_id.clone() {
            let trimmed = conn_opt
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            asset.has_host_node = trimmed.is_some();
            asset.host_node_id = trimmed;
        }
        if let Some(h) = input
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            asset.target_host = Some(h.to_owned());
        }
        if let Some(p) = input.target_port.filter(|&p| p > 0) {
            asset.target_port = Some(p);
        }
        run_driver_test(&st, &token, &asset, input).await
    }
    .await;
    match res {
        Ok(mut r) => {
            if r.dial_origin.is_empty() {
                r.dial_origin = dial_origin.to_owned();
            }
            Json(r).into_response()
        }
        Err(err) => err.into_response_with_dial_origin(dial_origin),
    }
}

/// Stateless pre-save connection test (`POST /api/v1/ops/test-connection`) so users can verify
/// credentials & routing while adding a new asset BEFORE persisting it to the asset catalog.
async fn test_preview_ops<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<TestOpsInput>,
) -> Response {
    let dial_origin = st.backend.dial_origin();
    let res: OpsResult<DriverTestResult> = async {
        let token = extract_token(&headers, None)?;
        let _account_id = st.backend.resolve_account_id(&token).await?;
        let kind_norm = input.kind.trim().to_ascii_lowercase();
        let asset_kind = match kind_norm.as_str() {
            "ssh" => astmora_control_proto::AssetKind::Ssh,
            "mysql" => astmora_control_proto::AssetKind::Mysql,
            "postgres" | "postgresql" | "pg" => astmora_control_proto::AssetKind::Postgres,
            "sqlite" | "sqlite3" => astmora_control_proto::AssetKind::Sqlite,
            "redis" => astmora_control_proto::AssetKind::Redis,
            "docker" => astmora_control_proto::AssetKind::Docker,
            "s3" | "oss" | "cos" | "minio" | "r2" => astmora_control_proto::AssetKind::S3,
            "elasticsearch" | "es" | "opensearch" => astmora_control_proto::AssetKind::Elasticsearch,
            "http" => astmora_control_proto::AssetKind::Http,
            _ => astmora_control_proto::AssetKind::Custom,
        };
        let connector = input
            .connector_node_id
            .clone()
            .flatten()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let target_host = input
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let target_port = input.target_port.filter(|&p| p > 0);
        let asset = crate::backend::ResolvedOpsAsset {
            id: "ast_preview".to_owned(),
            name: target_host
                .clone()
                .unwrap_or_else(|| format!("preview-{kind_norm}")),
            alias: String::new(),
            kind: asset_kind,
            has_host_node: connector.is_some(),
            host_node_id: connector,
            online: true,
            virtual_ip: None,
            target_host,
            target_port,
            groups: Vec::new(),
            config: crate::config::AssetOpsConfig::default(),
        };
        run_driver_test(&st, &token, &asset, input).await
    }
    .await;
    match res {
        Ok(mut r) => {
            if r.dial_origin.is_empty() {
                r.dial_origin = dial_origin.to_owned();
            }
            Json(r).into_response()
        }
        Err(err) => err.into_response_with_dial_origin(dial_origin),
    }
}

async fn run_driver_test<B: OpsBackend>(
    st: &Arc<OpsState<B>>,
    token: &str,
    asset: &crate::backend::ResolvedOpsAsset,
    input: TestOpsInput,
) -> OpsResult<DriverTestResult> {
    match input.kind.trim().to_ascii_lowercase().as_str() {
        "ssh" => {
            let res = st
                .drivers
                .test_ssh(st.backend.as_ref(), token, asset, input.ssh)
                .await?;
            Ok(res)
        }
        "mysql" => {
            let res = st
                .drivers
                .test_mysql(st.backend.as_ref(), token, asset, input.mysql)
                .await?;
            Ok(res)
        }
        "postgres" | "postgresql" | "pg" => {
            let res = st
                .drivers
                .test_postgres(st.backend.as_ref(), token, asset, input.postgres)
                .await?;
            Ok(res)
        }
        "sqlite" | "sqlite3" => {
            let res = st
                .drivers
                .test_sqlite(st.backend.as_ref(), token, asset, input.sqlite)
                .await?;
            Ok(res)
        }
        "redis" => {
            let res = st
                .drivers
                .test_redis(st.backend.as_ref(), token, asset, input.redis)
                .await?;
            Ok(res)
        }
        "docker" => {
            let res = st
                .drivers
                .test_docker(st.backend.as_ref(), token, asset, input.docker)
                .await?;
            Ok(res)
        }
        "s3" | "oss" | "cos" | "minio" | "r2" => {
            let res = st
                .drivers
                .test_s3(st.backend.as_ref(), token, asset, input.s3)
                .await?;
            Ok(res)
        }
        "elasticsearch" | "es" | "opensearch" => {
            let res = st
                .drivers
                .test_elasticsearch(st.backend.as_ref(), token, asset, input.elasticsearch)
                .await?;
            Ok(res)
        }
        "http" | "custom" | "generic" => {
            let res = st
                .drivers
                .test_custom(st.backend.as_ref(), token, asset, input.custom)
                .await?;
            Ok(res)
        }
        other if crate::generic::validate_custom_type_slug(other).is_ok() => {
            let res = st
                .drivers
                .test_custom(st.backend.as_ref(), token, asset, input.custom)
                .await?;
            Ok(res)
        }
        other => Err(OpsError::Validation(format!(
            "暂不支持测试类型 `{other}`（支持 ssh / mysql / postgres / sqlite / redis / docker / s3 / http 或自定义类型）"
        ))),
    }
}

// ── SSH & SFTP Routes ──────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SshExecInput {
    command: String,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpListQuery {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpPathQuery {
    path: String,
    #[serde(default)]
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpWriteInput {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpUploadQuery {
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpMkdirInput {
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpRenameInput {
    old_path: String,
    new_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpChmodInput {
    path: String,
    mode: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpDeleteQuery {
    path: String,
    #[serde(default)]
    is_dir: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SftpWriteResponse {
    path: String,
    bytes_written: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTunnelInput {
    #[serde(default = "default_tunnel_mode")]
    mode: String,
    #[serde(default)]
    local_host: Option<String>,
    #[serde(default)]
    local_port: u16,
    #[serde(default)]
    remote_host: String,
    #[serde(default)]
    remote_port: u16,
}

fn default_tunnel_mode() -> String {
    "local".to_owned()
}

pub(crate) async fn with_cached_ssh_pub<B, T, F, Fut>(
    st: &OpsState<B>,
    token: &str,
    asset: &crate::backend::ResolvedOpsAsset,
    op: F,
) -> OpsResult<T>
where
    B: OpsBackend,
    F: Fn(Arc<ssh::SshConnectedSession>) -> Fut,
    Fut: std::future::Future<Output = OpsResult<T>>,
{
    with_cached_ssh(st, token, asset, op).await
}

/// Runs an SSH operation on a cached multiplexed SSH session, retrying once with a fresh
/// connection if the cached connection was closed or broke mid-flight.
async fn with_cached_ssh<B, T, F, Fut>(
    st: &OpsState<B>,
    token: &str,
    asset: &crate::backend::ResolvedOpsAsset,
    op: F,
) -> OpsResult<T>
where
    B: OpsBackend,
    F: Fn(Arc<ssh::SshConnectedSession>) -> Fut,
    Fut: std::future::Future<Output = OpsResult<T>>,
{
    let sess = st
        .drivers
        .ssh_session_cached(st.backend.as_ref(), token, asset)
        .await?;
    match op(sess).await {
        Ok(val) => Ok(val),
        Err(OpsError::DriverConnection(_)) => {
            st.drivers.invalidate_ssh_session(&asset.id).await;
            let fresh = st
                .drivers
                .ssh_session_cached(st.backend.as_ref(), token, asset)
                .await?;
            op(fresh).await
        }
        Err(other) => Err(other),
    }
}

async fn ssh_telemetry<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<SshHostTelemetry>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let res = with_cached_ssh(&st, &token, &asset, |sess| async move {
        ssh::collect_telemetry(&sess).await
    })
    .await?;
    Ok(Json(res))
}

async fn ssh_exec<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SshExecInput>,
) -> OpsResult<Json<SshExecResult>> {
    if input.command.trim().is_empty() {
        return Err(OpsError::Validation("执行命令不能为空".to_owned()));
    }
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "ssh")
        .await?;
    if let crate::policy::PolicyDecision::Deny { reason, .. } = crate::policy::evaluate_shell_command(
        &input.command,
        &rules,
        crate::policy::PolicyEvalOptions::default(),
    ) {
        let detail = json!({
            "source": "web",
            "driver": "ssh",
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
    let timeout = input.timeout_secs.unwrap_or(30).clamp(1, 120);
    let command = input.command;
    let res = with_cached_ssh(&st, &token, &asset, |sess| {
        let cmd = command.clone();
        async move { ssh::exec_command(&sess, &cmd, timeout).await }
    })
    .await?;
    let detail = json!({
        "source": "web",
        "driver": "ssh",
        "assetName": asset.name,
        "command": command.chars().take(300).collect::<String>(),
        "exitCode": res.exit_code,
        "durationMs": res.elapsed_ms,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.exec.ssh", Some(&asset.id), &detail)
        .await;
    Ok(Json(res))
}

/// Runs an SFTP operation on a cached SFTP subsystem bound to the cached SSH session,
/// transparently re-opening the SFTP channel (or SSH transport) once if stale.
fn is_stale_sftp_error_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("closed")
        || lower.contains("eof")
        || lower.contains("channel")
        || lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("broken pipe")
        || lower.contains("reset")
}

async fn with_cached_sftp<B, T, F, Fut>(
    st: &OpsState<B>,
    token: &str,
    asset: &crate::backend::ResolvedOpsAsset,
    op: F,
) -> OpsResult<T>
where
    B: OpsBackend,
    F: Fn(Arc<ssh::SshConnectedSession>, Arc<russh_sftp::client::SftpSession>) -> Fut,
    Fut: std::future::Future<Output = OpsResult<T>>,
{
    let (sess, sftp) = st
        .drivers
        .sftp_session_cached(st.backend.as_ref(), token, asset)
        .await?;
    match op(sess.clone(), sftp).await {
        Ok(val) => Ok(val),
        Err(OpsError::DriverConnection(_)) => {
            st.drivers.invalidate_ssh_session(&asset.id).await;
            let (fresh_sess, fresh_sftp) = st
                .drivers
                .sftp_session_cached(st.backend.as_ref(), token, asset)
                .await?;
            op(fresh_sess, fresh_sftp).await
        }
        Err(OpsError::DriverQuery(msg)) if is_stale_sftp_error_msg(&msg) => {
            st.drivers.invalidate_sftp_session(&asset.id).await;
            if sess.handle.is_closed() {
                st.drivers.invalidate_ssh_session(&asset.id).await;
            }
            let (fresh_sess, fresh_sftp) = st
                .drivers
                .sftp_session_cached(st.backend.as_ref(), token, asset)
                .await?;
            op(fresh_sess, fresh_sftp).await
        }
        Err(other) => Err(other),
    }
}

async fn sftp_list<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<SftpListQuery>,
) -> OpsResult<Json<SftpDirListing>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let default_dir = asset
        .config
        .ssh
        .as_ref()
        .map(|s| s.default_dir.clone())
        .unwrap_or_default();
    let req_path = query.path;
    let res = with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let p = req_path.clone();
        let d = default_dir.clone();
        async move { ssh::sftp_list_dir(&sftp, p.as_deref(), &d).await }
    })
    .await?;
    Ok(Json(res))
}

async fn sftp_read<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<SftpPathQuery>,
) -> OpsResult<Json<SftpFileContent>> {
    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&query.path)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let res = with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let p = path.clone();
        async move { ssh::sftp_read_file(&sftp, &p, 2 * 1024 * 1024).await }
    })
    .await?;
    Ok(Json(res))
}

async fn sftp_write<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SftpWriteInput>,
) -> OpsResult<Json<SftpWriteResponse>> {
    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&input.path)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let data = input.content.into_bytes();
    let bytes_written = with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let p = path.clone();
        let d = data.clone();
        async move { ssh::sftp_write_file(&sftp, &p, &d).await }
    })
    .await?;
    let detail = json!({ "source": "web", "op": "sftp.write", "assetName": asset.name, "path": path, "bytes": bytes_written }).to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.sftp.write", Some(&asset.id), &detail)
        .await;
    Ok(Json(SftpWriteResponse {
        path,
        bytes_written,
    }))
}

fn encode_rfc5987_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.as_bytes() {
        let ch = *b as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '!' | '#' | '$' | '&' | '+' | '-' | '.' | '^' | '_' | '`' | '|' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn sftp_upload<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<SftpUploadQuery>,
    body: Body,
) -> OpsResult<Json<SftpWriteResponse>> {
    use tokio::io::AsyncWriteExt;

    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&query.path)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let mut remote_file = with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let p = path.clone();
        async move { ssh::sftp_open_create(&sftp, &p).await }
    })
    .await?;

    let mut stream = body.into_data_stream();
    let mut bytes_written: u64 = 0;
    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(err) => {
                st.drivers.invalidate_sftp_session(&asset.id).await;
                return Err(OpsError::Validation(format!("读取上传请求体失败: {err}")));
            }
        };
        if !chunk.is_empty() {
            if let Err(err) = remote_file.write_all(&chunk).await {
                let msg = format!("写入远程文件 `{path}` 失败: {err}");
                if is_stale_sftp_error_msg(&msg) {
                    st.drivers.invalidate_sftp_session(&asset.id).await;
                }
                return Err(OpsError::DriverQuery(msg));
            }
            bytes_written = bytes_written.saturating_add(chunk.len() as u64);
        }
    }
    if let Err(err) = remote_file.close().await {
        let msg = format!("关闭远程文件 `{path}` 失败: {err}");
        if is_stale_sftp_error_msg(&msg) {
            st.drivers.invalidate_sftp_session(&asset.id).await;
        }
        return Err(OpsError::DriverQuery(msg));
    }

    let detail = json!({ "source": "web", "op": "sftp.upload", "assetName": asset.name, "path": path, "bytes": bytes_written }).to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.sftp.upload", Some(&asset.id), &detail)
        .await;
    Ok(Json(SftpWriteResponse {
        path,
        bytes_written,
    }))
}

async fn sftp_download<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<SftpPathQuery>,
) -> OpsResult<Response> {
    use tokio::io::AsyncReadExt;

    let token = query
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "__lan_cookie__")
        .map(str::to_owned)
        .map(Ok)
        .unwrap_or_else(|| extract_token(&headers, None))?;
    let path = ssh::normalize_sftp_path(&query.path)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let (file_name, file_size, remote_file) =
        with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
            let p = path.clone();
            async move { ssh::sftp_open_read(&sftp, &p).await }
        })
        .await?;

    let ascii_name: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii() && !matches!(c, '"' | '\r' | '\n' | '\\') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded_name = encode_rfc5987_filename(&file_name);
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Some(sz) = file_size
        && let Ok(len_hdr) = HeaderValue::from_str(&sz.to_string())
    {
        resp_headers.insert(header::CONTENT_LENGTH, len_hdr);
    }
    let disp_val = format!("attachment; filename=\"{ascii_name}\"; filename*=UTF-8''{encoded_name}");
    if let Ok(disp) = HeaderValue::from_str(&disp_val) {
        resp_headers.insert(header::CONTENT_DISPOSITION, disp);
    }

    let stream = futures_util::stream::unfold(
        Some((remote_file, vec![0u8; 64 * 1024])),
        |state| async move {
            let (mut file, mut buf) = state?;
            match file.read(&mut buf).await {
                Ok(0) => {
                    let _ = file.close().await;
                    None
                }
                Ok(n) => Some((
                    Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buf[..n])),
                    Some((file, buf)),
                )),
                Err(err) => Some((Err(err), None)),
            }
        },
    );

    Ok((StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response())
}

async fn sftp_mkdir<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SftpMkdirInput>,
) -> OpsResult<StatusCode> {
    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&input.path)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let p = path.clone();
        async move { ssh::sftp_mkdir(&sftp, &p).await }
    })
    .await?;
    Ok(StatusCode::CREATED)
}

async fn sftp_rename<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SftpRenameInput>,
) -> OpsResult<StatusCode> {
    let token = extract_token(&headers, None)?;
    let old_path = ssh::normalize_sftp_path(&input.old_path)?;
    let new_path = ssh::normalize_sftp_path(&input.new_path)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let old_p = old_path.clone();
        let new_p = new_path.clone();
        async move { ssh::sftp_rename(&sftp, &old_p, &new_p).await }
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sftp_chmod<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SftpChmodInput>,
) -> OpsResult<StatusCode> {
    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&input.path)?;
    let trimmed = input.mode.trim().trim_start_matches('0');
    let parsed = u32::from_str_radix(if trimmed.is_empty() { "0" } else { trimmed }, 8)
        .map_err(|_| OpsError::Validation("权限值必须为八进制格式（如 644 或 755）".to_owned()))?;
    if parsed > 0o7777 {
        return Err(OpsError::Validation(
            "权限值超出有效范围 (0000-7777)".to_owned(),
        ));
    }
    let asset = st.backend.resolve_asset(&token, &id).await?;
    with_cached_sftp(&st, &token, &asset, |_sess, sftp| {
        let p = path.clone();
        async move { ssh::sftp_chmod(&sftp, &p, parsed).await }
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sftp_delete<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<SftpDeleteQuery>,
) -> OpsResult<StatusCode> {
    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&query.path)?;
    let is_dir = query.is_dir;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    with_cached_sftp(&st, &token, &asset, |sess, sftp| {
        let p = path.clone();
        async move { ssh::sftp_delete_recursive(&sess, &sftp, &p, is_dir).await }
    })
    .await?;
    let detail = json!({ "source": "web", "op": "sftp.delete", "assetName": asset.name, "path": path, "isDir": is_dir }).to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.sftp.delete", Some(&asset.id), &detail)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

async fn ssh_list_tunnels<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<SshTunnelSummary>>> {
    let token = extract_token(&headers, None)?;
    let _ = st.backend.resolve_asset(&token, &id).await?;
    Ok(Json(st.drivers.list_ssh_tunnels(Some(&id)).await))
}

async fn ssh_create_tunnel<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<CreateTunnelInput>,
) -> OpsResult<(StatusCode, Json<SshTunnelSummary>)> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let summary = st
        .drivers
        .start_ssh_tunnel(
            st.backend.as_ref(),
            &token,
            &asset,
            &input.mode,
            input.local_host,
            input.local_port,
            input.remote_host,
            input.remote_port,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(summary)))
}

// ── Cloud-Synced Snippets ──────────────────────────────────────────────────

async fn list_ops_snippets<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<StoredOpsSnippet>>> {
    let token = extract_token(&headers, None)?;
    let list = st.backend.list_snippets(&token).await?;
    Ok(Json(list))
}

async fn create_ops_snippet<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<SaveOpsSnippetInput>,
) -> OpsResult<Json<StoredOpsSnippet>> {
    let token = extract_token(&headers, None)?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OpsError::Validation("快捷指令名称不能为空".to_owned()))?
        .to_owned();
    let command = input
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OpsError::Validation("快捷指令命令不能为空".to_owned()))?
        .to_owned();
    let category = input
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("常用")
        .to_owned();
    let description = input
        .description
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let now = chrono::Utc::now().timestamp();
    let snippet = StoredOpsSnippet {
        id: format!("snip_{}", uuid::Uuid::now_v7().simple()),
        name,
        category,
        command,
        description,
        created_at: now,
        updated_at: now,
    };
    let saved = st.backend.save_snippet(&token, snippet).await?;
    Ok(Json(saved))
}

async fn update_ops_snippet<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(snippet_id): Path<String>,
    Json(input): Json<SaveOpsSnippetInput>,
) -> OpsResult<Json<StoredOpsSnippet>> {
    let token = extract_token(&headers, None)?;
    let list = st.backend.list_snippets(&token).await?;
    let mut existing = list
        .into_iter()
        .find(|s| s.id == snippet_id)
        .ok_or_else(|| OpsError::NotFound("未找到该快捷指令".to_owned()))?;
    if let Some(n) = input.name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        existing.name = n;
    }
    if let Some(c) = input.category.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        existing.category = c;
    }
    if let Some(cmd) = input.command.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        existing.command = cmd;
    }
    if let Some(desc) = input.description {
        existing.description = desc.trim().to_owned();
    }
    existing.updated_at = chrono::Utc::now().timestamp();
    let saved = st.backend.save_snippet(&token, existing).await?;
    Ok(Json(saved))
}

async fn delete_ops_snippet<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(snippet_id): Path<String>,
) -> OpsResult<Json<serde_json::Value>> {
    let token = extract_token(&headers, None)?;
    let deleted = st.backend.delete_snippet(&token, &snippet_id).await?;
    if !deleted {
        return Err(OpsError::NotFound("未找到该快捷指令".to_owned()));
    }
    Ok(Json(json!({ "ok": true, "id": snippet_id })))
}

// ── SSH Keygen, Deploy Public Key, Batch Exec, Live Ops & SFTP Archive ────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeygenInput {
    #[serde(default = "default_keygen_alg")]
    algorithm: String,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    passphrase: Option<String>,
}

fn default_keygen_alg() -> String {
    "ed25519".to_owned()
}

async fn ssh_keygen<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<KeygenInput>,
) -> OpsResult<Json<GeneratedSshKeypair>> {
    let token = extract_token(&headers, None)?;
    // Verify valid console session before generating keys
    let _ = st.backend.list_credentials(&token).await?;
    let kp = ssh_ops::generate_ssh_keypair(
        &input.algorithm,
        input.comment.as_deref(),
        input.passphrase.as_deref(),
    )?;
    Ok(Json(kp))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeployKeyInput {
    #[serde(default)]
    credential_id: Option<String>,
    #[serde(default)]
    public_key: Option<String>,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    passphrase: Option<String>,
    /// Optional: after deploying public key, automatically switch this asset's auth to that credential/key
    #[serde(default)]
    switch_auth: bool,
}

async fn ssh_deploy_key<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<DeployKeyInput>,
) -> OpsResult<Json<DeployKeyResult>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;

    let (pub_line, fingerprint, cred_id_used) = if let Some(cid) = input
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let cred = st.backend.get_credential(&token, cid).await?;
        let raw_key = cred
            .secret
            .private_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| OpsError::Validation("所选凭据不包含 SSH 私钥，无法推导公钥".to_owned()))?;
        let (pk, fp) =
            ssh_ops::derive_openssh_public_key(raw_key, cred.secret.passphrase.as_deref())?;
        (pk, fp, Some(cid.to_owned()))
    } else if let Some(raw_key) = input
        .private_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (pk, fp) = ssh_ops::derive_openssh_public_key(raw_key, input.passphrase.as_deref())?;
        (pk, fp, None)
    } else if let Some(pk) = input
        .public_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        (pk.to_owned(), String::new(), None)
    } else {
        return Err(OpsError::Validation(
            "请提供凭据 ID、私钥或 OpenSSH 公钥".to_owned(),
        ));
    };

    let result = with_cached_ssh(&st, &token, &asset, |sess| {
        let p = pub_line.clone();
        let fp = fingerprint.clone();
        async move { ssh_ops::deploy_public_key(&sess, &p, fp).await }
    })
    .await?;

    if input.switch_auth {
        let patch = if let Some(cid) = cred_id_used {
            SshConfigPatch {
                auth_kind: Some("credential".to_owned()),
                credential_id: Some(cid),
                ..Default::default()
            }
        } else if let Some(raw_key) = input.private_key.filter(|s| !s.trim().is_empty()) {
            SshConfigPatch {
                auth_kind: Some("private_key".to_owned()),
                private_key: Some(raw_key),
                passphrase: input.passphrase,
                ..Default::default()
            }
        } else {
            SshConfigPatch::default()
        };
        if patch.auth_kind.is_some() {
            let merged = asset.config.merge_patch(UpdateOpsConfigInput {
                ssh: Some(patch),
                ..Default::default()
            });
            let _ = st.backend.save_asset_config(&token, &id, merged).await?;
            st.drivers.invalidate_ssh_session(&id).await;
        }
    }

    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchExecInput {
    asset_ids: Vec<String>,
    command: String,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchExecHostResult {
    asset_id: String,
    asset_name: String,
    ok: bool,
    exit_code: i32,
    stdout: String,
    stderr: String,
    error: Option<String>,
    elapsed_ms: u64,
}

async fn ssh_batch_exec<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<BatchExecInput>,
) -> OpsResult<Json<Vec<BatchExecHostResult>>> {
    let token = extract_token(&headers, None)?;
    if input.asset_ids.is_empty() {
        return Err(OpsError::Validation("请至少选择一台目标主机".to_owned()));
    }
    if input.asset_ids.len() > 50 {
        return Err(OpsError::Validation("单次批量执行最多支持 50 台主机".to_owned()));
    }
    let command = input.command.trim().to_owned();
    if command.is_empty() {
        return Err(OpsError::Validation("批量执行命令不能为空".to_owned()));
    }
    let timeout = input.timeout_secs.unwrap_or(30).clamp(1, 300);

    let sem = Arc::new(tokio::sync::Semaphore::new(10));
    let mut handles = Vec::with_capacity(input.asset_ids.len());
    for aid in input.asset_ids {
        let st_c = st.clone();
        let token_c = token.clone();
        let cmd_c = command.clone();
        let sem_c = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem_c.acquire().await;
            let started = std::time::Instant::now();
            let asset = match st_c.backend.resolve_asset(&token_c, &aid).await {
                Ok(a) => a,
                Err(err) => {
                    return BatchExecHostResult {
                        asset_id: aid,
                        asset_name: String::new(),
                        ok: false,
                        exit_code: -1,
                        stdout: String::new(),
                        stderr: String::new(),
                        error: Some(err.to_string()),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                }
            };
            let name = asset.name.clone();
            match with_cached_ssh(&st_c, &token_c, &asset, |sess| {
                let c = cmd_c.clone();
                async move { ssh::exec_command(&sess, &c, timeout).await }
            })
            .await
            {
                Ok(r) => BatchExecHostResult {
                    asset_id: aid,
                    asset_name: name,
                    ok: r.exit_code == 0,
                    exit_code: r.exit_code,
                    stdout: r.stdout,
                    stderr: r.stderr,
                    error: None,
                    elapsed_ms: r.elapsed_ms,
                },
                Err(err) => BatchExecHostResult {
                    asset_id: aid,
                    asset_name: name,
                    ok: false,
                    exit_code: -1,
                    stdout: String::new(),
                    stderr: String::new(),
                    error: Some(err.to_string()),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                },
            }
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(item) = h.await {
            results.push(item);
        }
    }
    Ok(Json(results))
}

async fn ssh_metrics<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<SshLiveMetrics>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let res = with_cached_ssh(&st, &token, &asset, |sess| async move {
        ssh_ops::collect_live_metrics(&sess).await
    })
    .await?;
    Ok(Json(res))
}

async fn ssh_processes<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<SshProcessDetail>>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let res = with_cached_ssh(&st, &token, &asset, |sess| async move {
        ssh_ops::list_processes(&sess).await
    })
    .await?;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KillProcessInput {
    pid: u32,
    #[serde(default = "default_kill_signal")]
    signal: String,
}

fn default_kill_signal() -> String {
    "TERM".to_owned()
}

async fn ssh_kill_process<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<KillProcessInput>,
) -> OpsResult<Json<serde_json::Value>> {
    let token = extract_token(&headers, None)?;
    let sig = ssh_ops::validate_kill_process_args(input.pid, &input.signal)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let pid = input.pid;
    let msg = with_cached_ssh(&st, &token, &asset, |sess| async move {
        ssh_ops::kill_process(&sess, pid, sig).await
    })
    .await?;
    Ok(Json(json!({ "ok": true, "message": msg })))
}

async fn ssh_services<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<SshSystemdListResult>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let res = with_cached_ssh(&st, &token, &asset, |sess| async move {
        ssh_ops::list_systemd_services(&sess).await
    })
    .await?;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServiceActionInput {
    unit: String,
    action: String,
}

async fn ssh_service_action<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<ServiceActionInput>,
) -> OpsResult<Json<serde_json::Value>> {
    let token = extract_token(&headers, None)?;
    let (unit, action) = ssh_ops::validate_service_action_args(&input.unit, &input.action)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let msg = with_cached_ssh(&st, &token, &asset, |sess| {
        let u = unit.clone();
        async move { ssh_ops::control_systemd_service(&sess, &u, action).await }
    })
    .await?;
    Ok(Json(json!({ "ok": true, "message": msg })))
}

async fn ssh_docker_containers<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<SshDockerListResult>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let res = with_cached_ssh(&st, &token, &asset, |sess| async move {
        ssh_ops::list_docker_containers(&sess).await
    })
    .await?;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DockerActionInput {
    container_id: String,
    action: String,
}

async fn ssh_docker_action<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<DockerActionInput>,
) -> OpsResult<Json<serde_json::Value>> {
    let token = extract_token(&headers, None)?;
    let (cid, action) = ssh_ops::validate_docker_action_args(&input.container_id, &input.action)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let msg = with_cached_ssh(&st, &token, &asset, |sess| {
        let c = cid.clone();
        async move { ssh_ops::control_docker_container(&sess, &c, action).await }
    })
    .await?;
    Ok(Json(json!({ "ok": true, "message": msg })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpExtractInput {
    path: String,
    #[serde(default)]
    dest_dir: Option<String>,
}

async fn sftp_extract<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SftpExtractInput>,
) -> OpsResult<Json<serde_json::Value>> {
    let token = extract_token(&headers, None)?;
    let path = ssh::normalize_sftp_path(&input.path)?;
    let dest = input
        .dest_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ssh::normalize_sftp_path)
        .transpose()?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let msg = with_cached_ssh(&st, &token, &asset, |sess| {
        let p = path.clone();
        let d = dest.clone();
        async move { ssh_ops::sftp_extract_archive(&sess, &p, d.as_deref()).await }
    })
    .await?;
    Ok(Json(json!({ "ok": true, "message": msg })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SftpArchiveInput {
    paths: Vec<String>,
}

async fn sftp_archive<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SftpArchiveInput>,
) -> OpsResult<Response> {
    let token = extract_token(&headers, None)?;
    let mut normalized = Vec::with_capacity(input.paths.len());
    for raw in &input.paths {
        normalized.push(ssh::normalize_sftp_path(raw)?);
    }
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let (bytes, filename) = with_cached_ssh(&st, &token, &asset, |sess| {
        let ps = normalized.clone();
        async move { ssh_ops::sftp_archive_tar_gz(&sess, &ps).await }
    })
    .await?;

    let safe_name = filename.replace('"', "_");
    let mut resp = Response::new(axum::body::Body::from(bytes));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

async fn ssh_stop_tunnel<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path((id, tunnel_id)): Path<(String, String)>,
) -> OpsResult<StatusCode> {
    let token = extract_token(&headers, None)?;
    let _ = st.backend.resolve_asset(&token, &id).await?;
    let _ = st.drivers.stop_ssh_tunnel(&id, &tunnel_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum PtyClientFrame {
    Input { data: String },
    Resize { cols: u32, rows: u32 },
    Ping,
    Close,
}

async fn ws_ssh_pty<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> OpsResult<Response> {
    let token = extract_token(&headers, Some(&query))?;
    let asset = st.backend.resolve_asset(&token, &id).await?;

    let cols = query
        .get("cols")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(120)
        .clamp(20, 500);
    let rows = query
        .get("rows")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(32)
        .clamp(5, 200);
    let term = query
        .get("term")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("xterm-256color")
        .to_owned();

    let otp_override = query
        .get("otp")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let ws = ws.map_err(|e| OpsError::Validation(e.to_string()))?;
    Ok(ws.on_upgrade(move |socket| {
        handle_ssh_pty_socket(socket, st, token, asset, cols, rows, term, otp_override)
    }))
}

#[allow(clippy::too_many_arguments)]
async fn handle_ssh_pty_socket<B: OpsBackend>(
    mut socket: WebSocket,
    st: Arc<OpsState<B>>,
    token: String,
    asset: crate::backend::ResolvedOpsAsset,
    cols: u32,
    rows: u32,
    term: String,
    otp_override: Option<String>,
) {
    let view = default_config_view(&asset);
    let connecting_msg = json!({
        "type": "connecting",
        "host": view.ssh.host,
        "port": view.ssh.port,
        "username": view.ssh.username,
        "viaTunnel": asset.has_host_node,
    })
    .to_string();
    if socket.send(Message::Text(connecting_msg.into())).await.is_err() {
        return;
    }

    let override_patch = otp_override.map(|code| SshConfigPatch {
        one_time_code: Some(code),
        ..Default::default()
    });

    let socket_slot = Arc::new(tokio::sync::Mutex::new(socket));
    let auth_socket = socket_slot.clone();
    let responder: InteractiveChallengeResponder = Box::new(move |challenge| {
        let sock_ref = auth_socket.clone();
        Box::pin(async move {
            let mut sock = sock_ref.lock().await;
            let frame = json!({
                "type": "auth_challenge",
                "name": challenge.name,
                "instructions": challenge.instructions,
                "prompts": challenge.prompts,
            })
            .to_string();
            sock.send(Message::Text(frame.into())).await.map_err(|_| {
                OpsError::DriverConnection("终端连接已关闭，MFA/2FA 验证中止".to_owned())
            })?;

            let deadline = tokio::time::sleep(std::time::Duration::from_secs(120));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    _ = &mut deadline => {
                        return Err(OpsError::DriverConnection("等待 MFA/2FA 动态码输入超时 (120s)".to_owned()));
                    }
                    msg = sock.next() => {
                        match msg {
                            Some(Ok(Message::Text(text))) => {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                                    match v.get("type").and_then(|t| t.as_str()) {
                                        Some("auth_response") => {
                                            let replies = v
                                                .get("responses")
                                                .and_then(|r| r.as_array())
                                                .map(|arr| {
                                                    arr.iter()
                                                        .map(|item| item.as_str().unwrap_or("").to_owned())
                                                        .collect::<Vec<_>>()
                                                })
                                                .unwrap_or_default();
                                            return Ok(replies);
                                        }
                                        Some("auth_cancel") | Some("close") => {
                                            return Err(OpsError::DriverConnection("用户已取消 MFA/2FA 验证".to_owned()));
                                        }
                                        Some("ping") => {
                                            let pong = json!({ "type": "pong" }).to_string();
                                            let _ = sock.send(Message::Text(pong.into())).await;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                                return Err(OpsError::DriverConnection("终端连接已断开，MFA/2FA 验证中止".to_owned()));
                            }
                            _ => {}
                        }
                    }
                }
            }
        })
    });

    let open_res = st
        .drivers
        .open_ssh_session_interactive(
            st.backend.as_ref(),
            &token,
            &asset,
            override_patch,
            Some(responder),
        )
        .await;

    let Ok(socket_mutex) = Arc::try_unwrap(socket_slot) else {
        if let Ok(s) = open_res {
            s.close().await;
        }
        return;
    };
    let mut socket = socket_mutex.into_inner();

    let sess = match open_res {
        Ok(s) => s,
        Err(err) => {
            let err_msg = json!({ "type": "error", "message": err.to_string() }).to_string();
            let _ = socket.send(Message::Text(err_msg.into())).await;
            let _ = socket.close().await;
            return;
        }
    };

    let mut channel = match sess.handle.channel_open_session().await {
        Ok(ch) => ch,
        Err(err) => {
            let err_msg =
                json!({ "type": "error", "message": format!("打开 SSH 会话通道失败: {err}") })
                    .to_string();
            let _ = socket.send(Message::Text(err_msg.into())).await;
            sess.close().await;
            return;
        }
    };

    if let Err(err) = channel
        .request_pty(true, &term, cols, rows, 0, 0, &[])
        .await
    {
        let err_msg =
            json!({ "type": "error", "message": format!("请求 PTY 失败: {err}") }).to_string();
        let _ = socket.send(Message::Text(err_msg.into())).await;
        sess.close().await;
        return;
    }

    if let Err(err) = channel.request_shell(true).await {
        let err_msg =
            json!({ "type": "error", "message": format!("启动交互式 Shell 失败: {err}") })
                .to_string();
        let _ = socket.send(Message::Text(err_msg.into())).await;
        sess.close().await;
        return;
    }

    let ready_msg = json!({
        "type": "ready",
        "host": sess.host,
        "port": sess.port,
        "username": sess.username,
        "keyType": sess.key_type,
        "fingerprint": sess.fingerprint,
        "viaTunnel": sess.via_tunnel,
    })
    .to_string();
    if socket.send(Message::Text(ready_msg.into())).await.is_err() {
        sess.close().await;
        return;
    }

    loop {
        tokio::select! {
            ssh_msg = channel.wait() => {
                match ssh_msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if socket.send(Message::Binary(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        let exit_msg = json!({ "type": "exit", "exitCode": exit_status }).to_string();
                        let _ = socket.send(Message::Text(exit_msg.into())).await;
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                        let exit_msg = json!({ "type": "exit", "exitCode": 0 }).to_string();
                        let _ = socket.send(Message::Text(exit_msg.into())).await;
                        break;
                    }
                    _ => {}
                }
            }
            ws_msg = socket.next() => {
                let Some(Ok(frame)) = ws_msg else {
                    break;
                };
                match frame {
                    Message::Text(text) => {
                        let Ok(parsed) = serde_json::from_str::<PtyClientFrame>(&text) else {
                            continue;
                        };
                        match parsed {
                            PtyClientFrame::Input { data } => {
                                if channel
                                    .data_bytes(bytes::Bytes::copy_from_slice(data.as_bytes()))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            PtyClientFrame::Resize { cols, rows } => {
                                let _ = channel
                                    .window_change(cols.clamp(20, 500), rows.clamp(5, 200), 0, 0)
                                    .await;
                            }
                            PtyClientFrame::Ping => {
                                let pong = json!({ "type": "pong" }).to_string();
                                if socket.send(Message::Text(pong.into())).await.is_err() {
                                    break;
                                }
                            }
                            PtyClientFrame::Close => {
                                let _ = socket.close().await;
                                break;
                            }
                        }
                    }
                    Message::Binary(bin) => {
                        if channel.data_bytes(bin).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    let _ = channel.close().await;
    sess.close().await;
}

// ── MySQL Routes ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MysqlSchemaQuery {
    database: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MysqlDdlQuery {
    database: String,
    table: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MysqlSqlInput {
    #[serde(default)]
    database: Option<String>,
    sql: String,
    #[serde(default)]
    max_rows: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MysqlRowCommitResponse {
    rows_affected: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MysqlSchemaDiffInput {
    source_asset_id: String,
    source_database: String,
    target_asset_id: String,
    target_database: String,
}

async fn mysql_databases<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> OpsResult<Json<Vec<String>>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &asset)
        .await?;
    match mysql::list_databases(&pool).await {
        Ok(dbs) => Ok(Json(dbs)),
        Err(err) => {
            st.drivers.invalidate_mysql_pool(&id).await;
            Err(err)
        }
    }
}

async fn mysql_schema<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<MysqlSchemaQuery>,
) -> OpsResult<Json<MysqlSchemaOverview>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &asset)
        .await?;
    let schema = mysql::inspect_schema(&pool, &query.database).await?;
    Ok(Json(schema))
}

async fn mysql_ddl<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<MysqlDdlQuery>,
) -> OpsResult<Json<MysqlTableDdl>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &asset)
        .await?;
    let ddl = mysql::inspect_table_ddl(&pool, &query.database, &query.table).await?;
    Ok(Json(ddl))
}

async fn mysql_query<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<MysqlSqlInput>,
) -> OpsResult<Json<MysqlQueryResult>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "mysql")
        .await?;
    if let crate::policy::PolicyDecision::Deny { reason, .. } = crate::policy::evaluate_sql_command(
        &input.sql,
        &rules,
        crate::policy::PolicyEvalOptions::default(),
    ) {
        let detail = json!({
            "source": "web",
            "driver": "mysql",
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
    let pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &asset)
        .await?;
    let result = mysql::execute_sql(
        &pool,
        input.database.as_deref(),
        &input.sql,
        input.max_rows.unwrap_or(500),
    )
    .await?;
    let detail = json!({
        "source": "web",
        "driver": "mysql",
        "assetName": asset.name,
        "database": input.database,
        "command": input.sql.chars().take(300).collect::<String>(),
        "rowsReturned": result.rows.len(),
        "rowsAffected": result.rows_affected,
        "durationMs": result.elapsed_ms,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.exec.mysql", Some(&asset.id), &detail)
        .await;
    Ok(Json(result))
}

async fn mysql_commit_rows<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<MysqlRowCommitInput>,
) -> OpsResult<Json<MysqlRowCommitResponse>> {
    let token = extract_token(&headers, None)?;
    let asset = st.backend.resolve_asset(&token, &id).await?;
    let pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &asset)
        .await?;
    let rows_affected = mysql::commit_row_edits(&pool, &input).await?;
    let detail = json!({
        "source": "web",
        "driver": "mysql",
        "assetName": asset.name,
        "database": input.database,
        "table": input.table,
        "rowsAffected": rows_affected,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.mysql.commit_rows", Some(&asset.id), &detail)
        .await;
    Ok(Json(MysqlRowCommitResponse { rows_affected }))
}

async fn mysql_schema_diff<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<MysqlSchemaDiffInput>,
) -> OpsResult<Json<MysqlSchemaDiffResult>> {
    let token = extract_token(&headers, None)?;
    let src_asset = st
        .backend
        .resolve_asset(&token, &input.source_asset_id)
        .await?;
    let tgt_asset = st
        .backend
        .resolve_asset(&token, &input.target_asset_id)
        .await?;
    let src_pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &src_asset)
        .await?;
    let tgt_pool = st
        .drivers
        .mysql_pool(st.backend.as_ref(), &token, &tgt_asset)
        .await?;
    let diff = mysql::diff_schemas(
        &src_pool,
        &input.source_database,
        &tgt_pool,
        &input.target_database,
    )
    .await?;
    Ok(Json(diff))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::{CreateOpsPolicyRuleInput, DialEndpoint, OpsFuture, ResolvedOpsAsset},
        config::{
            AssetOpsConfig, ElasticsearchAssetConfig, MysqlAssetConfig, OpsCredentialSecret,
            PostgresAssetConfig, RedisAssetConfig, S3AssetConfig, SshAssetConfig, StoredCustomType,
            StoredOpsCredential, StoredOpsSnippet,
        },
        policy::{OpsPolicyRule, PolicyScopeKind},
    };
    use astmora_control_proto::AssetKind;
    use axum::http::HeaderValue;
    use std::sync::Mutex;

    struct TestRevealBackend {
        credential: StoredOpsCredential,
        asset: ResolvedOpsAsset,
        audits: Mutex<Vec<(String, Option<String>, String)>>,
    }

    impl OpsBackend for TestRevealBackend {
        fn resolve_account_id<'a>(&'a self, _raw_key: &'a str) -> OpsFuture<'a, String> {
            Box::pin(async { Ok("acc_test".to_owned()) })
        }

        fn resolve_asset<'a>(
            &'a self,
            _raw_key: &'a str,
            _asset_id: &'a str,
        ) -> OpsFuture<'a, ResolvedOpsAsset> {
            let asset = self.asset.clone();
            Box::pin(async move { Ok(asset) })
        }

        fn resolve_asset_by_ref<'a>(
            &'a self,
            _raw_key: &'a str,
            _asset_ref: &'a str,
        ) -> OpsFuture<'a, ResolvedOpsAsset> {
            let asset = self.asset.clone();
            Box::pin(async move { Ok(asset) })
        }

        fn list_all_assets<'a>(&'a self, _raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn resolve_group<'a>(
            &'a self,
            _raw_key: &'a str,
            _group_ref: &'a str,
        ) -> OpsFuture<'a, (String, String)> {
            Box::pin(async { Ok(("grp_1".into(), "default".into())) })
        }

        fn save_asset_config<'a>(
            &'a self,
            _raw_key: &'a str,
            _asset_id: &'a str,
            config: AssetOpsConfig,
        ) -> OpsFuture<'a, AssetOpsConfig> {
            Box::pin(async move { Ok(config) })
        }

        fn list_mysql_assets<'a>(&'a self, _raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn dial_tcp_for_asset<'a>(
            &'a self,
            _raw_key: &'a str,
            _asset: &'a ResolvedOpsAsset,
            _target_host: &'a str,
            _target_port: u16,
        ) -> OpsFuture<'a, DialEndpoint> {
            Box::pin(async { Err(OpsError::Internal("unused in test".into())) })
        }

        fn list_credentials<'a>(
            &'a self,
            _raw_key: &'a str,
        ) -> OpsFuture<'a, Vec<StoredOpsCredential>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn get_credential<'a>(
            &'a self,
            _raw_key: &'a str,
            _credential_id: &'a str,
        ) -> OpsFuture<'a, StoredOpsCredential> {
            let cred = self.credential.clone();
            Box::pin(async move { Ok(cred) })
        }

        fn save_credential<'a>(
            &'a self,
            _raw_key: &'a str,
            credential: StoredOpsCredential,
        ) -> OpsFuture<'a, StoredOpsCredential> {
            Box::pin(async move { Ok(credential) })
        }

        fn delete_credential<'a>(
            &'a self,
            _raw_key: &'a str,
            _credential_id: &'a str,
        ) -> OpsFuture<'a, bool> {
            Box::pin(async { Ok(false) })
        }

        fn list_snippets<'a>(&'a self, _raw_key: &'a str) -> OpsFuture<'a, Vec<StoredOpsSnippet>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn save_snippet<'a>(
            &'a self,
            _raw_key: &'a str,
            snippet: StoredOpsSnippet,
        ) -> OpsFuture<'a, StoredOpsSnippet> {
            Box::pin(async move { Ok(snippet) })
        }

        fn delete_snippet<'a>(&'a self, _raw_key: &'a str, _id: &'a str) -> OpsFuture<'a, bool> {
            Box::pin(async { Ok(false) })
        }

        fn list_policy_rules<'a>(
            &'a self,
            _raw_key: &'a str,
            _scope_kind: Option<PolicyScopeKind>,
            _scope_id: Option<&'a str>,
            _resource_kind: Option<&'a str>,
        ) -> OpsFuture<'a, Vec<OpsPolicyRule>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn list_effective_policy_rules<'a>(
            &'a self,
            _raw_key: &'a str,
            _asset: &'a ResolvedOpsAsset,
            _resource_kind: &'a str,
        ) -> OpsFuture<'a, Vec<OpsPolicyRule>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn create_policy_rule<'a>(
            &'a self,
            _raw_key: &'a str,
            _input: CreateOpsPolicyRuleInput,
        ) -> OpsFuture<'a, OpsPolicyRule> {
            Box::pin(async { Err(OpsError::Internal("unused".into())) })
        }

        fn delete_policy_rule<'a>(&'a self, _raw_key: &'a str, _id: &'a str) -> OpsFuture<'a, bool> {
            Box::pin(async { Ok(false) })
        }

        fn record_ops_audit<'a>(
            &'a self,
            _raw_key: &'a str,
            event: &'a str,
            asset_id: Option<&'a str>,
            detail: &'a str,
        ) -> OpsFuture<'a, ()> {
            self.audits.lock().unwrap().push((
                event.to_owned(),
                asset_id.map(str::to_owned),
                detail.to_owned(),
            ));
            Box::pin(async { Ok(()) })
        }

        fn list_custom_types<'a>(&'a self, _raw_key: &'a str) -> OpsFuture<'a, Vec<StoredCustomType>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn get_custom_type<'a>(
            &'a self,
            _raw_key: &'a str,
            _slug: &'a str,
        ) -> OpsFuture<'a, Option<StoredCustomType>> {
            Box::pin(async { Ok(None) })
        }

        fn save_custom_type<'a>(
            &'a self,
            _raw_key: &'a str,
            ct: StoredCustomType,
        ) -> OpsFuture<'a, StoredCustomType> {
            Box::pin(async move { Ok(ct) })
        }

        fn delete_custom_type<'a>(&'a self, _raw_key: &'a str, _slug: &'a str) -> OpsFuture<'a, bool> {
            Box::pin(async { Ok(false) })
        }
    }

    fn make_test_state() -> Arc<OpsState<TestRevealBackend>> {
        let backend = Arc::new(TestRevealBackend {
            credential: StoredOpsCredential {
                id: "cred_1".into(),
                name: "prod-cred".into(),
                auth_kind: "password".into(),
                username: "alice".into(),
                secret: OpsCredentialSecret {
                    password: Some("vault-secret-pw".into()),
                    passphrase: Some("key-passphrase".into()),
                    private_key: Some("PRIVATE-KEY-DATA".into()),
                    totp_secret: Some("JBSWY3DPEHPK3PXP".into()),
                    domain: Some("CORP".into()),
                    ..Default::default()
                },
                note: String::new(),
                created_at: 1,
                updated_at: 1,
            },
            asset: ResolvedOpsAsset {
                id: "ast_1".into(),
                name: "prod-box".into(),
                alias: String::new(),
                kind: AssetKind::Redis,
                has_host_node: false,
                host_node_id: None,
                online: true,
                virtual_ip: None,
                target_host: Some("10.0.0.5".into()),
                target_port: Some(6379),
                groups: vec![],
                config: AssetOpsConfig {
                    ssh: Some(SshAssetConfig {
                        password: Some("ssh-pw".into()),
                        passphrase: Some("ssh-pp".into()),
                        private_key: Some("SSH-KEY".into()),
                        totp_secret: Some("TOTP-SSH".into()),
                        ..Default::default()
                    }),
                    mysql: Some(MysqlAssetConfig {
                        password: Some("mysql-pw".into()),
                        ..Default::default()
                    }),
                    postgres: Some(PostgresAssetConfig {
                        password: Some("pg-pw".into()),
                        ..Default::default()
                    }),
                    redis: Some(RedisAssetConfig {
                        password: Some("redis-pw".into()),
                        ..Default::default()
                    }),
                    s3: Some(S3AssetConfig {
                        secret_access_key: Some("s3-sak".into()),
                        session_token: Some("s3-sts".into()),
                        ..Default::default()
                    }),
                    elasticsearch: Some(ElasticsearchAssetConfig {
                        password: Some("es-pw".into()),
                        api_key: Some("es-ak".into()),
                        bearer_token: Some("es-bt".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            },
            audits: Mutex::new(Vec::new()),
        });
        OpsState::new(backend)
    }

    fn auth_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer test-login-key"),
        );
        h
    }

    #[tokio::test]
    async fn reveal_ops_credential_allows_human_and_blocks_ai_cli() {
        let st = make_test_state();

        let resp = reveal_ops_credential(
            State(st.clone()),
            auth_headers(),
            Path("cred_1".to_owned()),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["password"], "vault-secret-pw");
        assert_eq!(body["passphrase"], "key-passphrase");
        assert_eq!(body["privateKey"], "PRIVATE-KEY-DATA");
        assert_eq!(body["totpSecret"], "JBSWY3DPEHPK3PXP");

        let audits = st.backend.audits.lock().unwrap();
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].0, "ops.credential.reveal");
        drop(audits);

        let mut ai_headers = auth_headers();
        ai_headers.insert("x-moralink-ai", HeaderValue::from_static("1"));
        let err = reveal_ops_credential(
            State(st.clone()),
            ai_headers,
            Path("cred_1".to_owned()),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, OpsError::Forbidden(_)));

        let mut cli_headers = auth_headers();
        cli_headers.insert("x-moralink-client", HeaderValue::from_static("cli"));
        let err = reveal_ops_credential(State(st), cli_headers, Path("cred_1".to_owned()))
            .await
            .err()
            .unwrap();
        assert!(matches!(err, OpsError::Forbidden(_)));
    }

    #[tokio::test]
    async fn reveal_asset_config_secrets_allows_human_and_blocks_ai_cli() {
        let st = make_test_state();

        let resp = reveal_asset_config_secrets(
            State(st.clone()),
            auth_headers(),
            Path("ast_1".to_owned()),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["assetId"], "ast_1");
        assert_eq!(body["sshPassword"], "ssh-pw");
        assert_eq!(body["mysqlPassword"], "mysql-pw");
        assert_eq!(body["postgresPassword"], "pg-pw");
        assert_eq!(body["redisPassword"], "redis-pw");
        assert_eq!(body["s3SecretAccessKey"], "s3-sak");
        assert_eq!(body["s3SessionToken"], "s3-sts");
        assert_eq!(body["esPassword"], "es-pw");
        assert_eq!(body["esApiKey"], "es-ak");
        assert_eq!(body["esBearerToken"], "es-bt");

        let audits = st.backend.audits.lock().unwrap();
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].0, "ops.asset_config.reveal");
        assert_eq!(audits[0].1.as_deref(), Some("ast_1"));
        drop(audits);

        let mut ai_headers = auth_headers();
        ai_headers.insert("x-moralink-ai", HeaderValue::from_static("1"));
        let err = reveal_asset_config_secrets(
            State(st.clone()),
            ai_headers,
            Path("ast_1".to_owned()),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, OpsError::Forbidden(_)));

        let mut cli_headers = auth_headers();
        cli_headers.insert("x-moralink-client", HeaderValue::from_static("cli"));
        let err = reveal_asset_config_secrets(State(st), cli_headers, Path("ast_1".to_owned()))
            .await
            .err()
            .unwrap();
        assert!(matches!(err, OpsError::Forbidden(_)));
    }
}
