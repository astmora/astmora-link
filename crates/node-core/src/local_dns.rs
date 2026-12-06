//! Built-in split DNS resolver for hosts whose internet exit `astmora-node` provides.
//!
//! The resolver listens on loopback and answers each name from the right side of the split:
//! mainland names come from an encrypted domestic resolver, everything else from an overseas
//! resolver reached over TCP through the exit node. Neither side uses plain UDP/53, because
//! answers on the wire can be replaced in transit. While an exit is active the host's own DNS
//! traffic is redirected here (see `system_dns`); when the exit goes away the redirect is removed
//! and the host's original resolvers take over again unchanged.

use crate::peer_dial::{ExitTcpDialer, PeerDialer, PeerExitDialer};
#[cfg(target_os = "linux")]
use crate::system_dns::DNS_UPSTREAM_MARK;
use crate::system_dns::{LOCAL_DNS_PORT, SystemDnsTakeover, remove_rules};
use astmora_identity::NodeId;
use astmora_tun::ExitBypassPolicy;
use astmora_tun::{
    ValidationOutcome, is_force_exit_domain, parse_single_question, validate_domestic_a_response,
};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::task::JoinHandle;
use tracing::{info, warn};

const MAX_DNS_MESSAGE: usize = 4096;
const DOH_TIMEOUT: Duration = Duration::from_millis(1500);
/// Per overseas resolver, including the dial through the exit. Two resolvers are tried in turn.
const EXIT_DNS_ATTEMPT: Duration = Duration::from_secs(3);
const HOST_DNS_TIMEOUT: Duration = Duration::from_millis(1200);
const QUERY_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_ANSWER_TTL: Duration = Duration::from_secs(300);
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const MAX_CACHE_ENTRIES: usize = 2048;
const MAX_IN_FLIGHT: usize = 256;
/// Consecutive failed domestic lookups after which the host's DNS is handed back, and how long
/// that run must have lasted. Lookups sent during one link freeze time out together, so a burst
/// of failures is one outage, not five.
const DOMESTIC_FAILURES_TO_RELEASE: usize = 5;
const DOMESTIC_DOWN_WINDOW: Duration = Duration::from_secs(8);
/// How often the domestic side is probed while an exit is active but the host's DNS was handed
/// back. No query reaches this resolver then, so recovery cannot wait for one.
const TAKEOVER_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const TAKEOVER_PROBE_NAME: &str = "www.baidu.com";

const QTYPE_A: u16 = 1;
const QTYPE_AAAA: u16 = 28;
const QCLASS_IN: u16 = 1;
const RCODE_SERVFAIL: u8 = 2;

/// Domestic DoH endpoints, each reached at a pinned address so they never depend on the system
/// resolver, which is this resolver itself while the redirect is in place.
const DOMESTIC_DOH: &[(&str, &str)] = &[
    ("dns.alidns.com", "223.5.5.5"),
    ("doh.pub", "1.12.12.12"),
];
/// Overseas resolvers, queried over TCP through the exit node.
const EXIT_RESOLVERS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

/// Names that only make sense on the LAN are left to whatever the host itself resolves with.
const PRIVATE_SUFFIXES: &[&str] = &[
    "lan",
    "local",
    "home",
    "home.arpa",
    "internal",
    "localdomain",
    "intranet",
    "corp",
    "arpa",
    "test",
    "invalid",
    "localhost",
];

/// Maximum number of host-configured resolvers inspected for private/LAN names.
const MAX_HOST_RESOLVERS: usize = 4;

/// One place a DNS query can be sent to. `None` means no answer came back.
pub trait DnsTransport: Send + Sync {
    fn exchange<'a>(
        &'a self,
        query: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send + 'a>>;
}

type BoxedExchange<'a> = Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send + 'a>>;

/// DNS-over-HTTPS to the domestic resolvers.
struct DohTransport {
    endpoints: Vec<(reqwest::Client, String)>,
}

impl DohTransport {
    fn new(endpoints: &[(&str, &str)]) -> Option<Self> {
        let built = endpoints
            .iter()
            .filter_map(|(host, addr)| {
                let ip: IpAddr = addr.parse().ok()?;
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .resolve(*host, SocketAddr::new(ip, 443))
                    .connect_timeout(DOH_TIMEOUT)
                    .timeout(DOH_TIMEOUT)
                    .build()
                    .ok()?;
                Some((client, format!("https://{host}/dns-query")))
            })
            .collect::<Vec<_>>();
        (!built.is_empty()).then_some(Self { endpoints: built })
    }
}

impl DnsTransport for DohTransport {
    fn exchange<'a>(&'a self, query: &'a [u8]) -> BoxedExchange<'a> {
        Box::pin(async move {
            for (client, url) in &self.endpoints {
                let request = client
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, "application/dns-message")
                    .header(reqwest::header::ACCEPT, "application/dns-message")
                    .body(query.to_vec());
                let Ok(response) = request.send().await else {
                    continue;
                };
                if !response.status().is_success() {
                    continue;
                }
                let Ok(bytes) = response.bytes().await else {
                    continue;
                };
                if is_reply_to(query, &bytes) {
                    return Some(bytes.to_vec());
                }
            }
            None
        })
    }
}

/// DNS over TCP (RFC 7766) through the exit node. The exit node sits outside the censor's reach,
/// so the query needs no protection of its own beyond the `PeerLink` carrying it.
struct ExitTcpTransport {
    dialer: Arc<dyn ExitTcpDialer>,
    attempt_timeout: Duration,
}

impl DnsTransport for ExitTcpTransport {
    fn exchange<'a>(&'a self, query: &'a [u8]) -> BoxedExchange<'a> {
        Box::pin(async move {
            for resolver in EXIT_RESOLVERS {
                let addr = SocketAddr::new(IpAddr::V4(resolver), 53);
                let attempt = async {
                    let mut stream = self.dialer.open(addr).await.ok()?;
                    exchange_dns_over_tcp(&mut stream, query).await
                };
                match tokio::time::timeout(self.attempt_timeout, attempt).await {
                    Ok(Some(reply)) => return Some(reply),
                    // An exit that restarted leaves the link silent rather than closed, so the
                    // next attempt (and every later lookup) must go over a fresh one.
                    _ => self.dialer.reset().await,
                }
            }
            None
        })
    }
}

/// Queries over an established stream: `None` when the stream fails or says nothing in time.
async fn exchange_dns_over_tcp<S>(stream: &mut S, query: &[u8]) -> Option<Vec<u8>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if query.len() > u16::MAX as usize {
        return None;
    }
    let reply = async {
        stream
            .write_all(&(query.len() as u16).to_be_bytes())
            .await
            .ok()?;
        stream.write_all(query).await.ok()?;
        let mut len = [0u8; 2];
        stream.read_exact(&mut len).await.ok()?;
        let len = u16::from_be_bytes(len) as usize;
        if !(12..=MAX_DNS_MESSAGE).contains(&len) {
            return None;
        }
        let mut reply = vec![0u8; len];
        stream.read_exact(&mut reply).await.ok()?;
        Some(reply)
    }
    .await;
    reply.filter(|reply| is_reply_to(query, reply))
}

