//! Local-first Ops engine backend for desktop and node daemons (`local-ops` feature).
//!
//! Routing semantics:
//! - **Default (`host_node_id == None`, no proxy configured)**: dials the target `(host, port)`
//!   DIRECTLY from this local machine's network stack (zero bounce through the cloud control
//!   server, matching local LAN / VPN / IP-whitelisted firewalls at full local speed).
//! - **Configured Proxy / Connector (`host_node_id == Some(peer)`)**:
//!   - If `peer == local_node_id`: dials directly from this local machine (zero loopback tunnel).
//!   - If `peer != local_node_id`: opens a direct P2P `PeerLink` `PortForward` tunnel straight
//!     from this local node to the Connector node, which dials `(target_host, target_port)`.
//! - **Metadata, encrypted credentials, policy rules, cross-device approvals, and audit logs**:
//!   remain centralized on the control server and are fetched via `/api/v1/ops/local-bridge/*`.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use astmora_control_proto::AssetKind;
use astmora_identity::{Capability, CapabilitySet, NodeId, NodeKeypair, PortProtocol, TargetRule};
use astmora_ops::{
    AccountOpsSettings, ApprovalRequest, ApprovalWaitOutcome, AssetOpsConfig,
    CreateOpsPolicyRuleInput, DialEndpoint, OpsBackend, OpsError, OpsFuture, OpsPolicyRule,
    OpsResult, PolicyScopeKind, ResolvedOpsAsset, SessionGrant, StoredCustomType,
    StoredOpsCredential, StoredOpsSnippet,
};
use astmora_p2p::{ConnectConfig, StreamHeader, StreamKind};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as AxumPath, Request as AxumRequest, State as AxumState},
    response::{IntoResponse, Response as AxumResponse},
    routing::any,
};
use rand::RngCore;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::watch};
use tracing::{debug, warn};

use crate::local_console::LocalConsoleState;

struct LocalPeerLinkTunnelLease {
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for LocalPeerLinkTunnelLease {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Returns true if a `/api/v1/{*path}` subpath is a data-plane Ops route handled locally by
/// `astmora_ops::build_local_data_ops_router` on this node.
pub(crate) fn is_local_data_ops_subpath(subpath: &str) -> bool {
    let p = subpath.trim_start_matches('/');
    if p == "ops/exec"
        || p == "ops/batch"
        || p == "ops/test-connection"
        || p == "ops/ssh/batch-exec"
        || p == "ops/mysql/schema-diff"
    {
        return true;
    }
    if p.starts_with("ops/ssh/")
        || p.starts_with("ops/mysql/")
        || p.starts_with("ops/db/")
        || p.starts_with("ops/redis/")
        || p.starts_with("ops/docker/")
        || p.starts_with("ops/s3/")
        || p.starts_with("ops/es/")
    {
        return true;
    }
    if let Some(rest) = p.strip_prefix("ops/assets/")
        && rest.ends_with("/test")
    {
        return true;
    }
    false
}

/// Returns true if a `/ws/v1/ops/{*path}` subpath is handled locally (interactive SSH PTY or Redis Pub/Sub).
pub(crate) fn is_local_ws_ops_subpath(subpath: &str) -> bool {
    let p = subpath.trim_start_matches('/');
    (p.starts_with("ssh/") && p.ends_with("/pty"))
        || (p.starts_with("redis/") && p.ends_with("/pubsub"))
}

/// `OpsBackend` implementation hosted inside a local `moralink-node` or ephemeral `linkctl` process.
pub struct LocalNodeOpsBackend {
    http: reqwest::Client,
    local_node_id: NodeId,
    self_machine_node_id: Option<NodeId>,
    dial_origin: &'static str,
    allow_ephemeral_controller_p2p: bool,
    keys: Arc<NodeKeypair>,
    server_url_fn: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    live_node_fn: Arc<dyn Fn() -> Option<Arc<LocalConsoleState>> + Send + Sync>,
    ephemeral_session: tokio::sync::Mutex<
        Option<(String, String, Arc<crate::runtime::ControllerSession>)>,
    >,
}

impl LocalNodeOpsBackend {
    pub fn new(
        http: reqwest::Client,
        local_node_id: NodeId,
        keys: Arc<NodeKeypair>,
        server_url_fn: Arc<dyn Fn() -> Option<String> + Send + Sync>,
        live_node_fn: Arc<dyn Fn() -> Option<Arc<LocalConsoleState>> + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            http,
            local_node_id,
            self_machine_node_id: None,
            dial_origin: "local-node",
            allow_ephemeral_controller_p2p: false,
            keys,
            server_url_fn,
            live_node_fn,
            ephemeral_session: tokio::sync::Mutex::new(None),
        })
    }

