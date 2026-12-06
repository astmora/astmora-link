//! Simplified personal authentication & node onboarding contracts.

use crate::assets::{ActionSpec, AssetKind, Platform};
use astmora_identity::{Ed25519PublicKey, NodeCode, NodeId, X25519PublicKey};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessKeyKind {
    /// Personal access key used by the owner's apps, `moralink`, and AI agents.
    Login,
    /// Headless / new-node onboarding key (`astmora-node join <key>`).
    Join,
    /// Optional time-limited single-asset sharing key.
    Share,
}

impl AccessKeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Join => "join",
            Self::Share => "share",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "login" => Some(Self::Login),
            "join" => Some(Self::Join),
            "share" => Some(Self::Share),
            _ => None,
        }
    }
}

/// Method 1: login with personal account username/password to obtain a personal access key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginResponse {
    pub account_id: String,
    pub username: String,
    pub key_id: String,
    pub access_key: String,
    pub domain_id: String,
    pub server_root_pubkey: Ed25519PublicKey,
}

/// Unattended node onboarding request (`astmora-node join <join_key>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinNodeRequest {
    pub join_key: String,
    pub ed25519_pub: Ed25519PublicKey,
    pub x25519_pub: X25519PublicKey,
    pub name: String,
    pub platform: Platform,
    pub asset_kind: AssetKind,
    #[serde(default)]
    pub actions: Vec<ActionSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinNodeResponse {
    pub node_id: NodeId,
    pub node_code: NodeCode,
    pub primary_asset_id: String,
    pub virtual_ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_cidr: Option<String>,
    pub domain_id: String,
    pub server_root_pubkey: Ed25519PublicKey,
}
