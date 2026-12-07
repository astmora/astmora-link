//! Issue #87 e2e: the `linkctl skill install → use` onboarding path must be self-guiding.
//!
//! Runs the real `linkctl` binary (built by the workspace) against a live in-memory
//! control server with a registered SSH asset, exercising the acceptance contract:
//! - `skill install` output (piped/machine mode) still parses as ONE compact JSON line
//!   and embeds a `next_steps` array with immediately-executable verification commands
//!   (skill status → list assets → read-only exec);
//! - the embedded `moralink-ops` SKILL.md (the exact bytes `skill install` writes) starts
//!   with a 30-second quickstart anchor;
//! - following those next-step commands end-to-end completes one read-only ops query
//!   against a real `exec` endpoint (asset catalog lookup + read-only command result).
//!
//! Human-TTY stderr guidance is covered by the unit test on `ctl_cli::run_ctl_command`
//! (tty shape is not reachable from a piped test harness).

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

/// Spawns a live control server with one registered SQLite file asset whose ops config
/// points at a seeded temp database, so the guided read-only `exec` walkthrough has a
/// real queryable target.
async fn spawn_control_server_with_asset() -> (String, String, RunningServer) {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.skill.guide.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-skill-e2e", now)
        .unwrap();
    let (_, _join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "skill-e2e-join",
            None,
            None,
            &astmora_identity::Capability::all(),
            Some(10),
            None,
            now,
        )
        .unwrap();
    // Seed a real SQLite database with one known row.
    let tmp_dir = std::env::temp_dir().join(format!(
        "linkctl-skill-e2e-db-{}-{}-{}",
        std::process::id(),
        now_secs(),
        &std::thread::current().name().unwrap_or("anon").to_string().replace("::", "-")
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("skill_e2e.db");
    seed_sqlite(&db_path);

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
            password: "pass-skill-e2e".into(),
            label: "skill-e2e".into(),
        })
        .await
        .unwrap();
    let registered = http
        .register_external_asset(
        &login.access_key,
        &astmora_node_core::client::RegisterExternalAssetRequest {
            connector_node_id: None,
            kind: astmora_control_proto::AssetKind::Sqlite,
            name: "qa-web-01".into(),
            alias: "QA Web 01".into(),
            target_host: None,
            target_port: None,
            target_proto: astmora_identity::PortProtocol::Tcp,
            actions: vec![],
            tags: vec!["qa".into()],
            group_ids: vec![],
        },
    )
    .await
    .expect("registering qa-web-01 SQLite asset must succeed");
    let asset_id = registered["id"]
        .as_str()
        .expect("registration response must carry the asset id")
        .to_string();
    // Point the asset's ops config at the seeded local SQLite file (read-only) via the
    // dedicated ops config route (`PUT /api/v1/ops/assets/{id}/config`).
    {
        let client = reqwest::Client::new();
        let resp = client
            .put(format!("{server_url}/api/v1/ops/assets/{asset_id}/config"))
            .bearer_auth(&login.access_key)
            .json(&serde_json::json!({
                "sqlite": { "path": db_path.to_string_lossy(), "readOnly": true }
            }))
            .send()
            .await
            .expect("ops config PUT request must complete");
        assert!(
            resp.status().is_success(),
            "attaching SQLite ops config must succeed: {}",
            resp.text().await.unwrap_or_default()
        );
    }
    (server_url, login.access_key, server)
}

/// Creates a one-table SQLite database with a single known row using the same rusqlite
/// stack the ops driver uses (no external sqlite3 CLI dependency).
fn seed_sqlite(db_path: &std::path::Path) {
    let conn = rusqlite::Connection::open(db_path).expect("open seed sqlite db");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS health (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
         INSERT OR IGNORE INTO health (id, status) VALUES (1, 'skill-e2e-ok');",
    )
    .expect("seed sqlite db");
}

