//! Cryptographic node identity, VM clone detection, Ed25519 capability tickets,
//! and local sovereignty dual-lock evaluation for Astmora Link.
//!
//! Pure Rust, zero async, zero GUI/FFmpeg dependencies so every platform
//! (personal control server, stateless relay, desktop/headless node, CLI/AI agent,
//! Android, and HarmonyOS NEXT) shares the exact same verification logic.

pub mod caps;
pub mod device;
pub mod ticket;

/// Unified reverse-DNS application package / bundle identifier across all platforms.
pub const APP_BUNDLE_ID: &str = "ai.astmora.moralink";

pub use caps::{
    Capability, CapabilitySet, EffectivePermissions, InboundConfirmation, InboundMode,
    LocalSovereigntyPolicy, PolicyDenyReason, PortProtocol, TargetRule, intersect_targets,
};
pub use device::{
    Ed25519PublicKey, HostFingerprint, IdentityError, IdentityLoadStatus, LoadedIdentity, NodeCode,
    NodeId, NodeKeypair, X25519PublicKey, load_or_create_identity, peek_identity_node_id,
};
pub use ticket::{
    CapabilityTicket, DEFAULT_RELAY_TICKET_TTL_SECS, DEFAULT_TICKET_TTL_SECS, RelayTicket,
    ReplayCache, RevocationSet, RevokeTarget, SignedRelayTicket, SignedTicket, TicketError,
    TicketVerifier,
};
