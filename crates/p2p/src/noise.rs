//! True 1-RTT Noise IK authenticated handshake (`X25519` + `ChaCha20-Poly1305` + `BLAKE3`)
//! carrying `SignedTicket` inside the encrypted initiator flight and binding Ed25519 node identity.

use crate::wire::{HEADER_LEN, OuterHeader, P2pError, PktType, SessionCipher, make_nonce};
use astmora_identity::{Ed25519PublicKey, NodeKeypair, SignedTicket, X25519PublicKey};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey as RawX25519Pub, StaticSecret};
use zeroize::Zeroizing;

const PROTOCOL_NAME: &[u8] = b"Noise_IK_25519_ChaChaPoly_BLAKE3_AstmoraLink_v1";
const HANDSHAKE_SIG_DOMAIN: &[u8] = b"astmora-link/noise-ik-binding/v1\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeInitPayload {
    pub ed25519_pub: Ed25519PublicKey,
    #[serde(with = "serde_bytes_compat")]
    pub ticket_cbor: Vec<u8>,
    pub is_ai_automation: bool,
    #[serde(with = "serde_bytes_compat")]
    pub sig: Vec<u8>,
}

/// Legacy wire representation (encodes `Vec<u8>` as CBOR integer arrays) kept as a secondary
/// fallback when dialing older peers that have not yet upgraded to compact CBOR byte strings.
#[derive(Debug, Clone, Serialize)]
struct LegacyHandshakeInitPayload<'a> {
    ed25519_pub: Ed25519PublicKey,
    ticket_cbor: &'a [u8],
    is_ai_automation: bool,
    sig: &'a [u8],
}

mod serde_bytes_compat {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesOrSeq;
        impl<'de> serde::de::Visitor<'de> for BytesOrSeq {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("CBOR byte string or byte array")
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
        deserializer.deserialize_any(BytesOrSeq)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeRespPayload {
    pub ed25519_pub: Ed25519PublicKey,
    pub virtual_display_only: bool,
    pub sig: Vec<u8>,
}

struct SymmetricState {
    ck: Zeroizing<[u8; 32]>,
    h: [u8; 32],
}

impl SymmetricState {
    fn new(session_id: u64, responder_static_pub: &X25519PublicKey) -> Self {
        let init_hash = *blake3::hash(PROTOCOL_NAME).as_bytes();
        let mut st = Self {
            ck: Zeroizing::new(init_hash),
            h: init_hash,
        };
        st.mix_hash(&session_id.to_be_bytes());
        st.mix_hash(responder_static_pub.as_bytes());
        st
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.h);
        hasher.update(data);
        self.h = *hasher.finalize().as_bytes();
    }

    fn mix_key(&mut self, ikm: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut okm = Zeroizing::new([0u8; 64]);
        let mut hasher = blake3::Hasher::new_keyed(&self.ck);
        hasher.update(ikm);
        hasher.finalize_xof().fill(&mut *okm);
        self.ck.copy_from_slice(&okm[..32]);
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(&okm[32..64]);
        k
    }

    fn encrypt_and_hash(&mut self, key: &[u8; 32], pt: &[u8]) -> Result<Vec<u8>, P2pError> {
        let cipher = ChaCha20Poly1305::new(key.into());
        let nonce = make_nonce(0);
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: pt, aad: &self.h })
            .map_err(|_| P2pError::AeadFailed)?;
        self.mix_hash(&ct);
        Ok(ct)
    }

    fn decrypt_and_hash(&mut self, key: &[u8; 32], ct: &[u8]) -> Result<Vec<u8>, P2pError> {
        let cipher = ChaCha20Poly1305::new(key.into());
        let nonce = make_nonce(0);
        let pt = cipher
            .decrypt(Nonce::from_slice(&nonce), Payload { msg: ct, aad: &self.h })
            .map_err(|_| P2pError::AeadFailed)?;
        self.mix_hash(ct);
        Ok(pt)
    }

    fn split(&self) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
        let mut okm = Zeroizing::new([0u8; 64]);
        let mut hasher = blake3::Hasher::new_keyed(&self.ck);
        hasher.update(b"split-transport-keys");
        hasher.finalize_xof().fill(&mut *okm);
        let mut k1 = Zeroizing::new([0u8; 32]);
        let mut k2 = Zeroizing::new([0u8; 32]);
        k1.copy_from_slice(&okm[..32]);
        k2.copy_from_slice(&okm[32..64]);
        (k1, k2)
    }
}

/// Initiator side of a 1-RTT Noise IK handshake.
pub struct InitiatorHandshake {
    session_id: u64,
    eph_secret: StaticSecret,
    local_static_x: StaticSecret,
    responder_expected_ed: Ed25519PublicKey,
    sym: SymmetricState,
}

