//! Issue #84: classify control-plane connection failures with actionable CLI guidance.
//!
//! - transport-level reqwest failures surface as `NodeCoreError::Unreachable` carrying the
//!   server base URL, and `cli_hint()` renders "无法连接服务器 <url>" plus the three
//!   standard fixes (server running / `linkctl auth` / `--server` override);
//! - server 401 structured bodies (`code = invalid_access_key`) get a re-auth hint;
//! - every other error keeps returning `None` so the raw error is printed unchanged.

use astmora_node_core::client::NodeCoreError;
use reqwest::Client;

/// A connect attempt against a port that is guaranteed to refuse connections quickly on
/// every supported platform (TCP port 9 — discard, no listener; matches the issue report).
const DEAD_SERVER: &str = "http://127.0.0.1:9";

#[tokio::test]
async fn transport_failure_maps_to_unreachable_with_server_origin_url() {
    let client = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let err: NodeCoreError = client
        .get(format!("{DEAD_SERVER}/api/v1/assets"))
        .send()
        .await
        .unwrap_err()
        .into();
    let NodeCoreError::Unreachable { url, .. } = &err else {
        panic!("transport failure must classify as Unreachable, got: {err:?}");
    };
    assert_eq!(
        url, DEAD_SERVER,
        "Unreachable must carry the server origin (path trimmed), got: {url}"
    );
}

#[tokio::test]
async fn unreachable_hint_contains_server_url_and_three_fixes() {
    let client = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let err: NodeCoreError = client
        .get(format!("{DEAD_SERVER}/api/v1/assets"))
        .send()
        .await
        .unwrap_err()
        .into();
    let hint = err
        .cli_hint()
        .expect("Unreachable errors must expose a CLI hint");
    assert!(hint.contains("无法连接服务器"), "hint must name the failure: {hint}");
    assert!(
        hint.contains(DEAD_SERVER),
        "hint must contain the server URL: {hint}"
    );
    assert!(hint.contains("服务器是否已启动"), "hint must suggest checking the server: {hint}");
    assert!(hint.contains("linkctl auth"), "hint must suggest re-auth: {hint}");
    assert!(
        hint.contains("--server") && hint.contains("ASTMORA_SERVER"),
        "hint must suggest the --server/ASTMORA_SERVER override: {hint}"
    );
}

#[test]
fn invalid_access_key_401_body_gets_reauth_hint() {
    let err = NodeCoreError::ServerHttp {
        status: 401,
        body: r#"{"ok":false,"code":"invalid_access_key","error":"invalid, expired, exhausted, or revoked access key"}"#.into(),
    };
    let hint = err
        .cli_hint()
        .expect("401 invalid_access_key must expose a CLI hint");
    assert!(hint.contains("code=invalid_access_key"), "hint must name the code: {hint}");
    assert!(hint.contains("linkctl auth"), "hint must suggest re-auth: {hint}");
}

#[test]
fn other_401_bodies_and_success_status_get_no_hint() {
    let unauthorized_no_code = NodeCoreError::ServerHttp {
        status: 401,
        body: r#"{"ok":false,"code":"unauthorized","error":"bad credentials"}"#.into(),
    };
    assert!(
        unauthorized_no_code.cli_hint().is_none(),
        "non-invalid_access_key 401 bodies must not get the key hint"
    );
    let server_error = NodeCoreError::ServerHttp {
        status: 500,
        body: r#"{"ok":false,"code":"internal","error":"boom"}"#.into(),
    };
    assert!(server_error.cli_hint().is_none(), "5xx errors keep raw printing");
    let ws_err = NodeCoreError::Ws("boom".into());
    assert!(ws_err.cli_hint().is_none(), "unrelated errors keep raw printing");
}
