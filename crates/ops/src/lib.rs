//! Integrated SSH/SFTP/PTY, SQL (MySQL/PostgreSQL/SQLite), Redis, and Docker operations
//! drivers and Axum routes for Astmora Link.
//!
//! Kept isolated in a dedicated workspace crate so headless/mobile builds stay lightweight,
//! while `astmora-server` mounts `/api/v1/ops/*` and `/ws/v1/ops/*` directly on top of the
//! unified Link asset catalog and `PeerLink` encrypted tunnels.

pub mod approval;
pub mod authtmpl;
pub mod backend;
pub mod config;
pub mod docker;
pub mod driver;
pub mod driver_routes;
pub mod elasticsearch;
pub mod error;
pub mod generic;
pub mod mysql;
pub mod policy;
pub mod postgres;
pub mod proxy_chain;
pub mod redis;
pub mod registry;
pub mod routes;
pub mod s3;
pub mod sqlite;
pub mod ssh;
pub mod ssh_ops;
pub mod totp;
pub mod unified;

pub use approval::{
    ApprovalCoordinator, ApprovalEvent, ApprovalRequest, ApprovalResolution, ApprovalWaitOutcome,
    CommandAdvisory, ModelGateResult, PendingApproval, ReviewOutcome, SessionGrant,
    analyze_command_advisory,
};
pub use backend::{
    CreateOpsPolicyRuleInput, DialEndpoint, OpsBackend, OpsFuture, ResolvedOpsAsset,
};
pub use config::{
    AccountOpsSettings, AccountOpsSettingsPatch, ApprovalMode, AssetOpsConfig, AssetOpsConfigView,
    CustomAssetConfig, CustomAssetConfigView, CustomConfigPatch, CustomHttpInjectionSpec,
    CustomTypeFieldSpec, DockerAssetConfig, DockerAssetConfigView, DockerConfigPatch,
    ElasticsearchAssetConfig, ElasticsearchAssetConfigView, ElasticsearchConfigPatch,
    ModelReviewerConfig, ModelReviewerConfigPatch, ModelReviewerConfigView, MysqlAssetConfig,
    MysqlAssetConfigView, MysqlConfigPatch, OpsCredentialSecret, OpsCredentialView,
    PostgresAssetConfig, PostgresAssetConfigView, PostgresConfigPatch, ProxyHop, ProxyHopView,
    RdpAssetConfig, RdpAssetConfigView, RdpConfigPatch, RedisAssetConfig, RedisAssetConfigView,
    RedisConfigPatch, S3AssetConfig, S3AssetConfigView, S3ConfigPatch, SaveCustomTypeInput,
    SaveOpsCredentialInput, SaveOpsSnippetInput, SqliteAssetConfig, SqliteAssetConfigView,
    SqliteConfigPatch, SshAssetConfig, SshAssetConfigView, SshConfigPatch, SshSkillReviewMode,
    StoredCustomType, StoredOpsCredential, StoredOpsSnippet, UpdateOpsConfigInput,
    normalize_credential_scopes,
};
pub use driver::{
    DbDriverId, DriverCapabilities, DriverCategory, DriverDescriptor, DriverFieldDescriptor,
    SqlDbDriver, SqlQueryResult, SqlRowCommitInput, SqlSchemaOverview, SqlTableDdl,
    list_driver_descriptors,
};
pub use error::{OpsError, OpsResult};
pub use policy::{
    OpsPolicyRule, PolicyDecision, PolicyEffect, PolicyEvalOptions, PolicyScopeKind,
    ShadowedRuleNotice,
};
pub use registry::{DriverTestResult, OpsDriverRegistry, SshTunnelSummary};
pub use routes::{OpsState, build_local_data_ops_router, build_ops_router};
