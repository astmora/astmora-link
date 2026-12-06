//! On-demand zero-TUN `PeerLink` transport engine for Astmora Link.
//!
//! - Outer wire framing (`0xA2`, 64-bit `session_id`, monotonic AEAD nonce + 2048-bit replay window)
//! - True 1-RTT Noise IK handshake carrying signed `CapabilityTicket`
//! - Zero-knowledge stateless UDP `RelayServer` with built-in RFC 5389 STUN
//! - Happy Eyeballs (relay head-start + concurrent direct probing + atomic Path Migration)
//! - Reliable multi-stream `Ch2` multiplexing (`KCP` + `yamux`) for Action RPC & TCP port forwarding

pub mod birthday_punch;
pub mod link;
pub mod mux;
pub mod noise;
pub mod relay;
pub mod stun;
pub mod wire;

pub use birthday_punch::{
    BirthdayPeerInput, BirthdayPunchPlan, BirthdayPunchScheduler, BirthdayRole,
    choose_birthday_role, generate_birthday_ports,
};

pub use link::{
    AcceptedPeerLink, ConnectConfig, PathSnapshot, PeerLink, PeerLinkEndpoint, PeerPathKind,
    bind_high_throughput_std_udp,
};
pub use mux::{PeerStream, StreamHeader, StreamKind, read_framed_json, write_framed_json};
pub use relay::RelayServer;
pub use wire::{Channel, HEADER_LEN, MAGIC_VER, OuterHeader, P2pError, PktType, SessionCipher};