impl InitiatorHandshake {
    /// Builds the compact `HandshakeInit` UDP packet (CBOR byte strings -> ~700B, zero IP fragmentation).
    pub fn start(
        session_id: u64,
        local_keys: &NodeKeypair,
        responder_ed_pub: Ed25519PublicKey,
        responder_x_pub: X25519PublicKey,
        signed_ticket: &SignedTicket,
        is_ai_automation: bool,
    ) -> Result<(Self, Vec<u8>), P2pError> {
        Self::start_inner(
            session_id,
            local_keys,
            responder_ed_pub,
            responder_x_pub,
            signed_ticket,
            is_ai_automation,
            false,
        )
    }

    /// Builds a legacy-encoded `HandshakeInit` packet for backwards-compatibility fallback when
    /// dialing older peers that expect CBOR integer arrays instead of CBOR byte strings.
    pub fn start_legacy(
        session_id: u64,
        local_keys: &NodeKeypair,
        responder_ed_pub: Ed25519PublicKey,
        responder_x_pub: X25519PublicKey,
        signed_ticket: &SignedTicket,
        is_ai_automation: bool,
    ) -> Result<(Self, Vec<u8>), P2pError> {
        Self::start_inner(
            session_id,
            local_keys,
            responder_ed_pub,
            responder_x_pub,
            signed_ticket,
            is_ai_automation,
            true,
        )
    }

    fn start_inner(
        session_id: u64,
        local_keys: &NodeKeypair,
        responder_ed_pub: Ed25519PublicKey,
        responder_x_pub: X25519PublicKey,
        signed_ticket: &SignedTicket,
        is_ai_automation: bool,
        legacy_seq_encoding: bool,
    ) -> Result<(Self, Vec<u8>), P2pError> {
        let mut sym = SymmetricState::new(session_id, &responder_x_pub);
        let eph_secret = StaticSecret::random_from_rng(OsRng);
        let eph_pub = RawX25519Pub::from(&eph_secret);
        let local_static_x = StaticSecret::from(*local_keys.x25519_secret_bytes());
        let rs_raw = RawX25519Pub::from(*responder_x_pub.as_bytes());

        // e
        sym.mix_hash(eph_pub.as_bytes());
        // es
        let es = Zeroizing::new(*eph_secret.diffie_hellman(&rs_raw).as_bytes());
        let k1 = sym.mix_key(&*es);
        // s (encrypted under k1)
        let enc_s = sym.encrypt_and_hash(&k1, local_keys.x25519_public().as_bytes())?;
        // ss
        let ss = Zeroizing::new(*local_static_x.diffie_hellman(&rs_raw).as_bytes());
        let k2 = sym.mix_key(&*ss);

        // Bind initiator Ed25519 identity to current handshake transcript hash.
        let sig = local_keys.sign(HANDSHAKE_SIG_DOMAIN, &sym.h);
        let ticket_cbor = signed_ticket.to_cbor_bytes()?;
        let mut payload_bytes = Vec::new();
        if legacy_seq_encoding {
            let legacy = LegacyHandshakeInitPayload {
                ed25519_pub: local_keys.ed25519_public(),
                ticket_cbor: &ticket_cbor,
                is_ai_automation,
                sig: &sig,
            };
            ciborium::into_writer(&legacy, &mut payload_bytes)
                .map_err(|e| P2pError::Codec(e.to_string()))?;
        } else {
            let payload = HandshakeInitPayload {
                ed25519_pub: local_keys.ed25519_public(),
                ticket_cbor,
                is_ai_automation,
                sig: sig.to_vec(),
            };
            ciborium::into_writer(&payload, &mut payload_bytes)
                .map_err(|e| P2pError::Codec(e.to_string()))?;
        }
        let enc_payload = sym.encrypt_and_hash(&k2, &payload_bytes)?;

        // Wire layout: 18B OuterHeader + 32B eph_pub + 48B enc_s + enc_payload
        let hdr = OuterHeader {
            pkt_type: PktType::HandshakeInit,
            session_id,
            counter: 0,
        };
        let mut pkt = Vec::with_capacity(HEADER_LEN + 32 + enc_s.len() + enc_payload.len());
        pkt.extend_from_slice(&hdr.encode());
        pkt.extend_from_slice(eph_pub.as_bytes());
        pkt.extend_from_slice(&enc_s);
        pkt.extend_from_slice(&enc_payload);

        Ok((
            Self {
                session_id,
                eph_secret,
                local_static_x,
                responder_expected_ed: responder_ed_pub,
                sym,
            },
            pkt,
        ))
    }

