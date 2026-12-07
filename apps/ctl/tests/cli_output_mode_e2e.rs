//! Issue #83 e2e: `linkctl` default output must be pretty JSON on an interactive TTY and
//! compact single-line JSON when stdout is piped (scripts / AI Agents / NDJSON tooling).
//!
//! Runs the real `linkctl` binary (built by the workspace) against a live in-memory
//! control server, exercising both stdout shapes via `std::process::Command`:
//! - piped stdout (non-tty) ⇒ exactly one line, compact JSON
//! - `--pretty` flag ⇒ multi-line, indented JSON (explicit override wins over pipe)
//! - `MORALINK_COMPACT=1` ⇒ compact even though `--pretty` was not passed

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

async fn spawn_control_server() -> (String, String, RunningServer) {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.ctl.pretty.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-pretty-e2e", now)
        .unwrap();
    let (_, _join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "pretty-e2e-join",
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
    let login = http
        .login(&LoginRequest {
            username: "alice".into(),
            password: "pass-pretty-e2e".into(),
            label: "pretty-e2e".into(),
        })
        .await
        .unwrap();
    (server_url, login.access_key, server)
}

fn run_linkctl_blocking(
    server: &str,
    key: &str,
    extra_args: &[&str],
    envs: &[(&str, &str)],
) -> (String, String, i32) {
    let state_dir = std::env::temp_dir().join(format!(
        "linkctl-pretty-e2e-{}-{}",
        std::process::id(),
        extra_args.len()
    ));
    let _ = std::fs::remove_dir_all(&state_dir);
    let mut cmd = Command::new(linkctl_bin());
    cmd.args(["--server", server, "--key", key])
        .arg("--state-dir")
        .arg(&state_dir)
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("linkctl subprocess must run");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

/// Runs the real `linkctl` binary without blocking the async runtime (the control server
/// keeps serving on the same Tokio runtime while we wait for the child process).
async fn run_linkctl(
    server: &str,
    key: &str,
    extra_args: &[&str],
    envs: &[(&str, &str)],
) -> (String, String, i32) {
    let server = server.to_owned();
    let key = key.to_owned();
    let extra: Vec<String> = extra_args.iter().map(|s| s.to_string()).collect();
    let envs: Vec<(String, String)> =
        envs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    tokio::task::spawn_blocking(move || {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let envs: Vec<(&str, &str)> =
            envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        run_linkctl_blocking(&server, &key, &extra, &envs)
    })
    .await
    .expect("spawn_blocking linkctl")
}

#[tokio::test]
async fn piped_stdout_stays_compact_single_line_json() {
    let (server, key, _server_handle) = spawn_control_server().await;
    let (stdout, stderr, code) = run_linkctl(&server, &key, &["list", "assets"], &[]).await;
    assert_eq!(code, 0, "linkctl list assets must succeed: {stderr}");
    let trimmed = stdout.trim();
    assert!(
        !trimmed.contains('\n'),
        "piped stdout must stay single-line compact JSON, got: {trimmed}"
    );
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("piped stdout must be valid JSON ({e}): {trimmed}"));
    assert!(val.is_array(), "list assets must emit a JSON array");
}

#[tokio::test]
async fn pretty_flag_forces_multiline_json_even_when_piped() {
    let (server, key, _server_handle) = spawn_control_server().await;
    let (stdout, stderr, code) = run_linkctl(&server, &key, &["--pretty", "list", "groups"], &[]).await;
    assert_eq!(code, 0, "linkctl --pretty list groups must succeed: {stderr}");
    assert!(
        stdout.contains("\n  "),
        "--pretty must produce indented multi-line JSON, got: {stdout}"
    );
    let val: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("pretty output must stay valid JSON ({e}): {stdout}"));
    assert!(val.get("groups").is_some());
}

#[tokio::test]
async fn compact_env_restores_single_line_output() {
    let (server, key, _server_handle) = spawn_control_server().await;
    let (stdout, stderr, code) =
        run_linkctl(&server, &key, &["list", "audit", "--limit", "1"], &[("MORALINK_COMPACT", "1")]).await;
    assert_eq!(code, 0, "linkctl list audit must succeed: {stderr}");
    let trimmed = stdout.trim();
    assert!(
        !trimmed.contains('\n'),
        "MORALINK_COMPACT=1 must keep output single-line, got: {trimmed}"
    );
    let _val: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("MORALINK_COMPACT output must stay valid JSON ({e}): {trimmed}"));
}

#[tokio::test]
async fn audit_and_groups_pipe_output_shapes() {
    let (server, key, _server_handle) = spawn_control_server().await;
    // `list audit` on the fresh server emits `[]` — must still be one compact line.
    let (stdout, _stderr, code) =
        run_linkctl(&server, &key, &["list", "audit", "--event", "nonexistent-event"], &[]).await;
    assert_eq!(code, 0);
    assert_eq!(stdout.trim(), "[]", "empty audit list must be a compact `[]`");
    // `list groups` shape: object envelope.
    let (stdout, _stderr, code) = run_linkctl(&server, &key, &["list", "groups"], &[]).await;
    assert_eq!(code, 0);
    let val: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("groups output must be JSON");
    assert!(val.get("groups").is_some(), "groups envelope must exist");
}
