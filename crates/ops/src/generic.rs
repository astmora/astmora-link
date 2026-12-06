//! Custom Asset Type + Generic HTTP driver with host-side `authtmpl` credential injection
//! and unified `proxy_chain` routing (`PeerLink` / `SSH` / `SOCKS5`).

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

use reqwest::Method;
use serde::Serialize;
use serde_json::Value;

use crate::{
    authtmpl,
    backend::{OpsBackend, ResolvedOpsAsset},
    config::StoredCustomType,
    error::{OpsError, OpsResult},
    policy::{self, OpsPolicyRule, PolicyDecision, PolicyEffect, PolicyEvalOptions},
    proxy_chain,
    registry::OpsDriverRegistry,
};

const RESERVED_SLUGS: &[&str] = &[
    "ssh",
    "host",
    "mysql",
    "mariadb",
    "postgres",
    "postgresql",
    "pg",
    "sqlite",
    "sqlite3",
    "redis",
    "docker",
    "s3",
    "elasticsearch",
    "es",
    "opensearch",
    "sftp",
    "cp",
    "node",
    "generic",
    "http",
    "custom",
    "drivers",
    "batch",
    "policy",
    "desktop",
    "phone",
];

pub fn validate_custom_type_slug(raw: &str) -> OpsResult<String> {
    let slug = raw.trim().to_ascii_lowercase();
    if slug.len() < 2 || slug.len() > 40 {
        return Err(OpsError::Validation(
            "自定义类型 slug 长度需在 2 到 40 字符之间".to_owned(),
        ));
    }
    if !slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        || !slug.chars().next().is_some_and(|c| c.is_ascii_lowercase())
    {
        return Err(OpsError::Validation(
            "自定义类型 slug 必须以小写字母开头，仅允许小写字母、数字、`-` 与 `_`".to_owned(),
        ));
    }
    if RESERVED_SLUGS.contains(&slug.as_str()) {
        return Err(OpsError::Validation(format!(
            "自定义类型 slug `{slug}` 与内置驱动名冲突，请更换名称"
        )));
    }
    Ok(slug)
}

#[derive(Debug, Clone)]
pub struct ParsedHttpCommand {
    pub method: String,
    pub path_and_query: String,
    pub body: Option<String>,
}

/// Parses `<METHOD> <PATH> [BODY]` (e.g. `GET /api/health` or `POST /api/reload {"force":true}`).
pub fn parse_http_command(raw: &str) -> OpsResult<ParsedHttpCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OpsError::Validation("HTTP 命令不能为空".to_owned()));
    }
    let mut parts = trimmed.splitn(3, char::is_whitespace);
    let method_raw = parts.next().unwrap_or("").trim().to_ascii_uppercase();
    if !matches!(
        method_raw.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(OpsError::Validation(format!(
            "不支持的 HTTP 方法 `{method_raw}`（支持 GET/HEAD/OPTIONS/POST/PUT/PATCH/DELETE）"
        )));
    }
    let rest_after_method = trimmed[method_raw.len()..].trim_start();
    if rest_after_method.is_empty() {
        return Err(OpsError::Validation(
            "HTTP 命令缺少请求路径（示例：`GET /api/health`）".to_owned(),
        ));
    }
    let (path_raw, body_opt) = match rest_after_method.find(char::is_whitespace) {
        Some(idx) => {
            let p = rest_after_method[..idx].trim();
            let b = rest_after_method[idx..].trim();
            (p, if b.is_empty() { None } else { Some(b.to_owned()) })
        }
        None => (rest_after_method, None),
    };
    if !path_raw.starts_with('/') {
        return Err(OpsError::Validation(format!(
            "安全约束：HTTP 请求路径必须以 `/` 相对路径开头，禁止重定向至任意外部域名（收到 `{path_raw}`）"
        )));
    }
    Ok(ParsedHttpCommand {
        method: method_raw,
        path_and_query: path_raw.to_owned(),
        body: body_opt,
    })
}

