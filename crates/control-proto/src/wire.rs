//! Star control-plane WebSocket signaling messages (`O(N)` standby heartbeats,
//! 1-RTT connect grants, punch hints, and <1s revocation pushes).

use crate::assets::{ActionInvokeResponse, ActionSpec, AssetSummary};
use astmora_identity::{
    CapabilitySet, Ed25519PublicKey, NodeId, RevokeTarget, SignedRelayTicket, SignedTicket,
    TargetRule, X25519PublicKey,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

pub const WS_AUTH_SIGN_DOMAIN: &[u8] = b"astmora-link/ws-auth/v1\0";

pub fn ws_auth_challenge(node_id: &NodeId, timestamp: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(node_id.as_bytes());
    out.extend_from_slice(&timestamp.to_be_bytes());
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    Lan,
    PublicIpv4,
    PublicIpv6,
    Mapped,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EndpointCandidate {
    pub addr: SocketAddr,
    pub kind: EndpointKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyCode {
    Unauthorized,
    InvalidAccessKey,
    AccountDisabled,
    NodeDisabled,
    AssetDisabled,
    AssetNotFound,
    NodeNotFound,
    ScopeRestricted,
    NoMatchingRule,
    ExplicitDeny,
    TargetNotAllowed,
    EmptyCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokePush {
    pub target: RevokeTarget,
    pub reason: String,
    pub ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientToServer {
    /// Authenticate a node or CLI controller using node signature + optional personal access key.
    Authenticate {
        node_id: NodeId,
        ed25519_pub: Ed25519PublicKey,
        x25519_pub: X25519PublicKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access_key: Option<String>,
        timestamp: i64,
        signature_b64: String,
    },
    /// Lightweight `O(N)` standby heartbeat (25-30s interval).
    Heartbeat {
        endpoints: Vec<EndpointCandidate>,
        #[serde(default)]
        actions: Vec<ActionSpec>,
        #[serde(default)]
        active_sessions: u32,
        /// Optional exit-node advertisement flag (`Some(true)` = willing to route peer internet traffic).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        advertise_exit: Option<bool>,
        /// Optional advertised LAN IPv4 subnets (e.g. `["192.168.31.0/24"]`) for SD-WAN subnet routing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        advertise_routes: Option<Vec<String>>,
        /// Live ACP agents discovered on this node (`Vec<AcpAgentInfo>` JSON objects).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        acp_agents: Vec<serde_json::Value>,
    },
    /// Human or AI controller requesting on-demand connection to a personal asset.
    ConnectAssetRequest {
        request_id: String,
        session_id: u64,
        asset_id: String,
        requested_caps: CapabilitySet,
        #[serde(default)]
        requested_targets: Vec<TargetRule>,
    },
    /// Node requesting on-demand interconnection to another node or attached service asset.
    ConnectNodeRequest {
        request_id: String,
        session_id: u64,
        dst_node_id: NodeId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_asset_id: Option<String>,
        requested_caps: CapabilitySet,
        #[serde(default)]
        requested_targets: Vec<TargetRule>,
    },
    /// Renew 5-minute stateless relay ticket for an active relayed session.
    RenewRelayTicket {
        request_id: String,
        session_id: u64,
        dst_node_id: NodeId,
    },
    /// Result of a Web-console action executed on this node. Params are never audited.
    ConsoleInvokeResult {
        request_id: String,
        response: ActionInvokeResponse,
    },
    /// Push updated local ACP agent inventory to the control server (e.g. after rescan/probe).
    AcpCatalogUpdate {
        #[serde(default)]
        acp_agents: Vec<serde_json::Value>,
    },
    /// Response to `ServerToClient::AcpProbe`.
    AcpProbeResult {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        acp_agents: Vec<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Real-time streaming event emitted by an active remote ACP turn on this node.
    AcpEvent {
        turn_id: String,
        event: serde_json::Value,
    },
    /// Terminal completion frame for an active remote ACP turn on this node.
    AcpTurnDone {
        turn_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        acp_agents: Vec<serde_json::Value>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToClient {
    Authenticated {
        domain_id: String,
        server_root_pubkey: Ed25519PublicKey,
        virtual_ip: Option<String>,
        /// Active IPv4 overlay mesh CIDR managed by this Control Plane (e.g. `10.123.45.0/24`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overlay_cidr: Option<String>,
        #[serde(default)]
        relay_addrs: Vec<SocketAddr>,
        /// Ordered list of all Server HTTP URLs in the cluster (primary first) so nodes & clients
        /// automatically discover and fail over when the primary Server goes down.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        server_urls: Vec<String>,
    },
    AssetCatalogSnapshot {
        assets: Vec<AssetSummary>,
    },
    ConnectGrant {
        request_id: String,
        session_id: u64,
        dst_node_id: NodeId,
        dst_ed25519_pub: Ed25519PublicKey,
        dst_x25519_pub: X25519PublicKey,
        dst_endpoints: Vec<EndpointCandidate>,
        relay_addrs: Vec<SocketAddr>,
        ticket: SignedTicket,
        relay_ticket: SignedRelayTicket,
    },
    ConnectDeny {
        request_id: String,
        code: DenyCode,
        reason: String,
    },
    IncomingHint {
        session_id: u64,
        src_node_id: NodeId,
        src_ed25519_pub: Ed25519PublicKey,
        src_x25519_pub: X25519PublicKey,
        src_endpoints: Vec<EndpointCandidate>,
        relay_addrs: Vec<SocketAddr>,
        relay_ticket: SignedRelayTicket,
    },
    RenewRelayTicketResponse {
        request_id: String,
        relay_ticket: SignedRelayTicket,
    },
    /// Owner's Web console asked this node to run one Action. The node applies its local lock.
    ConsoleInvoke {
        request_id: String,
        asset_id: String,
        action: String,
        #[serde(default)]
        params: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        virtual_display: Option<i32>,
        #[serde(default = "default_console_timeout_ms")]
        timeout_ms: u64,
        granted_caps: CapabilitySet,
        #[serde(default)]
        ai: bool,
    },
    /// Ask this node to rescan local ACP agents or probe a specific agent's modes & models.
    AcpProbe {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        acp_agent: Option<String>,
        #[serde(default)]
        refresh: bool,
        granted_caps: CapabilitySet,
        #[serde(default)]
        ai: bool,
    },
    /// Start a streaming remote ACP turn on this node.
    AcpTurnStart {
        turn_id: String,
        request: serde_json::Value,
        granted_caps: CapabilitySet,
        #[serde(default)]
        ai: bool,
    },
    /// Cancel an active remote ACP turn on this node.
    AcpTurnCancel {
        turn_id: String,
    },
    /// Close pooled ACP subprocess(es) for `(agent_id, window_id)` on this node.
    AcpSessionClose {
        agent_id: String,
        window_id: String,
    },
    Revoke(RevokePush),
}

fn default_console_timeout_ms() -> u64 {
    20_000
}
