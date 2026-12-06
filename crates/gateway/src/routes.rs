//! Authenticated Axum REST API for the Lightweight Gateway (`/api/v1/gateway/*`).

use std::sync::Arc;

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post, put},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    GatewayBackend, GatewayManager, acme, crypto,
    error::{GatewayError, GatewayResult},
    models::{
        AcmeCertInput, DEFAULT_SPACESHIP_BASE_URL, DiscoveredPort, GatewayAccessLogEntry,
        GatewayCert, GatewayCertView, GatewayDnsProvider, GatewayDnsProviderView,
        GatewayListenerConfig, GatewayRoute, GatewayRouteView, GatewayStatusSnapshot,
        ManualCertInput, RouteAuthConfig, SaveDnsProviderInput, SaveGatewayRouteInput,
        SpaceshipCredentials, normalize_domain_pattern, normalize_path_prefix,
    },
    spaceship::{SpaceshipDnsRecord, SpaceshipDnsRecordsPage, SpaceshipDomainsPage},
    tls::DynamicCertResolver,
};

pub fn build_gateway_router<B: GatewayBackend>(manager: Arc<GatewayManager<B>>) -> Router {
    Router::new()
        .route("/api/v1/gateway/status", get(api_status::<B>))
        .route("/api/v1/gateway/config", put(api_update_config::<B>))
        .route(
            "/api/v1/gateway/routes",
            get(api_list_routes::<B>).post(api_create_route::<B>),
        )
        .route(
            "/api/v1/gateway/routes/{id}",
            put(api_update_route::<B>).delete(api_delete_route::<B>),
        )
        .route("/api/v1/gateway/certs", get(api_list_certs::<B>))
        .route(
            "/api/v1/gateway/certs/manual",
            post(api_create_manual_cert::<B>),
        )
        .route("/api/v1/gateway/certs/acme", post(api_issue_acme_cert::<B>))
        .route(
            "/api/v1/gateway/certs/{id}/renew",
            post(api_renew_cert::<B>),
        )
        .route(
            "/api/v1/gateway/certs/{id}",
            axum::routing::delete(api_delete_cert::<B>),
        )
        .route(
            "/api/v1/gateway/dns-providers",
            get(api_list_dns_providers::<B>).post(api_create_dns_provider::<B>),
        )
        .route(
            "/api/v1/gateway/dns-providers/{id}",
            put(api_update_dns_provider::<B>).delete(api_delete_dns_provider::<B>),
        )
        .route(
            "/api/v1/gateway/dns-providers/{id}/domains",
            get(api_spaceship_list_domains::<B>),
        )
        .route(
            "/api/v1/gateway/dns-providers/{id}/domains/{domain}/records",
            get(api_spaceship_list_records::<B>)
                .put(api_spaceship_save_records::<B>)
                .delete(api_spaceship_delete_records::<B>),
        )
        .route("/api/v1/gateway/logs", get(api_list_logs::<B>))
        .route(
            "/api/v1/gateway/discover-ports",
            get(api_discover_ports::<B>),
        )
        .with_state(manager)
}

fn extract_token(headers: &HeaderMap) -> GatewayResult<String> {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(tok) = auth.strip_prefix("Bearer ")
        && !tok.trim().is_empty()
    {
        return Ok(tok.trim().to_owned());
    }
    if let Some(key) = headers.get("x-access-key").and_then(|v| v.to_str().ok())
        && !key.trim().is_empty()
    {
        return Ok(key.trim().to_owned());
    }
    Err(GatewayError::Unauthorized(
        "缺少 Authorization: Bearer <key> 或 X-Access-Key".to_owned(),
    ))
}

async fn require_owner<B: GatewayBackend>(
    mgr: &GatewayManager<B>,
    headers: &HeaderMap,
) -> GatewayResult<String> {
    let tok = extract_token(headers)?;
    mgr.backend.resolve_account_id(&tok).await
}

async fn api_status<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
) -> GatewayResult<Json<GatewayStatusSnapshot>> {
    let owner = require_owner(&mgr, &headers).await?;
    Ok(Json(mgr.status_snapshot(&owner).await?))
}

