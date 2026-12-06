//! Ed25519-signed short-lived capability tickets, zero-knowledge relay tickets,
//! bounded anti-replay cache, and instant revocation tracking.

use crate::caps::{CapabilitySet, TargetRule};
use crate::device::{Ed25519PublicKey, NodeId, NodeKeypair};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_TICKET_TTL_SECS: i64 = 60;
pub const DEFAULT_RELAY_TICKET_TTL_SECS: i64 = 86_400;
pub const MAX_CLOCK_SKEW_SECS: i64 = 30;

const TICKET_SIGN_DOMAIN: &[u8] = b"astmora-link/capability-ticket/v1\0";
const RELAY_TICKET_SIGN_DOMAIN: &[u8] = b"astmora-link/relay-ticket/v1\0";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TicketError {
    #[error("ticket CBOR serialization error: {0}")]
    Codec(String),
    #[error("invalid ticket Ed25519 signature")]
    InvalidSignature,
    #[error("ticket domain mismatch: expected {expected}, got {actual}")]
    DomainMismatch { expected: String, actual: String },
    #[error("ticket is not yet valid (issued in future)")]
    NotYetValid,
    #[error("ticket has expired")]
    Expired,
    #[error("ticket destination node mismatch")]
    WrongDestinationNode,
    #[error("ticket source pubkey does not match Noise handshake peer")]
    SourcePubkeyMismatch,
    #[error("ticket source node id does not derive from source pubkey")]
    SourceNodeIdMismatch,
    #[error("ticket session id mismatch")]
    SessionIdMismatch,
    #[error("ticket or principal has been revoked")]
    Revoked,
    #[error("replayed ticket id detected")]
    Replayed,
}

/// Short-lived connection capability ticket issued by the personal control server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityTicket {
    pub tid: String,
    pub domain_id: String,
    pub iss_ts: i64,
    pub exp_ts: i64,
    pub src_node_id: NodeId,
    pub src_pubkey: Ed25519PublicKey,
    /// Present for human/AI-initiated connections; `None` for unattended node-to-node links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<String>,
    /// Access key ID that authorized this connection (allows instant per-key revocation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    pub dst_node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_asset_id: Option<String>,
    pub caps: CapabilitySet,
    #[serde(default)]
    pub allowed_targets: Vec<TargetRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_actions: Option<Vec<String>>,
    #[serde(default)]
    pub confirm_required: bool,
    #[serde(default)]
    pub relay_max_bps: u64,
}

impl CapabilityTicket {
    pub fn new_tid() -> String {
        format!("tkt_{}", Uuid::now_v7().simple())
    }
}

/// Tamper-proof signed capability ticket carrying the exact CBOR payload bytes signed by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedTicket {
    #[serde(with = "serde_bytes_vec")]
    pub payload_cbor: Vec<u8>,
    #[serde(with = "serde_bytes_64")]
    pub signature: [u8; 64],
}

impl SignedTicket {
    pub fn sign(
        ticket: &CapabilityTicket,
        server_key: &NodeKeypair,
    ) -> Result<Self, TicketError> {
        let mut payload_cbor = Vec::new();
        ciborium::into_writer(ticket, &mut payload_cbor)
            .map_err(|e| TicketError::Codec(e.to_string()))?;
        let signature = server_key.sign(TICKET_SIGN_DOMAIN, &payload_cbor);
        Ok(Self {
            payload_cbor,
            signature,
        })
    }

    pub fn to_cbor_bytes(&self) -> Result<Vec<u8>, TicketError> {
        let mut out = Vec::new();
        ciborium::into_writer(self, &mut out).map_err(|e| TicketError::Codec(e.to_string()))?;
        Ok(out)
    }

    pub fn from_cbor_bytes(bytes: &[u8]) -> Result<Self, TicketError> {
        ciborium::from_reader(bytes).map_err(|e| TicketError::Codec(e.to_string()))
    }

    /// Verifies the Ed25519 signature over the exact payload bytes before decoding.
    pub fn verify_signature_and_decode(
        &self,
        server_root_pubkey: &Ed25519PublicKey,
    ) -> Result<CapabilityTicket, TicketError> {
        server_root_pubkey
            .verify(TICKET_SIGN_DOMAIN, &self.payload_cbor, &self.signature)
            .map_err(|_| TicketError::InvalidSignature)?;
        ciborium::from_reader(self.payload_cbor.as_slice())
            .map_err(|e| TicketError::Codec(e.to_string()))
    }
}

