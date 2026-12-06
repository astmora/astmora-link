#![cfg(feature = "ops")]

use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_795_680_000)
}

#[tokio::test]
async fn ops_ssh_and_mysql_config_routes_roundtrip_and_preserve_secrets() {
    let store = ControlStore::open_in_memory("test.ops.local").unwrap();
    let engine = ControlEngine::new(store);
    let (_acc, login) = engine
        .bootstrap_owner("admin", "secret-pass", now_secs())
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.http_addr);
    let client = reqwest::Client::new();

    // 1. Register standalone SSH asset with initial ops_config
    let ssh_created: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "ssh",
            "name": "prod-box",
            "alias": "主力服务器",
            "target_host": "127.0.0.1",
            "target_port": 2222,
            "ops_config": {
                "ssh": {
                    "host": "127.0.0.1",
                    "port": 2222,
                    "username": "ubuntu",
                    "authKind": "password",
                    "password": "top-secret-ssh-password",
                    "defaultDir": "/var/log"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ssh_id = ssh_created["id"].as_str().unwrap().to_string();

    // 2. Register standalone MySQL asset with initial ops_config
    let mysql_created: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "mysql",
            "name": "orders-db",
            "target_host": "127.0.0.1",
            "target_port": 3307,
            "ops_config": {
                "mysql": {
                    "host": "127.0.0.1",
                    "port": 3307,
                    "username": "app_user",
                    "password": "db-password-123",
                    "database": "orders",
                    "tls": false
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mysql_id = mysql_created["id"].as_str().unwrap().to_string();

    // 3. Unauthorized GET returns 401
    let unauth = client
        .get(format!("{base}/api/v1/ops/assets/{ssh_id}/config"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 4. Authorized GET returns sanitized config (no raw password echoed)
    let ssh_cfg_text = client
        .get(format!("{base}/api/v1/ops/assets/{ssh_id}/config"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!ssh_cfg_text.contains("top-secret-ssh-password"));
    let ssh_cfg: Value = serde_json::from_str(&ssh_cfg_text).unwrap();
    assert_eq!(ssh_cfg["ssh"]["username"], "ubuntu");
    assert_eq!(ssh_cfg["ssh"]["port"], 2222);
    assert_eq!(ssh_cfg["ssh"]["hasPassword"], true);
    assert_eq!(ssh_cfg["ssh"]["configured"], true);
    assert_eq!(ssh_cfg["ssh"]["defaultDir"], "/var/log");

    // 5. Partial PUT without password preserves existing password
    let ssh_updated: Value = client
        .put(format!("{base}/api/v1/ops/assets/{ssh_id}/config"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "ssh": {
                "username": "deploy",
                "port": 2200
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ssh_updated["ssh"]["username"], "deploy");
    assert_eq!(ssh_updated["ssh"]["port"], 2200);
    assert_eq!(ssh_updated["ssh"]["hasPassword"], true);

    // 6. Verify MySQL config & clearPassword behavior
    let mysql_cfg: Value = client
        .get(format!("{base}/api/v1/ops/assets/{mysql_id}/config"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mysql_cfg["mysql"]["username"], "app_user");
    assert_eq!(mysql_cfg["mysql"]["database"], "orders");
    assert_eq!(mysql_cfg["mysql"]["hasPassword"], true);

    let mysql_cleared: Value = client
        .put(format!("{base}/api/v1/ops/assets/{mysql_id}/config"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "mysql": {
                "clearPassword": true,
                "tls": true
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mysql_cleared["mysql"]["hasPassword"], false);
    assert_eq!(mysql_cleared["mysql"]["tls"], true);

    // 7. Test connection against an unbound port returns clean 502 DRIVER_CONNECTION_ERROR JSON
    let probe_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = probe_listener.local_addr().unwrap().port();
    drop(probe_listener);

    let test_resp = client
        .post(format!("{base}/api/v1/ops/assets/{mysql_id}/test"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "mysql",
            "mysql": {
                "host": "127.0.0.1",
                "port": dead_port,
                "username": "root"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(test_resp.status().as_u16(), 502);
    let test_body: Value = test_resp.json().await.unwrap();
    assert_eq!(test_body["code"], "DRIVER_CONNECTION_ERROR");

    // 8. Jump host asset config persistence, clear, and self-jump loop guard
    let jump_set: Value = client
        .put(format!("{base}/api/v1/ops/assets/{ssh_id}/config"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "ssh": {
                "jumpHostAssetId": ssh_id
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(jump_set["ssh"]["jumpHostAssetId"], ssh_id);

    let self_jump_resp = client
        .post(format!("{base}/api/v1/ops/assets/{ssh_id}/test"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "kind": "ssh" }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_jump_resp.status().as_u16(), 400);
    let self_jump_body: Value = self_jump_resp.json().await.unwrap();
    assert_eq!(self_jump_body["code"], "VALIDATION_ERROR");

    let jump_cleared: Value = client
        .put(format!("{base}/api/v1/ops/assets/{ssh_id}/config"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "ssh": {
                "jumpHostAssetId": ""
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(jump_cleared["ssh"]["jumpHostAssetId"].is_null());

    // 9. SSH tunnels list & stop nonexistent tunnel
    let tunnels: Value = client
        .get(format!("{base}/api/v1/ops/ssh/{ssh_id}/tunnels"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tunnels, json!([]));

    let missing_stop = client
        .delete(format!("{base}/api/v1/ops/ssh/{ssh_id}/tunnels/nonexistent-id"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_stop.status().as_u16(), 404);

    // 10. Reusable SSH credentials (MFA + TOTP) CRUD, secret redaction, asset binding, & TOTP preview
    let totp_secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let cred_created_text = client
        .post(format!("{base}/api/v1/ops/credentials"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "name": "生产跳板通用 MFA",
            "authKind": "mfa",
            "username": "opsadmin",
            "mfaPrimaryAuth": "password",
            "password": "mfa-super-password",
            "totpSecret": totp_secret,
            "note": "北京区通用"
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!cred_created_text.contains("mfa-super-password"));
    assert!(!cred_created_text.contains(totp_secret));
    let cred_created: Value = serde_json::from_str(&cred_created_text).unwrap();
    let cred_id = cred_created["id"].as_str().unwrap().to_string();
    assert_eq!(cred_created["authKind"], "mfa");
    assert_eq!(cred_created["username"], "opsadmin");
    assert_eq!(cred_created["hasPassword"], true);
    assert_eq!(cred_created["hasTotpSecret"], true);

    // Partial update preserves existing password & TOTP secret
    let cred_updated: Value = client
        .put(format!("{base}/api/v1/ops/credentials/{cred_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "note": "已更新备注" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cred_updated["note"], "已更新备注");
    assert_eq!(cred_updated["hasPassword"], true);
    assert_eq!(cred_updated["hasTotpSecret"], true);

    // List credentials returns the entry
    let cred_list: Value = client
        .get(format!("{base}/api/v1/ops/credentials"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cred_list.as_array().unwrap().len(), 1);

    // Bind SSH asset to saved credential and preview TOTP via assetId
    let bound_cfg: Value = client
        .put(format!("{base}/api/v1/ops/assets/{ssh_id}/config"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "ssh": {
                "authKind": "credential",
                "credentialId": cred_id
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bound_cfg["ssh"]["authKind"], "credential");
    assert_eq!(bound_cfg["ssh"]["credentialId"], cred_id);
    assert_eq!(bound_cfg["ssh"]["configured"], true);

    let totp_preview: Value = client
        .post(format!("{base}/api/v1/ops/totp/preview"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "assetId": ssh_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(totp_preview["digits"], 6);
    assert_eq!(totp_preview["code"].as_str().unwrap().len(), 6);
    assert!(totp_preview["remainingSeconds"].as_u64().unwrap() >= 1);

    // Delete credential cleanly
    let del_resp = client
        .delete(format!("{base}/api/v1/ops/credentials/{cred_id}"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status().as_u16(), 200);

    // 11. Cloud-synced parameterized snippets CRUD
    let snip_created: Value = client
        .post(format!("{base}/api/v1/ops/snippets"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "name": "查看容器日志",
            "category": "Docker",
            "command": "docker logs --tail {{lines:100}} -f {{container}}",
            "description": "跟踪容器输出"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let snip_id = snip_created["id"].as_str().unwrap().to_string();
    assert_eq!(snip_created["category"], "Docker");

    let snip_updated: Value = client
        .put(format!("{base}/api/v1/ops/snippets/{snip_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "Docker 日志追踪" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snip_updated["name"], "Docker 日志追踪");

    let snip_list: Value = client
        .get(format!("{base}/api/v1/ops/snippets"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snip_list.as_array().unwrap().len(), 1);

    let snip_del = client
        .delete(format!("{base}/api/v1/ops/snippets/{snip_id}"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(snip_del.status().as_u16(), 200);

    // 12. SSH Keygen (Ed25519)
    let keygen_resp: Value = client
        .post(format!("{base}/api/v1/ops/ssh/keygen"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "algorithm": "ed25519",
            "comment": "integration@astmora"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(keygen_resp["algorithm"], "ed25519");
    assert!(keygen_resp["privateKey"].as_str().unwrap().contains("BEGIN OPENSSH PRIVATE KEY"));
    assert!(keygen_resp["publicKey"].as_str().unwrap().starts_with("ssh-ed25519 "));
    assert!(keygen_resp["fingerprint"].as_str().unwrap().starts_with("SHA256:"));

    // 13. Pre-flight validation checks on process kill / systemd / docker / batch-exec / remote tunnel
    let kill_pid1 = client
        .post(format!("{base}/api/v1/ops/ssh/{ssh_id}/processes/kill"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "pid": 1, "signal": "KILL" }))
        .send()
        .await
        .unwrap();
    assert_eq!(kill_pid1.status().as_u16(), 400);

    let bad_svc = client
        .post(format!("{base}/api/v1/ops/ssh/{ssh_id}/services/action"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "unit": "nginx;rm -rf /", "action": "restart" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_svc.status().as_u16(), 400);

    let bad_docker = client
        .post(format!("{base}/api/v1/ops/ssh/{ssh_id}/docker/action"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "containerId": "web", "action": "exec" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_docker.status().as_u16(), 400);

    let bad_batch = client
        .post(format!("{base}/api/v1/ops/ssh/batch-exec"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "assetIds": [], "command": "uptime" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_batch.status().as_u16(), 400);

    let bad_remote_tunnel = client
        .post(format!("{base}/api/v1/ops/ssh/{ssh_id}/tunnels"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "mode": "remote", "localPort": 0, "remotePort": 18080 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_remote_tunnel.status().as_u16(), 400);

    server.shutdown();
}

#[tokio::test]
async fn topology_api_returns_hub_nodes_services_groups_and_rules() {
    use astmora_control_proto::{
        AccessKeyKind, AssetKind, GroupTopology, JoinNodeRequest, Platform,
    };
    use astmora_identity::{Capability, CapabilitySet, NodeKeypair};

    let now = now_secs();
    let store = ControlStore::open_in_memory("test.topo.local").unwrap();
    let engine = ControlEngine::new(store);
    let (acc, login) = engine.bootstrap_owner("admin", "topo-pass", now).unwrap();
    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &acc.id,
            "topo-join",
            None,
            None,
            &Capability::all(),
            Some(5),
            None,
            now,
        )
        .unwrap();

    let pc_kp = NodeKeypair::generate();
    let phone_kp = NodeKeypair::generate();
    let pc_join = engine
        .join_node(
            &JoinNodeRequest {
                join_key: join_key.clone(),
                ed25519_pub: pc_kp.ed25519_public(),
                x25519_pub: pc_kp.x25519_public(),
                name: "dev-pc".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();
    let phone_join = engine
        .join_node(
            &JoinNodeRequest {
                join_key,
                ed25519_pub: phone_kp.ed25519_public(),
                x25519_pub: phone_kp.x25519_public(),
                name: "xiao-phone".into(),
                asset_kind: AssetKind::Phone,
                platform: Platform::Android,
                actions: vec![],
            },
            now,
        )
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.http_addr);
    let client = reqwest::Client::new();

    // Unauthorized fails with 401
    let unauth = client
        .get(format!("{base}/api/v1/topology"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // Attach a service asset behind dev-pc
    let svc_res: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "connector_node_id": pc_join.node_id,
            "kind": "mysql",
            "name": "internal-db",
            "target_host": "127.0.0.1",
            "target_port": 3306
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(svc_res["id"].as_str().is_some());

    // Create mesh group and attach both primary node assets
    let grp_res: Value = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "name": "home-mesh",
            "topology": GroupTopology::Mesh,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let grp_id = grp_res["id"].as_str().unwrap().to_string();
    for aid in [&pc_join.primary_asset_id, &phone_join.primary_asset_id] {
        let r = client
            .post(format!("{base}/api/v1/groups/{grp_id}/assets"))
            .bearer_auth(&login.access_key)
            .json(&json!({ "asset_id": aid }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
    }

    // Create explicit node-to-node link rule
    let rule_res = client
        .post(format!("{base}/api/v1/rules"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "priority": 10,
            "src": { "type": "node", "id": phone_join.node_id },
            "dst": { "type": "node", "id": pc_join.node_id },
            "direction": "bidirectional",
            "caps": CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
            "effect": "allow",
        }))
        .send()
        .await
        .unwrap();
    assert!(rule_res.status().is_success());

    // Fetch /api/v1/topology
    let topo: Value = client
        .get(format!("{base}/api/v1/topology"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(topo["ok"], true);
    assert_eq!(topo["hub"]["domain_id"], "test.topo.local");
    assert_eq!(topo["control_plane"]["domain_id"], "test.topo.local");
    assert_eq!(topo["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(topo["services"].as_array().unwrap().len(), 1);
    assert_eq!(topo["groups"].as_array().unwrap().len(), 1);
    assert_eq!(topo["groups"][0]["topology"], "mesh");
    assert_eq!(topo["groups"][0]["asset_ids"].as_array().unwrap().len(), 2);
    assert_eq!(topo["rules"].as_array().unwrap().len(), 1);
    assert_eq!(topo["rules"][0]["src"]["type"], "node");
    assert_eq!(topo["rules"][0]["dst"]["type"], "node");

    server.shutdown();
}

#[tokio::test]
async fn asset_groups_full_crud_and_membership_lifecycle() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("test.groups.local").unwrap();
    let engine = ControlEngine::new(store);
    let (_acc, login) = engine.bootstrap_owner("admin", "secret123", now).unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.http_addr);
    let client = reqwest::Client::new();

    // 1. Create two groups (one organizational isolated, one mesh)
    let prod: Value = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "name": "生产环境",
            "topology": "isolated",
            "color": "blue",
            "description": "线上业务资产",
            "sort_order": 1,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prod_id = prod["id"].as_str().unwrap().to_string();
    assert_eq!(prod["name"], "生产环境");
    assert_eq!(prod["topology"], "isolated");
    assert_eq!(prod["color"], "blue");
    assert_eq!(prod["description"], "线上业务资产");
    assert_eq!(prod["sort_order"], 1);
    assert_eq!(prod["asset_count"], 0);

    // Duplicate name (case-insensitive / exact) must be rejected cleanly with 400
    let dup_resp = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "生产环境" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. Register an external asset directly into `prod_id`
    let ext1: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "ssh",
            "name": "prod-web-01",
            "target_host": "10.0.0.10",
            "target_port": 22,
            "group_ids": [prod_id],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ast1 = ext1["id"].as_str().unwrap().to_string();
    assert_eq!(ext1["group_ids"], json!([prod_id]));

    let ext2: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "mysql",
            "name": "prod-db-01",
            "target_host": "10.0.0.20",
            "target_port": 3306,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ast2 = ext2["id"].as_str().unwrap().to_string();

    // 3. Create a second group with initial member `ast2`
    let db_grp: Value = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "name": "数据库",
            "color": "emerald",
            "asset_ids": [ast2],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let db_grp_id = db_grp["id"].as_str().unwrap().to_string();
    assert_eq!(db_grp["asset_count"], 1);

    // 4. Batch attach both assets into `prod_id`
    let attach_res: Value = client
        .post(format!("{base}/api/v1/groups/{prod_id}/assets"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "asset_ids": [ast1, ast2] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(attach_res["ok"], true);
    assert_eq!(attach_res["attached"], 2);

    // 5. Rename & update group metadata via PATCH
    let updated: Value = client
        .patch(format!("{base}/api/v1/groups/{prod_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "name": "核心生产",
            "color": "rose",
            "description": "核心生产节点",
            "topology": "mesh",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["name"], "核心生产");
    assert_eq!(updated["color"], "rose");
    assert_eq!(updated["topology"], "mesh");
    assert_eq!(updated["asset_count"], 2);

    // 6. Verify GET /api/v1/groups lists both groups with exact memberships
    let list_groups: Value = client
        .get(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_groups["ok"], true);
    assert_eq!(list_groups["groups"].as_array().unwrap().len(), 2);

    // 7. Detach ast1 from prod_id
    let detach_res = client
        .delete(format!("{base}/api/v1/groups/{prod_id}/assets/{ast1}"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap();
    assert!(detach_res.status().is_success());

    // 8. Atomically replace ast1's groups via PUT /api/v1/assets/{id}/groups
    let set_res: Value = client
        .put(format!("{base}/api/v1/assets/{ast1}/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "group_ids": [db_grp_id] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_res["ok"], true);
    assert_eq!(set_res["groups"], json!(["数据库"]));

    // Verify GET /api/v1/assets reflects the exact group names
    let assets: Value = client
        .get(format!("{base}/api/v1/assets"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let a1 = assets
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == ast1)
        .unwrap();
    assert_eq!(a1["groups"], json!(["数据库"]));

    // 9. Delete `db_grp_id` -> group disappears, assets remain intact
    let del_res = client
        .delete(format!("{base}/api/v1/groups/{db_grp_id}"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap();
    assert!(del_res.status().is_success());

    let after_del: Value = client
        .get(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_del["groups"].as_array().unwrap().len(), 1);

    let assets_after: Value = client
        .get(format!("{base}/api/v1/assets"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assets_after.as_array().unwrap().len(), 2);

    server.shutdown();
}

#[tokio::test]
async fn tenant_isolation_rules_keys_audit_and_interconnect() {
    use astmora_control_proto::{
        AccessKeyKind, AssetKind, DenyCode, GroupTopology, JoinNodeRequest, LinkDestination,
        LinkDirection, LinkPrincipal, Platform, RuleEffect,
    };
    use astmora_control_server::ServerError;
    use astmora_identity::{Capability, CapabilitySet, NodeKeypair};

    let now = now_secs();
    let store = ControlStore::open_in_memory("test.tenant.local").unwrap();
    let engine = ControlEngine::new(store);
    let (alice, alice_login) = engine.bootstrap_owner("alice", "alice-pass", now).unwrap();
    let (bob, bob_login) = engine.bootstrap_owner("bob", "bob-pass", now).unwrap();

    // Join one node for Alice and one node for Bob.
    let (_, alice_join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &alice.id,
            "alice-join",
            None,
            None,
            &Capability::all(),
            Some(5),
            None,
            now,
        )
        .unwrap();
    let (_, bob_join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &bob.id,
            "bob-join",
            None,
            None,
            &Capability::all(),
            Some(5),
            None,
            now,
        )
        .unwrap();

    let alice_kp = NodeKeypair::generate();
    let bob_kp = NodeKeypair::generate();
    let alice_node = engine
        .join_node(
            &JoinNodeRequest {
                join_key: alice_join_key,
                ed25519_pub: alice_kp.ed25519_public(),
                x25519_pub: alice_kp.x25519_public(),
                name: "alice-pc".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();
    let bob_node = engine
        .join_node(
            &JoinNodeRequest {
                join_key: bob_join_key,
                ed25519_pub: bob_kp.ed25519_public(),
                x25519_pub: bob_kp.x25519_public(),
                name: "bob-pc".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();

    let bob_group = engine
        .create_group(
            &bob.id,
            "bob-private-group",
            GroupTopology::Isolated,
            &Capability::all(),
            now,
        )
        .unwrap();

    // ensure_controller_node must reject cross-account node reuse and disabled nodes.
    let cross_ctrl = engine.store().ensure_controller_node(
        bob_kp.ed25519_public(),
        bob_kp.x25519_public(),
        &alice.id,
        "spoof",
        Platform::Linux,
        now,
    );
    assert!(matches!(
        cross_ctrl,
        Err(ServerError::AccessDenied {
            code: DenyCode::Unauthorized,
            ..
        })
    ));

    let disabled_kp = NodeKeypair::generate();
    let disabled_node = engine
        .store()
        .insert_node(
            disabled_kp.ed25519_public(),
            disabled_kp.x25519_public(),
            &alice.id,
            "disabled-ctrl",
            Platform::Linux,
            now,
        )
        .unwrap();
    engine
        .store()
        .set_node_status(&disabled_node.id, "disabled")
        .unwrap();
    let disabled_ctrl = engine.store().ensure_controller_node(
        disabled_kp.ed25519_public(),
        disabled_kp.x25519_public(),
        &alice.id,
        "disabled-ctrl",
        Platform::Linux,
        now,
    );
    assert!(matches!(disabled_ctrl, Err(ServerError::NodeDisabled(_))));

    // Even if a cross-account link rule exists in DB directly, authorize_node_interconnect MUST deny!
    engine
        .add_link_rule(
            1,
            LinkPrincipal::Node(alice_node.node_id),
            LinkDestination::Node(bob_node.node_id),
            LinkDirection::Bidirectional,
            Capability::all(),
            vec![],
            RuleEffect::Allow,
        )
        .unwrap();
    let cross_grant = engine.authorize_node_interconnect(
        alice_node.node_id,
        bob_node.node_id,
        None,
        &CapabilitySet::from_iter([Capability::Tun]),
        &[],
        0x1111,
        now,
    );
    assert!(matches!(
        cross_grant,
        Err(ServerError::AccessDenied {
            code: DenyCode::Unauthorized,
            ..
        })
    ));

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.http_addr);
    let client = reqwest::Client::new();

    // 1. Alice cannot create link rules referencing Bob's node, asset, or group.
    for dst in [
        json!({ "type": "node", "id": bob_node.node_id }),
        json!({ "type": "asset", "id": bob_node.primary_asset_id }),
        json!({ "type": "group", "id": bob_group.id }),
    ] {
        let resp = client
            .post(format!("{base}/api/v1/rules"))
            .bearer_auth(&alice_login.access_key)
            .json(&json!({
                "src": { "type": "node", "id": alice_node.node_id },
                "dst": dst,
                "caps": CapabilitySet::from_iter([Capability::Tun]),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 403);
    }

    // 2. Alice cannot revoke Bob's access key; Bob's key continues working.
    let revoke_bob = client
        .post(format!("{base}/api/v1/keys/{}/revoke", bob_login.key_id))
        .bearer_auth(&alice_login.access_key)
        .json(&json!({ "reason": "malicious cross-tenant revoke" }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_bob.status().as_u16(), 404);
    let bob_still_ok = client
        .get(format!("{base}/api/v1/assets"))
        .bearer_auth(&bob_login.access_key)
        .send()
        .await
        .unwrap();
    assert!(bob_still_ok.status().is_success());

    // 3. Audit log listing is strictly scoped to the authenticated account.
    let alice_audit: Vec<Value> = client
        .get(format!("{base}/api/v1/audit"))
        .bearer_auth(&alice_login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_audit: Vec<Value> = client
        .get(format!("{base}/api/v1/audit"))
        .bearer_auth(&bob_login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!alice_audit.is_empty());
    assert!(!bob_audit.is_empty());
    assert!(
        alice_audit
            .iter()
            .all(|r| r["actor_id"].as_str() != Some(bob.id.as_str())),
        "Alice's audit log leaked Bob's events: {alice_audit:?}"
    );
    assert!(
        bob_audit
            .iter()
            .all(|r| r["actor_id"].as_str() != Some(alice.id.as_str())),
        "Bob's audit log leaked Alice's events: {bob_audit:?}"
    );

    server.shutdown();
}

#[tokio::test]
async fn ws_auth_join_reject_duplicate_auth_share_catalog_conn_id_and_relay_renew() {
    use astmora_control_proto::{
        AccessKeyKind, AssetKind, ClientToServer, DenyCode, EndpointCandidate, EndpointKind,
        GroupTopology, JoinNodeRequest, Platform, ServerToClient, WS_AUTH_SIGN_DOMAIN,
        ws_auth_challenge,
    };
    use astmora_identity::{Capability, CapabilitySet, NodeKeypair};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message as TungMsg;

    let now = now_secs();
    let store = ControlStore::open_in_memory("test.ws.sec.local").unwrap();
    let engine = ControlEngine::new(store);
    let (alice, alice_login) = engine.bootstrap_owner("alice", "pass-alice", now).unwrap();
    let (bob, _bob_login) = engine.bootstrap_owner("bob", "pass-bob", now).unwrap();

    let (_, alice_join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &alice.id,
            "alice-join",
            None,
            None,
            &Capability::all(),
            Some(10),
            None,
            now,
        )
        .unwrap();
    let (_, bob_join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &bob.id,
            "bob-join",
            None,
            None,
            &Capability::all(),
            Some(5),
            None,
            now,
        )
        .unwrap();

    let n1_kp = NodeKeypair::generate();
    let n2_kp = NodeKeypair::generate();
    let n3_kp = NodeKeypair::generate();
    let bob_kp = NodeKeypair::generate();

    let n1 = engine
        .join_node(
            &JoinNodeRequest {
                join_key: alice_join_key.clone(),
                ed25519_pub: n1_kp.ed25519_public(),
                x25519_pub: n1_kp.x25519_public(),
                name: "alice-n1".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();
    let n2 = engine
        .join_node(
            &JoinNodeRequest {
                join_key: alice_join_key.clone(),
                ed25519_pub: n2_kp.ed25519_public(),
                x25519_pub: n2_kp.x25519_public(),
                name: "alice-n2".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();
    let n3 = engine
        .join_node(
            &JoinNodeRequest {
                join_key: alice_join_key.clone(),
                ed25519_pub: n3_kp.ed25519_public(),
                x25519_pub: n3_kp.x25519_public(),
                name: "alice-n3".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();
    let bob_n = engine
        .join_node(
            &JoinNodeRequest {
                join_key: bob_join_key,
                ed25519_pub: bob_kp.ed25519_public(),
                x25519_pub: bob_kp.x25519_public(),
                name: "bob-n1".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();

    // Put n1 & n2 in a mesh group, leave n3 isolated.
    let mesh = engine
        .create_group(
            &alice.id,
            "personal-mesh",
            GroupTopology::Mesh,
            &Capability::all(),
            now,
        )
        .unwrap();
    engine
        .attach_asset_to_group(&mesh.id, &n1.primary_asset_id, &Capability::all())
        .unwrap();
    engine
        .attach_asset_to_group(&mesh.id, &n2.primary_asset_id, &Capability::all())
        .unwrap();

    // Create a Share key scoped ONLY to n1.
    let (_, share_key) = engine
        .create_access_key(
            AccessKeyKind::Share,
            &alice.id,
            "share-n1-only",
            None,
            Some(&[n1.primary_asset_id.clone()]),
            &CapabilitySet::from_iter([Capability::Observe]),
            None,
            None,
            now,
        )
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let ws_url = format!("ws://{}/ws/v1/control", server.http_addr);
    let base = format!("http://{}", server.http_addr);

    let make_auth = |kp: &NodeKeypair, access_key: Option<String>| {
        let ts = now_secs();
        let nid = kp.node_id();
        let sig = kp.sign(WS_AUTH_SIGN_DOMAIN, &ws_auth_challenge(&nid, ts));
        ClientToServer::Authenticate {
            node_id: nid,
            ed25519_pub: kp.ed25519_public(),
            x25519_pub: kp.x25519_public(),
            access_key,
            timestamp: ts,
            signature_b64: B64.encode(sig),
        }
    };

    async fn recv_msg(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> ServerToClient {
        let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("ws recv timeout")
            .expect("ws stream ended")
            .expect("ws frame err");
        let TungMsg::Text(t) = frame else {
            panic!("expected text frame, got {frame:?}");
        };
        serde_json::from_str(&t).unwrap()
    }

    // 1. WS Authenticate MUST reject AccessKeyKind::Join.
    {
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        let ctrl_kp = NodeKeypair::generate();
        ws.send(TungMsg::Text(
            serde_json::to_string(&make_auth(&ctrl_kp, Some(alice_join_key.clone()))).unwrap(),
        ))
        .await
        .unwrap();
        let resp = recv_msg(&mut ws).await;
        assert!(
            matches!(
                resp,
                ServerToClient::ConnectDeny {
                    code: DenyCode::InvalidAccessKey,
                    ..
                }
            ),
            "expected Join key to be denied on WS Authenticate, got {resp:?}"
        );
    }

    // 2. Share key WS receives ONLY covered assets on initial snapshot & Heartbeat,
    //    and RenewRelayTicket rejects nodes outside share scope!
    {
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        let share_kp = NodeKeypair::generate();
        ws.send(TungMsg::Text(
            serde_json::to_string(&make_auth(&share_kp, Some(share_key.clone()))).unwrap(),
        ))
        .await
        .unwrap();
        assert!(matches!(
            recv_msg(&mut ws).await,
            ServerToClient::Authenticated { .. }
        ));
        let snap = recv_msg(&mut ws).await;
        match snap {
            ServerToClient::AssetCatalogSnapshot { assets } => {
                assert_eq!(assets.len(), 1, "share key leaked extra assets: {assets:?}");
                assert_eq!(assets[0].id, n1.primary_asset_id);
            }
            other => panic!("expected AssetCatalogSnapshot, got {other:?}"),
        }

        // Duplicate Authenticate on same WS connection must be rejected with ConnectDeny.
        ws.send(TungMsg::Text(
            serde_json::to_string(&make_auth(&n2_kp, None)).unwrap(),
        ))
        .await
        .unwrap();
        let dup_resp = recv_msg(&mut ws).await;
        assert!(matches!(
            dup_resp,
            ServerToClient::ConnectDeny {
                code: DenyCode::Unauthorized,
                ..
            }
        ));

        // RenewRelayTicket for uncovered node n2 must be rejected with ScopeRestricted.
        ws.send(TungMsg::Text(
            serde_json::to_string(&ClientToServer::RenewRelayTicket {
                request_id: "rr-scope".into(),
                session_id: 42,
                dst_node_id: n2.node_id,
            })
            .unwrap(),
        ))
        .await
        .unwrap();
        let rr_deny = recv_msg(&mut ws).await;
        assert!(
            matches!(
                rr_deny,
                ServerToClient::ConnectDeny {
                    code: DenyCode::ScopeRestricted,
                    ..
                }
            ),
            "expected ScopeRestricted for out-of-scope Share renew, got {rr_deny:?}"
        );

        // RenewRelayTicket for covered node n1 must succeed.
        ws.send(TungMsg::Text(
            serde_json::to_string(&ClientToServer::RenewRelayTicket {
                request_id: "rr-ok".into(),
                session_id: 43,
                dst_node_id: n1.node_id,
            })
            .unwrap(),
        ))
        .await
        .unwrap();
        let rr_ok = recv_msg(&mut ws).await;
        assert!(matches!(
            rr_ok,
            ServerToClient::RenewRelayTicketResponse { .. }
        ));
    }

    // 3. Node WS tests: RenewRelayTicket isolation + conn_id enforcement on Heartbeat /
    //    AcpCatalogUpdate / ConsoleInvokeResult.
    {
        let (mut ws_old, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        ws_old
            .send(TungMsg::Text(
                serde_json::to_string(&make_auth(&n1_kp, None)).unwrap(),
            ))
            .await
            .unwrap();
        assert!(matches!(
            recv_msg(&mut ws_old).await,
            ServerToClient::Authenticated { .. }
        ));
        let _ = recv_msg(&mut ws_old).await; // initial catalog

        // Supersede n1 with a second WS connection.
        let (mut ws_new, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        ws_new
            .send(TungMsg::Text(
                serde_json::to_string(&make_auth(&n1_kp, None)).unwrap(),
            ))
            .await
            .unwrap();
        assert!(matches!(
            recv_msg(&mut ws_new).await,
            ServerToClient::Authenticated { .. }
        ));
        let _ = recv_msg(&mut ws_new).await; // initial catalog

        // ws_new registers real endpoint & ACP catalog.
        let real_ep: std::net::SocketAddr = "198.51.100.10:51000".parse().unwrap();
        ws_new
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::Heartbeat {
                    endpoints: vec![EndpointCandidate {
                        addr: real_ep,
                        kind: EndpointKind::PublicIpv4,
                    }],
                    active_sessions: 0,
                    actions: vec![],
                    advertise_exit: None,
                    advertise_routes: None,
                    acp_agents: vec![json!({ "id": "real-agent" })],
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        // Superseded ws_old tries to clobber endpoints and acp_agents!
        let stale_ep: std::net::SocketAddr = "203.0.113.99:59999".parse().unwrap();
        ws_old
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::Heartbeat {
                    endpoints: vec![EndpointCandidate {
                        addr: stale_ep,
                        kind: EndpointKind::PublicIpv4,
                    }],
                    active_sessions: 0,
                    actions: vec![],
                    advertise_exit: None,
                    advertise_routes: None,
                    acp_agents: vec![json!({ "id": "stale-agent" })],
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        ws_old
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::AcpCatalogUpdate {
                    acp_agents: vec![json!({ "id": "clobbered-agent" })],
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        // Verify ws_new's endpoints were NOT clobbered!
        let eps = server.hub.get_node_endpoints(&n1.node_id);
        assert_eq!(eps.len(), 1);
        assert_eq!(eps[0].addr, real_ep);

        // Verify ACP agents were NOT clobbered!
        let http = reqwest::Client::new();
        let acp_list: Value = http
            .get(format!("{base}/api/v1/assets/{}/acp/agents", n1.primary_asset_id))
            .bearer_auth(&alice_login.access_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(acp_list["agents"][0]["id"], "real-agent");

        // Verify superseded ws_old CANNOT spoof ConsoleInvokeResult for ws_new!
        let invoke_client = http.clone();
        let invoke_url = format!("{base}/api/v1/assets/{}/invoke", n1.primary_asset_id);
        let invoke_key = alice_login.access_key.clone();
        let invoke_fut = tokio::spawn(async move {
            invoke_client
                .post(invoke_url)
                .bearer_auth(invoke_key)
                .json(&json!({ "action": "node.status", "timeout_ms": 4000 }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        });

        // Read ConsoleInvoke on ws_new to get request_id.
        let req_id = loop {
            match recv_msg(&mut ws_new).await {
                ServerToClient::ConsoleInvoke { request_id, .. } => break request_id,
                _ => continue,
            }
        };

        // Superseded ws_old tries to spoof a reply with the exact request_id!
        ws_old
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::ConsoleInvokeResult {
                    request_id: req_id.clone(),
                    response: astmora_control_proto::ActionInvokeResponse {
                        request_id: req_id.clone(),
                        ok: true,
                        result: Some(json!({ "spoofed": true })),
                        error: None,
                        duration_ms: 1,
                    },
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Now real ws_new sends the genuine response.
        ws_new
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::ConsoleInvokeResult {
                    request_id: req_id.clone(),
                    response: astmora_control_proto::ActionInvokeResponse {
                        request_id: req_id.clone(),
                        ok: true,
                        result: Some(json!({ "genuine": true })),
                        error: None,
                        duration_ms: 2,
                    },
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        let invoke_resp = invoke_fut.await.unwrap();
        assert_eq!(invoke_resp["result"]["genuine"], true);
        assert!(invoke_resp["result"].get("spoofed").is_none());

        // RenewRelayTicket checks on ws_new (n1):
        // a) Cross-account bob_n -> Unauthorized
        ws_new
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::RenewRelayTicket {
                    request_id: "rr-cross".into(),
                    session_id: 100,
                    dst_node_id: bob_n.node_id,
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        let r_cross = loop {
            match recv_msg(&mut ws_new).await {
                m @ ServerToClient::ConnectDeny { .. } => break m,
                _ => continue,
            }
        };
        assert!(matches!(
            r_cross,
            ServerToClient::ConnectDeny {
                code: DenyCode::Unauthorized,
                ..
            }
        ));

        // b) Same-account unlinked n3 -> NoMatchingRule
        ws_new
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::RenewRelayTicket {
                    request_id: "rr-unlinked".into(),
                    session_id: 101,
                    dst_node_id: n3.node_id,
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        let r_unlinked = loop {
            match recv_msg(&mut ws_new).await {
                m @ ServerToClient::ConnectDeny { .. } => break m,
                _ => continue,
            }
        };
        assert!(matches!(
            r_unlinked,
            ServerToClient::ConnectDeny {
                code: DenyCode::NoMatchingRule,
                ..
            }
        ));

        // c) Same-account mesh peer n2 -> RenewRelayTicketResponse succeeds!
        ws_new
            .send(TungMsg::Text(
                serde_json::to_string(&ClientToServer::RenewRelayTicket {
                    request_id: "rr-mesh".into(),
                    session_id: 102,
                    dst_node_id: n2.node_id,
                })
                .unwrap(),
            ))
            .await
            .unwrap();
        let r_mesh = loop {
            match recv_msg(&mut ws_new).await {
                m @ ServerToClient::RenewRelayTicketResponse { .. } => break m,
                _ => continue,
            }
        };
        assert!(matches!(
            r_mesh,
            ServerToClient::RenewRelayTicketResponse { .. }
        ));
    }

    server.shutdown();
}

#[tokio::test]
async fn acp_ws_turn_id_collision_ownership_and_pruning() {
    use astmora_control_proto::{
        AccessKeyKind, AssetKind, ClientToServer, JoinNodeRequest, Platform, ServerToClient,
        WS_AUTH_SIGN_DOMAIN, ws_auth_challenge,
    };
    use astmora_identity::{Capability, NodeKeypair};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message as TungMsg;

    let now = now_secs();
    let store = ControlStore::open_in_memory("test.acp.ws.local").unwrap();
    let engine = ControlEngine::new(store);
    let (acc, login) = engine.bootstrap_owner("admin", "pass-acp", now).unwrap();
    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &acc.id,
            "acp-join",
            None,
            None,
            &Capability::all(),
            Some(5),
            None,
            now,
        )
        .unwrap();
    let node_kp = NodeKeypair::generate();
    let joined = engine
        .join_node(
            &JoinNodeRequest {
                join_key,
                ed25519_pub: node_kp.ed25519_public(),
                x25519_pub: node_kp.x25519_public(),
                name: "acp-host".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let ctrl_ws_url = format!("ws://{}/ws/v1/control", server.http_addr);
    let acp_ws_url = format!(
        "ws://{}/ws/v1/assets/{}/acp?token={}",
        server.http_addr, joined.primary_asset_id, login.access_key
    );

    // Connect & authenticate host node.
    let (mut node_ws, _) = tokio_tungstenite::connect_async(&ctrl_ws_url).await.unwrap();
    let ts = now_secs();
    let nid = node_kp.node_id();
    let sig = node_kp.sign(WS_AUTH_SIGN_DOMAIN, &ws_auth_challenge(&nid, ts));
    node_ws
        .send(TungMsg::Text(
            serde_json::to_string(&ClientToServer::Authenticate {
                node_id: nid,
                ed25519_pub: node_kp.ed25519_public(),
                x25519_pub: node_kp.x25519_public(),
                access_key: None,
                timestamp: ts,
                signature_b64: B64.encode(sig),
            })
            .unwrap(),
        ))
        .await
        .unwrap();
    // Drain Authenticated + AssetCatalogSnapshot.
    for _ in 0..2 {
        let _ = tokio::time::timeout(Duration::from_secs(2), node_ws.next())
            .await
            .unwrap();
    }

    async fn recv_json(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Value {
        let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("acp ws timeout")
            .expect("acp ws closed")
            .expect("acp ws err");
        let TungMsg::Text(t) = frame else {
            panic!("expected text frame");
        };
        serde_json::from_str(&t).unwrap()
    }

    let (mut c1, _) = tokio_tungstenite::connect_async(&acp_ws_url).await.unwrap();
    let (mut c2, _) = tokio_tungstenite::connect_async(&acp_ws_url).await.unwrap();
    assert_eq!(recv_json(&mut c1).await["type"], "ready");
    assert_eq!(recv_json(&mut c2).await["type"], "ready");

    // Client 1 starts turn "turn-shared".
    c1.send(TungMsg::Text(
        json!({ "type": "acp_turn_start", "turnId": "turn-shared", "request": { "acp_agent": "codex" } })
            .to_string(),
    ))
    .await
    .unwrap();
    let node_frame = tokio::time::timeout(Duration::from_secs(2), node_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let TungMsg::Text(t) = node_frame else { panic!() };
    let start_msg: ServerToClient = serde_json::from_str(&t).unwrap();
    assert!(matches!(
        start_msg,
        ServerToClient::AcpTurnStart { ref turn_id, .. } if turn_id == "turn-shared"
    ));

    // Client 2 tries to hijack the same turnId -> MUST be rejected cleanly!
    c2.send(TungMsg::Text(
        json!({ "type": "acp_turn_start", "turnId": "turn-shared", "request": { "acp_agent": "codex" } })
            .to_string(),
    ))
    .await
    .unwrap();
    let collide_resp = recv_json(&mut c2).await;
    assert_eq!(collide_resp["type"], "acp_turn_done");
    assert_eq!(collide_resp["ok"], false);
    assert_eq!(collide_resp["turnId"], "turn-shared");

    // Client 2 tries to cancel Client 1's turn and disconnects -> MUST NOT cancel Client 1's turn!
    c2.send(TungMsg::Text(
        json!({ "type": "acp_turn_cancel", "turnId": "turn-shared" }).to_string(),
    ))
    .await
    .unwrap();
    let _ = c2.close(None).await;
    drop(c2);
    // Node must NOT receive AcpTurnCancel.
    assert!(
        tokio::time::timeout(Duration::from_millis(150), node_ws.next())
            .await
            .is_err(),
        "node should NOT receive AcpTurnCancel from non-owner client"
    );

    // Host node completes the turn -> Client 1 receives acp_turn_done AND turn is pruned!
    node_ws
        .send(TungMsg::Text(
            serde_json::to_string(&ClientToServer::AcpTurnDone {
                turn_id: "turn-shared".into(),
                ok: true,
                outcome: Some(json!({ "done": 1 })),
                error: None,
                acp_agents: vec![],
            })
            .unwrap(),
        ))
        .await
        .unwrap();
    let done1 = recv_json(&mut c1).await;
    assert_eq!(done1["type"], "acp_turn_done");
    assert_eq!(done1["ok"], true);
    assert_eq!(done1["turnId"], "turn-shared");

    // Yield briefly so handle_asset_acp_ws processes done_rx pruning, then disconnect c1:
    // node must NOT receive a spurious AcpTurnCancel for the already-finished turn!
    tokio::time::sleep(Duration::from_millis(80)).await;
    let _ = c1.close(None).await;
    drop(c1);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), node_ws.next())
            .await
            .is_err(),
        "pruned completed turn must NOT emit AcpTurnCancel on client disconnect"
    );

    server.shutdown();
}

#[tokio::test]
async fn asset_grouping_integrity_protection_reserved_names_atomic_delete_and_slash_ref() {
    use astmora_control_proto::{AccessKeyKind, GroupTopology};
    use astmora_identity::{Capability, CapabilitySet};
    use astmora_ops::OpsBackend;

    let now = now_secs();
    let store = ControlStore::open_in_memory("test.grp.integrity.local").unwrap();
    let engine = ControlEngine::new(store);
    let (_acc, login) = engine.bootstrap_owner("admin", "grp-pass", now).unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.http_addr);
    let client = reqwest::Client::new();

    // 1. Reserved virtual group names rejected on create (case-insensitive).
    for reserved in [
        "默认分组",
        "default",
        "DEFAULT",
        "ungrouped",
        "UnGrouped",
        "未分组",
        "all",
        "ALL",
        "全部资产",
        "全部分组",
    ] {
        let resp = client
            .post(format!("{base}/api/v1/groups"))
            .bearer_auth(&login.access_key)
            .json(&json!({ "name": reserved }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            400,
            "reserved name `{reserved}` must be rejected with 400"
        );
    }

    // 2. Protect `personal-mesh`: cannot create with isolated, cannot delete, cannot rename,
    //    cannot change topology away from mesh, CAN update color/description.
    let bad_pm = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "personal-mesh", "topology": "isolated" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_pm.status().as_u16(), 400);

    let pm: Value = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "Personal-Mesh", "topology": "mesh" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pm_id = pm["id"].as_str().unwrap().to_string();

    let del_pm = client
        .delete(format!("{base}/api/v1/groups/{pm_id}"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(del_pm.status().as_u16(), 400);

    let rename_pm = client
        .patch(format!("{base}/api/v1/groups/{pm_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "other-mesh" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rename_pm.status().as_u16(), 400);

    let downgrade_pm = client
        .patch(format!("{base}/api/v1/groups/{pm_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "topology": "isolated" }))
        .send()
        .await
        .unwrap();
    assert_eq!(downgrade_pm.status().as_u16(), 400);

    let meta_pm = client
        .patch(format!("{base}/api/v1/groups/{pm_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "color": "cyan", "description": "我的设备互联" }))
        .send()
        .await
        .unwrap();
    assert!(meta_pm.status().is_success());

    // 3. Invalid asset_ids on create_group & invalid group_ids on register_external_asset
    //    must NOT leave orphan groups or assets!
    let bad_grp = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "orphan-candidate", "asset_ids": ["ast_nonexistent"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_grp.status().as_u16(), 404);
    let groups_now: Value = client
        .get(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !groups_now["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "orphan-candidate"),
        "invalid asset_ids left orphan group!"
    );

    let bad_asset = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "ssh",
            "name": "orphan-asset",
            "target_host": "10.0.0.1",
            "target_port": 22,
            "group_ids": ["grp_nonexistent"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_asset.status().as_u16(), 404);
    let assets_now: Value = client
        .get(format!("{base}/api/v1/assets"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        assets_now.as_array().unwrap().is_empty(),
        "invalid group_ids left orphan asset!"
    );

    // 4. Create a normal group with `/` in its name + asset inside it, verify ops_bridge
    //    `resolve_asset_by_ref` resolves `prod/cn-east/web-01` via `rsplit_once('/')`!
    let slash_grp: Value = client
        .post(format!("{base}/api/v1/groups"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "prod/cn-east", "topology": GroupTopology::Isolated }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let slash_grp_id = slash_grp["id"].as_str().unwrap().to_string();

    // Also cannot rename slash_grp to a reserved virtual group name.
    let bad_rename = client
        .patch(format!("{base}/api/v1/groups/{slash_grp_id}"))
        .bearer_auth(&login.access_key)
        .json(&json!({ "name": "默认分组" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_rename.status().as_u16(), 400);

    let web_ast: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": "ssh",
            "name": "web-01",
            "target_host": "10.0.1.10",
            "target_port": 22,
            "group_ids": [slash_grp_id],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let web_ast_id = web_ast["id"].as_str().unwrap().to_string();

    let resolved = server
        .hub
        .resolve_asset_by_ref(&login.access_key, "prod/cn-east/web-01")
        .await
        .unwrap();
    assert_eq!(resolved.id, web_ast_id);

    // 5. Deleting a group atomically revokes scoped access keys AND cleans up orphaned
    //    `ops_policy_rules` and `link_rules`!
    let scoped_login_key: Value = client
        .post(format!("{base}/api/v1/keys"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": AccessKeyKind::Login,
            "label": "group-scoped-login",
            "scope_group_id": slash_grp_id,
            "caps_mask": CapabilitySet::from_iter([Capability::Observe]),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let scoped_login_raw = scoped_login_key["access_key"].as_str().unwrap().to_string();

    let scoped_share_key: Value = client
        .post(format!("{base}/api/v1/keys"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "kind": AccessKeyKind::Share,
            "label": "group-scoped-share",
            "scope_group_id": slash_grp_id,
            "caps_mask": CapabilitySet::from_iter([Capability::Observe]),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let scoped_share_raw = scoped_share_key["access_key"].as_str().unwrap().to_string();

    // Verify scoped keys work before group deletion.
    assert!(
        client
            .get(format!("{base}/api/v1/assets"))
            .bearer_auth(&scoped_login_raw)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        client
            .get(format!("{base}/api/v1/assets"))
            .bearer_auth(&scoped_share_raw)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    // Attach a group-scoped ops policy rule and a group-scoped link rule.
    let pol_res = client
        .post(format!("{base}/api/v1/ops/policies"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "scopeKind": "group",
            "target": slash_grp_id,
            "type": "ssh",
            "effect": "deny",
            "pattern": "systemctl *",
        }))
        .send()
        .await
        .unwrap();
    assert!(
        pol_res.status().is_success(),
        "creating group ops policy failed: {} {}",
        pol_res.status(),
        pol_res.text().await.unwrap_or_default()
    );

    let lr_res = client
        .post(format!("{base}/api/v1/rules"))
        .bearer_auth(&login.access_key)
        .json(&json!({
            "src": { "type": "group", "id": slash_grp_id },
            "dst": { "type": "asset", "id": web_ast_id },
            "caps": CapabilitySet::from_iter([Capability::Observe]),
        }))
        .send()
        .await
        .unwrap();
    assert!(lr_res.status().is_success());

    // Delete `slash_grp_id`!
    let del_resp: Value = client
        .delete(format!("{base}/api/v1/groups/{slash_grp_id}"))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_resp["ok"], true);
    assert_eq!(del_resp["revoked_keys"], 2);

    // Both group-scoped keys MUST now be revoked (401) — zero ON DELETE SET NULL escalation!
    assert_eq!(
        client
            .get(format!("{base}/api/v1/assets"))
            .bearer_auth(&scoped_login_raw)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/assets"))
            .bearer_auth(&scoped_share_raw)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );

    // Orphaned ops_policy_rules and link_rules referencing the deleted group MUST be gone!
    let remaining_pols = server
        .hub
        .engine()
        .store()
        .list_ops_policy_rules(&login.account_id, Some("group"), Some(&slash_grp_id), None)
        .unwrap();
    assert!(remaining_pols.is_empty());
    let remaining_rules = server
        .hub
        .engine()
        .store()
        .list_enabled_link_rules()
        .unwrap();
    assert!(remaining_rules.is_empty());

    server.shutdown();
}

#[tokio::test]
async fn asset_update_and_delete_crud_and_online_guards() {
    use astmora_control_proto::{
        AccessKeyKind, AssetKind, ClientToServer, JoinNodeRequest, Platform, WS_AUTH_SIGN_DOMAIN,
        ws_auth_challenge,
    };
    use astmora_identity::{Capability, NodeKeypair};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message as TungMsg;

    let now = now_secs();
    let store = ControlStore::open_in_memory("test.asset.crud.local").unwrap();
    let engine = ControlEngine::new(store);
    let (alice, alice_login) = engine.bootstrap_owner("alice", "pass-a", now).unwrap();
    let (_bob, bob_login) = engine.bootstrap_owner("bob", "pass-b", now).unwrap();

    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &alice.id,
            "crud-join",
            None,
            None,
            &Capability::all(),
            Some(5),
            None,
            now,
        )
        .unwrap();

    let node_kp = NodeKeypair::generate();
    let joined = engine
        .join_node(
            &JoinNodeRequest {
                join_key,
                ed25519_pub: node_kp.ed25519_public(),
                x25519_pub: node_kp.x25519_public(),
                name: "dev-box".into(),
                asset_kind: AssetKind::Desktop,
                platform: Platform::Linux,
                actions: vec![],
            },
            now,
        )
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let base = format!("http://{}", server.http_addr);
    let client = reqwest::Client::new();

    // 1. Register an external SSH asset.
    let ext: Value = client
        .post(format!("{base}/api/v1/assets/external"))
        .bearer_auth(&alice_login.access_key)
        .json(&json!({
            "kind": "ssh",
            "name": "prod-ssh",
            "alias": "old-alias",
            "target_host": "10.0.0.5",
            "target_port": 22,
            "tags": ["prod"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ext_id = ext["id"].as_str().unwrap().to_string();

    // 2. Bob cannot PATCH or DELETE Alice's assets (404 tenant isolation).
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/assets/{ext_id}"))
            .bearer_auth(&bob_login.access_key)
            .json(&json!({ "name": "hacked" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        client
            .delete(format!("{base}/api/v1/assets/{ext_id}"))
            .bearer_auth(&bob_login.access_key)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );

    // 3. Alice PATCHes external asset name, alias, tags, target_host & target_port.
    let patched: Value = client
        .patch(format!("{base}/api/v1/assets/{ext_id}"))
        .bearer_auth(&alice_login.access_key)
        .json(&json!({
            "name": "prod-ssh-renamed",
            "alias": "edge-bastion",
            "tags": ["Prod", "prod", "bastion", "  "],
            "target_host": "10.0.0.99",
            "target_port": 2222
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["ok"], true);
    assert_eq!(patched["asset"]["name"], "prod-ssh-renamed");
    assert_eq!(patched["asset"]["alias"], "edge-bastion");
    assert_eq!(patched["asset"]["target_host"], "10.0.0.99");
    assert_eq!(patched["asset"]["target_port"], 2222);
    assert_eq!(patched["asset"]["tags"], json!(["Prod", "bastion"]));

    // 4. Primary node PATCH updates BOTH asset.name and nodes.name, but rejects target_host/port.
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/assets/{}", joined.primary_asset_id))
            .bearer_auth(&alice_login.access_key)
            .json(&json!({ "target_host": "1.2.3.4" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );
    let patched_primary: Value = client
        .patch(format!("{base}/api/v1/assets/{}", joined.primary_asset_id))
        .bearer_auth(&alice_login.access_key)
        .json(&json!({ "name": "studio-linux", "alias": "主力机", "tags": ["office"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched_primary["ok"], true);
    assert_eq!(patched_primary["asset"]["name"], "studio-linux");
    let node_rec = server
        .hub
        .engine()
        .store()
        .get_node(&joined.node_id)
        .unwrap()
        .unwrap();
    assert_eq!(node_rec.name, "studio-linux");

    // 5. Deleting external asset succeeds and removes it from catalog.
    let del_ext: Value = client
        .delete(format!("{base}/api/v1/assets/{ext_id}"))
        .bearer_auth(&alice_login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_ext["ok"], true);
    assert_eq!(del_ext["deleted_asset_id"], ext_id);

    // 6. Connect primary node online via WS -> DELETE without force returns 409 Conflict!
    let ctrl_ws_url = format!("ws://{}/ws/v1/control", server.http_addr);
    let (mut node_ws, _) = tokio_tungstenite::connect_async(&ctrl_ws_url).await.unwrap();
    let ts = now_secs();
    let nid = node_kp.node_id();
    let sig = node_kp.sign(WS_AUTH_SIGN_DOMAIN, &ws_auth_challenge(&nid, ts));
    node_ws
        .send(TungMsg::Text(
            serde_json::to_string(&ClientToServer::Authenticate {
                node_id: nid,
                ed25519_pub: node_kp.ed25519_public(),
                x25519_pub: node_kp.x25519_public(),
                access_key: None,
                timestamp: ts,
                signature_b64: B64.encode(sig),
            })
            .unwrap(),
        ))
        .await
        .unwrap();
    for _ in 0..2 {
        let _ = tokio::time::timeout(Duration::from_secs(2), node_ws.next())
            .await
            .unwrap();
    }

    let conflict_resp = client
        .delete(format!("{base}/api/v1/assets/{}", joined.primary_asset_id))
        .bearer_auth(&alice_login.access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status().as_u16(), 409);

    // 7. DELETE with ?force=true succeeds, deletes both asset and node, and evicts online session!
    let force_resp = client
        .delete(format!(
            "{base}/api/v1/assets/{}?force=true",
            joined.primary_asset_id
        ))
        .bearer_auth(&alice_login.access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(force_resp.status().as_u16(), 200);
    let force_json: Value = force_resp.json().await.unwrap();
    assert_eq!(force_json["ok"], true);
    assert_eq!(force_json["deleted_node_id"], joined.node_id.to_string());
    assert!(!server.hub.is_node_online(&joined.node_id));
    assert!(
        server
            .hub
            .engine()
            .store()
            .get_node(&joined.node_id)
            .unwrap()
            .is_none()
    );
    assert!(
        server
            .hub
            .engine()
            .store()
            .get_asset(&joined.primary_asset_id)
            .unwrap()
            .is_none()
    );

    server.shutdown();
}
