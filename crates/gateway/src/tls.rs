//! Hot-reloadable SNI TLS certificate resolver for `tokio-rustls`.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use rustls::{
    ServerConfig,
    crypto::ring::sign::any_supported_type,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_pki_types::CertificateDer;
use tracing::warn;

use crate::{
    crypto::SecretBox,
    error::{GatewayError, GatewayResult},
    models::{GatewayCert, GatewayRoute, normalize_host},
};

#[derive(Default)]
struct CertIndex {
    by_id: HashMap<String, Arc<CertifiedKey>>,
    exact: HashMap<String, Arc<CertifiedKey>>,
    /// Keyed by parent domain (e.g. `"example.com"` for `"*.example.com"`).
    wildcard: HashMap<String, Arc<CertifiedKey>>,
    /// Optional explicit host -> cert_id bindings configured on enabled routes.
    pinned_exact: HashMap<String, String>,
    pinned_wildcard: HashMap<String, String>,
    fallback: Option<Arc<CertifiedKey>>,
}

#[derive(Default)]
pub struct DynamicCertResolver {
    index: RwLock<CertIndex>,
}

impl std::fmt::Debug for DynamicCertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.index.read().map(|i| i.by_id.len()).unwrap_or(0);
        f.debug_struct("DynamicCertResolver")
            .field("loaded_certs", &count)
            .finish()
    }
}

impl DynamicCertResolver {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Parses a PEM certificate chain + plaintext private key PEM into a `rustls::sign::CertifiedKey`.
    pub fn build_certified_key(cert_pem: &str, key_pem: &str) -> GatewayResult<Arc<CertifiedKey>> {
        let mut cert_cursor = std::io::Cursor::new(cert_pem.as_bytes());
        let chain: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_cursor)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| GatewayError::Validation(format!("无效的证书 PEM: {e}")))?;
        if chain.is_empty() {
            return Err(GatewayError::Validation(
                "证书 PEM 中没有 CERTIFICATE 区块".to_owned(),
            ));
        }

        let mut key_cursor = std::io::Cursor::new(key_pem.as_bytes());
        let key_der = rustls_pemfile::private_key(&mut key_cursor)
            .map_err(|e| GatewayError::Validation(format!("无效的私钥 PEM: {e}")))?
            .ok_or_else(|| {
                GatewayError::Validation("私钥 PEM 中没有有效的 PRIVATE KEY 区块".to_owned())
            })?;

        let signing_key = any_supported_type(&key_der)
            .map_err(|e| GatewayError::Validation(format!("不支持的私钥算法或格式: {e}")))?;
        Ok(Arc::new(CertifiedKey::new(chain, signing_key)))
    }

    /// Atomically reloads all active certificates and route-level cert pins into memory.
    pub fn reload(&self, certs: &[GatewayCert], routes: &[GatewayRoute], secret_box: &SecretBox) {
        let mut next = CertIndex::default();

        for cert in certs {
            if cert.cert_pem.trim().is_empty() || cert.key_pem_enc.trim().is_empty() {
                continue;
            }
            let key_pem = match secret_box.open(&cert.key_pem_enc) {
                Ok(k) => k,
                Err(e) => {
                    warn!(cert_id = %cert.id, "gateway cert key decrypt failed: {e}");
                    continue;
                }
            };
            let ck = match Self::build_certified_key(&cert.cert_pem, &key_pem) {
                Ok(c) => c,
                Err(e) => {
                    warn!(cert_id = %cert.id, "gateway cert load failed: {e}");
                    continue;
                }
            };

            if next.fallback.is_none() {
                next.fallback = Some(ck.clone());
            }
            next.by_id.insert(cert.id.clone(), ck.clone());

            for dom in &cert.domains {
                let norm = normalize_host(dom);
                if let Some(parent) = norm.strip_prefix("*.") {
                    if !parent.is_empty() {
                        next.wildcard.insert(parent.to_owned(), ck.clone());
                    }
                } else if !norm.is_empty() {
                    next.exact.insert(norm, ck.clone());
                }
            }
        }

        for r in routes {
            if !r.enabled {
                continue;
            }
            let Some(cid) = r.cert_id.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            if !next.by_id.contains_key(cid) {
                continue;
            }
            for dom in &r.domains {
                let norm = normalize_host(dom);
                if let Some(parent) = norm.strip_prefix("*.") {
                    if !parent.is_empty() {
                        next.pinned_wildcard
                            .insert(parent.to_owned(), cid.to_owned());
                    }
                } else if !norm.is_empty() {
                    next.pinned_exact.insert(norm, cid.to_owned());
                }
            }
        }

        if let Ok(mut guard) = self.index.write() {
            *guard = next;
        }
    }

    pub fn loaded_count(&self) -> usize {
        self.index.read().map(|i| i.by_id.len()).unwrap_or(0)
    }
}

impl ResolvesServerCert for DynamicCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let guard = self.index.read().ok()?;
        if let Some(sni) = client_hello.server_name() {
            let host = normalize_host(sni);
            // 1. Explicit route-pinned cert (exact then wildcard)
            if let Some(cid) = guard.pinned_exact.get(&host)
                && let Some(ck) = guard.by_id.get(cid)
            {
                return Some(ck.clone());
            }
            if let Some((_, parent)) = host.split_once('.') {
                if let Some(cid) = guard.pinned_wildcard.get(parent)
                    && let Some(ck) = guard.by_id.get(cid)
                {
                    return Some(ck.clone());
                }
            }
            // 2. Automatic exact domain cert match
            if let Some(ck) = guard.exact.get(&host) {
                return Some(ck.clone());
            }
            // 3. Automatic single-level wildcard cert match (`*.parent`)
            if let Some((_, parent)) = host.split_once('.')
                && let Some(ck) = guard.wildcard.get(parent)
            {
                return Some(ck.clone());
            }
        }
        guard.fallback.clone()
    }
}

pub fn build_tls_server_config(resolver: Arc<DynamicCertResolver>) -> GatewayResult<Arc<ServerConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| GatewayError::Tls(format!("初始化 rustls 协议版本失败: {e}")))?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    // Use HTTP/1.1 ALPN so WebSocket `Upgrade` works consistently across browsers.
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// Builds a `rustls::ClientConfig` for HTTPS upstream dialing (optionally skipping cert verify).
pub fn build_upstream_tls_client_config(insecure: bool) -> GatewayResult<Arc<rustls::ClientConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    if insecure {
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| GatewayError::Tls(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification))
            .with_no_client_auth();
        return Ok(Arc::new(cfg));
    }

    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs_fallback();
    for der in native {
        let _ = roots.add(der);
    }
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| GatewayError::Tls(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn rustls_native_certs_fallback() -> Vec<CertificateDer<'static>> {
    // Load standard Linux/macOS CA bundle paths if present so we don't require extra crates.
    let paths = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/ssl/cert.pem",
    ];
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            let mut cur = std::io::Cursor::new(bytes);
            if let Ok(list) = rustls_pemfile::certs(&mut cur).collect::<Result<Vec<_>, _>>()
                && !list.is_empty()
            {
                return list;
            }
        }
    }
    Vec::new()
}

#[derive(Debug)]
struct NoCertificateVerification;

impl rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
