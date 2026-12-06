//! Personal control-plane storage, asset catalog, interconnect authorization engine,
//! Axum HTTP/WS signaling hub, and Ed25519 ticket minting for Astmora Link.

pub mod cluster;
pub mod engine;
pub mod error;
#[cfg(feature = "gateway")]
pub mod gateway_bridge;
pub mod http;
#[cfg(feature = "ops")]
pub mod ops_bridge;
pub mod store;

#[cfg(feature = "gateway")]
pub use astmora_gateway::GatewayListenerConfig;
pub use cluster::{ClusterConfig, ClusterPeerView, ClusterRole};
pub use engine::{ControlEngine, IssuedGrant};
pub use error::ServerError;
pub use http::{ControlHub, RunningServer, WS_AUTH_SIGN_DOMAIN, build_router, ws_auth_challenge};
pub use store::{
    AccessKeyRecord, AccountRecord, AssetRecord, AuditLogRecord, ControlStore, GroupRecord,
    NodeRecord,
};
