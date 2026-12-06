use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

use chrono::{Datelike, TimeZone, Utc};
use rand::RngCore;
use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use rustls::{
    ServerConfig,
    crypto::ring::sign::any_supported_type,
    sign::CertifiedKey,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tracing::{info, warn};

use crate::{
    error::{NetcapError, NetcapResult},
    models::CaInfo,
};

const CA_CERT_FILENAME: &str = "netcap-ca-cert.pem";
const CA_KEY_FILENAME: &str = "netcap-ca-key.pem";
const CA_ORG: &str = "MoraLink";
const CA_CN: &str = "MoraLink Capture Root CA";
const LEAF_CACHE_CAP: usize = 512;

struct LeafCertCache {
    map: HashMap<String, Arc<ServerConfig>>,
    order: VecDeque<String>,
}

impl LeafCertCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, host: &str) -> Option<Arc<ServerConfig>> {
        self.map.get(host).cloned()
    }

    fn insert(&mut self, host: String, cfg: Arc<ServerConfig>) {
        if self.map.contains_key(&host) {
            self.map.insert(host, cfg);
            return;
        }
        while self.order.len() >= LEAF_CACHE_CAP {
            if let Some(evict) = self.order.pop_front() {
                self.map.remove(&evict);
            }
        }
        self.order.push_back(host.clone());
        self.map.insert(host, cfg);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

struct CaBundle {
    cert_der: Vec<u8>,
    cert_pem: String,
    key_pkcs8_der: Vec<u8>,
    subject_der: Vec<u8>,
    ski_20: [u8; 20],
    leaf_pkcs8_der: Vec<u8>,
    info: CaInfo,
}

/// Manages the local interception Root CA and dynamically issues leaf TLS `ServerConfig`s
/// per target host/IP for HTTP/HTTPS MITM capture.
pub struct CaAuthority {
    state_dir: Option<PathBuf>,
    bundle: RwLock<Arc<CaBundle>>,
    leaf_cache: Mutex<LeafCertCache>,
}

impl CaAuthority {
    pub fn load_or_create(state_dir: Option<PathBuf>) -> NetcapResult<Self> {
        let bundle = if let Some(ref dir) = state_dir {
            match Self::try_load_from_dir(dir) {
                Ok(Some(loaded)) => loaded,
                Ok(None) => {
                    let generated = generate_ca_bundle()?;
                    if let Err(e) = persist_ca_bundle(dir, &generated) {
                        warn!(%e, "failed to persist netcap CA bundle; using in-memory CA");
                    }
                    generated
                }
                Err(e) => {
                    warn!(%e, "existing netcap CA bundle invalid; regenerating");
                    let generated = generate_ca_bundle()?;
                    if let Err(pe) = persist_ca_bundle(dir, &generated) {
                        warn!(%pe, "failed to persist regenerated netcap CA bundle");
                    }
                    generated
                }
            }
        } else {
            generate_ca_bundle()?
        };

        Ok(Self {
            state_dir,
            bundle: RwLock::new(Arc::new(bundle)),
            leaf_cache: Mutex::new(LeafCertCache::new()),
        })
    }

    fn try_load_from_dir(dir: &Path) -> NetcapResult<Option<CaBundle>> {
        let cert_path = dir.join(CA_CERT_FILENAME);
        let key_path = dir.join(CA_KEY_FILENAME);
        if !cert_path.exists() || !key_path.exists() {
            return Ok(None);
        }
        let cert_pem = std::fs::read_to_string(&cert_path)?;
        let key_pem = std::fs::read_to_string(&key_path)?;
        let bundle = load_ca_bundle_from_pem(&cert_pem, &key_pem)?;
        info!(hash = %bundle.info.subject_hash_old, "loaded persisted netcap Root CA");
        Ok(Some(bundle))
    }

    pub fn regenerate(&self) -> NetcapResult<CaInfo> {
        let fresh = generate_ca_bundle()?;
        if let Some(ref dir) = self.state_dir {
            persist_ca_bundle(dir, &fresh)?;
        }
        let info = fresh.info.clone();
        *self.bundle.write().unwrap() = Arc::new(fresh);
        self.leaf_cache.lock().unwrap().clear();
        Ok(info)
    }

    pub fn info(&self) -> CaInfo {
        self.bundle.read().unwrap().info.clone()
    }

    pub fn cert_pem(&self) -> String {
        self.bundle.read().unwrap().cert_pem.clone()
    }

    pub fn cert_der(&self) -> Vec<u8> {
        self.bundle.read().unwrap().cert_der.clone()
    }

    pub fn issue_server_config_for_host(&self, raw_host: &str) -> NetcapResult<Arc<ServerConfig>> {
        let host = normalize_host_for_cert(raw_host);
        if host.is_empty() {
            return Err(NetcapError::Invalid("empty target host for TLS leaf".into()));
        }

        if let Some(cached) = self.leaf_cache.lock().unwrap().get(&host) {
            return Ok(cached);
        }

        let bundle = self.bundle.read().unwrap().clone();
        let leaf_der = sign_leaf_cert_der(&bundle, &host)?;
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(bundle.leaf_pkcs8_der.clone()));
        let signing_key = any_supported_type(&key_der)
            .map_err(|e| NetcapError::Tls(format!("load leaf signing key failed: {e}")))?;

        let certified = Arc::new(CertifiedKey::new(
            vec![
                CertificateDer::from(leaf_der),
                CertificateDer::from(bundle.cert_der.clone()),
            ],
            signing_key,
        ));

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| NetcapError::Tls(format!("TLS server config version error: {e}")))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(FixedCertResolver(certified)));
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let cfg = Arc::new(cfg);

        self.leaf_cache.lock().unwrap().insert(host, cfg.clone());
        Ok(cfg)
    }
}

