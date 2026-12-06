use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Ordered network proxy hop shared by all networked ops drivers (SSH, SQL, Redis, Docker, Custom HTTP).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProxyHop {
    /// Forward through a Link PeerLink host node referenced by an asset ID.
    PeerLink {
        #[serde(rename = "assetId")]
        asset_id: String,
    },
    /// Forward through an existing SSH asset (direct-tcpip channel).
    SshAsset {
        #[serde(rename = "assetId")]
        asset_id: String,
    },
    /// Forward through an RFC 1928 / 1929 SOCKS5 proxy server.
    Socks5 {
        host: String,
        port: u16,
        #[serde(default)]
        username: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "credentialId")]
        credential_id: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProxyHopView {
    PeerLink {
        #[serde(rename = "assetId")]
        asset_id: String,
    },
    SshAsset {
        #[serde(rename = "assetId")]
        asset_id: String,
    },
    Socks5 {
        host: String,
        port: u16,
        username: String,
        #[serde(rename = "hasPassword")]
        has_password: bool,
        #[serde(rename = "credentialId")]
        credential_id: Option<String>,
    },
}

impl ProxyHop {
    pub fn to_view(&self) -> ProxyHopView {
        match self {
            Self::PeerLink { asset_id } => ProxyHopView::PeerLink {
                asset_id: asset_id.clone(),
            },
            Self::SshAsset { asset_id } => ProxyHopView::SshAsset {
                asset_id: asset_id.clone(),
            },
            Self::Socks5 {
                host,
                port,
                username,
                password,
                credential_id,
            } => ProxyHopView::Socks5 {
                host: host.clone(),
                port: *port,
                username: username.clone(),
                has_password: password.as_deref().is_some_and(|s| !s.is_empty()),
                credential_id: credential_id.clone(),
            },
        }
    }
}

/// Custom asset configuration for user-defined HTTP/CLI asset types (`ops_custom_types`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAssetConfig {
    /// References `ops_custom_types.slug` (or `"http"` for ad-hoc generic HTTP asset).
    #[serde(default)]
    pub type_slug: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
    /// Secret field values injected strictly on the host via `authtmpl` (never returned to Web/AI).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAssetConfigView {
    pub type_slug: String,
    pub base_url: String,
    pub credential_id: Option<String>,
    pub fields: BTreeMap<String, String>,
    /// Names of configured secret fields (values are never exposed).
    pub configured_secret_keys: Vec<String>,
    pub configured: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomConfigPatch {
    #[serde(default)]
    pub type_slug: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub fields: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub secret_fields: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub clear_secret_fields: Vec<String>,
}

/// User-defined custom asset type specification stored in `ops_custom_types`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomTypeFieldSpec {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
}

/// Host-side credential injection rule for custom HTTP types.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomHttpInjectionSpec {
    /// `"header"` | `"query"`
    pub target: String,
    /// Header name (e.g. `Authorization`, `X-API-Key`) or query parameter name.
    pub name: String,
    /// Template rendered via `authtmpl::render_template` (e.g. `Bearer {{ api_token }}`).
    pub template: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCustomType {
    pub slug: String,
    pub name: String,
    /// `"http"` (built-in host HTTP client + proxy_chain + template injection)
    #[serde(default = "default_custom_exec_mode")]
    pub exec_mode: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_base_url: String,
    #[serde(default)]
    pub fields: Vec<CustomTypeFieldSpec>,
    #[serde(default)]
    pub injections: Vec<CustomHttpInjectionSpec>,
    #[serde(default)]
    pub docs_markdown: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

fn default_custom_exec_mode() -> String {
    "http".to_owned()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveCustomTypeInput {
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub exec_mode: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default_base_url: Option<String>,
    #[serde(default)]
    pub fields: Option<Vec<CustomTypeFieldSpec>>,
    #[serde(default)]
    pub injections: Option<Vec<CustomHttpInjectionSpec>>,
    #[serde(default)]
    pub docs_markdown: Option<String>,
}

/// Asset-level approval mode controlling how `NeedConfirm` operations are handled (§3.3).
/// Can ONLY be modified by humans via Web/Desktop Console UI (rejected for CLI/AI callers).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// Human approval only (interactive TTY or live cross-device Console card).
    #[default]
    Default,
    /// Model-assisted approval with human fallback on rejection, obfuscation, or reviewer error.
    Assisted,
    /// Unattended fail-closed mode: auto-allow only on explicit model approval; otherwise hard deny.
    Autopilot,
}

impl ApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Assisted => "assisted",
            Self::Autopilot => "autopilot",
        }
    }
}

/// Account-level review policy controlling how AI Agent / Skill (`--ai`) SSH operations
/// are gated for human confirmation.
/// Can ONLY be modified by humans via Web/Desktop Console UI (rejected for CLI/AI callers).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SshSkillReviewMode {
    /// No human review popup: Skill SSH commands execute directly (hard catastrophic guards
    /// and explicit `Deny` rules still apply).
    None,
    /// Smart risk review (default): routine read-only inspections pass automatically;
    /// when the AI agent flags a command as risky (`--review` / `--risk-reason`) OR the
    /// server policy detects non-readonly / mutating / risky operations, a live human
    /// confirmation popup is shown.
    #[default]
    Risk,
    /// Full human review: EVERY Skill SSH command (including read-only commands) MUST be
    /// confirmed via live human approval popup (or interactive TTY) before execution.
    All,
}

impl SshSkillReviewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Risk => "risk",
            Self::All => "all",
        }
    }

    pub fn human_review_enabled(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Persisted account-level ops settings (replicated across HA cluster servers).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountOpsSettings {
    #[serde(default)]
    pub ssh_skill_review_mode: SshSkillReviewMode,
    /// Optional account-wide default OpenAI-compatible reviewer used when an asset enables
    /// `assisted` / `autopilot` without defining its own per-asset `modelReviewer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_reviewer: Option<ModelReviewerConfig>,
}

impl AccountOpsSettings {
    pub fn parse_or_default(raw: Option<&str>) -> Self {
        raw.and_then(|s| serde_json::from_str::<Self>(s).ok())
            .unwrap_or_default()
    }

    pub fn apply_patch(&self, patch: AccountOpsSettingsPatch) -> Self {
        let mut next = self.clone();
        if let Some(mode) = patch.ssh_skill_review_mode {
            next.ssh_skill_review_mode = mode;
        }
        next.default_model_reviewer = merge_model_reviewer_slot(
            next.default_model_reviewer,
            patch.default_model_reviewer,
            patch.clear_default_model_reviewer_api_key,
            true,
        );
        next
    }
}

/// Request payload for `PUT /api/v1/ops/settings` (human Console UI only).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountOpsSettingsPatch {
    #[serde(default, alias = "opsSkillReviewMode")]
    pub ssh_skill_review_mode: Option<SshSkillReviewMode>,
    #[serde(default)]
    pub default_model_reviewer: Option<ModelReviewerConfigPatch>,
    #[serde(default)]
    pub clear_default_model_reviewer_api_key: bool,
    #[serde(default)]
    pub ai: bool,
}

pub fn default_model_reviewer_timeout_secs() -> u64 {
    15
}

/// Asset-level or account-level OpenAI-compatible `/v1/chat/completions` reviewer configuration (§3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReviewerConfig {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default = "default_model_reviewer_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for ModelReviewerConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            model: String::new(),
            api_key: None,
            timeout_secs: default_model_reviewer_timeout_secs(),
        }
    }
}

impl ModelReviewerConfig {
    pub fn is_configured(&self) -> bool {
        !self.endpoint.trim().is_empty() && !self.model.trim().is_empty()
    }

    pub fn to_view(&self) -> ModelReviewerConfigView {
        ModelReviewerConfigView {
            endpoint: self.endpoint.trim().to_owned(),
            model: self.model.trim().to_owned(),
            has_api_key: self.api_key.as_deref().is_some_and(|s| !s.is_empty()),
            timeout_secs: if self.timeout_secs == 0 {
                default_model_reviewer_timeout_secs()
            } else {
                self.timeout_secs.clamp(1, 120)
            },
            configured: self.is_configured(),
        }
    }
}

