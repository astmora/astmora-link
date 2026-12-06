//! Bridges `astmora-ops` (SSH / MySQL drivers & routes) directly onto `ControlHub`:
//! - Uses the unified Link asset catalog (`assets` + `asset_ops_configs`)
//! - Transparently dials either direct endpoints (`host_node_id == None`) or encrypted
//!   `PeerLink Ch2 (PortForward)` loopback tunnels when an asset sits behind an online Link Node.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use astmora_control_proto::{AssetKind, ServerToClient};
use astmora_identity::{NodeId, PortProtocol};
use astmora_ops::{
    AccountOpsSettings, ApprovalRequest, ApprovalWaitOutcome, AssetOpsConfig,
    CreateOpsPolicyRuleInput, DialEndpoint, OpsBackend, OpsCredentialSecret, OpsError, OpsFuture,
    OpsPolicyRule, OpsResult, OpsState, PolicyEffect, PolicyScopeKind, ResolvedOpsAsset,
    SessionGrant, StoredCustomType, StoredOpsCredential, StoredOpsSnippet,
};
use astmora_p2p::{ConnectConfig, PeerLink, StreamHeader, StreamKind};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    routing::post,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::watch};
use tracing::{debug, warn};

use crate::{
    error::ServerError,
    http::ControlHub,
    store::{OpsCredentialRecord, OpsPolicyRuleRecord, OpsSnippetRecord},
};

