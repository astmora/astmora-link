//! End-to-end HTTP integration test for P1 Ops Drivers:
//! - Descriptor-driven DriverRegistry (`GET /api/v1/ops/drivers`)
//! - Real SQLite database operations via unified `/api/v1/ops/db/{id}/*` & `/api/v1/ops/exec`
//! - Redis & Docker policy enforcement, type assertions, and audit logs.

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
async fn p1_drivers_descriptor_sqlite_redis_docker_e2e() {
    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-p1-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let control_db = dir.join("control.db");
    let target_sqlite_db = dir.join("orders.db");

    let (access_key, sqlite_id, _redis_id, _docker_id) = {
        let store = ControlStore::open(&control_db, "ops-p1.local").unwrap();
        let eng = ControlEngine::new(store);
        let (account, login) = eng
            .bootstrap_owner("admin", "secret123", 1_700_000_000)
            .unwrap();
        let tags = vec!["p1".to_owned()];

        let sq = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Sqlite,
                "edge-sqlite",
                "orders-db",
                Some(target_sqlite_db.to_str().unwrap()),
                None,
                PortProtocol::Tcp,
                &[],
                &tags,
                1_700_000_001,
            )
            .unwrap();
        let rd = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Redis,
                "cache-01",
                "",
                Some("127.0.0.1"),
                Some(6379),
                PortProtocol::Tcp,
                &[],
                &tags,
                1_700_000_002,
            )
            .unwrap();
        let dk = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Docker,
                "prod-docker",
                "",
                Some("unix:///var/run/docker.sock"),
                None,
                PortProtocol::Tcp,
                &[],
                &tags,
                1_700_000_003,
            )
            .unwrap();
        (login.access_key, sq.id, rd.id, dk.id)
    };

    let port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&control_db, "ops-p1.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::new();

    // 1. Driver Descriptor Registry exposes all 6 built-in drivers
    let drivers: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/drivers"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = drivers
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect();
    for expected in ["ssh", "mysql", "postgres", "sqlite", "redis", "docker"] {
        assert!(ids.contains(&expected), "missing driver descriptor {expected}");
    }
    let sq_desc = drivers.iter().find(|d| d["id"] == "sqlite").unwrap();
    assert_eq!(sq_desc["capabilities"]["supportsSql"], true);
    assert_eq!(sq_desc["capabilities"]["supportsRemoteRefresh"], true);
    assert_eq!(sq_desc["quoteIdentifier"], "\"");

    // 2. Configure & test real SQLite asset
    let cfg_resp: Value = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "sqlite": {
                "path": target_sqlite_db.to_str().unwrap(),
                "readOnly": false,
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_resp["sqlite"]["configured"], true);
    assert_eq!(cfg_resp["sqlite"]["isRemote"], false);

    let test_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/assets/{sqlite_id}/test"))
        .bearer_auth(&access_key)
        .json(&json!({ "kind": "sqlite" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_resp["ok"], true, "sqlite test failed: {test_resp}");
    assert!(test_resp["version"].as_str().is_some_and(|v| !v.is_empty()));

    // 3. Unified SQL DB endpoints (`/api/v1/ops/db/{id}/*`): DDL, INSERT, schema, DDL inspect, row commit
    let init_q: Value = http
        .post(format!("{base_url}/api/v1/ops/db/{sqlite_id}/query"))
        .bearer_auth(&access_key)
        .json(&json!({
            "sql": "CREATE TABLE orders (id INTEGER PRIMARY KEY, status TEXT NOT NULL, amount INT); INSERT INTO orders (id, status, amount) VALUES (1, 'pending', 100), (2, 'paid', 250);"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(init_q["rowsAffected"].as_u64().unwrap_or(0) >= 2);

    let dbs: Vec<String> = http
        .get(format!("{base_url}/api/v1/ops/db/{sqlite_id}/databases"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dbs, vec!["orders.db"]);

    let schema: Value = http
        .get(format!("{base_url}/api/v1/ops/db/{sqlite_id}/schema"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(schema["tables"].as_array().unwrap().len(), 1);
    assert_eq!(schema["tables"][0]["name"], "orders");
    assert_eq!(schema["tables"][0]["rowEstimate"], 2);

    let ddl: Value = http
        .get(format!("{base_url}/api/v1/ops/db/{sqlite_id}/ddl?table=orders"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ddl["createSql"].as_str().unwrap().contains("CREATE TABLE orders"));

    let commit_res: Value = http
        .post(format!("{base_url}/api/v1/ops/db/{sqlite_id}/rows/commit"))
        .bearer_auth(&access_key)
        .json(&json!({
            "database": "orders.db",
            "table": "orders",
            "edits": [{
                "primaryKeys": { "id": "1" },
                "changes": { "status": "shipped" }
            }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(commit_res["rowsAffected"], 1);
    assert_eq!(commit_res["driver"], "sqlite");

    // 4. Unified exec against SQLite: AI read-only SELECT succeeds, hard-guard blocks DELETE without WHERE,
    //    AI INSERT needs_authorization until allowed by policy.
    let sel_res: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "SELECT id, status FROM orders ORDER BY id",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sel_res["status"], "executed");
    assert_eq!(sel_res["queryResult"]["rows"][0][1], "shipped");

    let del_block: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "DELETE FROM orders",
            "ai": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_block["status"], "policy_blocked");

    let ins_need: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "INSERT INTO orders (id, status, amount) VALUES (3, 'new', 50)",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ins_need["status"], "needs_authorization");
    assert!(
        ins_need["authCommand"]
            .as_str()
            .unwrap()
            .contains("--type sqlite")
    );

    // Grant Allow rule for SQLite INSERT *
    let pol_create = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "edge-sqlite",
            "type": "sqlite",
            "effect": "allow",
            "pattern": "INSERT *",
            "note": "allow test inserts"
        }))
        .send()
        .await
        .unwrap();
    assert!(
        pol_create.status().is_success(),
        "policy create failed: {} {}",
        pol_create.status(),
        pol_create.text().await.unwrap_or_default()
    );

    let ins_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "INSERT INTO orders (id, status, amount) VALUES (3, 'new', 50)",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ins_ok["status"], "executed");
    assert_eq!(ins_ok["queryResult"]["rowsAffected"], 1);

    // 5. Redis & Docker policy + type-assertion checks via unified exec
    let mismatch = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "cache-01",
            "type": "postgres",
            "command": "SELECT 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status().as_u16(), 400);

    let redis_flush: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "cache-01",
            "type": "redis",
            "command": "FLUSHALL",
            "ai": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(redis_flush["status"], "policy_blocked");

    let redis_keys_ai: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "cache-01",
            "type": "redis",
            "command": "KEYS *",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(redis_keys_ai["status"], "policy_blocked");

    let redis_set_ai: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "cache-01",
            "type": "redis",
            "command": "SET demo:key hello",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(redis_set_ai["status"], "needs_authorization");
    assert!(
        redis_set_ai["authCommand"]
            .as_str()
            .unwrap()
            .contains("--type redis")
    );

    let docker_prune: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-docker",
            "type": "docker",
            "command": "docker system prune -af",
            "ai": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(docker_prune["status"], "policy_blocked");

    let docker_restart_ai: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-docker",
            "type": "docker",
            "command": "restart web",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(docker_restart_ai["status"], "needs_authorization");
    assert!(
        docker_restart_ai["authCommand"]
            .as_str()
            .unwrap()
            .contains("--type docker")
    );

    // 6. Audit logs captured SQLite execution events
    let audit_rows: Vec<Value> = http
        .get(format!("{base_url}/api/v1/audit?event=ops.exec.sqlite&limit=10"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        audit_rows.len() >= 2,
        "expected >= 2 ops.exec.sqlite audit rows, got {}",
        audit_rows.len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