    pub fn new_cli_ephemeral(
        http: reqwest::Client,
        keys: Arc<NodeKeypair>,
        self_machine_node_id: Option<NodeId>,
        server_url: String,
    ) -> Arc<Self> {
        let local_node_id = keys.node_id();
        Arc::new(Self {
            http,
            local_node_id,
            self_machine_node_id,
            dial_origin: "local-cli",
            allow_ephemeral_controller_p2p: true,
            keys,
            server_url_fn: Arc::new(move || Some(server_url.clone())),
            live_node_fn: Arc::new(|| None),
            ephemeral_session: tokio::sync::Mutex::new(None),
        })
    }

    async fn get_or_connect_ephemeral_session(
        &self,
        raw_key: &str,
    ) -> OpsResult<Arc<crate::runtime::ControllerSession>> {
        let server_url = self.resolve_server_url()?;
        let trimmed_key = raw_key.trim().to_owned();
        let mut guard = self.ephemeral_session.lock().await;
        if let Some((ref cached_url, ref cached_key, ref sess)) = *guard
            && cached_url == &server_url
            && cached_key == &trimmed_key
            && !sess.is_closed()
        {
            return Ok(sess.clone());
        }
        let sess = Arc::new(
            crate::runtime::ControllerSession::connect(
                &server_url,
                trimmed_key.clone(),
                self.keys.clone(),
            )
            .await
            .map_err(|e| OpsError::DriverConnection(format!("建立本机 P2P 控制器会话失败: {e}")))?,
        );
        *guard = Some((server_url, trimmed_key, sess.clone()));
        Ok(sess)
    }

    fn resolve_server_url(&self) -> OpsResult<String> {
        (self.server_url_fn)()
            .map(|u| u.trim().trim_end_matches('/').to_owned())
            .filter(|u| !u.is_empty())
            .ok_or_else(|| {
                OpsError::DriverConnection("尚未配置控制面服务器地址，请先登录或入网".to_owned())
            })
    }

    async fn post_bridge<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        raw_key: &str,
        subpath: &str,
        body: &Req,
        timeout: Duration,
    ) -> OpsResult<Resp> {
        let base = self.resolve_server_url()?;
        let url = format!("{base}/api/v1/ops/local-bridge/{subpath}");
        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {}", raw_key.trim()))
            .header("X-MoraLink-Local-Bridge", "1")
            .timeout(timeout)
            .json(body)
            .send()
            .await
            .map_err(|e| OpsError::DriverConnection(format!("连接控制面服务器失败: {e}")))?;

        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| OpsError::DriverConnection(format!("读取控制面响应失败: {e}")))?;
        if !status.is_success() {
            let msg = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .or_else(|| v.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    String::from_utf8_lossy(&bytes)
                        .trim()
                        .chars()
                        .take(240)
                        .collect()
                });
            let err = match status {
                StatusCode::UNAUTHORIZED => OpsError::Unauthorized(msg),
                StatusCode::FORBIDDEN => OpsError::Forbidden(msg),
                StatusCode::NOT_FOUND => OpsError::NotFound(msg),
                StatusCode::BAD_REQUEST => OpsError::Validation(msg),
                StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE => {
                    OpsError::DriverConnection(msg)
                }
                _ => OpsError::Internal(if msg.is_empty() {
                    format!("控制面返回状态码 {}", status.as_u16())
                } else {
                    msg
                }),
            };
            return Err(err);
        }

        serde_json::from_slice::<Resp>(&bytes)
            .map_err(|e| OpsError::Internal(format!("解析控制面桥接响应失败: {e}")))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountIdResp {
    account_id: String,
}