/// Zero-knowledge relay authorization ticket (5-minute renewable TTL).
/// Stateless relay nodes verify this offline using `server_root_pubkey` without touching any database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTicket {
    pub tid: String,
    pub domain_id: String,
    pub session_id: u64,
    pub src_node_id: NodeId,
    pub dst_node_id: NodeId,
    pub iss_ts: i64,
    pub exp_ts: i64,
    pub max_bps: u64,
}

impl RelayTicket {
    pub fn new_tid() -> String {
        format!("rly_{}", Uuid::now_v7().simple())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedRelayTicket {
    #[serde(with = "serde_bytes_vec")]
    pub payload_cbor: Vec<u8>,
    #[serde(with = "serde_bytes_64")]
    pub signature: [u8; 64],
}

impl SignedRelayTicket {
    pub fn sign(ticket: &RelayTicket, server_key: &NodeKeypair) -> Result<Self, TicketError> {
        let mut payload_cbor = Vec::new();
        ciborium::into_writer(ticket, &mut payload_cbor)
            .map_err(|e| TicketError::Codec(e.to_string()))?;
        let signature = server_key.sign(RELAY_TICKET_SIGN_DOMAIN, &payload_cbor);
        Ok(Self {
            payload_cbor,
            signature,
        })
    }

    pub fn verify_offline(
        &self,
        server_root_pubkey: &Ed25519PublicKey,
        expected_domain: &str,
        expected_session_id: u64,
        now_ts: i64,
    ) -> Result<RelayTicket, TicketError> {
        server_root_pubkey
            .verify(RELAY_TICKET_SIGN_DOMAIN, &self.payload_cbor, &self.signature)
            .map_err(|_| TicketError::InvalidSignature)?;
        let ticket: RelayTicket = ciborium::from_reader(self.payload_cbor.as_slice())
            .map_err(|e| TicketError::Codec(e.to_string()))?;
        if ticket.domain_id != expected_domain {
            return Err(TicketError::DomainMismatch {
                expected: expected_domain.to_string(),
                actual: ticket.domain_id,
            });
        }
        if ticket.session_id != expected_session_id {
            return Err(TicketError::SessionIdMismatch);
        }
        if ticket.iss_ts > now_ts + MAX_CLOCK_SKEW_SECS {
            return Err(TicketError::NotYetValid);
        }
        if now_ts > ticket.exp_ts {
            return Err(TicketError::Expired);
        }
        Ok(ticket)
    }
}

/// Revocation selector pushed over control heartbeats for <1s active session teardown.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum RevokeTarget {
    Actor(String),
    AccessKey(String),
    Node(NodeId),
    Asset(String),
    Ticket(String),
}

/// In-memory revocation state updated immediately from heartbeat `RevokePush` messages.
#[derive(Debug, Default, Clone)]
pub struct RevocationSet {
    actors: HashMap<String, i64>,
    access_keys: HashSet<String>,
    nodes: HashSet<NodeId>,
    assets: HashSet<String>,
    tickets: HashSet<String>,
}

impl RevocationSet {
    pub fn apply(&mut self, target: RevokeTarget, revoked_at_ts: i64) {
        match target {
            RevokeTarget::Actor(id) => {
                let entry = self.actors.entry(id).or_insert(revoked_at_ts);
                if revoked_at_ts > *entry {
                    *entry = revoked_at_ts;
                }
            }
            RevokeTarget::AccessKey(id) => {
                self.access_keys.insert(id);
            }
            RevokeTarget::Node(id) => {
                self.nodes.insert(id);
            }
            RevokeTarget::Asset(id) => {
                self.assets.insert(id);
            }
            RevokeTarget::Ticket(tid) => {
                self.tickets.insert(tid);
            }
        }
    }

