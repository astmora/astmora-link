//! End-to-end verification of Unified Server Cluster HA (Control Plane Active/Standby failover,
//! SQLite `VACUUM INTO` hot-sync, split-brain 503 fencing, and zero-data-loss primary recovery).

use astmora_control_server::{ClusterConfig, ControlEngine, ControlStore, RunningServer};
use serde_json::{Value, json};
use std::net::TcpListener;
use std::time::Duration;
use uuid::Uuid;

fn reserve_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    l.local_addr().unwrap().port()
}

#[tokio::test]
async fn server_cluster_hot_sync_failover_and_zero_loss_recovery() {
    let dir = std::env::temp_dir().join(format!("astmora-ha-test-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let db1 = dir.join("s1.db");
    let db2 = dir.join("s2.db");

    // Bootstrap primary DB with an owner account & access key.
    let access_key = {
        let store1 = ControlStore::open(&db1, "ha.test.local").unwrap();
        let eng1 = ControlEngine::new(store1);
        let (_, login) = eng1.bootstrap_owner("admin", "secret123", 1_700_000_000).unwrap();
        // Seed standby DB from primary's initial snapshot (same as cluster onboarding).
        let (snap, _) = eng1.store().export_snapshot_bytes().unwrap();
        std::fs::write(&db2, snap).unwrap();
        login.access_key
    };

    let p1 = reserve_free_port();
    let p2 = reserve_free_port();
    let url1 = format!("http://127.0.0.1:{p1}");
    let url2 = format!("http://127.0.0.1:{p2}");
    let urls = vec![url1.clone(), url2.clone()];
    let secret = "test-cluster-shared-secret-256bit".to_string();

    let cfg1 = ClusterConfig {
        self_url: url1.clone(),
        server_urls: urls.clone(),
        cluster_secret: secret.clone(),
        failover_threshold: 2,
        probe_interval_secs: 1,
    };
    let cfg2 = ClusterConfig {
        self_url: url2.clone(),
        server_urls: urls.clone(),
        cluster_secret: secret.clone(),
        failover_threshold: 2,
        probe_interval_secs: 1,
    };

    let s1 = RunningServer::start_with_cluster(
        format!("127.0.0.1:{p1}").parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        ControlEngine::new(ControlStore::open(&db1, "ha.test.local").unwrap()),
        Some(cfg1.clone()),
    )
    .await
    .unwrap();

    let s2 = RunningServer::start_with_cluster(
        format!("127.0.0.1:{p2}").parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        ControlEngine::new(ControlStore::open(&db2, "ha.test.local").unwrap()),
        Some(cfg2),
    )
    .await
    .unwrap();

    let http = reqwest::Client::new();

    // Wait briefly for boot probe -> S1 Active, S2 Standby.
    for _ in 0..30 {
        let h1: Value = http.get(format!("{url1}/api/v1/health")).send().await.unwrap().json().await.unwrap();
        let h2: Value = http.get(format!("{url2}/api/v1/health")).send().await.unwrap().json().await.unwrap();
        if h1["role"] == "active" && h2["role"] == "standby" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    let h1: Value = http.get(format!("{url1}/api/v1/health")).send().await.unwrap().json().await.unwrap();
    let h2: Value = http.get(format!("{url2}/api/v1/health")).send().await.unwrap().json().await.unwrap();
    assert_eq!(h1["role"], "active");
    assert_eq!(h2["role"], "standby");
    assert_eq!(h2["active_server_url"], url1);

    // 1. Standby MUST fence client API calls with 503 + X-Astmora-Active-Server header.
    let fenced = http
        .get(format!("{url2}/api/v1/assets"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(fenced.status().as_u16(), 503);
    assert_eq!(
        fenced
            .headers()
            .get("x-astmora-active-server")
            .and_then(|v| v.to_str().ok()),
        Some(url1.as_str())
    );

    // 2. Write an asset on Primary S1.
    let create1 = http
        .post(format!("{url1}/api/v1/assets/external"))
        .bearer_auth(&access_key)
        .json(&json!({
            "name": "primary-db",
            "alias": "p-db",
            "kind": "mysql",
            "target_host": "127.0.0.1",
            "target_port": 3306,
            "tags": ["ha"]
        }))
        .send()
        .await
        .unwrap();
    assert!(create1.status().is_success(), "create on S1 failed: {}", create1.status());

    // Wait for S2 to hot-sync snapshot from S1.
    tokio::time::sleep(Duration::from_millis(1600)).await;

    // 3. Simulate S1 hard outage!
    s1.shutdown();

    // Wait for S2 to auto-promote to Active (threshold=2 * 1s = ~2-3s).
    let mut promoted = false;
    for _ in 0..40 {
        let h: Value = http.get(format!("{url2}/api/v1/health")).send().await.unwrap().json().await.unwrap();
        if h["role"] == "active" {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(promoted, "S2 failed to promote to Active after S1 shutdown");

    // 4. Verify S2 serves the synced asset from S1 using the same key!
    let list_on_s2: Value = http
        .get(format!("{url2}/api/v1/assets"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names: Vec<&str> = list_on_s2
        .as_array()
        .or_else(|| list_on_s2["assets"].as_array())
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert!(
        names.contains(&"primary-db"),
        "S2 missing hot-synced asset from S1: {names:?}"
    );

    // 5. Write a NEW asset on S2 while S1 is offline!
    let create2 = http
        .post(format!("{url2}/api/v1/assets/external"))
        .bearer_auth(&access_key)
        .json(&json!({
            "name": "failover-redis",
            "alias": "f-redis",
            "kind": "redis",
            "target_host": "127.0.0.1",
            "target_port": 6379,
            "tags": ["failover"]
        }))
        .send()
        .await
        .unwrap();
    assert!(create2.status().is_success(), "create on promoted S2 failed");

    // 6. Recover Primary S1! S1 MUST boot-sync `failover-redis` from S2 BEFORE reclaiming Active,
    //    and S2 MUST step down cleanly to Standby!
    let s1_recovered = RunningServer::start_with_cluster(
        format!("127.0.0.1:{p1}").parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        ControlEngine::new(ControlStore::open(&db1, "ha.test.local").unwrap()),
        Some(cfg1),
    )
    .await
    .unwrap();

    let mut recovered = false;
    for _ in 0..40 {
        let h1_now: Value = http.get(format!("{url1}/api/v1/health")).send().await.unwrap().json().await.unwrap();
        let h2_now: Value = http.get(format!("{url2}/api/v1/health")).send().await.unwrap().json().await.unwrap();
        if h1_now["role"] == "active" && h2_now["role"] == "standby" {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(recovered, "S1 did not reclaim Active or S2 did not step down");

    // Verify ZERO DATA LOSS: S1 now has BOTH `primary-db` AND `failover-redis`!
    let list_on_s1: Value = http
        .get(format!("{url1}/api/v1/assets"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names_after: Vec<&str> = list_on_s1
        .as_array()
        .or_else(|| list_on_s1["assets"].as_array())
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert!(names_after.contains(&"primary-db"));
    assert!(
        names_after.contains(&"failover-redis"),
        "Primary S1 lost failover write on recovery! assets={names_after:?}"
    );

    s1_recovered.shutdown();
    s2.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn health_advertises_dynamic_service_and_console_ports() {
    let dir = std::env::temp_dir().join(format!("astmora-port-test-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("srv.db");

    // 1. Unified single-port mode (default): console shares the service port.
    let srv_unified = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        ControlEngine::new(ControlStore::open(&db, "ports.test.local").unwrap()),
    )
    .await
    .unwrap();

    let http = reqwest::Client::new();
    let unified_port = srv_unified.http_addr.port();
    let h_unified: Value = http
        .get(format!("http://127.0.0.1:{unified_port}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h_unified["service_port"].as_u64(), Some(u64::from(unified_port)));
    assert_eq!(h_unified["console_port"].as_u64(), Some(u64::from(unified_port)));
    srv_unified.shutdown();

    // 2. Optional dedicated console alias mode: health advertises dedicated console_port & console_url.
    let svc_port = reserve_free_port();
    let con_port = reserve_free_port();
    let self_url = format!("http://127.0.0.1:{svc_port}");
    let cfg = ClusterConfig {
        self_url: self_url.clone(),
        server_urls: vec![self_url.clone()],
        cluster_secret: "secret".into(),
        failover_threshold: 2,
        probe_interval_secs: 3,
    };
    let srv_dual = RunningServer::start_with_cluster_and_gateway(
        format!("127.0.0.1:{svc_port}").parse().unwrap(),
        Some(format!("127.0.0.1:{con_port}").parse().unwrap()),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&db, "ports.test.local").unwrap()),
        Some(cfg),
        None,
    )
    .await
    .unwrap();

    let h_dual: Value = http
        .get(format!("http://127.0.0.1:{svc_port}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h_dual["service_port"].as_u64(), Some(u64::from(svc_port)));
    assert_eq!(h_dual["console_port"].as_u64(), Some(u64::from(con_port)));
    assert_eq!(
        h_dual["console_url"].as_str(),
        Some(format!("http://127.0.0.1:{con_port}").as_str())
    );
    srv_dual.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