/// The host's own resolvers as configured before the redirect, for names that only exist on the
/// LAN. The packets carry `SO_MARK = DNS_UPSTREAM_MARK` so the redirect lets them through.
struct HostResolversTransport {
    resolvers: Vec<IpAddr>,
}

impl DnsTransport for HostResolversTransport {
    fn exchange<'a>(&'a self, query: &'a [u8]) -> BoxedExchange<'a> {
        Box::pin(async move {
            for resolver in &self.resolvers {
                let Some(socket) = marked_udp_socket(*resolver) else {
                    continue;
                };
                let reply = tokio::time::timeout(HOST_DNS_TIMEOUT, async {
                    socket
                        .send_to(query, SocketAddr::new(*resolver, 53))
                        .await
                        .ok()?;
                    let mut buf = vec![0u8; MAX_DNS_MESSAGE];
                    loop {
                        let (len, from) = socket.recv_from(&mut buf).await.ok()?;
                        if from.ip() == *resolver && is_reply_to(query, &buf[..len]) {
                            return Some(buf[..len].to_vec());
                        }
                    }
                })
                .await;
                if let Ok(Some(reply)) = reply {
                    return Some(reply);
                }
            }
            None
        })
    }
}

fn marked_udp_socket(resolver: IpAddr) -> Option<UdpSocket> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(SocketAddr::new(resolver, 0)),
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .ok()?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // Needs CAP_NET_ADMIN, which is also what the redirect is installed with.
        let _ = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_MARK,
                &DNS_UPSTREAM_MARK as *const u32 as *const libc::c_void,
                std::mem::size_of::<u32>() as libc::socklen_t,
            )
        };
    }
    socket.set_nonblocking(true).ok()?;
    let bind_ip = if resolver.is_ipv4() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    };
    socket.bind(&SocketAddr::new(bind_ip, 0).into()).ok()?;
    UdpSocket::from_std(socket.into()).ok()
}

