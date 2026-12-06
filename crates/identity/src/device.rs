//! Cryptographic node identity (`Ed25519` + `X25519`), 9-digit readable node code,
//! local host fingerprint hashing, and automatic VM-clone identity rotation.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519RawPublic, StaticSecret};
use zeroize::Zeroizing;

const NODE_ID_DOMAIN: &[u8] = b"astmora-link/node-id/v1\0";
const NODE_CODE_DOMAIN: &[u8] = b"astmora-link/node-code/v1\0";
const HOST_FP_DOMAIN: &[u8] = b"astmora-link/host-fp/v1\0";

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("invalid node id format: {0}")]
    InvalidNodeId(String),
    #[error("invalid node code format: {0}")]
    InvalidNodeCode(String),
    #[error("invalid base64 key encoding: {0}")]
    InvalidBase64(String),
    #[error("invalid key length: expected {expected} bytes, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },
    #[error("invalid ed25519 public key")]
    InvalidEd25519Key,
    #[error("signature verification failed")]
    BadSignature,
    #[error("identity file i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("identity file serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Immutable 128-bit node identifier derived via domain-separated BLAKE3 of the Ed25519 public key.
/// Canonical text representation: `node_<32 lowercase hex chars>`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId([u8; 16]);

impl NodeId {
    pub fn from_ed25519(pubkey: &Ed25519PublicKey) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(NODE_ID_DOMAIN);
        hasher.update(pubkey.as_bytes());
        let hash = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&hash.as_bytes()[..16]);
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node_{}", hex::encode(self.0))
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({self})")
    }
}

impl FromStr for NodeId {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = s
            .strip_prefix("node_")
            .ok_or_else(|| IdentityError::InvalidNodeId(s.to_string()))?;
        if raw.len() != 32 {
            return Err(IdentityError::InvalidNodeId(s.to_string()));
        }
        let decoded =
            hex::decode(raw).map_err(|_| IdentityError::InvalidNodeId(s.to_string()))?;
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&decoded);
        Ok(Self(bytes))
    }
}

impl Serialize for NodeId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        NodeId::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// 9-digit human-readable node code (`000000000`..=`999999999`), displayed as `XXX XXX XXX`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeCode(u32);

impl NodeCode {
    pub fn from_ed25519_hint(pubkey: &Ed25519PublicKey) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(NODE_CODE_DOMAIN);
        hasher.update(pubkey.as_bytes());
        let hash = hasher.finalize();
        let n = u64::from_be_bytes(hash.as_bytes()[..8].try_into().unwrap());
        // Avoid leading zero so codes are always readable 9-digit numbers in 100_000_000..=999_999_999.
        Self(100_000_000 + (n % 900_000_000) as u32)
    }

    pub fn from_raw(value: u32) -> Result<Self, IdentityError> {
        if value >= 1_000_000_000 {
            return Err(IdentityError::InvalidNodeCode(value.to_string()));
        }
        Ok(Self(value))
    }

    pub fn canonical_digits(&self) -> String {
        format!("{:09}", self.0)
    }

    pub fn formatted(&self) -> String {
        let d = self.canonical_digits();
        format!("{} {} {}", &d[0..3], &d[3..6], &d[6..9])
    }

    pub fn as_u32(&self) -> u32 {
        self.0
    }
}

impl fmt::Display for NodeCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.formatted())
    }
}

impl fmt::Debug for NodeCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeCode({})", self.formatted())
    }
}

impl FromStr for NodeCode {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let digits: String = s
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        if digits.len() != 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(IdentityError::InvalidNodeCode(s.to_string()));
        }
        let val: u32 = digits
            .parse()
            .map_err(|_| IdentityError::InvalidNodeCode(s.to_string()))?;
        Self::from_raw(val)
    }
}

impl Serialize for NodeCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical_digits())
    }
}

impl<'de> Deserialize<'de> for NodeCode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        NodeCode::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// Ed25519 public key wrapper with domain-separated strict verification.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ed25519PublicKey([u8; 32]);