#[derive(Deserialize)]
struct GroupPairResp {
    id: String,
    name: String,
}

impl OpsBackend for LocalNodeOpsBackend {
    fn dial_origin(&self) -> &'static str {
        self.dial_origin
    }

    fn resolve_account_id<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, String> {
        Box::pin(async move {
            let resp: AccountIdResp = self
                .post_bridge(raw_key, "account-id", &json!({}), Duration::from_secs(15))
                .await?;
            Ok(resp.account_id)
        })
    }

    fn resolve_asset<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
    ) -> OpsFuture<'a, ResolvedOpsAsset> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "resolve",
                &json!({ "assetId": asset_id }),
                Duration::from_secs(15),
            )
            .await
        })
    }

    fn resolve_asset_by_ref<'a>(
        &'a self,
        raw_key: &'a str,
        asset_ref: &'a str,
    ) -> OpsFuture<'a, ResolvedOpsAsset> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "resolve",
                &json!({ "assetRef": asset_ref }),
                Duration::from_secs(15),
            )
            .await
        })
    }

    fn list_all_assets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>> {
        Box::pin(async move {
            self.post_bridge(raw_key, "list-assets", &json!({}), Duration::from_secs(20))
                .await
        })
    }

    fn resolve_group<'a>(
        &'a self,
        raw_key: &'a str,
        group_ref: &'a str,
    ) -> OpsFuture<'a, (String, String)> {
        Box::pin(async move {
            let resp: GroupPairResp = self
                .post_bridge(
                    raw_key,
                    "resolve-group",
                    &json!({ "groupRef": group_ref }),
                    Duration::from_secs(15),
                )
                .await?;
            Ok((resp.id, resp.name))
        })
    }

    fn save_asset_config<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
        config: AssetOpsConfig,
    ) -> OpsFuture<'a, AssetOpsConfig> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "save-config",
                &json!({ "assetId": asset_id, "config": config }),
                Duration::from_secs(15),
            )
            .await
        })
    }

    fn list_mysql_assets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>> {
        Box::pin(async move {
            let all = self.list_all_assets(raw_key).await?;
            Ok(all
                .into_iter()
                .filter(|a| a.kind == AssetKind::Mysql)
                .collect())
        })
    }

    fn dial_tcp_for_asset<'a>(
        &'a self,
        raw_key: &'a str,
        asset: &'a ResolvedOpsAsset,
        target_host: &'a str,
        target_port: u16,
    ) -> OpsFuture<'a, DialEndpoint> {
        Box::pin(async move {
            let logical_host = target_host.trim().to_owned();
            if logical_host.is_empty() || target_port == 0 {
                return Err(OpsError::Validation("目标主机地址或端口无效".to_owned()));
            }

            // 1. Default local direct dial when NO proxy/Connector is configured.
            let connector_str = asset
                .host_node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(conn_raw) = connector_str else {
                return Ok(DialEndpoint {
                    dial_host: logical_host.clone(),
                    dial_port: target_port,
                    logical_host,
                    logical_port: target_port,
                    via_tunnel: false,
                    lease: None,
                });
            };

            let dst_node_id: NodeId = conn_raw
                .parse()
                .map_err(|_| OpsError::Validation(format!("无效代理节点 ID: {conn_raw}")))?;

            // 2. If the configured proxy/Connector IS this local node/machine itself -> direct local dial!
            if dst_node_id == self.local_node_id || self.self_machine_node_id == Some(dst_node_id) {
                return Ok(DialEndpoint {
                    dial_host: logical_host.clone(),
                    dial_port: target_port,
                    logical_host,
                    logical_port: target_port,
                    via_tunnel: false,
                    lease: None,
                });
            }

            // 3. Configured Connector is another peer node -> open DIRECT P2P PeerLink PortForward
            //    straight from this local machine to the Connector (never hairpins through control server).
            let host_rule = if matches!(
                logical_host.as_str(),
                "127.0.0.1" | "localhost" | "::1"
            ) {
                None
            } else {
                Some(logical_host.clone())
            };
            let target_rule =
                TargetRule::new(host_rule, PortProtocol::Tcp, target_port, target_port)
                    .map_err(|e| OpsError::Validation(format!("目标转发规则无效: {e}")))?;

            let link: Arc<astmora_p2p::PeerLink> = if let Some(live) = (self.live_node_fn)() {
                let session_id = rand::rngs::OsRng.next_u64();
                let grant = live
                    .control
                    .request_connect_node(
                        session_id,
                        dst_node_id,
                        None,
                        CapabilitySet::from_iter([Capability::PortForward]),
                        vec![target_rule],
                    )
                    .await
                    .map_err(|e| {
                        OpsError::DriverConnection(format!("申请经代理节点转发授权失败: {e}"))
                    })?;

                let direct_candidates: Vec<SocketAddr> =
                    grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
                Arc::new(
                    live.endpoint
                        .connect(ConnectConfig {
                            session_id: grant.session_id,
                            local_keys: self.keys.clone(),
                            remote_node_id: grant.dst_node_id,
                            remote_ed25519_pub: grant.dst_ed25519_pub,
                            remote_x25519_pub: grant.dst_x25519_pub,
                            direct_candidates,
                            relay_addr: grant.relay_addrs.first().copied(),
                            signed_ticket: grant.ticket,
                            signed_relay_ticket: Some(grant.relay_ticket),
                            is_ai_automation: false,
                            idle_timeout: Some(Duration::from_secs(600)),
                        })
                        .await
                        .map_err(|e| {
                            warn!(%dst_node_id, "local ops PeerLink::connect failed: {e}");
                            OpsError::DriverConnection(format!(
                                "直连代理节点建立 P2P 隧道失败: {e}"
                            ))
                        })?,
                )
            } else if self.allow_ephemeral_controller_p2p {
                let sess = self.get_or_connect_ephemeral_session(raw_key).await?;
                sess.connect_node(
                    dst_node_id,
                    None,
                    CapabilitySet::from_iter([Capability::PortForward]),
                    vec![target_rule],
                )
                .await
                .map_err(|e| {
                    warn!(%dst_node_id, "ephemeral CLI PeerLink::connect_node failed: {e}");
                    OpsError::DriverConnection(format!("直连代理节点建立 P2P 隧道失败: {e}"))
                })?
            } else {
                return Err(OpsError::DriverConnection(
                    "该资产配置了代理节点，请先启动本机节点入网后再经 P2P 隧道连接".to_owned(),
                ));
            };

            let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
                OpsError::Internal(format!("绑定本地临时转发端口失败: {e}"))
            })?;
            let local_port = listener
                .local_addr()
                .map_err(|e| OpsError::Internal(e.to_string()))?
                .port();

            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let fwd_host = logical_host.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        accepted = listener.accept() => {
                            match accepted {
                                Ok((mut tcp, _)) => {
                                    let link_c = link.clone();
                                    let host_c = fwd_host.clone();
                                    tokio::spawn(async move {
                                        let hdr = StreamHeader {
                                            stream: StreamKind::PortForward {
                                                host: host_c,
                                                proto: PortProtocol::Tcp,
                                                port: target_port,
                                            },
                                        };
                                        match link_c.open_stream(hdr).await {
                                            Ok(mut ps) => {
                                                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ps).await;
                                            }
                                            Err(e) => {
                                                debug!("local ops PeerLink open_stream failed: {e}");
                                            }
                                        }
                                    });
                                }
                                Err(e) => {
                                    debug!("local ops loopback tunnel listener error: {e}");
                                    break;
                                }
                            }
                        }
                    }
                }
                link.close().await;
            });

            Ok(DialEndpoint {
                dial_host: "127.0.0.1".to_owned(),
                dial_port: local_port,
                logical_host,
                logical_port: target_port,
                via_tunnel: true,
                lease: Some(Arc::new(LocalPeerLinkTunnelLease { shutdown_tx })),
            })
        })
    }

    fn list_credentials<'a>(
        &'a self,
        raw_key: &'a str,
    ) -> OpsFuture<'a, Vec<StoredOpsCredential>> {
        Box::pin(async move {
            self.post_bridge(raw_key, "credentials", &json!({}), Duration::from_secs(15))
                .await
        })
    }

    fn get_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential_id: &'a str,
    ) -> OpsFuture<'a, StoredOpsCredential> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "credential",
                &json!({ "credentialId": credential_id }),
                Duration::from_secs(15),
            )
            .await
        })
    }

    fn save_credential<'a>(
        &'a self,
        _raw_key: &'a str,
        _credential: StoredOpsCredential,
    ) -> OpsFuture<'a, StoredOpsCredential> {
        Box::pin(async {
            Err(OpsError::Internal(
                "credential mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn delete_credential<'a>(
        &'a self,
        _raw_key: &'a str,
        _credential_id: &'a str,
    ) -> OpsFuture<'a, bool> {
        Box::pin(async {
            Err(OpsError::Internal(
                "credential mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn list_snippets<'a>(&'a self, _raw_key: &'a str) -> OpsFuture<'a, Vec<StoredOpsSnippet>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn save_snippet<'a>(
        &'a self,
        _raw_key: &'a str,
        _snippet: StoredOpsSnippet,
    ) -> OpsFuture<'a, StoredOpsSnippet> {
        Box::pin(async {
            Err(OpsError::Internal(
                "snippet mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn delete_snippet<'a>(&'a self, _raw_key: &'a str, _snippet_id: &'a str) -> OpsFuture<'a, bool> {
        Box::pin(async {
            Err(OpsError::Internal(
                "snippet mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn list_policy_rules<'a>(
        &'a self,
        _raw_key: &'a str,
        _scope_kind: Option<PolicyScopeKind>,
        _scope_id: Option<&'a str>,
        _resource_kind: Option<&'a str>,
    ) -> OpsFuture<'a, Vec<OpsPolicyRule>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_effective_policy_rules<'a>(
        &'a self,
        raw_key: &'a str,
        asset: &'a ResolvedOpsAsset,
        resource_kind: &'a str,
    ) -> OpsFuture<'a, Vec<OpsPolicyRule>> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "effective-policies",
                &json!({
                    "assetId": asset.id,
                    "resourceKind": resource_kind,
                }),
                Duration::from_secs(15),
            )
            .await
        })
    }

    fn create_policy_rule<'a>(
        &'a self,
        _raw_key: &'a str,
        _input: CreateOpsPolicyRuleInput,
    ) -> OpsFuture<'a, OpsPolicyRule> {
        Box::pin(async {
            Err(OpsError::Internal(
                "policy mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn delete_policy_rule<'a>(
        &'a self,
        _raw_key: &'a str,
        _rule_id: &'a str,
    ) -> OpsFuture<'a, bool> {
        Box::pin(async {
            Err(OpsError::Internal(
                "policy mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn record_ops_audit<'a>(
        &'a self,
        raw_key: &'a str,
        event: &'a str,
        asset_id: Option<&'a str>,
        detail: &'a str,
    ) -> OpsFuture<'a, ()> {
        Box::pin(async move {
            let _: Value = self
                .post_bridge(
                    raw_key,
                    "audit",
                    &json!({
                        "event": event,
                        "assetId": asset_id,
                        "detail": detail,
                    }),
                    Duration::from_secs(10),
                )
                .await?;
            Ok(())
        })
    }

    fn list_custom_types<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<StoredCustomType>> {
        Box::pin(async move {
            self.post_bridge(raw_key, "custom-types", &json!({}), Duration::from_secs(15))
                .await
        })
    }

    fn get_custom_type<'a>(
        &'a self,
        raw_key: &'a str,
        slug: &'a str,
    ) -> OpsFuture<'a, Option<StoredCustomType>> {
        Box::pin(async move {
            let list = self.list_custom_types(raw_key).await?;
            Ok(list
                .into_iter()
                .find(|t| t.slug.eq_ignore_ascii_case(slug.trim())))
        })
    }

    fn save_custom_type<'a>(
        &'a self,
        _raw_key: &'a str,
        _custom_type: StoredCustomType,
    ) -> OpsFuture<'a, StoredCustomType> {
        Box::pin(async {
            Err(OpsError::Internal(
                "custom type mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn delete_custom_type<'a>(&'a self, _raw_key: &'a str, _slug: &'a str) -> OpsFuture<'a, bool> {
        Box::pin(async {
            Err(OpsError::Internal(
                "custom type mutations are handled by control server".to_owned(),
            ))
        })
    }

    fn get_account_ops_settings<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, AccountOpsSettings> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "account-settings",
                &json!({}),
                Duration::from_secs(15),
            )
            .await
        })
    }

    fn check_remote_grant<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
        driver_kind: &'a str,
        normalized_subject: &'a str,
    ) -> OpsFuture<'a, Option<SessionGrant>> {
        Box::pin(async move {
            self.post_bridge(
                raw_key,
                "grant-check",
                &json!({
                    "assetId": asset_id,
                    "driverKind": driver_kind,
                    "normalizedSubject": normalized_subject,
                }),
                Duration::from_secs(10),
            )
            .await
        })
    }

    fn request_remote_approval<'a>(
        &'a self,
        raw_key: &'a str,
        req: ApprovalRequest,
        timeout_secs: u64,
    ) -> OpsFuture<'a, Option<ApprovalWaitOutcome>> {
        Box::pin(async move {
            let http_timeout = Duration::from_secs(timeout_secs.clamp(5, 120) + 15);
            self.post_bridge(
                raw_key,
                "approval-wait",
                &json!({
                    "req": req,
                    "timeoutSecs": timeout_secs,
                }),
                http_timeout,
            )
            .await
        })
    }
}

/// Loopback handle for an in-process CLI `local-ops` server; shuts down gracefully on drop.
pub struct EphemeralLocalOpsServer {
    pub base_url: String,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for EphemeralLocalOpsServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

#[derive(Clone)]
struct EphemeralProxyState {
    http_client: reqwest::Client,
    server_url: String,
    ops_state: Arc<astmora_ops::OpsState<LocalNodeOpsBackend>>,
}

async fn ephemeral_proxy_control_plane_api(
    AxumState(st): AxumState<EphemeralProxyState>,
    AxumPath(path): AxumPath<String>,
    req: AxumRequest,
) -> AxumResponse {
    let norm_path = path.trim_start_matches('/');
    if norm_path == "ops/local-bridge" || norm_path.starts_with("ops/local-bridge/") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "禁止直接访问内部桥接接口" })),
        )
            .into_response();
    }
    let req_method = req.method().clone();
    let resp = crate::console_common::proxy_control_plane_api_core(
        &st.http_client,
        &st.server_url,
        &path,
        req,
        None,
        |_asset_id| async {
            crate::android_shell_boost::AndroidBoostReport {
                adb_found: false,
                serial: None,
                already_running: false,
                boosted: false,
                cached: false,
                detail: String::new(),
            }
        },
    )
    .await;
    if resp.status().is_success()
        && matches!(
            req_method,
            axum::http::Method::PUT | axum::http::Method::PATCH | axum::http::Method::DELETE
        )
    {
        if let Some(rest) = norm_path.strip_prefix("ops/assets/")
            && let Some(asset_id) = rest.strip_suffix("/config")
            && !asset_id.is_empty()
            && !asset_id.contains('/')
        {
            st.ops_state.drivers.invalidate_asset_drivers(asset_id).await;
        } else if let Some(asset_id) = norm_path.strip_prefix("assets/")
            && !asset_id.is_empty()
            && !asset_id.contains('/')
        {
            st.ops_state.drivers.invalidate_asset_drivers(asset_id).await;
        } else if norm_path == "ops/credentials" || norm_path.starts_with("ops/credentials/") {
            st.ops_state.drivers.invalidate_all_drivers().await;
        }
    }
    resp
}