/// The resolvers the host used before the redirect, read from what systemd-resolved forwards to.
fn host_resolvers() -> Vec<IpAddr> {
    let text = std::fs::read_to_string("/run/systemd/resolve/resolv.conf")
        .or_else(|_| std::fs::read_to_string("/etc/resolv.conf"))
        .unwrap_or_default();
    text.lines()
        .filter_map(|line| line.strip_prefix("nameserver "))
        .filter_map(|server| server.trim().parse::<IpAddr>().ok())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .take(MAX_HOST_RESOLVERS)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameClass {
    Domestic,
    Foreign,
    Private,
}

struct CachedAnswer {
    wire: Vec<u8>,
    expires_at: Instant,
}

struct ResolverState {
    domestic: Arc<dyn DnsTransport>,
    exit: Arc<dyn DnsTransport>,
    host: RwLock<Arc<dyn DnsTransport>>,
    policy: RwLock<Arc<ExitBypassPolicy>>,
    exit_active: AtomicBool,
    /// A host without IPv6 cannot use AAAA answers whichever side they come from.
    suppress_aaaa_always: bool,
    in_flight: AtomicUsize,
    domestic_failures: AtomicUsize,
    /// When the current run of domestic failures began; cleared by every answer.
    domestic_failing_since: Mutex<Option<Instant>>,
    port: u16,
    takeover_enabled: bool,
    takeover: Mutex<Option<SystemDnsTakeover>>,
    /// The redirect was removed because the domestic side was down, not because no exit is active.
    takeover_released: AtomicBool,
    classes: Mutex<HashMap<String, (NameClass, Instant)>>,
    cache: Mutex<HashMap<(String, u16), CachedAnswer>>,
}

impl ResolverState {
    async fn answer(&self, query: &[u8], udp: bool) -> Vec<u8> {
        let Some(question) = parse_single_question(query) else {
            return error_response(query, 1);
        };
        if question.qclass != QCLASS_IN {
            // Nothing to split on for other classes: pass the query through untouched.
            return self
                .exchange_domestic(query)
                .await
                .map(|reply| fit_response(query, reply, udp))
                .unwrap_or_else(|| error_response(query, RCODE_SERVFAIL));
        }
        let name = question.qname_lower;
        if let Some(reply) = self.cached_answer(&name, question.qtype) {
            return fit_response(query, reply, udp);
        }

        let policy = self.policy.read().unwrap().clone();
        let exit_active = self.exit_active.load(Ordering::Relaxed);
        let split = policy.should_split_domestic_dns();

        // One A lookup settles both which side a name lives on and, for A queries, the answer.
        let mut domestic_reply = None;
        let mut domestic_tried = false;
        let class = if is_private_name(&name) {
            NameClass::Private
        } else if is_force_exit_domain(&name) || !split {
            NameClass::Foreign
        } else if let Some(class) = self.cached_class(&name) {
            class
        } else if question.qtype == QTYPE_A {
            domestic_tried = true;
            domestic_reply = self.exchange_domestic(query).await;
            let class = domestic_reply.as_ref().and_then(|reply| {
                match validate_domestic_a_response(query, reply, &policy) {
                    ValidationOutcome::DomesticBypass { .. } => Some(NameClass::Domestic),
                    ValidationOutcome::ForwardToExit => Some(NameClass::Foreign),
                    ValidationOutcome::TransientFailure => None,
                }
            });
            if let Some(class) = class {
                self.remember_class(&name, class);
            }
            class.unwrap_or(NameClass::Foreign)
        } else {
            self.classify_by_probe(&name, &policy).await
        };

        // An IPv4 exit cannot carry IPv6, so an overseas name must not advertise any.
        if question.qtype == QTYPE_AAAA
            && (self.suppress_aaaa_always || (class == NameClass::Foreign && exit_active))
        {
            return error_response(query, 0);
        }

        let wire = match class {
            NameClass::Private => {
                let host = self.host.read().unwrap().clone();
                let reply = host
                    .exchange(query)
                    .await
                    .filter(|reply| rcode_of(reply) == Some(0));
                match reply {
                    Some(reply) => Some(reply),
                    None => self.exchange_domestic(query).await,
                }
            }
            NameClass::Domestic => match domestic_reply {
                Some(reply) => Some(reply),
                None => self.exchange_domestic(query).await,
            },
            // The domestic side has nothing better to offer than what it already said.
            NameClass::Foreign if exit_active && domestic_tried => {
                self.exit.exchange(query).await.or(domestic_reply)
            }
            NameClass::Foreign if exit_active => match self.exit.exchange(query).await {
                Some(reply) => Some(reply),
                None => self.exchange_domestic(query).await,
            },
            NameClass::Foreign if domestic_tried => domestic_reply,
            NameClass::Foreign => self.exchange_domestic(query).await,
        };
        let Some(reply) = wire else {
            return error_response(query, RCODE_SERVFAIL);
        };
        self.remember_answer(&name, question.qtype, &reply);
        fit_response(query, reply, udp)
    }

    async fn exchange_domestic(&self, query: &[u8]) -> Option<Vec<u8>> {
        let reply = self.domestic.exchange(query).await;
        if reply.is_some() {
            self.domestic_recovered();
        } else {
            self.release_if_domestic_is_down();
        }
        reply
    }

    fn domestic_recovered(&self) {
        let had_failures = self.domestic_failures.swap(0, Ordering::Relaxed) > 0;
        let was_released = self.takeover_released.load(Ordering::Relaxed);
        if !had_failures && !was_released {
            return;
        }
        *self.domestic_failing_since.lock().unwrap() = None;
        self.sync_takeover();
    }

    /// Hands the host's DNS back while the domestic side keeps failing: a resolver that cannot
    /// answer must not keep the whole machine's lookups captured.
    fn release_if_domestic_is_down(&self) {
        let failures = self.domestic_failures.fetch_add(1, Ordering::Relaxed) + 1;
        let failing_for = {
            let mut since = self.domestic_failing_since.lock().unwrap();
            since.get_or_insert_with(Instant::now).elapsed()
        };
        if !should_release_takeover(failures, failing_for) {
            return;
        }
        let mut takeover = self.takeover.lock().unwrap();
        if let Some(mut active) = takeover.take() {
            active.remove();
            self.takeover_released.store(true, Ordering::Relaxed);
            warn!("domestic DNS lookups keep failing; the host's own resolvers take over again");
        }
    }

    /// An exit is active and the host's DNS belongs here, but the redirect was taken down.
    fn takeover_is_due(&self) -> bool {
        self.exit_active.load(Ordering::Relaxed)
            && self.takeover_enabled
            && self.takeover_released.load(Ordering::Relaxed)
            && self.takeover.lock().unwrap().is_none()
    }

    async fn classify_by_probe(&self, name: &str, policy: &Arc<ExitBypassPolicy>) -> NameClass {
        let Some(probe) = encode_query(0, name, QTYPE_A) else {
            return NameClass::Foreign;
        };
        let class = match self.exchange_domestic(&probe).await {
            Some(reply) => match validate_domestic_a_response(&probe, &reply, policy) {
                ValidationOutcome::DomesticBypass { .. } => NameClass::Domestic,
                ValidationOutcome::ForwardToExit => NameClass::Foreign,
                ValidationOutcome::TransientFailure => return NameClass::Foreign,
            },
            None => return NameClass::Foreign,
        };
        self.remember_class(name, class);
        class
    }

    fn remember_class(&self, name: &str, class: NameClass) {
        let ttl = match class {
            NameClass::Domestic => MAX_ANSWER_TTL,
            NameClass::Foreign => Duration::from_secs(120),
            NameClass::Private => return,
        };
        let key = name.to_string();
        let mut classes = self.classes.lock().unwrap();
        make_room(&mut classes, &key, |(_, expires_at)| *expires_at);
        classes.insert(key, (class, Instant::now() + ttl));
    }

    fn cached_class(&self, name: &str) -> Option<NameClass> {
        let mut classes = self.classes.lock().unwrap();
        match classes.get(name) {
            Some((class, expires_at)) if Instant::now() < *expires_at => Some(*class),
            Some(_) => {
                classes.remove(name);
                None
            }
            None => None,
        }
    }

    fn remember_answer(&self, name: &str, qtype: u16, reply: &[u8]) {
        let Some((rcode, has_answers, min_ttl)) = summarize(reply) else {
            return;
        };
        // Failures are not cached: the next lookup gets another chance.
        if rcode != 0 && rcode != 3 {
            return;
        }
        let ttl = if rcode == 0 && has_answers {
            Duration::from_secs(u64::from(min_ttl.unwrap_or(1)).max(1)).min(MAX_ANSWER_TTL)
        } else {
            NEGATIVE_TTL
        };
        let key = (name.to_string(), qtype);
        let mut cache = self.cache.lock().unwrap();
        make_room(&mut cache, &key, |entry| entry.expires_at);
        cache.insert(
            key,
            CachedAnswer {
                wire: reply.to_vec(),
                expires_at: Instant::now() + ttl,
            },
        );
    }

    fn cached_answer(&self, name: &str, qtype: u16) -> Option<Vec<u8>> {
        let mut cache = self.cache.lock().unwrap();
        match cache.get(&(name.to_string(), qtype)) {
            Some(entry) if Instant::now() < entry.expires_at => Some(entry.wire.clone()),
            Some(_) => {
                cache.remove(&(name.to_string(), qtype));
                None
            }
            None => None,
        }
    }

    fn forget_everything(&self) {
        self.classes.lock().unwrap().clear();
        self.cache.lock().unwrap().clear();
        self.domestic_failures.store(0, Ordering::Relaxed);
        *self.domestic_failing_since.lock().unwrap() = None;
    }

    /// Redirects the host's DNS into this resolver while an exit is active and the domestic side
    /// is answering; otherwise the host's own resolvers stay in charge. Returns whether the
    /// redirect is in place.
    fn sync_takeover(&self) -> bool {
        let exit_enabled = self.exit_active.load(Ordering::Relaxed) && self.takeover_enabled;
        let wanted =
            exit_enabled && self.domestic_failures.load(Ordering::Relaxed) < DOMESTIC_FAILURES_TO_RELEASE;
        let mut takeover = self.takeover.lock().unwrap();
        if !wanted {
            if let Some(mut active) = takeover.take() {
                active.remove();
                info!("host DNS handed back to the system's own resolvers");
            }
            if !exit_enabled {
                self.takeover_released.store(false, Ordering::Relaxed);
            }
            return false;
        }
        if takeover.is_some() {
            self.takeover_released.store(false, Ordering::Relaxed);
            return true;
        }
        // Read where the host sends its queries before they start arriving here instead.
        let resolvers = host_resolvers();
        match SystemDnsTakeover::install(self.port) {
            Ok(active) => {
                self.takeover_released.store(false, Ordering::Relaxed);
                *self.host.write().unwrap() = Arc::new(HostResolversTransport { resolvers });
                *takeover = Some(active);
                info!(port = self.port, "host DNS redirected into the built-in split resolver");
                // Whatever the system resolver cached from its own upstreams while it was in
                // charge, polluted overseas answers included, would outlive the switch.
                flush_system_resolver_cache();
                true
            }
            Err(error) => {
                warn!(
                    %error,
                    "could not redirect the host's DNS; the resolver only serves clients pointed at it"
                );
                false
            }
        }
    }
}

/// The host's DNS is handed back only once the domestic side has failed often enough and for
/// long enough.
fn should_release_takeover(consecutive_failures: usize, failing_for: Duration) -> bool {
    consecutive_failures >= DOMESTIC_FAILURES_TO_RELEASE && failing_for >= DOMESTIC_DOWN_WINDOW
}

/// Best effort: clearing systemd-resolved's cache needs privileges the node may not have.
fn flush_system_resolver_cache() {
    use std::process::{Command, Stdio};
    let _ = Command::new("resolvectl")
        .args(["flush-caches"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn make_room<K, V>(map: &mut HashMap<K, V>, key: &K, expires_at: impl Fn(&V) -> Instant)
where
    K: Eq + std::hash::Hash + Clone,
{
    if map.contains_key(key) || map.len() < MAX_CACHE_ENTRIES {
        return;
    }
    let now = Instant::now();
    map.retain(|_, v| now < expires_at(v));
    while map.len() >= MAX_CACHE_ENTRIES {
        let Some(soonest) = map
            .iter()
            .min_by_key(|(_, v)| expires_at(v))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&soonest);
    }
}

/// Binds matching loopback UDP and TCP sockets on `preferred_port`, symmetrically falling back
/// to an ephemeral port `0` pair whenever EITHER UDP or TCP fails to bind `preferred_port`.
async fn bind_dns_sockets(preferred_port: u16) -> io::Result<(UdpSocket, TcpListener, SocketAddr)> {
    if preferred_port != 0
        && let Ok(udp) = UdpSocket::bind(("127.0.0.1", preferred_port)).await
        && let Ok(addr) = udp.local_addr()
        && let Ok(tcp) = TcpListener::bind(addr).await
    {
        return Ok((udp, tcp, addr));
    }
    let mut last_err = None;
    for _ in 0..8 {
        let tcp = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = tcp.local_addr()?;
        match UdpSocket::bind(addr).await {
            Ok(udp) => return Ok((udp, tcp, addr)),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("failed to bind matching loopback UDP/TCP DNS port")))
}

/// Running loopback DNS server: UDP and TCP on the same port.
pub struct LocalDnsServer {
    local_addr: SocketAddr,
    state: Arc<ResolverState>,
    exit_dialer: Arc<PeerExitDialer>,
    exit_node: Arc<RwLock<Option<NodeId>>>,
    tasks: Vec<JoinHandle<()>>,
}

impl LocalDnsServer {
    /// `takeover_enabled` lets the server redirect the host's own DNS traffic while an exit is
    /// active. It needs `CAP_NET_ADMIN`; without it the server only answers clients that are
    /// configured to use `local_addr()` directly.
    pub async fn start(
        dialer: Arc<PeerDialer>,
        takeover_enabled: bool,
    ) -> Result<Self, io::Error> {
        let Some(domestic) = DohTransport::new(DOMESTIC_DOH) else {
            return Err(io::Error::other("no domestic DoH endpoint is usable"));
        };
        // An earlier node that was killed could not remove its redirect; nothing is listening
        // on its port any more, so take the stale rules down before serving.
        if takeover_enabled {
            remove_rules();
        }
        let (udp, tcp, local_addr) = bind_dns_sockets(LOCAL_DNS_PORT).await?;
        let exit_node = Arc::new(RwLock::new(None));
        let exit_dialer = Arc::new(PeerExitDialer::new(dialer, exit_node.clone()));
        let state = Arc::new(ResolverState {
            domestic: Arc::new(domestic),
            exit: Arc::new(ExitTcpTransport {
                dialer: exit_dialer.clone(),
                attempt_timeout: EXIT_DNS_ATTEMPT,
            }),
            host: RwLock::new(Arc::new(HostResolversTransport {
                resolvers: Vec::new(),
            })),
            policy: RwLock::new(Arc::new(ExitBypassPolicy::default())),
            exit_active: AtomicBool::new(false),
            suppress_aaaa_always: !has_global_ipv6(),
            in_flight: AtomicUsize::new(0),
            domestic_failures: AtomicUsize::new(0),
            domestic_failing_since: Mutex::new(None),
            port: local_addr.port(),
            takeover_enabled,
            takeover: Mutex::new(None),
            takeover_released: AtomicBool::new(false),
            classes: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
        });

        let udp = Arc::new(udp);
        let mut tasks = Vec::with_capacity(3);
        {
            let udp = udp.clone();
            let udp_state = state.clone();
            tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; MAX_DNS_MESSAGE];
                loop {
                    let Ok((len, peer)) = udp.recv_from(&mut buf).await else {
                        continue;
                    };
                    if len < 12 || peer == local_addr {
                        continue;
                    }
                    let query = buf[..len].to_vec();
                    let state = udp_state.clone();
                    let udp = udp.clone();
                    tokio::spawn(async move {
                        let reply = serve(state, query, true).await;
                        if !reply.is_empty() {
                            let _ = udp.send_to(&reply, peer).await;
                        }
                    });
                }
            }));
        }
        {
            let tcp_state = state.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = tcp.accept().await else {
                        continue;
                    };
                    let state = tcp_state.clone();
                    tokio::spawn(async move {
                        let _ = stream.set_nodelay(true);
                        loop {
                            let mut len = [0u8; 2];
                            if stream.read_exact(&mut len).await.is_err() {
                                return;
                            }
                            let len = u16::from_be_bytes(len) as usize;
                            if !(12..=MAX_DNS_MESSAGE).contains(&len) {
                                return;
                            }
                            let mut query = vec![0u8; len];
                            if stream.read_exact(&mut query).await.is_err() {
                                return;
                            }
                            let reply = serve(state.clone(), query, false).await;
                            let mut framed = (reply.len() as u16).to_be_bytes().to_vec();
                            framed.extend_from_slice(&reply);
                            if stream.write_all(&framed).await.is_err() {
                                return;
                            }
                        }
                    });
                }
            }));
        }

        {
            let probe_state = state.clone();
            tasks.push(tokio::spawn(async move {
                let mut tick = tokio::time::interval(TAKEOVER_RETRY_INTERVAL);
                loop {
                    tick.tick().await;
                    if !probe_state.takeover_is_due() {
                        continue;
                    }
                    let Some(query) = encode_query(0, TAKEOVER_PROBE_NAME, QTYPE_A) else {
                        continue;
                    };
                    if probe_state.domestic.exchange(&query).await.is_some() {
                        probe_state.domestic_recovered();
                    }
                }
            }));
        }

        info!(%local_addr, "built-in split DNS resolver listening");
        Ok(Self {
            local_addr,
            state,
            exit_dialer,
            exit_node,
            tasks,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Whether the host's DNS traffic is currently redirected into this resolver.
    pub fn system_dns_active(&self) -> bool {
        self.state.takeover.lock().unwrap().is_some()
    }

    /// Switches the exit every overseas lookup goes through; `None` means there is no exit.
    pub fn set_exit_node(&self, exit: Option<NodeId>) {
        let changed = {
            let mut current = self.exit_node.write().unwrap();
            let changed = *current != exit;
            *current = exit;
            changed
        };
        self.state.exit_active.store(exit.is_some(), Ordering::Relaxed);
        if changed {
            self.state.forget_everything();
            self.state.sync_takeover();
        }
    }

    /// Called when the exit went away and came back: its old link will never answer again, so
    /// the next overseas lookup has to dial a new one instead of waiting on the stale one.
    pub fn refresh_exit_link(&self) {
        let dialer = self.exit_dialer.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                dialer.reset().await;
            });
        }
    }

    /// Decides which addresses count as mainland; a change invalidates every cached decision.
    pub fn set_policy(&self, policy: Arc<ExitBypassPolicy>) {
        let changed = {
            let mut current = self.state.policy.write().unwrap();
            let changed = **current != *policy;
            *current = policy;
            changed
        };
        if changed {
            self.state.forget_everything();
        }
    }

    pub fn shutdown(&self) {
        if let Some(mut active) = self.state.takeover.lock().unwrap().take() {
            active.remove();
        }
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Drop for LocalDnsServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn serve(state: Arc<ResolverState>, query: Vec<u8>, udp: bool) -> Vec<u8> {
    struct InFlight<'a>(&'a ResolverState);
    impl Drop for InFlight<'_> {
        fn drop(&mut self) {
            self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
        }
    }
    if state.in_flight.fetch_add(1, Ordering::Relaxed) >= MAX_IN_FLIGHT {
        state.in_flight.fetch_sub(1, Ordering::Relaxed);
        return error_response(&query, RCODE_SERVFAIL);
    }
    let _in_flight = InFlight(&state);
    tokio::time::timeout(QUERY_TIMEOUT, state.answer(&query, udp))
        .await
        .unwrap_or_else(|_| error_response(&query, RCODE_SERVFAIL))
}