#[derive(Debug)]
struct FixedCertResolver(Arc<CertifiedKey>);

impl rustls::server::ResolvesServerCert for FixedCertResolver {
    fn resolve(
        &self,
        _client_hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

fn normalize_host_for_cert(raw: &str) -> String {
    let s = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    s
}

fn persist_ca_bundle(dir: &Path, bundle: &CaBundle) -> NetcapResult<()> {
    std::fs::create_dir_all(dir)?;
    let cert_path = dir.join(CA_CERT_FILENAME);
    let key_path = dir.join(CA_KEY_FILENAME);
    std::fs::write(&cert_path, &bundle.cert_pem)?;
    let key_pem = encode_pem("PRIVATE KEY", &bundle.key_pkcs8_der);
    std::fs::write(&key_path, &key_pem)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn generate_ec_p256_pkcs8() -> NetcapResult<Vec<u8>> {
    let rng = SystemRandom::new();
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|e| NetcapError::Ca(format!("generate ECDSA P-256 key failed: {e}")))?;
    Ok(doc.as_ref().to_vec())
}

fn generate_ca_bundle() -> NetcapResult<CaBundle> {
    let ca_pkcs8 = generate_ec_p256_pkcs8()?;
    let leaf_pkcs8 = generate_ec_p256_pkcs8()?;
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca_pkcs8, &rng)
        .map_err(|e| NetcapError::Ca(format!("load generated CA key failed: {e}")))?;

    let now_secs = Utc::now().timestamp();
    let not_before = now_secs - 86_400;
    let not_after = now_secs + 3650 * 86_400;

    let mut serial = random_serial();
    let subject_der = der_ca_name(CA_ORG, CA_CN);
    let pub_bytes = kp.public_key().as_ref();
    let ski_20 = compute_ski_20(pub_bytes);
    let spki = der_ec_p256_spki(pub_bytes);
    let sig_alg = der_ecdsa_sha256_alg_id();

    let mut validity_body = der_x509_time(not_before);
    validity_body.extend_from_slice(&der_x509_time(not_after));
    let validity = der_wrap(0x30, &validity_body);

    // Extensions: BasicConstraints(CA=true, critical), KeyUsage(digitalSignature|keyCertSign|cRLSign, critical), SKI
    let mut exts_body = Vec::new();
    exts_body.extend_from_slice(&der_ext_basic_constraints(true));
    exts_body.extend_from_slice(&der_ext_key_usage(&[0x01, 0x86]));
    exts_body.extend_from_slice(&der_ext_ski(&ski_20));
    let exts_seq = der_wrap(0x30, &exts_body);
    let exts_ctx3 = der_wrap(0xA3, &exts_seq);

    let mut tbs_body = der_wrap(0xA0, &der_integer_u64(2)); // X.509 v3
    tbs_body.extend_from_slice(&der_integer_bytes(&serial));
    let _ = &mut serial;
    tbs_body.extend_from_slice(&sig_alg);
    tbs_body.extend_from_slice(&subject_der); // issuer
    tbs_body.extend_from_slice(&validity);
    tbs_body.extend_from_slice(&subject_der); // subject
    tbs_body.extend_from_slice(&spki);
    tbs_body.extend_from_slice(&exts_ctx3);
    let tbs = der_wrap(0x30, &tbs_body);

    let sig = kp
        .sign(&rng, &tbs)
        .map_err(|e| NetcapError::Ca(format!("sign Root CA failed: {e}")))?;

    let mut cert_body = tbs;
    cert_body.extend_from_slice(&sig_alg);
    cert_body.extend_from_slice(&der_bit_string(sig.as_ref()));
    let cert_der = der_wrap(0x30, &cert_body);
    let cert_pem = encode_pem("CERTIFICATE", &cert_der);

    let info = build_ca_info(&cert_der, &subject_der, not_before, not_after);
    Ok(CaBundle {
        cert_der,
        cert_pem,
        key_pkcs8_der: ca_pkcs8,
        subject_der,
        ski_20,
        leaf_pkcs8_der: leaf_pkcs8,
        info,
    })
}

fn load_ca_bundle_from_pem(cert_pem: &str, key_pem: &str) -> NetcapResult<CaBundle> {
    let mut cert_cur = std::io::Cursor::new(cert_pem.as_bytes());
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_cur)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| NetcapError::Ca(format!("parse CA cert PEM failed: {e}")))?;
    let cert_der = certs
        .first()
        .ok_or_else(|| NetcapError::Ca("no CERTIFICATE block in CA PEM".into()))?
        .as_ref()
        .to_vec();

    let mut key_cur = std::io::Cursor::new(key_pem.as_bytes());
    let key = rustls_pemfile::private_key(&mut key_cur)
        .map_err(|e| NetcapError::Ca(format!("parse CA key PEM failed: {e}")))?
        .ok_or_else(|| NetcapError::Ca("no PRIVATE KEY block in CA key PEM".into()))?;
    let key_pkcs8_der = key.secret_der().to_vec();

    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &key_pkcs8_der, &rng)
        .map_err(|e| NetcapError::Ca(format!("invalid CA PKCS#8 ECDSA P-256 key: {e}")))?;

    let (subject_der, nb, na) = extract_cert_subject_and_validity(&cert_der)?;
    if na <= Utc::now().timestamp() {
        return Err(NetcapError::Ca("persisted CA certificate expired".into()));
    }

    let ski_20 = compute_ski_20(kp.public_key().as_ref());
    let leaf_pkcs8_der = generate_ec_p256_pkcs8()?;
    let info = build_ca_info(&cert_der, &subject_der, nb, na);

    Ok(CaBundle {
        cert_der,
        cert_pem: cert_pem.to_string(),
        key_pkcs8_der,
        subject_der,
        ski_20,
        leaf_pkcs8_der,
        info,
    })
}

