//! Unified Ops execution (`exec`, `batch`, `cp/check`), self-documentation (`help`),
//! and scoped policy CRUD routes mounted on `astmora-server`.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use astmora_control_proto::AssetKind;
use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    approval::{
        self, ApprovalEvent, ApprovalRequest, ApprovalResolution, ApprovalWaitOutcome,
        DEFAULT_APPROVAL_TIMEOUT_SECS, ModelGateResult, ReviewOutcome,
    },
    backend::{CreateOpsPolicyRuleInput, OpsBackend, ResolvedOpsAsset},
    config::{
        AccountOpsSettings, AccountOpsSettingsPatch, ApprovalMode, ModelReviewerConfig,
        SshSkillReviewMode, StoredCustomType,
    },
    docker,
    driver::{self, DbDriverId, DbExecContext},
    driver_routes::{custom_type_to_driver_json, with_cached_redis},
    elasticsearch,
    error::{OpsError, OpsResult},
    generic, mysql,
    policy::{
        self, OpsPolicyRule, PolicyDecision, PolicyEffect, PolicyEvalOptions, PolicyScopeKind,
        ShadowedRuleNotice,
    },
    redis as redis_driver,
    registry::OpsDriverRegistry,
    routes::{
        OpsState, extract_token_pub, has_ai_header, is_ai_or_cli_caller, with_cached_ssh_pub,
    },
    s3, ssh,
};

pub fn build_unified_ops_router<B: OpsBackend>(state: Arc<OpsState<B>>) -> Router {
    Router::new()
        .route("/api/v1/ops/help/{target}", get(ops_help::<B>))
        .route("/api/v1/ops/exec", post(ops_unified_exec::<B>))
        .route("/api/v1/ops/batch", post(ops_unified_batch::<B>))
        .route("/api/v1/ops/cp/check", post(ops_cp_check::<B>))
        .route(
            "/api/v1/ops/policies",
            get(ops_list_policies::<B>).post(ops_create_policy::<B>),
        )
        .route(
            "/api/v1/ops/policies/{rule_id}",
            delete(ops_delete_policy::<B>),
        )
        // Cross-device real-time approval stream, resolution & 24h Session Grants
        .route("/ws/v1/ops/approvals", get(ws_ops_approvals::<B>))
        .route(
            "/api/v1/ops/approvals/pending",
            get(ops_list_pending_approvals::<B>),
        )
        .route(
            "/api/v1/ops/approvals/{id}/resolve",
            post(ops_resolve_approval::<B>),
        )
        .route("/api/v1/ops/grants", get(ops_list_grants::<B>))
        .route("/api/v1/ops/grants/{grant_id}", delete(ops_revoke_grant::<B>))
        .route(
            "/api/v1/ops/settings",
            get(ops_get_settings::<B>).put(ops_update_settings::<B>),
        )
        .route(
            "/api/v1/ops/model-reviewer/test",
            post(ops_test_model_reviewer::<B>),
        )
        .with_state(state)
}

/// Data-plane-only unified execution routes mounted on local desktop/node daemons (`local-ops`).
/// Policy CRUD, approval WebSockets, grants, settings, and `cp/check` stay centralized on server.
pub(crate) fn build_local_unified_ops_router<B: OpsBackend>(state: Arc<OpsState<B>>) -> Router {
    Router::new()
        .route("/api/v1/ops/exec", post(ops_unified_exec::<B>))
        .route("/api/v1/ops/batch", post(ops_unified_batch::<B>))
        .with_state(state)
}

fn truncate_for_audit(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("…");
    }
    out
}

/// Resolves the canonical ops driver kind (`"ssh"` | `"mysql"` | `"postgres"` | `"sqlite"` |
/// `"redis"` | `"docker"` | `"generic"` | `<custom_slug>`) for an asset, verifying any
/// caller-supplied `--type` assertion before policy evaluation or dialing.
async fn resolve_exec_driver_kind<B: OpsBackend>(
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    asserted_type: Option<&str>,
) -> OpsResult<(String, Option<StoredCustomType>)> {
    let has_ssh = asset.config.ssh.is_some()
        || matches!(
            asset.kind,
            AssetKind::Ssh | AssetKind::Server | AssetKind::Nas | AssetKind::Router | AssetKind::Edge
        );
    let has_mysql = asset.config.mysql.is_some() || asset.kind == AssetKind::Mysql;
    let has_postgres = asset.config.postgres.is_some() || asset.kind == AssetKind::Postgres;
    let has_sqlite = asset.config.sqlite.is_some() || asset.kind == AssetKind::Sqlite;
    let has_redis = asset.config.redis.is_some() || asset.kind == AssetKind::Redis;
    let has_docker = asset.config.docker.is_some() || asset.kind == AssetKind::Docker;
    let has_s3 = asset.config.s3.is_some() || asset.kind == AssetKind::S3;
    let has_es =
        asset.config.elasticsearch.is_some() || asset.kind == AssetKind::Elasticsearch;
    let has_custom = asset.config.custom.is_some()
        || matches!(asset.kind, AssetKind::Http | AssetKind::Custom);
    let configured_custom_slug = asset
        .config
        .custom
        .as_ref()
        .map(|c| c.type_slug.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && !matches!(s.as_str(), "http" | "custom" | "generic"));

    let asserted_norm = asserted_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    match asserted_norm.as_deref() {
        Some("ssh" | "host") => {
            if !has_ssh {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 SSH 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("ssh".to_owned(), None))
        }
        Some("mysql" | "mariadb") => {
            if !has_mysql {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 MySQL 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("mysql".to_owned(), None))
        }
        Some("postgres" | "postgresql" | "pg") => {
            if !has_postgres {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 PostgreSQL 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("postgres".to_owned(), None))
        }
        Some("sqlite" | "sqlite3") => {
            if !has_sqlite {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 SQLite 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("sqlite".to_owned(), None))
        }
        Some("redis") => {
            if !has_redis {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 Redis 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("redis".to_owned(), None))
        }
        Some("docker") => {
            if !has_docker {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 Docker 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("docker".to_owned(), None))
        }
        Some("s3" | "oss" | "cos" | "minio" | "r2") => {
            if !has_s3 {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 S3 对象存储能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("s3".to_owned(), None))
        }
        Some("elasticsearch" | "es" | "opensearch") => {
            if !has_es {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 Elasticsearch 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            Ok(("elasticsearch".to_owned(), None))
        }
        Some("http" | "custom" | "generic") => {
            if !has_custom {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置 HTTP/Custom 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            if let Some(ref slug) = configured_custom_slug
                && let Ok(Some(ct)) = backend.get_custom_type(token, slug).await
            {
                return Ok((slug.clone(), Some(ct)));
            }
            Ok(("generic".to_owned(), None))
        }
        Some(other) => {
            if generic::validate_custom_type_slug(other).is_err() {
                return Err(OpsError::Validation(format!(
                    "资产 `{}` 暂不支持 ops 驱动类型 `{other}`（支持 ssh / mysql / postgres / sqlite / redis / docker / http 或已注册自定义类型 slug；节点直控请用 --type node）",
                    asset.name
                )));
            }
            let ct = backend
                .get_custom_type(token, other)
                .await?
                .ok_or_else(|| {
                    OpsError::Validation(format!(
                        "未找到自定义驱动类型 `{other}`，请先通过 `POST /api/v1/ops/custom-types` 创建或用 `linkctl list drivers` 查看"
                    ))
                })?;
            if !has_custom {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 类型为 `{}`，未配置自定义 HTTP 能力",
                    asset.name,
                    asset.kind.as_str()
                )));
            }
            if let Some(ref bound_slug) = configured_custom_slug
                && bound_slug != other
            {
                return Err(OpsError::Validation(format!(
                    "类型断言失败：资产 `{}` 绑定的自定义类型为 `{bound_slug}`，与请求 `--type {other}` 不匹配",
                    asset.name
                )));
            }
            Ok((other.to_owned(), Some(ct)))
        }
        None => match asset.kind {
            AssetKind::Mysql => Ok(("mysql".to_owned(), None)),
            AssetKind::Postgres => Ok(("postgres".to_owned(), None)),
            AssetKind::Sqlite => Ok(("sqlite".to_owned(), None)),
            AssetKind::Redis => Ok(("redis".to_owned(), None)),
            AssetKind::Docker => Ok(("docker".to_owned(), None)),
            AssetKind::S3 => Ok(("s3".to_owned(), None)),
            AssetKind::Elasticsearch => Ok(("elasticsearch".to_owned(), None)),
            AssetKind::Http | AssetKind::Custom => {
                if let Some(ref slug) = configured_custom_slug
                    && let Ok(Some(ct)) = backend.get_custom_type(token, slug).await
                {
                    return Ok((slug.clone(), Some(ct)));
                }
                Ok(("generic".to_owned(), None))
            }
            _ => {
                if has_ssh {
                    Ok(("ssh".to_owned(), None))
                } else if has_mysql {
                    Ok(("mysql".to_owned(), None))
                } else if has_postgres {
                    Ok(("postgres".to_owned(), None))
                } else if has_sqlite {
                    Ok(("sqlite".to_owned(), None))
                } else if has_redis {
                    Ok(("redis".to_owned(), None))
                } else if has_docker {
                    Ok(("docker".to_owned(), None))
                } else if has_s3 {
                    Ok(("s3".to_owned(), None))
                } else if has_es {
                    Ok(("elasticsearch".to_owned(), None))
                } else if has_custom {
                    if let Some(ref slug) = configured_custom_slug
                        && let Ok(Some(ct)) = backend.get_custom_type(token, slug).await
                    {
                        return Ok((slug.clone(), Some(ct)));
                    }
                    Ok(("generic".to_owned(), None))
                } else {
                    Err(OpsError::Validation(format!(
                        "资产 `{}`（{}）未配置运维驱动（ssh/mysql/postgres/sqlite/redis/docker/s3/elasticsearch/http）；如为在线节点请用 `--type node`",
                        asset.name,
                        asset.kind.as_str()
                    )))
                }
            }
        },
    }
}

// ── Unified Exec ───────────────────────────────────────────────────────────