/// Spawns an ephemeral loopback `local-ops` server inside standalone `linkctl` when no
/// compatible resident `moralink-node` daemon is running locally.
pub async fn spawn_ephemeral_cli_local_ops(
    server_url: String,
    keys: Arc<NodeKeypair>,
    self_machine_node_id: Option<NodeId>,
) -> Result<EphemeralLocalOpsServer, std::io::Error> {
    let server_url = server_url.trim().trim_end_matches('/').to_owned();
    let mut http_builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .pool_idle_timeout(Duration::from_secs(30));
    if crate::client::is_loopback_http_url(&server_url) {
        http_builder = http_builder.no_proxy();
    }
    let http_client = http_builder.build().map_err(std::io::Error::other)?;

    let backend = LocalNodeOpsBackend::new_cli_ephemeral(
        http_client.clone(),
        keys,
        self_machine_node_id,
        server_url.clone(),
    );
    let ops_state = astmora_ops::OpsState::new(backend);
    let proxy_state = EphemeralProxyState {
        http_client,
        server_url,
        ops_state: ops_state.clone(),
    };

    let router = Router::new()
        .route(
            "/api/v1/{*path}",
            any(ephemeral_proxy_control_plane_api)
                .layer(DefaultBodyLimit::disable()),
        )
        .with_state(proxy_state)
        .merge(astmora_ops::build_local_data_ops_router(ops_state))
        .layer(axum::middleware::from_fn(
            crate::console_common::enforce_loopback_guard,
        ));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                while !*shutdown_rx.borrow_and_update() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
    });

    Ok(EphemeralLocalOpsServer {
        base_url: format!("http://{addr}"),
        shutdown_tx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_console::{UnifiedDesktopState, build_unified_desktop_router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn unified_desktop_router_mounts_local_data_ops_without_route_conflicts() {
        let tmp = std::env::temp_dir().join(format!("moralink-local-ops-test-{}", uuid::Uuid::now_v7()));
        let _ = std::fs::create_dir_all(&tmp);
        let keys = Arc::new(NodeKeypair::generate());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let st = UnifiedDesktopState::new(tmp.clone(), keys, 16887, None, false, tx, None);
        // Must not panic when merging `build_local_data_ops_router` alongside `/api/v1/{*path}` and `/ws/v1/ops/{*path}`.
        let _router = build_unified_desktop_router(st);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn local_ops_dials_directly_when_no_connector_or_self_connector() {
        let keys = Arc::new(NodeKeypair::generate());
        let local_id = keys.node_id();
        let backend = LocalNodeOpsBackend::new(
            reqwest::Client::new(),
            local_id,
            keys,
            Arc::new(|| Some("http://127.0.0.1:16888".into())),
            Arc::new(|| None),
        );
        assert_eq!(backend.dial_origin(), "local-node");
        let mut asset = ResolvedOpsAsset {
            id: "ast_test".into(),
            name: "ecs".into(),
            alias: String::new(),
            kind: AssetKind::Ssh,
            has_host_node: false,
            host_node_id: None,
            online: true,
            virtual_ip: None,
            target_host: Some("198.51.100.100".into()),
            target_port: Some(1008),
            groups: Vec::new(),
            config: AssetOpsConfig::default(),
        };
        let ep = backend
            .dial_tcp_for_asset("k", &asset, "198.51.100.100", 1008)
            .await
            .expect("no-connector direct dial");
        assert!(!ep.via_tunnel);
        assert_eq!(ep.dial_host, "198.51.100.100");
        assert_eq!(ep.dial_port, 1008);

        // Self-node as connector also dials directly without loopback tunnel.
        asset.has_host_node = true;
        asset.host_node_id = Some(local_id.to_string());
        let ep_self = backend
            .dial_tcp_for_asset("k", &asset, "198.51.100.100", 1008)
            .await
            .expect("self-connector direct dial");
        assert!(!ep_self.via_tunnel);
        assert_eq!(ep_self.dial_host, "198.51.100.100");
        assert_eq!(ep_self.dial_port, 1008);

        // Ephemeral CLI backend recognizes `self_machine_node_id` as direct local dial too.
        let cli_keys = Arc::new(NodeKeypair::generate());
        let machine_id = NodeKeypair::generate().node_id();
        let cli_backend = LocalNodeOpsBackend::new_cli_ephemeral(
            reqwest::Client::new(),
            cli_keys,
            Some(machine_id),
            "http://127.0.0.1:16888".into(),
        );
        assert_eq!(cli_backend.dial_origin(), "local-cli");
        asset.host_node_id = Some(machine_id.to_string());
        let ep_cli_self = cli_backend
            .dial_tcp_for_asset("k", &asset, "198.51.100.100", 1008)
            .await
            .expect("ephemeral cli self-machine direct dial");
        assert!(!ep_cli_self.via_tunnel);
        assert_eq!(ep_cli_self.dial_host, "198.51.100.100");
        assert_eq!(ep_cli_self.dial_port, 1008);
    }

    #[tokio::test]
    async fn ephemeral_cli_local_ops_dials_locally_and_reports_dial_origin() {
        use axum::routing::{get, post};

        let upstream_test_hits = Arc::new(AtomicUsize::new(0));
        let upstream_hits_c = upstream_test_hits.clone();
        let upstream_router = Router::new()
            .route(
                "/api/v1/ops/local-bridge/account-id",
                post(|| async { Json(json!({ "accountId": "acc_test" })) }),
            )
            .route("/api/v1/assets", get(|| async { Json(json!([])) }))
            .route(
                "/api/v1/ops/test-connection",
                post(move || {
                    let hits = upstream_hits_c.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false })))
                    }
                }),
            );

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_srv = tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_router).await;
        });

        let local_dial_hits = Arc::new(AtomicUsize::new(0));
        let local_hits_c = local_dial_hits.clone();
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_srv = tokio::spawn(async move {
            while let Ok((stream, _)) = target_listener.accept().await {
                local_hits_c.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });

        let srv = spawn_ephemeral_cli_local_ops(
            format!("http://{upstream_addr}"),
            Arc::new(NodeKeypair::generate()),
            None,
        )
        .await
        .expect("spawn ephemeral cli local ops");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Control-plane routes proxy cleanly to upstream.
        let assets_resp = client
            .get(format!("{}/api/v1/assets", srv.base_url))
            .bearer_auth("test-key")
            .send()
            .await
            .unwrap();
        assert_eq!(assets_resp.status(), StatusCode::OK);
        assert_eq!(assets_resp.json::<Value>().await.unwrap(), json!([]));

        // 2. Direct loopback requests to internal `ops/local-bridge/*` are strictly forbidden.
        let bridge_resp = client
            .post(format!("{}/api/v1/ops/local-bridge/account-id", srv.base_url))
            .bearer_auth("test-key")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(bridge_resp.status(), StatusCode::FORBIDDEN);

        // 3. Data-plane ops test dials the local target directly without forwarding to upstream.
        let test_resp = client
            .post(format!("{}/api/v1/ops/test-connection", srv.base_url))
            .bearer_auth("test-key")
            .json(&json!({
                "kind": "ssh",
                "targetHost": "127.0.0.1",
                "targetPort": target_port,
                "ssh": {
                    "host": "127.0.0.1",
                    "port": target_port,
                    "username": "probe",
                    "authKind": "password",
                    "password": "x"
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(test_resp.status(), StatusCode::BAD_GATEWAY);
        let body: Value = test_resp.json().await.unwrap();
        assert_eq!(body.get("dialOrigin"), Some(&json!("local-cli")));
        assert!(local_dial_hits.load(Ordering::SeqCst) > 0);
        assert_eq!(upstream_test_hits.load(Ordering::SeqCst), 0);

        drop(srv);
        target_srv.abort();
        upstream_srv.abort();
    }

    #[test]
    fn local_data_ops_subpath_recognizes_es_routes() {
        assert!(is_local_data_ops_subpath("ops/es/ast_1/overview"));
        assert!(is_local_data_ops_subpath("/ops/es/ast_1/search"));
        assert!(!is_local_data_ops_subpath("ops/policies"));
    }
}