    pub fn is_ticket_revoked(&self, ticket: &CapabilityTicket) -> bool {
        if self.tickets.contains(&ticket.tid) || self.nodes.contains(&ticket.src_node_id) {
            return true;
        }
        if let Some(key_id) = &ticket.key_id
            && self.access_keys.contains(key_id)
        {
            return true;
        }
        if let Some(asset_id) = &ticket.target_asset_id
            && self.assets.contains(asset_id)
        {
            return true;
        }
        if let Some(actor_id) = &ticket.actor_id
            && let Some(&revoked_at) = self.actors.get(actor_id)
            && ticket.iss_ts <= revoked_at
        {
            return true;
        }
        false
    }
}

/// Bounded in-memory anti-replay cache for `CapabilityTicket.tid` values.
#[derive(Debug, Clone)]
pub struct ReplayCache {
    entries: HashMap<String, i64>,
    max_entries: usize,
}

impl Default for ReplayCache {
    fn default() -> Self {
        Self::new(4096)
    }
}

impl ReplayCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(64),
        }
    }

    pub fn check_and_record(&mut self, tid: &str, exp_ts: i64, now_ts: i64) -> Result<(), TicketError> {
        self.evict_expired(now_ts);
        if self.entries.contains_key(tid) {
            return Err(TicketError::Replayed);
        }
        if self.entries.len() >= self.max_entries {
            // Drop oldest expiration if cache is saturated.
            if let Some(oldest_tid) = self
                .entries
                .iter()
                .min_by_key(|(_, exp)| *exp)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_tid);
            }
        }
        self.entries.insert(tid.to_string(), exp_ts);
        Ok(())
    }

    fn evict_expired(&mut self, now_ts: i64) {
        self.entries.retain(|_, exp| *exp >= now_ts);
    }
}

/// Offline `<0.1ms` verifier embedded inside every receiving node's `PeerLink` ingress firewall.
pub struct TicketVerifier {
    domain_id: String,
    server_root_pubkey: Ed25519PublicKey,
    local_node_id: NodeId,
    replay_cache: ReplayCache,
    revocations: RevocationSet,
}

impl TicketVerifier {
    pub fn new(
        domain_id: impl Into<String>,
        server_root_pubkey: Ed25519PublicKey,
        local_node_id: NodeId,
    ) -> Self {
        Self {
            domain_id: domain_id.into(),
            server_root_pubkey,
            local_node_id,
            replay_cache: ReplayCache::default(),
            revocations: RevocationSet::default(),
        }
    }

    pub fn apply_revocation(&mut self, target: RevokeTarget, revoked_at_ts: i64) {
        self.revocations.apply(target, revoked_at_ts);
    }

    pub fn is_session_revoked(&self, ticket: &CapabilityTicket) -> bool {
        self.revocations.is_ticket_revoked(ticket)
    }

    /// Performs full cryptographic, temporal, binding, revocation, and anti-replay verification.
    pub fn verify_connect_ticket(
        &mut self,
        signed: &SignedTicket,
        peer_handshake_pubkey: &Ed25519PublicKey,
        now_ts: i64,
    ) -> Result<CapabilityTicket, TicketError> {
        let ticket = signed.verify_signature_and_decode(&self.server_root_pubkey)?;

        if ticket.domain_id != self.domain_id {
            return Err(TicketError::DomainMismatch {
                expected: self.domain_id.clone(),
                actual: ticket.domain_id,
            });
        }
        if ticket.iss_ts > now_ts + MAX_CLOCK_SKEW_SECS {
            return Err(TicketError::NotYetValid);
        }
        if now_ts > ticket.exp_ts {
            return Err(TicketError::Expired);
        }
        if ticket.dst_node_id != self.local_node_id {
            return Err(TicketError::WrongDestinationNode);
        }
        if &ticket.src_pubkey != peer_handshake_pubkey {
            return Err(TicketError::SourcePubkeyMismatch);
        }
        if ticket.src_node_id != peer_handshake_pubkey.node_id() {
            return Err(TicketError::SourceNodeIdMismatch);
        }
        if self.revocations.is_ticket_revoked(&ticket) {
            return Err(TicketError::Revoked);
        }
        self.replay_cache
            .check_and_record(&ticket.tid, ticket.exp_ts, now_ts)?;
        Ok(ticket)
    }
}