fn default_wait_for_approval() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedExecInput {
    pub asset: String,
    #[serde(default, rename = "type")]
    pub driver_type: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    pub command: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_rows: Option<usize>,
    #[serde(default)]
    pub ai: bool,
    #[serde(default)]
    pub strict: bool,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub source: Option<String>,
    /// Whether to wait for an online cross-device human Console approver when `NeedConfirm` triggers.
    /// Defaults to `true`; if no approver is online, returns immediately without waiting.
    #[serde(default = "default_wait_for_approval")]
    pub wait_for_approval: bool,
    /// Timeout in seconds while waiting for a live human approver (default 60, clamped 5..=120).
    #[serde(default)]
    pub approval_timeout_secs: Option<u64>,
    /// Proactively flag this command as risky to trigger a live human confirmation popup (`risk` mode).
    #[serde(default)]
    pub review_requested: bool,
    /// Human-readable risk summary supplied by the AI agent when requesting review.
    #[serde(default)]
    pub risk_reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedExecResponse {
    pub ok: bool,
    pub status: String, // "executed" | "policy_blocked" | "needs_authorization" | "needs_tty" | "user_denied" | "error"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_authorization: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denied_by_user: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_source: Option<String>,
    pub asset_id: String,
    pub asset_name: String,
    pub driver: String,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<PolicyDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_result: Option<mysql::MysqlQueryResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dial_origin: Option<String>,
}

async fn run_single_unified_exec<B: OpsBackend>(
    st: &Arc<OpsState<B>>,
    token: &str,
    input: UnifiedExecInput,
) -> OpsResult<UnifiedExecResponse> {
    let started = Instant::now();
    let source = input
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if input.ai { "ai" } else { "cli" })
        .to_owned();

    let asset = st
        .backend
        .resolve_asset_by_ref(token, &input.asset)
        .await?;
    let (driver_owned, custom_type) = resolve_exec_driver_kind(
        st.backend.as_ref(),
        token,
        &asset,
        input.driver_type.as_deref(),
    )
    .await?;
    let driver = driver_owned.as_str();

    let rules = st
        .backend
        .list_effective_policy_rules(token, &asset, driver)
        .await?;
    let eval_opts = PolicyEvalOptions {
        ai: input.ai,
        strict: input.strict,
        confirmed: input.confirmed,
    };

    let mut decision = match driver {
        "ssh" => policy::evaluate_shell_command(&input.command, &rules, eval_opts),
        "mysql" | "postgres" | "sqlite" => {
            policy::evaluate_sql_command(&input.command, &rules, eval_opts)
        }
        "redis" => policy::evaluate_redis_command(&input.command, &rules, eval_opts),
        "docker" => policy::evaluate_docker_command(&input.command, &rules, eval_opts),
        "s3" => policy::evaluate_s3_command(&input.command, &rules, eval_opts),
        "elasticsearch" => policy::evaluate_es_command(&input.command, &rules, eval_opts),
        _ => generic::evaluate_generic_http_command(&input.command, &rules, eval_opts),
    };

    let acct_settings = if input.ai || asset.config.approval_mode != ApprovalMode::Default {
        st.backend.get_account_ops_settings(token).await?
    } else {
        AccountOpsSettings::default()
    };

    // Account-level 3-tier AI Skill Human Review Gate (`none` | `risk` | `all`),
    // applied uniformly across ALL Ops drivers (SSH, DBs, Redis, Docker, S3, ES, HTTP).
    let ssh_review_mode = input.ai.then_some(acct_settings.ssh_skill_review_mode);
    let trimmed_risk_reason = sanitize_risk_reason(input.risk_reason.as_deref());
    let review_flags = apply_skill_review_mode(
        &mut decision,
        driver,
        acct_settings.ssh_skill_review_mode,
        input.command.trim(),
        input.ai,
        input.strict,
        input.confirmed,
        input.review_requested,
        trimmed_risk_reason.as_deref(),
    );

    let mut approval_source: Option<String> = None;

    match decision.clone() {
        PolicyDecision::Deny {
            source: pol_src,
            reason,
            matched_rule,
        } => {
            let detail = json!({
                "source": source,
                "driver": driver,
                "assetName": asset.name,
                "command": truncate_for_audit(&input.command, 300),
                "decision": "deny",
                "policySource": pol_src,
                "matchedRule": matched_rule,
                "reason": reason,
            })
            .to_string();
            let _ = st
                .backend
                .record_ops_audit(token, "ops.exec.denied", Some(&asset.id), &detail)
                .await;
            return Ok(UnifiedExecResponse {
                ok: false,
                status: "policy_blocked".to_owned(),
                code: Some("POLICY_BLOCKED".to_owned()),
                needs_authorization: None,
                denied_by_user: None,
                approval_source: None,
                asset_id: asset.id,
                asset_name: asset.name,
                driver: driver.to_owned(),
                duration_ms: started.elapsed().as_millis() as u64,
                decision: Some(decision),
                exit_code: None,
                stdout: None,
                stderr: None,
                query_result: None,
                data: None,
                error: Some(reason),
                auth_command: None,
                dial_origin: Some(st.backend.dial_origin().to_owned()),
            });
        }
        PolicyDecision::NeedConfirm { .. } => {
            match resolve_need_confirm_gate(
                st,
                token,
                &asset,
                &acct_settings,
                driver,
                &input.command,
                &mut decision,
                &source,
                input.wait_for_approval,
                input.approval_timeout_secs,
                ssh_review_mode,
                review_flags,
                true,
            )
            .await?
            {
                NeedConfirmOutcome::Allowed {
                    approval_source: resolved_src,
                } => {
                    approval_source = resolved_src;
                }
                NeedConfirmOutcome::Blocked(blk) => {
                    return Ok(UnifiedExecResponse {
                        ok: false,
                        status: blk.status,
                        code: blk.code,
                        needs_authorization: blk.needs_authorization,
                        denied_by_user: blk.denied_by_user,
                        approval_source: blk.approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: driver.to_owned(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        decision: Some(decision),
                        exit_code: None,
                        stdout: None,
                        stderr: None,
                        query_result: None,
                        data: None,
                        error: Some(blk.error),
                        auth_command: blk.auth_command,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    });
                }
            }
        }
        PolicyDecision::Allow { .. } => {}
    }

    // Execute against driver
    match driver {
        "ssh" => {
            let timeout = input.timeout_secs.unwrap_or(30).clamp(1, 180);
            let cmd = input.command.clone();
            let exec_res = with_cached_ssh_pub(st, token, &asset, |sess| {
                let c = cmd.clone();
                async move { ssh::exec_command(&sess, &c, timeout).await }
            })
            .await;

            match exec_res {
                Ok(res) => {
                    let detail = json!({
                        "source": source,
                        "driver": "ssh",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "exitCode": res.exit_code,
                        "durationMs": res.elapsed_ms,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.ssh", Some(&asset.id), &detail)
                        .await;
                    Ok(UnifiedExecResponse {
                        ok: res.exit_code == 0,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: "ssh".to_owned(),
                        duration_ms: res.elapsed_ms,
                        decision: Some(decision),
                        exit_code: Some(res.exit_code),
                        stdout: Some(res.stdout),
                        stderr: Some(res.stderr),
                        query_result: None,
                        data: None,
                        error: None,
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = err.to_string();
                    let detail = json!({
                        "source": source,
                        "driver": "ssh",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(err)
                }
            }
        }
        "mysql" | "postgres" | "sqlite" => {
            let db_id = DbDriverId::parse(driver).unwrap_or(DbDriverId::Mysql);
            let drv = driver::get_sql_driver::<B>(db_id);
            let max_rows = input.max_rows.unwrap_or(500).clamp(1, 5000);
            let ctx = DbExecContext {
                backend: st.backend.as_ref(),
                drivers: &st.drivers,
                token,
                asset: &asset,
            };
            let qres = drv
                .execute_sql(ctx, input.database.as_deref(), &input.command, max_rows)
                .await;
            match qres {
                Ok(res) => {
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "database": res.database,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "rowsReturned": res.rows.len(),
                        "rowsAffected": res.rows_affected,
                        "durationMs": res.elapsed_ms,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(
                            token,
                            &format!("ops.exec.{driver}"),
                            Some(&asset.id),
                            &detail,
                        )
                        .await;
                    Ok(UnifiedExecResponse {
                        ok: true,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: driver.to_owned(),
                        duration_ms: res.elapsed_ms,
                        decision: Some(decision),
                        exit_code: Some(0),
                        stdout: None,
                        stderr: None,
                        query_result: Some(res),
                        data: None,
                        error: None,
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = err.to_string();
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(err)
                }
            }
        }
        "redis" => {
            let db_opt = match input
                .database
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => Some(raw.parse::<i64>().map_err(|_| {
                    OpsError::Validation(format!("Redis --db 必须为 0-15 整数，收到 `{raw}`"))
                })?),
                None => None,
            };
            let cmd_str = input.command.clone();
            let res = with_cached_redis(st, token, &asset, db_opt, |mut conn, _| {
                let c = cmd_str.clone();
                async move { redis_driver::execute_command(&mut conn, &c).await }
            })
            .await;
            match res {
                Ok(r) => {
                    let elapsed = started.elapsed().as_millis() as u64;
                    let detail = json!({
                        "source": source,
                        "driver": "redis",
                        "assetName": asset.name,
                        "db": db_opt,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "durationMs": elapsed,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.redis", Some(&asset.id), &detail)
                        .await;
                    Ok(UnifiedExecResponse {
                        ok: true,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: "redis".to_owned(),
                        duration_ms: elapsed,
                        decision: Some(decision),
                        exit_code: Some(0),
                        stdout: Some(r.text),
                        stderr: None,
                        query_result: None,
                        data: Some(r.json),
                        error: None,
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = err.to_string();
                    let detail = json!({
                        "source": source,
                        "driver": "redis",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(err)
                }
            }
        }
        "docker" => {
            let dialed = st
                .drivers
                .dial_docker_endpoint(st.backend.as_ref(), token, &asset, None)
                .await?;
            let exec_out: OpsResult<(String, Option<String>, Option<Value>, i32)> =
                if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
                    let ssh_asset = st.backend.resolve_asset(token, ssh_id).await?;
                    let words = redis_driver::split_redis_args(&input.command)?;
                    let eff = if words[0].eq_ignore_ascii_case("docker") && words.len() > 1 {
                        &words[1..]
                    } else {
                        &words[..]
                    };
                    let escaped_args: Vec<String> = eff
                        .iter()
                        .map(|w| format!("'{}'", w.replace('\'', "'\\''")))
                        .collect();
                    let full_cmd = format!("docker {}", escaped_args.join(" "));
                    let timeout = input.timeout_secs.unwrap_or(30).clamp(1, 180);
                    let r = with_cached_ssh_pub(st, token, &ssh_asset, |sess| {
                        let c = full_cmd.clone();
                        async move { ssh::exec_command(&sess, &c, timeout).await }
                    })
                    .await?;
                    Ok((r.stdout, Some(r.stderr), None, r.exit_code))
                } else {
                    let (text, val) =
                        docker::execute_api_command(&dialed.endpoint, &input.command).await?;
                    Ok((text, None, Some(val), 0))
                };

            match exec_out {
                Ok((stdout, stderr, data, exit_code)) => {
                    let elapsed = started.elapsed().as_millis() as u64;
                    let detail = json!({
                        "source": source,
                        "driver": "docker",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "exitCode": exit_code,
                        "durationMs": elapsed,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.docker", Some(&asset.id), &detail)
                        .await;
                    Ok(UnifiedExecResponse {
                        ok: exit_code == 0,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: "docker".to_owned(),
                        duration_ms: elapsed,
                        decision: Some(decision),
                        exit_code: Some(exit_code),
                        stdout: Some(stdout),
                        stderr,
                        query_result: None,
                        data,
                        error: None,
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = err.to_string();
                    let detail = json!({
                        "source": source,
                        "driver": "docker",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(err)
                }
            }
        }
        "s3" => {
            let cfg =
                OpsDriverRegistry::resolve_s3_config_async(st.backend.as_ref(), token, &asset, None)
                    .await?;
            let res = s3::execute_s3_command(
                &st.drivers,
                st.backend.as_ref(),
                token,
                &asset,
                &cfg,
                &input.command,
            )
            .await;
            match res {
                Ok(r) => {
                    let detail = json!({
                        "source": source,
                        "driver": "s3",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "viaTunnel": r.via_tunnel,
                        "durationMs": r.elapsed_ms,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.s3", Some(&asset.id), &detail)
                        .await;
                    Ok(UnifiedExecResponse {
                        ok: true,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: "s3".to_owned(),
                        duration_ms: r.elapsed_ms,
                        decision: Some(decision),
                        exit_code: Some(0),
                        stdout: Some(r.stdout),
                        stderr: None,
                        query_result: None,
                        data: Some(r.data),
                        error: None,
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = s3::redact_s3_secrets(&err.to_string(), &cfg);
                    let detail = json!({
                        "source": source,
                        "driver": "s3",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(err)
                }
            }
        }
        "elasticsearch" => {
            let cfg = OpsDriverRegistry::resolve_elasticsearch_config_async(
                st.backend.as_ref(),
                token,
                &asset,
                None,
            )
            .await?;
            let parsed_es = elasticsearch::parse_es_command(&input.command)?;
            let path_only = parsed_es
                .path_and_query
                .split('?')
                .next()
                .unwrap_or(&parsed_es.path_and_query);
            if cfg.read_only && !policy::is_es_readonly_method_path(&parsed_es.method, path_only) {
                let msg = "当前 Elasticsearch 资产已开启只读保护模式，禁止执行写入或变更操作".to_owned();
                let detail = json!({
                    "source": source,
                    "driver": "elasticsearch",
                    "assetName": asset.name,
                    "command": truncate_for_audit(&input.command, 300),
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
            let res = elasticsearch::execute_es_command(
                &st.drivers,
                st.backend.as_ref(),
                token,
                &asset,
                &cfg,
                &input.command,
                input.timeout_secs,
            )
            .await;
            match res {
                Ok(r) => {
                    let detail = json!({
                        "source": source,
                        "driver": "elasticsearch",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "viaTunnel": r.via_tunnel,
                        "durationMs": r.elapsed_ms,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(
                            token,
                            "ops.exec.elasticsearch",
                            Some(&asset.id),
                            &detail,
                        )
                        .await;
                    Ok(UnifiedExecResponse {
                        ok: true,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: "elasticsearch".to_owned(),
                        duration_ms: r.elapsed_ms,
                        decision: Some(decision),
                        exit_code: Some(0),
                        stdout: Some(r.stdout),
                        stderr: None,
                        query_result: None,
                        data: Some(r.data),
                        error: None,
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = elasticsearch::redact_es_secrets(&err.to_string(), &cfg);
                    let detail = json!({
                        "source": source,
                        "driver": "elasticsearch",
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 300),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(OpsError::DriverQuery(msg))
                }
            }
        }
        _ => {
            let timeout = input.timeout_secs.unwrap_or(20).clamp(1, 120);
            let res = generic::execute_custom_http(
                &st.drivers,
                st.backend.as_ref(),
                token,
                &asset,
                custom_type.as_ref(),
                &input.command,
                timeout,
            )
            .await;
            match res {
                Ok(http_res) => {
                    let ok = http_res.status_code < 400;
                    // Audit ONLY sanitized URL + method + status (never injected secrets)
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "method": http_res.method,
                        "url": http_res.url,
                        "statusCode": http_res.status_code,
                        "viaTunnel": http_res.via_tunnel,
                        "decision": approval_source.as_deref().unwrap_or("allow"),
                        "approvalSource": approval_source,
                        "durationMs": http_res.elapsed_ms,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.custom", Some(&asset.id), &detail)
                        .await;
                    Ok(UnifiedExecResponse {
                        ok,
                        status: "executed".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source,
                        asset_id: asset.id,
                        asset_name: asset.name,
                        driver: driver.to_owned(),
                        duration_ms: http_res.elapsed_ms,
                        decision: Some(decision),
                        exit_code: Some(if ok { 0 } else { 1 }),
                        stdout: Some(http_res.body_text),
                        stderr: None,
                        query_result: None,
                        data: Some(json!({
                            "method": http_res.method,
                            "url": http_res.url,
                            "statusCode": http_res.status_code,
                            "viaTunnel": http_res.via_tunnel,
                            "bodyJson": http_res.body_json,
                        })),
                        error: if ok {
                            None
                        } else {
                            Some(format!("HTTP {}", http_res.status_code))
                        },
                        auth_command: None,
                        dial_origin: Some(st.backend.dial_origin().to_owned()),
                    })
                }
                Err(err) => {
                    let msg = err.to_string();
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "command": truncate_for_audit(&input.command, 200),
                        "decision": "allow",
                        "error": truncate_for_audit(&msg, 240),
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(token, "ops.exec.error", Some(&asset.id), &detail)
                        .await;
                    Err(err)
                }
            }
        }
    }
}

async fn ops_unified_exec<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(mut input): Json<UnifiedExecInput>,
) -> Response {
    let dial_origin = st.backend.dial_origin();
    let res: OpsResult<UnifiedExecResponse> = async {
        let token = extract_token_pub(&headers, None)?;
        if has_ai_header(&headers) {
            input.ai = true;
        }
        run_single_unified_exec(&st, &token, input).await
    }
    .await;
    match res {
        Ok(resp) => {
            let status_code = if resp.denied_by_user == Some(true) || resp.status == "user_denied" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::OK
            };
            (status_code, Json(resp)).into_response()
        }
        Err(err) => err.into_response_with_dial_origin(dial_origin),
    }
}

// ── Unified Concurrent Batch ───────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedBatchItemInput {
    pub asset: String,
    #[serde(default, rename = "type")]
    pub driver_type: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    pub command: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub review_requested: bool,
    #[serde(default)]
    pub risk_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedBatchInput {
    pub items: Vec<UnifiedBatchItemInput>,
    #[serde(default)]
    pub ai: bool,
    #[serde(default)]
    pub strict: bool,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default = "default_wait_for_approval")]
    pub wait_for_approval: bool,
    #[serde(default)]
    pub approval_timeout_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedBatchResponse {
    pub ok: bool,
    pub total: usize,
    pub succeeded: usize,
    pub blocked: usize,
    pub failed: usize,
    pub dial_origin: String,
    pub results: Vec<UnifiedExecResponse>,
}

async fn ops_unified_batch<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(mut input): Json<UnifiedBatchInput>,
) -> Response {
    let dial_origin = st.backend.dial_origin();
    let res: OpsResult<UnifiedBatchResponse> = async {
        let token = extract_token_pub(&headers, None)?;
        if has_ai_header(&headers) {
            input.ai = true;
        }
        if input.items.is_empty() {
            return Err(OpsError::Validation("batch items 不能为空".to_owned()));
        }
        if input.items.len() > 32 {
            return Err(OpsError::Validation(
                "单次 batch 最多支持 32 条并发任务".to_owned(),
            ));
        }

        let mut handles = Vec::with_capacity(input.items.len());
        for item in input.items {
            let st_c = st.clone();
            let tok_c = token.clone();
            let ai = input.ai;
            let strict = input.strict;
            let confirmed = input.confirmed;
            let src = input.source.clone();
            let wait_for_approval = input.wait_for_approval;
            let approval_timeout_secs = input.approval_timeout_secs;
            handles.push(tokio::spawn(async move {
                let asset_label = item.asset.clone();
                let driver_label = item.driver_type.clone().unwrap_or_default();
                match run_single_unified_exec(
                    &st_c,
                    &tok_c,
                    UnifiedExecInput {
                        asset: item.asset,
                        driver_type: item.driver_type,
                        database: item.database,
                        command: item.command,
                        timeout_secs: item.timeout_secs,
                        max_rows: Some(200),
                        ai,
                        strict,
                        confirmed,
                        source: src,
                        wait_for_approval,
                        approval_timeout_secs,
                        review_requested: item.review_requested,
                        risk_reason: item.risk_reason,
                    },
                )
                .await
                {
                    Ok(r) => r,
                    Err(e) => UnifiedExecResponse {
                        ok: false,
                        status: "error".to_owned(),
                        code: None,
                        needs_authorization: None,
                        denied_by_user: None,
                        approval_source: None,
                        asset_id: String::new(),
                        asset_name: asset_label,
                        driver: driver_label,
                        duration_ms: 0,
                        decision: None,
                        exit_code: None,
                        stdout: None,
                        stderr: None,
                        query_result: None,
                        data: None,
                        error: Some(e.to_string()),
                        auth_command: None,
                        dial_origin: Some(st_c.backend.dial_origin().to_owned()),
                    },
                }
            }));
        }

        let mut results = Vec::with_capacity(handles.len());
        for h in handles {
            match h.await {
                Ok(r) => results.push(r),
                Err(e) => results.push(UnifiedExecResponse {
                    ok: false,
                    status: "error".to_owned(),
                    code: None,
                    needs_authorization: None,
                    denied_by_user: None,
                    approval_source: None,
                    asset_id: String::new(),
                    asset_name: String::new(),
                    driver: String::new(),
                    duration_ms: 0,
                    decision: None,
                    exit_code: None,
                    stdout: None,
                    stderr: None,
                    query_result: None,
                    data: None,
                    error: Some(format!("并发任务异常: {e}")),
                    auth_command: None,
                    dial_origin: Some(dial_origin.to_owned()),
                }),
            }
        }

        let total = results.len();
        let succeeded = results.iter().filter(|r| r.ok).count();
        let blocked = results
            .iter()
            .filter(|r| {
                matches!(
                    r.status.as_str(),
                    "policy_blocked" | "needs_authorization" | "needs_tty" | "user_denied"
                )
            })
            .count();
        let failed = total.saturating_sub(succeeded).saturating_sub(blocked);

        Ok(UnifiedBatchResponse {
            ok: succeeded == total,
            total,
            succeeded,
            blocked,
            failed,
            dial_origin: dial_origin.to_owned(),
            results,
        })
    }
    .await;
    match res {
        Ok(batch) => Json(batch).into_response(),
        Err(err) => err.into_response_with_dial_origin(dial_origin),
    }
}

// ── Isolated `cp` Policy Gate ──────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpCheckInput {
    pub asset: String,
    /// `"read"` | `"write"`
    pub direction: String,
    pub path: String,
    #[serde(default)]
    pub ai: bool,
    #[serde(default)]
    pub strict: bool,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default = "default_wait_for_approval")]
    pub wait_for_approval: bool,
    #[serde(default)]
    pub approval_timeout_secs: Option<u64>,
    #[serde(default)]
    pub review_requested: bool,
    #[serde(default)]
    pub risk_reason: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CpCheckResponse {
    pub ok: bool,
    pub status: String,
    pub asset_id: String,
    pub asset_name: String,
    pub normalized_path: String,
    pub decision: PolicyDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denied_by_user: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_command: Option<String>,
}

async fn ops_cp_check<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(mut input): Json<CpCheckInput>,
) -> OpsResult<Json<CpCheckResponse>> {
    let token = extract_token_pub(&headers, None)?;
    if has_ai_header(&headers) {
        input.ai = true;
    }
    let source = input
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if input.ai { "ai" } else { "cli" })
        .to_owned();
    let asset = st
        .backend
        .resolve_asset_by_ref(&token, &input.asset)
        .await?;
    let norm_path = ssh::normalize_sftp_path(&input.path)?;
    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, "sftp")
        .await?;
    let mut decision = policy::evaluate_cp_operation(
        &input.direction,
        &norm_path,
        &rules,
        PolicyEvalOptions {
            ai: input.ai,
            strict: input.strict,
            confirmed: input.confirmed,
        },
    );
    let subject = format!("cp:{}:{}", input.direction, norm_path);
    let acct_settings = if input.ai || asset.config.approval_mode != ApprovalMode::Default {
        st.backend.get_account_ops_settings(&token).await?
    } else {
        AccountOpsSettings::default()
    };
    let ssh_review_mode = input.ai.then_some(acct_settings.ssh_skill_review_mode);
    let trimmed_risk_reason = sanitize_risk_reason(input.risk_reason.as_deref());
    let review_flags = apply_skill_review_mode(
        &mut decision,
        "sftp",
        acct_settings.ssh_skill_review_mode,
        &subject,
        input.ai,
        input.strict,
        input.confirmed,
        input.review_requested,
        trimmed_risk_reason.as_deref(),
    );

    let (ok, status, denied_by_user, approval_source, error, auth_command) = match &decision {
        PolicyDecision::Allow { .. } => (true, "allowed".to_owned(), None, None, None, None),
        PolicyDecision::Deny { reason, .. } => (
            false,
            "policy_blocked".to_owned(),
            None,
            None,
            Some(reason.clone()),
            None,
        ),
        PolicyDecision::NeedConfirm { .. } => {
            match resolve_need_confirm_gate(
                &st,
                &token,
                &asset,
                &acct_settings,
                "sftp",
                &subject,
                &mut decision,
                &source,
                input.wait_for_approval,
                input.approval_timeout_secs,
                ssh_review_mode,
                review_flags,
                false,
            )
            .await?
            {
                NeedConfirmOutcome::Allowed { approval_source } => {
                    (true, "allowed".to_owned(), None, approval_source, None, None)
                }
                NeedConfirmOutcome::Blocked(blk) => (
                    false,
                    blk.status,
                    blk.denied_by_user,
                    blk.approval_source,
                    Some(blk.error),
                    blk.auth_command,
                ),
            }
        }
    };

    let detail = json!({
        "source": source,
        "assetName": asset.name,
        "direction": input.direction,
        "path": norm_path,
        "decision": status,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.cp.check", Some(&asset.id), &detail)
        .await;

    Ok(Json(CpCheckResponse {
        ok,
        status,
        asset_id: asset.id,
        asset_name: asset.name,
        normalized_path: norm_path,
        decision,
        denied_by_user,
        approval_source,
        error,
        auth_command,
    }))
}

// ── Self-Documentation (`help <target>`) ───────────────────────────────────

async fn ops_help<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(target): Path<String>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let key = target.trim().to_ascii_lowercase();
    if key == "drivers" {
        let mut drivers: Vec<Value> = driver::list_driver_descriptors()
            .into_iter()
            .filter_map(|d| serde_json::to_value(d).ok())
            .collect();
        if let Ok(custom_types) = st.backend.list_custom_types(&token).await {
            for ct in &custom_types {
                drivers.push(custom_type_to_driver_json(ct));
            }
        }
        return Ok(Json(json!({
            "ok": true,
            "targetKind": "drivers",
            "drivers": drivers,
        })));
    }
    if let Some(mut doc) = builtin_help_doc(&key) {
        if let Ok(acct_settings) = st.backend.get_account_ops_settings(&token).await
            && let Some(obj) = doc.as_object_mut()
        {
            obj.insert(
                "sshSkillReviewMode".to_owned(),
                json!(acct_settings.ssh_skill_review_mode.as_str()),
            );
            obj.insert(
                "opsSkillReviewMode".to_owned(),
                json!(acct_settings.ssh_skill_review_mode.as_str()),
            );
            obj.insert("reviewAppliesToAllDrivers".to_owned(), json!(true));
        }
        return Ok(Json(doc));
    }

    // Check user-defined custom asset type (`ops_custom_types`)
    if generic::validate_custom_type_slug(&key).is_ok()
        && let Ok(Some(ct)) = st.backend.get_custom_type(&token, &key).await
    {
        return Ok(Json(json!({
            "ok": true,
            "targetKind": "custom_type",
            "type": ct.slug,
            "title": ct.name,
            "summary": if ct.description.is_empty() {
                format!("自定义 HTTP 运维类型 `{}`（宿主机安全注入凭据，不向 AI 暴露明文密钥）", ct.name)
            } else {
                ct.description.clone()
            },
            "defaultBaseUrl": ct.default_base_url,
            "syntax": format!("linkctl exec <asset> --type {} [--ai] -- \"<METHOD> <RELATIVE_PATH> [JSON_BODY]\"", ct.slug),
            "fields": ct.fields,
            "injections": ct.injections,
            "docsMarkdown": ct.docs_markdown,
            "examples": [
                format!("linkctl exec <asset> --type {} --ai -- \"GET /api/health\"", ct.slug),
                format!("linkctl policy allow <asset> --type {} -- 'POST /api/*'", ct.slug),
            ],
            "policy": "默认放行只读 GET/HEAD/OPTIONS；非只读 POST/PUT/PATCH/DELETE 在 --ai/--strict 下需配置 Allow 规则；路径必须为 `/` 开头的相对路径，注入密钥永不回显。",
        })));
    }

    // Otherwise resolve as a concrete asset reference and return tailored contract
    let asset = st.backend.resolve_asset_by_ref(&token, &target).await?;
    let mut drivers: Vec<String> = Vec::new();
    if asset.has_host_node {
        drivers.push("node".to_owned());
    }
    if asset.config.ssh.is_some()
        || matches!(
            asset.kind,
            AssetKind::Ssh | AssetKind::Server | AssetKind::Nas | AssetKind::Router | AssetKind::Edge
        )
    {
        drivers.push("ssh".to_owned());
    }
    if asset.config.mysql.is_some() || asset.kind == AssetKind::Mysql {
        drivers.push("mysql".to_owned());
    }
    if asset.config.postgres.is_some() || asset.kind == AssetKind::Postgres {
        drivers.push("postgres".to_owned());
    }
    if asset.config.sqlite.is_some() || asset.kind == AssetKind::Sqlite {
        drivers.push("sqlite".to_owned());
    }
    if asset.config.redis.is_some() || asset.kind == AssetKind::Redis {
        drivers.push("redis".to_owned());
    }
    if asset.config.docker.is_some() || asset.kind == AssetKind::Docker {
        drivers.push("docker".to_owned());
    }
    if asset.config.s3.is_some() || asset.kind == AssetKind::S3 {
        drivers.push("s3".to_owned());
    }
    if asset.config.elasticsearch.is_some() || asset.kind == AssetKind::Elasticsearch {
        drivers.push("elasticsearch".to_owned());
    }
    if asset.config.custom.is_some() || matches!(asset.kind, AssetKind::Http | AssetKind::Custom) {
        let slug = asset
            .config
            .custom
            .as_ref()
            .map(|c| c.type_slug.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && !matches!(s.as_str(), "http" | "custom" | "generic"))
            .unwrap_or_else(|| "generic".to_owned());
        drivers.push(slug);
    }
    let primary = resolve_exec_driver_kind(st.backend.as_ref(), &token, &asset, None)
        .await
        .ok()
        .map(|(d, _)| d);
    let examples: Vec<String> = [
        primary
            .as_deref()
            .map(|d| format!("linkctl exec {} --type {d} -- <command>", asset.name)),
        if drivers.iter().any(|d| d == "ssh") {
            Some(format!("linkctl cp {}:/var/log/app.log ./app.log", asset.name))
        } else {
            None
        },
        Some(format!("linkctl policy show {}", asset.name)),
    ]
    .into_iter()
    .flatten()
    .collect();
    Ok(Json(json!({
        "ok": true,
        "targetKind": "asset",
        "asset": {
            "id": asset.id,
            "name": asset.name,
            "alias": asset.alias,
            "kind": asset.kind.as_str(),
            "online": asset.online,
            "hasHostNode": asset.has_host_node,
            "virtualIp": asset.virtual_ip,
            "targetHost": asset.target_host,
            "targetPort": asset.target_port,
            "groups": asset.groups.iter().map(|(_, n)| n).collect::<Vec<_>>(),
            "supportedDrivers": drivers,
            "defaultOpsDriver": primary,
            "proxyChainHops": asset.config.proxy_chain.len(),
        },
        "examples": examples,
    })))
}

fn builtin_help_doc(kind: &str) -> Option<Value> {
    if kind == "drivers" {
        return Some(json!({
            "ok": true,
            "targetKind": "drivers",
            "drivers": driver::list_driver_descriptors(),
        }));
    }
    let (title, summary, syntax, examples, policy_notes) = match kind {
        "ssh" | "host" => (
            "SSH / Linux & Unix Host",
            "在远端主机执行 Shell 命令（自动走直连或 PeerLink 加密隧道，复用跳板机与凭据库）",
            "linkctl exec <asset> --type ssh [--ai] [--review --risk-reason \"<原因>\"] [--timeout 30] -- <shell_command>",
            vec![
                "linkctl exec web-01 --type ssh -- \"uptime && df -h\"",
                "linkctl exec web-01 --type ssh -- \"tail -n 100 /var/log/nginx/error.log\"",
                "linkctl exec web-01 --type ssh --ai --review --risk-reason \"重启生产 Nginx 服务\" -- \"systemctl restart nginx\"",
                "linkctl ssh web-01   # 打开交互式终端",
            ],
            "支持控制台三档 SSH Skill 人工审核策略（none 无审核 / risk 智能风险审核 / all 全审核）；智能体判断命令有风险时可主动附带 --review --risk-reason 触发人工审核弹窗；硬护栏始终阻断 rm -rf /、mkfs、dd 覆盖设备及混淆执行。",
        ),
        "mysql" => (
            "MySQL Database",
            "通过直连或 PeerLink 加密隧道执行 MySQL 查询与管理语句",
            "linkctl exec <asset> --type mysql [--db <database>] [--ai] -- \"<SQL>\"",
            vec![
                "linkctl exec prod-mysql --type mysql -- \"SHOW DATABASES\"",
                "linkctl exec prod-mysql --type mysql --db app -- \"SELECT status, COUNT(*) FROM orders GROUP BY status\"",
            ],
            "默认放行 SELECT/SHOW/DESCRIBE/EXPLAIN；硬护栏无条件拦截 DROP DATABASE、TRUNCATE、无 WHERE 的 DELETE/UPDATE；--ai 下写操作需配置如 `UPDATE *` / `INSERT *` 放行规则。",
        ),
        "postgres" | "postgresql" | "pg" => (
            "PostgreSQL Database",
            "通过直连或 PeerLink 加密隧道执行 PostgreSQL 多库查询与事务操作",
            "linkctl exec <asset> --type postgres [--db <database>] [--ai] -- \"<SQL>\"",
            vec![
                "linkctl exec prod-pg --type postgres -- \"SELECT datname FROM pg_database WHERE datistemplate = false\"",
                "linkctl exec prod-pg --type postgres --db app -- \"SELECT COUNT(*) FROM users\"",
            ],
            "默认放行 SELECT/SHOW/EXPLAIN；硬护栏无条件拦截 DROP DATABASE、TRUNCATE、无 WHERE 的 DELETE/UPDATE；--ai 下写操作需配置 Allow 规则。",
        ),
        "sqlite" | "sqlite3" => (
            "SQLite Database (Local / SSH Remote)",
            "查询与编辑本地 SQLite 或 SSH 远端主机上的 SQLite 文件（远端自动经 SFTP 拉取缓存，写操作自动回传）",
            "linkctl exec <asset> --type sqlite [--ai] -- \"<SQL>\"",
            vec![
                "linkctl exec edge-db --type sqlite -- \"SELECT name FROM sqlite_master WHERE type='table'\"",
                "linkctl exec edge-db --type sqlite -- \"SELECT * FROM config LIMIT 20\"",
            ],
            "默认放行只读 SELECT/PRAGMA/EXPLAIN；硬护栏拦截 DROP/TRUNCATE 及无 WHERE 的 DELETE/UPDATE；写操作对 SSH Remote SQLite 会自动经 SFTP 回写远端文件。",
        ),
        "redis" => (
            "Redis Key-Value Store",
            "执行 Redis 命令与键值巡检（复用长连接 MultiplexedConnection，自动走直连或 PeerLink 加密隧道）",
            "linkctl exec <asset> --type redis [--db <0-15>] [--ai] -- \"<REDIS_CMD>\"",
            vec![
                "linkctl exec cache-01 --type redis -- \"INFO server\"",
                "linkctl exec cache-01 --type redis --db 0 -- \"SCAN 0 MATCH session:* COUNT 50\"",
                "linkctl exec cache-01 --type redis -- \"GET app:feature_flags\"",
            ],
            "默认放行只读命令（PING/GET/MGET/HGETALL/SCAN/TTL/INFO/DBSIZE/CONFIG GET 等）；硬护栏禁止 FLUSHALL/FLUSHDB/SHUTDOWN/DEBUG/EVAL/ACL 及 AI 执行 KEYS *；--ai 下 SET/DEL/EXPIRE 需配置 Allow 规则。",
        ),
        "docker" => (
            "Docker Engine",
            "管理 Docker 容器与镜像（支持 Unix Socket、TCP/PeerLink 隧道或 SSH 代理执行）",
            "linkctl exec <asset> --type docker [--ai] -- \"<SUBCOMMAND>\"",
            vec![
                "linkctl exec prod-docker --type docker -- \"ps -a\"",
                "linkctl exec prod-docker --type docker -- \"logs --tail 100 api\"",
                "linkctl exec prod-docker --type docker -- \"images\"",
            ],
            "默认放行只读命令（ps/images/logs/stats/inspect/info/version/top）；硬护栏禁止 docker system prune；--ai 下 start/stop/restart/rm 需配置 Allow 规则。",
        ),
        "s3" | "oss" | "cos" | "minio" | "r2" => (
            "S3-Compatible Object Storage",
            "通过 AWS Signature Version 4 与统一代理链管理 S3 / MinIO / Cloudflare R2 / OSS / COS / TOS 对象存储",
            "linkctl exec <asset> --type s3 [--ai] -- \"<buckets|ls|stat|cat|presign|put|rm> ...\"",
            vec![
                "linkctl exec prod-s3 --type s3 -- \"buckets\"",
                "linkctl exec prod-s3 --type s3 -- \"ls backups/2026/\"",
                "linkctl exec prod-s3 --type s3 -- \"cat backups/manifest.json\"",
                "linkctl exec prod-s3 --type s3 -- \"presign backups/db.tar.gz 900\"",
            ],
            "默认放行只读命令（buckets/ls/stat/head/cat）；硬护栏无条件阻断 `rm *` 及整桶通配符删除；--ai 下 put/rm/presign 需配置如 `rm <bucket>/*` 放行规则，密钥永不回显。",
        ),
        "elasticsearch" | "es" | "opensearch" => (
            "Elasticsearch / OpenSearch",
            "通过 HTTP/HTTPS 与统一代理链管理 Elasticsearch / OpenSearch 集群、索引与文档（支持 Basic / ApiKey / Bearer 与 tlsSkipVerify）",
            "linkctl exec <asset> --type es [--ai] -- \"<health|info|nodes|indices|shards|aliases|mapping|settings|count|search|sql|GET/POST/PUT/DELETE ...>\"",
            vec![
                "linkctl exec prod-es --type es -- \"health\"",
                "linkctl exec prod-es --type es -- \"indices logs-*\"",
                "linkctl exec prod-es --type es -- \"POST /logs-*/_search {\\\"size\\\":10}\"",
                "linkctl exec prod-es --type es -- \"sql SELECT * FROM orders LIMIT 10\"",
            ],
            "默认放行只读 GET/HEAD/OPTIONS 及只读 POST（_search/_msearch/_count/_explain/_sql/_analyze/_mget）；硬护栏无条件阻断 DELETE /*、通配符删除、_all/_delete_by_query 及集群节点关停；--ai 下写操作需配置如 `PUT /<index>*` 放行规则，凭据永不回显。",
        ),
        "http" | "custom" | "generic" => (
            "Generic / Custom HTTP API",
            "通过统一代理链（PeerLink/SSH/SOCKS5）与宿主机模板凭据注入（authtmpl）调用私有 HTTP/REST API",
            "linkctl exec <asset> --type <http|custom_slug> [--ai] -- \"<METHOD> <RELATIVE_PATH> [BODY]\"",
            vec![
                "linkctl exec grafana-ops --type grafana-api --ai -- \"GET /api/health\"",
                "linkctl exec internal-api --type http --ai -- \"GET /v1/status\"",
            ],
            "默认放行 GET/HEAD/OPTIONS；POST/PUT/PATCH/DELETE 在 --ai/--strict 下需配置 Allow 规则；强制相对路径 `/` 且宿主机注入密钥永不回显。",
        ),
        "node" => (
            "MoraLink Node (PeerLink sys.exec)",
            "对装有 astmora-node 的在线设备经 PeerLink 端到端加密通道直接执行系统命令",
            "linkctl exec <asset> --type node [--ai] -- <program> [args...]",
            vec![
                "linkctl exec dev-pc --type node --ai -- uname -a",
                "linkctl invoke dev-pc node.status --ai --pretty",
            ],
            "受目标节点本机主权锁（allow_ai_agent）与服务端能力票据双重约束。",
        ),
        "cp" | "sftp" => (
            "Unified File Transfer (SFTP)",
            "在本地文件系统与 SSH 资产之间（或两台 SSH 资产之间）双向安全传输文件",
            "linkctl cp <src> <dst> [--ai]",
            vec![
                "linkctl cp web-01:/var/log/nginx/error.log ./error.log",
                "linkctl cp ./app.conf web-01:/etc/myapp/app.conf",
                "linkctl cp staging:/tmp/dump.sql prod:/tmp/dump.sql",
            ],
            "独立策略面 `cp:read:<glob>` / `cp:write:<glob>`，Shell 规则永不放行文件拷贝，反之亦然。",
        ),
        "batch" => (
            "Parallel Multi-Asset Batch",
            "跨多台主机与数据库并发执行只读诊断或已授权命令，返回结构化 JSON",
            "linkctl batch '<type>:<asset>:<cmd>' ...  或  echo '{\"items\":[...]}' | linkctl batch --json",
            vec![
                "linkctl batch 'ssh:web-01:uptime && free -h' 'mysql:prod-mysql:SELECT 1'",
            ],
            "每条子任务独立走类型断言、策略裁决与审计记录。",
        ),
        "policy" => (
            "Scoped Ops Policy Management",
            "查看与管理资产 / 分组 / 全局 Allow & Deny 策略规则（写操作强制要求人类交互终端 TTY）",
            "linkctl policy show <asset|--group <g>|--global> | allow|deny <target> [--type <t>] -- <pattern>",
            vec![
                "linkctl policy show web-01",
                "linkctl policy allow web-01 --type ssh -- 'systemctl restart nginx'",
                "linkctl policy allow web-01 --type sftp -- 'cp:write:/etc/myapp/*'",
                "linkctl policy rm <rule_id>",
            ],
            "Deny 永远优先于 Allow；若新增 Allow 被既有 Deny 遮蔽将拒绝写入并提示具体遮蔽规则；非 TTY 环境执行写规则返回 exit 3 + NEEDS TTY。",
        ),
        "desktop" => (
            "Desktop GUI Control",
            "对在线 Windows/Linux 桌面设备执行状态查看、截屏、UIA 语义树点击、键鼠输入与剪贴板读写",
            "linkctl desktop <asset> status|screen|ui|input|clipboard [--ai]",
            vec![
                "linkctl desktop win-pc status --ai",
                "linkctl desktop win-pc screen --save /tmp/win.jpg --ai",
                "linkctl desktop win-pc ui snapshot --ai",
                "linkctl desktop win-pc ui click \"搜索\" --ai",
            ],
            "自动化操作请始终携带 `--ai` 并遵守人工接管优先级。",
        ),
        "phone" => (
            "Android Phone Automation",
            "对在线 Android 手机执行虚拟屏隔离运行、OCR/无障碍树感知、手势动作与系统控制",
            "linkctl phone <asset> status|screen|snapshot|action|steps|virtual|apps|app|url|notify [--ai]",
            vec![
                "linkctl list assets --type phone",
                "linkctl phone oppo status --ai",
                "linkctl phone oppo screen --display 2 --omit-image --ai",
            ],
            "若手机启用 `agentVirtualOnly`，请先通过 `virtual open <pkg>` 打开隔离虚拟屏并携带 `--display <id>`。",
        ),
        _ => return None,
    };

    Some(json!({
        "ok": true,
        "targetKind": "type",
        "type": kind,
        "title": title,
        "summary": summary,
        "syntax": syntax,
        "examples": examples,
        "policy": policy_notes,
    }))
}

// ── Policy CRUD Routes ─────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPoliciesQuery {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub global: Option<bool>,
    #[serde(default, rename = "type")]
    pub resource_kind: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyListResponse {
    pub ok: bool,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    pub rules: Vec<OpsPolicyRule>,
    pub shadowed_allows: Vec<ShadowedRuleNotice>,
}

async fn ops_list_policies<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Query(query): Query<ListPoliciesQuery>,
) -> OpsResult<Json<PolicyListResponse>> {
    let token = extract_token_pub(&headers, None)?;
    let kind_filter = match query.resource_kind.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(policy::normalize_policy_kind(raw)?),
        _ => None,
    };

    if let Some(asset_ref) = query.asset.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let asset = st.backend.resolve_asset_by_ref(&token, asset_ref).await?;
        let rules = st
            .backend
            .list_effective_policy_rules(&token, &asset, kind_filter.as_deref().unwrap_or(""))
            .await?;
        let shadowed = policy::find_shadowed_allows(&rules);
        return Ok(Json(PolicyListResponse {
            ok: true,
            scope: format!("asset:{}", asset.name),
            asset_id: Some(asset.id),
            asset_name: Some(asset.name),
            rules,
            shadowed_allows: shadowed,
        }));
    }

    if let Some(group_ref) = query.group.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let (gid, gname) = st.backend.resolve_group(&token, group_ref).await?;
        let rules = st
            .backend
            .list_policy_rules(
                &token,
                Some(PolicyScopeKind::Group),
                Some(&gid),
                kind_filter.as_deref(),
            )
            .await?;
        let shadowed = policy::find_shadowed_allows(&rules);
        return Ok(Json(PolicyListResponse {
            ok: true,
            scope: format!("group:{gname}"),
            asset_id: None,
            asset_name: None,
            rules,
            shadowed_allows: shadowed,
        }));
    }

    let scope_kind = if query.global.unwrap_or(false) {
        Some(PolicyScopeKind::Global)
    } else {
        None
    };
    let rules = st
        .backend
        .list_policy_rules(&token, scope_kind, None, kind_filter.as_deref())
        .await?;
    let shadowed = policy::find_shadowed_allows(&rules);
    Ok(Json(PolicyListResponse {
        ok: true,
        scope: if scope_kind == Some(PolicyScopeKind::Global) {
            "global".to_owned()
        } else {
            "all".to_owned()
        },
        asset_id: None,
        asset_name: None,
        rules,
        shadowed_allows: shadowed,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePolicyApiInput {
    pub scope_kind: String,
    #[serde(default)]
    pub target: String,
    #[serde(default, rename = "type")]
    pub resource_kind: String,
    pub effect: String,
    pub pattern: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub created_by: Option<String>,
}

async fn ops_create_policy<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<CreatePolicyApiInput>,
) -> OpsResult<Json<OpsPolicyRule>> {
    let token = extract_token_pub(&headers, None)?;
    let scope_kind = PolicyScopeKind::parse(&input.scope_kind)?;
    let effect = PolicyEffect::parse(&input.effect)?;
    let resource_kind = policy::normalize_policy_kind(&input.resource_kind)?;
    let pattern = policy::normalize_pattern(&input.pattern)?;

    let (scope_id, target_asset_opt) = match scope_kind {
        PolicyScopeKind::Global => (String::new(), None),
        PolicyScopeKind::Asset => {
            let asset = st
                .backend
                .resolve_asset_by_ref(&token, &input.target)
                .await?;
            let id = asset.id.clone();
            (id, Some(asset))
        }
        PolicyScopeKind::Group => {
            let (gid, _) = st.backend.resolve_group(&token, &input.target).await?;
            (gid, None)
        }
    };

    // Refuse writing an Allow rule unconditionally shadowed by an active Deny rule.
    if effect == PolicyEffect::Allow {
        let existing = if let Some(ref asset) = target_asset_opt {
            st.backend
                .list_effective_policy_rules(&token, asset, &resource_kind)
                .await?
        } else {
            st.backend
                .list_policy_rules(&token, Some(PolicyScopeKind::Global), None, Some(&resource_kind))
                .await?
        };
        if let Some(deny) = policy::find_shadowing_deny(&pattern, &resource_kind, &existing) {
            return Err(OpsError::Validation(format!(
                "拒绝写入：规则 `{pattern}` 会被生效中的拒绝策略 `{}`（{}，ID: {}）完全遮蔽；请先使用 `linkctl policy rm {}` 移除该拒绝规则",
                deny.pattern, deny.scope_name, deny.id, deny.id
            )));
        }
    }

    let created = st
        .backend
        .create_policy_rule(
            &token,
            CreateOpsPolicyRuleInput {
                scope_kind,
                scope_id: scope_id.clone(),
                resource_kind,
                effect,
                pattern: pattern.clone(),
                note: input.note.trim().to_owned(),
                created_by: input.created_by.unwrap_or_else(|| "cli".to_owned()),
            },
        )
        .await?;

    let detail = json!({
        "ruleId": created.id,
        "scopeKind": created.scope_kind.as_str(),
        "scopeName": created.scope_name,
        "resourceKind": created.resource_kind,
        "effect": created.effect.as_str(),
        "pattern": created.pattern,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(
            &token,
            "ops.policy.create",
            target_asset_opt.as_ref().map(|a| a.id.as_str()),
            &detail,
        )
        .await;

    Ok(Json(created))
}

async fn ops_delete_policy<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(rule_id): Path<String>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let deleted = st.backend.delete_policy_rule(&token, &rule_id).await?;
    if !deleted {
        return Err(OpsError::NotFound(format!("未找到策略规则 `{rule_id}`")));
    }
    let detail = json!({ "ruleId": rule_id }).to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.policy.delete", None, &detail)
        .await;
    Ok(Json(json!({ "ok": true, "id": rule_id })))
}

// ── Cross-Device Real-Time Approvals & 24h Session Grants ──────────────────

async fn ws_ops_approvals<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> OpsResult<Response> {
    if is_ai_or_cli_caller(&headers, false) {
        return Err(OpsError::Forbidden(
            "安全限制：AI/CLI 不允许注册为主控台实时审批人".to_owned(),
        ));
    }
    let token = extract_token_pub(&headers, Some(&query))?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    let ws = ws.map_err(|e| OpsError::Validation(e.to_string()))?;
    Ok(ws.on_upgrade(move |socket| handle_ops_approvals_socket(socket, st, account_id)))
}

async fn handle_ops_approvals_socket<B: OpsBackend>(
    mut socket: WebSocket,
    st: Arc<OpsState<B>>,
    account_id: String,
) {
    let mut sub = st.approvals.subscribe_approver(&account_id);

    let send_snapshot = |st: &OpsState<B>, account_id: &str| {
        let snap = ApprovalEvent::Snapshot {
            pending: st.approvals.list_pending(account_id),
            grants: st.approvals.list_grants(account_id),
        };
        serde_json::to_string(&snap).ok()
    };

    if let Some(txt) = send_snapshot(&st, &account_id)
        && socket.send(Message::Text(txt.into())).await.is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            ev = sub.recv() => {
                match ev {
                    Ok(event) => {
                        if let Ok(txt) = serde_json::to_string(&event)
                            && socket.send(Message::Text(txt.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(txt) = send_snapshot(&st, &account_id)
                            && socket.send(Message::Text(txt.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            ws_msg = socket.next() => {
                match ws_msg {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&text) {
                            match v.get("type").and_then(Value::as_str) {
                                Some("ping") => {
                                    let pong = json!({ "type": "pong" }).to_string();
                                    if socket.send(Message::Text(pong.into())).await.is_err() {
                                        break;
                                    }
                                }
                                Some("sync") => {
                                    if let Some(txt) = send_snapshot(&st, &account_id)
                                        && socket.send(Message::Text(txt.into())).await.is_err()
                                    {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

async fn ops_list_pending_approvals<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    let pending = st.approvals.list_pending(&account_id);
    let online_approvers = st.approvals.online_approver_count(&account_id);
    Ok(Json(json!({
        "ok": true,
        "pending": pending,
        "onlineApprovers": online_approvers,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveApprovalInput {
    decision: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    ai: bool,
}

async fn ops_resolve_approval<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<ResolveApprovalInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    if is_ai_or_cli_caller(&headers, input.ai) {
        return Err(OpsError::Forbidden(
            "安全限制：AI/CLI 禁止代为通过或拒绝人工审批请求".to_owned(),
        ));
    }
    let account_id = st.backend.resolve_account_id(&token).await?;
    let resolution = match input.decision.trim().to_ascii_lowercase().as_str() {
        "allow_once" | "allowonce" => ApprovalResolution::AllowOnce,
        "allow_24h" | "allow24h" => ApprovalResolution::Allow24h,
        "deny" | "reject" => ApprovalResolution::Deny {
            reason: input.reason.clone(),
        },
        other => {
            return Err(OpsError::Validation(format!(
                "无效的审批决定 `{other}`，仅支持 allow_once / allow_24h / deny"
            )));
        }
    };
    let decision_str = resolution.decision_str().to_owned();
    let card = st
        .approvals
        .resolve_approval(&account_id, &id, resolution, "console_human")?;

    let detail = json!({
        "approvalId": id,
        "decision": decision_str,
        "driver": card.driver_kind,
        "assetName": card.asset_name,
        "subject": truncate_for_audit(&card.normalized_subject, 240),
        "reason": input.reason,
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.approval.resolve", Some(&card.asset_id), &detail)
        .await;

    Ok(Json(json!({
        "ok": true,
        "id": id,
        "decision": decision_str,
        "assetId": card.asset_id,
    })))
}

async fn ops_list_grants<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    let grants = st.approvals.list_grants(&account_id);
    Ok(Json(json!({
        "ok": true,
        "grants": grants,
    })))
}

async fn ops_revoke_grant<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Path(grant_id): Path<String>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    let revoked = st.approvals.revoke_grant(&account_id, &grant_id);
    if !revoked {
        return Err(OpsError::NotFound(format!(
            "未找到 24 小时临时授权 `{grant_id}` 或已过期"
        )));
    }
    let detail = json!({ "grantId": grant_id }).to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.approval.grant_revoked", None, &detail)
        .await;
    Ok(Json(json!({ "ok": true, "id": grant_id })))
}

// ── Shared Skill Review & Live Approval Gate Helpers ────────────────────────

#[derive(Debug, Clone, Copy, Default)]
struct ReviewGateFlags {
    agent_risk_flagged: bool,
    strict_human_review: bool,
}

struct NeedConfirmBlocked {
    status: String,
    code: Option<String>,
    needs_authorization: Option<bool>,
    denied_by_user: Option<bool>,
    approval_source: Option<String>,
    error: String,
    auth_command: Option<String>,
}

enum NeedConfirmOutcome {
    Allowed { approval_source: Option<String> },
    Blocked(NeedConfirmBlocked),
}

fn sanitize_risk_reason(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_for_audit(s, 320))
}

fn driver_display_label(driver: &str) -> String {
    match driver.trim().to_ascii_lowercase().as_str() {
        "ssh" => "SSH".to_owned(),
        "sftp" => "SFTP 文件传输".to_owned(),
        "mysql" => "MySQL".to_owned(),
        "postgres" => "PostgreSQL".to_owned(),
        "sqlite" => "SQLite".to_owned(),
        "redis" => "Redis".to_owned(),
        "docker" => "Docker".to_owned(),
        "s3" => "S3 对象存储".to_owned(),
        "elasticsearch" => "Elasticsearch".to_owned(),
        "generic" => "HTTP".to_owned(),
        other => other.to_uppercase(),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_skill_review_mode(
    decision: &mut PolicyDecision,
    driver: &str,
    mode: SshSkillReviewMode,
    subject_for_all: &str,
    ai: bool,
    strict: bool,
    confirmed: bool,
    review_requested_in: bool,
    trimmed_risk_reason: Option<&str>,
) -> ReviewGateFlags {
    if !ai {
        return ReviewGateFlags::default();
    }
    let review_requested = review_requested_in || trimmed_risk_reason.is_some();
    let label = driver_display_label(driver);
    let mut flags = ReviewGateFlags::default();

    match mode {
        SshSkillReviewMode::None => {
            if !strict && matches!(decision, PolicyDecision::NeedConfirm { .. }) {
                let src = if driver == "ssh" {
                    "ssh_skill_review_none"
                } else {
                    "skill_review_none"
                };
                *decision = PolicyDecision::Allow {
                    source: src.to_owned(),
                    matched_rule: "review_mode:none".to_owned(),
                };
            }
        }
        SshSkillReviewMode::Risk => {
            if review_requested && !confirmed {
                match decision {
                    PolicyDecision::Deny { .. } => {}
                    PolicyDecision::Allow { .. } => {
                        flags.agent_risk_flagged = true;
                        flags.strict_human_review = true;
                        let reason = match trimmed_risk_reason {
                            Some(r) => format!("智能体风险提示：{r}"),
                            None => {
                                format!("智能体判断该 {label} 操作存在风险，主动请求人工审核")
                            }
                        };
                        *decision = PolicyDecision::NeedConfirm {
                            reason,
                            normalized_subject: subject_for_all.to_owned(),
                            suggested_pattern: String::new(),
                            hint_rules: Vec::new(),
                            unauthorizable: false,
                        };
                    }
                    PolicyDecision::NeedConfirm { reason, .. } => {
                        flags.agent_risk_flagged = true;
                        flags.strict_human_review = true;
                        if let Some(r) = trimmed_risk_reason {
                            *reason = format!("智能体风险提示：{r}（{reason}）");
                        }
                    }
                }
            }
        }
        SshSkillReviewMode::All => {
            if !confirmed {
                match decision {
                    PolicyDecision::Deny { .. } => {}
                    PolicyDecision::Allow { .. } => {
                        flags.strict_human_review = true;
                        flags.agent_risk_flagged = review_requested;
                        let reason = match trimmed_risk_reason {
                            Some(r) => format!("全审核模式 · 智能体风险提示：{r}"),
                            None => format!(
                                "已开启 AI 全审核模式：Skill 执行的每条 {label} 操作均需人工弹窗确认"
                            ),
                        };
                        *decision = PolicyDecision::NeedConfirm {
                            reason,
                            normalized_subject: subject_for_all.to_owned(),
                            suggested_pattern: String::new(),
                            hint_rules: Vec::new(),
                            unauthorizable: false,
                        };
                    }
                    PolicyDecision::NeedConfirm {
                        reason,
                        suggested_pattern,
                        hint_rules,
                        ..
                    } => {
                        flags.strict_human_review = true;
                        flags.agent_risk_flagged = review_requested;
                        suggested_pattern.clear();
                        hint_rules.clear();
                        *reason = match trimmed_risk_reason {
                            Some(r) => format!("全审核模式 · 智能体风险提示：{r}"),
                            None => format!("全审核模式 · {reason}"),
                        };
                    }
                }
            }
        }
    }
    flags
}

fn resolve_effective_reviewer<'a>(
    asset: &'a ResolvedOpsAsset,
    acct_settings: &'a AccountOpsSettings,
) -> Option<&'a ModelReviewerConfig> {
    asset
        .config
        .model_reviewer
        .as_ref()
        .filter(|c| c.is_configured())
        .or_else(|| {
            acct_settings
                .default_model_reviewer
                .as_ref()
                .filter(|c| c.is_configured())
        })
}

#[allow(clippy::too_many_arguments)]
async fn resolve_need_confirm_gate<B: OpsBackend>(
    st: &Arc<OpsState<B>>,
    token: &str,
    asset: &ResolvedOpsAsset,
    acct_settings: &AccountOpsSettings,
    driver: &str,
    command_raw: &str,
    decision: &mut PolicyDecision,
    source: &str,
    wait_for_approval: bool,
    approval_timeout_secs: Option<u64>,
    ssh_review_mode: Option<SshSkillReviewMode>,
    review_flags: ReviewGateFlags,
    record_need_confirm_audit: bool,
) -> OpsResult<NeedConfirmOutcome> {
    let PolicyDecision::NeedConfirm {
        reason,
        normalized_subject,
        suggested_pattern,
        unauthorizable,
        ..
    } = decision.clone()
    else {
        return Ok(NeedConfirmOutcome::Allowed {
            approval_source: None,
        });
    };

    let account_id = st.backend.resolve_account_id(token).await?;
    let mut known_secret_strings = asset.config.collect_known_secrets();
    if let Some(key) = acct_settings
        .default_model_reviewer
        .as_ref()
        .and_then(|c| c.api_key.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        known_secret_strings.push(key.to_owned());
    }
    let known_secret_refs: Vec<&str> = known_secret_strings.iter().map(String::as_str).collect();
    let redacted_cmd = approval::redact_for_model_review(command_raw, &known_secret_refs);
    let mut approved = false;
    let mut approval_source: Option<String> = None;
    let mut effective_reason = reason.clone();

    // 1. Check 24h Session Grant Cache (never applies to unauthorizable commands or strict human review)
    if !unauthorizable && !review_flags.strict_human_review {
        let active_grant = match st.approvals.has_active_grant(
            &account_id,
            &asset.id,
            driver,
            &normalized_subject,
        ) {
            Some(g) => Some(g),
            None => st
                .backend
                .check_remote_grant(token, &asset.id, driver, &normalized_subject)
                .await
                .ok()
                .flatten(),
        };
        if let Some(grant) = active_grant {
            let detail = json!({
                "source": source,
                "driver": driver,
                "assetName": asset.name,
                "command": truncate_for_audit(&redacted_cmd, 300),
                "decision": "session_grant_allow",
                "grantId": grant.id,
                "grantedBy": grant.granted_by,
            })
            .to_string();
            let _ = st
                .backend
                .record_ops_audit(token, "ops.approval.grant_hit", Some(&asset.id), &detail)
                .await;
            *decision = PolicyDecision::Allow {
                source: "session_grant_allow".to_owned(),
                matched_rule: format!("grant:{}", grant.id),
            };
            approval_source = Some("session_grant_allow".to_owned());
            approved = true;
        }
    }

    // 2. Phase 3.3 Asset-Level Model-Assisted / Autopilot Approval (with account-level fallback)
    if !approved
        && !review_flags.strict_human_review
        && asset.config.approval_mode != ApprovalMode::Default
    {
        let effective_reviewer = resolve_effective_reviewer(asset, acct_settings);
        match approval::evaluate_approval_mode(
            asset.config.approval_mode,
            effective_reviewer,
            &asset.name,
            driver,
            command_raw,
            &reason,
            unauthorizable,
            &known_secret_refs,
        )
        .await
        {
            ModelGateResult::AutoAllow {
                mode,
                reason: model_reason,
            } => {
                let tag = match mode {
                    ApprovalMode::Autopilot => "model_autopilot_approve",
                    _ => "model_assisted_approve",
                };
                let detail = json!({
                    "source": source,
                    "driver": driver,
                    "assetName": asset.name,
                    "command": truncate_for_audit(&redacted_cmd, 300),
                    "decision": tag,
                    "approvalMode": mode.as_str(),
                    "reason": model_reason,
                })
                .to_string();
                let _ = st
                    .backend
                    .record_ops_audit(token, "ops.approval.model_allow", Some(&asset.id), &detail)
                    .await;
                *decision = PolicyDecision::Allow {
                    source: tag.to_owned(),
                    matched_rule: model_reason,
                };
                approval_source = Some(tag.to_owned());
                approved = true;
            }
            ModelGateResult::AutoDeny {
                reason: deny_reason,
            } => {
                let detail = json!({
                    "source": source,
                    "driver": driver,
                    "assetName": asset.name,
                    "command": truncate_for_audit(&redacted_cmd, 300),
                    "decision": "autopilot_deny",
                    "approvalMode": "autopilot",
                    "reason": deny_reason,
                })
                .to_string();
                let _ = st
                    .backend
                    .record_ops_audit(token, "ops.exec.denied", Some(&asset.id), &detail)
                    .await;
                *decision = PolicyDecision::Deny {
                    source: "autopilot_fail_closed".to_owned(),
                    reason: deny_reason.clone(),
                    matched_rule: Some("approval_mode:autopilot".to_owned()),
                };
                return Ok(NeedConfirmOutcome::Blocked(NeedConfirmBlocked {
                    status: "policy_blocked".to_owned(),
                    code: Some("POLICY_BLOCKED".to_owned()),
                    needs_authorization: None,
                    denied_by_user: None,
                    approval_source: Some("autopilot_fail_closed".to_owned()),
                    error: deny_reason,
                    auth_command: None,
                }));
            }
            ModelGateResult::FallbackHuman {
                reason: fallback_reason,
            } => {
                let detail = json!({
                    "source": source,
                    "driver": driver,
                    "assetName": asset.name,
                    "command": truncate_for_audit(&redacted_cmd, 300),
                    "decision": "model_fallback_human",
                    "approvalMode": "assisted",
                    "reason": fallback_reason,
                })
                .to_string();
                let _ = st
                    .backend
                    .record_ops_audit(
                        token,
                        "ops.approval.model_fallback",
                        Some(&asset.id),
                        &detail,
                    )
                    .await;
                effective_reason = fallback_reason;
            }
            ModelGateResult::UseHuman => {}
        }
    }

    // 3. Cross-Device Live Console Approval
    if !approved && wait_for_approval {
        let wait_secs = approval_timeout_secs
            .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_SECS)
            .clamp(5, 120);
        let req = ApprovalRequest {
            account_id: account_id.clone(),
            asset_id: asset.id.clone(),
            asset_name: asset.name.clone(),
            driver_kind: driver.to_owned(),
            command_preview: truncate_for_audit(&redacted_cmd, 400),
            normalized_subject: normalized_subject.clone(),
            reason: effective_reason.clone(),
            suggested_pattern: suggested_pattern.clone(),
            unauthorizable,
            review_mode: ssh_review_mode.map(|m| m.as_str().to_owned()),
            agent_risk_flagged: review_flags.agent_risk_flagged,
            disable_24h_grant: review_flags.strict_human_review,
        };
        let remote_outcome = st
            .backend
            .request_remote_approval(token, req.clone(), wait_secs)
            .await
            .ok()
            .flatten();
        let outcome = if let Some(out) = remote_outcome {
            Some(out)
        } else if st.approvals.online_approver_count(&account_id) > 0 {
            Some(
                st.approvals
                    .request_approval(req, Duration::from_secs(wait_secs))
                    .await,
            )
        } else {
            None
        };
        if let Some(outcome) = outcome {
            match outcome {
                ApprovalWaitOutcome::Resolved {
                    approval_id,
                    resolution: ApprovalResolution::AllowOnce,
                } => {
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "command": truncate_for_audit(&redacted_cmd, 300),
                        "decision": "live_allow_once",
                        "approvalId": approval_id,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(
                            token,
                            "ops.approval.approved",
                            Some(&asset.id),
                            &detail,
                        )
                        .await;
                    *decision = PolicyDecision::Allow {
                        source: "live_approval_once".to_owned(),
                        matched_rule: format!("approval:{approval_id}"),
                    };
                    approval_source = Some("live_allow_once".to_owned());
                    approved = true;
                }
                ApprovalWaitOutcome::Resolved {
                    approval_id,
                    resolution: ApprovalResolution::Allow24h,
                } => {
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "command": truncate_for_audit(&redacted_cmd, 300),
                        "decision": "live_allow_24h",
                        "approvalId": approval_id,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(
                            token,
                            "ops.approval.approved",
                            Some(&asset.id),
                            &detail,
                        )
                        .await;
                    *decision = PolicyDecision::Allow {
                        source: "live_approval_24h".to_owned(),
                        matched_rule: format!("approval:{approval_id}"),
                    };
                    approval_source = Some("live_allow_24h".to_owned());
                    approved = true;
                }
                ApprovalWaitOutcome::Resolved {
                    approval_id,
                    resolution: ApprovalResolution::Deny { reason: deny_note },
                } => {
                    let msg = deny_note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|r| format!("操作已被主控台人工拒绝：{r}"))
                        .unwrap_or_else(|| "操作已被主控台人工拒绝 (USER DENIED)".to_owned());
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "command": truncate_for_audit(&redacted_cmd, 300),
                        "decision": "user_denied",
                        "approvalId": approval_id,
                        "reason": msg,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(
                            token,
                            "ops.exec.user_denied",
                            Some(&asset.id),
                            &detail,
                        )
                        .await;
                    *decision = PolicyDecision::Deny {
                        source: "live_human_deny".to_owned(),
                        reason: msg.clone(),
                        matched_rule: Some(format!("approval:{approval_id}")),
                    };
                    return Ok(NeedConfirmOutcome::Blocked(NeedConfirmBlocked {
                        status: "user_denied".to_owned(),
                        code: Some("USER_DENIED".to_owned()),
                        needs_authorization: None,
                        denied_by_user: Some(true),
                        approval_source: Some("live_deny".to_owned()),
                        error: msg,
                        auth_command: None,
                    }));
                }
                ApprovalWaitOutcome::Expired { approval_id } => {
                    let detail = json!({
                        "source": source,
                        "driver": driver,
                        "assetName": asset.name,
                        "command": truncate_for_audit(&redacted_cmd, 300),
                        "decision": "approval_expired",
                        "approvalId": approval_id,
                    })
                    .to_string();
                    let _ = st
                        .backend
                        .record_ops_audit(
                            token,
                            "ops.approval.expired",
                            Some(&asset.id),
                            &detail,
                        )
                        .await;
                }
                ApprovalWaitOutcome::NoApprover => {}
            }
        }
    }

    if approved {
        return Ok(NeedConfirmOutcome::Allowed { approval_source });
    }

    let status = if unauthorizable {
        "needs_tty"
    } else {
        "needs_authorization"
    };
    let code = if unauthorizable {
        "NEEDS_TTY"
    } else {
        "NEEDS_AUTHORIZATION"
    };
    let auth_command = if !unauthorizable && !suggested_pattern.is_empty() {
        Some(format!(
            "linkctl policy allow {} --type {} -- '{}'",
            asset.name,
            driver,
            suggested_pattern.replace('\'', "'\\''")
        ))
    } else {
        None
    };
    if record_need_confirm_audit {
        let detail = json!({
            "source": source,
            "driver": driver,
            "assetName": asset.name,
            "command": truncate_for_audit(&redacted_cmd, 300),
            "decision": status,
            "reason": effective_reason,
            "suggestedPattern": suggested_pattern,
        })
        .to_string();
        let _ = st
            .backend
            .record_ops_audit(token, "ops.exec.need_confirm", Some(&asset.id), &detail)
            .await;
    }

    Ok(NeedConfirmOutcome::Blocked(NeedConfirmBlocked {
        status: status.to_owned(),
        code: Some(code.to_owned()),
        needs_authorization: if unauthorizable { None } else { Some(true) },
        denied_by_user: None,
        approval_source: None,
        error: effective_reason,
        auth_command,
    }))
}

// ── Account-Level Ops Settings (All-Driver Skill Review & Global Reviewer) ─

fn settings_response_json(saved: &AccountOpsSettings) -> Value {
    let mode_str = saved.ssh_skill_review_mode.as_str();
    json!({
        "ok": true,
        "sshSkillReviewMode": mode_str,
        "opsSkillReviewMode": mode_str,
        "humanReviewEnabled": saved.ssh_skill_review_mode.human_review_enabled(),
        "reviewAppliesToAllDrivers": true,
        "defaultModelReviewer": saved.default_model_reviewer.as_ref().map(ModelReviewerConfig::to_view),
    })
}

async fn ops_get_settings<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    let settings = st.backend.get_account_ops_settings(&token).await?;
    Ok(Json(settings_response_json(&settings)))
}

async fn ops_update_settings<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(patch): Json<AccountOpsSettingsPatch>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    if is_ai_or_cli_caller(&headers, patch.ai) {
        return Err(OpsError::Forbidden(
            "安全限制：AI 运维审核策略与全局审核模型仅允许人类在主控台 UI 修改，禁止通过 CLI 或 AI 变更"
                .to_owned(),
        ));
    }
    let current = st.backend.get_account_ops_settings(&token).await?;
    let merged = current.apply_patch(patch);
    if let Some(rev) = merged.default_model_reviewer.as_ref() {
        let ep = rev.endpoint.trim();
        if !ep.is_empty() && !ep.starts_with("http://") && !ep.starts_with("https://") {
            return Err(OpsError::Validation(
                "全局模型审核器 endpoint 必须以 http:// 或 https:// 开头".to_owned(),
            ));
        }
    }
    let saved: AccountOpsSettings = st.backend.save_account_ops_settings(&token, merged).await?;
    let detail = json!({
        "sshSkillReviewMode": saved.ssh_skill_review_mode.as_str(),
        "humanReviewEnabled": saved.ssh_skill_review_mode.human_review_enabled(),
        "hasDefaultModelReviewer": saved
            .default_model_reviewer
            .as_ref()
            .is_some_and(ModelReviewerConfig::is_configured),
    })
    .to_string();
    let _ = st
        .backend
        .record_ops_audit(&token, "ops.settings.update", None, &detail)
        .await;
    Ok(Json(settings_response_json(&saved)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelReviewerTestInput {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    asset_id: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    ai: bool,
}

async fn ops_test_model_reviewer<B: OpsBackend>(
    State(st): State<Arc<OpsState<B>>>,
    headers: HeaderMap,
    Json(input): Json<ModelReviewerTestInput>,
) -> OpsResult<Json<Value>> {
    let token = extract_token_pub(&headers, None)?;
    if is_ai_or_cli_caller(&headers, input.ai) {
        return Err(OpsError::Forbidden(
            "安全限制：仅允许主控台人类用户测试模型审核器连通性".to_owned(),
        ));
    }
    let acct_settings = st.backend.get_account_ops_settings(&token).await?;
    let use_asset = input.scope.as_deref() == Some("asset")
        || (input.scope.as_deref() != Some("account") && input.asset_id.is_some());
    let mut base_cfg = if use_asset
        && let Some(aid) = input
            .asset_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let asset = st.backend.resolve_asset(&token, aid).await?;
        resolve_effective_reviewer(&asset, &acct_settings)
            .cloned()
            .unwrap_or_default()
    } else {
        acct_settings.default_model_reviewer.unwrap_or_default()
    };

    if let Some(ep) = input.endpoint {
        let trimmed = ep.trim();
        if !trimmed.is_empty() {
            base_cfg.endpoint = trimmed.to_owned();
        }
    }
    if let Some(m) = input.model {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            base_cfg.model = trimmed.to_owned();
        }
    }
    if let Some(k) = input.api_key {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            base_cfg.api_key = Some(trimmed.to_owned());
        }
    }
    if let Some(t) = input.timeout_secs {
        base_cfg.timeout_secs = t.clamp(1, 120);
    }

    let started = Instant::now();
    let outcome = approval::call_model_reviewer(
        &base_cfg,
        "connectivity-probe",
        "ssh",
        "uptime",
        "主控台连通性测试探针",
    )
    .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let (ok, verdict, reason) = match outcome {
        ReviewOutcome::Approved { reason } => (true, "approve", reason),
        ReviewOutcome::Rejected { reason } => (true, "reject", reason),
        ReviewOutcome::Unavailable(err) => (false, "unavailable", err),
    };
    Ok(Json(json!({
        "ok": ok,
        "verdict": verdict,
        "reason": reason,
        "elapsedMs": elapsed_ms,
        "model": base_cfg.model.trim(),
    })))
}