async fn api_update_config<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Json(mut cfg): Json<GatewayListenerConfig>,
) -> GatewayResult<Json<GatewayStatusSnapshot>> {
    let owner = require_owner(&mgr, &headers).await?;
    cfg.http_bind = cfg.http_bind.trim().to_owned();
    cfg.https_bind = cfg.https_bind.trim().to_owned();
    if cfg.enabled && cfg.http_bind.is_empty() && cfg.https_bind.is_empty() {
        return Err(GatewayError::Validation(
            "启用轻网关时 HTTP 和 HTTPS 监听地址不能同时为空".to_owned(),
        ));
    }
    mgr.update_listener_config(cfg).await?;
    Ok(Json(mgr.status_snapshot(&owner).await?))
}

// ── Routes CRUD ─────────────────────────────────────────────────────────────

async fn api_list_routes<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
) -> GatewayResult<Json<Vec<GatewayRouteView>>> {
    let owner = require_owner(&mgr, &headers).await?;
    let list = mgr.backend.list_owner_routes(&owner).await?;
    Ok(Json(list.iter().map(GatewayRouteView::from).collect()))
}

async fn api_create_route<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Json(input): Json<SaveGatewayRouteInput>,
) -> GatewayResult<Json<GatewayRouteView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let now = Utc::now().timestamp();
    let route = build_route_from_input(
        format!("gw_rt_{}", Uuid::now_v7().simple()),
        owner,
        input,
        None,
        now,
    )?;
    let saved = mgr.backend.save_route(route).await?;
    mgr.reload_from_store().await?;
    Ok(Json(GatewayRouteView::from(&saved)))
}

async fn api_update_route<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SaveGatewayRouteInput>,
) -> GatewayResult<Json<GatewayRouteView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let existing = mgr
        .backend
        .get_owner_route(&owner, &id)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("未找到路由 `{id}`")))?;
    let now = Utc::now().timestamp();
    let updated = build_route_from_input(id, owner, input, Some(&existing), now)?;
    let saved = mgr.backend.save_route(updated).await?;
    mgr.reload_from_store().await?;
    Ok(Json(GatewayRouteView::from(&saved)))
}