fn has_global_ipv6() -> bool {
    let Ok(socket) = std::net::UdpSocket::bind("[::]:0") else {
        return false;
    };
    if socket.connect("[2001:4860:4860::8888]:53").is_err() {
        return false;
    }
    socket.local_addr().is_ok_and(|addr| match addr.ip() {
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && ip.segments()[0] & 0xfe00 != 0xfc00
        }
        IpAddr::V4(_) => false,
    })
}

fn is_private_name(name: &str) -> bool {
    !name.contains('.')
        || PRIVATE_SUFFIXES
            .iter()
            .any(|suffix| name == *suffix || name.ends_with(&format!(".{suffix}")))
}

fn encode_query(id: u16, name: &str, qtype: u16) -> Option<Vec<u8>> {
    let mut message = Vec::with_capacity(32 + name.len());
    message.extend_from_slice(&id.to_be_bytes());
    message.extend_from_slice(&[0x01, 0x00]);
    message.extend_from_slice(&1u16.to_be_bytes());
    message.extend_from_slice(&[0; 6]);
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        message.push(label.len() as u8);
        message.extend_from_slice(label.as_bytes());
    }
    message.push(0);
    message.extend_from_slice(&qtype.to_be_bytes());
    message.extend_from_slice(&QCLASS_IN.to_be_bytes());
    Some(message)
}

