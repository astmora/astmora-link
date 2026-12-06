use std::{future::Future, pin::Pin, sync::Arc};

use astmora_control_proto::AssetKind;
use serde::{Deserialize, Serialize};

use crate::{
    approval::{ApprovalRequest, ApprovalWaitOutcome, SessionGrant},
    config::{
        AccountOpsSettings, AssetOpsConfig, StoredCustomType, StoredOpsCredential, StoredOpsSnippet,
    },
    error::OpsResult,
    policy::{OpsPolicyRule, PolicyEffect, PolicyScopeKind},
};

pub type OpsFuture<'a, T> = Pin<Box<dyn Future<Output = OpsResult<T>> + Send + 'a>>;

/// Resolved personal asset + persisted ops configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedOpsAsset {
    pub id: String,
    pub name: String,
    pub alias: String,
    pub kind: AssetKind,
    pub has_host_node: bool,
    /// Optional configured Connector/proxy node ID (`node_...`) when routed via a peer node.
    #[serde(default)]
    pub host_node_id: Option<String>,
    pub online: bool,
    pub virtual_ip: Option<String>,
    pub target_host: Option<String>,
    pub target_port: Option<u16>,
    pub groups: Vec<(String, String)>,
    pub config: AssetOpsConfig,
}

/// Concrete TCP endpoint to dial for an ops driver (`Direct` or `PeerLink` loopback tunnel).
pub struct DialEndpoint {
    pub dial_host: String,
    pub dial_port: u16,
    pub logical_host: String,
    pub logical_port: u16,
    pub via_tunnel: bool,
    /// Keeps an active PeerLink loopback forwarder alive while held by a session or pool.
    pub lease: Option<Arc<dyn Send + Sync>>,
}

#[derive(Debug, Clone)]
pub struct CreateOpsPolicyRuleInput {
    pub scope_kind: PolicyScopeKind,
    pub scope_id: String,
    pub resource_kind: String,
    pub effect: PolicyEffect,
    pub pattern: String,
    pub note: String,
    pub created_by: String,
}

