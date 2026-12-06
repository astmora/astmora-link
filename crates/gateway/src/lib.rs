//! `astmora-gateway`: Lightweight NPM-style reverse proxy gateway embedded into `astmora-server`.
//!
//! Features:
//! - Exact & wildcard host routing (`*.example.com`) + longest path prefix matching
//! - Direct HTTP/HTTPS upstreams, Self Control Console, and PeerLink zero-trust node tunnels
//! - WebSocket (`101 Switching Protocols`) bidirectional upgrades
//! - Dynamic SNI TLS (`tokio-rustls`) with zero-downtime certificate hot-reloading
//! - Pure-Rust RFC 8555 ACME v2 client supporting HTTP-01 and Spaceship DNS-01 wildcards
//! - Spaceship domain & DNS / wildcard record management
//! - Built-in Basic Auth & MoraLink Login Gate + real-time access logs

pub mod acme;
pub mod crypto;
pub mod error;
pub mod models;
pub mod proxy;
pub mod routes;
pub mod spaceship;
pub mod tls;

use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use chrono::Utc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

pub use acme::Http01ChallengeStore;
pub use crypto::SecretBox;
pub use error::{GatewayError, GatewayResult};
pub use models::{
    AcmeCertInput, DiscoveredPort, GatewayAccessLogEntry, GatewayCert, GatewayCertView,
    GatewayDnsProvider, GatewayDnsProviderView, GatewayListenerConfig, GatewayRoute,
    GatewayRouteView, GatewayStatusSnapshot, ManualCertInput, RouteAuthConfig,
    SaveDnsProviderInput, SaveGatewayRouteInput, SpaceshipCredentials,
};
pub use proxy::{AsyncIo, BoxedGatewayIo, ProxyRuntime};
pub use routes::build_gateway_router;
pub use spaceship::{SpaceshipClient, SpaceshipDnsRecord, SpaceshipDnsRecordsPage, SpaceshipDomainsPage};
pub use tls::DynamicCertResolver;

pub type GatewayFuture<'a, T> = Pin<Box<dyn Future<Output = GatewayResult<T>> + Send + 'a>>;

pub const META_GATEWAY_CONFIG: &str = "gateway_listener_config";
pub const META_ACME_ACCOUNT_KEY_ENC: &str = "gateway_acme_account_key_enc";