async fn api_delete_route<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> GatewayResult<Json<Value>> {
    let owner = require_owner(&mgr, &headers).await?;
    let deleted = mgr.backend.delete_route(&owner, &id).await?;
    if !deleted {
        return Err(GatewayError::NotFound(format!("未找到路由 `{id}`")));
    }
    mgr.reload_from_store().await?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

fn build_route_from_input(
    id: String,
    owner_id: String,
    input: SaveGatewayRouteInput,
    existing: Option<&GatewayRoute>,
    now: i64,
) -> GatewayResult<GatewayRoute> {
    let name = input.name.trim().to_owned();
    if name.is_empty() {
        return Err(GatewayError::Validation("路由名称不能为空".to_owned()));
    }
    let mut domains = Vec::new();
    for d in input.domains {
        let norm = normalize_domain_pattern(&d).ok_or_else(|| {
            GatewayError::Validation(format!(
                "无效的域名或泛域名 `{d}`（示例：app.example.com 或 *.example.com）"
            ))
        })?;
        if !domains.contains(&norm) {
            domains.push(norm);
        }
    }
    if domains.is_empty() {
        return Err(GatewayError::Validation(
            "至少配置一个绑定域名或泛域名".to_owned(),
        ));
    }

    let upstream_kind = input
        .upstream_kind
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| existing.map(|e| e.upstream_kind.clone()))
        .unwrap_or_else(|| "direct".to_owned());
    if !matches!(
        upstream_kind.as_str(),
        "direct" | "peerlink" | "self_console" | "static"
    ) {
        return Err(GatewayError::Validation(format!(
            "不支持的上游类型 `{upstream_kind}`（支持 direct / peerlink / self_console / static）"
        )));
    }

    let upstream_scheme = input
        .upstream_scheme
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| existing.map(|e| e.upstream_scheme.clone()))
        .unwrap_or_else(|| "http".to_owned());
    if !matches!(upstream_scheme.as_str(), "http" | "https") {
        return Err(GatewayError::Validation(
            "上游协议仅支持 http 或 https".to_owned(),
        ));
    }

    let upstream_host = input
        .upstream_host
        .map(|s| s.trim().to_owned())
        .or_else(|| existing.map(|e| e.upstream_host.clone()))
        .unwrap_or_else(|| {
            if upstream_kind == "static" {
                String::new()
            } else {
                "127.0.0.1".to_owned()
            }
        });
    let upstream_port = if upstream_kind == "static" {
        0
    } else {
        input
            .upstream_port
            .or_else(|| existing.map(|e| e.upstream_port))
            .unwrap_or(if upstream_scheme == "https" { 443 } else { 80 })
    };
    let upstream_node_id = input
        .upstream_node_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| existing.and_then(|e| e.upstream_node_id.clone()));

    if upstream_kind == "direct" && (upstream_host.is_empty() || upstream_port == 0) {
        return Err(GatewayError::Validation(
            "直连上游必须填写有效的主机地址和端口".to_owned(),
        ));
    }
    if upstream_kind == "peerlink" && (upstream_node_id.is_none() || upstream_port == 0) {
        return Err(GatewayError::Validation(
            "PeerLink 内网穿透上游必须选择目标节点并填写端口".to_owned(),
        ));
    }
    if upstream_kind == "static" {
        let p = std::path::Path::new(&upstream_host);
        if upstream_host.is_empty()
            || !p.is_absolute()
            || upstream_host.contains('\0')
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(GatewayError::Validation(
                "静态站点目录必须填写有效的绝对路径（例如 /opt/astmora-site/dist）".to_owned(),
            ));
        }
    }

    let auth_mode = input
        .auth_mode
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| existing.map(|e| e.auth_mode.clone()))
        .unwrap_or_else(|| "none".to_owned());
    if !matches!(auth_mode.as_str(), "none" | "basic" | "moralink") {
        return Err(GatewayError::Validation(
            "鉴权模式仅支持 none / basic / moralink".to_owned(),
        ));
    }

    let mut auth_config = existing
        .map(|e| e.auth_config.clone())
        .unwrap_or_default();
    if auth_mode == "basic" {
        if let Some(u) = input.basic_username {
            auth_config.basic_username = u.trim().to_owned();
        }
        if let Some(pw) = input.basic_password
            && !pw.is_empty()
        {
            auth_config.basic_password_hash = hash_password(&pw)?;
        }
        if auth_config.basic_username.is_empty() || auth_config.basic_password_hash.is_empty() {
            return Err(GatewayError::Validation(
                "Basic Auth 模式必须设置用户名和密码".to_owned(),
            ));
        }
    } else {
        auth_config = RouteAuthConfig::default();
    }

    let cert_id = match input.cert_id {
        Some(s) if s.trim().is_empty() => None,
        Some(s) => Some(s.trim().to_owned()),
        None => existing.and_then(|e| e.cert_id.clone()),
    };

    Ok(GatewayRoute {
        id,
        owner_id,
        name,
        domains,
        path_prefix: normalize_path_prefix(
            input
                .path_prefix
                .as_deref()
                .or_else(|| existing.map(|e| e.path_prefix.as_str()))
                .unwrap_or("/"),
        ),
        strip_prefix: input
            .strip_prefix
            .or_else(|| existing.map(|e| e.strip_prefix))
            .unwrap_or(false),
        upstream_kind,
        upstream_scheme,
        upstream_host,
        upstream_port,
        upstream_node_id,
        upstream_tls_insecure: input
            .upstream_tls_insecure
            .or_else(|| existing.map(|e| e.upstream_tls_insecure))
            .unwrap_or(false),
        cert_id,
        force_https: input
            .force_https
            .or_else(|| existing.map(|e| e.force_https))
            .unwrap_or(false),
        websocket_enabled: input
            .websocket_enabled
            .or_else(|| existing.map(|e| e.websocket_enabled))
            .unwrap_or(true),
        preserve_host: input
            .preserve_host
            .or_else(|| existing.map(|e| e.preserve_host))
            .unwrap_or(false),
        custom_headers: input
            .custom_headers
            .or_else(|| existing.map(|e| e.custom_headers.clone()))
            .unwrap_or_default(),
        auth_mode,
        auth_config,
        enabled: input
            .enabled
            .or_else(|| existing.map(|e| e.enabled))
            .unwrap_or(true),
        created_at: existing.map(|e| e.created_at).unwrap_or(now),
        updated_at: now,
    })
}

fn hash_password(password: &str) -> GatewayResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| GatewayError::Internal(format!("密码哈希失败: {e}")))
}

// ── Certificates CRUD & ACME ────────────────────────────────────────────────

async fn api_list_certs<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
) -> GatewayResult<Json<Vec<GatewayCertView>>> {
    let owner = require_owner(&mgr, &headers).await?;
    let list = mgr.backend.list_owner_certs(&owner).await?;
    Ok(Json(list.iter().map(GatewayCertView::from).collect()))
}

