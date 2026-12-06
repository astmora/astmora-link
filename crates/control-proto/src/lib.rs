//! Shared pure-Rust protocol types between `astmora-server`, `astmora-node`,
//! `moralink`, and mobile bridges (`ai.astmora.moralink`).

pub mod assets;
pub mod auth;
pub mod ports;
pub mod rules;
pub mod wire;

pub use assets::{
    ActionInvokeRequest, ActionInvokeResponse, ActionSpec, AssetKind, AssetSummary, Platform,
};
pub use astmora_identity::APP_BUNDLE_ID;
pub use auth::{AccessKeyKind, JoinNodeRequest, JoinNodeResponse, LoginRequest, LoginResponse};
pub use ports::{
    DEFAULT_APP_VERSION_CODE, DEFAULT_APP_VERSION_NAME, DEFAULT_LAN_WEB_PORT,
    DEFAULT_LOCAL_API_BIND, DEFAULT_LOCAL_API_PORT, DEFAULT_LOCAL_DNS_PORT,
    DEFAULT_PROXY_PORT_END, DEFAULT_PROXY_PORT_START, DEFAULT_RELAY_BIND, DEFAULT_RELAY_PORT,
    DEFAULT_RELEASES_BASE_URL, DEFAULT_RELEASES_PORT, DEFAULT_SERVER_BIND,
    DEFAULT_SERVER_NODE_UDP_BIND, DEFAULT_SERVER_NODE_UDP_PORT, DEFAULT_SERVER_PORT,
    DEFAULT_STREAM_UDP_BIND, DEFAULT_STREAM_UDP_PORT, RELEASES_APP_SLUG, RELEASES_SIGNING_PUBKEY,
    STREAM_UDP_PORT_MAX, STREAM_UDP_PORT_MIN, app_version_code, app_version_name,
    default_releases_base_url, releases_platform_slug, releases_signing_pubkey,
};
pub use rules::{
    GroupTopology, LinkDestination, LinkDirection, LinkPrincipal, LinkRule, RuleEffect,
};
pub use wire::{
    ClientToServer, DenyCode, EndpointCandidate, EndpointKind, RevokePush, ServerToClient,
    WS_AUTH_SIGN_DOMAIN, ws_auth_challenge,
};

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::{Capability, CapabilitySet, NodeKeypair};

    #[test]
    fn wire_and_action_rpc_json_roundtrip() {
        assert_eq!(APP_BUNDLE_ID, "ai.astmora.moralink");

        let req = ActionInvokeRequest {
            request_id: "req-1".into(),
            asset_id: "ast_phone_1".into(),
            action: "ui.click".into(),
            params: serde_json::json!({"target": "n3"}),
            virtual_display: Some(2),
            timeout_ms: 15_000,
        };
        let encoded = serde_json::to_string(&req).unwrap();
        let decoded: ActionInvokeRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, req);

        let kp = NodeKeypair::generate();
        let msg = ClientToServer::ConnectNodeRequest {
            request_id: "req-2".into(),
            session_id: 42,
            dst_node_id: kp.node_id(),
            target_asset_id: None,
            requested_caps: CapabilitySet::from_iter([Capability::Tun]),
            requested_targets: vec![],
        };
        let wire_json = serde_json::to_string(&msg).unwrap();
        let roundtrip: ClientToServer = serde_json::from_str(&wire_json).unwrap();
        assert!(matches!(
            roundtrip,
            ClientToServer::ConnectNodeRequest { session_id: 42, .. }
        ));
    }
}