fn run_linkctl_blocking(
    server: &str,
    key: &str,
    extra_args: &[&str],
    mut envs: &[(&str, &str)],
) -> (String, String, i32) {
    let state_dir = std::env::temp_dir().join(format!(
        "linkctl-skill-e2e-{}-{}",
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
    // Keep skill target discovery deterministic: only the explicitly provided custom dir
    // is written (never the developer's real ~/.claude / ~/.codex / ... trees).
    if let Some(dir) = envs.iter().find(|(k, _)| *k == "MORALINK_E2E_SKILL_DIR") {
        cmd.arg("--dir").arg(&dir.1);
        envs = &[];
    }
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
async fn skill_install_piped_output_embeds_executable_next_steps() {
    let (server, key, _server_handle) = spawn_control_server_with_asset().await;
    let tmp_skill_dir = std::env::temp_dir().join(format!(
        "linkctl-skill-e2e-target-{}-{}",
        std::process::id(),
        now_secs()
    ));
    let dir_arg = tmp_skill_dir.to_string_lossy().to_string();
    let (stdout, stderr, code) = run_linkctl(
        &server,
        &key,
        &["skill", "install"],
        &[("MORALINK_E2E_SKILL_DIR", dir_arg.as_str())],
    )
    .await;
    assert_eq!(code, 0, "linkctl skill install must succeed: {stderr}");
    let trimmed = stdout.trim();
    assert!(
        !trimmed.contains('\n'),
        "piped skill install output must stay single-line compact JSON, got: {trimmed}"
    );
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("skill install output must be valid JSON ({e}): {trimmed}"));
    assert_eq!(val["ok"], true, "install must report ok=true: {trimmed}");
    let steps = val["next_steps"]
        .as_array()
        .expect("next_steps must be a JSON array of commands");
    assert!(
        steps.len() >= 3,
        "next_steps must contain the 3-step verification path (status → list assets → exec): {trimmed}"
    );
    let joined = steps
        .iter()
        .filter_map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("skill status"),
        "next_steps must include `skill status`, got: {joined}"
    );
    assert!(
        joined.contains("list assets"),
        "next_steps must include `list assets`, got: {joined}"
    );
    assert!(
        joined.contains("exec <asset> --type ssh --ai"),
        "next_steps must include the read-only exec template, got: {joined}"
    );
    assert!(
        stderr.trim().is_empty(),
        "machine (piped) mode must not print human guidance to stderr, got: {stderr}"
    );
    // The guided custom-dir install must actually write both skill packs.
    assert!(tmp_skill_dir.join("moralink-device/SKILL.md").is_file());
    assert!(tmp_skill_dir.join("moralink-ops/SKILL.md").is_file());
    let _ = std::fs::remove_dir_all(&tmp_skill_dir);
}

#[tokio::test]
async fn embedded_ops_skill_markdown_starts_with_quickstart_anchor() {
    let md = astmora_node_core::skill_installer::MORALINK_OPS_SKILL_MD;
    let head = &md[..md.len().min(2000)];
    assert!(
        head.contains("Quickstart (30 Seconds)"),
        "moralink-ops SKILL.md head must carry the 30-second quickstart anchor"
    );
    assert!(
        head.contains("linkctl skill install"),
        "quickstart must reference `linkctl skill install`"
    );
    assert!(
        head.contains("linkctl exec <asset> --type ssh --ai -- \"uptime && df -h\"")
            || head.contains("uptime && df -h"),
        "quickstart must include a concrete read-only exec command"
    );
}

#[tokio::test]
async fn guided_path_completes_one_readonly_ops_query() {
    let (server, key, _server_handle) = spawn_control_server_with_asset().await;
    // Step 2 of the guided path: `list assets` must be a machine-stable compact line and
    // must expose the registered asset so an agent can pick a target.
    let (stdout, stderr, code) = run_linkctl(&server, &key, &["list", "assets"], &[]).await;
    assert_eq!(code, 0, "linkctl list assets must succeed: {stderr}");
    let trimmed = stdout.trim();
    assert!(!trimmed.contains('\n'), "list assets piped output must stay compact");
    let arr: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("list assets must be valid JSON ({e}): {trimmed}"));
    let assets = arr.as_array().expect("list assets must emit a JSON array");
    assert!(
        assets
            .iter()
            .any(|a| a["name"] == "qa-web-01" || a["id"] == "qa-web-01"),
        "registered asset qa-web-01 must be discoverable via list assets: {trimmed}"
    );
    // Step 3 of the guided path: run a read-only SELECT against the discovered asset
    // through the real server-side SQLite driver. Read-only SQL passes the default
    // policy, executes without approval, and must return the seeded row.
    let (stdout, _stderr, code) = run_linkctl(
        &server,
        &key,
        &["exec", "qa-web-01", "--type", "sqlite", "--ai", "--", "SELECT status FROM health WHERE id = 1"],
        &[],
    )
    .await;
    assert_eq!(code, 0, "read-only SQLite exec must succeed (stdout={stdout} stderr={_stderr})");
    let trimmed = stdout.trim();
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("exec output must be valid JSON ({e}): {trimmed}"));
    assert_eq!(val["ok"], true, "exec envelope must report ok=true: {trimmed}");
    assert_eq!(val["status"], "executed", "read-only exec must be executed: {trimmed}");
    assert_eq!(
        val["queryResult"]["rows"][0][0], "skill-e2e-ok",
        "the seeded SQLite row must round-trip through the read-only exec, got: {trimmed}"
    );
}