/// Host abstraction implemented by `ControlHub` in `astmora-control-server`.
pub trait OpsBackend: Send + Sync + 'static {
    /// Identifies the network origin where this backend dials targets
    /// (e.g. `"control-server"`, `"local-node"`, or `"local-cli"`).
    fn dial_origin(&self) -> &'static str {
        "control-server"
    }

    /// Authenticates `raw_key` and returns the canonical owner account ID for strict multi-tenant isolation.
    fn resolve_account_id<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, String>;

    fn resolve_asset<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
    ) -> OpsFuture<'a, ResolvedOpsAsset>;

    /// Resolves an asset by exact ID, alias, `group/name`, or exact name (errors on ambiguity).
    fn resolve_asset_by_ref<'a>(
        &'a self,
        raw_key: &'a str,
        asset_ref: &'a str,
    ) -> OpsFuture<'a, ResolvedOpsAsset>;

    fn list_all_assets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>>;

    fn resolve_group<'a>(
        &'a self,
        raw_key: &'a str,
        group_ref: &'a str,
    ) -> OpsFuture<'a, (String, String)>;

    fn save_asset_config<'a>(
        &'a self,
        raw_key: &'a str,
        asset_id: &'a str,
        config: AssetOpsConfig,
    ) -> OpsFuture<'a, AssetOpsConfig>;

    fn list_mysql_assets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<ResolvedOpsAsset>>;

    fn dial_tcp_for_asset<'a>(
        &'a self,
        raw_key: &'a str,
        asset: &'a ResolvedOpsAsset,
        target_host: &'a str,
        target_port: u16,
    ) -> OpsFuture<'a, DialEndpoint>;

    fn list_credentials<'a>(
        &'a self,
        raw_key: &'a str,
    ) -> OpsFuture<'a, Vec<StoredOpsCredential>>;

    fn get_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential_id: &'a str,
    ) -> OpsFuture<'a, StoredOpsCredential>;

    fn save_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential: StoredOpsCredential,
    ) -> OpsFuture<'a, StoredOpsCredential>;

    fn delete_credential<'a>(
        &'a self,
        raw_key: &'a str,
        credential_id: &'a str,
    ) -> OpsFuture<'a, bool>;

    fn list_snippets<'a>(&'a self, raw_key: &'a str) -> OpsFuture<'a, Vec<StoredOpsSnippet>>;

    fn save_snippet<'a>(
        &'a self,
        raw_key: &'a str,
        snippet: StoredOpsSnippet,
    ) -> OpsFuture<'a, StoredOpsSnippet>;

    fn delete_snippet<'a>(
        &'a self,
        raw_key: &'a str,
        snippet_id: &'a str,
    ) -> OpsFuture<'a, bool>;

    fn list_policy_rules<'a>(
        &'a self,
        raw_key: &'a str,
        scope_kind: Option<PolicyScopeKind>,
        scope_id: Option<&'a str>,
        resource_kind: Option<&'a str>,
    ) -> OpsFuture<'a, Vec<OpsPolicyRule>>;

    fn list_effective_policy_rules<'a>(
        &'a self,
        raw_key: &'a str,
        asset: &'a ResolvedOpsAsset,
        resource_kind: &'a str,
    ) -> OpsFuture<'a, Vec<OpsPolicyRule>>;

    fn create_policy_rule<'a>(
        &'a self,
        raw_key: &'a str,
        input: CreateOpsPolicyRuleInput,
    ) -> OpsFuture<'a, OpsPolicyRule>;

    fn delete_policy_rule<'a>(
        &'a self,
        raw_key: &'a str,
        rule_id: &'a str,
    ) -> OpsFuture<'a, bool>;

    fn record_ops_audit<'a>(
        &'a self,
        raw_key: &'a str,
        event: &'a str,
        asset_id: Option<&'a str>,
        detail: &'a str,
    ) -> OpsFuture<'a, ()>;

    fn list_custom_types<'a>(
        &'a self,
        raw_key: &'a str,
    ) -> OpsFuture<'a, Vec<StoredCustomType>>;

    fn get_custom_type<'a>(
        &'a self,
        raw_key: &'a str,
        slug: &'a str,
    ) -> OpsFuture<'a, Option<StoredCustomType>>;

    fn save_custom_type<'a>(
        &'a self,
        raw_key: &'a str,
        custom_type: StoredCustomType,
    ) -> OpsFuture<'a, StoredCustomType>;

    fn delete_custom_type<'a>(
        &'a self,
        raw_key: &'a str,
        slug: &'a str,
    ) -> OpsFuture<'a, bool>;

    fn get_account_ops_settings<'a>(
        &'a self,
        _raw_key: &'a str,
    ) -> OpsFuture<'a, AccountOpsSettings> {
        Box::pin(async { Ok(AccountOpsSettings::default()) })
    }

    fn save_account_ops_settings<'a>(
        &'a self,
        _raw_key: &'a str,
        settings: AccountOpsSettings,
    ) -> OpsFuture<'a, AccountOpsSettings> {
        Box::pin(async move { Ok(settings) })
    }

    /// Optional remote 24h session grant check used by local-node `OpsBackend` delegates
    /// whose live approval coordinator lives on the central control server.
    fn check_remote_grant<'a>(
        &'a self,
        _raw_key: &'a str,
        _asset_id: &'a str,
        _driver_kind: &'a str,
        _normalized_subject: &'a str,
    ) -> OpsFuture<'a, Option<SessionGrant>> {
        Box::pin(async { Ok(None) })
    }

    /// Optional remote live cross-device human approval wait. Returning `Ok(None)` instructs
    /// `unified.rs` to fall back to the local in-process `ApprovalCoordinator`.
    fn request_remote_approval<'a>(
        &'a self,
        _raw_key: &'a str,
        _req: ApprovalRequest,
        _timeout_secs: u64,
    ) -> OpsFuture<'a, Option<ApprovalWaitOutcome>> {
        Box::pin(async { Ok(None) })
    }
}