fn sign_leaf_cert_der(ca: &CaBundle, host: &str) -> NetcapResult<Vec<u8>> {
    let rng = SystemRandom::new();
    let ca_kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca.key_pkcs8_der, &rng)
        .map_err(|e| NetcapError::Ca(format!("load CA signing key failed: {e}")))?;
    let leaf_kp =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca.leaf_pkcs8_der, &rng)
            .map_err(|e| NetcapError::Ca(format!("load leaf key failed: {e}")))?;

    let now_secs = Utc::now().timestamp();
    let not_before = now_secs - 86_400;
    let not_after = now_secs + 365 * 86_400;

    let serial = random_serial();
    let cn: String = host.chars().take(64).collect();
    let subject_der = der_name_cn(&cn);
    let spki = der_ec_p256_spki(leaf_kp.public_key().as_ref());
    let sig_alg = der_ecdsa_sha256_alg_id();

    let mut validity_body = der_x509_time(not_before);
    validity_body.extend_from_slice(&der_x509_time(not_after));
    let validity = der_wrap(0x30, &validity_body);

    let mut exts_body = Vec::new();
    exts_body.extend_from_slice(&der_ext_basic_constraints(false));
    exts_body.extend_from_slice(&der_ext_key_usage(&[0x05, 0xA0]));
    exts_body.extend_from_slice(&der_ext_eku_server_auth());
    exts_body.extend_from_slice(&der_ext_san_host(host));
    exts_body.extend_from_slice(&der_ext_aki(&ca.ski_20));
    let exts_seq = der_wrap(0x30, &exts_body);
    let exts_ctx3 = der_wrap(0xA3, &exts_seq);

    let mut tbs_body = der_wrap(0xA0, &der_integer_u64(2)); // v3
    tbs_body.extend_from_slice(&der_integer_bytes(&serial));
    tbs_body.extend_from_slice(&sig_alg);
    tbs_body.extend_from_slice(&ca.subject_der); // issuer
    tbs_body.extend_from_slice(&validity);
    tbs_body.extend_from_slice(&subject_der); // subject
    tbs_body.extend_from_slice(&spki);
    tbs_body.extend_from_slice(&exts_ctx3);
    let tbs = der_wrap(0x30, &tbs_body);

    let sig = ca_kp
        .sign(&rng, &tbs)
        .map_err(|e| NetcapError::Ca(format!("sign leaf cert failed: {e}")))?;

    let mut cert_body = tbs;
    cert_body.extend_from_slice(&sig_alg);
    cert_body.extend_from_slice(&der_bit_string(sig.as_ref()));
    Ok(der_wrap(0x30, &cert_body))
}