/// Sanitized view of `ModelReviewerConfig` (NEVER exposes plaintext `api_key`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReviewerConfigView {
    pub endpoint: String,
    pub model: String,
    pub has_api_key: bool,
    pub timeout_secs: u64,
    pub configured: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReviewerConfigPatch {
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Persisted ops configuration attached to an Astmora Link asset.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetOpsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mysql: Option<MysqlAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres: Option<PostgresAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite: Option<SqliteAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redis: Option<RedisAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<DockerAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3: Option<S3AssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elasticsearch: Option<ElasticsearchAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<CustomAssetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rdp: Option<RdpAssetConfig>,
    /// Ordered multi-hop proxy chain (`PeerLink` / `SSH` / `SOCKS5`) shared across networked drivers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_chain: Vec<ProxyHop>,
    /// Asset-level approval mode (`default` | `assisted` | `autopilot`).
    #[serde(default)]
    pub approval_mode: ApprovalMode,
    /// Optional OpenAI-compatible reviewer config used in `assisted` / `autopilot` modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_reviewer: Option<ModelReviewerConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshAssetConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    /// `"password"` | `"private_key"` | `"mfa"` | `"credential"` | `"none"`
    #[serde(default = "default_ssh_auth_kind")]
    pub auth_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    /// When `auth_kind == "mfa"`: `"password"` | `"private_key"` | `"keyboard_interactive"`
    #[serde(default = "default_mfa_primary_auth")]
    pub mfa_primary_auth: String,
    /// Optional Base32 secret or `otpauth://totp/...` URI for automatic RFC 6238 TOTP generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp_secret: Option<String>,
    /// When `auth_kind == "credential"`: references a saved reusable `ops_credentials.id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub default_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host_asset_id: Option<String>,
}

fn default_ssh_auth_kind() -> String {
    "password".to_owned()
}

fn default_mfa_primary_auth() -> String {
    "password".to_owned()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlAssetConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Optional saved `ops_credentials.id` providing reusable username/password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub tls: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresAssetConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub tls: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteAssetConfig {
    /// Local filesystem path or remote path on `ssh_asset_id`.
    #[serde(default)]
    pub path: String,
    /// Optional SSH asset ID hosting this SQLite file (transparent SFTP pull + sync-back).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_asset_id: Option<String>,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisAssetConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub database: i64,
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub tls_skip_verify: bool,
    #[serde(default)]
    pub key_separator: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_color: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerAssetConfig {
    /// `unix:///var/run/docker.sock`, `tcp://host:2375`, or `host:2375`.
    #[serde(default)]
    pub endpoint: String,
    /// Optional SSH asset ID to delegate Docker CLI commands over SSH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_asset_id: Option<String>,
}

fn default_s3_region() -> String {
    "us-east-1".to_owned()
}

fn default_s3_path_style() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3AssetConfig {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default = "default_s3_region")]
    pub region: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_access_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default = "default_s3_path_style")]
    pub path_style: bool,
    #[serde(default)]
    pub tls_skip_verify: bool,
}

impl Default for S3AssetConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            region: default_s3_region(),
            bucket: String::new(),
            access_key_id: String::new(),
            secret_access_key: None,
            session_token: None,
            credential_id: None,
            path_style: default_s3_path_style(),
            tls_skip_verify: false,
        }
    }
}

fn default_es_auth_type() -> String {
    "none".to_owned()
}

fn default_es_timeout_secs() -> u64 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElasticsearchAssetConfig {
    #[serde(default)]
    pub endpoint: String,
    /// `"none"` | `"basic"` | `"api_key"` | `"bearer"`
    #[serde(default = "default_es_auth_type")]
    pub auth_type: String,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub default_index: String,
    #[serde(default)]
    pub tls_skip_verify: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_color: Option<String>,
    #[serde(default = "default_es_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for ElasticsearchAssetConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            auth_type: default_es_auth_type(),
            username: String::new(),
            password: None,
            api_key: None,
            bearer_token: None,
            credential_id: None,
            default_index: String::new(),
            tls_skip_verify: false,
            read_only: false,
            mark_color: None,
            timeout_secs: default_es_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RdpAssetConfig {
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub domain: String,
    /// Optional saved `ops_credentials.id` providing reusable RDP username/password/domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub fullscreen: bool,
}

/// Secret payload stored inside a reusable `ops_credentials` entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpsCredentialSecret {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    /// `"password"` | `"private_key"` | `"keyboard_interactive"`
    #[serde(default = "default_mfa_primary_auth")]
    pub mfa_primary_auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp_secret: Option<String>,
    /// Optional Windows/AD domain or workgroup (used by RDP credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Allowed protocol scopes (`ssh`, `mysql`, `rdp`). Empty defaults by `auth_kind`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredOpsCredential {
    pub id: String,
    pub name: String,
    /// `"password"` | `"private_key"` | `"mfa"`
    pub auth_kind: String,
    pub username: String,
    pub secret: OpsCredentialSecret,
    pub note: String,
    pub created_at: i64,
    pub updated_at: i64,
}

pub fn normalize_credential_scopes(raw: &[String], auth_kind: &str) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let norm = match item.trim().to_ascii_lowercase().as_str() {
            "es" | "opensearch" => "elasticsearch".to_owned(),
            other => other.to_owned(),
        };
        if matches!(
            norm.as_str(),
            "ssh" | "mysql" | "postgres" | "redis" | "rdp" | "s3" | "elasticsearch"
        ) && !out.contains(&norm)
        {
            out.push(norm);
        }
    }
    if out.is_empty() {
        if auth_kind.eq_ignore_ascii_case("password") {
            return vec![
                "ssh".to_owned(),
                "mysql".to_owned(),
                "postgres".to_owned(),
                "redis".to_owned(),
                "rdp".to_owned(),
                "s3".to_owned(),
                "elasticsearch".to_owned(),
            ];
        }
        return vec!["ssh".to_owned()];
    }
    out
}

impl StoredOpsCredential {
    pub fn effective_scopes(&self) -> Vec<String> {
        normalize_credential_scopes(&self.secret.scopes, &self.auth_kind)
    }