/// Storage, auth, and PeerLink dialing bridge implemented by `ControlHub`.
pub trait GatewayBackend: Send + Sync + 'static {
    /// Master secret material used to derive the AES-256-GCM key for gateway secrets at rest.
    fn master_secret_bytes(&self) -> Vec<u8>;

    /// Whether this server is the active cluster leader (only Active runs background ACME renewals).
    fn is_cluster_active(&self) -> bool {
        true
    }

    /// Returns the Active cluster leader's HTTP URL when this server is running as Standby
    /// (`None` on Standalone or Active leader).
    fn active_peer_http_url(&self) -> Option<String> {
        None
    }

    /// Resolves a personal access key to its owning account ID.
    fn resolve_account_id<'a>(&'a self, raw_key: &'a str) -> GatewayFuture<'a, String>;

    /// Validates an access key for the MoraLink Gateway auth gate.
    fn verify_access_key<'a>(&'a self, raw_key: &'a str) -> GatewayFuture<'a, String> {
        self.resolve_account_id(raw_key)
    }

    /// Authenticates username + password for the MoraLink Gateway login portal, returning a personal access key.
    fn login_for_gateway<'a>(
        &'a self,
        username: &'a str,
        password: &'a str,
    ) -> GatewayFuture<'a, String>;

    /// Dials a target TCP endpoint (`target_host:target_port`) through an online Link Node owned by `owner_id`.
    fn dial_peerlink_tcp<'a>(
        &'a self,
        owner_id: &'a str,
        node_id: &'a str,
        target_host: &'a str,
        target_port: u16,
    ) -> GatewayFuture<'a, BoxedGatewayIo>;

    /// Discovers listening TCP ports on the Server host (`node_id == None`) or an online Link Node (`Some(node_id)`).
    fn discover_listening_ports<'a>(
        &'a self,
        _owner_id: &'a str,
        _node_id: Option<&'a str>,
    ) -> GatewayFuture<'a, Vec<DiscoveredPort>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Reads/writes small gateway metadata strings in `server_meta`.
    fn get_meta<'a>(&'a self, key: &'a str) -> GatewayFuture<'a, Option<String>>;
    fn set_meta<'a>(&'a self, key: &'a str, value: &'a str) -> GatewayFuture<'a, ()>;

    // ── Routes CRUD ──
    fn list_all_routes<'a>(&'a self) -> GatewayFuture<'a, Vec<GatewayRoute>>;
    fn list_owner_routes<'a>(&'a self, owner_id: &'a str) -> GatewayFuture<'a, Vec<GatewayRoute>>;
    fn get_owner_route<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, Option<GatewayRoute>>;
    fn save_route<'a>(&'a self, route: GatewayRoute) -> GatewayFuture<'a, GatewayRoute>;
    fn delete_route<'a>(&'a self, owner_id: &'a str, id: &'a str) -> GatewayFuture<'a, bool>;

    // ── Certs CRUD ──
    fn list_all_certs<'a>(&'a self) -> GatewayFuture<'a, Vec<GatewayCert>>;
    fn list_owner_certs<'a>(&'a self, owner_id: &'a str) -> GatewayFuture<'a, Vec<GatewayCert>>;
    fn get_owner_cert<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, Option<GatewayCert>>;
    fn save_cert<'a>(&'a self, cert: GatewayCert) -> GatewayFuture<'a, GatewayCert>;
    fn delete_cert<'a>(&'a self, owner_id: &'a str, id: &'a str) -> GatewayFuture<'a, bool>;

    // ── DNS Providers CRUD ──
    fn list_owner_dns_providers<'a>(
        &'a self,
        owner_id: &'a str,
    ) -> GatewayFuture<'a, Vec<GatewayDnsProvider>>;
    fn get_owner_dns_provider<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, Option<GatewayDnsProvider>>;
    fn save_dns_provider<'a>(
        &'a self,
        provider: GatewayDnsProvider,
    ) -> GatewayFuture<'a, GatewayDnsProvider>;
    fn delete_dns_provider<'a>(&'a self, owner_id: &'a str, id: &'a str)
        -> GatewayFuture<'a, bool>;
}

/// Top-level Gateway coordinator held by `ControlHub` / `RunningServer`.
pub struct GatewayManager<B: GatewayBackend> {
    pub backend: Arc<B>,
    pub secret_box: SecretBox,
    pub cert_resolver: Arc<DynamicCertResolver>,
    pub http01: Http01ChallengeStore,
    pub runtime: Arc<ProxyRuntime<B>>,
}

impl<B: GatewayBackend> GatewayManager<B> {
    pub fn new(backend: Arc<B>) -> Arc<Self> {
        let secret_box = SecretBox::from_master_material(&backend.master_secret_bytes());
        let cert_resolver = DynamicCertResolver::new();
        let http01 = Http01ChallengeStore::new();
        let runtime = ProxyRuntime::new(backend.clone(), cert_resolver.clone(), http01.clone());
        Arc::new(Self {
            backend,
            secret_box,
            cert_resolver,
            http01,
            runtime,
        })
    }

    pub fn set_control_http_addr(&self, addr: SocketAddr) {
        self.runtime.set_control_http_addr(addr);
    }

    /// Reloads all routes and TLS certificates from persistent storage into live memory.
    pub async fn reload_from_store(&self) -> GatewayResult<()> {
        let routes = self.backend.list_all_routes().await?;
        let certs = self.backend.list_all_certs().await?;
        self.cert_resolver.reload(&certs, &routes, &self.secret_box);
        self.runtime.replace_routes(routes);
        Ok(())
    }