    /// Processes `HandshakeResp`, verifies responder Ed25519 binding, and derives `SessionCipher`.
    pub fn finish(
        mut self,
        resp_pkt: &[u8],
    ) -> Result<(SessionCipher, HandshakeRespPayload), P2pError> {
        let hdr = OuterHeader::decode(resp_pkt)?;
        if hdr.pkt_type != PktType::HandshakeResp || hdr.session_id != self.session_id {
            return Err(P2pError::Handshake("unexpected handshake response header".into()));
        }
        let body = &resp_pkt[HEADER_LEN..];
        if body.len() < 32 + 16 {
            return Err(P2pError::PacketTooShort);
        }
        let re_bytes: [u8; 32] = body[..32].try_into().unwrap();
        let re_pub = RawX25519Pub::from(re_bytes);
        let enc_payload = &body[32..];

        // re
        self.sym.mix_hash(re_pub.as_bytes());
        // ee
        let ee = Zeroizing::new(*self.eph_secret.diffie_hellman(&re_pub).as_bytes());
        let _ = self.sym.mix_key(&*ee);
        // se
        let se = Zeroizing::new(*self.local_static_x.diffie_hellman(&re_pub).as_bytes());
        let k3 = self.sym.mix_key(&*se);

        let transcript_before_payload = self.sym.h;
        let payload_bytes = self.sym.decrypt_and_hash(&k3, enc_payload)?;
        let resp: HandshakeRespPayload = ciborium::from_reader(payload_bytes.as_slice())
            .map_err(|e| P2pError::Codec(e.to_string()))?;

        if resp.ed25519_pub != self.responder_expected_ed {
            return Err(P2pError::Handshake("responder Ed25519 pubkey mismatch".into()));
        }
        let sig_arr: [u8; 64] = resp
            .sig
            .as_slice()
            .try_into()
            .map_err(|_| P2pError::Handshake("bad responder signature length".into()))?;
        resp.ed25519_pub
            .verify(HANDSHAKE_SIG_DOMAIN, &transcript_before_payload, &sig_arr)
            .map_err(|_| P2pError::Handshake("responder Ed25519 signature invalid".into()))?;

        let (k_i2r, k_r2i) = self.sym.split();
        let cipher = SessionCipher::new(self.session_id, *k_i2r, *k_r2i);
        Ok((cipher, resp))
    }
}

/// Decrypted initiator flight awaiting ticket + local sovereignty policy verification on responder.
pub struct PendingResponderHandshake {
    session_id: u64,
    initiator_eph: RawX25519Pub,
    initiator_static: RawX25519Pub,
    sym: SymmetricState,
    pub init_payload: HandshakeInitPayload,
    pub signed_ticket: SignedTicket,
}

