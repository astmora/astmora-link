//! Bridge connecting `astmora-tun`'s on-demand `TunRouter` to `ControlClient` & `PeerLink`.

use crate::client::ControlClient;
use crate::exit_network::ExitNetworkManager;
use astmora_identity::{Capability, CapabilitySet, EffectivePermissions, NodeId, NodeKeypair};
use astmora_p2p::{ConnectConfig, PeerLinkEndpoint};
use astmora_tun::router::{BoxDialFuture, TunDialer, TunPeerLink};
use rand::RngCore;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Weak};

/// Implements `astmora_tun::TunDialer` for a running `Node`, establishing an encrypted `PeerLink`
/// via 1-RTT `ConnectNodeRequest -> ConnectGrant` only when the first TUN packet hits a standby peer.
/// Reuses the node's STUN-mapped `PeerLinkEndpoint` UDP socket so cross-NAT simultaneous hole punching works!
pub struct NodeTunDialer {
    control: Arc<ControlClient>,
    endpoint: Arc<PeerLinkEndpoint>,
    local_keys: Arc<NodeKeypair>,
    requested_caps: CapabilitySet,
    exit_manager: Option<Weak<ExitNetworkManager>>,
}

impl NodeTunDialer {
    pub fn new(
        control: Arc<ControlClient>,
        endpoint: Arc<PeerLinkEndpoint>,
        local_keys: Arc<NodeKeypair>,
        requested_caps: CapabilitySet,
    ) -> Self {
        Self {
            control,
            endpoint,
            local_keys,
            requested_caps,
            exit_manager: None,
        }
    }

    pub fn with_exit_manager(mut self, exit_manager: Arc<ExitNetworkManager>) -> Self {
        self.exit_manager = Some(Arc::downgrade(&exit_manager));
        self
    }
}

impl TunDialer for NodeTunDialer {
    fn dial_tun_peer<'a>(&'a self, dst_node_id: NodeId, dst_vip: Ipv4Addr) -> BoxDialFuture<'a> {
        Box::pin(async move {
            let session_id = rand::rngs::OsRng.next_u64();
            let req_caps = self
                .requested_caps
                .union(&CapabilitySet::from_iter([Capability::ExitNode]));
            let grant = self
                .control
                .request_connect_node(session_id, dst_node_id, None, req_caps, vec![])
                .await
                .map_err(|e| e.to_string())?;

            let raw_candidates: Vec<SocketAddr> =
                grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
            let direct_candidates = if let Some(em) = self.exit_manager.as_ref().and_then(Weak::upgrade) {
                let filtered = em.filter_direct_candidates(raw_candidates);
                em.record_peer_underlay_endpoints(dst_node_id, &filtered);
                filtered
            } else {
                raw_candidates
            };
            let link = self
                .endpoint
                .connect(ConnectConfig {
                    session_id: grant.session_id,
                    local_keys: self.local_keys.clone(),
                    remote_node_id: grant.dst_node_id,
                    remote_ed25519_pub: grant.dst_ed25519_pub,
                    remote_x25519_pub: grant.dst_x25519_pub,
                    direct_candidates,
                    relay_addr: grant.relay_addrs.first().copied(),
                    signed_ticket: grant.ticket,
                    signed_relay_ticket: Some(grant.relay_ticket),
                    is_ai_automation: false,
                    idle_timeout: None,
                })
                .await
                .map_err(|e| e.to_string())?;

            Ok(TunPeerLink {
                node_id: dst_node_id,
                peer_vip: dst_vip,
                link: Arc::new(link),
                permissions: EffectivePermissions {
                    caps: CapabilitySet::from_iter([
                        Capability::Tun,
                        Capability::PortForward,
                        Capability::ExitNode,
                    ]),
                    allowed_targets: vec![],
                    allowed_actions: None,
                    virtual_display_only: false,
                },
            })
        })
    }
}