struct PeerLinkTunnelLease {
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for PeerLinkTunnelLease {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

fn map_server_err(err: ServerError) -> OpsError {
    match err {
        ServerError::InvalidCredentials
        | ServerError::InvalidAccessKey
        | ServerError::WrongAccessKeyKind { .. } => OpsError::Unauthorized(err.to_string()),
        ServerError::AccountDisabled
        | ServerError::AccessDenied { .. }
        | ServerError::NodeDisabled(_)
        | ServerError::AssetDisabled(_) => OpsError::Forbidden(err.to_string()),
        ServerError::NodeNotFound(_)
        | ServerError::AssetNotFound(_)
        | ServerError::GroupNotFound(_)
        | ServerError::AccessKeyNotFound(_) => OpsError::NotFound(err.to_string()),
        ServerError::InvalidInput(msg) => OpsError::Validation(msg),
        other => OpsError::Internal(other.to_string()),
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl OpsBackend for ControlHub {
    fn resolve_account_id<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, String> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            Ok(account.id)
        })
    }

    fn resolve_asset<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
    ) -> OpsFuture<'a, ResolvedOpsAsset> {
        Box::pin(async move {
            let now = unix_now_secs();
            let (asset, virtual_ip, online, groups, raw_cfg) = {
                let eng = self.engine();
                let (_acc, _key, asset) = eng
                    .authorize_console_ops_asset(raw_key, asset_id, now)
                    .map_err(map_server_err)?;
                let virtual_ip = if let Some(nid) = asset.host_node_id {
                    eng.store()
                        .get_node(&nid)
                        .map_err(map_server_err)?
                        .and_then(|n| n.virtual_ip)
                } else {
                    None
                };
                let groups = eng
                    .store()
                    .list_groups_for_asset(&asset.id)
                    .map_err(map_server_err)?
                    .into_iter()
                    .map(|(g, _)| (g.id, g.name))
                    .collect();
                let raw_cfg = eng
                    .store()
                    .get_asset_ops_config(&asset.id)
                    .map_err(map_server_err)?;
                let online = match asset.host_node_id {
                    Some(nid) => self.is_node_online(&nid),
                    None => true,
                };
                (asset, virtual_ip, online, groups, raw_cfg)
            };

            Ok(ResolvedOpsAsset {
                id: asset.id,
                name: asset.name,
                alias: asset.alias,
                kind: asset.kind,
                has_host_node: asset.host_node_id.is_some(),
                host_node_id: asset.host_node_id.map(|id| id.to_string()),
                online,
                virtual_ip,
                target_host: asset.target_host,
                target_port: asset.target_port,
                groups,
                config: AssetOpsConfig::parse_or_default(raw_cfg.as_deref()),
            })
        })
    }

    fn resolve_asset_by_ref<'a>(
        &'a self,
        raw_key: &'a str,
        asset_ref: &'a str,
    ) -> OpsFuture<'a, ResolvedOpsAsset> {
        Box::pin(async move {
            let query = asset_ref.trim();
            if query.is_empty() {
                return Err(OpsError::Validation("资产标识不能为空".to_owned()));
            }
            let all = self.list_all_assets(raw_key).await?;
            // 1. Exact ID match
            if let Some(found) = all.iter().find(|a| a.id == query) {
                return Ok(found.clone());
            }
            // 2. Group/Name match: try `rsplit_once('/')` first so group names containing `/`
            //    resolve cleanly, then fall back to `split_once('/')` if the asset name has `/`.
            if query.contains('/') {
                let find_group_name_matches = |grp: &str, name: &str| -> Vec<&ResolvedOpsAsset> {
                    let gq = grp.trim();
                    let nq = name.trim();
                    all.iter()
                        .filter(|a| {
                            a.groups.iter().any(|(_, gn)| gn.eq_ignore_ascii_case(gq))
                                && (a.name.eq_ignore_ascii_case(nq)
                                    || (!a.alias.is_empty() && a.alias.eq_ignore_ascii_case(nq)))
                        })
                        .collect()
                };
                let right_split = query.rsplit_once('/');
                let mut matches = match right_split {
                    Some((grp, name)) => find_group_name_matches(grp, name),
                    None => Vec::new(),
                };
                if matches.is_empty()
                    && let Some((grp, name)) = query.split_once('/')
                    && right_split != Some((grp, name))
                {
                    matches = find_group_name_matches(grp, name);
                }
                if matches.len() == 1 {
                    return Ok(matches[0].clone());
                }
                if matches.len() > 1 {
                    return Err(OpsError::Validation(format!(
                        "资产名 `{query}` 存在多个匹配：{}，请使用资产 ID 精确指定",
                        matches
                            .iter()
                            .map(|a| format!("{}({})", a.name, a.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
            // 3. Exact alias match
            let alias_matches: Vec<&ResolvedOpsAsset> = all
                .iter()
                .filter(|a| !a.alias.is_empty() && a.alias.eq_ignore_ascii_case(query))
                .collect();
            if alias_matches.len() == 1 {
                return Ok(alias_matches[0].clone());
            }
            if alias_matches.len() > 1 {
                return Err(OpsError::Validation(format!(
                    "资产别名 `{query}` 存在多个匹配：{}，请使用 `分组/名称` 或资产 ID 精确指定",
                    alias_matches
                        .iter()
                        .map(|a| format!("{}({})", a.name, a.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            // 4. Exact name match (ambiguous names fail explicitly)
            let name_matches: Vec<&ResolvedOpsAsset> = all
                .iter()
                .filter(|a| a.name.eq_ignore_ascii_case(query))
                .collect();
            match name_matches.len() {
                1 => Ok(name_matches[0].clone()),
                0 => Err(OpsError::NotFound(format!("未找到资产 `{query}`"))),
                _ => Err(OpsError::Validation(format!(
                    "资产名 `{query}` 存在多个匹配：{}，请使用 `分组/名称` 或资产 ID 精确指定",
                    name_matches
                        .iter()
                        .map(|a| format!("{}({})", a.name, a.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))),
            }
        })
    }

    fn list_all_assets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>> {
        Box::pin(async move {
            let now = unix_now_secs();
            let summaries = self
                .engine()
                .list_visible_assets(raw_key, now)
                .map_err(map_server_err)?;
            let mut out = Vec::with_capacity(summaries.len());
            for s in summaries {
                let (groups, raw_cfg) = {
                    let eng = self.engine();
                    let groups = eng
                        .store()
                        .list_groups_for_asset(&s.id)
                        .map_err(map_server_err)?
                        .into_iter()
                        .map(|(g, _)| (g.id, g.name))
                        .collect();
                    let raw_cfg = eng
                        .store()
                        .get_asset_ops_config(&s.id)
                        .map_err(map_server_err)?;
                    (groups, raw_cfg)
                };
                let online = match s.host_node_id {
                    Some(nid) => self.is_node_online(&nid),
                    None => true,
                };
                out.push(ResolvedOpsAsset {
                    id: s.id,
                    name: s.name,
                    alias: s.alias,
                    kind: s.kind,
                    has_host_node: s.host_node_id.is_some(),
                    host_node_id: s.host_node_id.map(|id| id.to_string()),
                    online,
                    virtual_ip: s.virtual_ip,
                    target_host: s.target_host,
                    target_port: s.target_port,
                    groups,
                    config: AssetOpsConfig::parse_or_default(raw_cfg.as_deref()),
                });
            }
            Ok(out)
        })
    }

    fn resolve_group<'a>(
        &'a self,
        raw_key: &'a str,
        group_ref: &'a str,
    ) -> OpsFuture<'a, (String, String)> {
        Box::pin(async move {
            let q = group_ref.trim();
            if q.is_empty() {
                return Err(OpsError::Validation("分组标识不能为空".to_owned()));
            }
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            let groups = eng
                .store()
                .list_groups_with_assets_by_owner(&account.id)
                .map_err(map_server_err)?;
            for (g, _) in &groups {
                if g.id == q || g.name.eq_ignore_ascii_case(q) {
                    return Ok((g.id.clone(), g.name.clone()));
                }
            }
            Err(OpsError::NotFound(format!("未找到分组 `{q}`")))
        })
    }

    fn save_asset_config<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
        config: AssetOpsConfig,
    ) -> OpsFuture<'a, AssetOpsConfig> {
        Box::pin(async move {
            let now = unix_now_secs();
            let config_json =
                serde_json::to_string(&config).map_err(|e| OpsError::Internal(e.to_string()))?;
            {
                let eng = self.engine();
                let (_acc, _key, asset) = eng
                    .authorize_console_ops_asset(raw_key, asset_id, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .upsert_asset_ops_config(&asset.id, &config_json, now)
                    .map_err(map_server_err)?;
            }
            Ok(config)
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

            if !asset.has_host_node {
                return Ok(DialEndpoint {
                    dial_host: logical_host.clone(),
                    dial_port: target_port,
                    logical_host,
                    logical_port: target_port,
                    via_tunnel: false,
                    lease: None,
                });
            }

            let override_connector = asset
                .host_node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| {
                    raw.parse::<NodeId>()
                        .map_err(|_| OpsError::Validation(format!("无效代理节点 ID: {raw}")))
                })
                .transpose()?;
            let session_id = rand::rngs::OsRng.next_u64();
            let now = unix_now_secs();
            let grant = self
                .engine()
                .authorize_console_port_forward(
                    raw_key,
                    &asset.id,
                    &logical_host,
                    target_port,
                    override_connector,
                    session_id,
                    now,
                )
                .map_err(map_server_err)?;

            let dst_node_id = grant.dst_node_id;
            if !self.is_node_online(&dst_node_id) {
                return Err(OpsError::DriverConnection(
                    "目标代理节点当前不在线，无法通过 Link 加密隧道转发连接".to_owned(),
                ));
            }

            let relay_addrs = self.relay_addrs();
            let direct_candidates = self.server_dial_candidates(&dst_node_id);

            let server_kp = self.server_keypair();
            let hint = ServerToClient::IncomingHint {
                session_id: grant.session_id,
                src_node_id: server_kp.node_id(),
                src_ed25519_pub: server_kp.ed25519_public(),
                src_x25519_pub: server_kp.x25519_public(),
                src_endpoints: Vec::new(),
                relay_addrs: relay_addrs.clone(),
                relay_ticket: grant.signed_relay_ticket.clone(),
            };
            self.notify_incoming_hint(
                &dst_node_id,
                hint,
                grant.session_id,
                relay_addrs.first().copied(),
                &grant.signed_relay_ticket,
                Vec::new(),
            )
            .await;

            // Brief yield so the remote node can pre-bind the relay slot if behind NAT.
            tokio::time::sleep(Duration::from_millis(25)).await;

            let link = Arc::new(
                PeerLink::connect(ConnectConfig {
                    session_id: grant.session_id,
                    local_keys: server_kp,
                    remote_node_id: grant.dst_node_id,
                    remote_ed25519_pub: grant.dst_ed25519_pub,
                    remote_x25519_pub: grant.dst_x25519_pub,
                    direct_candidates,
                    relay_addr: relay_addrs.first().copied(),
                    signed_ticket: grant.signed_ticket,
                    signed_relay_ticket: Some(grant.signed_relay_ticket),
                    is_ai_automation: false,
                    idle_timeout: Some(Duration::from_secs(600)),
                })
                .await
                .map_err(|e| {
                    warn!(%dst_node_id, "ops PeerLink::connect failed: {e}");
                    OpsError::DriverConnection(format!("经 Link 节点建立加密隧道失败: {e}"))
                })?,
            );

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
                                                debug!("ops PeerLink open_stream failed: {e}");
                                            }
                                        }
                                    });
                                }
                                Err(e) => {
                                    debug!("ops loopback tunnel listener error: {e}");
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
                lease: Some(Arc::new(PeerLinkTunnelLease { shutdown_tx })),
            })
        })
    }

    fn list_credentials<'a>(
        &'a self,
        raw_key: &'a str,
    ) -> OpsFuture<'a, Vec<StoredOpsCredential>> {
        Box::pin(async move {
            let now = unix_now_secs();
            let rows = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .list_ops_credentials(&account.id)
                    .map_err(map_server_err)?
            };
            Ok(rows.into_iter().map(record_to_stored_credential).collect())
        })
    }

    fn get_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential_id: &'a str,
    ) -> OpsFuture<'a, StoredOpsCredential> {
        Box::pin(async move {
            let now = unix_now_secs();
            let row = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .get_ops_credential(&account.id, credential_id)
                    .map_err(map_server_err)?
            };
            row.map(record_to_stored_credential).ok_or_else(|| {
                OpsError::NotFound(format!("未找到 SSH 凭据 `{credential_id}`，可能已被删除"))
            })
        })
    }

    fn save_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential: StoredOpsCredential,
    ) -> OpsFuture<'a, StoredOpsCredential> {
        Box::pin(async move {
            let now = unix_now_secs();
            let secret_json = serde_json::to_string(&credential.secret)
                .map_err(|e| OpsError::Internal(e.to_string()))?;
            {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                let rec = OpsCredentialRecord {
                    id: credential.id.clone(),
                    owner_id: account.id,
                    name: credential.name.clone(),
                    auth_kind: credential.auth_kind.clone(),
                    username: credential.username.clone(),
                    secret_json,
                    note: credential.note.clone(),
                    created_at: credential.created_at,
                    updated_at: credential.updated_at,
                };
                eng.store()
                    .upsert_ops_credential(&rec)
                    .map_err(map_server_err)?;
            }
            Ok(credential)
        })
    }

    fn delete_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential_id: &'a str,
    ) -> OpsFuture<'a, bool> {
        Box::pin(async move {
            let now = unix_now_secs();
            let deleted = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .delete_ops_credential(&account.id, credential_id)
                    .map_err(map_server_err)?
            };
            Ok(deleted)
        })
    }

    fn list_snippets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<StoredOpsSnippet>> {
        Box::pin(async move {
            let now = unix_now_secs();
            let rows = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .list_ops_snippets(&account.id)
                    .map_err(map_server_err)?
            };
            Ok(rows
                .into_iter()
                .map(|r| StoredOpsSnippet {
                    id: r.id,
                    name: r.name,
                    category: r.category,
                    command: r.command,
                    description: r.description,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                })
                .collect())
        })
    }

    fn save_snippet<'a>(
        &'a self,
        raw_key: &'a str,
        snippet: StoredOpsSnippet,
    ) -> OpsFuture<'a, StoredOpsSnippet> {
        Box::pin(async move {
            let now = unix_now_secs();
            {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                let rec = OpsSnippetRecord {
                    id: snippet.id.clone(),
                    owner_id: account.id,
                    name: snippet.name.clone(),
                    category: snippet.category.clone(),
                    command: snippet.command.clone(),
                    description: snippet.description.clone(),
                    created_at: snippet.created_at,
                    updated_at: snippet.updated_at,
                };
                eng.store()
                    .upsert_ops_snippet(&rec)
                    .map_err(map_server_err)?;
            }
            Ok(snippet)
        })
    }

    fn delete_snippet<'a>(
        &'a self,
        raw_key: &'a str,
        snippet_id: &'a str,
    ) -> OpsFuture<'a, bool> {
        Box::pin(async move {
            let now = unix_now_secs();
            let deleted = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .delete_ops_snippet(&account.id, snippet_id)
                    .map_err(map_server_err)?
            };
            Ok(deleted)
        })
    }

    fn list_policy_rules<'a>(
        &'a self,
        raw_key: &'a str,
        scope_kind: Option<PolicyScopeKind>,
        scope_id: Option<&'a str>,
        resource_kind: Option<&'a str>,
    ) -> OpsFuture<'a, Vec<OpsPolicyRule>> {
        Box::pin(async move {
            let now = unix_now_secs();
            let (rows, asset_names, group_names) = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                let rows = eng
                    .store()
                    .list_ops_policy_rules(
                        &account.id,
                        scope_kind.map(PolicyScopeKind::as_str),
                        scope_id,
                        resource_kind,
                    )
                    .map_err(map_server_err)?;
                let assets = eng
                    .store()
                    .list_assets_by_owner(&account.id)
                    .map_err(map_server_err)?;
                let groups = eng
                    .store()
                    .list_groups_with_assets_by_owner(&account.id)
                    .map_err(map_server_err)?;
                let asset_names: std::collections::HashMap<String, String> =
                    assets.into_iter().map(|a| (a.id, a.name)).collect();
                let group_names: std::collections::HashMap<String, String> =
                    groups.into_iter().map(|(g, _)| (g.id, g.name)).collect();
                (rows, asset_names, group_names)
            };
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                out.push(hydrate_policy_rule(r, &asset_names, &group_names)?);
            }
            Ok(out)
        })
    }

    fn list_effective_policy_rules<'a>(
        &'a self,
        raw_key: &'a str,
        asset: &'a ResolvedOpsAsset,
        resource_kind: &'a str,
    ) -> OpsFuture<'a, Vec<OpsPolicyRule>> {
        Box::pin(async move {
            let all = self
                .list_policy_rules(raw_key, None, None, Some(resource_kind))
                .await?;
            let group_ids: std::collections::HashSet<&str> =
                asset.groups.iter().map(|(id, _)| id.as_str()).collect();
            let filtered = all
                .into_iter()
                .filter(|r| match r.scope_kind {
                    PolicyScopeKind::Global => true,
                    PolicyScopeKind::Asset => r.scope_id == asset.id,
                    PolicyScopeKind::Group => group_ids.contains(r.scope_id.as_str()),
                })
                .collect();
            Ok(filtered)
        })
    }

    fn create_policy_rule<'a>(
        &'a self,
        raw_key: &'a str,
        input: CreateOpsPolicyRuleInput,
    ) -> OpsFuture<'a, OpsPolicyRule> {
        Box::pin(async move {
            let now = unix_now_secs();
            let id = format!("pol_{}", uuid::Uuid::now_v7().simple());
            let (rec, scope_name) = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                let scope_name = match input.scope_kind {
                    PolicyScopeKind::Global => "全局 (global)".to_owned(),
                    PolicyScopeKind::Asset => eng
                        .store()
                        .list_assets_by_owner(&account.id)
                        .map_err(map_server_err)?
                        .into_iter()
                        .find(|a| a.id == input.scope_id)
                        .map(|a| a.name)
                        .unwrap_or_else(|| input.scope_id.clone()),
                    PolicyScopeKind::Group => eng
                        .store()
                        .list_groups_with_assets_by_owner(&account.id)
                        .map_err(map_server_err)?
                        .into_iter()
                        .find(|(g, _)| g.id == input.scope_id)
                        .map(|(g, _)| g.name)
                        .unwrap_or_else(|| input.scope_id.clone()),
                };
                let rec = OpsPolicyRuleRecord {
                    id,
                    owner_id: account.id,
                    scope_kind: input.scope_kind.as_str().to_owned(),
                    scope_id: input.scope_id,
                    resource_kind: input.resource_kind,
                    effect: input.effect.as_str().to_owned(),
                    pattern: input.pattern,
                    note: input.note,
                    created_by: input.created_by,
                    created_at: now,
                };
                eng.store()
                    .insert_ops_policy_rule(&rec)
                    .map_err(map_server_err)?;
                (rec, scope_name)
            };
            Ok(OpsPolicyRule {
                id: rec.id,
                scope_kind: PolicyScopeKind::parse(&rec.scope_kind)?,
                scope_id: rec.scope_id,
                scope_name,
                resource_kind: rec.resource_kind,
                effect: PolicyEffect::parse(&rec.effect)?,
                pattern: rec.pattern,
                note: rec.note,
                created_by: rec.created_by,
                created_at: rec.created_at,
            })
        })
    }

    fn delete_policy_rule<'a>(
        &'a self,
        raw_key: &'a str,
        rule_id: &'a str,
    ) -> OpsFuture<'a, bool> {
        Box::pin(async move {
            let now = unix_now_secs();
            let deleted = {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                eng.store()
                    .delete_ops_policy_rule(&account.id, rule_id)
                    .map_err(map_server_err)?
            };
            Ok(deleted)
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
            let now = unix_now_secs();
            let eng = self.engine();
            if let Ok((account, key)) = eng.authorize_console_ops_account(raw_key, now) {
                let _ = eng.store().record_audit(
                    now,
                    event,
                    Some(&account.id),
                    Some(&key.id),
                    None,
                    None,
                    asset_id,
                    None,
                    Some(detail),
                );
            }
            Ok(())
        })
    }

    fn list_custom_types<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<StoredCustomType>> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            let rows = eng
                .store()
                .list_ops_custom_types(&account.id)
                .map_err(map_server_err)?;
            Ok(rows.into_iter().map(record_to_custom_type).collect())
        })
    }

    fn get_custom_type<'a>(
        &'a self,
        raw_key: &'a str,
        slug: &'a str,
    ) -> OpsFuture<'a, Option<StoredCustomType>> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            let rec = eng
                .store()
                .get_ops_custom_type(&account.id, &slug.trim().to_ascii_lowercase())
                .map_err(map_server_err)?;
            Ok(rec.map(record_to_custom_type))
        })
    }

    fn save_custom_type<'a>(
        &'a self,
        raw_key: &'a str,
        custom_type: StoredCustomType,
    ) -> OpsFuture<'a, StoredCustomType> {
        Box::pin(async move {
            let now = unix_now_secs();
            let spec_json = serde_json::json!({
                "fields": custom_type.fields,
                "injections": custom_type.injections,
                "docsMarkdown": custom_type.docs_markdown,
            })
            .to_string();
            {
                let eng = self.engine();
                let (account, _key) = eng
                    .authorize_console_ops_account(raw_key, now)
                    .map_err(map_server_err)?;
                let rec = crate::store::OpsCustomTypeRecord {
                    owner_id: account.id,
                    slug: custom_type.slug.clone(),
                    name: custom_type.name.clone(),
                    exec_mode: custom_type.exec_mode.clone(),
                    description: custom_type.description.clone(),
                    default_base_url: custom_type.default_base_url.clone(),
                    spec_json,
                    created_at: custom_type.created_at,
                    updated_at: custom_type.updated_at,
                };
                eng.store()
                    .upsert_ops_custom_type(&rec)
                    .map_err(map_server_err)?;
            }
            Ok(custom_type)
        })
    }

    fn delete_custom_type<'a>(&'a self, raw_key: &'a str, slug: &'a str) -> OpsFuture<'a, bool> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            eng.store()
                .delete_ops_custom_type(&account.id, &slug.trim().to_ascii_lowercase())
                .map_err(map_server_err)
        })
    }

    fn get_account_ops_settings<'a>(
        &'a self,
        raw_key: &'a str,
    ) -> OpsFuture<'a, AccountOpsSettings> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            let raw = eng
                .store()
                .get_account_ops_settings(&account.id)
                .map_err(map_server_err)?;
            Ok(AccountOpsSettings::parse_or_default(raw.as_deref()))
        })
    }

    fn save_account_ops_settings<'a>(
        &'a self,
        raw_key: &'a str,
        settings: AccountOpsSettings,
    ) -> OpsFuture<'a, AccountOpsSettings> {
        Box::pin(async move {
            let now = unix_now_secs();
            let json = serde_json::to_string(&settings)
                .map_err(|e| OpsError::Internal(format!("序列化账号运维配置失败: {e}")))?;
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            eng.store()
                .upsert_account_ops_settings(&account.id, &json, now)
                .map_err(map_server_err)?;
            Ok(settings)
        })
    }
}