async fn api_create_manual_cert<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Json(input): Json<ManualCertInput>,
) -> GatewayResult<Json<GatewayCertView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let name = input.name.trim().to_owned();
    if name.is_empty() {
        return Err(GatewayError::Validation("证书名称不能为空".to_owned()));
    }
    // Validate that cert_pem + key_pem can be loaded by rustls
    DynamicCertResolver::build_certified_key(&input.cert_pem, &input.key_pem)?;
    let parsed = crypto::parse_x509_cert_pem(&input.cert_pem)?;

    let mut domains = input.domains.unwrap_or_default();
    if domains.is_empty() {
        domains = parsed.san_dns_names.clone();
    }
    if domains.is_empty()
        && let Some(cn) = parsed.subject_cn
    {
        domains.push(cn);
    }
    let domains: Vec<String> = domains
        .into_iter()
        .filter_map(|d| normalize_domain_pattern(&d))
        .collect();
    if domains.is_empty() {
        return Err(GatewayError::Validation(
            "未能从证书中解析到域名，请手动填写覆盖域名".to_owned(),
        ));
    }

    let now = Utc::now().timestamp();
    let cert = GatewayCert {
        id: format!("gw_crt_{}", Uuid::now_v7().simple()),
        owner_id: owner,
        name,
        domains,
        source: "manual".to_owned(),
        dns_provider_id: None,
        acme_email: String::new(),
        acme_staging: false,
        cert_pem: input.cert_pem,
        key_pem_enc: mgr.secret_box.seal(&input.key_pem)?,
        not_before: parsed.not_before,
        not_after: parsed.not_after,
        issuer: parsed.issuer,
        auto_renew: false,
        last_error: String::new(),
        created_at: now,
        updated_at: now,
    };
    let saved = mgr.backend.save_cert(cert).await?;
    mgr.reload_from_store().await?;
    Ok(Json(GatewayCertView::from(&saved)))
}

async fn api_issue_acme_cert<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Json(input): Json<AcmeCertInput>,
) -> GatewayResult<Json<GatewayCertView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let mut domains = Vec::new();
    for d in input.domains {
        let norm = normalize_domain_pattern(&d)
            .filter(|n| n != "*")
            .ok_or_else(|| GatewayError::Validation(format!("无效的证书域名 `{d}`")))?;
        if !domains.contains(&norm) {
            domains.push(norm);
        }
    }
    if domains.is_empty() {
        return Err(GatewayError::Validation("至少填写一个申请域名".to_owned()));
    }
    let challenge = input.challenge.trim().to_ascii_lowercase();
    let sp = if challenge == "dns01" {
        let pid = input
            .dns_provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                GatewayError::Validation("DNS-01 泛域名签发必须选择 Spaceship DNS 服务商".to_owned())
            })?;
        Some(mgr.build_spaceship_client(&owner, pid).await?)
    } else {
        None
    };

    let acct_der = mgr.load_acme_account_key_der().await.ok().flatten();
    let staging = input.staging.unwrap_or(false);
    let prop_secs = input.propagation_secs.unwrap_or(15);

    let issued = acme::issue_certificate(
        &domains,
        &input.email,
        &challenge,
        staging,
        input.directory_url.as_deref(),
        acct_der.as_deref(),
        &mgr.http01,
        sp.as_ref(),
        prop_secs,
    )
    .await?;

    let _ = mgr
        .save_acme_account_key_pem(&issued.account_key_pkcs8_pem)
        .await;
    let parsed = crypto::parse_x509_cert_pem(&issued.cert_pem)?;
    let now = Utc::now().timestamp();
    let cert_name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| domains[0].clone());

    let cert = GatewayCert {
        id: format!("gw_crt_{}", Uuid::now_v7().simple()),
        owner_id: owner,
        name: cert_name,
        domains,
        source: if challenge == "dns01" {
            "acme_dns01".to_owned()
        } else {
            "acme_http01".to_owned()
        },
        dns_provider_id: input.dns_provider_id.filter(|s| !s.trim().is_empty()),
        acme_email: input.email.trim().to_owned(),
        acme_staging: staging,
        cert_pem: issued.cert_pem,
        key_pem_enc: mgr.secret_box.seal(&issued.key_pem)?,
        not_before: parsed.not_before,
        not_after: parsed.not_after,
        issuer: parsed.issuer,
        auto_renew: input.auto_renew.unwrap_or(true),
        last_error: String::new(),
        created_at: now,
        updated_at: now,
    };
    let saved = mgr.backend.save_cert(cert).await?;
    mgr.reload_from_store().await?;
    Ok(Json(GatewayCertView::from(&saved)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewCertBody {
    #[serde(default)]
    directory_url: Option<String>,
    #[serde(default)]
    propagation_secs: Option<u64>,
}

async fn api_renew_cert<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<RenewCertBody>>,
) -> GatewayResult<Json<GatewayCertView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let existing = mgr
        .backend
        .get_owner_cert(&owner, &id)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("未找到证书 `{id}`")))?;
    let opts = body.map(|Json(b)| b).unwrap_or_default();
    let renewed = mgr
        .renew_existing_cert(&existing, opts.directory_url.as_deref(), opts.propagation_secs)
        .await?;
    Ok(Json(GatewayCertView::from(&renewed)))
}

