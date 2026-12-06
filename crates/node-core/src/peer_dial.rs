//! On-demand `Ch2` streams to peer nodes, shared by the userspace proxy and the local DNS resolver.

use crate::client::{ControlClient, NodeCoreError};
use crate::exit_network::ExitNetworkManager;
use crate::proxy::ProxyRouteTarget;
use astmora_identity::{Capability, CapabilitySet, NodeId, NodeKeypair, PortProtocol};
use astmora_p2p::{ConnectConfig, PeerLink, PeerLinkEndpoint, PeerStream, StreamHeader, StreamKind};
use rand::RngCore;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock, Weak};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;

/// A TCP stream to a destination reached through the exit node.
pub trait ExitStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> ExitStream for T {}

/// Owned stream to a destination reached through the exit node.
pub type BoxExitStream = Box<dyn ExitStream>;

/// Reaches TCP destinations through the exit node.
pub trait ExitTcpDialer: Send + Sync {
    fn open<'a>(
        &'a self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<BoxExitStream>> + Send + 'a>>;

    /// Drops the link to the exit. A peer that restarted leaves the old link looking alive while
    /// nothing ever answers on it, so the next stream has to go over a fresh one.
    fn reset(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Dials one encrypted `PeerLink` per destination on first use and keeps it for later streams.
pub struct PeerDialer {
    control: Arc<ControlClient>,
    endpoint: Arc<PeerLinkEndpoint>,
    local_keys: Arc<NodeKeypair>,
    exit_manager: Option<Weak<ExitNetworkManager>>,
    /// Keyed by `(dst_node_id, via_exit_node)` so mesh links and exit-capable links never collide.
    links: Mutex<HashMap<(NodeId, bool), Arc<PeerLink>>>,
}

impl PeerDialer {
    pub fn new(
        control: Arc<ControlClient>,
        endpoint: Arc<PeerLinkEndpoint>,
        local_keys: Arc<NodeKeypair>,
    ) -> Self {
        Self {
            control,
            endpoint,
            local_keys,
            exit_manager: None,
            links: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_exit_manager(mut self, exit_manager: Arc<ExitNetworkManager>) -> Self {
        self.exit_manager = Some(Arc::downgrade(&exit_manager));
        self
    }

    /// Opens a TCP stream to `target` over an encrypted `PeerLink`, dialling the peer if needed.
    pub async fn open_stream(&self, target: &ProxyRouteTarget) -> Result<PeerStream, NodeCoreError> {
        let hdr = StreamHeader {
            stream: StreamKind::PortForward {
                host: target.remote_host.clone(),
                proto: PortProtocol::Tcp,
                port: target.remote_port,
            },
        };
        let cacheable = target.target_asset_id.is_none();

        // Fast path: reuse existing live encrypted PeerLink if targeting node directly.
        if cacheable
            && let Some(link) = self.cached_link(target.dst_node_id, target.via_exit_node).await
        {
            if let Ok(stream) = link.open_stream(hdr.clone()).await {
                return Ok(stream);
            }
            self.links
                .lock()
                .await
                .remove(&(target.dst_node_id, target.via_exit_node));
        }

        let link = self
            .dial(
                target.dst_node_id,
                target.target_asset_id.as_deref(),
                target.via_exit_node,
            )
            .await?;
        let stream = link.open_stream(hdr).await?;
        if cacheable {
            self.links
                .lock()
                .await
                .insert((target.dst_node_id, target.via_exit_node), link);
        }
        Ok(stream)
    }

    /// The live `PeerLink` this dialer holds for the peer, if there is one.
    pub async fn cached_link(
        &self,
        dst_node_id: NodeId,
        via_exit_node: bool,
    ) -> Option<Arc<PeerLink>> {
        let link = self
            .links
            .lock()
            .await
            .get(&(dst_node_id, via_exit_node))
            .cloned()?;
        (!link.is_closed()).then_some(link)
    }

    /// Dials the peer over a new encrypted `PeerLink` and returns it without caching it.
    pub async fn dial(
        &self,
        dst_node_id: NodeId,
        target_asset_id: Option<&str>,
        via_exit_node: bool,
    ) -> Result<Arc<PeerLink>, NodeCoreError> {
        let requested_caps = if via_exit_node {
            CapabilitySet::from_iter([Capability::PortForward, Capability::ExitNode])
        } else {
            CapabilitySet::from_iter([Capability::PortForward])
        };

        // On-demand 1-RTT Noise IK + Relay head-start dial!
        let session_id = rand::rngs::OsRng.next_u64();
        let grant = self
            .control
            .request_connect_node(
                session_id,
                dst_node_id,
                target_asset_id.map(str::to_string),
                requested_caps,
                vec![],
            )
            .await?;

        let raw_candidates: Vec<SocketAddr> =
            grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
        let direct_candidates =
            if let Some(em) = self.exit_manager.as_ref().and_then(Weak::upgrade) {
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
            .await?;
        Ok(Arc::new(link))
    }

    /// Closes and forgets every cached `PeerLink` to `dst_node_id`.
    pub async fn forget(&self, dst_node_id: NodeId) {
        let stale: Vec<Arc<PeerLink>> = {
            let mut links = self.links.lock().await;
            let keys: Vec<(NodeId, bool)> = links
                .keys()
                .filter(|(id, _)| *id == dst_node_id)
                .copied()
                .collect();
            keys.into_iter().filter_map(|key| links.remove(&key)).collect()
        };
        for link in stale {
            link.close().await;
        }
    }

    /// Closes every cached `PeerLink`. Streams already handed out end with their link.
    pub async fn close(&self) {
        let links: Vec<Arc<PeerLink>> = self
            .links
            .lock()
            .await
            .drain()
            .map(|(_, link)| link)
            .collect();
        for link in links {
            link.close().await;
        }
    }
}

/// `ExitTcpDialer` over the node's encrypted `PeerLink`s, for whichever exit is selected.
pub struct PeerExitDialer {
    dialer: Arc<PeerDialer>,
    exit_node: Arc<RwLock<Option<NodeId>>>,
}

impl PeerExitDialer {
    pub fn new(dialer: Arc<PeerDialer>, exit_node: Arc<RwLock<Option<NodeId>>>) -> Self {
        Self { dialer, exit_node }
    }
}

impl ExitTcpDialer for PeerExitDialer {
    fn open<'a>(
        &'a self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<BoxExitStream>> + Send + 'a>> {
        Box::pin(async move {
            let exit_node = self
                .exit_node
                .read()
                .unwrap()
                .ok_or_else(|| io::Error::other("no exit node is selected"))?;
            let stream = self
                .dialer
                .open_stream(&ProxyRouteTarget {
                    dst_node_id: exit_node,
                    target_asset_id: None,
                    remote_host: addr.ip().to_string(),
                    remote_port: addr.port(),
                    via_exit_node: true,
                })
                .await
                .map_err(io::Error::other)?;
            Ok(Box::new(stream) as BoxExitStream)
        })
    }

    fn reset(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let exit_node = *self.exit_node.read().unwrap();
            if let Some(exit_node) = exit_node {
                self.dialer.forget(exit_node).await;
            }
        })
    }
}