fn build_ca_info(cert_der: &[u8], subject_der: &[u8], nb: i64, na: i64) -> CaInfo {
    let fp = digest(&SHA256, cert_der);
    let sha256_fingerprint = hex::encode_upper(fp.as_ref());
    let subject_hash_old = subject_hash_old_from_der(subject_der);
    let android_filename = format!("{subject_hash_old}.0");
    CaInfo {
        subject: format!("O={CA_ORG}, CN={CA_CN}"),
        sha256_fingerprint,
        subject_hash_old,
        android_filename,
        not_before_ms: nb * 1000,
        not_after_ms: na * 1000,
    }
}

/// Computes OpenSSL `X509_NAME_hash_old` (MD5 of raw Subject DER SEQUENCE,
/// first 4 bytes interpreted as little-endian u32, formatted as 8 lowercase hex chars).
pub fn subject_hash_old_from_der(subject_der: &[u8]) -> String {
    let md5_digest = md5(subject_der);
    let val = u32::from_le_bytes([md5_digest[0], md5_digest[1], md5_digest[2], md5_digest[3]]);
    format!("{val:08x}")
}

fn compute_ski_20(pub_uncompressed: &[u8]) -> [u8; 20] {
    let d = digest(&SHA256, pub_uncompressed);
    let mut out = [0u8; 20];
    out.copy_from_slice(&d.as_ref()[..20]);
    out
}

fn random_serial() -> [u8; 16] {
    let mut serial = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut serial);
    serial[0] &= 0x7F;
    if serial[0] == 0 {
        serial[0] = 0x01;
    }
    serial
}

pub fn encode_pem(label: &str, der: &[u8]) -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    let b64 = B64.encode(der);
    let mut out = String::new();
    out.push_str(&format!("-----BEGIN {label}-----\n"));
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

// ── Minimal ASN.1 DER encoder & parser ──────────────────────────────────────

fn der_wrap(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_integer_u64(v: u64) -> Vec<u8> {
    let bytes = v.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    der_integer_bytes(&bytes[first_nz..])
}

fn der_integer_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut trimmed = bytes;
    while trimmed.len() > 1 && trimmed[0] == 0 && (trimmed[1] & 0x80) == 0 {
        trimmed = &trimmed[1..];
    }
    if trimmed.is_empty() {
        return der_wrap(0x02, &[0]);
    }
    if trimmed[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(trimmed.len() + 1);
        padded.push(0);
        padded.extend_from_slice(trimmed);
        der_wrap(0x02, &padded)
    } else {
        der_wrap(0x02, trimmed)
    }
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(0);
    body.extend_from_slice(bytes);
    der_wrap(0x03, &body)
}

fn der_oid(arcs: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    if arcs.len() >= 2 {
        body.push((arcs[0] * 40 + arcs[1]) as u8);
        for &arc in &arcs[2..] {
            let mut stack = [0u8; 5];
            let mut n = 0usize;
            let mut v = arc;
            stack[n] = (v & 0x7F) as u8;
            n += 1;
            v >>= 7;
            while v > 0 {
                stack[n] = ((v & 0x7F) as u8) | 0x80;
                n += 1;
                v >>= 7;
            }
            for i in (0..n).rev() {
                body.push(stack[i]);
            }
        }
    }
    der_wrap(0x06, &body)
}