async fn api_delete_cert<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> GatewayResult<Json<Value>> {
    let owner = require_owner(&mgr, &headers).await?;
    let deleted = mgr.backend.delete_cert(&owner, &id).await?;
    if !deleted {
        return Err(GatewayError::NotFound(format!("未找到证书 `{id}`")));
    }
    mgr.reload_from_store().await?;
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

// ── DNS Providers & Spaceship Domain/Record Management ──────────────────────

async fn api_list_dns_providers<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
) -> GatewayResult<Json<Vec<GatewayDnsProviderView>>> {
    let owner = require_owner(&mgr, &headers).await?;
    let list = mgr.backend.list_owner_dns_providers(&owner).await?;
    Ok(Json(list.iter().map(GatewayDnsProviderView::from).collect()))
}

async fn api_create_dns_provider<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Json(input): Json<SaveDnsProviderInput>,
) -> GatewayResult<Json<GatewayDnsProviderView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let name = input.name.trim().to_owned();
    if name.is_empty() {
        return Err(GatewayError::Validation("DNS 服务商名称不能为空".to_owned()));
    }
    let provider = input
        .provider
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "spaceship".to_owned());
    if provider != "spaceship" {
        return Err(GatewayError::Validation(format!(
            "当前仅支持 `spaceship` 服务商（收到 `{provider}`）"
        )));
    }
    let api_key = input.api_key.unwrap_or_default().trim().to_owned();
    let api_secret = input.api_secret.unwrap_or_default().trim().to_owned();
    if api_key.is_empty() || api_secret.is_empty() {
        return Err(GatewayError::Validation(
            "Spaceship API Key 和 API Secret 不能为空".to_owned(),
        ));
    }
    let creds_json = serde_json::to_string(&SpaceshipCredentials {
        api_key,
        api_secret,
    })
    .map_err(|e| GatewayError::Internal(e.to_string()))?;
    let now = Utc::now().timestamp();
    let rec = GatewayDnsProvider {
        id: format!("gw_dns_{}", Uuid::now_v7().simple()),
        owner_id: owner,
        name,
        provider,
        api_base_url: input
            .api_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SPACESHIP_BASE_URL)
            .to_owned(),
        credentials_enc: mgr.secret_box.seal(&creds_json)?,
        created_at: now,
        updated_at: now,
    };
    let saved = mgr.backend.save_dns_provider(rec).await?;
    Ok(Json(GatewayDnsProviderView::from(&saved)))
}

async fn api_update_dns_provider<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<SaveDnsProviderInput>,
) -> GatewayResult<Json<GatewayDnsProviderView>> {
    let owner = require_owner(&mgr, &headers).await?;
    let mut existing = mgr
        .backend
        .get_owner_dns_provider(&owner, &id)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("未找到 DNS 服务商 `{id}`")))?;

    if !input.name.trim().is_empty() {
        existing.name = input.name.trim().to_owned();
    }
    if let Some(base) = input.api_base_url {
        let trimmed = base.trim();
        existing.api_base_url = if trimmed.is_empty() {
            DEFAULT_SPACESHIP_BASE_URL.to_owned()
        } else {
            trimmed.to_owned()
        };
    }
    let new_key = input.api_key.as_deref().map(str::trim).unwrap_or("");
    let new_secret = input.api_secret.as_deref().map(str::trim).unwrap_or("");
    if !new_key.is_empty() || !new_secret.is_empty() {
        let mut creds: SpaceshipCredentials = mgr
            .secret_box
            .open(&existing.credentials_enc)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or(SpaceshipCredentials {
                api_key: String::new(),
                api_secret: String::new(),
            });
        if !new_key.is_empty() {
            creds.api_key = new_key.to_owned();
        }
        if !new_secret.is_empty() {
            creds.api_secret = new_secret.to_owned();
        }
        let raw = serde_json::to_string(&creds)
            .map_err(|e| GatewayError::Internal(e.to_string()))?;
        existing.credentials_enc = mgr.secret_box.seal(&raw)?;
    }
    existing.updated_at = Utc::now().timestamp();
    let saved = mgr.backend.save_dns_provider(existing).await?;
    Ok(Json(GatewayDnsProviderView::from(&saved)))
}

