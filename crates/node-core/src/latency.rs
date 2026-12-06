//! Latency from this node to each of its peers, for display in the console.
//!
//! Every `PeerLink` measures its path twice a second anyway, so a peer this node already has a
//! link to (the TUN mesh, an exit in use) is reported for free. For the remaining online peers
//! the prober dials one link each, keeps them while the console keeps asking, and closes them
//! again once nobody has asked for a while. A peer the control plane refuses to link is not
//! retried often: every attempt is an audited denial on the server.

use crate::client::NodeCoreError;
use crate::peer_dial::PeerDialer;
use astmora_control_proto::AssetSummary;
use astmora_identity::NodeId;
use astmora_p2p::{PathSnapshot, PeerLink, PeerPathKind};
use astmora_tun::TunRouter;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tracing::debug;

/// A peer that did not answer is tried again after this long.
const UNREACHABLE_BACKOFF: Duration = Duration::from_secs(30);
/// A peer the control plane refused to link is tried again after this long.
const DENIED_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// Probe links are closed once nobody has asked about latency for this long.
const IDLE_AFTER: Duration = Duration::from_secs(120);
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);
const DIAL_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CONCURRENT_DIALS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyState {
    /// `rtt_ms` is a fresh reading.
    Ok,
    /// The link is still being established; there is no reading yet.
    Probing,
    /// The control plane refused to link this node to the peer: no shared mesh group or rule.
    Denied,
    /// The peer did not answer.
    Unreachable,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeerLatency {
    pub node_id: NodeId,
    pub state: LatencyState,
    pub rtt_ms: Option<u32>,
    /// `direct` or `relay`.
    pub path_kind: Option<PeerPathKind>,
    pub path_addr: Option<SocketAddr>,
    /// Why the last attempt failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What the prober needs from an established link.
pub trait PathSource: Send + Sync {
    /// The latest path reading, or `None` once the link is gone.
    fn snapshot(&self) -> Option<PathSnapshot>;
    fn close(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

impl PathSource for PeerLink {
    fn snapshot(&self) -> Option<PathSnapshot> {
        (!self.is_closed()).then(|| self.path_snapshot())
    }

    fn close(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(PeerLink::close(self))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProbeFailure {
    Denied(String),
    Unreachable(String),
}

/// Where the prober gets its links from.
pub trait LinkDialer: Send + Sync {
    fn dial<'a>(
        &'a self,
        node_id: NodeId,
        as_exit: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn PathSource>, ProbeFailure>> + Send + 'a>>;
}

impl LinkDialer for PeerDialer {
    fn dial<'a>(
        &'a self,
        node_id: NodeId,
        as_exit: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn PathSource>, ProbeFailure>> + Send + 'a>> {
        Box::pin(async move {
            match tokio::time::timeout(
                DIAL_TIMEOUT,
                PeerDialer::dial(self, node_id, None, as_exit),
            )
            .await
            {
                Err(_) => Err(ProbeFailure::Unreachable("dial timed out".into())),
                Ok(Err(NodeCoreError::ConnectDenied { reason, .. })) => {
                    Err(ProbeFailure::Denied(reason))
                }
                Ok(Err(error)) => Err(ProbeFailure::Unreachable(error.to_string())),
                Ok(Ok(link)) => Ok(link as Arc<dyn PathSource>),
            }
        })
    }
}

/// Links this node already has to peers, read without dialling anything.
pub trait ExistingLinks: Send + Sync {
    fn paths(&self) -> Vec<(NodeId, PathSnapshot)>;
}

/// The TUN mesh's live peer links.
pub struct TunLinks(pub Arc<RwLock<Option<Arc<TunRouter>>>>);

impl ExistingLinks for TunLinks {
    fn paths(&self) -> Vec<(NodeId, PathSnapshot)> {
        self.0
            .read()
            .unwrap()
            .as_ref()
            .map(|router| router.active_peer_snapshots())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
struct Timing {
    unreachable_backoff: Duration,
    denied_backoff: Duration,
    idle_after: Duration,
    sweep_interval: Duration,
}

impl Timing {
    const DEFAULT: Timing = Timing {
        unreachable_backoff: UNREACHABLE_BACKOFF,
        denied_backoff: DENIED_BACKOFF,
        idle_after: IDLE_AFTER,
        sweep_interval: SWEEP_INTERVAL,
    };
}

struct Entry {
    node_id: NodeId,
    state: LatencyState,
    /// A dial for this peer is queued or running.
    dial_pending: bool,
    path: Option<PathSnapshot>,
    link: Option<Arc<dyn PathSource>>,
    detail: Option<String>,
    retry_at: Option<Instant>,
}

impl Entry {
    /// A peer nothing is known about yet; it still has to be queued for a dial.
    fn new(node_id: NodeId) -> Self {
        Self {
            node_id,
            state: LatencyState::Probing,
            dial_pending: false,
            path: None,
            link: None,
            detail: None,
            retry_at: None,
        }
    }

    fn report(&self) -> PeerLatency {
        PeerLatency {
            node_id: self.node_id,
            state: self.state,
            rtt_ms: (self.state == LatencyState::Ok)
                .then_some(self.path.as_ref().map(|p| p.rtt_ms))
                .flatten(),
            path_kind: (self.state == LatencyState::Ok)
                .then_some(self.path.as_ref().map(|p| p.kind))
                .flatten(),
            path_addr: (self.state == LatencyState::Ok)
                .then_some(self.path.as_ref().map(|p| p.active_addr))
                .flatten(),
            detail: self.detail.clone(),
        }
    }
}

/// Reports latency to every online peer, dialling the ones this node has no link to.
pub struct LatencyProber {
    self_node_id: NodeId,
    enabled: bool,
    catalog: Arc<RwLock<Vec<AssetSummary>>>,
    existing: Arc<dyn ExistingLinks>,
    dialer: Arc<dyn LinkDialer>,
    timing: RwLock<Timing>,
    entries: Mutex<HashMap<NodeId, Entry>>,
    queue: Mutex<VecDeque<(NodeId, bool)>>,
    dialing: Mutex<HashSet<NodeId>>,
    last_asked: Mutex<Instant>,
    sweeper: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>>,
    this: Weak<Self>,
}

impl LatencyProber {
    pub fn new(
        self_node_id: NodeId,
        catalog: Arc<RwLock<Vec<AssetSummary>>>,
        existing: Arc<dyn ExistingLinks>,
        dialer: Arc<dyn LinkDialer>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            self_node_id,
            // A phone opening its exit panel should not keep radio links to every peer awake.
            enabled: !cfg!(target_os = "android"),
            catalog,
            existing,
            dialer,
            timing: RwLock::new(Timing::DEFAULT),
            entries: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            dialing: Mutex::new(HashSet::new()),
            last_asked: Mutex::new(Instant::now()),
            sweeper: Mutex::new(None),
            this: this.clone(),
        })
    }

    /// Test-only override of the retry and idle periods.
    pub fn set_timing_for_test(
        &self,
        unreachable_backoff: Duration,
        denied_backoff: Duration,
        idle_after: Duration,
        sweep_interval: Duration,
    ) {
        *self.timing.write().unwrap() = Timing {
            unreachable_backoff,
            denied_backoff,
            idle_after,
            sweep_interval,
        };
    }

    /// The latest readings; starts probing peers that have none yet. Call it whenever the
    /// console asks for latency, because links are only kept while somebody does.
    pub fn poll(&self) -> Vec<PeerLatency> {
        *self.last_asked.lock().unwrap() = Instant::now();
        self.ensure_sweeper();

        let now = Instant::now();
        let linked: HashMap<NodeId, PathSnapshot> =
            self.existing.paths().into_iter().collect();
        let online: Vec<(NodeId, bool)> = self
            .catalog
            .read()
            .unwrap()
            .iter()
            .filter(|a| a.is_primary_node && a.online)
            .filter_map(|a| {
                a.host_node_id
                    .filter(|id| *id != self.self_node_id)
                    .map(|id| (id, a.advertise_exit))
            })
            .collect();
        let can_dial = self.enabled && tokio::runtime::Handle::try_current().is_ok();

        {
            let mut entries = self.entries.lock().unwrap();
            entries.retain(|id, _| online.iter().any(|(node_id, _)| node_id == id));
            let mut to_dial = Vec::new();
            for (node_id, advertises_exit) in online {
                if let Some(snapshot) = linked.get(&node_id) {
                    // A link of our own to a peer the TUN mesh already reaches is redundant.
                    let replaced = entries.insert(
                        node_id,
                        Entry {
                            state: LatencyState::Ok,
                            path: Some(snapshot.clone()),
                            ..Entry::new(node_id)
                        }
                    );
                    if let Some(old) = replaced
                        && let Some(link) = old.link
                    {
                        tokio::spawn(async move {
                            link.close().await;
                        });
                    }
                    continue;
                }
                let entry = entries.entry(node_id).or_insert_with(|| Entry::new(node_id));
                if let Some(link) = entry.link.clone() {
                    match link.snapshot() {
                        Some(snapshot) => {
                            entry.state = LatencyState::Ok;
                            entry.path = Some(snapshot);
                            entry.detail = None;
                            continue;
                        }
                        None => {
                            entry.link = None;
                            entry.retry_at.get_or_insert(now);
                        }
                    }
                }
                if entry.dial_pending {
                    continue;
                }
                if now >= entry.retry_at.unwrap_or(now) {
                    entry.state = LatencyState::Probing;
                    entry.dial_pending = true;
                    entry.detail = None;
                    to_dial.push((node_id, advertises_exit));
                }
            }
            if can_dial {
                self.queue.lock().unwrap().extend(to_dial);
            }
        }
        if can_dial {
            self.pump();
        }
        self.current()
    }

    /// The latest readings without starting anything.
    pub fn current(&self) -> Vec<PeerLatency> {
        let mut report: Vec<PeerLatency> = self
            .entries
            .lock()
            .unwrap()
            .values()
            .map(Entry::report)
            .collect();
        report.sort_by_key(|peer| peer.node_id);
        report
    }

    fn pump(&self) {
        let mut queue = self.queue.lock().unwrap();
        let mut dialing = self.dialing.lock().unwrap();
        while dialing.len() < MAX_CONCURRENT_DIALS {
            let Some((node_id, as_exit)) = queue.pop_front() else {
                break;
            };
            if !dialing.insert(node_id) {
                continue;
            }
            let Some(prober) = self.this.upgrade() else {
                return;
            };
            tokio::spawn(async move {
                let result = prober.dialer.dial(node_id, as_exit).await;
                prober.dialing.lock().unwrap().remove(&node_id);
                prober.finish(node_id, result);
                prober.pump();
            });
        }
    }

    fn finish(&self, node_id: NodeId, result: Result<Arc<dyn PathSource>, ProbeFailure>) {
        let timing = *self.timing.read().unwrap();
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&node_id) else {
            if let Ok(link) = result {
                tokio::spawn(async move {
                    link.close().await;
                });
            }
            return;
        };
        // A reading from a link the TUN mesh already provides outranks a late dial.
        entry.dial_pending = false;
        if entry.link.is_some() || entry.state == LatencyState::Ok {
            if let Ok(link) = result {
                tokio::spawn(async move {
                    link.close().await;
                });
            }
            return;
        }
        match result {
            Ok(link) => match link.snapshot() {
                Some(snapshot) => {
                    entry.state = LatencyState::Ok;
                    entry.path = Some(snapshot);
                    entry.detail = None;
                    entry.retry_at = None;
                    entry.link = Some(link);
                }
                None => {
                    entry.state = LatencyState::Unreachable;
                    entry.detail = Some("link closed before it could be measured".into());
                    entry.retry_at = Some(now + timing.unreachable_backoff);
                }
            },
            Err(ProbeFailure::Denied(reason)) => {
                entry.state = LatencyState::Denied;
                entry.detail = Some(reason);
                entry.retry_at = Some(now + timing.denied_backoff);
            }
            Err(ProbeFailure::Unreachable(reason)) => {
                entry.state = LatencyState::Unreachable;
                entry.detail = Some(reason);
                entry.retry_at = Some(now + timing.unreachable_backoff);
            }
        }
        debug!(?node_id, state = ?entry.state, "latency probe finished");
    }

    fn ensure_sweeper(&self) {
        let Some(prober) = self.this.upgrade() else {
            return;
        };
        let mut sweeper = self.sweeper.lock().unwrap();
        if sweeper.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = tokio::spawn(async move {
            loop {
                let sweep_interval = prober.timing.read().unwrap().sweep_interval;
                tokio::time::sleep(sweep_interval).await;
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let idle_after = prober.timing.read().unwrap().idle_after;
                if prober.last_asked.lock().unwrap().elapsed() < idle_after {
                    continue;
                }
                let links: Vec<Arc<dyn PathSource>> = prober
                    .entries
                    .lock()
                    .unwrap()
                    .drain()
                    .filter_map(|(_, entry)| entry.link)
                    .collect();
                prober.queue.lock().unwrap().clear();
                for link in links {
                    link.close().await;
                }
            }
            *prober.sweeper.lock().unwrap() = None;
        });
        *sweeper = Some((stop, handle));
    }

    pub fn shutdown(&self) {
        if let Some((stop, handle)) = self.sweeper.lock().unwrap().take() {
            stop.store(true, Ordering::Relaxed);
            handle.abort();
        }
        let links: Vec<Arc<dyn PathSource>> = self
            .entries
            .lock()
            .unwrap()
            .drain()
            .filter_map(|(_, entry)| entry.link)
            .collect();
        self.queue.lock().unwrap().clear();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() && !links.is_empty() {
            runtime.spawn(async move {
                for link in links {
                    link.close().await;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_control_proto::AssetKind;
    use astmora_identity::{CapabilitySet, NodeKeypair};
    use std::sync::atomic::AtomicUsize;

    fn node(name: &str) -> AssetSummary {
        AssetSummary {
            id: format!("ast_{name}"),
            kind: AssetKind::Server,
            name: name.into(),
            alias: String::new(),
            host_node_id: Some(NodeKeypair::generate().node_id()),
            host_node_code: None,
            host_platform: None,
            is_primary_node: true,
            online: true,
            virtual_ip: Some("100.64.0.2".into()),
            target_host: None,
            target_port: None,
            target_proto: astmora_identity::PortProtocol::Tcp,
            actions: vec![],
            tags: vec![],
            groups: vec![],
            advertise_exit: false,
            advertise_routes: vec![],
            acp_agents: vec![],
            effective_caps: CapabilitySet::new(),
        }
    }

    fn path(rtt_ms: u32, kind: PeerPathKind) -> PathSnapshot {
        PathSnapshot {
            active_addr: "192.168.1.9:4000".parse().unwrap(),
            kind,
            rtt_ms,
        }
    }

    struct FakeLink {
        path: PathSnapshot,
        closed: AtomicBool,
        closes: Arc<AtomicUsize>,
    }

    impl PathSource for FakeLink {
        fn snapshot(&self) -> Option<PathSnapshot> {
            (!self.closed.load(Ordering::Relaxed)).then_some(self.path.clone())
        }

        fn close(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.closed.store(true, Ordering::Relaxed);
            self.closes.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {})
        }
    }

    enum Outcome {
        Link(PathSnapshot),
        Fail(ProbeFailure),
    }

    /// Answers dials from a script, one outcome per dial, after a fixed delay.
    struct FakeDialer {
        script: Mutex<VecDeque<Outcome>>,
        dials: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        delay: Duration,
    }

    impl FakeDialer {
        fn new(script: Vec<Outcome>) -> Arc<Self> {
            Arc::new(Self {
                script: Mutex::new(script.into()),
                dials: Arc::new(AtomicUsize::new(0)),
                closes: Arc::new(AtomicUsize::new(0)),
                delay: Duration::from_millis(5),
            })
        }

        fn with_delay(mut self: Arc<Self>, delay: Duration) -> Arc<Self> {
            Arc::get_mut(&mut self).unwrap().delay = delay;
            self
        }
    }

    impl LinkDialer for FakeDialer {
        fn dial<'a>(
            &'a self,
            _node_id: NodeId,
            _as_exit: bool,
        ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn PathSource>, ProbeFailure>> + Send + 'a>>
        {
            self.dials.fetch_add(1, Ordering::Relaxed);
            let outcome = self.script.lock().unwrap().pop_front();
            let closes = self.closes.clone();
            Box::pin(async move {
                tokio::time::sleep(self.delay).await;
                match outcome {
                    Some(Outcome::Link(snapshot)) => Ok(Arc::new(FakeLink {
                        path: snapshot,
                        closed: AtomicBool::new(false),
                        closes,
                    }) as Arc<dyn PathSource>),
                    Some(Outcome::Fail(failure)) => Err(failure),
                    None => Err(ProbeFailure::Unreachable("no scripted outcome".into())),
                }
            })
        }
    }

    #[derive(Default)]
    struct Linked(HashMap<NodeId, PathSnapshot>);

    impl ExistingLinks for Linked {
        fn paths(&self) -> Vec<(NodeId, PathSnapshot)> {
            self.0.clone().into_iter().collect()
        }
    }

    fn prober(
        peers: Vec<AssetSummary>,
        linked: HashMap<NodeId, PathSnapshot>,
        dialer: Arc<FakeDialer>,
    ) -> Arc<LatencyProber> {
        LatencyProber::new(
            NodeKeypair::generate().node_id(),
            Arc::new(RwLock::new(peers)),
            Arc::new(Linked(linked)),
            dialer,
        )
    }

    async fn settled(prober: &LatencyProber) -> Vec<PeerLatency> {
        // One poll queues the dials, the fake dial takes a few milliseconds, the next poll
        // reports them.
        prober.poll();
        tokio::time::sleep(Duration::from_millis(40)).await;
        prober.poll()
    }

    #[tokio::test]
    async fn a_peer_without_a_link_is_dialled_once_and_then_read_from_that_link() {
        let peer = node("peer");
        let dialer = FakeDialer::new(vec![
            Outcome::Link(path(23, PeerPathKind::Relay)),
            Outcome::Fail(ProbeFailure::Unreachable("must not be needed".into())),
        ]);
        let prober = prober(vec![peer], HashMap::new(), dialer.clone());

        let first = prober.poll();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].state, LatencyState::Probing);

        let report = settled(&prober).await;
        assert_eq!(report[0].state, LatencyState::Ok);
        assert_eq!(report[0].rtt_ms, Some(23));
        assert_eq!(report[0].path_kind, Some(PeerPathKind::Relay));

        for _ in 0..5 {
            prober.poll();
        }
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 1);
        assert_eq!(dialer.closes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_link_this_node_already_has_is_read_without_dialling() {
        let peer = node("peer");
        let peer_id = peer.host_node_id.unwrap();
        let dialer = FakeDialer::new(vec![]);
        let prober = prober(
            vec![peer],
            HashMap::from([(peer_id, path(1, PeerPathKind::Direct))]),
            dialer.clone(),
        );

        let report = prober.poll();
        assert_eq!(report[0].state, LatencyState::Ok);
        assert_eq!(report[0].rtt_ms, Some(1));
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn this_node_and_offline_peers_are_left_out() {
        let self_id = NodeKeypair::generate().node_id();
        let mut own = node("self");
        own.host_node_id = Some(self_id);
        let mut offline = node("offline");
        offline.online = false;
        let dialer = FakeDialer::new(vec![]);
        let prober = LatencyProber::new(
            self_id,
            Arc::new(RwLock::new(vec![own, offline])),
            Arc::new(Linked(HashMap::new())),
            dialer.clone(),
        );

        assert!(prober.poll().is_empty());
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_denied_peer_is_not_retried_until_its_backoff_passes() {
        let peer = node("peer");
        let dialer = FakeDialer::new(vec![
            Outcome::Fail(ProbeFailure::Denied("no interconnect rule".into())),
            Outcome::Link(path(9, PeerPathKind::Direct)),
        ]);
        let prober = prober(vec![peer], HashMap::new(), dialer.clone());
        prober.set_timing_for_test(
            Duration::from_secs(30),
            Duration::from_millis(200),
            Duration::from_secs(120),
            Duration::from_secs(30),
        );

        let report = settled(&prober).await;
        assert_eq!(report[0].state, LatencyState::Denied);
        assert_eq!(report[0].detail.as_deref(), Some("no interconnect rule"));
        assert_eq!(report[0].rtt_ms, None);

        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            assert_eq!(prober.poll()[0].state, LatencyState::Denied);
        }
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 1);

        tokio::time::sleep(Duration::from_millis(250)).await;
        let report = settled(&prober).await;
        assert_eq!(report[0].state, LatencyState::Ok);
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_peer_that_did_not_answer_is_tried_again_after_a_short_backoff() {
        let peer = node("peer");
        let dialer = FakeDialer::new(vec![
            Outcome::Fail(ProbeFailure::Unreachable("connect timed out".into())),
            Outcome::Link(path(40, PeerPathKind::Direct)),
        ]);
        let prober = prober(vec![peer], HashMap::new(), dialer.clone());
        prober.set_timing_for_test(
            Duration::from_millis(60),
            Duration::from_secs(1800),
            Duration::from_secs(120),
            Duration::from_secs(30),
        );

        let report = settled(&prober).await;
        assert_eq!(report[0].state, LatencyState::Unreachable);

        tokio::time::sleep(Duration::from_millis(90)).await;
        let report = settled(&prober).await;
        assert_eq!(report[0].state, LatencyState::Ok);
        assert_eq!(report[0].rtt_ms, Some(40));
    }

    #[tokio::test]
    async fn probe_links_are_closed_once_nobody_asks_and_redialled_when_someone_does() {
        let peer = node("peer");
        let dialer = FakeDialer::new(vec![
            Outcome::Link(path(15, PeerPathKind::Direct)),
            Outcome::Link(path(16, PeerPathKind::Direct)),
        ]);
        let prober = prober(vec![peer], HashMap::new(), dialer.clone());
        prober.set_timing_for_test(
            Duration::from_secs(30),
            Duration::from_secs(1800),
            Duration::from_millis(80),
            Duration::from_millis(10),
        );
        assert_eq!(settled(&prober).await[0].rtt_ms, Some(15));

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(prober.current().is_empty());
        assert_eq!(dialer.closes.load(Ordering::Relaxed), 1);

        assert_eq!(settled(&prober).await[0].rtt_ms, Some(16));
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_link_that_died_is_replaced_on_the_next_poll() {
        let peer = node("peer");
        let dialer = FakeDialer::new(vec![
            Outcome::Link(path(20, PeerPathKind::Relay)),
            Outcome::Link(path(21, PeerPathKind::Relay)),
        ]);
        let prober = prober(vec![peer], HashMap::new(), dialer.clone());
        assert_eq!(settled(&prober).await[0].rtt_ms, Some(20));

        let link = prober
            .entries
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .link
            .clone()
            .unwrap();
        link.close().await;

        let report = settled(&prober).await;
        assert_eq!(report[0].rtt_ms, Some(21));
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn at_most_a_handful_of_peers_are_dialled_at_the_same_time() {
        let dialer = FakeDialer::new(vec![]).with_delay(Duration::from_millis(60));
        let prober = prober(
            (0..10).map(|i| node(&format!("peer{i}"))).collect(),
            HashMap::new(),
            dialer.clone(),
        );
        prober.poll();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            dialer.dials.load(Ordering::Relaxed),
            MAX_CONCURRENT_DIALS,
            "the other peers wait for a free dial slot"
        );

        tokio::time::sleep(Duration::from_millis(300)).await;
        let report = prober.poll();
        assert_eq!(dialer.dials.load(Ordering::Relaxed), 10);
        assert_eq!(report.len(), 10);
        assert!(report
            .iter()
            .all(|peer| peer.state == LatencyState::Unreachable));
    }

    #[tokio::test]
    async fn shutdown_stops_probing_and_closes_probe_links() {
        let peer = node("peer");
        let dialer = FakeDialer::new(vec![Outcome::Link(path(12, PeerPathKind::Direct))]);
        let prober = prober(vec![peer], HashMap::new(), dialer.clone());
        assert_eq!(settled(&prober).await[0].rtt_ms, Some(12));

        prober.shutdown();
        assert!(prober.sweeper.lock().unwrap().is_none());
        assert!(prober.current().is_empty());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(dialer.closes.load(Ordering::Relaxed), 1);
    }
}