fn der_ecdsa_sha256_alg_id() -> Vec<u8> {
    der_wrap(0x30, &der_oid(&[1, 2, 840, 10045, 4, 3, 2]))
}

fn der_ec_p256_spki(pub_uncompressed: &[u8]) -> Vec<u8> {
    let mut alg_body = der_oid(&[1, 2, 840, 10045, 2, 1]);
    alg_body.extend_from_slice(&der_oid(&[1, 2, 840, 10045, 3, 1, 7]));
    let alg = der_wrap(0x30, &alg_body);
    let mut spki_body = alg;
    spki_body.extend_from_slice(&der_bit_string(pub_uncompressed));
    der_wrap(0x30, &spki_body)
}

fn der_rdn(oid: &[u32], value: &str) -> Vec<u8> {
    let mut atv = der_oid(oid);
    atv.extend_from_slice(&der_wrap(0x0C, value.as_bytes()));
    der_wrap(0x31, &der_wrap(0x30, &atv))
}

fn der_ca_name(org: &str, cn: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&der_rdn(&[2, 5, 4, 10], org));
    body.extend_from_slice(&der_rdn(&[2, 5, 4, 3], cn));
    der_wrap(0x30, &body)
}

fn der_name_cn(cn: &str) -> Vec<u8> {
    der_wrap(0x30, &der_rdn(&[2, 5, 4, 3], cn))
}

fn der_x509_time(unix_ts: i64) -> Vec<u8> {
    let dt = Utc
        .timestamp_opt(unix_ts, 0)
        .single()
        .unwrap_or_else(Utc::now);
    if dt.year() <= 2049 {
        let s = dt.format("%y%m%d%H%M%SZ").to_string();
        der_wrap(0x17, s.as_bytes())
    } else {
        let s = dt.format("%Y%m%d%H%M%SZ").to_string();
        der_wrap(0x18, s.as_bytes())
    }
}

fn der_extension(oid: &[u32], critical: bool, extn_value: &[u8]) -> Vec<u8> {
    let mut body = der_oid(oid);
    if critical {
        body.extend_from_slice(&[0x01, 0x01, 0xFF]);
    }
    body.extend_from_slice(&der_wrap(0x04, extn_value));
    der_wrap(0x30, &body)
}

fn der_ext_basic_constraints(is_ca: bool) -> Vec<u8> {
    let val = if is_ca {
        der_wrap(0x30, &[0x01, 0x01, 0xFF])
    } else {
        der_wrap(0x30, &[])
    };
    der_extension(&[2, 5, 29, 19], true, &val)
}

fn der_ext_key_usage(bitstring_raw: &[u8]) -> Vec<u8> {
    let val = der_wrap(0x03, bitstring_raw);
    der_extension(&[2, 5, 29, 15], true, &val)
}

fn der_ext_eku_server_auth() -> Vec<u8> {
    let seq = der_wrap(0x30, &der_oid(&[1, 3, 6, 1, 5, 5, 7, 3, 1]));
    der_extension(&[2, 5, 29, 37], false, &seq)
}

fn der_ext_ski(ski_20: &[u8; 20]) -> Vec<u8> {
    let oct = der_wrap(0x04, ski_20);
    der_extension(&[2, 5, 29, 14], false, &oct)
}

fn der_ext_aki(ca_ski_20: &[u8; 20]) -> Vec<u8> {
    let key_id = der_wrap(0x80, ca_ski_20);
    let seq = der_wrap(0x30, &key_id);
    der_extension(&[2, 5, 29, 35], false, &seq)
}

fn der_ext_san_host(host: &str) -> Vec<u8> {
    let entry = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => der_wrap(0x87, &v4.octets()),
        Ok(IpAddr::V6(v6)) => der_wrap(0x87, &v6.octets()),
        Err(_) => der_wrap(0x82, host.as_bytes()),
    };
    let seq = der_wrap(0x30, &entry);
    der_extension(&[2, 5, 29, 17], false, &seq)
}

struct DerElem<'a> {
    tag: u8,
    total_slice: &'a [u8],
    content: &'a [u8],
    rest: &'a [u8],
}

fn read_der(input: &[u8]) -> Option<DerElem<'_>> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let first_len = input[1];
    let (len, hdr_len) = if first_len < 0x80 {
        (first_len as usize, 2usize)
    } else {
        let n = (first_len & 0x7F) as usize;
        if n == 0 || n > 4 || input.len() < 2 + n {
            return None;
        }
        let mut l = 0usize;
        for &b in &input[2..2 + n] {
            l = (l << 8) | (b as usize);
        }
        (l, 2 + n)
    };
    if input.len() < hdr_len + len {
        return None;
    }
    Some(DerElem {
        tag,
        total_slice: &input[..hdr_len + len],
        content: &input[hdr_len..hdr_len + len],
        rest: &input[hdr_len + len..],
    })
}

