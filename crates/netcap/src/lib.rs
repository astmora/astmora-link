pub mod ca;
pub mod error;
pub mod har;
pub mod mitm;
pub mod models;
pub mod pcap;
pub mod replay;
pub mod sni;
pub mod store;

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::{net::TcpStream, sync::Mutex as AsyncMutex};
use tracing::warn;

use crate::{
    ca::CaAuthority,
    error::NetcapResult,
    mitm::{CaptureProxySlot, NetcapEngine},
    pcap::PcapRing,
    store::CaptureStore,
};

pub use error::NetcapError;
pub use mitm::{BoxCaptureStream, DirectUpstreamConnector, UpstreamConnector, UpstreamConnectFuture, handle_proxy_connection};
pub use models::*;

const NETCAP_CONFIG_FILENAME: &str = "netcap-config.json";

/// Central thread-safe manager for L7 HTTP/HTTPS/WS MITM capture, local Root CA,
/// and L3 TUN packet recording / `.pcap` export.
pub struct NetcapManager {
    state_dir: Option<PathBuf>,
    config: Arc<RwLock<NetcapConfig>>,
    enabled_atomic: AtomicBool,
    capture_proxy_atomic: AtomicBool,
    capture_tun_atomic: AtomicBool,
    ca: Arc<CaAuthority>,
    store: Arc<CaptureStore>,
    pcap: Arc<PcapRing>,
    engine: Arc<NetcapEngine>,
    proxy_slot: AsyncMutex<CaptureProxySlot>,
}

impl NetcapManager {
    pub fn new(state_dir: Option<PathBuf>) -> NetcapResult<Arc<Self>> {
        let mut cfg = if let Some(ref dir) = state_dir {
            load_persisted_config(dir).unwrap_or_default()
        } else {
            NetcapConfig::default()
        };
        // Capture is strictly opt-in per runtime session; never auto-open proxy listeners on boot.
        cfg.enabled = false;
        let cfg = cfg.normalized();

        let ca = Arc::new(CaAuthority::load_or_create(state_dir.clone())?);
        let store = Arc::new(CaptureStore::new(cfg.max_entries));
        let pcap = Arc::new(PcapRing::new());
        let capture_proxy_atomic = AtomicBool::new(cfg.capture_userspace_proxy);
        let capture_tun_atomic = AtomicBool::new(cfg.capture_tun);
        let config = Arc::new(RwLock::new(cfg));
        let engine = Arc::new(NetcapEngine::new(ca.clone(), store.clone(), config.clone()));

        Ok(Arc::new(Self {
            state_dir,
            config,
            enabled_atomic: AtomicBool::new(false),
            capture_proxy_atomic,
            capture_tun_atomic,
            ca,
            store,
            pcap,
            engine,
            proxy_slot: AsyncMutex::new(CaptureProxySlot::default()),
        }))
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled_atomic.load(Ordering::Acquire)
    }

    pub fn should_capture_userspace_proxy(&self) -> bool {
        self.enabled_atomic.load(Ordering::Acquire)
            && self.capture_proxy_atomic.load(Ordering::Acquire)
    }

    pub fn should_capture_tun(&self) -> bool {
        self.enabled_atomic.load(Ordering::Acquire)
            && self.capture_tun_atomic.load(Ordering::Acquire)
    }

    pub fn config(&self) -> NetcapConfig {
        self.config.read().unwrap().clone()
    }

    pub fn ca_info(&self) -> CaInfo {
        self.ca.info()
    }

    pub fn ca_pem(&self) -> String {
        self.ca.cert_pem()
    }

    pub fn ca_der(&self) -> Vec<u8> {
        self.ca.cert_der()
    }

