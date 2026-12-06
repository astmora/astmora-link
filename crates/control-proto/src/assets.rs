//! Unified personal asset catalog & declarative Action RPC schema for controlling anything.

use astmora_identity::{Capability, CapabilitySet, NodeCode, NodeId, PortProtocol};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
    Macos,
    Android,
    Harmonyos,
    Openwrt,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Android => "android",
            Self::Harmonyos => "harmonyos",
            Self::Openwrt => "openwrt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "windows" => Some(Self::Windows),
            "linux" => Some(Self::Linux),
            "macos" => Some(Self::Macos),
            "android" => Some(Self::Android),
            "harmonyos" | "ohos" => Some(Self::Harmonyos),
            "openwrt" => Some(Self::Openwrt),
            _ => None,
        }
    }
}

/// Unified personal asset categories spanning terminal devices, compute nodes,
/// proxied data/web services, and IoT/custom plugin hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    Phone,
    Tablet,
    Desktop,
    Server,
    Nas,
    Router,
    Edge,
    Mysql,
    Postgres,
    Sqlite,
    Redis,
    Docker,
    S3,
    Elasticsearch,
    Ssh,
    Http,
    Tcp,
    Iot,
    Custom,
}

impl AssetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Desktop => "desktop",
            Self::Server => "server",
            Self::Nas => "nas",
            Self::Router => "router",
            Self::Edge => "edge",
            Self::Mysql => "mysql",
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
            Self::Redis => "redis",
            Self::Docker => "docker",
            Self::S3 => "s3",
            Self::Elasticsearch => "elasticsearch",
            Self::Ssh => "ssh",
            Self::Http => "http",
            Self::Tcp => "tcp",
            Self::Iot => "iot",
            Self::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "phone" => Some(Self::Phone),
            "tablet" => Some(Self::Tablet),
            "desktop" => Some(Self::Desktop),
            "server" => Some(Self::Server),
            "nas" => Some(Self::Nas),
            "router" => Some(Self::Router),
            "edge" => Some(Self::Edge),
            "mysql" => Some(Self::Mysql),
            "postgres" | "pg" | "postgresql" => Some(Self::Postgres),
            "sqlite" | "sqlite3" => Some(Self::Sqlite),
            "redis" => Some(Self::Redis),
            "docker" => Some(Self::Docker),
            "s3" | "oss" | "cos" | "minio" | "r2" => Some(Self::S3),
            "elasticsearch" | "es" | "opensearch" => Some(Self::Elasticsearch),
            "ssh" | "host" => Some(Self::Ssh),
            "http" => Some(Self::Http),
            "tcp" => Some(Self::Tcp),
            "iot" => Some(Self::Iot),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn is_service_kind(self) -> bool {
        matches!(
            self,
            Self::Mysql
                | Self::Postgres
                | Self::Sqlite
                | Self::Redis
                | Self::Docker
                | Self::S3
                | Self::Elasticsearch
                | Self::Ssh
                | Self::Http
                | Self::Tcp
        )
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Mysql => Some(3306),
            Self::Postgres => Some(5432),
            Self::Redis => Some(6379),
            Self::S3 => Some(443),
            Self::Elasticsearch => Some(9200),
            Self::Ssh => Some(22),
            Self::Http => Some(80),
            _ => None,
        }
    }
}

/// Declarative action descriptor published by a node or attached IoT/service plugin so
/// humans (`moralink`) and AI agents (MCP/Skills) can discover and safely invoke capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSpec {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub params_schema: serde_json::Value,
    #[serde(default)]
    pub dangerous: bool,
    pub required_cap: Capability,
}

/// Unified RPC invocation sent over `PeerLink Ch2 (rpc)` to any personal asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionInvokeRequest {
    pub request_id: String,
    pub asset_id: String,
    pub action: String,
    #[serde(default)]
    pub params: serde_json::Value,
    /// Optional isolated virtual display ID for mobile non-intrusive AI automation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_display: Option<i32>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_timeout_ms() -> u64 {
    20_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionInvokeResponse {
    pub request_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: u64,
}

/// Asset catalog entry returned to controllers (Console / Web / `moralink` / AI MCP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSummary {
    pub id: String,
    pub kind: AssetKind,
    pub name: String,
    pub alias: String,
    /// Present for registered terminal nodes (`is_primary_node == true`) or unregistered assets
    /// routed via an intranet `Connector` node; `None` when directly reachable via the Server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_node_code: Option<NodeCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_platform: Option<Platform>,
    pub is_primary_node: bool,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_port: Option<u16>,
    pub target_proto: PortProtocol,
    #[serde(default)]
    pub actions: Vec<ActionSpec>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    /// Whether this primary terminal node is currently advertising itself as an internet exit node.
    #[serde(default)]
    pub advertise_exit: bool,
    /// IPv4 subnets (e.g. `192.168.31.0/24`) this primary node advertises for SD-WAN site-to-site routing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advertise_routes: Vec<String>,
    /// Live ACP agents discovered on this online primary terminal node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acp_agents: Vec<serde_json::Value>,
    #[serde(default)]
    pub effective_caps: CapabilitySet,
}