impl Ed25519PublicKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self, IdentityError> {
        VerifyingKey::from_bytes(&bytes).map_err(|_| IdentityError::InvalidEd25519Key)?;
        Ok(Self(bytes))
    }

    pub fn from_base64(encoded: &str) -> Result<Self, IdentityError> {
        let raw = B64
            .decode(encoded.trim())
            .map_err(|e| IdentityError::InvalidBase64(e.to_string()))?;
        if raw.len() != 32 {
            return Err(IdentityError::InvalidKeyLength {
                expected: 32,
                actual: raw.len(),
            });
        }
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        Self::from_bytes(bytes)
    }

    pub fn to_base64(&self) -> String {
        B64.encode(self.0)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn node_id(&self) -> NodeId {
        NodeId::from_ed25519(self)
    }

    /// Strict Ed25519 verification with explicit domain separation prefix.
    pub fn verify(&self, domain: &[u8], msg: &[u8], signature: &[u8; 64]) -> Result<(), IdentityError> {
        let vk = VerifyingKey::from_bytes(&self.0).map_err(|_| IdentityError::InvalidEd25519Key)?;
        let sig = Signature::from_bytes(signature);
        let payload = domain_prefixed(domain, msg);
        vk.verify_strict(&payload, &sig)
            .map_err(|_| IdentityError::BadSignature)
    }
}

impl fmt::Debug for Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ed25519PublicKey({})", self.to_base64())
    }
}

impl Serialize for Ed25519PublicKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for Ed25519PublicKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ed25519PublicKey::from_base64(&s).map_err(serde::de::Error::custom)
    }
}

/// X25519 public key wrapper for Noise IK/XX session key agreement.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct X25519PublicKey([u8; 32]);

impl X25519PublicKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn from_base64(encoded: &str) -> Result<Self, IdentityError> {
        let raw = B64
            .decode(encoded.trim())
            .map_err(|e| IdentityError::InvalidBase64(e.to_string()))?;
        if raw.len() != 32 {
            return Err(IdentityError::InvalidKeyLength {
                expected: 32,
                actual: raw.len(),
            });
        }
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        Ok(Self(bytes))
    }

    pub fn to_base64(&self) -> String {
        B64.encode(self.0)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for X25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "X25519PublicKey({})", self.to_base64())
    }
}

impl Serialize for X25519PublicKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for X25519PublicKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        X25519PublicKey::from_base64(&s).map_err(serde::de::Error::custom)
    }
}

/// Node long-term cryptographic keypair (Ed25519 identity + X25519 Noise static secret).
/// Secret material is zeroized on drop.
pub struct NodeKeypair {
    signing: SigningKey,
    x25519_secret: StaticSecret,
}

impl NodeKeypair {
    pub fn generate() -> Self {
        let signing = SigningKey::generate(&mut OsRng);
        let x25519_secret = StaticSecret::random_from_rng(OsRng);
        Self {
            signing,
            x25519_secret,
        }
    }

    pub fn from_secret_bytes(ed25519_secret: [u8; 32], x25519_secret: [u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(&ed25519_secret),
            x25519_secret: StaticSecret::from(x25519_secret),
        }
    }

    pub fn ed25519_public(&self) -> Ed25519PublicKey {
        Ed25519PublicKey(self.signing.verifying_key().to_bytes())
    }

    pub fn x25519_public(&self) -> X25519PublicKey {
        X25519PublicKey(*X25519RawPublic::from(&self.x25519_secret).as_bytes())
    }

    pub fn node_id(&self) -> NodeId {
        NodeId::from_ed25519(&self.ed25519_public())
    }

    pub fn node_code_hint(&self) -> NodeCode {
        NodeCode::from_ed25519_hint(&self.ed25519_public())
    }

    pub fn ed25519_secret_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.signing.to_bytes())
    }

    pub fn x25519_secret_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.x25519_secret.to_bytes())
    }

    /// Domain-separated Ed25519 signing.
    pub fn sign(&self, domain: &[u8], msg: &[u8]) -> [u8; 64] {
        let payload = domain_prefixed(domain, msg);
        self.signing.sign(&payload).to_bytes()
    }

    /// X25519 Diffie-Hellman shared secret.
    pub fn dh(&self, peer: &X25519PublicKey) -> Zeroizing<[u8; 32]> {
        let shared = self
            .x25519_secret
            .diffie_hellman(&X25519RawPublic::from(*peer.as_bytes()));
        Zeroizing::new(*shared.as_bytes())
    }
}

impl fmt::Debug for NodeKeypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeKeypair")
            .field("node_id", &self.node_id())
            .field("ed25519_public", &self.ed25519_public())
            .field("x25519_public", &self.x25519_public())
            .finish_non_exhaustive()
    }
}

