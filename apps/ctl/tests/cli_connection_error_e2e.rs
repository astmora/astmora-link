//! Issue #84 e2e: `linkctl` connection failures must exit `1` and print actionable
//! guidance ("无法连接服务器 <url>" + 3 fixes), while an invalid access key must surface
//! the structured server error (`code = invalid_access_key`) plus a re-auth hint.
//!
//! Runs the real `linkctl` binary (built by the workspace) against:
//! - a dead endpoint (refused TCP connection, port 9) for the unreachable branch;
//! - a live in-memory control server with a bogus key for the 401 branch.

use astmora_control_proto::{AccessKeyKind, LoginRequest};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn linkctl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_linkctl")
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn spawn_control_server() -> (String, RunningServer) {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.ctl.err84.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-err84-e2e", now)
        .unwrap();
    let (_, _join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "err84-e2e-join",
            None,
            None,
            &astmora_identity::Capability::all(),
            Some(10),
            None,
            now,
        )
        .unwrap();
    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        engine,
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", server.http_addr);
    let http = astmora_node_core::HttpControlClient::new(&server_url);
    let _login = http
        .login(&LoginRequest {
            username: "alice".into(),
            password: "pass-err84-e2e".into(),
            label: "err84-e2e".into(),
        })
        .await
        .unwrap();
    (server_url, server)
}

fn run_linkctl_blocking(
    server: &str,
    key: &str,
    extra_args: &[&str],
) -> (String, String, i32) {
    let state_dir = std::env::temp_dir().join(format!(
        "linkctl-err84-e2e-{}",
        std::process::id()
    ));
    let mut cmd = Command::new(linkctl_bin());
    cmd.args(["--server", server, "--key", key])
        .arg("--state-dir")
        .arg(&state_dir)
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().expect("linkctl subprocess must run");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

/// Runs the real `linkctl` binary without blocking the async runtime.
async fn run_linkctl(
    server: &str,
    key: &str,
    extra_args: &[&str],
) -> (String, String, i32) {
    let server = server.to_owned();
    let key = key.to_owned();
    let extra: Vec<String> = extra_args.iter().map(|s| s.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        run_linkctl_blocking(&server, &key, &extra)
    })
    .await
    .expect("spawn_blocking linkctl")
}

#[tokio::test]
async fn unreachable_server_prints_guidance_and_exits_1() {
    // TCP port 9 (discard) has no listener: the connect is refused immediately, matching
    // the exact scenario from the issue report (`--server http://127.0.0.1:9`).
    let (stdout, stderr, code) =
        run_linkctl("http://127.0.0.1:9", "some-key", &["list", "assets"]).await;
    assert_eq!(code, 1, "connection failure must exit 1, stdout: {stdout}, stderr: {stderr}");
    assert!(
        stdout.trim().is_empty(),
        "error output must stay on stderr, got stdout: {stdout}"
    );
    assert!(
        stderr.contains("无法连接服务器 http://127.0.0.1:9"),
        "stderr must lead with the classified failure: {stderr}"
    );
    assert!(stderr.contains("服务器是否已启动"), "stderr must suggest checking the server: {stderr}");
    assert!(stderr.contains("linkctl auth"), "stderr must suggest re-auth: {stderr}");
    assert!(
        stderr.contains("--server") && stderr.contains("ASTMORA_SERVER"),
        "stderr must suggest the --server override: {stderr}"
    );
    assert!(
        stderr.contains("Error:"),
        "stderr must keep the original error chain: {stderr}"
    );
}

#[tokio::test]
async fn invalid_key_prints_structured_code_and_hint_exits_1() {
    let (server_url, _server_handle) = spawn_control_server().await;
    let (stdout, stderr, code) =
        run_linkctl(&server_url, "bogus-key-err84", &["list", "assets"]).await;
    assert_eq!(
        code, 1,
        "invalid key must exit 1, stdout: {stdout}, stderr: {stderr}"
    );
    // The original error line keeps the structured server body verbatim …
    assert!(
        stderr.contains("invalid_access_key"),
        "stderr must surface the structured code: {stderr}"
    );
    // … and the hint adds the re-auth guidance.
    assert!(
        stderr.contains("code=invalid_access_key"),
        "stderr must carry the re-auth hint: {stderr}"
    );
    assert!(
        stderr.contains("linkctl auth"),
        "stderr must suggest re-auth: {stderr}"
    );
}