fn record_to_custom_type(rec: crate::store::OpsCustomTypeRecord) -> StoredCustomType {
    let spec: serde_json::Value = serde_json::from_str(&rec.spec_json).unwrap_or_default();
    let fields = spec
        .get("fields")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let injections = spec
        .get("injections")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let docs_markdown = spec
        .get("docsMarkdown")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    StoredCustomType {
        slug: rec.slug,
        name: rec.name,
        exec_mode: rec.exec_mode,
        description: rec.description,
        default_base_url: rec.default_base_url,
        fields,
        injections,
        docs_markdown,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

fn hydrate_policy_rule(
    rec: OpsPolicyRuleRecord,
    asset_names: &std::collections::HashMap<String, String>,
    group_names: &std::collections::HashMap<String, String>,
) -> Result<OpsPolicyRule, OpsError> {
    let scope_kind = PolicyScopeKind::parse(&rec.scope_kind)?;
    let effect = PolicyEffect::parse(&rec.effect)?;
    let scope_name = match scope_kind {
        PolicyScopeKind::Global => "全局 (global)".to_owned(),
        PolicyScopeKind::Asset => asset_names
            .get(&rec.scope_id)
            .cloned()
            .unwrap_or_else(|| rec.scope_id.clone()),
        PolicyScopeKind::Group => group_names
            .get(&rec.scope_id)
            .cloned()
            .unwrap_or_else(|| rec.scope_id.clone()),
    };
    Ok(OpsPolicyRule {
        id: rec.id,
        scope_kind,
        scope_id: rec.scope_id,
        scope_name,
        resource_kind: rec.resource_kind,
        effect,
        pattern: rec.pattern,
        note: rec.note,
        created_by: rec.created_by,
        created_at: rec.created_at,
    })
}

fn record_to_stored_credential(rec: OpsCredentialRecord) -> StoredOpsCredential {
    let secret = serde_json::from_str::<OpsCredentialSecret>(&rec.secret_json).unwrap_or_default();
    StoredOpsCredential {
        id: rec.id,
        name: rec.name,
        auth_kind: rec.auth_kind,
        username: rec.username,
        secret,
        note: rec.note,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

// ── Authenticated Local-Node Ops Bridge API (`/api/v1/ops/local-bridge/*`) ──
//
// Allows a user's own local `moralink-node` (`local-ops` feature) to execute SSH / SQL /
// Redis / Docker / S3 / HTTP connections DIRECTLY from the local machine's network stack
// (or via direct P2P PeerLink to a configured Connector) while keeping encrypted credential
// storage, policy rules, cross-device live approvals, and audit logs centralized on the server.

fn extract_bridge_token(headers: &HeaderMap) -> OpsResult<String> {
    let is_bridge = headers
        .get("x-moralink-local-bridge")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v == "1");
    if !is_bridge {
        return Err(OpsError::Forbidden(
            "仅允许受信任的本机 moralink-node 桥接访问".to_owned(),
        ));
    }
    let is_ai_or_cli = headers
        .get("x-moralink-ai")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        || headers
            .get("x-moralink-client")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|v| v.eq_ignore_ascii_case("cli") || v.eq_ignore_ascii_case("ai"));
    if is_ai_or_cli {
        return Err(OpsError::Forbidden(
            "禁止 AI/CLI 直接调用内部本机桥接接口".to_owned(),
        ));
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

pub fn build_local_bridge_router(ops_state: Arc<OpsState<ControlHub>>) -> Router {
    Router::new()
        .route("/api/v1/ops/local-bridge/account-id", post(bridge_account_id))
        .route("/api/v1/ops/local-bridge/resolve", post(bridge_resolve_asset))
        .route("/api/v1/ops/local-bridge/list-assets", post(bridge_list_assets))
        .route("/api/v1/ops/local-bridge/resolve-group", post(bridge_resolve_group))
        .route("/api/v1/ops/local-bridge/credential", post(bridge_get_credential))
        .route("/api/v1/ops/local-bridge/credentials", post(bridge_list_credentials))
        .route(
            "/api/v1/ops/local-bridge/effective-policies",
            post(bridge_effective_policies),
        )
        .route("/api/v1/ops/local-bridge/custom-types", post(bridge_list_custom_types))
        .route(
            "/api/v1/ops/local-bridge/account-settings",
            post(bridge_account_settings),
        )
        .route("/api/v1/ops/local-bridge/save-config", post(bridge_save_config))
        .route("/api/v1/ops/local-bridge/audit", post(bridge_record_audit))
        .route("/api/v1/ops/local-bridge/grant-check", post(bridge_grant_check))
        .route(
            "/api/v1/ops/local-bridge/approval-wait",
            post(bridge_approval_wait),
        )
        .with_state(ops_state)
}

async fn bridge_account_id(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Value>> {
    let token = extract_bridge_token(&headers)?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    Ok(Json(json!({ "accountId": account_id })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeResolveReq {
    #[serde(default)]
    asset_id: Option<String>,
    #[serde(default)]
    asset_ref: Option<String>,
}

async fn bridge_resolve_asset(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgeResolveReq>,
) -> OpsResult<Json<ResolvedOpsAsset>> {
    let token = extract_bridge_token(&headers)?;
    let asset = if let Some(id) = body.asset_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        st.backend.resolve_asset(&token, id).await?
    } else if let Some(r) = body
        .asset_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        st.backend.resolve_asset_by_ref(&token, r).await?
    } else {
        return Err(OpsError::Validation("缺少 assetId 或 assetRef".to_owned()));
    };
    Ok(Json(asset))
}

async fn bridge_list_assets(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<ResolvedOpsAsset>>> {
    let token = extract_bridge_token(&headers)?;
    let assets = st.backend.list_all_assets(&token).await?;
    Ok(Json(assets))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeResolveGroupReq {
    group_ref: String,
}

async fn bridge_resolve_group(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgeResolveGroupReq>,
) -> OpsResult<Json<Value>> {
    let token = extract_bridge_token(&headers)?;
    let (id, name) = st.backend.resolve_group(&token, &body.group_ref).await?;
    Ok(Json(json!({ "id": id, "name": name })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeCredentialReq {
    credential_id: String,
}

async fn bridge_get_credential(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgeCredentialReq>,
) -> OpsResult<Json<StoredOpsCredential>> {
    let token = extract_bridge_token(&headers)?;
    let cred = st.backend.get_credential(&token, &body.credential_id).await?;
    Ok(Json(cred))
}

async fn bridge_list_credentials(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<StoredOpsCredential>>> {
    let token = extract_bridge_token(&headers)?;
    let creds = st.backend.list_credentials(&token).await?;
    Ok(Json(creds))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgePoliciesReq {
    asset_id: String,
    resource_kind: String,
}

async fn bridge_effective_policies(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgePoliciesReq>,
) -> OpsResult<Json<Vec<OpsPolicyRule>>> {
    let token = extract_bridge_token(&headers)?;
    let asset = st.backend.resolve_asset(&token, &body.asset_id).await?;
    let rules = st
        .backend
        .list_effective_policy_rules(&token, &asset, &body.resource_kind)
        .await?;
    Ok(Json(rules))
}

async fn bridge_list_custom_types(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
) -> OpsResult<Json<Vec<StoredCustomType>>> {
    let token = extract_bridge_token(&headers)?;
    let list = st.backend.list_custom_types(&token).await?;
    Ok(Json(list))
}

async fn bridge_account_settings(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
) -> OpsResult<Json<AccountOpsSettings>> {
    let token = extract_bridge_token(&headers)?;
    let settings = st.backend.get_account_ops_settings(&token).await?;
    Ok(Json(settings))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeSaveConfigReq {
    asset_id: String,
    config: AssetOpsConfig,
}

async fn bridge_save_config(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgeSaveConfigReq>,
) -> OpsResult<Json<AssetOpsConfig>> {
    let token = extract_bridge_token(&headers)?;
    let saved = st
        .backend
        .save_asset_config(&token, &body.asset_id, body.config)
        .await?;
    st.drivers.invalidate_asset_drivers(&body.asset_id).await;
    Ok(Json(saved))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeAuditReq {
    event: String,
    #[serde(default)]
    asset_id: Option<String>,
    detail: String,
}

async fn bridge_record_audit(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgeAuditReq>,
) -> OpsResult<Json<Value>> {
    let token = extract_bridge_token(&headers)?;
    st.backend
        .record_ops_audit(&token, &body.event, body.asset_id.as_deref(), &body.detail)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeGrantCheckReq {
    asset_id: String,
    driver_kind: String,
    normalized_subject: String,
}

async fn bridge_grant_check(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(body): Json<BridgeGrantCheckReq>,
) -> OpsResult<Json<Option<SessionGrant>>> {
    let token = extract_bridge_token(&headers)?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    let grant = st.approvals.has_active_grant(
        &account_id,
        &body.asset_id,
        &body.driver_kind,
        &body.normalized_subject,
    );
    Ok(Json(grant))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeApprovalWaitReq {
    req: ApprovalRequest,
    timeout_secs: u64,
}

async fn bridge_approval_wait(
    State(st): State<Arc<OpsState<ControlHub>>>,
    headers: HeaderMap,
    Json(mut body): Json<BridgeApprovalWaitReq>,
) -> OpsResult<Json<Option<ApprovalWaitOutcome>>> {
    let token = extract_bridge_token(&headers)?;
    let account_id = st.backend.resolve_account_id(&token).await?;
    if st.approvals.online_approver_count(&account_id) == 0 {
        return Ok(Json(None));
    }
    // Enforce server-verified account_id to prevent cross-account spoofing.
    body.req.account_id = account_id;
    let wait_secs = body.timeout_secs.clamp(5, 120);
    let outcome = st
        .approvals
        .request_approval(body.req, Duration::from_secs(wait_secs))
        .await;
    Ok(Json(Some(outcome)))
}