fn domain_prefixed(domain: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(domain.len() + 8 + msg.len());
    out.extend_from_slice(domain);
    out.extend_from_slice(&(msg.len() as u64).to_be_bytes());
    out.extend_from_slice(msg);
    out
}

/// One-way BLAKE3 hash of the local OS machine identifier for VM clone detection.
/// Raw OS identifiers are never persisted or transmitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFingerprint(String);

impl HostFingerprint {
    /// Derives a one-way BLAKE3 fingerprint hash from a raw machine identifier.
    pub fn from_raw_hint(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return None;
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update(HOST_FP_DOMAIN);
        hasher.update(normalized.as_bytes());
        Some(Self(hasher.finalize().to_hex().to_string()))
    }

    /// Detects the current host's OS machine identifier (Linux `/etc/machine-id` or Windows `MachineGuid`).
    pub fn detect_current() -> Option<Self> {
        detect_os_machine_id().and_then(|raw| Self::from_raw_hint(&raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
fn detect_os_machine_id() -> Option<String> {
    for path in [
        "/etc/machine-id",
        "/var/lib/dbus/machine-id",
        "/sys/class/dmi/id/product_uuid",
    ] {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn detect_os_machine_id() -> Option<String> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: *mut core::ffi::c_void,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut core::ffi::c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }
    const HKEY_LOCAL_MACHINE: *mut core::ffi::c_void = -2147483646isize as *mut _;
    const RRF_RT_REG_SZ_WOW6464: u32 = 0x0001_0002;
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0"
        .encode_utf16()
        .collect();
    let value: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
    let mut buf = [0u16; 128];
    let mut bytes = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ_WOW6464,
            core::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 || bytes < 2 {
        return None;
    }
    let u16_len = ((bytes as usize) / 2).min(buf.len());
    let raw = String::from_utf16_lossy(&buf[..u16_len]);
    let clean = raw.trim_end_matches('\0').trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

#[cfg(not(any(
    all(target_os = "linux", not(target_env = "ohos")),
    target_os = "windows"
)))]
fn detect_os_machine_id() -> Option<String> {
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityLoadStatus {
    Created,
    Loaded,
    RotatedDueToClone { previous_node_id: NodeId },
}

#[derive(Debug)]
pub struct LoadedIdentity {
    pub keypair: NodeKeypair,
    pub status: IdentityLoadStatus,
}

#[derive(Serialize, Deserialize)]
struct PersistedIdentity {
    version: u8,
    ed25519_secret_b64: String,
    x25519_secret_b64: String,
    host_fingerprint_hash: Option<String>,
    created_at: i64,
}

/// Loads an existing identity from `path`, creates a new one if absent, or automatically
/// rotates to a fresh keypair when `current_host_fp` differs from the stored host fingerprint
/// (preventing VM / disk-image clones from colliding on the same `NodeId`).
pub fn load_or_create_identity(
    path: &Path,
    current_host_fp: Option<&HostFingerprint>,
) -> Result<LoadedIdentity, IdentityError> {
    if path.exists() {
        let raw = std::fs::read_to_string(path)?;
        let stored: PersistedIdentity = serde_json::from_str(&raw)?;
        let ed_bytes = decode_secret_32(&stored.ed25519_secret_b64)?;
        let x_bytes = decode_secret_32(&stored.x25519_secret_b64)?;
        let existing = NodeKeypair::from_secret_bytes(*ed_bytes, *x_bytes);

        let cloned = match (stored.host_fingerprint_hash.as_deref(), current_host_fp) {
            (Some(saved), Some(curr)) => saved != curr.as_str(),
            _ => false,
        };

        if cloned {
            let previous_node_id = existing.node_id();
            let rotated = NodeKeypair::generate();
            persist_identity(path, &rotated, current_host_fp)?;
            return Ok(LoadedIdentity {
                keypair: rotated,
                status: IdentityLoadStatus::RotatedDueToClone { previous_node_id },
            });
        }

        // Backfill fingerprint if file was created before host fingerprint was available.
        if stored.host_fingerprint_hash.is_none() && current_host_fp.is_some() {
            persist_identity(path, &existing, current_host_fp)?;
        }

        return Ok(LoadedIdentity {
            keypair: existing,
            status: IdentityLoadStatus::Loaded,
        });
    }

    let fresh = NodeKeypair::generate();
    persist_identity(path, &fresh, current_host_fp)?;
    Ok(LoadedIdentity {
        keypair: fresh,
        status: IdentityLoadStatus::Created,
    })
}

/// Reads an existing identity file without creating, writing, or rotating it,
/// returning its `NodeId` if valid.
pub fn peek_identity_node_id(path: &Path) -> Option<NodeId> {
    let raw = std::fs::read_to_string(path).ok()?;
    let stored: PersistedIdentity = serde_json::from_str(&raw).ok()?;
    let ed_bytes = decode_secret_32(&stored.ed25519_secret_b64).ok()?;
    let x_bytes = decode_secret_32(&stored.x25519_secret_b64).ok()?;
    Some(NodeKeypair::from_secret_bytes(*ed_bytes, *x_bytes).node_id())
}

fn decode_secret_32(encoded: &str) -> Result<Zeroizing<[u8; 32]>, IdentityError> {
    let raw = Zeroizing::new(
        B64.decode(encoded.trim())
            .map_err(|e| IdentityError::InvalidBase64(e.to_string()))?,
    );
    if raw.len() != 32 {
        return Err(IdentityError::InvalidKeyLength {
            expected: 32,
            actual: raw.len(),
        });
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&raw);
    Ok(out)
}

fn persist_identity(
    path: &Path,
    keypair: &NodeKeypair,
    host_fp: Option<&HostFingerprint>,
) -> Result<(), IdentityError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let ed_sec = keypair.ed25519_secret_bytes();
    let x_sec = keypair.x25519_secret_bytes();
    let payload = PersistedIdentity {
        version: 1,
        ed25519_secret_b64: B64.encode(*ed_sec),
        x25519_secret_b64: B64.encode(*x_sec),
        host_fingerprint_hash: host_fp.map(|fp| fp.as_str().to_string()),
        created_at: now,
    };
    let serialized = Zeroizing::new(serde_json::to_vec_pretty(&payload)?);

    let tmp_path = path.with_extension("key.tmp");
    write_restricted_file(&tmp_path, serialized.as_slice())?;
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

fn write_restricted_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keypair_sign_verify_and_domain_separation() {
        let kp = NodeKeypair::generate();
        let sig = kp.sign(b"domain-a", b"hello link");
        assert!(kp.ed25519_public().verify(b"domain-a", b"hello link", &sig).is_ok());
        assert!(kp.ed25519_public().verify(b"domain-b", b"hello link", &sig).is_err());
        assert!(kp.ed25519_public().verify(b"domain-a", b"tampered", &sig).is_err());

        let parsed: NodeId = kp.node_id().to_string().parse().unwrap();
        assert_eq!(parsed, kp.node_id());

        let code = kp.node_code_hint();
        let reparsed: NodeCode = code.formatted().parse().unwrap();
        assert_eq!(reparsed, code);
    }

    #[test]
    fn vm_clone_detection_rotates_identity_automatically() {
        let dir = std::env::temp_dir().join(format!("astmora-id-test-{}", uuid::Uuid::now_v7()));
        let path = dir.join("identity.key");
        let fp_orig = HostFingerprint::from_raw_hint("machine-uuid-original").unwrap();
        let fp_clone = HostFingerprint::from_raw_hint("machine-uuid-cloned").unwrap();

        let first = load_or_create_identity(&path, Some(&fp_orig)).unwrap();
        assert_eq!(first.status, IdentityLoadStatus::Created);

        let second = load_or_create_identity(&path, Some(&fp_orig)).unwrap();
        assert_eq!(second.status, IdentityLoadStatus::Loaded);
        assert_eq!(second.keypair.node_id(), first.keypair.node_id());

        let third = load_or_create_identity(&path, Some(&fp_clone)).unwrap();
        assert_eq!(
            third.status,
            IdentityLoadStatus::RotatedDueToClone {
                previous_node_id: first.keypair.node_id()
            }
        );
        assert_ne!(third.keypair.node_id(), first.keypair.node_id());

        let fourth = load_or_create_identity(&path, Some(&fp_clone)).unwrap();
        assert_eq!(fourth.status, IdentityLoadStatus::Loaded);
        assert_eq!(fourth.keypair.node_id(), third.keypair.node_id());

        assert_eq!(peek_identity_node_id(&path), Some(third.keypair.node_id()));
        let missing = dir.join("nonexistent-identity.key");
        assert_eq!(peek_identity_node_id(&missing), None);
        assert!(!missing.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