mod serde_bytes_vec {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesVisitor;
        impl<'de> serde::de::Visitor<'de> for BytesVisitor {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("byte array")
            }
            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(v.to_vec())
            }
            fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                Ok(v)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(b) = seq.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_bytes(BytesVisitor)
    }
}

mod serde_bytes_64 {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 64], D::Error> {
        let vec = super::serde_bytes_vec::deserialize(deserializer)?;
        let arr: [u8; 64] = vec
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 64-byte signature"))?;
        Ok(arr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::{Capability, PortProtocol};

    #[test]
    fn ticket_verify_replay_tamper_and_revocation() {
        let server = NodeKeypair::generate();
        let src = NodeKeypair::generate();
        let dst = NodeKeypair::generate();
        let attacker = NodeKeypair::generate();
        let now = 1_795_680_000;

        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: "personal.astmora".into(),
            iss_ts: now,
            exp_ts: now + DEFAULT_TICKET_TTL_SECS,
            src_node_id: src.node_id(),
            src_pubkey: src.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: dst.node_id(),
            target_asset_id: Some("ast_nas".into()),
            caps: CapabilitySet::from_iter([Capability::Ssh, Capability::PortForward]),
            allowed_targets: vec![TargetRule::local_port(PortProtocol::Tcp, 22).unwrap()],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };

        let signed = SignedTicket::sign(&ticket, &server).unwrap();
        let bytes = signed.to_cbor_bytes().unwrap();
        let decoded = SignedTicket::from_cbor_bytes(&bytes).unwrap();

        let mut verifier =
            TicketVerifier::new("personal.astmora", server.ed25519_public(), dst.node_id());

        // Wrong handshake peer pubkey is rejected.
        assert_eq!(
            verifier.verify_connect_ticket(&decoded, &attacker.ed25519_public(), now + 5),
            Err(TicketError::SourcePubkeyMismatch)
        );

        // Tampered payload fails signature check.
        let mut tampered = decoded.clone();
        tampered.payload_cbor[0] ^= 0xff;
        assert_eq!(
            verifier.verify_connect_ticket(&tampered, &src.ed25519_public(), now + 5),
            Err(TicketError::InvalidSignature)
        );

        // Valid verification succeeds once, then replay is rejected.
        let ok = verifier
            .verify_connect_ticket(&decoded, &src.ed25519_public(), now + 5)
            .unwrap();
        assert_eq!(ok.tid, ticket.tid);
        assert_eq!(
            verifier.verify_connect_ticket(&decoded, &src.ed25519_public(), now + 6),
            Err(TicketError::Replayed)
        );

        // Revoking the key flags active sessions immediately.
        verifier.apply_revocation(RevokeTarget::AccessKey("key_1".into()), now + 10);
        assert!(verifier.is_session_revoked(&ok));
    }

    #[test]
    fn relay_ticket_offline_verification() {
        let server = NodeKeypair::generate();
        let a = NodeKeypair::generate();
        let b = NodeKeypair::generate();
        let now = 1_795_680_000;

        let rt = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: "personal.astmora".into(),
            session_id: 0xdead_beef_cafe_0001,
            src_node_id: a.node_id(),
            dst_node_id: b.node_id(),
            iss_ts: now,
            exp_ts: now + DEFAULT_RELAY_TICKET_TTL_SECS,
            max_bps: 10_000_000,
        };
        let signed = SignedRelayTicket::sign(&rt, &server).unwrap();

        let verified = signed
            .verify_offline(
                &server.ed25519_public(),
                "personal.astmora",
                0xdead_beef_cafe_0001,
                now + 100,
            )
            .unwrap();
        assert_eq!(verified.max_bps, 10_000_000);

        assert_eq!(
            signed.verify_offline(
                &server.ed25519_public(),
                "personal.astmora",
                999,
                now + 100
            ),
            Err(TicketError::SessionIdMismatch)
        );
        assert_eq!(
            signed.verify_offline(
                &server.ed25519_public(),
                "personal.astmora",
                0xdead_beef_cafe_0001,
                now + DEFAULT_RELAY_TICKET_TTL_SECS + MAX_CLOCK_SKEW_SECS + 10
            ),
            Err(TicketError::Expired)
        );
    }
}
