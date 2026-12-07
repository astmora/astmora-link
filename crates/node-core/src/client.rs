//! HTTP REST + persistent WebSocket signaling client communicating with `astmora-server`.

use astmora_control_proto::{
    ActionInvokeResponse, ActionSpec, AssetKind, AssetSummary, ClientToServer, DenyCode,
    EndpointCandidate, JoinNodeRequest, JoinNodeResponse, LoginRequest, LoginResponse, RevokePush,
    ServerToClient, WS_AUTH_SIGN_DOMAIN, ws_auth_challenge,
};
use astmora_identity::{
    CapabilitySet, Ed25519PublicKey, NodeId, NodeKeypair, PortProtocol, SignedRelayTicket,
    SignedTicket, TargetRule, X25519PublicKey,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum NodeCoreError {
    #[error("HTTP request error: {0}")]
    Http(reqwest::Error),
    /// Transport-level failure before any HTTP response arrived (server unreachable,
    /// DNS failure, refused connection, timeout while connecting). Carries the base URL
    /// of the control server so CLI layers can render actionable guidance (issue #84).
    #[error("cannot reach server {url}: {source}")]
    Unreachable {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("WebSocket error: {0}")]
    Ws(String),
    #[error("server returned error ({status}): {body}")]
    ServerHttp { status: u16, body: String },
    #[error("connection denied ({code:?}): {reason}")]
    ConnectDenied { code: DenyCode, reason: String },
    #[error("p2p transport error: {0}")]
    P2p(#[from] astmora_p2p::P2pError),
    #[error("identity error: {0}")]
    Identity(#[from] astmora_identity::IdentityError),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("control signaling channel closed")]
    Closed,
    #[error("operation timed out")]
    Timeout,
}

impl From<reqwest::Error> for NodeCoreError {
    /// Classifies transport-level failures as `Unreachable` (carrying the server base URL
    /// for actionable CLI guidance) while keeping every other reqwest error under `Http`.
    fn from(err: reqwest::Error) -> Self {
        let is_transport_failure = err.is_connect()
            || err.is_request()
            || (err.is_timeout() && !err.is_decode());
        if is_transport_failure {
            // Trim the request path so the hint names the server origin, matching what the
            // user passed via `--server` / `linkctl auth`.
            let url = err
                .url()
                .map(|u| {
                    let s = u.as_str();
                    let authority_start = s.find("://").map(|i| i + 3).unwrap_or(0);
                    let path_start = s[authority_start..]
                        .find('/')
                        .map(|i| authority_start + i)
                        .unwrap_or(s.len());
                    s[..path_start].to_string()
                })
                .unwrap_or_default();
            NodeCoreError::Unreachable {
                url,
                source: err,
            }
        } else {
            NodeCoreError::Http(err)
        }
    }
}

impl NodeCoreError {
    /// Human-facing remediation guidance for CLI error exits (`linkctl`, issue #84).
    ///
    /// - connection failures: "无法连接服务器 <url>" + the three standard fixes
    ///   (check the server is running / re-run `linkctl auth` / override `--server`);
    /// - server 401 structured `invalid_access_key` errors: key guidance + the raw code.
    /// Returns `None` when the error has no dedicated hint (callers print the raw error).
    pub fn cli_hint(&self) -> Option<String> {
        match self {
            NodeCoreError::Unreachable { url, .. } => {
                let target = if url.is_empty() { "<server>" } else { url.as_str() };
                Some(format!(
                    "无法连接服务器 {target}\n\
                     请依次检查：\n  \
                     1. MoraLink 服务器是否已启动（控制台/服务进程状态）；\n  \
                     2. 访问密钥配置是否正确（重新执行 `linkctl auth --server <url> --key <key>` 或 `linkctl login`）；\n  \
                     3. 服务器地址是否需要覆盖（`--server <url>` 或环境变量 ASTMORA_SERVER）。"
                ))
            }
            NodeCoreError::ServerHttp { status, body } if *status == 401 => {
                let code = serde_json::from_str::<Value>(body)
                    .ok()
                    .and_then(|v| {
                        v.get("code")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
                if code.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("invalid_access_key")) {
                    Some(format!(
                        "访问密钥无效、已过期或已吊销（code=invalid_access_key）\n\
                         请重新获取访问密钥后执行：`linkctl auth --server <url> --key <新密钥>`（或 `linkctl login`）。"
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GrantPayload {
    pub session_id: u64,
    pub dst_node_id: NodeId,
    pub dst_ed25519_pub: Ed25519PublicKey,
    pub dst_x25519_pub: X25519PublicKey,
    pub dst_endpoints: Vec<EndpointCandidate>,
    pub relay_addrs: Vec<SocketAddr>,
    pub ticket: SignedTicket,
    pub relay_ticket: SignedRelayTicket,
}

#[derive(Debug, Clone)]
pub enum ControlPushEvent {
    IncomingHint {
        session_id: u64,
        src_node_id: NodeId,
        src_endpoints: Vec<EndpointCandidate>,
        relay_addrs: Vec<SocketAddr>,
        relay_ticket: SignedRelayTicket,
    },
    Revoke(RevokePush),
    AssetCatalog(Vec<AssetSummary>),
    ConsoleInvoke {
        request_id: String,
        asset_id: String,
        action: String,
        params: Value,
        virtual_display: Option<i32>,
        timeout_ms: u64,
        granted_caps: CapabilitySet,
        ai: bool,
    },
    AcpProbe {
        request_id: String,
        acp_agent: Option<String>,
        refresh: bool,
        granted_caps: CapabilitySet,
        ai: bool,
    },
    AcpTurnStart {
        turn_id: String,
        request: Value,
        granted_caps: CapabilitySet,
        ai: bool,
    },
    AcpTurnCancel {
        turn_id: String,
    },
    AcpSessionClose {
        agent_id: String,
        window_id: String,
    },
    /// Emitted when `ControlClient` seamlessly reconnects in place (same or failover server).
    Reconnected {
        server_url: String,
        server_urls: Vec<String>,
        relay_addrs: Vec<SocketAddr>,
    },
}

/// Stateless HTTP helper for login, node onboarding, asset catalog, and external asset registration.
#[derive(Clone)]
pub struct HttpControlClient {
    base_url: String,
    http: reqwest::Client,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterExternalAssetRequest {
    pub connector_node_id: Option<NodeId>,
    pub kind: AssetKind,
    pub name: String,
    pub alias: String,
    pub target_host: Option<String>,
    pub target_port: Option<u16>,
    pub target_proto: PortProtocol,
    pub actions: Vec<ActionSpec>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_ids: Vec<String>,
}

pub(crate) fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let after_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = after_scheme.split('/').next().unwrap_or_default();
    let host_part = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host_part.eq_ignore_ascii_case("localhost")
        || host_part
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl HttpControlClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let url = base_url.into().trim_end_matches('/').to_string();
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15));
        if is_loopback_http_url(&url) {
            builder = builder.no_proxy();
        }
        Self {
            base_url: url,
            http: builder.build().expect("reqwest client"),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn ws_control_url(&self) -> String {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{}", self.base_url)
        };
        format!("{ws_base}/ws/v1/control")
    }

    pub async fn login(&self, req: &LoginRequest) -> Result<LoginResponse, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/auth/login", self.base_url))
            .json(req)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn join_node(
        &self,
        req: &JoinNodeRequest,
    ) -> Result<JoinNodeResponse, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/nodes/join", self.base_url))
            .json(req)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn list_assets(&self, access_key: &str) -> Result<Vec<AssetSummary>, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/assets", self.base_url))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn list_assets_json(&self, access_key: &str) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/assets", self.base_url))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(8))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn list_groups(&self, access_key: &str) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/groups", self.base_url))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(8))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn create_group(
        &self,
        access_key: &str,
        body: &Value,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/groups", self.base_url))
            .bearer_auth(access_key.trim())
            .json(body)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn update_group(
        &self,
        access_key: &str,
        group_id: &str,
        body: &Value,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .patch(format!(
                "{}/api/v1/groups/{}",
                self.base_url,
                pct_encode_segment(group_id),
            ))
            .bearer_auth(access_key.trim())
            .json(body)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn delete_group(
        &self,
        access_key: &str,
        group_id: &str,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v1/groups/{}",
                self.base_url,
                pct_encode_segment(group_id),
            ))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn attach_group_assets(
        &self,
        access_key: &str,
        group_id: &str,
        asset_ids: &[String],
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!(
                "{}/api/v1/groups/{}/assets",
                self.base_url,
                pct_encode_segment(group_id),
            ))
            .bearer_auth(access_key.trim())
            .json(&json!({ "asset_ids": asset_ids }))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn detach_group_asset(
        &self,
        access_key: &str,
        group_id: &str,
        asset_id: &str,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v1/groups/{}/assets/{}",
                self.base_url,
                pct_encode_segment(group_id),
                pct_encode_segment(asset_id),
            ))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn set_asset_groups(
        &self,
        access_key: &str,
        asset_id: &str,
        group_ids: &[String],
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .put(format!(
                "{}/api/v1/assets/{}/groups",
                self.base_url,
                pct_encode_segment(asset_id),
            ))
            .bearer_auth(access_key.trim())
            .json(&json!({ "group_ids": group_ids }))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn list_acp_agents(
        &self,
        access_key: &str,
        asset_id: &str,
        refresh: bool,
        ai: bool,
    ) -> Result<Value, NodeCoreError> {
        let timeout = if refresh {
            Duration::from_secs(18)
        } else {
            Duration::from_secs(10)
        };
        let resp = self
            .http
            .get(format!(
                "{}/api/v1/assets/{}/acp/agents?refresh={}&ai={}",
                self.base_url,
                pct_encode_segment(asset_id),
                if refresh { "true" } else { "false" },
                if ai { "true" } else { "false" },
            ))
            .bearer_auth(access_key.trim())
            .timeout(timeout)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn probe_acp_agent(
        &self,
        access_key: &str,
        asset_id: &str,
        acp_agent: &str,
        refresh: bool,
        ai: bool,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!(
                "{}/api/v1/assets/{}/acp/probe",
                self.base_url,
                pct_encode_segment(asset_id),
            ))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(28))
            .json(&json!({
                "acp_agent": acp_agent,
                "refresh": refresh,
                "ai": ai,
            }))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn close_acp_window(
        &self,
        access_key: &str,
        asset_id: &str,
        agent_id: &str,
        window_id: &str,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!(
                "{}/api/v1/assets/{}/acp/close",
                self.base_url,
                pct_encode_segment(asset_id),
            ))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(8))
            .json(&json!({
                "agent_id": agent_id,
                "window_id": window_id,
            }))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub fn acp_ws_url(&self, asset_id: &str, ai: bool) -> Result<String, NodeCoreError> {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            return Err(NodeCoreError::Ws(format!(
                "invalid server base URL '{}'",
                self.base_url
            )));
        };
        Ok(format!(
            "{ws_base}/ws/v1/assets/{}/acp?ai={}",
            pct_encode_segment(asset_id),
            if ai { "true" } else { "false" },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn invoke_asset(
        &self,
        access_key: &str,
        asset_id: &str,
        action: &str,
        params: Value,
        virtual_display: Option<i32>,
        timeout_ms: u64,
        ai: bool,
    ) -> Result<ActionInvokeResponse, NodeCoreError> {
        let http_timeout = Duration::from_millis(timeout_ms.clamp(1_000, 120_000) + 5_000);
        let resp = self
            .http
            .post(format!(
                "{}/api/v1/assets/{}/invoke",
                self.base_url, asset_id
            ))
            .bearer_auth(access_key.trim())
            .timeout(http_timeout)
            .json(&json!({
                "action": action,
                "params": params,
                "virtual_display": virtual_display,
                "timeout_ms": timeout_ms,
                "ai": ai,
            }))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn register_external_asset(
        &self,
        access_key: &str,
        req: &RegisterExternalAssetRequest,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/assets/external", self.base_url))
            .bearer_auth(access_key.trim())
            .json(req)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn update_asset(
        &self,
        access_key: &str,
        asset_id: &str,
        payload: &Value,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .patch(format!(
                "{}/api/v1/assets/{}",
                self.base_url,
                pct_encode_segment(asset_id),
            ))
            .bearer_auth(access_key.trim())
            .json(payload)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn delete_asset(
        &self,
        access_key: &str,
        asset_id: &str,
        force: bool,
    ) -> Result<Value, NodeCoreError> {
        let url = if force {
            format!(
                "{}/api/v1/assets/{}?force=true",
                self.base_url,
                pct_encode_segment(asset_id),
            )
        } else {
            format!(
                "{}/api/v1/assets/{}",
                self.base_url,
                pct_encode_segment(asset_id),
            )
        };
        let resp = self
            .http
            .delete(url)
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn revoke_key(
        &self,
        access_key: &str,
        key_id: &str,
        reason: &str,
    ) -> Result<RevokePush, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/keys/{key_id}/revoke", self.base_url))
            .bearer_auth(access_key.trim())
            .json(&json!({ "reason": reason }))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn health(&self) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/health", self.base_url))
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn get_topology(&self, access_key: &str) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/topology", self.base_url))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub fn ws_ops_ssh_pty_url(
        &self,
        asset_id: &str,
        access_key: &str,
        cols: u32,
        rows: u32,
        otp: Option<&str>,
    ) -> String {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{}", self.base_url)
        };
        let mut url = format!(
            "{ws_base}/ws/v1/ops/ssh/{}/pty?token={}&cols={cols}&rows={rows}",
            pct_encode_segment(asset_id),
            pct_encode_segment(access_key.trim()),
        );
        if let Some(code) = otp.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&otp=");
            url.push_str(&pct_encode_segment(code));
        }
        url
    }

    pub async fn ops_help(&self, access_key: &str, target: &str) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!(
                "{}/api/v1/ops/help/{}",
                self.base_url,
                pct_encode_segment(target.trim())
            ))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_exec(
        &self,
        access_key: &str,
        payload: &Value,
        timeout_secs: u64,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/ops/exec", self.base_url))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(timeout_secs.clamp(5, 190) + 10))
            .json(payload)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_batch(
        &self,
        access_key: &str,
        payload: &Value,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/ops/batch", self.base_url))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(180))
            .json(payload)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_cp_check(
        &self,
        access_key: &str,
        payload: &Value,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/ops/cp/check", self.base_url))
            .bearer_auth(access_key.trim())
            .json(payload)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_sftp_download(
        &self,
        access_key: &str,
        asset_id: &str,
        remote_path: &str,
    ) -> Result<Vec<u8>, NodeCoreError> {
        let resp = self
            .http
            .get(format!(
                "{}/api/v1/ops/ssh/{}/sftp/download?path={}",
                self.base_url,
                pct_encode_segment(asset_id),
                pct_encode_segment(remote_path),
            ))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(180))
            .send()
            .await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            return Err(NodeCoreError::ServerHttp {
                status: status.as_u16(),
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        Ok(bytes.to_vec())
    }

    pub async fn ops_sftp_upload(
        &self,
        access_key: &str,
        asset_id: &str,
        remote_path: &str,
        data: Vec<u8>,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!(
                "{}/api/v1/ops/ssh/{}/sftp/upload?path={}",
                self.base_url,
                pct_encode_segment(asset_id),
                pct_encode_segment(remote_path),
            ))
            .bearer_auth(access_key.trim())
            .timeout(Duration::from_secs(180))
            .body(data)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_list_credentials(&self, access_key: &str) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/ops/credentials", self.base_url))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_get_asset_config(
        &self,
        access_key: &str,
        asset_id: &str,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!(
                "{}/api/v1/ops/assets/{}/config",
                self.base_url,
                pct_encode_segment(asset_id)
            ))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_list_policies(
        &self,
        access_key: &str,
        query: &[(&str, String)],
    ) -> Result<Value, NodeCoreError> {
        let mut req = self
            .http
            .get(format!("{}/api/v1/ops/policies", self.base_url))
            .bearer_auth(access_key.trim());
        if !query.is_empty() {
            req = req.query(query);
        }
        let resp = req.send().await?;
        parse_json_response(resp).await
    }

    pub async fn ops_create_policy(
        &self,
        access_key: &str,
        payload: &Value,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/ops/policies", self.base_url))
            .bearer_auth(access_key.trim())
            .json(payload)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_list_drivers(&self, access_key: &str) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .get(format!("{}/api/v1/ops/drivers", self.base_url))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn ops_delete_policy(
        &self,
        access_key: &str,
        rule_id: &str,
    ) -> Result<Value, NodeCoreError> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v1/ops/policies/{}",
                self.base_url,
                pct_encode_segment(rule_id)
            ))
            .bearer_auth(access_key.trim())
            .send()
            .await?;
        parse_json_response(resp).await
    }

    pub async fn list_audit(
        &self,
        access_key: &str,
        limit: i64,
        asset_id: Option<&str>,
        event: Option<&str>,
        since_secs: Option<i64>,
        until_secs: Option<i64>,
    ) -> Result<Value, NodeCoreError> {
        let mut query: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if let Some(a) = asset_id.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("asset_id", a.to_owned()));
        }
        if let Some(e) = event.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("event", e.to_owned()));
        }
        if let Some(s) = since_secs {
            query.push(("since", s.to_string()));
        }
        if let Some(u) = until_secs {
            query.push(("until", u.to_string()));
        }
        let resp = self
            .http
            .get(format!("{}/api/v1/audit", self.base_url))
            .bearer_auth(access_key.trim())
            .query(&query)
            .send()
            .await?;
        parse_json_response(resp).await
    }

    /// Mints a short-lived single-use `join` key using an authenticated personal/admin access key.
    /// Enables 1-click "Join this PC as a managed Node" right inside the unified desktop app!
    pub async fn mint_join_key(
        &self,
        access_key: &str,
        label: &str,
    ) -> Result<String, NodeCoreError> {
        let resp = self
            .http
            .post(format!("{}/api/v1/keys", self.base_url))
            .bearer_auth(access_key.trim())
            .json(&json!({
                "kind": "join",
                "label": label,
                "max_uses": 1,
            }))
            .send()
            .await?;
        let val: Value = parse_json_response(resp).await?;
        val.get("access_key")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| NodeCoreError::ServerHttp {
                status: 502,
                body: "server did not return access_key when minting join key".into(),
            })
    }
}

async fn parse_json_response<T: for<'de> Deserialize<'de>>(
    resp: reqwest::Response,
) -> Result<T, NodeCoreError> {
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(NodeCoreError::ServerHttp {
            status: status.as_u16(),
            body,
        });
    }
    Ok(resp.json().await?)
}

type PendingGrantsMap =
    Arc<Mutex<HashMap<String, oneshot::Sender<Result<GrantPayload, NodeCoreError>>>>>;

enum ControlOutFrame {
    Json(ClientToServer),
    Ping(Vec<u8>),
}

/// Normalizes and deduplicates a primary Server URL plus optional fallback Server URLs
/// (also splitting comma-separated URL strings cleanly).
pub fn dedup_server_urls(primary: &str, extras: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in std::iter::once(primary).chain(extras.iter().map(String::as_str)) {
        for part in raw.split(',') {
            let norm = part.trim().trim_end_matches('/').to_string();
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

/// Probes candidate Server URLs via `GET /api/v1/health` and returns `(active_url, cluster_urls)`
/// for the first healthy Active Server (following `active_server_url` hints from Standby servers).
pub async fn resolve_active_server_url(
    http: &reqwest::Client,
    candidates: &[String],
) -> Option<(String, Vec<String>)> {
    let mut queue: Vec<String> = Vec::new();
    for c in candidates {
        for norm in dedup_server_urls(c, &[]) {
            if !queue.contains(&norm) {
                queue.push(norm);
            }
        }
    }
    let mut visited: Vec<String> = Vec::new();
    let mut idx = 0;
    while idx < queue.len() {
        let url = queue[idx].clone();
        idx += 1;
        if visited.contains(&url) {
            continue;
        }
        visited.push(url.clone());

        let Ok(resp) = http
            .get(format!("{url}/api/v1/health"))
            .timeout(Duration::from_millis(2500))
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(val) = resp.json::<Value>().await else {
            continue;
        };
        if val.get("ok").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let role = val
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("active");
        let mut discovered: Vec<String> = val
            .get("server_urls")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if role != "standby" {
            if !discovered.contains(&url) {
                discovered.insert(0, url.clone());
            }
            return Some((url, discovered));
        }
        // Standby server: follow its active leader hint immediately!
        if let Some(hint) = val
            .get("active_server_url")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            && !visited.contains(&hint)
        {
            queue.insert(idx, hint);
        }
        for d in discovered {
            if !visited.contains(&d) && !queue.contains(&d) {
                queue.push(d);
            }
        }
    }
    None
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct OpenedWsSession {
    server_url: String,
    server_urls: Vec<String>,
    domain_id: String,
    server_root_pubkey: Ed25519PublicKey,
    virtual_ip: Option<String>,
    overlay_cidr: String,
    relay_addrs: Vec<SocketAddr>,
    ws_stream: WsStream,
}

async fn open_ws_session(
    server_http_url: &str,
    local_keys: &NodeKeypair,
    access_key: Option<String>,
    connect_timeout: Duration,
) -> Result<OpenedWsSession, NodeCoreError> {
    let normalized_url = server_http_url.trim().trim_end_matches('/').to_string();
    let ws_url = HttpControlClient::new(&normalized_url).ws_control_url();
    let (ws_stream, _) = tokio::time::timeout(
        connect_timeout,
        tokio_tungstenite::connect_async_with_config(&ws_url, None, true),
    )
    .await
    .map_err(|_| NodeCoreError::Timeout)?
    .map_err(|e| NodeCoreError::Ws(e.to_string()))?;
    let (mut ws_sink, mut ws_rx) = ws_stream.split();

    let now = unix_now_secs();
    let node_id = local_keys.node_id();
    let sig = local_keys.sign(WS_AUTH_SIGN_DOMAIN, &ws_auth_challenge(&node_id, now));
    let auth_msg = ClientToServer::Authenticate {
        node_id,
        ed25519_pub: local_keys.ed25519_public(),
        x25519_pub: local_keys.x25519_public(),
        access_key,
        timestamp: now,
        signature_b64: B64.encode(sig),
    };
    let auth_text = serde_json::to_string(&auth_msg)?;
    tokio::time::timeout(Duration::from_secs(10), ws_sink.send(Message::Text(auth_text)))
        .await
        .map_err(|_| NodeCoreError::Timeout)?
        .map_err(|e| NodeCoreError::Ws(e.to_string()))?;

    let (domain_id, server_root_pubkey, virtual_ip, overlay_cidr, relay_addrs, mut server_urls) =
        loop {
            let Some(frame) = tokio::time::timeout(Duration::from_secs(10), ws_rx.next())
                .await
                .map_err(|_| NodeCoreError::Timeout)?
            else {
                return Err(NodeCoreError::Closed);
            };
            let msg = frame.map_err(|e| NodeCoreError::Ws(e.to_string()))?;
            if let Message::Text(text) = msg {
                match serde_json::from_str::<ServerToClient>(&text)? {
                    ServerToClient::Authenticated {
                        domain_id,
                        server_root_pubkey,
                        virtual_ip,
                        overlay_cidr,
                        relay_addrs,
                        server_urls,
                    } => {
                        let effective_overlay = overlay_cidr
                            .as_deref()
                            .and_then(astmora_p2p::link::parse_overlay_cidr)
                            .map(|(net, pfx)| format!("{net}/{pfx}"))
                            .unwrap_or_else(|| {
                                astmora_p2p::link::DEFAULT_OVERLAY_CIDR.to_string()
                            });
                        let _ = astmora_p2p::link::set_overlay_cidr_str(&effective_overlay);
                        break (
                            domain_id,
                            server_root_pubkey,
                            virtual_ip,
                            effective_overlay,
                            relay_addrs,
                            server_urls,
                        );
                    }
                    ServerToClient::ConnectDeny { code, reason, .. } => {
                        return Err(NodeCoreError::ConnectDenied { code, reason });
                    }
                    _ => {}
                }
            }
        };
    if server_urls.is_empty() {
        server_urls.push(normalized_url.clone());
    }
    let ws_stream = ws_sink
        .reunite(ws_rx)
        .map_err(|_| NodeCoreError::Ws("failed to reunite control websocket".into()))?;
    Ok(OpenedWsSession {
        server_url: normalized_url,
        server_urls,
        domain_id,
        server_root_pubkey,
        virtual_ip,
        overlay_cidr,
        relay_addrs,
        ws_stream,
    })
}

async fn open_any_ws_session(
    candidate_urls: &[String],
    local_keys: &NodeKeypair,
    access_key: Option<String>,
    connect_timeout: Duration,
) -> Result<OpenedWsSession, NodeCoreError> {
    let mut candidates = Vec::new();
    for u in candidate_urls {
        for norm in dedup_server_urls(u, &[]) {
            if !candidates.contains(&norm) {
                candidates.push(norm);
            }
        }
    }
    if candidates.is_empty() {
        return Err(NodeCoreError::Ws("no server_url configured".into()));
    }
    if candidates.len() == 1 {
        return open_ws_session(&candidates[0], local_keys, access_key, connect_timeout).await;
    }

    let probe_http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let mut ordered = Vec::new();
    if let Some((active, discovered)) = resolve_active_server_url(&probe_http, &candidates).await {
        ordered.push(active);
        for u in discovered.into_iter().chain(candidates.into_iter()) {
            if !ordered.contains(&u) {
                ordered.push(u);
            }
        }
    } else {
        ordered = candidates;
    }

    let mut last_err = NodeCoreError::Closed;
    for url in ordered {
        match open_ws_session(&url, local_keys, access_key.clone(), connect_timeout).await {
            Ok(session) => return Ok(session),
            Err(e) => {
                tracing::debug!(server = %url, "control connect attempt failed, trying next server: {e}");
                last_err = e;
            }
        }
    }
    Err(last_err)
}

async fn dispatch_server_text(
    text: &str,
    pending_grants: &PendingGrantsMap,
    cached_catalog: &Arc<std::sync::RwLock<Vec<AssetSummary>>>,
    push_tx: &mpsc::Sender<ControlPushEvent>,
) {
    let Ok(msg) = serde_json::from_str::<ServerToClient>(text) else {
        return;
    };
    match msg {
        ServerToClient::ConnectGrant {
            request_id,
            session_id,
            dst_node_id,
            dst_ed25519_pub,
            dst_x25519_pub,
            dst_endpoints,
            relay_addrs,
            ticket,
            relay_ticket,
        } => {
            if let Some(reply) = pending_grants.lock().unwrap().remove(&request_id) {
                let _ = reply.send(Ok(GrantPayload {
                    session_id,
                    dst_node_id,
                    dst_ed25519_pub,
                    dst_x25519_pub,
                    dst_endpoints,
                    relay_addrs,
                    ticket,
                    relay_ticket,
                }));
            }
        }
        ServerToClient::ConnectDeny {
            request_id,
            code,
            reason,
        } => {
            if let Some(reply) = pending_grants.lock().unwrap().remove(&request_id) {
                let _ = reply.send(Err(NodeCoreError::ConnectDenied { code, reason }));
            }
        }
        ServerToClient::IncomingHint {
            session_id,
            src_node_id,
            src_endpoints,
            relay_addrs,
            relay_ticket,
            ..
        } => {
            let _ = push_tx
                .send(ControlPushEvent::IncomingHint {
                    session_id,
                    src_node_id,
                    src_endpoints,
                    relay_addrs,
                    relay_ticket,
                })
                .await;
        }
        ServerToClient::Revoke(push) => {
            let _ = push_tx.send(ControlPushEvent::Revoke(push)).await;
        }
        ServerToClient::AssetCatalogSnapshot { assets } => {
            *cached_catalog.write().unwrap() = assets.clone();
            let _ = push_tx.try_send(ControlPushEvent::AssetCatalog(assets));
        }
        ServerToClient::ConsoleInvoke {
            request_id,
            asset_id,
            action,
            params,
            virtual_display,
            timeout_ms,
            granted_caps,
            ai,
        } => {
            let _ = push_tx
                .send(ControlPushEvent::ConsoleInvoke {
                    request_id,
                    asset_id,
                    action,
                    params,
                    virtual_display,
                    timeout_ms,
                    granted_caps,
                    ai,
                })
                .await;
        }
        ServerToClient::AcpProbe {
            request_id,
            acp_agent,
            refresh,
            granted_caps,
            ai,
        } => {
            let _ = push_tx
                .send(ControlPushEvent::AcpProbe {
                    request_id,
                    acp_agent,
                    refresh,
                    granted_caps,
                    ai,
                })
                .await;
        }
        ServerToClient::AcpTurnStart {
            turn_id,
            request,
            granted_caps,
            ai,
        } => {
            let _ = push_tx
                .send(ControlPushEvent::AcpTurnStart {
                    turn_id,
                    request,
                    granted_caps,
                    ai,
                })
                .await;
        }
        ServerToClient::AcpTurnCancel { turn_id } => {
            let _ = push_tx
                .send(ControlPushEvent::AcpTurnCancel { turn_id })
                .await;
        }
        ServerToClient::AcpSessionClose {
            agent_id,
            window_id,
        } => {
            let _ = push_tx
                .send(ControlPushEvent::AcpSessionClose {
                    agent_id,
                    window_id,
                })
                .await;
        }
        _ => {}
    }
}

/// Authenticated persistent WebSocket signaling connection to `astmora-server`.
pub struct ControlClient {
    server_url: Arc<std::sync::RwLock<String>>,
    server_urls: Arc<std::sync::RwLock<Vec<String>>>,
    domain_id: String,
    server_root_pubkey: Ed25519PublicKey,
    virtual_ip: Option<String>,
    overlay_cidr: String,
    relay_addrs: Arc<std::sync::RwLock<Vec<SocketAddr>>>,
    out_tx: mpsc::UnboundedSender<ControlOutFrame>,
    pending_grants: PendingGrantsMap,
    push_rx: tokio::sync::Mutex<mpsc::Receiver<ControlPushEvent>>,
    cached_catalog: Arc<std::sync::RwLock<Vec<AssetSummary>>>,
    last_rx_ms: Arc<AtomicU64>,
    dead_notify: Arc<Notify>,
    shutdown_flag: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    tasks: Vec<JoinHandle<()>>,
}

impl ControlClient {
    /// Connects to the first reachable Active Server among `candidate_urls` (auto-following
    /// Standby hints and handling primary failover seamlessly).
    pub async fn connect_any(
        candidate_urls: &[String],
        local_keys: &NodeKeypair,
        access_key: Option<String>,
    ) -> Result<Self, NodeCoreError> {
        Self::open_with_candidates(candidate_urls, local_keys, access_key).await
    }

    pub async fn connect(
        server_http_url: &str,
        local_keys: &NodeKeypair,
        access_key: Option<String>,
    ) -> Result<Self, NodeCoreError> {
        let candidates = dedup_server_urls(server_http_url, &[]);
        Self::open_with_candidates(&candidates, local_keys, access_key).await
    }

    async fn open_with_candidates(
        candidates: &[String],
        local_keys: &NodeKeypair,
        access_key: Option<String>,
    ) -> Result<Self, NodeCoreError> {
        let initial = open_any_ws_session(
            candidates,
            local_keys,
            access_key.clone(),
            Duration::from_secs(12),
        )
        .await?;

        let server_url = Arc::new(std::sync::RwLock::new(initial.server_url.clone()));
        let server_urls = Arc::new(std::sync::RwLock::new(initial.server_urls.clone()));
        let relay_addrs = Arc::new(std::sync::RwLock::new(initial.relay_addrs.clone()));
        let domain_id = initial.domain_id.clone();
        let server_root_pubkey = initial.server_root_pubkey;
        let virtual_ip = initial.virtual_ip.clone();
        let overlay_cidr = initial.overlay_cidr.clone();

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ControlOutFrame>();
        let pending_grants: PendingGrantsMap = Arc::new(Mutex::new(HashMap::new()));
        let (push_tx, push_rx) = mpsc::channel(128);
        let cached_catalog: Arc<std::sync::RwLock<Vec<AssetSummary>>> =
            Arc::new(std::sync::RwLock::new(Vec::new()));
        let last_rx_ms = Arc::new(AtomicU64::new(unix_now_ms()));
        let dead_notify = Arc::new(Notify::new());
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let connected = Arc::new(AtomicBool::new(true));

        let reconnect_keys = NodeKeypair::from_secret_bytes(
            *local_keys.ed25519_secret_bytes(),
            *local_keys.x25519_secret_bytes(),
        );
        let reconnect_access_key = access_key;
        let sup_server_url = server_url.clone();
        let sup_server_urls = server_urls.clone();
        let sup_relay_addrs = relay_addrs.clone();
        let sup_pending = pending_grants.clone();
        let sup_catalog = cached_catalog.clone();
        let sup_last_rx = last_rx_ms.clone();
        let sup_dead = dead_notify.clone();
        let sup_shutdown = shutdown_flag.clone();
        let sup_connected = connected.clone();

        let session_task = tokio::spawn(async move {
            let mut active_ws = Some(initial.ws_stream);
            let mut backoff_secs = 1u64;

            loop {
                if sup_shutdown.load(Ordering::Acquire) {
                    break;
                }

                let ws_stream = match active_ws.take() {
                    Some(s) => s,
                    None => {
                        while out_rx.try_recv().is_ok() {}
                        let cur_url = sup_server_url.read().unwrap().clone();
                        let cur_urls = sup_server_urls.read().unwrap().clone();
                        let candidates = dedup_server_urls("", &[cur_urls, vec![cur_url]].concat());
                        match open_any_ws_session(
                            &candidates,
                            &reconnect_keys,
                            reconnect_access_key.clone(),
                            Duration::from_secs(6),
                        )
                        .await
                        {
                            Ok(opened) => {
                                if opened.server_root_pubkey != server_root_pubkey {
                                    tracing::warn!(
                                        server = %opened.server_url,
                                        "reconnected server root pubkey changed; rebuilding runtime"
                                    );
                                    break;
                                }
                                let merged_urls =
                                    dedup_server_urls(&opened.server_url, &opened.server_urls);
                                *sup_server_url.write().unwrap() = opened.server_url.clone();
                                *sup_server_urls.write().unwrap() = merged_urls.clone();
                                *sup_relay_addrs.write().unwrap() = opened.relay_addrs.clone();
                                sup_last_rx.store(unix_now_ms(), Ordering::Release);
                                sup_connected.store(true, Ordering::Release);
                                backoff_secs = 1;
                                tracing::info!(
                                    server = %opened.server_url,
                                    "control signaling reconnected in place (data plane preserved)"
                                );
                                let _ = push_tx
                                    .send(ControlPushEvent::Reconnected {
                                        server_url: opened.server_url,
                                        server_urls: merged_urls,
                                        relay_addrs: opened.relay_addrs,
                                    })
                                    .await;
                                opened.ws_stream
                            }
                            Err(NodeCoreError::ConnectDenied { code, reason })
                                if matches!(
                                    code,
                                    DenyCode::Unauthorized
                                        | DenyCode::InvalidAccessKey
                                        | DenyCode::AccountDisabled
                                        | DenyCode::NodeDisabled
                                ) =>
                            {
                                tracing::warn!(
                                    ?code,
                                    %reason,
                                    "fatal control denial during hot-reconnect; exiting control task"
                                );
                                break;
                            }
                            Err(e) => {
                                tracing::debug!(
                                    retry_secs = backoff_secs,
                                    "control hot-reconnect attempt failed: {e}"
                                );
                                let wait = Duration::from_secs(backoff_secs);
                                backoff_secs = match backoff_secs {
                                    1 => 2,
                                    2 => 3,
                                    _ => 5,
                                };
                                tokio::select! {
                                    () = sup_dead.notified() => {
                                        if sup_shutdown.load(Ordering::Acquire) {
                                            break;
                                        }
                                    }
                                    () = tokio::time::sleep(wait) => {}
                                }
                                continue;
                            }
                        }
                    }
                };

                let (mut ws_sink, mut ws_rx) = ws_stream.split();
                let mut ping_tick = tokio::time::interval(Duration::from_secs(15));
                ping_tick.tick().await;
                let mut last_activity = Instant::now();
                let session_started = Instant::now();

                loop {
                    tokio::select! {
                        () = sup_dead.notified() => {
                            break;
                        }
                        _ = ping_tick.tick() => {
                            if last_activity.elapsed() >= Duration::from_secs(40) {
                                break;
                            }
                            let sent = tokio::time::timeout(
                                Duration::from_secs(10),
                                ws_sink.send(Message::Ping(b"ml".to_vec())),
                            )
                            .await;
                            if !matches!(sent, Ok(Ok(()))) {
                                break;
                            }
                        }
                        maybe_frame = out_rx.recv() => {
                            let Some(frame) = maybe_frame else {
                                sup_shutdown.store(true, Ordering::Release);
                                break;
                            };
                            let ws_msg = match frame {
                                ControlOutFrame::Json(msg) => {
                                    let Ok(text) = serde_json::to_string(&msg) else {
                                        continue;
                                    };
                                    Message::Text(text)
                                }
                                ControlOutFrame::Ping(payload) => Message::Ping(payload),
                            };
                            let sent = tokio::time::timeout(
                                Duration::from_secs(10),
                                ws_sink.send(ws_msg),
                            )
                            .await;
                            if !matches!(sent, Ok(Ok(()))) {
                                break;
                            }
                        }
                        frame_res = ws_rx.next() => {
                            match frame_res {
                                Some(Ok(frame)) => {
                                    last_activity = Instant::now();
                                    sup_last_rx.store(unix_now_ms(), Ordering::Release);
                                    match frame {
                                        Message::Text(text) => {
                                            dispatch_server_text(
                                                &text,
                                                &sup_pending,
                                                &sup_catalog,
                                                &push_tx,
                                            )
                                            .await;
                                        }
                                        Message::Close(_) => break,
                                        _ => {}
                                    }
                                }
                                _ => break,
                            }
                        }
                    }
                }

                sup_connected.store(false, Ordering::Release);
                sup_pending.lock().unwrap().clear();
                while out_rx.try_recv().is_ok() {}
                if sup_shutdown.load(Ordering::Acquire) {
                    break;
                }
                if session_started.elapsed() >= Duration::from_secs(10) {
                    backoff_secs = 1;
                }
                let cur_url = sup_server_url.read().unwrap().clone();
                tracing::warn!(
                    server = %cur_url,
                    "control signaling disconnected; reconnecting in place while keeping data plane & exit network alive"
                );
            }
            sup_connected.store(false, Ordering::Release);
            sup_pending.lock().unwrap().clear();
        });

        Ok(Self {
            server_url,
            server_urls,
            domain_id,
            server_root_pubkey,
            virtual_ip,
            overlay_cidr,
            relay_addrs,
            out_tx,
            pending_grants,
            push_rx: tokio::sync::Mutex::new(push_rx),
            cached_catalog,
            last_rx_ms,
            dead_notify,
            shutdown_flag,
            connected,
            tasks: vec![session_task],
        })
    }

    pub fn connected_server_url(&self) -> String {
        self.server_url.read().unwrap().clone()
    }

    pub fn server_urls(&self) -> Vec<String> {
        self.server_urls.read().unwrap().clone()
    }

    pub fn cached_assets(&self) -> Vec<AssetSummary> {
        self.cached_catalog.read().unwrap().clone()
    }

    pub fn domain_id(&self) -> &str {
        &self.domain_id
    }

    pub fn server_root_pubkey(&self) -> Ed25519PublicKey {
        self.server_root_pubkey
    }

    pub fn virtual_ip(&self) -> Option<&str> {
        self.virtual_ip.as_deref()
    }

    pub fn overlay_cidr(&self) -> &str {
        &self.overlay_cidr
    }

    pub fn relay_addrs(&self) -> Vec<SocketAddr> {
        self.relay_addrs.read().unwrap().clone()
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub fn is_closed(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire) || self.out_tx.is_closed()
    }

    pub fn send_console_result(
        &self,
        request_id: String,
        response: ActionInvokeResponse,
    ) -> Result<(), NodeCoreError> {
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::ConsoleInvokeResult {
                request_id,
                response,
            }))
            .map_err(|_| NodeCoreError::Closed)
    }

    pub fn send_heartbeat(
        &self,
        endpoints: Vec<EndpointCandidate>,
        actions: Vec<ActionSpec>,
        active_sessions: u32,
    ) -> Result<(), NodeCoreError> {
        self.send_heartbeat_with_exit(endpoints, actions, active_sessions, None)
    }

    pub fn send_heartbeat_with_exit(
        &self,
        endpoints: Vec<EndpointCandidate>,
        actions: Vec<ActionSpec>,
        active_sessions: u32,
        advertise_exit: Option<bool>,
    ) -> Result<(), NodeCoreError> {
        self.send_heartbeat_full(endpoints, actions, active_sessions, advertise_exit, Vec::new())
    }

    pub fn send_heartbeat_full(
        &self,
        endpoints: Vec<EndpointCandidate>,
        actions: Vec<ActionSpec>,
        active_sessions: u32,
        advertise_exit: Option<bool>,
        acp_agents: Vec<Value>,
    ) -> Result<(), NodeCoreError> {
        self.send_heartbeat_with_routes(
            endpoints,
            actions,
            active_sessions,
            advertise_exit,
            None,
            acp_agents,
        )
    }

    pub fn send_heartbeat_with_routes(
        &self,
        endpoints: Vec<EndpointCandidate>,
        actions: Vec<ActionSpec>,
        active_sessions: u32,
        advertise_exit: Option<bool>,
        advertise_routes: Option<Vec<String>>,
        acp_agents: Vec<Value>,
    ) -> Result<(), NodeCoreError> {
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::Heartbeat {
                endpoints,
                actions,
                active_sessions,
                advertise_exit,
                advertise_routes,
                acp_agents,
            }))
            .map_err(|_| NodeCoreError::Closed)
    }

    pub fn send_acp_catalog_update(&self, acp_agents: Vec<Value>) -> Result<(), NodeCoreError> {
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::AcpCatalogUpdate {
                acp_agents,
            }))
            .map_err(|_| NodeCoreError::Closed)
    }

    pub fn send_acp_probe_result(
        &self,
        request_id: String,
        agent: Option<Value>,
        acp_agents: Vec<Value>,
        error: Option<String>,
    ) -> Result<(), NodeCoreError> {
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::AcpProbeResult {
                request_id,
                agent,
                acp_agents,
                error,
            }))
            .map_err(|_| NodeCoreError::Closed)
    }

    pub fn send_acp_event(&self, turn_id: String, event: Value) -> Result<(), NodeCoreError> {
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::AcpEvent {
                turn_id,
                event,
            }))
            .map_err(|_| NodeCoreError::Closed)
    }

    pub fn send_acp_turn_done(
        &self,
        turn_id: String,
        ok: bool,
        outcome: Option<Value>,
        error: Option<String>,
        acp_agents: Vec<Value>,
    ) -> Result<(), NodeCoreError> {
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::AcpTurnDone {
                turn_id,
                ok,
                outcome,
                error,
                acp_agents,
            }))
            .map_err(|_| NodeCoreError::Closed)
    }

    /// Sends an immediate WebSocket Ping and forces teardown if no Pong/frame arrives within 4s.
    /// Ideal after Android Doze wakeups or Wi-Fi/5G network roams to kill half-open TCP sockets fast.
    pub fn poke_liveness(&self) {
        let before = self.last_rx_ms.load(Ordering::Acquire);
        if self
            .out_tx
            .send(ControlOutFrame::Ping(b"poke".to_vec()))
            .is_err()
        {
            self.dead_notify.notify_waiters();
            return;
        }
        let last_rx = self.last_rx_ms.clone();
        let dead = self.dead_notify.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            if last_rx.load(Ordering::Acquire) == before {
                dead.notify_waiters();
            }
        });
    }

    pub async fn request_connect_asset(
        &self,
        session_id: u64,
        asset_id: &str,
        requested_caps: CapabilitySet,
        requested_targets: Vec<TargetRule>,
    ) -> Result<GrantPayload, NodeCoreError> {
        let request_id = Uuid::now_v7().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending_grants
            .lock()
            .unwrap()
            .insert(request_id.clone(), tx);
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::ConnectAssetRequest {
                request_id: request_id.clone(),
                session_id,
                asset_id: asset_id.to_string(),
                requested_caps,
                requested_targets,
            }))
            .map_err(|_| NodeCoreError::Closed)?;
        tokio::time::timeout(Duration::from_secs(6), rx)
            .await
            .map_err(|_| NodeCoreError::Timeout)?
            .map_err(|_| NodeCoreError::Closed)?
    }

    pub async fn request_connect_node(
        &self,
        session_id: u64,
        dst_node_id: NodeId,
        target_asset_id: Option<String>,
        requested_caps: CapabilitySet,
        requested_targets: Vec<TargetRule>,
    ) -> Result<GrantPayload, NodeCoreError> {
        let request_id = Uuid::now_v7().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending_grants
            .lock()
            .unwrap()
            .insert(request_id.clone(), tx);
        self.out_tx
            .send(ControlOutFrame::Json(ClientToServer::ConnectNodeRequest {
                request_id,
                session_id,
                dst_node_id,
                target_asset_id,
                requested_caps,
                requested_targets,
            }))
            .map_err(|_| NodeCoreError::Closed)?;
        tokio::time::timeout(Duration::from_secs(6), rx)
            .await
            .map_err(|_| NodeCoreError::Timeout)?
            .map_err(|_| NodeCoreError::Closed)?
    }

    pub async fn recv_push(&self) -> Option<ControlPushEvent> {
        self.push_rx.lock().await.recv().await
    }

    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        self.connected.store(false, Ordering::Release);
        self.dead_notify.notify_waiters();
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Drop for ControlClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn pct_encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod hot_reconnect_tests {
    use super::*;
    use axum::{
        Router,
        extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade},
        routing::get,
    };
    use std::sync::atomic::AtomicUsize;

    async fn spawn_mock_ws_server(
        listener: tokio::net::TcpListener,
        server_kp: NodeKeypair,
        server_url: String,
        relay_port: u16,
        conn_count: Arc<AtomicUsize>,
    ) -> JoinHandle<()> {
        let server_pubkey = server_kp.ed25519_public();
        let app = Router::new().route(
            "/ws/v1/control",
            get(move |ws: WebSocketUpgrade| {
                let url = server_url.clone();
                let count = conn_count.clone();
                async move {
                    ws.on_upgrade(move |mut sock: WebSocket| async move {
                        let idx = count.fetch_add(1, Ordering::SeqCst);
                        while let Some(Ok(msg)) = sock.recv().await {
                            if let AxumWsMsg::Text(txt) = msg
                                && let Ok(ClientToServer::Authenticate { .. }) =
                                    serde_json::from_str::<ClientToServer>(&txt)
                            {
                                let auth = ServerToClient::Authenticated {
                                    domain_id: "test.hot.reconnect".into(),
                                    server_root_pubkey: server_pubkey,
                                    virtual_ip: Some("10.123.45.99".into()),
                                    overlay_cidr: Some("10.123.45.0/24".into()),
                                    relay_addrs: vec![
                                        SocketAddr::from(([127, 0, 0, 1], relay_port)),
                                    ],
                                    server_urls: vec![url.clone()],
                                };
                                let _ = sock
                                    .send(AxumWsMsg::Text(serde_json::to_string(&auth).unwrap().into()))
                                    .await;
                                // Drop the first connection immediately after auth to simulate
                                // a server restart / control failover; keep the second open.
                                if idx == 0 {
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    let _ = sock.close().await;
                                    return;
                                }
                            }
                        }
                    })
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        })
    }

    #[tokio::test]
    async fn control_client_hot_reconnects_in_place_without_closing_push_channel() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{addr}");
        let server_kp = NodeKeypair::generate();
        let conn_count = Arc::new(AtomicUsize::new(0));
        let srv_task = spawn_mock_ws_server(
            listener,
            server_kp,
            server_url.clone(),
            16880,
            conn_count.clone(),
        )
        .await;

        let client_kp = NodeKeypair::generate();
        let client = ControlClient::connect(&server_url, &client_kp, None)
            .await
            .unwrap();
        assert!(!client.is_closed());

        let ev = tokio::time::timeout(Duration::from_secs(6), client.recv_push())
            .await
            .expect("must receive Reconnected push event without timing out")
            .expect("push channel must stay open across hot reconnect");
        match ev {
            ControlPushEvent::Reconnected {
                server_url: got_url,
                server_urls,
                relay_addrs,
            } => {
                assert_eq!(got_url, server_url);
                assert_eq!(server_urls, vec![server_url.clone()]);
                assert_eq!(
                    relay_addrs,
                    vec![SocketAddr::from(([127, 0, 0, 1], 16880))]
                );
            }
            other => panic!("unexpected push event: {other:?}"),
        }
        assert!(conn_count.load(Ordering::SeqCst) >= 2);
        assert!(client.is_connected());
        assert!(!client.is_closed());

        client.shutdown();
        assert!(client.is_closed());
        srv_task.abort();
    }
}