    pub fn to_view(&self) -> OpsCredentialView {
        OpsCredentialView {
            id: self.id.clone(),
            name: self.name.clone(),
            auth_kind: self.auth_kind.clone(),
            username: self.username.clone(),
            domain: self.secret.domain.clone().unwrap_or_default(),
            scopes: self.effective_scopes(),
            mfa_primary_auth: normalize_mfa_primary(&self.secret.mfa_primary_auth).to_owned(),
            has_password: self
                .secret
                .password
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            has_private_key: self
                .secret
                .private_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_passphrase: self
                .secret
                .passphrase
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            has_totp_secret: self
                .secret
                .totp_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            note: self.note.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    pub fn apply_input(&self, input: SaveOpsCredentialInput, now_ts: i64) -> Self {
        let mut next = self.clone();
        if let Some(name) = input.name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
            next.name = name;
        }
        if let Some(ak) = input.auth_kind {
            let norm = ak.trim().to_ascii_lowercase();
            if matches!(norm.as_str(), "password" | "private_key" | "mfa") {
                next.auth_kind = norm;
            }
        }
        if let Some(u) = input.username {
            next.username = u.trim().to_owned();
        }
        if let Some(d) = input.domain {
            let trimmed = d.trim();
            next.secret.domain = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            };
        }
        if let Some(scopes) = input.scopes {
            next.secret.scopes = normalize_credential_scopes(&scopes, &next.auth_kind);
        } else if next.secret.scopes.is_empty() {
            next.secret.scopes = normalize_credential_scopes(&[], &next.auth_kind);
        }
        if let Some(note) = input.note {
            next.note = note.trim().to_owned();
        }
        if let Some(primary) = input.mfa_primary_auth {
            next.secret.mfa_primary_auth = normalize_mfa_primary(&primary).to_owned();
        }
        if input.clear_password {
            next.secret.password = None;
        } else if let Some(pw) = input.password.filter(|s| !s.is_empty()) {
            next.secret.password = Some(pw);
        }
        if input.clear_private_key {
            next.secret.private_key = None;
        } else if let Some(pk) = input.private_key.filter(|s| !s.trim().is_empty()) {
            next.secret.private_key = Some(pk);
        }
        if input.clear_passphrase {
            next.secret.passphrase = None;
        } else if let Some(pp) = input.passphrase.filter(|s| !s.is_empty()) {
            next.secret.passphrase = Some(pp);
        }
        if input.clear_totp_secret {
            next.secret.totp_secret = None;
        } else if let Some(totp) = input.totp_secret.filter(|s| !s.trim().is_empty()) {
            next.secret.totp_secret = Some(totp.trim().to_owned());
        }
        next.updated_at = now_ts;
        next
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpsCredentialView {
    pub id: String,
    pub name: String,
    pub auth_kind: String,
    pub username: String,
    pub domain: String,
    pub scopes: Vec<String>,
    pub mfa_primary_auth: String,
    pub has_password: bool,
    pub has_private_key: bool,
    pub has_passphrase: bool,
    pub has_totp_secret: bool,
    pub note: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveOpsCredentialInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub auth_kind: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub mfa_primary_auth: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub private_key: Option<String>,
    #[serde(default)]
    pub clear_private_key: bool,
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub clear_passphrase: bool,
    #[serde(default)]
    pub totp_secret: Option<String>,
    #[serde(default)]
    pub clear_totp_secret: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredOpsSnippet {
    pub id: String,
    pub name: String,
    pub category: String,
    pub command: String,
    pub description: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveOpsSnippetInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

pub fn normalize_mfa_primary(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "private_key" | "publickey" | "key" => "private_key",
        "keyboard_interactive" | "interactive" | "totp" | "otp" => "keyboard_interactive",
        _ => "password",
    }
}

/// Sanitized ops config view returned to Web console (never echoes raw secrets).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetOpsConfigView {
    pub asset_id: String,
    pub ssh: SshAssetConfigView,
    pub mysql: MysqlAssetConfigView,
    pub postgres: PostgresAssetConfigView,
    pub sqlite: SqliteAssetConfigView,
    pub redis: RedisAssetConfigView,
    pub docker: DockerAssetConfigView,
    pub s3: S3AssetConfigView,
    pub elasticsearch: ElasticsearchAssetConfigView,
    pub custom: CustomAssetConfigView,
    pub rdp: RdpAssetConfigView,
    pub proxy_chain: Vec<ProxyHopView>,
    pub approval_mode: ApprovalMode,
    pub model_reviewer: Option<ModelReviewerConfigView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshAssetConfigView {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    pub has_password: bool,
    pub has_private_key: bool,
    pub has_passphrase: bool,
    pub mfa_primary_auth: String,
    pub has_totp_secret: bool,
    pub credential_id: Option<String>,
    pub default_dir: String,
    pub jump_host_asset_id: Option<String>,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlAssetConfigView {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
    pub credential_id: Option<String>,
    pub database: String,
    pub tls: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresAssetConfigView {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
    pub credential_id: Option<String>,
    pub database: String,
    pub tls: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteAssetConfigView {
    pub path: String,
    pub ssh_asset_id: Option<String>,
    pub is_remote: bool,
    pub read_only: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisAssetConfigView {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
    pub credential_id: Option<String>,
    pub database: i64,
    pub tls: bool,
    pub tls_skip_verify: bool,
    pub key_separator: String,
    pub read_only: bool,
    pub mark_color: Option<String>,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerAssetConfigView {
    pub endpoint: String,
    pub ssh_asset_id: Option<String>,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct S3AssetConfigView {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub has_secret_access_key: bool,
    pub has_session_token: bool,
    pub credential_id: Option<String>,
    pub path_style: bool,
    pub tls_skip_verify: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElasticsearchAssetConfigView {
    pub endpoint: String,
    pub auth_type: String,
    pub username: String,
    pub has_password: bool,
    pub has_api_key: bool,
    pub has_bearer_token: bool,
    pub credential_id: Option<String>,
    pub default_index: String,
    pub tls_skip_verify: bool,
    pub read_only: bool,
    pub mark_color: Option<String>,
    pub timeout_secs: u64,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RdpAssetConfigView {
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub credential_id: Option<String>,
    pub fullscreen: bool,
    pub configured: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateOpsConfigInput {
    #[serde(default)]
    pub ssh: Option<SshConfigPatch>,
    #[serde(default)]
    pub mysql: Option<MysqlConfigPatch>,
    #[serde(default)]
    pub postgres: Option<PostgresConfigPatch>,
    #[serde(default)]
    pub sqlite: Option<SqliteConfigPatch>,
    #[serde(default)]
    pub redis: Option<RedisConfigPatch>,
    #[serde(default)]
    pub docker: Option<DockerConfigPatch>,
    #[serde(default)]
    pub s3: Option<S3ConfigPatch>,
    #[serde(default)]
    pub elasticsearch: Option<ElasticsearchConfigPatch>,
    #[serde(default)]
    pub custom: Option<CustomConfigPatch>,
    #[serde(default)]
    pub rdp: Option<RdpConfigPatch>,
    #[serde(default)]
    pub proxy_chain: Option<Vec<ProxyHop>>,
    #[serde(default)]
    pub approval_mode: Option<ApprovalMode>,
    #[serde(default)]
    pub model_reviewer: Option<ModelReviewerConfigPatch>,
    #[serde(default)]
    pub clear_model_reviewer_api_key: bool,
    /// Optional AI caller marker; modifying `approvalMode` / `modelReviewer` is rejected when true.
    #[serde(default)]
    pub ai: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshConfigPatch {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub auth_kind: Option<String>,
    /// Empty string or None preserves existing password unless `clearPassword = true`.
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub private_key: Option<String>,
    #[serde(default)]
    pub clear_private_key: bool,
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub clear_passphrase: bool,
    #[serde(default)]
    pub mfa_primary_auth: Option<String>,
    #[serde(default)]
    pub totp_secret: Option<String>,
    #[serde(default)]
    pub clear_totp_secret: bool,
    #[serde(default)]
    pub credential_id: Option<String>,
    /// Transient runtime one-time OTP code (used for test-connection / quick auth, never persisted).
    #[serde(default)]
    pub one_time_code: Option<String>,
    #[serde(default)]
    pub default_dir: Option<String>,
    #[serde(default)]
    pub jump_host_asset_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlConfigPatch {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    /// Empty string or None preserves existing password unless `clearPassword = true`.
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    /// Optional saved `ops_credentials.id`. Empty string clears credential binding.
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub tls: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresConfigPatch {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub tls: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteConfigPatch {
    #[serde(default)]
    pub path: Option<String>,
    /// Empty string clears remote SSH host binding (switches to local file).
    #[serde(default)]
    pub ssh_asset_id: Option<String>,
    #[serde(default)]
    pub read_only: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisConfigPatch {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub database: Option<i64>,
    #[serde(default)]
    pub tls: Option<bool>,
    #[serde(default)]
    pub tls_skip_verify: Option<bool>,
    #[serde(default)]
    pub key_separator: Option<String>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub mark_color: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerConfigPatch {
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Empty string clears SSH delegation binding.
    #[serde(default)]
    pub ssh_asset_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3ConfigPatch {
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub access_key_id: Option<String>,
    /// Empty string or None preserves existing secret unless `clearSecretAccessKey = true`.
    #[serde(default)]
    pub secret_access_key: Option<String>,
    #[serde(default)]
    pub clear_secret_access_key: bool,
    /// Empty string or None preserves existing session token unless `clearSessionToken = true`.
    #[serde(default)]
    pub session_token: Option<String>,
    #[serde(default)]
    pub clear_session_token: bool,
    /// Optional saved `ops_credentials.id`. Empty string clears credential binding.
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub path_style: Option<bool>,
    #[serde(default)]
    pub tls_skip_verify: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElasticsearchConfigPatch {
    #[serde(default)]
    pub endpoint: Option<String>,
    /// `"none"` | `"basic"` | `"api_key"` | `"bearer"`
    #[serde(default)]
    pub auth_type: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub clear_bearer_token: bool,
    /// Optional saved `ops_credentials.id`. Empty string clears credential binding.
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub default_index: Option<String>,
    #[serde(default)]
    pub tls_skip_verify: Option<bool>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub mark_color: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RdpConfigPatch {
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    /// Optional saved `ops_credentials.id`. Empty string clears credential binding.
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub fullscreen: Option<bool>,
}

impl AssetOpsConfig {
    pub fn parse_or_default(raw: Option<&str>) -> Self {
        raw.and_then(|s| serde_json::from_str::<Self>(s).ok())
            .unwrap_or_default()
    }

    pub fn merge_patch(&self, patch: UpdateOpsConfigInput) -> Self {
        let mut next = self.clone();
        if let Some(ssh_patch) = patch.ssh {
            let mut cur = next.ssh.unwrap_or_default();
            if let Some(h) = ssh_patch.host {
                cur.host = h.trim().to_owned();
            }
            if let Some(p) = ssh_patch.port {
                cur.port = p;
            }
            if let Some(u) = ssh_patch.username {
                cur.username = u.trim().to_owned();
            }
            if let Some(ak) = ssh_patch.auth_kind {
                let norm = ak.trim().to_ascii_lowercase();
                if matches!(
                    norm.as_str(),
                    "password" | "private_key" | "mfa" | "credential" | "none"
                ) {
                    cur.auth_kind = norm;
                }
            }
            if ssh_patch.clear_password {
                cur.password = None;
            } else if let Some(pw) = ssh_patch.password.filter(|s| !s.is_empty()) {
                cur.password = Some(pw);
            }
            if ssh_patch.clear_private_key {
                cur.private_key = None;
            } else if let Some(pk) = ssh_patch.private_key.filter(|s| !s.trim().is_empty()) {
                cur.private_key = Some(pk);
            }
            if ssh_patch.clear_passphrase {
                cur.passphrase = None;
            } else if let Some(pp) = ssh_patch.passphrase.filter(|s| !s.is_empty()) {
                cur.passphrase = Some(pp);
            }
            if let Some(primary) = ssh_patch.mfa_primary_auth {
                cur.mfa_primary_auth = normalize_mfa_primary(&primary).to_owned();
            }
            if ssh_patch.clear_totp_secret {
                cur.totp_secret = None;
            } else if let Some(totp) = ssh_patch.totp_secret.filter(|s| !s.trim().is_empty()) {
                cur.totp_secret = Some(totp.trim().to_owned());
            }
            if let Some(cid) = ssh_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(dir) = ssh_patch.default_dir {
                cur.default_dir = dir.trim().to_owned();
            }
            if let Some(jump) = ssh_patch.jump_host_asset_id {
                let trimmed = jump.trim();
                cur.jump_host_asset_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            next.ssh = Some(cur);
        }

        if let Some(mysql_patch) = patch.mysql {
            let mut cur = next.mysql.unwrap_or_default();
            if let Some(h) = mysql_patch.host {
                cur.host = h.trim().to_owned();
            }
            if let Some(p) = mysql_patch.port {
                cur.port = p;
            }
            if let Some(u) = mysql_patch.username {
                cur.username = u.trim().to_owned();
            }
            if mysql_patch.clear_password {
                cur.password = None;
            } else if let Some(pw) = mysql_patch.password.filter(|s| !s.is_empty()) {
                cur.password = Some(pw);
            }
            if let Some(cid) = mysql_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(db) = mysql_patch.database {
                cur.database = db.trim().to_owned();
            }
            if let Some(tls) = mysql_patch.tls {
                cur.tls = tls;
            }
            next.mysql = Some(cur);
        }

        if let Some(pg_patch) = patch.postgres {
            let mut cur = next.postgres.unwrap_or_default();
            if let Some(h) = pg_patch.host {
                cur.host = h.trim().to_owned();
            }
            if let Some(p) = pg_patch.port {
                cur.port = p;
            }
            if let Some(u) = pg_patch.username {
                cur.username = u.trim().to_owned();
            }
            if pg_patch.clear_password {
                cur.password = None;
            } else if let Some(pw) = pg_patch.password.filter(|s| !s.is_empty()) {
                cur.password = Some(pw);
            }
            if let Some(cid) = pg_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(db) = pg_patch.database {
                cur.database = db.trim().to_owned();
            }
            if let Some(tls) = pg_patch.tls {
                cur.tls = tls;
            }
            next.postgres = Some(cur);
        }

        if let Some(sq_patch) = patch.sqlite {
            let mut cur = next.sqlite.unwrap_or_default();
            if let Some(p) = sq_patch.path {
                cur.path = p.trim().to_owned();
            }
            if let Some(ssh_id) = sq_patch.ssh_asset_id {
                let trimmed = ssh_id.trim();
                cur.ssh_asset_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(ro) = sq_patch.read_only {
                cur.read_only = ro;
            }
            next.sqlite = Some(cur);
        }

        if let Some(redis_patch) = patch.redis {
            let mut cur = next.redis.unwrap_or_default();
            if let Some(h) = redis_patch.host {
                cur.host = h.trim().to_owned();
            }
            if let Some(p) = redis_patch.port {
                cur.port = p;
            }
            if let Some(u) = redis_patch.username {
                cur.username = u.trim().to_owned();
            }
            if redis_patch.clear_password {
                cur.password = None;
            } else if let Some(pw) = redis_patch.password.filter(|s| !s.is_empty()) {
                cur.password = Some(pw);
            }
            if let Some(cid) = redis_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(db) = redis_patch.database {
                cur.database = db.clamp(0, 1024);
            }
            if let Some(tls) = redis_patch.tls {
                cur.tls = tls;
            }
            if let Some(skip) = redis_patch.tls_skip_verify {
                cur.tls_skip_verify = skip;
            }
            if let Some(sep) = redis_patch.key_separator {
                let trimmed = sep.trim();
                cur.key_separator = if trimmed.is_empty() {
                    ":".to_owned()
                } else {
                    trimmed.chars().take(8).collect()
                };
            }
            if let Some(ro) = redis_patch.read_only {
                cur.read_only = ro;
            }
            if let Some(mc) = redis_patch.mark_color {
                let trimmed = mc.trim();
                cur.mark_color = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            next.redis = Some(cur);
        }

        if let Some(dk_patch) = patch.docker {
            let mut cur = next.docker.unwrap_or_default();
            if let Some(ep) = dk_patch.endpoint {
                cur.endpoint = ep.trim().to_owned();
            }
            if let Some(ssh_id) = dk_patch.ssh_asset_id {
                let trimmed = ssh_id.trim();
                cur.ssh_asset_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            next.docker = Some(cur);
        }

        if let Some(s3_patch) = patch.s3 {
            let mut cur = next.s3.unwrap_or_default();
            if let Some(ep) = s3_patch.endpoint {
                cur.endpoint = ep.trim().to_owned();
            }
            if let Some(region) = s3_patch.region {
                let trimmed = region.trim();
                cur.region = if trimmed.is_empty() {
                    default_s3_region()
                } else {
                    trimmed.to_owned()
                };
            }
            if let Some(bucket) = s3_patch.bucket {
                cur.bucket = bucket.trim().to_owned();
            }
            if let Some(ak) = s3_patch.access_key_id {
                cur.access_key_id = ak.trim().to_owned();
            }
            if s3_patch.clear_secret_access_key {
                cur.secret_access_key = None;
            } else if let Some(sk) = s3_patch.secret_access_key.filter(|s| !s.is_empty()) {
                cur.secret_access_key = Some(sk);
            }
            if s3_patch.clear_session_token {
                cur.session_token = None;
            } else if let Some(st) = s3_patch.session_token.filter(|s| !s.is_empty()) {
                cur.session_token = Some(st);
            }
            if let Some(cid) = s3_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(ps) = s3_patch.path_style {
                cur.path_style = ps;
            }
            if let Some(skip) = s3_patch.tls_skip_verify {
                cur.tls_skip_verify = skip;
            }
            next.s3 = Some(cur);
        }

        if let Some(es_patch) = patch.elasticsearch {
            let mut cur = next.elasticsearch.unwrap_or_default();
            if let Some(ep) = es_patch.endpoint {
                cur.endpoint = ep.trim().to_owned();
            }
            if let Some(at) = es_patch.auth_type {
                let norm = at.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "none" | "basic" | "api_key" | "bearer") {
                    cur.auth_type = norm;
                }
            }
            if let Some(u) = es_patch.username {
                cur.username = u.trim().to_owned();
            }
            if es_patch.clear_password {
                cur.password = None;
            } else if let Some(pw) = es_patch.password.filter(|s| !s.is_empty()) {
                cur.password = Some(pw);
            }
            if es_patch.clear_api_key {
                cur.api_key = None;
            } else if let Some(ak) = es_patch.api_key.filter(|s| !s.trim().is_empty()) {
                cur.api_key = Some(ak.trim().to_owned());
            }
            if es_patch.clear_bearer_token {
                cur.bearer_token = None;
            } else if let Some(bt) = es_patch.bearer_token.filter(|s| !s.trim().is_empty()) {
                cur.bearer_token = Some(bt.trim().to_owned());
            }
            if let Some(cid) = es_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(di) = es_patch.default_index {
                cur.default_index = di.trim().to_owned();
            }
            if let Some(skip) = es_patch.tls_skip_verify {
                cur.tls_skip_verify = skip;
            }
            if let Some(ro) = es_patch.read_only {
                cur.read_only = ro;
            }
            if let Some(mc) = es_patch.mark_color {
                let trimmed = mc.trim();
                cur.mark_color = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(t) = es_patch.timeout_secs {
                cur.timeout_secs = if t == 0 {
                    default_es_timeout_secs()
                } else {
                    t.clamp(1, 300)
                };
            }
            next.elasticsearch = Some(cur);
        }

        if let Some(custom_patch) = patch.custom {
            let mut cur = next.custom.unwrap_or_default();
            if let Some(slug) = custom_patch.type_slug {
                cur.type_slug = slug.trim().to_ascii_lowercase();
            }
            if let Some(url) = custom_patch.base_url {
                cur.base_url = url.trim().to_owned();
            }
            if let Some(cid) = custom_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(fields) = custom_patch.fields {
                cur.fields = fields;
            }
            for clear_k in custom_patch.clear_secret_fields {
                cur.secret_fields.remove(clear_k.trim());
            }
            if let Some(secrets) = custom_patch.secret_fields {
                for (k, v) in secrets {
                    if !v.is_empty() {
                        cur.secret_fields.insert(k.trim().to_owned(), v);
                    }
                }
            }
            next.custom = Some(cur);
        }

        if let Some(chain) = patch.proxy_chain {
            next.proxy_chain = chain;
        }

        if let Some(rdp_patch) = patch.rdp {
            let mut cur = next.rdp.unwrap_or_default();
            if let Some(p) = rdp_patch.port {
                cur.port = p;
            }
            if let Some(u) = rdp_patch.username {
                cur.username = u.trim().to_owned();
            }
            if let Some(d) = rdp_patch.domain {
                cur.domain = d.trim().to_owned();
            }
            if let Some(cid) = rdp_patch.credential_id {
                let trimmed = cid.trim();
                cur.credential_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                };
            }
            if let Some(fs) = rdp_patch.fullscreen {
                cur.fullscreen = fs;
            }
            next.rdp = Some(cur);
        }

        if let Some(mode) = patch.approval_mode {
            next.approval_mode = mode;
        }

        next.model_reviewer = merge_model_reviewer_slot(
            next.model_reviewer,
            patch.model_reviewer,
            patch.clear_model_reviewer_api_key,
            false,
        );

        next
    }

    /// Collects all non-empty secret strings configured on this asset for structure-preserving redaction.
    pub fn collect_known_secrets(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push_opt = |opt: Option<&str>| {
            if let Some(s) = opt.map(str::trim).filter(|s| !s.is_empty()) {
                out.push(s.to_owned());
            }
        };
        if let Some(ssh) = &self.ssh {
            push_opt(ssh.password.as_deref());
            push_opt(ssh.private_key.as_deref());
            push_opt(ssh.passphrase.as_deref());
            push_opt(ssh.totp_secret.as_deref());
        }
        if let Some(m) = &self.mysql {
            push_opt(m.password.as_deref());
        }
        if let Some(p) = &self.postgres {
            push_opt(p.password.as_deref());
        }
        if let Some(r) = &self.redis {
            push_opt(r.password.as_deref());
        }
        if let Some(s3) = &self.s3 {
            push_opt(s3.secret_access_key.as_deref());
            push_opt(s3.session_token.as_deref());
        }
        if let Some(es) = &self.elasticsearch {
            push_opt(es.password.as_deref());
            push_opt(es.api_key.as_deref());
            push_opt(es.bearer_token.as_deref());
        }
        if let Some(c) = &self.custom {
            for v in c.secret_fields.values() {
                push_opt(Some(v.as_str()));
            }
        }
        if let Some(rev) = &self.model_reviewer {
            push_opt(rev.api_key.as_deref());
        }
        for hop in &self.proxy_chain {
            if let ProxyHop::Socks5 { password, .. } = hop {
                push_opt(password.as_deref());
            }
        }
        out
    }

    pub fn to_view(
        &self,
        asset_id: &str,
        fallback_host: Option<&str>,
        fallback_port: Option<u16>,
        has_host_node: bool,
    ) -> AssetOpsConfigView {
        let default_host = fallback_host
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if has_host_node { "127.0.0.1" } else { "" });

        let ssh_cfg = self.ssh.as_ref();
        let ssh_host = ssh_cfg
            .map(|c| c.host.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_host)
            .to_owned();
        let ssh_port = ssh_cfg
            .map(|c| c.port)
            .filter(|&p| p > 0)
            .or_else(|| fallback_port.filter(|&p| p > 0))
            .unwrap_or(22);
        let ssh_username = ssh_cfg
            .map(|c| c.username.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("root")
            .to_owned();
        let ssh_auth_kind = ssh_cfg
            .map(|c| c.auth_kind.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("password")
            .to_owned();
        let has_ssh_pw = ssh_cfg
            .and_then(|c| c.password.as_deref())
            .is_some_and(|s| !s.is_empty());
        let has_ssh_pk = ssh_cfg
            .and_then(|c| c.private_key.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let has_ssh_pp = ssh_cfg
            .and_then(|c| c.passphrase.as_deref())
            .is_some_and(|s| !s.is_empty());
        let has_ssh_totp = ssh_cfg
            .and_then(|c| c.totp_secret.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let ssh_cred_id = ssh_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mfa_primary = ssh_cfg
            .map(|c| normalize_mfa_primary(&c.mfa_primary_auth))
            .unwrap_or("password")
            .to_owned();

        let ssh_configured = ssh_cfg.is_some()
            && match ssh_auth_kind.as_str() {
                "credential" => ssh_cred_id.is_some(),
                "mfa" => true,
                "none" => true,
                "private_key" => has_ssh_pk,
                _ => has_ssh_pw || has_ssh_pk,
            };

        let mysql_cfg = self.mysql.as_ref();
        let mysql_host = mysql_cfg
            .map(|c| c.host.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_host)
            .to_owned();
        let mysql_port = mysql_cfg
            .map(|c| c.port)
            .filter(|&p| p > 0)
            .or_else(|| fallback_port.filter(|&p| p > 0))
            .unwrap_or(3306);
        let mysql_username = mysql_cfg
            .map(|c| c.username.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("root")
            .to_owned();
        let has_mysql_pw = mysql_cfg
            .and_then(|c| c.password.as_deref())
            .is_some_and(|s| !s.is_empty());
        let mysql_cred_id = mysql_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let pg_cfg = self.postgres.as_ref();
        let pg_host = pg_cfg
            .map(|c| c.host.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_host)
            .to_owned();
        let pg_port = pg_cfg
            .map(|c| c.port)
            .filter(|&p| p > 0)
            .or_else(|| fallback_port.filter(|&p| p > 0))
            .unwrap_or(5432);
        let pg_username = pg_cfg
            .map(|c| c.username.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("postgres")
            .to_owned();
        let has_pg_pw = pg_cfg
            .and_then(|c| c.password.as_deref())
            .is_some_and(|s| !s.is_empty());
        let pg_cred_id = pg_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let sq_cfg = self.sqlite.as_ref();
        let sq_path = sq_cfg
            .map(|c| c.path.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                fallback_host
                    .map(str::trim)
                    .filter(|s| s.ends_with(".db") || s.ends_with(".sqlite") || s.ends_with(".sqlite3") || s.starts_with('/'))
            })
            .unwrap_or("")
            .to_owned();
        let sq_ssh_id = sq_cfg
            .and_then(|c| c.ssh_asset_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let redis_cfg = self.redis.as_ref();
        let redis_host = redis_cfg
            .map(|c| c.host.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_host)
            .to_owned();
        let redis_port = redis_cfg
            .map(|c| c.port)
            .filter(|&p| p > 0)
            .or_else(|| fallback_port.filter(|&p| p > 0))
            .unwrap_or(6379);
        let has_redis_pw = redis_cfg
            .and_then(|c| c.password.as_deref())
            .is_some_and(|s| !s.is_empty());
        let redis_cred_id = redis_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let dk_cfg = self.docker.as_ref();
        let dk_endpoint = dk_cfg
            .map(|c| c.endpoint.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if !default_host.is_empty() && fallback_port.is_some_and(|p| p > 0) {
                    format!("tcp://{default_host}:{}", fallback_port.unwrap_or(2375))
                } else {
                    "unix:///var/run/docker.sock".to_owned()
                }
            });
        let dk_ssh_id = dk_cfg
            .and_then(|c| c.ssh_asset_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let s3_cfg = self.s3.as_ref();
        let s3_endpoint = s3_cfg
            .map(|c| c.endpoint.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if let Some(fh) = fallback_host.map(str::trim).filter(|s| !s.is_empty()) {
                    if fh.starts_with("http://") || fh.starts_with("https://") {
                        fh.to_owned()
                    } else if let Some(p) = fallback_port.filter(|&p| p > 0) {
                        if p == 443 {
                            format!("https://{fh}")
                        } else if p == 80 {
                            format!("http://{fh}")
                        } else {
                            format!("https://{fh}:{p}")
                        }
                    } else {
                        format!("https://{fh}")
                    }
                } else {
                    String::new()
                }
            });
        let s3_region = s3_cfg
            .map(|c| c.region.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("us-east-1")
            .to_owned();
        let has_s3_secret = s3_cfg
            .and_then(|c| c.secret_access_key.as_deref())
            .is_some_and(|s| !s.is_empty());
        let has_s3_session = s3_cfg
            .and_then(|c| c.session_token.as_deref())
            .is_some_and(|s| !s.is_empty());
        let s3_cred_id = s3_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let es_cfg = self.elasticsearch.as_ref();
        let es_endpoint = es_cfg
            .map(|c| c.endpoint.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                fallback_host
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|fh| crate::registry::derive_es_endpoint_from_host_port(fh, fallback_port))
                    .unwrap_or_default()
            });
        let es_auth_type = es_cfg
            .map(|c| c.auth_type.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("none")
            .to_owned();
        let has_es_pw = es_cfg
            .and_then(|c| c.password.as_deref())
            .is_some_and(|s| !s.is_empty());
        let has_es_api_key = es_cfg
            .and_then(|c| c.api_key.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let has_es_bearer = es_cfg
            .and_then(|c| c.bearer_token.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let es_cred_id = es_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let rdp_cfg = self.rdp.as_ref();
        let rdp_port = rdp_cfg.map(|c| c.port).filter(|&p| p > 0).unwrap_or(3389);
        let rdp_cred_id = rdp_cfg
            .and_then(|c| c.credential_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        AssetOpsConfigView {
            asset_id: asset_id.to_owned(),
            ssh: SshAssetConfigView {
                host: ssh_host,
                port: ssh_port,
                username: ssh_username,
                auth_kind: ssh_auth_kind,
                has_password: has_ssh_pw,
                has_private_key: has_ssh_pk,
                has_passphrase: has_ssh_pp,
                mfa_primary_auth: mfa_primary,
                has_totp_secret: has_ssh_totp,
                credential_id: ssh_cred_id,
                default_dir: ssh_cfg.map(|c| c.default_dir.clone()).unwrap_or_default(),
                jump_host_asset_id: ssh_cfg.and_then(|c| c.jump_host_asset_id.clone()),
                configured: ssh_configured,
            },
            mysql: MysqlAssetConfigView {
                host: mysql_host,
                port: mysql_port,
                username: mysql_username,
                has_password: has_mysql_pw,
                credential_id: mysql_cred_id,
                database: mysql_cfg.map(|c| c.database.clone()).unwrap_or_default(),
                tls: mysql_cfg.map(|c| c.tls).unwrap_or(false),
                configured: mysql_cfg.is_some(),
            },
            postgres: PostgresAssetConfigView {
                host: pg_host,
                port: pg_port,
                username: pg_username,
                has_password: has_pg_pw,
                credential_id: pg_cred_id,
                database: pg_cfg
                    .map(|c| c.database.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "postgres".to_owned()),
                tls: pg_cfg.map(|c| c.tls).unwrap_or(false),
                configured: pg_cfg.is_some(),
            },
            sqlite: SqliteAssetConfigView {
                path: sq_path.clone(),
                is_remote: sq_ssh_id.is_some(),
                ssh_asset_id: sq_ssh_id,
                read_only: sq_cfg.map(|c| c.read_only).unwrap_or(false),
                configured: !sq_path.is_empty(),
            },
            redis: RedisAssetConfigView {
                host: redis_host,
                port: redis_port,
                username: redis_cfg.map(|c| c.username.clone()).unwrap_or_default(),
                has_password: has_redis_pw,
                credential_id: redis_cred_id,
                database: redis_cfg.map(|c| c.database).unwrap_or(0),
                tls: redis_cfg.map(|c| c.tls).unwrap_or(false),
                tls_skip_verify: redis_cfg.map(|c| c.tls_skip_verify).unwrap_or(false),
                key_separator: redis_cfg
                    .map(|c| c.key_separator.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(":")
                    .to_owned(),
                read_only: redis_cfg.map(|c| c.read_only).unwrap_or(false),
                mark_color: redis_cfg
                    .and_then(|c| c.mark_color.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                configured: redis_cfg.is_some(),
            },
            docker: DockerAssetConfigView {
                endpoint: dk_endpoint,
                ssh_asset_id: dk_ssh_id,
                configured: dk_cfg.is_some(),
            },
            s3: S3AssetConfigView {
                endpoint: s3_endpoint,
                region: s3_region,
                bucket: s3_cfg.map(|c| c.bucket.clone()).unwrap_or_default(),
                access_key_id: s3_cfg.map(|c| c.access_key_id.clone()).unwrap_or_default(),
                has_secret_access_key: has_s3_secret,
                has_session_token: has_s3_session,
                credential_id: s3_cred_id,
                path_style: s3_cfg.map(|c| c.path_style).unwrap_or(true),
                tls_skip_verify: s3_cfg.map(|c| c.tls_skip_verify).unwrap_or(false),
                configured: s3_cfg.is_some(),
            },
            elasticsearch: ElasticsearchAssetConfigView {
                endpoint: es_endpoint,
                auth_type: es_auth_type,
                username: es_cfg.map(|c| c.username.clone()).unwrap_or_default(),
                has_password: has_es_pw,
                has_api_key: has_es_api_key,
                has_bearer_token: has_es_bearer,
                credential_id: es_cred_id,
                default_index: es_cfg.map(|c| c.default_index.clone()).unwrap_or_default(),
                tls_skip_verify: es_cfg.map(|c| c.tls_skip_verify).unwrap_or(false),
                read_only: es_cfg.map(|c| c.read_only).unwrap_or(false),
                mark_color: es_cfg
                    .and_then(|c| c.mark_color.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                timeout_secs: es_cfg
                    .map(|c| c.timeout_secs)
                    .filter(|&t| t > 0)
                    .unwrap_or_else(default_es_timeout_secs),
                configured: es_cfg.is_some(),
            },
            custom: {
                let c_cfg = self.custom.as_ref();
                let secret_keys: Vec<String> = c_cfg
                    .map(|c| c.secret_fields.keys().cloned().collect())
                    .unwrap_or_default();
                CustomAssetConfigView {
                    type_slug: c_cfg.map(|c| c.type_slug.clone()).unwrap_or_default(),
                    base_url: c_cfg.map(|c| c.base_url.clone()).unwrap_or_default(),
                    credential_id: c_cfg.and_then(|c| c.credential_id.clone()),
                    fields: c_cfg.map(|c| c.fields.clone()).unwrap_or_default(),
                    configured_secret_keys: secret_keys,
                    configured: c_cfg.is_some(),
                }
            },
            rdp: RdpAssetConfigView {
                port: rdp_port,
                username: rdp_cfg.map(|c| c.username.clone()).unwrap_or_default(),
                domain: rdp_cfg.map(|c| c.domain.clone()).unwrap_or_default(),
                credential_id: rdp_cred_id,
                fullscreen: rdp_cfg.map(|c| c.fullscreen).unwrap_or(false),
                configured: rdp_cfg.is_some(),
            },
            proxy_chain: self.proxy_chain.iter().map(ProxyHop::to_view).collect(),
            approval_mode: self.approval_mode,
            model_reviewer: self.model_reviewer.as_ref().map(ModelReviewerConfig::to_view),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_scopes_default_and_normalize() {
        assert_eq!(
            normalize_credential_scopes(&["RDP".into(), "mysql".into(), "rdp".into(), "bogus".into()], "password"),
            vec!["rdp".to_string(), "mysql".to_string()]
        );
        assert_eq!(
            normalize_credential_scopes(&[], "password"),
            vec![
                "ssh".to_string(),
                "mysql".to_string(),
                "postgres".to_string(),
                "redis".to_string(),
                "rdp".to_string(),
                "s3".to_string(),
                "elasticsearch".to_string(),
            ]
        );
        assert_eq!(
            normalize_credential_scopes(&["S3".into(), "es".into(), "ssh".into()], "password"),
            vec!["s3".to_string(), "elasticsearch".to_string(), "ssh".to_string()]
        );
        assert_eq!(
            normalize_credential_scopes(&[], "private_key"),
            vec!["ssh".to_string()]
        );

        // Legacy secret JSON without domain/scopes still deserializes cleanly
        let legacy: OpsCredentialSecret =
            serde_json::from_str(r#"{"password":"secret"}"#).expect("legacy secret parses");
        assert!(legacy.domain.is_none());
        assert!(legacy.scopes.is_empty());

        let stored = StoredOpsCredential {
            id: "cred_1".into(),
            name: "Legacy Password".into(),
            auth_kind: "password".into(),
            username: "admin".into(),
            secret: legacy,
            note: String::new(),
            created_at: 1,
            updated_at: 1,
        };
        let view = stored.to_view();
        assert_eq!(
            view.scopes,
            vec!["ssh", "mysql", "postgres", "redis", "rdp", "s3", "elasticsearch"]
        );
        assert!(view.has_password);
        assert!(view.domain.is_empty());
    }

    #[test]
    fn s3_config_patch_secret_redaction_and_clearing() {
        let base = AssetOpsConfig::default();
        let patched = base.merge_patch(UpdateOpsConfigInput {
            s3: Some(S3ConfigPatch {
                endpoint: Some("http://127.0.0.1:9000".into()),
                region: Some("ap-east-1".into()),
                bucket: Some("backups".into()),
                access_key_id: Some("AKIAEXAMPLE".into()),
                secret_access_key: Some("super-secret-key-999".into()),
                session_token: Some("sts-token-888".into()),
                credential_id: Some("cred_s3_1".into()),
                path_style: Some(true),
                tls_skip_verify: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        });
        let view = patched.to_view("ast_s3", None, None, false);
        assert!(view.s3.configured);
        assert_eq!(view.s3.endpoint, "http://127.0.0.1:9000");
        assert_eq!(view.s3.region, "ap-east-1");
        assert_eq!(view.s3.bucket, "backups");
        assert_eq!(view.s3.access_key_id, "AKIAEXAMPLE");
        assert!(view.s3.has_secret_access_key);
        assert!(view.s3.has_session_token);
        assert_eq!(view.s3.credential_id.as_deref(), Some("cred_s3_1"));
        assert!(view.s3.path_style);
        assert!(view.s3.tls_skip_verify);
        let view_json = serde_json::to_string(&view).unwrap();
        assert!(!view_json.contains("super-secret-key-999"));
        assert!(!view_json.contains("sts-token-888"));

        let cleared = patched.merge_patch(UpdateOpsConfigInput {
            s3: Some(S3ConfigPatch {
                clear_secret_access_key: true,
                clear_session_token: true,
                credential_id: Some("".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let view2 = cleared.to_view("ast_s3", None, None, false);
        assert!(!view2.s3.has_secret_access_key);
        assert!(!view2.s3.has_session_token);
        assert!(view2.s3.credential_id.is_none());
    }

    #[test]
    fn elasticsearch_config_patch_secret_redaction_and_clearing() {
        let base = AssetOpsConfig::default();
        let patched = base.merge_patch(UpdateOpsConfigInput {
            elasticsearch: Some(ElasticsearchConfigPatch {
                endpoint: Some("https://127.0.0.1:9200".into()),
                auth_type: Some("basic".into()),
                username: Some("elastic".into()),
                password: Some("es-secret-pass-999".into()),
                api_key: Some("id123:key456".into()),
                bearer_token: Some("bearer-tok-777".into()),
                credential_id: Some("cred_es_1".into()),
                default_index: Some("logs-*".into()),
                tls_skip_verify: Some(true),
                read_only: Some(true),
                mark_color: Some("#10b981".into()),
                timeout_secs: Some(45),
                ..Default::default()
            }),
            ..Default::default()
        });
        let view = patched.to_view("ast_es", None, None, false);
        assert!(view.elasticsearch.configured);
        assert_eq!(view.elasticsearch.endpoint, "https://127.0.0.1:9200");
        assert_eq!(view.elasticsearch.auth_type, "basic");
        assert_eq!(view.elasticsearch.username, "elastic");
        assert!(view.elasticsearch.has_password);
        assert!(view.elasticsearch.has_api_key);
        assert!(view.elasticsearch.has_bearer_token);
        assert_eq!(view.elasticsearch.credential_id.as_deref(), Some("cred_es_1"));
        assert_eq!(view.elasticsearch.default_index, "logs-*");
        assert!(view.elasticsearch.tls_skip_verify);
        assert!(view.elasticsearch.read_only);
        assert_eq!(view.elasticsearch.mark_color.as_deref(), Some("#10b981"));
        assert_eq!(view.elasticsearch.timeout_secs, 45);
        let view_json = serde_json::to_string(&view).unwrap();
        assert!(!view_json.contains("es-secret-pass-999"));
        assert!(!view_json.contains("id123:key456"));
        assert!(!view_json.contains("bearer-tok-777"));

        let secrets = patched.collect_known_secrets();
        assert!(secrets.contains(&"es-secret-pass-999".to_owned()));
        assert!(secrets.contains(&"id123:key456".to_owned()));
        assert!(secrets.contains(&"bearer-tok-777".to_owned()));

        let cleared = patched.merge_patch(UpdateOpsConfigInput {
            elasticsearch: Some(ElasticsearchConfigPatch {
                clear_password: true,
                clear_api_key: true,
                clear_bearer_token: true,
                credential_id: Some("".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let view2 = cleared.to_view("ast_es", None, None, false);
        assert!(!view2.elasticsearch.has_password);
        assert!(!view2.elasticsearch.has_api_key);
        assert!(!view2.elasticsearch.has_bearer_token);
        assert!(view2.elasticsearch.credential_id.is_none());
    }

    #[test]
    fn mysql_and_rdp_credential_binding_and_clearing() {
        let base = AssetOpsConfig::default();
        let patched = base.merge_patch(UpdateOpsConfigInput {
            mysql: Some(MysqlConfigPatch {
                host: Some("10.0.0.5".into()),
                port: Some(3307),
                username: Some("dbuser".into()),
                credential_id: Some("cred_mysql_1".into()),
                database: Some("app".into()),
                tls: Some(true),
                ..Default::default()
            }),
            rdp: Some(RdpConfigPatch {
                port: Some(3390),
                username: Some("winadmin".into()),
                domain: Some("CORP".into()),
                credential_id: Some("cred_rdp_1".into()),
                fullscreen: Some(true),
            }),
            ..Default::default()
        });

        let view = patched.to_view("asset_1", None, None, false);
        assert_eq!(view.mysql.credential_id.as_deref(), Some("cred_mysql_1"));
        assert_eq!(view.mysql.port, 3307);
        assert_eq!(view.rdp.credential_id.as_deref(), Some("cred_rdp_1"));
        assert_eq!(view.rdp.domain, "CORP");
        assert_eq!(view.rdp.port, 3390);
        assert!(view.rdp.fullscreen);

        // Clearing credential_id via empty string unbinds cleanly
        let cleared = patched.merge_patch(UpdateOpsConfigInput {
            mysql: Some(MysqlConfigPatch {
                credential_id: Some("".into()),
                ..Default::default()
            }),
            rdp: Some(RdpConfigPatch {
                credential_id: Some("".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let view2 = cleared.to_view("asset_1", None, None, false);
        assert!(view2.mysql.credential_id.is_none());
        assert!(view2.rdp.credential_id.is_none());
    }

    #[test]
    fn approval_mode_and_model_reviewer_secret_redaction() {
        let base = AssetOpsConfig::default();
        assert_eq!(base.approval_mode, ApprovalMode::Default);
        assert!(base.model_reviewer.is_none());

        let patched = base.merge_patch(UpdateOpsConfigInput {
            approval_mode: Some(ApprovalMode::Assisted),
            model_reviewer: Some(ModelReviewerConfigPatch {
                endpoint: Some("https://api.example.com/v1/chat/completions".into()),
                model: Some("gpt-4o-mini".into()),
                api_key: Some("sk-secret-reviewer-key-999".into()),
                timeout_secs: Some(25),
                ..Default::default()
            }),
            ..Default::default()
        });

        let view = patched.to_view("ast_1", None, None, false);
        assert_eq!(view.approval_mode, ApprovalMode::Assisted);
        let rev = view.model_reviewer.as_ref().expect("model_reviewer view");
        assert_eq!(rev.endpoint, "https://api.example.com/v1/chat/completions");
        assert_eq!(rev.model, "gpt-4o-mini");
        assert!(rev.has_api_key);
        assert_eq!(rev.timeout_secs, 25);
        assert!(rev.configured);
        let json_str = serde_json::to_string(&view).unwrap();
        assert!(!json_str.contains("sk-secret-reviewer-key-999"));

        // Clear API key via top-level flag
        let cleared = patched.merge_patch(UpdateOpsConfigInput {
            approval_mode: Some(ApprovalMode::Autopilot),
            clear_model_reviewer_api_key: true,
            ..Default::default()
        });
        let view2 = cleared.to_view("ast_1", None, None, false);
        assert_eq!(view2.approval_mode, ApprovalMode::Autopilot);
        assert!(!view2.model_reviewer.unwrap().has_api_key);
    }

    #[test]
    fn account_ops_settings_default_model_reviewer_redaction_and_merge() {
        let base = AccountOpsSettings::default();
        assert_eq!(base.ssh_skill_review_mode, SshSkillReviewMode::Risk);
        assert!(base.default_model_reviewer.is_none());

        let with_reviewer = base.apply_patch(AccountOpsSettingsPatch {
            ssh_skill_review_mode: Some(SshSkillReviewMode::All),
            default_model_reviewer: Some(ModelReviewerConfigPatch {
                endpoint: Some(" https://api.openai.com/v1/chat/completions ".into()),
                model: Some(" gpt-4o-mini ".into()),
                api_key: Some("sk-global-reviewer-secret".into()),
                timeout_secs: Some(30),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(with_reviewer.ssh_skill_review_mode, SshSkillReviewMode::All);
        let rev = with_reviewer
            .default_model_reviewer
            .as_ref()
            .expect("default_model_reviewer set");
        assert_eq!(rev.endpoint, "https://api.openai.com/v1/chat/completions");
        assert_eq!(rev.model, "gpt-4o-mini");
        assert_eq!(rev.api_key.as_deref(), Some("sk-global-reviewer-secret"));
        assert_eq!(rev.timeout_secs, 30);

        let view = rev.to_view();
        assert!(view.has_api_key);
        assert!(view.configured);
        assert!(!serde_json::to_string(&view).unwrap().contains("sk-global-reviewer-secret"));

        // Updating model without re-sending api_key preserves stored secret
        let updated = with_reviewer.apply_patch(AccountOpsSettingsPatch {
            default_model_reviewer: Some(ModelReviewerConfigPatch {
                model: Some("deepseek-chat".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let rev2 = updated.default_model_reviewer.as_ref().unwrap();
        assert_eq!(rev2.model, "deepseek-chat");
        assert_eq!(rev2.api_key.as_deref(), Some("sk-global-reviewer-secret"));

        // Clearing endpoint/model + key collapses global default back to None
        let cleared = updated.apply_patch(AccountOpsSettingsPatch {
            default_model_reviewer: Some(ModelReviewerConfigPatch {
                endpoint: Some(String::new()),
                model: Some(String::new()),
                clear_api_key: true,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(cleared.default_model_reviewer.is_none());
    }
}

fn merge_model_reviewer_slot(
    existing: Option<ModelReviewerConfig>,
    rev_patch: Option<ModelReviewerConfigPatch>,
    clear_top_key: bool,
    drop_when_empty: bool,
) -> Option<ModelReviewerConfig> {
    let mut out = if let Some(patch) = rev_patch {
        let mut cur = existing.unwrap_or_default();
        if let Some(ep) = patch.endpoint {
            cur.endpoint = ep.trim().to_owned();
        }
        if let Some(m) = patch.model {
            cur.model = m.trim().to_owned();
        }
        if patch.clear_api_key || clear_top_key {
            cur.api_key = None;
        } else if let Some(k) = patch.api_key.filter(|s| !s.trim().is_empty()) {
            cur.api_key = Some(k.trim().to_owned());
        }
        if let Some(t) = patch.timeout_secs {
            cur.timeout_secs = if t == 0 {
                default_model_reviewer_timeout_secs()
            } else {
                t.clamp(1, 120)
            };
        }
        Some(cur)
    } else if clear_top_key {
        existing.map(|mut cur| {
            cur.api_key = None;
            cur
        })
    } else {
        existing
    };

    if drop_when_empty
        && let Some(ref cur) = out
        && cur.endpoint.trim().is_empty()
        && cur.model.trim().is_empty()
        && cur.api_key.is_none()
    {
        out = None;
    }
    out
}