    pub fn regenerate_ca(&self) -> NetcapResult<CaInfo> {
        self.ca.regenerate()
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<CaptureEvent> {
        self.store.subscribe()
    }

    pub fn record_tun_packet(&self, is_egress: bool, pkt: &[u8]) {
        if self.should_capture_tun() {
            self.pcap.record_ipv4_packet(is_egress, pkt);
        }
    }

    pub async fn handle_userspace_proxy_stream(
        &self,
        tcp: TcpStream,
        peer_addr: SocketAddr,
        connector: Arc<dyn UpstreamConnector>,
    ) -> std::io::Result<()> {
        handle_proxy_connection(
            tcp,
            peer_addr,
            CaptureSource::UserspaceProxy,
            self.engine.clone(),
            connector,
        )
        .await
    }

    pub async fn apply_config_patch(&self, patch: NetcapConfigPatch) -> NetcapConfig {
        let updated = {
            let mut guard = self.config.write().unwrap();
            let mut next = guard.clone();
            if let Some(v) = patch.enabled {
                next.enabled = v;
            }
            if let Some(v) = patch.mitm_enabled {
                next.mitm_enabled = v;
            }
            if let Some(v) = patch.capture_userspace_proxy {
                next.capture_userspace_proxy = v;
            }
            if let Some(v) = patch.capture_tun {
                next.capture_tun = v;
            }
            if let Some(v) = patch.proxy_listen {
                next.proxy_listen = v;
            }
            if let Some(v) = patch.insecure_upstream {
                next.insecure_upstream = v;
            }
            if let Some(v) = patch.redact_secrets {
                next.redact_secrets = v;
            }
            if let Some(v) = patch.max_entries {
                next.max_entries = v;
            }
            if let Some(v) = patch.max_body_bytes {
                next.max_body_bytes = v;
            }
            if let Some(v) = patch.include_hosts {
                next.include_hosts = v;
            }
            if let Some(v) = patch.exclude_hosts {
                next.exclude_hosts = v;
            }
            next = next.normalized();
            *guard = next.clone();
            next
        };

        self.enabled_atomic
            .store(updated.enabled, Ordering::Release);
        self.capture_proxy_atomic
            .store(updated.capture_userspace_proxy, Ordering::Release);
        self.capture_tun_atomic
            .store(updated.capture_tun, Ordering::Release);
        self.store.set_max_entries(updated.max_entries);

        if let Some(ref dir) = self.state_dir {
            let mut persisted = updated.clone();
            persisted.enabled = false;
            if let Err(e) = save_persisted_config(dir, &persisted) {
                warn!(%e, "failed to persist netcap config");
            }
        }

        let mut slot = self.proxy_slot.lock().await;
        slot.reconcile(
            updated.enabled,
            updated.proxy_listen.as_deref(),
            self.engine.clone(),
        )
        .await;
        let bound_addr = slot.bound_addr_string();
        let proxy_err = slot.error();
        drop(slot);

        self.store.emit_event(CaptureEvent::ConfigUpdated {
            config: updated.clone(),
            proxy_bound_addr: bound_addr,
            proxy_error: proxy_err,
        });
        updated
    }

    pub async fn status(
        &self,
        lan_ips: Vec<String>,
        userspace_proxy_addr: Option<String>,
    ) -> NetcapStatusSnapshot {
        let cfg = self.config();
        let slot = self.proxy_slot.lock().await;
        NetcapStatusSnapshot {
            ok: true,
            config: cfg,
            proxy_bound_addr: slot.bound_addr_string(),
            proxy_error: slot.error(),
            entry_count: self.store.len(),
            latest_id: self.store.latest_id(),
            pcap: self.pcap.stats(),
            ca: self.ca.info(),
            lan_ips,
            userspace_proxy_addr,
        }
    }

    pub fn list_entries(&self, query: &CaptureListQuery) -> Vec<CapturedEntrySummary> {
        self.store.list(query)
    }

    pub fn get_entry(&self, id: u64, redact_override: Option<bool>) -> Option<CapturedEntry> {
        let redact = redact_override.unwrap_or_else(|| self.config.read().unwrap().redact_secrets);
        self.store.get(id, redact)
    }

    pub fn clear(&self, scope: &str) {
        match scope.trim().to_ascii_lowercase().as_str() {
            "http" => self.store.clear(),
            "tun" | "pcap" => {
                self.pcap.clear();
                self.store.emit_event(CaptureEvent::Cleared {
                    scope: "tun".to_string(),
                });
            }
            _ => {
                self.store.clear();
                self.pcap.clear();
                self.store.emit_event(CaptureEvent::Cleared {
                    scope: "all".to_string(),
                });
            }
        }
    }

    pub fn flows_and_dns(&self, limit: usize) -> (Vec<L3FlowSummary>, Vec<DnsRecordSummary>) {
        self.pcap.flows_and_dns(limit)
    }

    pub fn pcap_stats(&self) -> PcapStatsSnapshot {
        self.pcap.stats()
    }

    pub fn export_har(&self, redact_override: Option<bool>) -> serde_json::Value {
        let redact = redact_override.unwrap_or_else(|| self.config.read().unwrap().redact_secrets);
        let entries = self.store.snapshot_all(redact);
        har::build_har_json(&entries, redact)
    }

    pub fn export_pcap(&self) -> Vec<u8> {
        self.pcap.export_pcap()
    }

    pub async fn replay_entry(
        &self,
        id: u64,
        override_req: ReplayRequestOverride,
    ) -> NetcapResult<CapturedEntry> {
        let cfg = self.config();
        replay::replay_entry(
            &self.store,
            id,
            override_req,
            cfg.insecure_upstream,
            cfg.max_body_bytes,
        )
        .await
    }

    pub async fn shutdown(&self) {
        self.enabled_atomic.store(false, Ordering::Release);
        self.proxy_slot.lock().await.stop();
    }
}

fn load_persisted_config(dir: &PathBuf) -> Option<NetcapConfig> {
    let raw = std::fs::read_to_string(dir.join(NETCAP_CONFIG_FILENAME)).ok()?;
    serde_json::from_str::<NetcapConfig>(&raw).ok()
}

fn save_persisted_config(dir: &PathBuf, cfg: &NetcapConfig) -> NetcapResult<()> {
    std::fs::create_dir_all(dir)?;
    let body = serde_json::to_string_pretty(cfg)
        .map_err(|e| NetcapError::Invalid(format!("serialize netcap config failed: {e}")))?;
    std::fs::write(dir.join(NETCAP_CONFIG_FILENAME), body)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::{io::Write, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn ca_and_leaf_cert_validate_with_rustls_and_match_openssl_hash() {
        let tmp = std::env::temp_dir().join(format!("netcap-ca-test-{}", uuid::Uuid::now_v7()));
        let ca = CaAuthority::load_or_create(Some(tmp.clone())).unwrap();
        let info = ca.info();
        assert_eq!(info.subject_hash_old.len(), 8);
        assert_eq!(info.android_filename, format!("{}.0", info.subject_hash_old));

        // Cross-check our pure-Rust MD5 subject_hash_old against `/usr/bin/openssl` when available.
        if std::path::Path::new("/usr/bin/openssl").exists() {
            let cert_path = tmp.join("netcap-ca-cert.pem");
            let out = std::process::Command::new("/usr/bin/openssl")
                .args([
                    "x509",
                    "-in",
                    cert_path.to_str().unwrap(),
                    "-noout",
                    "-subject_hash_old",
                ])
                .output()
                .unwrap();
            assert!(out.status.success());
            let expected = String::from_utf8_lossy(&out.stdout).trim().to_string();
            assert_eq!(info.subject_hash_old, expected);
        }

        // Verify both domain SAN and IPv4 SAN leaf certificates pass strict rustls RootCertStore verification.
        let mut root_store = rustls::RootCertStore::empty();
        let ca_der = rustls_pki_types::CertificateDer::from(ca.cert_der());
        root_store.add(ca_der).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(root_store)
                .with_no_client_auth(),
        );

        for target in ["api.moralink.test", "127.0.0.1"] {
            let srv_cfg = ca.issue_server_config_for_host(target).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv_task = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut tls = tokio_rustls::TlsAcceptor::from(srv_cfg)
                    .accept(tcp)
                    .await
                    .unwrap();
                let mut buf = [0u8; 4];
                tls.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"ping");
                tls.write_all(b"pong").await.unwrap();
                tls.flush().await.unwrap();
            });

