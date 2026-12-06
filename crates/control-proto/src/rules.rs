//! Groups and explicit one-way / bidirectional node interconnection rules.

use astmora_identity::{CapabilitySet, NodeId, TargetRule};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupTopology {
    /// Classification/tag group only; nodes inside do not automatically interconnect.
    Isolated,
    /// Interconnect / TUN group; member nodes may connect directly on-demand within group caps.
    Mesh,
}

impl GroupTopology {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Mesh => "mesh",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "isolated" => Some(Self::Isolated),
            "mesh" => Some(Self::Mesh),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkDirection {
    OneWay,
    Bidirectional,
}

impl LinkDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OneWay => "one_way",
            Self::Bidirectional => "bidirectional",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "one_way" => Some(Self::OneWay),
            "bidirectional" => Some(Self::Bidirectional),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleEffect {
    Allow,
    Deny,
}

impl RuleEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "lowercase")]
pub enum LinkPrincipal {
    Node(NodeId),
    Group(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "lowercase")]
pub enum LinkDestination {
    Node(NodeId),
    Asset(String),
    Group(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRule {
    pub id: String,
    pub priority: i32,
    pub src: LinkPrincipal,
    pub dst: LinkDestination,
    pub direction: LinkDirection,
    pub caps: CapabilitySet,
    #[serde(default)]
    pub targets: Vec<TargetRule>,
    pub effect: RuleEffect,
    pub enabled: bool,
}