fn is_reply_to(query: &[u8], reply: &[u8]) -> bool {
    reply.len() >= 12
        && reply[0] == query[0]
        && reply[1] == query[1]
        && reply[2] & 0x80 != 0
        && reply[2] & 0x02 == 0
}

fn rcode_of(message: &[u8]) -> Option<u8> {
    (message.len() >= 12 && message[2] & 0x80 != 0).then_some(message[3] & 0x0f)
}

fn be16(message: &[u8], at: usize) -> Option<usize> {
    let bytes = message.get(at..at + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]) as usize)
}

fn skip_name(message: &[u8], mut at: usize) -> Option<usize> {
    for _ in 0..=128 {
        let length = *message.get(at)?;
        match length {
            0 => return Some(at + 1),
            0xc0..=0xff => return Some(at + 2).filter(|end| *end <= message.len()),
            0x40..=0xbf => return None,
            _ => at += 1 + length as usize,
        }
    }
    None
}

/// `(rcode, has answers, smallest record TTL)` of an untruncated response.
fn summarize(message: &[u8]) -> Option<(u8, bool, Option<u32>)> {
    if message.len() < 12 || message[2] & 0x80 == 0 || message[2] & 0x02 != 0 {
        return None;
    }
    let questions = be16(message, 4)?;
    let answers = be16(message, 6)?;
    let authority = be16(message, 8)?;
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(message, at)?.checked_add(4)?;
    }
    let mut min_ttl: Option<u32> = None;
    for _ in 0..(answers + authority) {
        at = skip_name(message, at)?;
        if at + 10 > message.len() {
            return None;
        }
        let ttl = u32::from_be_bytes([
            message[at + 4],
            message[at + 5],
            message[at + 6],
            message[at + 7],
        ]);
        at = at.checked_add(10 + be16(message, at + 8)?)?;
        if at > message.len() {
            return None;
        }
        min_ttl = Some(min_ttl.map_or(ttl, |min| min.min(ttl)));
    }
    Some((message[3] & 0x0f, answers > 0, min_ttl))
}

/// Largest response the client announced it accepts (`512` without EDNS).
fn advertised_payload(query: &[u8]) -> usize {
    let Some(question) = parse_single_question(query) else {
        return 512;
    };
    let additional = u16::from_be_bytes([query[10], query[11]]) as usize;
    // A query carries no answers or authority records, so additions follow the question.
    let mut at = question.qname_end + 4;
    for _ in 0..additional {
        let Some(next) = skip_name(query, at) else {
            break;
        };
        if next + 10 > query.len() {
            break;
        }
        let kind = u16::from_be_bytes([query[next], query[next + 1]]);
        let payload = u16::from_be_bytes([query[next + 2], query[next + 3]]) as usize;
        let length = u16::from_be_bytes([query[next + 8], query[next + 9]]) as usize;
        if kind == 41 {
            return payload.max(512);
        }
        at = next + 10 + length;
    }
    512
}

/// Brings an upstream answer in line with the query it answers: same ID and question, flags of
/// ours, and small enough for what the client said it accepts.
fn fit_response(query: &[u8], mut reply: Vec<u8>, udp: bool) -> Vec<u8> {
    let Some(question) = parse_single_question(query) else {
        return error_response(query, 1);
    };
    if reply.len() < 12 || reply[2] & 0x80 == 0 {
        return error_response(query, RCODE_SERVFAIL);
    }
    // Upstreams may randomise the letter case of the question; echo it as it was asked.
    let question_end = question.qname_end + 4;
    if skip_name(&reply, 12) == Some(question.qname_end)
        && reply.len() >= question_end
        && query.len() >= question_end
    {
        reply[12..question_end].copy_from_slice(&query[12..question_end]);
    }
    reply[0] = query[0];
    reply[1] = query[1];
    reply[2] = 0x80 | (query[2] & 0x79) | (reply[2] & 0x06);
    reply[3] |= 0x80;
    if udp {
        let limit = advertised_payload(query);
        if reply.len() > limit {
            reply[2] |= 0x02;
            reply.truncate(limit.max(12));
        }
    }
    reply
}