    /// Boots the gateway listeners using CLI overrides (if supplied) or persisted `server_meta` config.
    pub async fn start_initial(
        self: &Arc<Self>,
        cli_override: Option<GatewayListenerConfig>,
    ) -> GatewayResult<()> {
        self.reload_from_store().await?;
        let cfg = if let Some(ov) = cli_override {
            ov
        } else if let Some(raw) = self.backend.get_meta(META_GATEWAY_CONFIG).await? {
            serde_json::from_str::<GatewayListenerConfig>(&raw).unwrap_or_default()
        } else {
            GatewayListenerConfig::default()
        };
        if cfg.enabled {
            self.runtime.apply_config(cfg).await;
        }
        Ok(())
    }

    /// Persists new listener configuration and applies it immediately.
    pub async fn update_listener_config(
        self: &Arc<Self>,
        cfg: GatewayListenerConfig,
    ) -> GatewayResult<()> {
        let raw = serde_json::to_string(&cfg)
            .map_err(|e| GatewayError::Internal(e.to_string()))?;
        self.backend.set_meta(META_GATEWAY_CONFIG, &raw).await?;
        self.runtime.apply_config(cfg).await;
        Ok(())
    }

    /// Spawns background task that refreshes store state (e.g. after standby snapshot sync)
    /// and auto-renews ACME certificates expiring within 30 days.
    pub fn spawn_background_tasks(self: &Arc<Self>) -> JoinHandle<()> {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut renew_ticks: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                if let Err(e) = mgr.reload_from_store().await {
                    warn!("gateway periodic store reload failed: {e}");
                }
                renew_ticks = renew_ticks.wrapping_add(1);
                // Check ACME certificate renewals every 6 hours (360 minutes)
                if renew_ticks % 360 == 1 && mgr.backend.is_cluster_active() {
                    mgr.run_auto_renew_pass().await;
                }
            }
        })
    }

    async fn run_auto_renew_pass(&self) {
        let certs = match self.backend.list_all_certs().await {
            Ok(c) => c,
            Err(e) => {
                warn!("gateway auto-renew list certs failed: {e}");
                return;
            }
        };
        let now = Utc::now().timestamp();
        let threshold = now + 30 * 86_400;
        for cert in certs {
            if !cert.auto_renew || (cert.source != "acme_http01" && cert.source != "acme_dns01") {
                continue;
            }
            if let Some(exp) = cert.not_after
                && exp > threshold
            {
                continue;
            }
            info!(cert_id = %cert.id, name = %cert.name, "auto-renewing gateway ACME certificate");
            if let Err(e) = self.renew_existing_cert(&cert, None, None).await {
                warn!(cert_id = %cert.id, "auto-renew failed: {e}");
            }
        }
    }

    /// Loads or returns None for the shared ACME account PKCS#8 key.
    pub async fn load_acme_account_key_der(&self) -> GatewayResult<Option<Vec<u8>>> {
        let Some(enc) = self.backend.get_meta(META_ACME_ACCOUNT_KEY_ENC).await? else {
            return Ok(None);
        };
        if enc.trim().is_empty() {
            return Ok(None);
        }
        let pem = self.secret_box.open(&enc)?;
        let der = crypto::parse_private_key_pem_der(&pem)?;
        Ok(Some(der))
    }

    pub async fn save_acme_account_key_pem(&self, pem: &str) -> GatewayResult<()> {
        let enc = self.secret_box.seal(pem)?;
        self.backend.set_meta(META_ACME_ACCOUNT_KEY_ENC, &enc).await
    }

    pub async fn build_spaceship_client(
        &self,
        owner_id: &str,
        provider_id: &str,
    ) -> GatewayResult<SpaceshipClient> {
        let prov = self
            .backend
            .get_owner_dns_provider(owner_id, provider_id)
            .await?
            .ok_or_else(|| {
                GatewayError::NotFound(format!("未找到 DNS 服务商 `{provider_id}`"))
            })?;
        if prov.provider != "spaceship" {
            return Err(GatewayError::Validation(format!(
                "暂不支持 DNS 服务商类型 `{}`",
                prov.provider
            )));
        }
        let raw = self.secret_box.open(&prov.credentials_enc)?;
        let creds: SpaceshipCredentials = serde_json::from_str(&raw)
            .map_err(|e| GatewayError::Internal(format!("解密 Spaceship 凭据失败: {e}")))?;
        SpaceshipClient::new(Some(&prov.api_base_url), creds)
    }

    pub async fn renew_existing_cert(
        &self,
        existing: &GatewayCert,
        custom_directory_url: Option<&str>,
        propagation_secs_override: Option<u64>,
    ) -> GatewayResult<GatewayCert> {
        let challenge = match existing.source.as_str() {
            "acme_http01" => "http01",
            "acme_dns01" => "dns01",
            _ => {
                return Err(GatewayError::Validation(
                    "手动上传的证书不支持 ACME 自动续期".to_owned(),
                ));
            }
        };
        let sp = if challenge == "dns01" {
            let pid = existing.dns_provider_id.as_deref().ok_or_else(|| {
                GatewayError::Validation("该 DNS-01 证书未绑定 DNS 服务商".to_owned())
            })?;
            Some(self.build_spaceship_client(&existing.owner_id, pid).await?)
        } else {
            None
        };
        let acct_der = self.load_acme_account_key_der().await.ok().flatten();
        let prop_secs = propagation_secs_override.unwrap_or(15);
        match acme::issue_certificate(
            &existing.domains,
            &existing.acme_email,
            challenge,
            existing.acme_staging,
            custom_directory_url,
            acct_der.as_deref(),
            &self.http01,
            sp.as_ref(),
            prop_secs,
        )
        .await
        {
            Ok(issued) => {
                let _ = self
                    .save_acme_account_key_pem(&issued.account_key_pkcs8_pem)
                    .await;
                let parsed = crypto::parse_x509_cert_pem(&issued.cert_pem)?;
                let mut updated = existing.clone();
                updated.cert_pem = issued.cert_pem;
                updated.key_pem_enc = self.secret_box.seal(&issued.key_pem)?;
                updated.not_before = parsed.not_before;
                updated.not_after = parsed.not_after;
                updated.issuer = parsed.issuer;
                updated.last_error.clear();
                updated.updated_at = Utc::now().timestamp();
                let saved = self.backend.save_cert(updated).await?;
                let _ = self.reload_from_store().await;
                Ok(saved)
            }
            Err(err) => {
                let mut failed = existing.clone();
                failed.last_error = err.to_string();
                failed.updated_at = Utc::now().timestamp();
                let _ = self.backend.save_cert(failed).await;
                Err(err)
            }
        }
    }

    pub async fn status_snapshot(&self, owner_id: &str) -> GatewayResult<GatewayStatusSnapshot> {
        let (cfg, http_addr, http_err, https_addr, https_err) = self.runtime.listener_state();
        let routes = self.backend.list_owner_routes(owner_id).await?;
        let certs = self.backend.list_owner_certs(owner_id).await?;
        let providers = self.backend.list_owner_dns_providers(owner_id).await?;
        let (total_requests, total_errors) = self.runtime.counters();
        Ok(GatewayStatusSnapshot {
            enabled: cfg.enabled,
            http_bind: cfg.http_bind,
            https_bind: cfg.https_bind,
            http_running: http_addr.is_some(),
            http_addr: http_addr.map(|a| a.to_string()),
            http_error: http_err,
            https_running: https_addr.is_some(),
            https_addr: https_addr.map(|a| a.to_string()),
            https_error: https_err,
            route_count: routes.len(),
            enabled_route_count: routes.iter().filter(|r| r.enabled).count(),
            cert_count: certs.len(),
            dns_provider_count: providers.len(),
            total_requests,
            total_errors,
        })
    }

    pub fn shutdown(&self) {
        self.runtime.shutdown();
    }
}