            let tcp = TcpStream::connect(addr).await.unwrap();
            let sname = rustls_pki_types::ServerName::try_from(target.to_string()).unwrap();
            let mut client_tls = tokio_rustls::TlsConnector::from(client_cfg.clone())
                .connect(sname, tcp)
                .await
                .unwrap();
            client_tls.write_all(b"ping").await.unwrap();
            client_tls.flush().await.unwrap();
            let mut reply = [0u8; 4];
            client_tls.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"pong");
            srv_task.await.unwrap();
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn plain_http_capture_gzip_redaction_har_and_ca_portal() {
        let mgr = NetcapManager::new(None).unwrap();
        let cfg = mgr
            .apply_config_patch(NetcapConfigPatch {
                enabled: Some(true),
                proxy_listen: Some(Some("127.0.0.1:0".to_string())),
                ..Default::default()
            })
            .await;
        assert!(cfg.enabled);
        let status = mgr.status(vec![], None).await;
        let proxy_addr: SocketAddr = status.proxy_bound_addr.unwrap().parse().unwrap();

        // Start a mock upstream HTTP server returning gzipped JSON.
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let up_task = tokio::spawn(async move {
            let (mut s, _) = up_listener.accept().await.unwrap();
            let mut req_buf = vec![0u8; 2048];
            let _ = s.read(&mut req_buf).await.unwrap();
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(br#"{"hello":"world","ok":true}"#).unwrap();
            let compressed = gz.finish().unwrap();
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nSet-Cookie: sid=secret_cookie_12345\r\nContent-Length: {}\r\n\r\n",
                compressed.len()
            );
            s.write_all(hdr.as_bytes()).await.unwrap();
            s.write_all(&compressed).await.unwrap();
            s.flush().await.unwrap();
        });

        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://{proxy_addr}")).unwrap())
            .build()
            .unwrap();
        let resp = client
            .get(format!("http://{up_addr}/v1/items?page=2"))
            .header("Authorization", "Bearer super_secret_token_9999")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let _ = resp.bytes().await.unwrap();
        up_task.await.unwrap();

        // Wait briefly for TeeBody Drop/EOF update.
        tokio::time::sleep(Duration::from_millis(40)).await;
        let entries = mgr.list_entries(&CaptureListQuery::default());
        assert_eq!(entries.len(), 1);
        let detail = mgr.get_entry(entries[0].id, Some(false)).unwrap();
        assert_eq!(detail.status, Some(200));
        assert_eq!(
            detail.response_body_text.as_deref(),
            Some(r#"{"hello":"world","ok":true}"#)
        );

        let redacted = mgr.get_entry(entries[0].id, Some(true)).unwrap();
        let auth_val = redacted
            .request_headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("authorization"))
            .unwrap()
            .value
            .clone();
        assert!(auth_val.contains("[REDACTED]"));
        assert!(!auth_val.contains("9999"));

        let har = mgr.export_har(Some(true));
        assert_eq!(har["log"]["version"], "1.2");
        assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 1);

        // Built-in CA download portal at `http://moralink.ca/ca.crt`
        let ca_resp = client.get("http://moralink.ca/ca.crt").send().await.unwrap();
        assert_eq!(ca_resp.status().as_u16(), 200);
        let ca_body = ca_resp.text().await.unwrap();
        assert!(ca_body.contains("BEGIN CERTIFICATE"));

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn https_mitm_and_tunnel_passthrough_capture() {
        let mgr = NetcapManager::new(None).unwrap();
        mgr.apply_config_patch(NetcapConfigPatch {
            enabled: Some(true),
            mitm_enabled: Some(true),
            insecure_upstream: Some(true),
            proxy_listen: Some(Some("127.0.0.1:0".to_string())),
            ..Default::default()
        })
        .await;
        let proxy_addr: SocketAddr = mgr
            .status(vec![], None)
            .await
            .proxy_bound_addr
            .unwrap()
            .parse()
            .unwrap();

        // Local HTTPS upstream server
        let upstream_ca = CaAuthority::load_or_create(None).unwrap();
        let up_srv_cfg = upstream_ca.issue_server_config_for_host("127.0.0.1").unwrap();
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let up_task = tokio::spawn(async move {
            for _ in 0..2 {
                let (tcp, _) = up_listener.accept().await.unwrap();
                let cfg = up_srv_cfg.clone();
                tokio::spawn(async move {
                    let mut tls = tokio_rustls::TlsAcceptor::from(cfg)
                        .accept(tcp)
                        .await
                        .unwrap();
                    let mut buf = vec![0u8; 4096];
                    let n = tls.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    let resp = b"HTTP/1.1 201 Created\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nmitm-done";
                    tls.write_all(resp).await.unwrap();
                    tls.flush().await.unwrap();
                });
            }
        });

        let root_cert = reqwest::Certificate::from_pem(mgr.ca_pem().as_bytes()).unwrap();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::https(format!("http://{proxy_addr}")).unwrap())
            .add_root_certificate(root_cert)
            .build()
            .unwrap();
        let resp = client
            .post(format!("https://127.0.0.1:{}/secret", up_addr.port()))
            .body("hello-mitm")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 201);
        assert_eq!(resp.text().await.unwrap(), "mitm-done");

        tokio::time::sleep(Duration::from_millis(50)).await;
        let entries = mgr.list_entries(&CaptureListQuery::default());
        assert_eq!(entries.len(), 1);
        let d = mgr.get_entry(entries[0].id, Some(false)).unwrap();
        assert_eq!(d.kind, CaptureKind::Https);
        assert_eq!(d.method, "POST");
        assert_eq!(d.path, "/secret");
        assert_eq!(d.request_body_text.as_deref(), Some("hello-mitm"));
        assert_eq!(d.response_body_text.as_deref(), Some("mitm-done"));

        // Disable MITM -> HTTPS becomes TlsTunnel passthrough with byte count & SNI/tunnel record
        mgr.apply_config_patch(NetcapConfigPatch {
            mitm_enabled: Some(false),
            ..Default::default()
        })
        .await;
        let up_cert = reqwest::Certificate::from_pem(upstream_ca.cert_pem().as_bytes()).unwrap();
        let passthrough_client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::https(format!("http://{proxy_addr}")).unwrap())
            .add_root_certificate(up_cert)
            .build()
            .unwrap();
        let resp2 = passthrough_client
            .get(format!("https://127.0.0.1:{}/plain-tunnel", up_addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp2.status().as_u16(), 201);
        let _ = resp2.text().await.unwrap();
        drop(passthrough_client);

        tokio::time::sleep(Duration::from_millis(60)).await;
        let entries2 = mgr.list_entries(&CaptureListQuery::default());
        assert!(entries2.len() >= 2);
        let last = &entries2[entries2.len() - 1];
        assert_eq!(last.kind, CaptureKind::TlsTunnel);

        up_task.await.unwrap();
        mgr.shutdown().await;
    }

    #[test]
    fn pcap_export_header_dns_and_sni_flow_correlation() {
        let ring = PcapRing::new();
        // Minimal IPv4 UDP DNS response from 8.8.8.8:53 -> 10.0.0.2:40000 for example.com -> 93.184.216.34
        let dns_payload: &[u8] = &[
            0x12, 0x34, // ID
            0x81, 0x80, // Response, NoError
            0x00, 0x01, // QDCOUNT=1
            0x00, 0x01, // ANCOUNT=1
            0x00, 0x00, 0x00, 0x00,
            // QNAME: example.com
            7, b'e', b'x', b'a', b'm', b'p', b'l', b'e',
            3, b'c', b'o', b'm', 0,
            0x00, 0x01, 0x00, 0x01, // QTYPE=A, QCLASS=IN
            // Answer pointer 0xC00C
            0xC0, 0x0C,
            0x00, 0x01, 0x00, 0x01, // A, IN
            0x00, 0x00, 0x00, 0x3C, // TTL
            0x00, 0x04, // RDLEN=4
            93, 184, 216, 34, // 93.184.216.34
        ];
        let udp_pkt = build_ipv4_udp([8, 8, 8, 8], 53, [10, 0, 0, 2], 40000, dns_payload);
        ring.record_ipv4_packet(false, &udp_pkt);

        // Minimal IPv4 TCP packet with TLS ClientHello SNI=api.example.com
        let sni_host = b"api.example.com";
        let mut sni_ext = Vec::new();
        let list_len = (1 + 2 + sni_host.len()) as u16;
        sni_ext.extend_from_slice(&0x0000u16.to_be_bytes());
        sni_ext.extend_from_slice(&(list_len + 2).to_be_bytes());
        sni_ext.extend_from_slice(&list_len.to_be_bytes());
        sni_ext.push(0x00);
        sni_ext.extend_from_slice(&(sni_host.len() as u16).to_be_bytes());
        sni_ext.extend_from_slice(sni_host);

        let mut ch_body = Vec::new();
        ch_body.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
        ch_body.extend_from_slice(&[0u8; 32]); // random
        ch_body.push(0); // sid len
        ch_body.extend_from_slice(&2u16.to_be_bytes());
        ch_body.extend_from_slice(&[0x13, 0x01]);
        ch_body.push(1); // comp len
        ch_body.push(0);
        ch_body.extend_from_slice(&(sni_ext.len() as u16).to_be_bytes());
        ch_body.extend_from_slice(&sni_ext);

        let mut hs = vec![0x01];
        let ch_len = ch_body.len();
        hs.push(((ch_len >> 16) & 0xFF) as u8);
        hs.push(((ch_len >> 8) & 0xFF) as u8);
        hs.push((ch_len & 0xFF) as u8);
        hs.extend_from_slice(&ch_body);

        let mut tls_rec = vec![0x16, 0x03, 0x01];
        tls_rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        tls_rec.extend_from_slice(&hs);

        let tcp_pkt = build_ipv4_tcp([10, 0, 0, 2], 51234, [93, 184, 216, 34], 443, &tls_rec);
        ring.record_ipv4_packet(true, &tcp_pkt);

        let pcap = ring.export_pcap();
        assert!(pcap.len() > 24);
        assert_eq!(&pcap[0..4], &0xa1b2c3d4u32.to_le_bytes());
        assert_eq!(&pcap[20..24], &101u32.to_le_bytes());

        let (flows, dns) = ring.flows_and_dns(50);
        assert_eq!(dns.len(), 1);
        assert_eq!(dns[0].domain, "example.com");
        assert_eq!(dns[0].answers, vec!["93.184.216.34"]);

        let tcp_flow = flows.iter().find(|f| f.proto == "TCP").unwrap();
        assert_eq!(tcp_flow.domain.as_deref(), Some("example.com"));
        assert_eq!(tcp_flow.sni.as_deref(), Some("api.example.com"));
    }

    fn build_ipv4_udp(
        src_ip: [u8; 4],
        src_port: u16,
        dst_ip: [u8; 4],
        dst_port: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let udp_len = (8 + payload.len()) as u16;
        let total = (20 + udp_len) as u16;
        let mut pkt = vec![0u8; total as usize];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&total.to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 17;
        pkt[12..16].copy_from_slice(&src_ip);
        pkt[16..20].copy_from_slice(&dst_ip);
        pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
        pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
        pkt[24..26].copy_from_slice(&udp_len.to_be_bytes());
        pkt[28..].copy_from_slice(payload);
        pkt
    }

    fn build_ipv4_tcp(
        src_ip: [u8; 4],
        src_port: u16,
        dst_ip: [u8; 4],
        dst_port: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let total = (40 + payload.len()) as u16;
        let mut pkt = vec![0u8; total as usize];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&total.to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 6;
        pkt[12..16].copy_from_slice(&src_ip);
        pkt[16..20].copy_from_slice(&dst_ip);
        pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
        pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
        pkt[32] = 0x50; // data offset = 20 bytes
        pkt[40..].copy_from_slice(payload);
        pkt
    }
}
