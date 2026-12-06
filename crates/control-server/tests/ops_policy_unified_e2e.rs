//! End-to-end HTTP integration test for P0 Unified Ops Execution, Scoped Policy Engine,
//! Shadowed-Allow Prevention, Isolated `cp:` Surface, Self-Documentation (`help`), and Audit Logs.

use astmora_control_proto::AssetKind;
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::PortProtocol;
use serde_json::{Value, json};
use std::net::TcpListener;
use uuid::Uuid;

fn reserve_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    l.local_addr().unwrap().port()
}

#[tokio::test]
async fn unified_ops_policy_cp_isolation_and_audit_end_to_end() {
    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-p0-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("control.db");

    let (access_key, ssh_asset_id, mysql_asset_id) = {
        let store = ControlStore::open(&db_path, "ops-e2e.local").unwrap();
        let eng = ControlEngine::new(store);
        let (account, login) = eng
            .bootstrap_owner("admin", "secret123", 1_700_000_000)
            .unwrap();
        let prod_tags = vec!["prod".to_owned()];
        let ssh_asset = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Ssh,
                "web-01",
                "prod-web",
                Some("127.0.0.1"),
                Some(22),
                PortProtocol::Tcp,
                &[],
                &prod_tags,
                1_700_000_001,
            )
            .unwrap();
        let mysql_asset = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Mysql,
                "prod-mysql",
                "",
                Some("127.0.0.1"),
                Some(3306),
                PortProtocol::Tcp,
                &[],
                &prod_tags,
                1_700_000_002,
            )
            .unwrap();
        (login.access_key, ssh_asset.id, mysql_asset.id)
    };

    let port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&db_path, "ops-e2e.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::new();

    // 1. Self-documentation (`GET /api/v1/ops/help/ssh` & concrete asset `web-01`)
    let help_ssh: Value = http
        .get(format!("{base_url}/api/v1/ops/help/ssh"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(help_ssh["ok"], true);
    assert_eq!(help_ssh["targetKind"], "type");

    let help_asset: Value = http
        .get(format!("{base_url}/api/v1/ops/help/web-01"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(help_asset["ok"], true);
    assert_eq!(help_asset["asset"]["id"], ssh_asset_id);

    // 2. Type assertion rejects MySQL query sent to SSH asset before policy/dial
    let mismatch = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "web-01",
            "type": "mysql",
            "command": "SELECT 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status().as_u16(), 400);

    // 3. Hard guard blocks `DELETE FROM users` (no WHERE) even without `--ai`, and logs audit
    let hard_block: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-mysql",
            "type": "mysql",
            "command": "/* sneaky */ DELETE FROM users;",
            "ai": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hard_block["ok"], false);
    assert_eq!(hard_block["status"], "policy_blocked");

    // 4. `--ai` mutating shell command returns `needs_authorization` + paste-ready auth command
    let need_auth: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "web-01",
            "type": "ssh",
            "command": "systemctl restart nginx",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(need_auth["ok"], false);
    assert_eq!(need_auth["status"], "needs_authorization");
    let auth_cmd = need_auth["authCommand"].as_str().unwrap_or("");
    assert!(
        auth_cmd.contains("linkctl policy allow web-01 --type ssh"),
        "unexpected authCommand: {auth_cmd}"
    );

    // 5. `--ai` unclosed shell quote returns `needs_tty` (unauthorizable)
    let need_tty: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "web-01",
            "type": "ssh",
            "command": "echo 'broken quote",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(need_tty["status"], "needs_tty");

    // 6. Shadowed-allow prevention: create Deny `systemctl *`, then Allow `systemctl restart nginx` must fail
    let deny_rule: Value = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "web-01",
            "type": "ssh",
            "effect": "deny",
            "pattern": "systemctl *",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let deny_id = deny_rule["id"].as_str().unwrap().to_owned();

    let shadowed_resp = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "web-01",
            "type": "ssh",
            "effect": "allow",
            "pattern": "systemctl restart nginx",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(shadowed_resp.status().as_u16(), 400);
    let shadowed_body: Value = shadowed_resp.json().await.unwrap();
    assert!(
        shadowed_body["error"]
            .as_str()
            .unwrap_or("")
            .contains(&deny_id)
    );

    // 7. Isolated `cp:` policy surface: shell `*` allow does NOT authorize `cp:write`, `cp:write:/etc/*` DOES
    let _shell_star: Value = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "web-01",
            "type": "ssh",
            "effect": "allow",
            "pattern": "echo *",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let cp_blocked: Value = http
        .post(format!("{base_url}/api/v1/ops/cp/check"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "web-01",
            "direction": "write",
            "path": "/etc/myapp/app.conf",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cp_blocked["ok"], false);
    assert_eq!(cp_blocked["status"], "needs_authorization");

    let _cp_rule: Value = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "web-01",
            "type": "sftp",
            "effect": "allow",
            "pattern": "cp:write:/etc/myapp/*",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let cp_allowed: Value = http
        .post(format!("{base_url}/api/v1/ops/cp/check"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "web-01",
            "direction": "write",
            "path": "/etc/myapp/app.conf",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cp_allowed["ok"], true);
    assert_eq!(cp_allowed["status"], "allowed");

    // 8. Filtered audit logs verify real persisted entries for both assets
    let mysql_audits: Vec<Value> = http
        .get(format!(
            "{base_url}/api/v1/audit?asset_id={mysql_asset_id}&event=ops.exec"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        mysql_audits.iter().any(|r| r["event"] == "ops.exec.denied"),
        "expected ops.exec.denied in audit logs: {mysql_audits:?}"
    );

    let ssh_audits: Vec<Value> = http
        .get(format!(
            "{base_url}/api/v1/audit?asset_id={ssh_asset_id}&event=ops."
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        ssh_audits
            .iter()
            .any(|r| r["event"] == "ops.exec.need_confirm"),
        "expected ops.exec.need_confirm in audit logs: {ssh_audits:?}"
    );
    assert!(
        ssh_audits.iter().any(|r| r["event"] == "ops.cp.check"),
        "expected ops.cp.check in audit logs: {ssh_audits:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