impl PendingResponderHandshake {
    /// Parses, decrypts, and verifies the Ed25519 binding of a `HandshakeInit` UDP packet.
    pub fn receive(init_pkt: &[u8], local_keys: &NodeKeypair) -> Result<Self, P2pError> {
        let hdr = OuterHeader::decode(init_pkt)?;
        if hdr.pkt_type != PktType::HandshakeInit {
            return Err(P2pError::Handshake("expected HandshakeInit".into()));
        }
        let body = &init_pkt[HEADER_LEN..];
        if body.len() < 32 + 48 + 16 {
            return Err(P2pError::PacketTooShort);
        }

        let local_static_x = StaticSecret::from(*local_keys.x25519_secret_bytes());
        let mut sym = SymmetricState::new(hdr.session_id, &local_keys.x25519_public());

        let e_bytes: [u8; 32] = body[..32].try_into().unwrap();
        let e_pub = RawX25519Pub::from(e_bytes);
        let enc_s = &body[32..80];
        let enc_payload = &body[80..];

        // e
        sym.mix_hash(e_pub.as_bytes());
        // es
        let es = Zeroizing::new(*local_static_x.diffie_hellman(&e_pub).as_bytes());
        let k1 = sym.mix_key(&*es);
        // s
        let s_vec = sym.decrypt_and_hash(&k1, enc_s)?;
        let s_bytes: [u8; 32] = s_vec
            .try_into()
            .map_err(|_| P2pError::Handshake("bad initiator static key length".into()))?;
        let s_pub = RawX25519Pub::from(s_bytes);
        // ss
        let ss = Zeroizing::new(*local_static_x.diffie_hellman(&s_pub).as_bytes());
        let k2 = sym.mix_key(&*ss);

        let transcript_before_payload = sym.h;
        let payload_bytes = sym.decrypt_and_hash(&k2, enc_payload)?;
        let init_payload: HandshakeInitPayload = ciborium::from_reader(payload_bytes.as_slice())
            .map_err(|e| P2pError::Codec(e.to_string()))?;

        let sig_arr: [u8; 64] = init_payload
            .sig
            .as_slice()
            .try_into()
            .map_err(|_| P2pError::Handshake("bad initiator signature length".into()))?;
        init_payload
            .ed25519_pub
            .verify(HANDSHAKE_SIG_DOMAIN, &transcript_before_payload, &sig_arr)
            .map_err(|_| P2pError::Handshake("initiator Ed25519 signature invalid".into()))?;

        let signed_ticket = SignedTicket::from_cbor_bytes(&init_payload.ticket_cbor)?;

        Ok(Self {
            session_id: hdr.session_id,
            initiator_eph: e_pub,
            initiator_static: s_pub,
            sym,
            init_payload,
            signed_ticket,
        })
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Completes the responder handshake after ticket & policy checks succeed.
    pub fn accept(
        mut self,
        local_keys: &NodeKeypair,
        virtual_display_only: bool,
    ) -> Result<(SessionCipher, Vec<u8>), P2pError> {
        let re_secret = StaticSecret::random_from_rng(OsRng);
        let re_pub = RawX25519Pub::from(&re_secret);

        // re
        self.sym.mix_hash(re_pub.as_bytes());
        // ee
        let ee = Zeroizing::new(*re_secret.diffie_hellman(&self.initiator_eph).as_bytes());
        let _ = self.sym.mix_key(&*ee);
        // se
        let se = Zeroizing::new(*re_secret.diffie_hellman(&self.initiator_static).as_bytes());
        let k3 = self.sym.mix_key(&*se);

        let sig = local_keys.sign(HANDSHAKE_SIG_DOMAIN, &self.sym.h);
        let resp = HandshakeRespPayload {
            ed25519_pub: local_keys.ed25519_public(),
            virtual_display_only,
            sig: sig.to_vec(),
        };
        let mut resp_bytes = Vec::new();
        ciborium::into_writer(&resp, &mut resp_bytes)
            .map_err(|e| P2pError::Codec(e.to_string()))?;
        let enc_payload = self.sym.encrypt_and_hash(&k3, &resp_bytes)?;

        let hdr = OuterHeader {
            pkt_type: PktType::HandshakeResp,
            session_id: self.session_id,
            counter: 0,
        };
        let mut pkt = Vec::with_capacity(HEADER_LEN + 32 + enc_payload.len());
        pkt.extend_from_slice(&hdr.encode());
        pkt.extend_from_slice(re_pub.as_bytes());
        pkt.extend_from_slice(&enc_payload);

        let (k_i2r, k_r2i) = self.sym.split();
        // Responder transmits with r2i and receives with i2r.
        let cipher = SessionCipher::new(self.session_id, *k_r2i, *k_i2r);
        Ok((cipher, pkt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Channel;
    use astmora_identity::{Capability, CapabilitySet, CapabilityTicket};

    #[test]
    fn noise_ik_1rtt_handshake_and_transport_keys() {
        let server = NodeKeypair::generate();
        let alice = NodeKeypair::generate();
        let bob = NodeKeypair::generate();
        let now = 1_795_680_000;

        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: "personal.test".into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_1".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Control]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed = SignedTicket::sign(&ticket, &server).unwrap();

        let (init_state, init_pkt) = InitiatorHandshake::start(
            0xfeed_face,
            &alice,
            bob.ed25519_public(),
            bob.x25519_public(),
            &signed,
            false,
        )
        .unwrap();

        let pending = PendingResponderHandshake::receive(&init_pkt, &bob).unwrap();
        assert_eq!(pending.init_payload.ed25519_pub, alice.ed25519_public());
        let (bob_cipher, resp_pkt) = pending.accept(&bob, false).unwrap();
        let (alice_cipher, resp_payload) = init_state.finish(&resp_pkt).unwrap();
        assert_eq!(resp_payload.ed25519_pub, bob.ed25519_public());

        let msg_ab = alice_cipher.seal_data(Channel::Control, b"ping").unwrap();
        let (_, dec_ab) = bob_cipher.open(&msg_ab).unwrap();
        assert_eq!(&dec_ab[1..], b"ping");

        let msg_ba = bob_cipher.seal_data(Channel::Control, b"pong").unwrap();
        let (_, dec_ba) = alice_cipher.open(&msg_ba).unwrap();
        assert_eq!(&dec_ba[1..], b"pong");

        // Ensure compact HandshakeInit stays well below 1272B/1472B MTU and legacy fallback decodes cleanly.
        assert!(
            init_pkt.len() < 950,
            "compact HandshakeInit too large ({} bytes); risk of UDP fragmentation!",
            init_pkt.len()
        );
        let (legacy_init, legacy_pkt) = InitiatorHandshake::start_legacy(
            0xfeed_f00d,
            &alice,
            bob.ed25519_public(),
            bob.x25519_public(),
            &signed,
            false,
        )
        .unwrap();
        let pending_legacy = PendingResponderHandshake::receive(&legacy_pkt, &bob).unwrap();
        let (_bob_leg, resp_leg) = pending_legacy.accept(&bob, false).unwrap();
        let (_alice_leg, _) = legacy_init.finish(&resp_leg).unwrap();
    }
}