/// A response carrying only the question: `rcode` 0 makes it NODATA, anything else an error.
/// When `parse_single_question` fails on a `>= 12`-byte message, emits a valid 12-byte DNS error
/// header (e.g. `FORMERR`) rather than an empty 0-byte packet.
fn error_response(query: &[u8], rcode: u8) -> Vec<u8> {
    let Some(question) = parse_single_question(query) else {
        if query.len() < 12 {
            return Vec::new();
        }
        let mut reply = Vec::with_capacity(12);
        reply.extend_from_slice(&query[..2]);
        reply.push(0x80 | (query[2] & 0x79));
        reply.push(0x80 | (rcode & 0x0f));
        reply.extend_from_slice(&[0; 8]);
        return reply;
    };
    let mut reply = Vec::with_capacity(question.qname_end + 4);
    reply.extend_from_slice(&query[..2]);
    reply.push(0x80 | (query[2] & 0x79));
    reply.push(0x80 | (rcode & 0x0f));
    reply.extend_from_slice(&1u16.to_be_bytes());
    reply.extend_from_slice(&[0; 6]);
    reply.extend_from_slice(&query[12..question.qname_end + 4]);
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer_dial::BoxExitStream;

    const MAINLAND: Ipv4Addr = Ipv4Addr::new(1, 2, 4, 8);
    const OVERSEAS: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

    /// Answers each `(name, type)` with the addresses it was given; the addresses double as a
    /// marker for which transport answered.
    struct MockTransport {
        answers: Mutex<HashMap<(String, u16), Vec<Ipv4Addr>>>,
        calls: AtomicUsize,
    }

    impl MockTransport {
        fn new(entries: &[(&str, u16, &[Ipv4Addr])]) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(
                    entries
                        .iter()
                        .map(|(name, qtype, ips)| ((name.to_string(), *qtype), ips.to_vec()))
                        .collect(),
                ),
                calls: AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl DnsTransport for MockTransport {
        fn exchange<'a>(&'a self, query: &'a [u8]) -> BoxedExchange<'a> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let reply = parse_single_question(query)
                .and_then(|question| {
                    self.answers
                        .lock()
                        .unwrap()
                        .get(&(question.qname_lower, question.qtype))
                        .cloned()
                })
                .map(|ips| mock_answer(query, &ips));
            Box::pin(async move { reply })
        }
    }

    fn mock_answer(query: &[u8], ips: &[Ipv4Addr]) -> Vec<u8> {
        let question = parse_single_question(query).unwrap();
        let mut reply = Vec::new();
        reply.extend_from_slice(&query[..2]);
        reply.extend_from_slice(&[0x81, 0x80, 0, 1, 0, ips.len() as u8, 0, 0, 0, 0]);
        reply.extend_from_slice(&query[12..question.qname_end + 4]);
        for ip in ips {
            reply.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            reply.extend_from_slice(&ip.octets());
        }
        reply
    }

    fn resolver(
        domestic: Arc<MockTransport>,
        exit: Arc<MockTransport>,
        host: Arc<MockTransport>,
    ) -> Arc<ResolverState> {
        Arc::new(ResolverState {
            domestic,
            exit,
            host: RwLock::new(host),
            policy: RwLock::new(Arc::new(ExitBypassPolicy::default())),
            exit_active: AtomicBool::new(false),
            suppress_aaaa_always: false,
            in_flight: AtomicUsize::new(0),
            domestic_failures: AtomicUsize::new(0),
            domestic_failing_since: Mutex::new(None),
            port: LOCAL_DNS_PORT,
            takeover_enabled: false,
            takeover: Mutex::new(None),
            takeover_released: AtomicBool::new(false),
            classes: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
        })
    }

    #[test]
    fn takeover_is_released_only_by_a_lasting_domestic_outage() {
        // Lookups sent during one link freeze time out together: one outage, however many of them.
        assert!(!should_release_takeover(
            DOMESTIC_FAILURES_TO_RELEASE,
            Duration::from_millis(1500)
        ));
        assert!(!should_release_takeover(50, Duration::from_secs(7)));
        assert!(!should_release_takeover(4, DOMESTIC_DOWN_WINDOW));
        assert!(should_release_takeover(
            DOMESTIC_FAILURES_TO_RELEASE,
            DOMESTIC_DOWN_WINDOW
        ));
        assert!(should_release_takeover(6, Duration::from_secs(30)));
    }

    fn answers(reply: &[u8], ip: Ipv4Addr) -> bool {
        reply.windows(4).any(|window| window == ip.octets())
    }

    #[tokio::test]
    async fn mainland_names_come_from_the_domestic_side_and_are_cached() {
        let domestic = MockTransport::new(&[("www.example.cn", QTYPE_A, &[MAINLAND])]);
        let exit = MockTransport::new(&[]);
        let state = resolver(domestic.clone(), exit.clone(), MockTransport::new(&[]));
        let query = encode_query(7, "www.example.cn", QTYPE_A).unwrap();

        let reply = state.answer(&query, true).await;
        assert_eq!(rcode_of(&reply), Some(0));
        assert!(answers(&reply, MAINLAND));
        assert_eq!(exit.calls(), 0);

        state.answer(&query, true).await;
        assert_eq!(domestic.calls(), 1);
    }

    #[tokio::test]
    async fn overseas_names_go_through_the_exit_once_there_is_one() {
        let via_exit = Ipv4Addr::new(142, 250, 0, 1);
        let domestic = MockTransport::new(&[("cdn.example.com", QTYPE_A, &[OVERSEAS])]);
        let exit = MockTransport::new(&[("cdn.example.com", QTYPE_A, &[via_exit])]);
        let state = resolver(domestic.clone(), exit.clone(), MockTransport::new(&[]));
        let query = encode_query(1, "cdn.example.com", QTYPE_A).unwrap();

        // Without an exit the domestic answer is the best there is.
        let reply = state.answer(&query, true).await;
        assert!(answers(&reply, OVERSEAS));

        state.exit_active.store(true, Ordering::Relaxed);
        state.forget_everything();
        let reply = state.answer(&query, true).await;
        assert!(answers(&reply, via_exit));
        assert_eq!(domestic.calls(), 2);
        assert_eq!(exit.calls(), 1);
    }

    #[tokio::test]
    async fn names_that_must_leave_are_never_asked_of_the_domestic_side() {
        let via_exit = Ipv4Addr::new(20, 205, 243, 166);
        let domestic = MockTransport::new(&[("github.com", QTYPE_A, &[MAINLAND])]);
        let exit = MockTransport::new(&[("github.com", QTYPE_A, &[via_exit])]);
        let state = resolver(domestic.clone(), exit.clone(), MockTransport::new(&[]));
        state.exit_active.store(true, Ordering::Relaxed);
        let query = encode_query(2, "github.com", QTYPE_A).unwrap();

        let reply = state.answer(&query, true).await;
        assert!(answers(&reply, via_exit));
        assert_eq!(domestic.calls(), 0);
    }

    #[tokio::test]
    async fn an_a_lookup_decides_the_side_for_every_other_record_type() {
        let https = 65u16;
        let domestic_marker = Ipv4Addr::new(10, 0, 0, 1);
        let exit_marker = Ipv4Addr::new(10, 0, 0, 2);
        let domestic = MockTransport::new(&[
            ("cn-site.example", QTYPE_A, &[MAINLAND]),
            ("cn-site.example", https, &[domestic_marker]),
            ("abroad-site.example", QTYPE_A, &[OVERSEAS]),
            ("abroad-site.example", https, &[domestic_marker]),
        ]);
        let exit = MockTransport::new(&[("abroad-site.example", https, &[exit_marker])]);
        let state = resolver(domestic.clone(), exit.clone(), MockTransport::new(&[]));
        state.exit_active.store(true, Ordering::Relaxed);

        let mainland = state
            .answer(&encode_query(3, "cn-site.example", https).unwrap(), true)
            .await;
        assert!(answers(&mainland, domestic_marker));
        assert_eq!(exit.calls(), 0);

        let abroad = state
            .answer(&encode_query(4, "abroad-site.example", https).unwrap(), true)
            .await;
        assert!(answers(&abroad, exit_marker));

        // One A probe per name, not one per record type.
        assert_eq!(domestic.calls(), 3);
        assert_eq!(exit.calls(), 1);
    }

    #[tokio::test]
    async fn overseas_names_advertise_no_ipv6_while_the_exit_carries_them() {
        let domestic = MockTransport::new(&[("www.example.org", QTYPE_A, &[OVERSEAS])]);
        let exit = MockTransport::new(&[("www.example.org", QTYPE_AAAA, &[MAINLAND])]);
        let state = resolver(domestic, exit.clone(), MockTransport::new(&[]));
        state.exit_active.store(true, Ordering::Relaxed);
        let query = encode_query(5, "www.example.org", QTYPE_AAAA).unwrap();

        let reply = state.answer(&query, true).await;
        assert_eq!(rcode_of(&reply), Some(0));
        assert_eq!(reply.len(), query.len());
        assert_eq!(exit.calls(), 0);
    }

    #[tokio::test]
    async fn lan_names_are_left_to_the_host_resolvers() {
        let nas = Ipv4Addr::new(192, 168, 1, 5);
        let domestic = MockTransport::new(&[("nas.lan", QTYPE_A, &[MAINLAND])]);
        let host = MockTransport::new(&[("nas.lan", QTYPE_A, &[nas])]);
        let state = resolver(domestic.clone(), MockTransport::new(&[]), host);
        let query = encode_query(6, "nas.lan", QTYPE_A).unwrap();

        let reply = state.answer(&query, true).await;
        assert!(answers(&reply, nas));
        assert_eq!(domestic.calls(), 0);
    }

    #[tokio::test]
    async fn failures_are_not_cached() {
        let domestic = MockTransport::new(&[]);
        let state = resolver(domestic.clone(), MockTransport::new(&[]), MockTransport::new(&[]));
        let query = encode_query(8, "missing.example", QTYPE_A).unwrap();

        for _ in 0..2 {
            assert_eq!(
                rcode_of(&state.answer(&query, true).await),
                Some(RCODE_SERVFAIL)
            );
        }
        assert_eq!(domestic.calls(), 2);
    }

    #[test]
    fn responses_echo_the_query_and_shrink_for_clients_without_edns() {
        let query = encode_query(0x1234, "big.example", QTYPE_A).unwrap();
        let addresses: Vec<Ipv4Addr> = (0..40u8).map(|i| Ipv4Addr::new(203, 0, 113, i)).collect();
        let upstream = {
            let mut reply = encode_query(0xbeef, "big.example", QTYPE_A).unwrap();
            reply[2] = 0x81;
            reply[7] = addresses.len() as u8;
            for ip in &addresses {
                reply.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
                reply.extend_from_slice(&ip.octets());
            }
            reply
        };
        assert!(upstream.len() > 512);

        let over_udp = fit_response(&query, upstream.clone(), true);
        assert_eq!(&over_udp[..2], &[0x12, 0x34]);
        assert_eq!(over_udp[2] & 0x02, 0x02);
        assert_eq!(over_udp.len(), 512);

        let over_tcp = fit_response(&query, upstream, false);
        assert_eq!(over_tcp[2] & 0x02, 0);
        assert_eq!(be16(&over_tcp, 6), Some(addresses.len()));
        assert_eq!(summarize(&over_tcp).map(|(rcode, _, _)| rcode), Some(0));
    }

    #[tokio::test]
    async fn dns_over_tcp_frames_the_query_and_reads_one_answer() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let query = encode_query(9, "tcp.example", QTYPE_A).unwrap();
        let expected = mock_answer(&query, &[MAINLAND]);
        let relayed = query.clone();
        let to_send = expected.clone();
        let server_task = tokio::spawn(async move {
            let mut len = [0u8; 2];
            server.read_exact(&mut len).await.unwrap();
            let mut received = vec![0u8; u16::from_be_bytes(len) as usize];
            server.read_exact(&mut received).await.unwrap();
            assert_eq!(received, relayed);
            let mut framed = (to_send.len() as u16).to_be_bytes().to_vec();
            framed.extend_from_slice(&to_send);
            server.write_all(&framed).await.unwrap();
        });
        assert_eq!(
            exchange_dns_over_tcp(&mut client, &query).await,
            Some(expected)
        );
        server_task.await.unwrap();
    }

    /// Opens streams whose far end either answers the one DNS query it receives or stays silent
    /// for good, which is what the link to a restarted exit looks like.
    struct ScriptedExit {
        answers: Mutex<std::collections::VecDeque<bool>>,
        resets: AtomicUsize,
    }

    impl ScriptedExit {
        fn new(answers: Vec<bool>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into()),
                resets: AtomicUsize::new(0),
            })
        }

        fn resets(&self) -> usize {
            self.resets.load(Ordering::Relaxed)
        }
    }

    impl ExitTcpDialer for ScriptedExit {
        fn open<'a>(
            &'a self,
            _addr: SocketAddr,
        ) -> Pin<Box<dyn Future<Output = io::Result<BoxExitStream>> + Send + 'a>> {
            Box::pin(async move {
                let answers = self.answers.lock().unwrap().pop_front().unwrap_or(true);
                let (client, server) = tokio::io::duplex(256);
                if answers {
                    tokio::spawn(async move {
                        let mut server = server;
                        let mut len = [0u8; 2];
                        if server.read_exact(&mut len).await.is_err() {
                            return;
                        }
                        let mut query = vec![0u8; u16::from_be_bytes(len) as usize];
                        if server.read_exact(&mut query).await.is_err() {
                            return;
                        }
                        let reply = mock_answer(&query, &[OVERSEAS]);
                        let mut framed = (reply.len() as u16).to_be_bytes().to_vec();
                        framed.extend_from_slice(&reply);
                        let _ = server.write_all(&framed).await;
                    });
                } else {
                    tokio::spawn(async move {
                        std::future::pending::<()>().await;
                        drop(server);
                    });
                }
                Ok(Box::new(client) as BoxExitStream)
            })
        }

        fn reset(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.resets.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {})
        }
    }

    fn exit_transport(dialer: Arc<ScriptedExit>) -> ExitTcpTransport {
        ExitTcpTransport {
            dialer,
            attempt_timeout: Duration::from_millis(80),
        }
    }

    #[tokio::test]
    async fn a_silent_link_to_the_exit_is_replaced_before_the_next_resolver() {
        let dialer = ScriptedExit::new(vec![false, true]);
        let transport = exit_transport(dialer.clone());
        let query = encode_query(1, "www.example.org", QTYPE_A).unwrap();

        let started = Instant::now();
        let reply = tokio::time::timeout(Duration::from_secs(2), transport.exchange(&query))
            .await
            .expect("must recover instead of hanging")
            .expect("the second resolver answers");

        assert!(answers(&reply, OVERSEAS));
        assert_eq!(dialer.resets(), 1);
        assert!(started.elapsed() < Duration::from_millis(1500));
    }

    #[tokio::test]
    async fn a_link_that_answers_is_kept() {
        let dialer = ScriptedExit::new(vec![true]);
        let transport = exit_transport(dialer.clone());
        let query = encode_query(2, "www.example.org", QTYPE_A).unwrap();

        assert!(transport.exchange(&query).await.is_some());
        assert_eq!(dialer.resets(), 0);
    }

    #[tokio::test]
    async fn two_silent_resolvers_give_up_instead_of_hanging() {
        let dialer = ScriptedExit::new(vec![false, false, false, false]);
        let transport = exit_transport(dialer.clone());
        let query = encode_query(3, "www.example.org", QTYPE_A).unwrap();

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), transport.exchange(&query)).await,
            Ok(None)
        );
        assert_eq!(dialer.resets(), 2);
    }

    #[test]
    fn private_names_and_payload_limits_are_recognised() {
        assert!(is_private_name("router"));
        assert!(is_private_name("printer.lan"));
        assert!(is_private_name("nas.home.arpa"));
        assert!(!is_private_name("example.com"));
        assert!(!is_private_name("lan.com"));

        let plain = encode_query(1, "a.example", QTYPE_A).unwrap();
        assert_eq!(advertised_payload(&plain), 512);
        let mut with_edns = plain.clone();
        with_edns[11] = 1;
        // An OPT pseudo-record: root name, type 41, UDP payload size 4096, no data.
        with_edns.extend_from_slice(&[0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(advertised_payload(&with_edns), 4096);
    }

    #[test]
    fn fit_response_handles_short_question_without_panicking_and_malformed_query_returns_formerr() {
        let query = encode_query(0xabcd, "example.com", QTYPE_A).unwrap();
        let q = parse_single_question(&query).unwrap();
        // Reply has matching qname ending at `q.qname_end`, but truncated before QTYPE/QCLASS (+4).
        let mut short_reply = query[..q.qname_end + 2].to_vec();
        short_reply[2] = 0x81;
        let fitted = fit_response(&query, short_reply, true);
        assert_eq!(&fitted[..2], &[0xab, 0xcd]);
        assert_eq!(fitted[2] & 0x80, 0x80);

        // Malformed >=12-byte query (QDCOUNT=0) must return a valid 12-byte FORMERR header.
        let malformed = [0x42, 0x99, 0x01, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
        let err = error_response(&malformed, 1);
        assert_eq!(err.len(), 12);
        assert_eq!(&err[..2], &[0x42, 0x99]);
        assert_eq!(err[2] & 0x80, 0x80);
        assert_eq!(err[3] & 0x0f, 1); // FORMERR
    }

    #[test]
    fn make_room_caps_unexpired_cache_strictly_at_max_entries() {
        let mut map: HashMap<usize, Instant> = HashMap::new();
        let base = Instant::now() + Duration::from_secs(60);
        for i in 0..(MAX_CACHE_ENTRIES + 50) {
            make_room(&mut map, &i, |t| *t);
            map.insert(i, base + Duration::from_millis(i as u64));
            assert!(map.len() <= MAX_CACHE_ENTRIES);
        }
        assert_eq!(map.len(), MAX_CACHE_ENTRIES);
        // Earliest entries should have been evicted first.
        assert!(!map.contains_key(&0));
        assert!(map.contains_key(&(MAX_CACHE_ENTRIES + 49)));
    }

    #[tokio::test]
    async fn marked_udp_socket_binds_wildcard_ephemeral_and_bind_dns_sockets_falls_back_symmetrically() {
        // Two concurrent sockets targeting LAN IPv4 must bind 0.0.0.0:<ephemeral> without colliding.
        let s1 = marked_udp_socket(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))).unwrap();
        let s2 = marked_udp_socket(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))).unwrap();
        assert_eq!(s1.local_addr().unwrap().ip(), IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_ne!(s1.local_addr().unwrap().port(), 0);
        assert_ne!(s1.local_addr().unwrap().port(), s2.local_addr().unwrap().port());

        // Occupy ONLY TCP on an ephemeral port (leaving UDP free) -> bind_dns_sockets must
        // fall back cleanly to another matching UDP+TCP port pair instead of failing!
        let occupied_tcp = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let occupied_port = occupied_tcp.local_addr().unwrap().port();
        let (udp, tcp, addr) = bind_dns_sockets(occupied_port).await.unwrap();
        assert_ne!(addr.port(), occupied_port);
        assert_eq!(udp.local_addr().unwrap(), addr);
        assert_eq!(tcp.local_addr().unwrap(), addr);
        drop((udp, tcp, occupied_tcp));
    }

    #[test]
    fn domestic_recovered_resyncs_even_after_forget_everything_zeroed_failures() {
        let state = resolver(
            MockTransport::new(&[]),
            MockTransport::new(&[]),
            MockTransport::new(&[]),
        );
        // Simulate release after domestic outage followed by set_policy() -> forget_everything().
        state.takeover_released.store(true, Ordering::Relaxed);
        state.forget_everything();
        assert_eq!(state.domestic_failures.load(Ordering::Relaxed), 0);
        // Calling domestic_recovered() must NOT early-return: sync_takeover() runs and clears
        // takeover_released because exit_active is false.
        state.domestic_recovered();
        assert!(!state.takeover_released.load(Ordering::Relaxed));
    }

    /// Needs network access: proves both domestic endpoints accept us at the pinned address and
    /// that their certificates validate against the roots compiled into the binary.
    #[tokio::test]
    #[ignore = "needs network access"]
    async fn domestic_doh_endpoints_answer_at_their_pinned_addresses() {
        let doh = DohTransport::new(DOMESTIC_DOH).expect("domestic endpoints");
        let query = encode_query(0x1234, "www.baidu.com", QTYPE_A).unwrap();
        for (client, url) in &doh.endpoints {
            let response = client
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/dns-message")
                .body(query.clone())
                .send()
                .await
                .unwrap_or_else(|error| panic!("{url}: {error}"));
            assert!(response.status().is_success(), "{url}: {}", response.status());
            let bytes = response.bytes().await.unwrap();
            assert!(is_reply_to(&query, &bytes), "{url}: not a reply to the query");
            assert_eq!(rcode_of(&bytes), Some(0), "{url}");
        }
        assert_eq!(summarize(&doh.exchange(&query).await.unwrap()).map(|(rcode, _, _)| rcode), Some(0));
    }
}