fn extract_cert_subject_and_validity(der: &[u8]) -> NetcapResult<(Vec<u8>, i64, i64)> {
    let cert = read_der(der)
        .filter(|e| e.tag == 0x30)
        .ok_or_else(|| NetcapError::Ca("invalid X.509 cert DER".into()))?;
    let tbs = read_der(cert.content)
        .filter(|e| e.tag == 0x30)
        .ok_or_else(|| NetcapError::Ca("invalid TBSCertificate".into()))?;
    let mut cur = tbs.content;
    if let Some(el) = read_der(cur)
        && el.tag == 0xA0
    {
        cur = el.rest;
    }
    cur = read_der(cur)
        .ok_or_else(|| NetcapError::Ca("missing serialNumber".into()))?
        .rest;
    cur = read_der(cur)
        .ok_or_else(|| NetcapError::Ca("missing signature".into()))?
        .rest;
    cur = read_der(cur)
        .ok_or_else(|| NetcapError::Ca("missing issuer".into()))?
        .rest;
    let validity_el = read_der(cur)
        .ok_or_else(|| NetcapError::Ca("missing validity".into()))?;
    let (nb, na) = parse_validity_pair(validity_el.content)?;
    cur = validity_el.rest;
    let subject_el = read_der(cur)
        .ok_or_else(|| NetcapError::Ca("missing subject".into()))?;
    Ok((subject_el.total_slice.to_vec(), nb, na))
}

fn parse_validity_pair(bytes: &[u8]) -> NetcapResult<(i64, i64)> {
    let t1 = read_der(bytes).ok_or_else(|| NetcapError::Ca("missing notBefore".into()))?;
    let t2 = read_der(t1.rest).ok_or_else(|| NetcapError::Ca("missing notAfter".into()))?;
    Ok((
        parse_asn1_time(t1.tag, t1.content)?,
        parse_asn1_time(t2.tag, t2.content)?,
    ))
}

fn parse_asn1_time(tag: u8, bytes: &[u8]) -> NetcapResult<i64> {
    let s = std::str::from_utf8(bytes)
        .map_err(|_| NetcapError::Ca("non-UTF8 ASN.1 time".into()))?;
    let dt = match tag {
        0x17 if s.len() == 13 && s.ends_with('Z') => {
            let yy: i32 = s[0..2]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid UTCTime year".into()))?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            let m: u32 = s[2..4]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid UTCTime month".into()))?;
            let d: u32 = s[4..6]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid UTCTime day".into()))?;
            let hh: u32 = s[6..8]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid UTCTime hour".into()))?;
            let mm: u32 = s[8..10]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid UTCTime min".into()))?;
            let ss: u32 = s[10..12]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid UTCTime sec".into()))?;
            Utc.with_ymd_and_hms(year, m, d, hh, mm, ss)
                .single()
                .ok_or_else(|| NetcapError::Ca("invalid UTCTime calendar date".into()))?
        }
        0x18 if s.len() == 15 && s.ends_with('Z') => {
            let year: i32 = s[0..4]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid GeneralizedTime year".into()))?;
            let m: u32 = s[4..6]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid GeneralizedTime month".into()))?;
            let d: u32 = s[6..8]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid GeneralizedTime day".into()))?;
            let hh: u32 = s[8..10]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid GeneralizedTime hour".into()))?;
            let mm: u32 = s[10..12]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid GeneralizedTime min".into()))?;
            let ss: u32 = s[12..14]
                .parse()
                .map_err(|_| NetcapError::Ca("invalid GeneralizedTime sec".into()))?;
            Utc.with_ymd_and_hms(year, m, d, hh, mm, ss)
                .single()
                .ok_or_else(|| NetcapError::Ca("invalid GeneralizedTime calendar date".into()))?
        }
        _ => return Err(NetcapError::Ca("unsupported ASN.1 time tag/format".into())),
    };
    Ok(dt.timestamp())
}

// ── Pure-Rust RFC 1321 MD5 (solely for OpenSSL subject_hash_old) ────────────

fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            let off = i * 4;
            *w = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}