async fn api_delete_dns_provider<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> GatewayResult<Json<Value>> {
    let owner = require_owner(&mgr, &headers).await?;
    let deleted = mgr.backend.delete_dns_provider(&owner, &id).await?;
    if !deleted {
        return Err(GatewayError::NotFound(format!("未找到 DNS 服务商 `{id}`")));
    }
    Ok(Json(json!({ "ok": true, "deleted": id })))
}

#[derive(Debug, Default, Deserialize)]
struct PageQuery {
    #[serde(default)]
    take: Option<u32>,
    #[serde(default)]
    skip: Option<u32>,
}

async fn api_spaceship_list_domains<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PageQuery>,
) -> GatewayResult<Json<SpaceshipDomainsPage>> {
    let owner = require_owner(&mgr, &headers).await?;
    let sp = mgr.build_spaceship_client(&owner, &id).await?;
    let page = sp
        .list_domains(q.take.unwrap_or(100), q.skip.unwrap_or(0))
        .await?;
    Ok(Json(page))
}

async fn api_spaceship_list_records<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path((id, domain)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
) -> GatewayResult<Json<SpaceshipDnsRecordsPage>> {
    let owner = require_owner(&mgr, &headers).await?;
    let sp = mgr.build_spaceship_client(&owner, &id).await?;
    let page = sp
        .list_dns_records(&domain, q.take.unwrap_or(200), q.skip.unwrap_or(0))
        .await?;
    Ok(Json(page))
}

#[derive(Debug, Deserialize)]
struct SaveRecordsInput {
    #[serde(default)]
    force: bool,
    items: Vec<SpaceshipDnsRecord>,
}

async fn api_spaceship_save_records<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path((id, domain)): Path<(String, String)>,
    Json(input): Json<SaveRecordsInput>,
) -> GatewayResult<Json<Value>> {
    let owner = require_owner(&mgr, &headers).await?;
    let sp = mgr.build_spaceship_client(&owner, &id).await?;
    sp.save_dns_records(&domain, input.force, &input.items)
        .await?;
    Ok(Json(json!({ "ok": true, "domain": domain, "count": input.items.len() })))
}

#[derive(Debug, Deserialize)]
struct DeleteRecordsInput {
    items: Vec<SpaceshipDnsRecord>,
}

async fn api_spaceship_delete_records<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Path((id, domain)): Path<(String, String)>,
    Json(input): Json<DeleteRecordsInput>,
) -> GatewayResult<Json<Value>> {
    let owner = require_owner(&mgr, &headers).await?;
    let sp = mgr.build_spaceship_client(&owner, &id).await?;
    sp.delete_dns_records(&domain, &input.items).await?;
    Ok(Json(json!({ "ok": true, "domain": domain, "deleted": input.items.len() })))
}

// ── Access Logs ─────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct LogsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn api_list_logs<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Query(q): Query<LogsQuery>,
) -> GatewayResult<Json<Vec<GatewayAccessLogEntry>>> {
    let _owner = require_owner(&mgr, &headers).await?;
    Ok(Json(mgr.runtime.recent_logs(q.limit.unwrap_or(100))))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoverPortsQuery {
    #[serde(default)]
    node_id: Option<String>,
}

async fn api_discover_ports<B: GatewayBackend>(
    State(mgr): State<Arc<GatewayManager<B>>>,
    headers: HeaderMap,
    Query(q): Query<DiscoverPortsQuery>,
) -> GatewayResult<Json<Vec<DiscoveredPort>>> {
    let owner = require_owner(&mgr, &headers).await?;
    let node_ref = q
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ports = mgr.backend.discover_listening_ports(&owner, node_ref).await?;
    Ok(Json(ports))
}
