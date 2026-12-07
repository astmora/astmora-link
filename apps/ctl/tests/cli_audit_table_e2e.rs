//! Issue #85 e2e: `linkctl list audit` must be human-readable on a tty (table
//! with ISO-8601 local timestamps + single-layer detail digest) while piped
//! output stays compact single-line JSON whose `detail` is unwrapped to a real
//! JSON object (`jq .detail.assetName` works), and `--since/--until/--event`
//! time/type filters must actually narrow the result set.

use astmora_control_proto::AccessKeyKind;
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

/// Boots an in-memory control server and seeds audit rows directly through the
/// store (exactly what `record_ops_audit` writes in production). Uses a raw
/// login-kind key minted server-side (no HTTP login, which would add its own
/// `login` audit event to the result set):
/// - now-3600 : ops.exec allowed (must be filtered out by `--since -5m`)
/// - now-3600 : connect_grant
/// - now-30   : ops.exec denied (double-encoded detail string)
/// - now-10   : ops.exec allowed
async fn spawn_server_with_audit_rows() -> (String, String, RunningServer) {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.ctl.audit.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-audit-e2e", now)
        .unwrap();
    let detail_deny = r#"{"assetName":"xmy-miyi","command":"SELECT * FROM logs","decision":"deny","reason":"read-only policy"}"#;
    let detail_allow = r#"{"assetName":"xmy-miyi","command":"uptime","decision":"allow"}"#;
    let hour_ago = now - 3_600;
    for (ts, event, detail) in [
        (hour_ago, "ops.exec", detail_allow),
        (hour_ago, "connect_grant", detail_allow),
        (now - 30, "ops.exec", detail_deny),
        (now - 10, "ops.exec", detail_allow),
    ] {
        engine
            .store()
            .record_audit(ts, event, Some(&account.id), None, None, None, None, None, Some(detail))
            .unwrap();
    }
    let (_, raw_key) = engine
        .create_access_key(
            AccessKeyKind::Login,
            &account.id,
            "audit-e2e",
            None,
            None,
            &astmora_identity::Capability::all(),
            None,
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
    (server_url, raw_key, server)
}

fn run_linkctl_blocking(
    server: &str,
    key: &str,
    extra_args: &[&str],
    envs: &[(&str, &str)],
) -> (String, String, i32) {
    let state_dir = std::env::temp_dir().join(format!(
        "linkctl-audit-e2e-{}-{}",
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

/// Runs the real `linkctl` binary without blocking the async runtime (the
/// control server keeps serving on the same Tokio runtime meanwhile).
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
async fn tty_mode_renders_human_table_with_iso_local_time_and_digest() {
    let (server, key, _srv) = spawn_server_with_audit_rows().await;
    // `--pretty` forces the tty branch even under the piped test harness.
    let (stdout, stderr, code) =
        run_linkctl(&server, &key, &["--pretty", "list", "audit"], &[]).await;
    assert_eq!(code, 0, "linkctl list audit --pretty must succeed: {stderr}");
    assert!(
        stdout.starts_with("ts"),
        "tty/pretty audit output must start with the table header, got: {stdout}"
    );
    assert!(
        !stdout.contains("\"assetName\""),
        "tty table must not dump raw JSON detail objects: {stdout}"
    );
    assert!(
        stdout.contains("assetName=xmy-miyi"),
        "detail must render as a single-layer key=value digest: {stdout}"
    );
    assert!(
        stdout.contains("decision=deny") && stdout.contains("reason=read-only"),
        "decision & reason must surface in the digest: {stdout}"
    );
    assert!(
        !stdout.contains("\"ts\":"),
        "tty table must not expose raw JSON field names: {stdout}"
    );
    // Every table row must carry a calendar timestamp (not unix seconds).
    for line in stdout.lines().skip(2) {
        if line.starts_with("──") {
            break;
        }
        assert!(
            line.contains("-12-07"),
            "table rows must carry local calendar dates: {line}"
        );
    }
    assert!(
        stdout.contains("── 4 events ──"),
        "footer must count the 4 seeded events: {stdout}"
    );
}

#[tokio::test]
async fn piped_output_stays_single_line_json_with_unwrapped_detail() {
    let (server, key, _srv) = spawn_server_with_audit_rows().await;
    let (stdout, stderr, code) = run_linkctl(&server, &key, &["list", "audit"], &[]).await;
    assert_eq!(code, 0, "piped list audit must succeed: {stderr}");
    let trimmed = stdout.trim();
    assert!(
        !trimmed.contains('\n'),
        "piped audit must stay single-line compact JSON, got: {trimmed}"
    );
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("piped audit must be valid JSON ({e}): {trimmed}"));
    let arr = val
        .as_array()
        .unwrap_or_else(|| panic!("audit payload must be an array: {trimmed}"));
    assert_eq!(arr.len(), 4, "all 4 seeded rows must be present by default");
    // detail must be unwrapped to a REAL object (single layer) so jq can index it.
    for row in arr {
        let detail = row.get("detail").expect("detail must exist");
        assert!(
            detail.is_object(),
            "piped detail must be a JSON object, not an escaped string: {row}"
        );
        assert_eq!(
            detail.get("assetName").and_then(|v| v.as_str()),
            Some("xmy-miyi"),
            "jq .detail.assetName must resolve: {row}"
        );
    }
}

#[tokio::test]
async fn since_event_and_until_filters_narrow_the_result_set() {
    let (server, key, _srv) = spawn_server_with_audit_rows().await;
    // --since -1h --event ops.exec: only ops.exec events inside the last hour.
    let (stdout, stderr, code) = run_linkctl(
        &server,
        &key,
        &["list", "audit", "--since", "-1h", "--event", "ops.exec", "--limit", "50"],
        &[],
    )
    .await;
    assert_eq!(code, 0, "filtered list audit must succeed: {stderr}");
    let trimmed = stdout.trim();
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("filtered audit must stay valid JSON ({e}): {trimmed}"));
    let arr = val.as_array().unwrap_or_else(|| panic!("must be array: {trimmed}"));
    assert!(
        !arr.is_empty(),
        "--since -1h must keep recent ops.exec rows: {trimmed}"
    );
    for row in arr {
        assert_eq!(
            row.get("event").and_then(|v| v.as_str()),
            Some("ops.exec"),
            "only ops.exec events may survive the --event filter: {row}"
        );
    }
    // --since -5m: the hour-ago rows must be gone.
    let (stdout2, _e2, code2) =
        run_linkctl(&server, &key, &["list", "audit", "--since", "-5m", "--limit", "50"], &[])
            .await;
    assert_eq!(code2, 0);
    let val2: serde_json::Value = serde_json::from_str(stdout2.trim()).unwrap();
    let arr2 = val2.as_array().unwrap();
    assert_eq!(
        arr2.len(),
        2,
        "--since -5m must keep only the 2 recent rows: {stdout2}"
    );
    // --until -30m: only the hour-ago rows survive.
    let (stdout3, _e3, code3) =
        run_linkctl(&server, &key, &["list", "audit", "--until", "-30m", "--limit", "50"], &[])
            .await;
    assert_eq!(code3, 0);
    let val3: serde_json::Value = serde_json::from_str(stdout3.trim()).unwrap();
    let arr3 = val3.as_array().unwrap();
    assert_eq!(
        arr3.len(),
        2,
        "--until -30m must keep only the 2 old rows: {stdout3}"
    );
    assert!(
        arr3
            .iter()
            .all(|r| r.get("event").and_then(|v| v.as_str()) == Some("ops.exec")
                || r.get("event").and_then(|v| v.as_str()) == Some("connect_grant")),
        "old-row events must be the seeded pair: {stdout3}"
    );
}

#[tokio::test]
async fn invalid_time_spec_fails_fast_with_clear_error() {
    let (server, key, _srv) = spawn_server_with_audit_rows().await;
    let (_stdout, stderr, code) =
        run_linkctl(&server, &key, &["list", "audit", "--since", "not-a-time"], &[]).await;
    assert_eq!(code, 1, "invalid --since must exit 1, got {code}");
    assert!(
        stderr.contains("invalid time spec"),
        "error must explain the accepted syntax: {stderr}"
    );
}

#[tokio::test]
async fn empty_result_renders_friendly_hint_in_tty_mode() {
    let (server, key, _srv) = spawn_server_with_audit_rows().await;
    let (stdout, _stderr, code) = run_linkctl(
        &server,
        &key,
        &["--pretty", "list", "audit", "--event", "no.such.event"],
        &[],
    )
    .await;
    assert_eq!(code, 0);
    assert!(
        stdout.contains("no audit events"),
        "empty tty table must render a hint instead of bare `[]`: {stdout}"
    );
    // ...while piped mode keeps the machine `[]` contract.
    let (stdout2, _e2, code2) =
        run_linkctl(&server, &key, &["list", "audit", "--event", "no.such.event"], &[]).await;
    assert_eq!(code2, 0);
    assert_eq!(stdout2.trim(), "[]", "piped empty audit must stay `[]`");
}