/// Policy evaluator for generic / custom HTTP commands.
/// - `GET` / `HEAD` / `OPTIONS` are built-in read-only (unless explicitly Denied).
/// - `POST` / `PUT` / `PATCH` / `DELETE` require an explicit Allow rule under `--ai` / `--strict`.
pub fn evaluate_generic_http_command(
    raw_cmd: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let parsed = match parse_http_command(raw_cmd) {
        Ok(p) => p,
        Err(err) => {
            return PolicyDecision::NeedConfirm {
                reason: err.to_string(),
                normalized_subject: raw_cmd.trim().to_owned(),
                suggested_pattern: String::new(),
                hint_rules: Vec::new(),
                unauthorizable: true,
            };
        }
    };
    let subject = format!("{} {}", parsed.method, parsed.path_and_query);
    let http_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:") && !r.pattern.starts_with("secret:"))
        .collect();

    // 1. Explicit Deny rules always win
    for rule in http_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
        if policy::glob_match(&rule.pattern, &subject, true)
            || policy::glob_match(&rule.pattern, &parsed.method, true)
        {
            return PolicyDecision::Deny {
                source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                reason: format!(
                    "HTTP 请求被拒绝策略拦截（{} 作用域规则 `{}`）",
                    rule.scope_name, rule.pattern
                ),
                matched_rule: Some(rule.pattern.clone()),
            };
        }
    }

    // 2. Built-in read-only HTTP verbs
    if matches!(parsed.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: format!("readonly_http:{}", parsed.method),
        };
    }

    // 3. Explicit Allow rules
    if let Some(rule) = http_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .find(|r| {
            policy::glob_match(&r.pattern, &subject, true)
                || policy::glob_match(&r.pattern, &parsed.method, true)
        })
    {
        return PolicyDecision::Allow {
            source: format!(
                "policy_allow:{}:{}",
                rule.scope_kind.as_str(),
                rule.scope_name
            ),
            matched_rule: rule.pattern.clone(),
        };
    }

    // 4. Relaxed human mode
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    let path_only = parsed
        .path_and_query
        .split('?')
        .next()
        .unwrap_or(&parsed.path_and_query);
    let suggested = format!("{} {path_only}", parsed.method);
    let broad = format!("{} /*", parsed.method);
    PolicyDecision::NeedConfirm {
        reason: format!(
            "非只读 HTTP 请求 `{}` 尚未配置放行规则，需要人工授权",
            subject
        ),
        normalized_subject: subject,
        suggested_pattern: suggested.clone(),
        hint_rules: vec![suggested, broad],
        unauthorizable: false,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenericHttpResult {
    pub method: String,
    pub url: String,
    pub status_code: u16,
    pub body_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_json: Option<Value>,
    pub elapsed_ms: u64,
    pub via_tunnel: bool,
}

fn parse_url_host_port(url_str: &str) -> OpsResult<(String, String, u16, String)> {
    let trimmed = url_str.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https".to_owned(), r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http".to_owned(), r)
    } else {
        return Err(OpsError::Validation(format!(
            "baseUrl 必须以 http:// 或 https:// 开头（收到 `{trimmed}`）"
        )));
    };
    let (authority, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
        None => (rest, ""),
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':')
        && let Ok(parsed_p) = p.parse::<u16>()
        && parsed_p > 0
    {
        (h.trim_matches(['[', ']']).to_owned(), parsed_p)
    } else {
        (authority.trim_matches(['[', ']']).to_owned(), default_port)
    };
    if host.is_empty() {
        return Err(OpsError::Validation("无效的 baseUrl 主机名".to_owned()));
    }
    Ok((scheme, host, port, base_path.to_owned()))
}

pub async fn execute_custom_http<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    custom_type: Option<&StoredCustomType>,
    raw_command: &str,
    timeout_secs: u64,
) -> OpsResult<GenericHttpResult> {
    let started = Instant::now();
    let parsed_cmd = parse_http_command(raw_command)?;
    let custom_cfg = asset.config.custom.as_ref();

    let base_url = custom_cfg
        .map(|c| c.base_url.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            custom_type
                .map(|ct| ct.default_base_url.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            asset
                .target_host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|h| {
                    if h.starts_with("http://") || h.starts_with("https://") {
                        h.to_owned()
                    } else {
                        let p = asset.target_port.filter(|&p| p > 0).unwrap_or(80);
                        format!("http://{h}:{p}")
                    }
                })
        })
        .ok_or_else(|| {
            OpsError::Validation(format!(
                "资产 `{}` 未配置 custom.baseUrl 或 targetHost",
                asset.name
            ))
        })?;

    let (scheme, orig_host, orig_port, base_path) = parse_url_host_port(&base_url)?;

    // Build host-side template field map (including secrets + optional credential vault ref)
    let mut field_map: HashMap<String, String> = HashMap::new();
    let mut secret_values: Vec<String> = Vec::new();

    if let Some(ct) = custom_type {
        for f in &ct.fields {
            if let Some(def) = f.default_value.as_deref()
                && !def.is_empty()
            {
                field_map.insert(f.name.clone(), def.to_owned());
            }
        }
    }
    if let Some(cfg) = custom_cfg {
        for (k, v) in &cfg.fields {
            field_map.insert(k.clone(), v.clone());
        }
        for (k, v) in &cfg.secret_fields {
            field_map.insert(k.clone(), v.clone());
            if !v.is_empty() {
                secret_values.push(v.clone());
            }
        }
        if let Some(cid) = cfg
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cred = backend.get_credential(token, cid).await?;
            if !cred.username.is_empty() {
                field_map.insert("cred.username".to_owned(), cred.username.clone());
            }
            if let Some(pw) = cred.secret.password.as_deref().filter(|s| !s.is_empty()) {
                field_map.insert("cred.password".to_owned(), pw.to_owned());
                secret_values.push(pw.to_owned());
            }
            if let Some(dom) = cred.secret.domain.as_deref().filter(|s| !s.is_empty()) {
                field_map.insert("cred.domain".to_owned(), dom.to_owned());
            }
        }
    }

    // Dial via unified proxy_chain (supports PeerLink / SSH / SOCKS5 or direct)
    let dialed =
        proxy_chain::dial_for_asset(registry, backend, token, asset, &orig_host, orig_port).await?;

    let sanitized_url = format!(
        "{scheme}://{orig_host}:{orig_port}{base_path}{}",
        parsed_cmd.path_and_query
    );

    let mut injected_headers: Vec<(String, String)> = Vec::new();
    let mut injected_query: Vec<(String, String)> = Vec::new();
    if let Some(ct) = custom_type {
        for inj in &ct.injections {
            let rendered = authtmpl::render_template(&inj.template, &field_map)?;
            match inj.target.trim().to_ascii_lowercase().as_str() {
                "query" => injected_query.push((inj.name.clone(), rendered)),
                _ => injected_headers.push((inj.name.clone(), rendered)),
            }
        }
    }

    let mut actual_url = if dialed.via_tunnel && scheme == "http" {
        format!(
            "http://{}:{}{base_path}{}",
            dialed.dial_host, dialed.dial_port, parsed_cmd.path_and_query
        )
    } else {
        sanitized_url.clone()
    };

    if !injected_query.is_empty() {
        let sep = if actual_url.contains('?') { '&' } else { '?' };
        let qs: Vec<String> = injected_query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        actual_url.push(sep);
        actual_url.push_str(&qs.join("&"));
    }

    let mut client_builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.clamp(1, 120)))
        .no_proxy();
    if dialed.via_tunnel && scheme == "https" {
        let dial_ip: IpAddr = dialed
            .dial_host
            .parse()
            .unwrap_or_else(|_| IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        client_builder = client_builder.resolve(&orig_host, SocketAddr::new(dial_ip, dialed.dial_port));
    }
    let client = client_builder
        .build()
        .map_err(|e| OpsError::Internal(format!("构造 HTTP 客户端失败: {e}")))?;

    let method = Method::from_bytes(parsed_cmd.method.as_bytes())
        .map_err(|e| OpsError::Validation(format!("无效 HTTP 方法: {e}")))?;
    let mut req = client.request(method, &actual_url);

    if dialed.via_tunnel && scheme == "http" {
        let host_hdr = if (scheme == "http" && orig_port == 80) || (scheme == "https" && orig_port == 443)
        {
            orig_host.clone()
        } else {
            format!("{orig_host}:{orig_port}")
        };
        req = req.header(reqwest::header::HOST, host_hdr);
    }

    for (k, v) in injected_headers {
        req = req.header(&k, &v);
    }

    if let Some(body) = parsed_cmd.body {
        if body.starts_with('{') || body.starts_with('[') {
            req = req.header(reqwest::header::CONTENT_TYPE, "application/json");
        }
        req = req.body(body);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| {
            let mut msg = format!("HTTP 请求失败: {e}");
            for s in &secret_values {
                if s.len() >= 4 {
                    msg = msg.replace(s, "[REDACTED]");
                }
            }
            OpsError::DriverConnection(msg)
        })?;

    let status_code = resp.status().as_u16();
    let raw_bytes = resp
        .bytes()
        .await
        .map_err(|e| OpsError::DriverQuery(format!("读取 HTTP 响应体失败: {e}")))?;
    let capped = if raw_bytes.len() > 256 * 1024 {
        &raw_bytes[..256 * 1024]
    } else {
        &raw_bytes[..]
    };
    let mut body_text = String::from_utf8_lossy(capped).into_owned();
    // Redact any accidental reflection of injected secret fields in response body
    for s in &secret_values {
        if s.len() >= 6 {
            body_text = body_text.replace(s, "[REDACTED]");
        }
    }
    let body_json = serde_json::from_str::<Value>(&body_text).ok();

    drop(dialed.lease);

    Ok(GenericHttpResult {
        method: parsed_cmd.method,
        url: sanitized_url,
        status_code,
        body_text,
        body_json,
        elapsed_ms: started.elapsed().as_millis() as u64,
        via_tunnel: dialed.via_tunnel,
    })
}
