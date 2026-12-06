//! Cross-platform smart Split DNS resolver for L3 TUN exit mode.
//!
//! When an exit node is active, DNS queries to the published exit resolvers
//! (`1.1.1.1` / `8.8.8.8` UDP/53) enter the TUN interface:
//!
//! - On mobile IPv4-only exits (Android / HarmonyOS), `AAAA` queries receive an
//!   immediate `NODATA` reply so IPv6 cannot leak around the IPv4 exit or stall.
//! - Domains in `FORCE_EXIT_DOMAIN_SUFFIXES` (Google / YouTube / OpenAI /
//!   Claude / GitHub / etc.) bypass domestic probing and go straight through
//!   the exit node for clean overseas resolution.
//! - When `ExitBypassPolicy::should_split_domestic_dns()` is true, `A` queries
//!   are probed directly against domestic resolvers (`223.5.5.5` hedged with
//!   `119.29.29.29`, plus an optional platform DoH fallback such as Android's
//!   `ExitDns.exchange` when UDP/53 is blocked on restricted Wi-Fi).
//! - Domestic answers are accepted ONLY when `RCODE == NOERROR`, at least one
//!   `A` record is present, and EVERY `A` record satisfies
//!   `ExitBypassPolicy::accepts_domestic_dns_ipv4` (public `geoip:cn` or
//!   explicit user-excluded CIDR — never loopback, unspecified, or poisoned
//!   foreign IPs). Accepted answers are cached and replied directly back into
//!   TUN (~10–20 ms), so mainland apps & WeChat Mini Programs connect directly
//!   over the local ISP instead of detouring through an overseas exit!
//! - Any foreign, poisoned, non-bypassed, or failed domestic answer is
//!   discarded and the original unmodified DNS packet is forwarded through the
//!   exit node.

use crate::cidr::ExitBypassPolicy;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

const DNS_PORT: u16 = 53;
const QTYPE_A: u16 = 1;
const QTYPE_AAAA: u16 = 28;
const QCLASS_IN: u16 = 1;
pub const MAX_DNS_MESSAGE: usize = 4096;

const EXIT_RESOLVERS: [[u8; 4]; 4] = [
    [100, 100, 100, 53],
    [100, 100, 100, 54],
    [1, 1, 1, 1],
    [8, 8, 8, 8],
];
pub const VIRTUAL_DNS_PRIMARY: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 53);
pub const VIRTUAL_DNS_SECONDARY: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 54);
const UPSTREAM_DNS_PRIMARY: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const UPSTREAM_DNS_SECONDARY: Ipv4Addr = Ipv4Addr::new(8, 8, 8, 8);
const VIRTUAL_DNS_NAT_TTL: Duration = Duration::from_secs(30);
const VIRTUAL_DNS_NAT_MAX: usize = 512;

const DOMESTIC_UPSTREAMS: [([u8; 4], u16); 2] = [([223, 5, 5, 5], 53), ([119, 29, 29, 29], 53)];
const DOMESTIC_HEDGE_DELAY: Duration = Duration::from_millis(120);
const DOMESTIC_UDP_TIMEOUT: Duration = Duration::from_millis(400);
const DOMESTIC_CIRCUIT_COOLDOWN: Duration = Duration::from_secs(60);
const DOMESTIC_CONSECUTIVE_FAILURES_FOR_COOLDOWN: usize = 4;
const MIN_DOMESTIC_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_DOMESTIC_CACHE_TTL: Duration = Duration::from_secs(300);
const FOREIGN_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_CACHE_ENTRIES: usize = 1024;
const MAX_IN_FLIGHT: usize = 64;

pub const REPLY_QUEUE: usize = 128;
pub const FORWARD_QUEUE: usize = 128;

/// Optional C-ABI synchronous DoH fallback registered by platform bridges (e.g. Android `ExitDns.exchange`).
/// Returns response wire length in `[12, out_cap]` on success, or `<= 0` on failure.
pub type DomesticDohCallback =
    extern "C" fn(query_ptr: *const u8, query_len: usize, out_ptr: *mut u8, out_cap: usize) -> i32;

static DOMESTIC_DOH_CB: RwLock<Option<DomesticDohCallback>> = RwLock::new(None);

/// Registers (or clears) a platform-level DoH fallback used when direct domestic UDP/53 fails.
pub fn set_domestic_doh_callback(cb: Option<DomesticDohCallback>) {
    if let Ok(mut guard) = DOMESTIC_DOH_CB.write() {
        *guard = cb;
    }
}

fn call_domestic_doh_fallback(query_dns: &[u8]) -> Option<Vec<u8>> {
    let cb = (*DOMESTIC_DOH_CB.read().ok()?)?;
    if query_dns.len() < 12 || query_dns.len() > MAX_DNS_MESSAGE {
        return None;
    }
    let mut out = vec![0u8; MAX_DNS_MESSAGE];
    let n = cb(query_dns.as_ptr(), query_dns.len(), out.as_mut_ptr(), out.len());
    if n >= 12 && (n as usize) <= MAX_DNS_MESSAGE {
        out.truncate(n as usize);
        Some(out)
    } else {
        None
    }
}

/// Overseas domains that must ALWAYS resolve via the exit resolver rather than
/// domestic DNS. Several global ecosystems (Google `gstatic`/`googleapis`/
/// `app-measurement`/`recaptcha`, Bing, LinkedIn) serve mainland China IPs to
/// domestic resolvers, which would otherwise land inside `geoip:cn` and split a
/// single overseas app across China direct and exit traffic or redirect to a
/// China-localized site.
const FORCE_EXIT_DOMAIN_SUFFIXES: &[&str] = &[
    // Google / GMS / Gemini / YouTube / Firebase / reCAPTCHA
    "google.com",
    "google.com.hk",
    "google.co.jp",
    "google.dev",
    "googleblog.com",
    "googleapis.com",
    "gstatic.com",
    "googleusercontent.com",
    "googlevideo.com",
    "youtube.com",
    "youtu.be",
    "ytimg.com",
    "ggpht.com",
    "gvt1.com",
    "gvt2.com",
    "gvt3.com",
    "android.com",
    "chrome.com",
    "chromium.org",
    "firebaseio.com",
    "firebaseapp.com",
    "app-measurement.com",
    "recaptcha.net",
    "google-analytics.com",
    "googletagmanager.com",
    "googlesyndication.com",
    "googleadservices.com",
    "doubleclick.net",
    "withgoogle.com",
    "deepmind.com",
    "deepmind.google",
    "g.co",
    "goo.gl",
    "pki.goog",
    // AI / LLM
    "openai.com",
    "chatgpt.com",
    "oaistatic.com",
    "oaiusercontent.com",
    "anthropic.com",
    "claude.ai",
    "claude.com",
    "perplexity.ai",
    "x.ai",
    "grok.com",
    "cursor.sh",
    "cursor.com",
    "poe.com",
    "huggingface.co",
    "hf.co",
    "midjourney.com",
    // Microsoft / Bing / LinkedIn / GitHub
    "bing.com",
    "bingapis.com",
    "copilot.microsoft.com",
    "linkedin.com",
    "licdn.com",
    "github.com",
    "githubusercontent.com",
    "githubassets.com",
    "github.io",
    // Social / Messaging / Media / News / Dev
    "x.com",
    "twitter.com",
    "twimg.com",
    "t.co",
    "telegram.org",
    "t.me",
    "telegra.ph",
    "discord.com",
    "discord.gg",
    "discordapp.com",
    "discordapp.net",
    "facebook.com",
    "fbcdn.net",
    "instagram.com",
    "cdninstagram.com",
    "whatsapp.com",
    "whatsapp.net",
    "threads.net",
    "reddit.com",
    "redd.it",
    "redditstatic.com",
    "redditmedia.com",
    "wikipedia.org",
    "wikimedia.org",
    "tiktok.com",
    "tiktokv.com",
    "netflix.com",
    "nflxvideo.net",
    "spotify.com",
    "scdn.co",
    "twitch.tv",
    "vimeo.com",
    "medium.com",
    "substack.com",
    "notion.so",
    "slack.com",
    "dropbox.com",
    "line.me",
    "quora.com",
    "bbc.com",
    "bbc.co.uk",
    "nytimes.com",
    "reuters.com",
    "bloomberg.com",
    "wsj.com",
    "economist.com",
    "pixiv.net",
    "steampowered.com",
    "steamcommunity.com",
];

const FORCE_EXIT_DOMAIN_EXCEPTIONS: &[&str] = &["cn.bing.com"];

pub fn is_force_exit_domain(qname_lower: &str) -> bool {
    let name = qname_lower.trim_end_matches('.');
    if name.is_empty() {
        return false;
    }
    if FORCE_EXIT_DOMAIN_EXCEPTIONS
        .iter()
        .any(|suffix| domain_matches_suffix(name, suffix))
    {
        return false;
    }
    FORCE_EXIT_DOMAIN_SUFFIXES
        .iter()
        .any(|suffix| domain_matches_suffix(name, suffix))
}

fn domain_matches_suffix(domain: &str, suffix: &str) -> bool {
    if domain == suffix {
        return true;
    }
    domain.len() > suffix.len()
        && domain.ends_with(suffix)
        && domain.as_bytes()[domain.len() - suffix.len() - 1] == b'.'
}

pub enum InterceptOutcome {
    NotClaimed(Vec<u8>),
    ReplyNow(Vec<u8>),
    HandledAsync,
}

#[derive(Clone)]
pub struct ExitDnsResolver {
    state: Arc<ExitDnsState>,
}

struct ExitDnsState {
    cache: Mutex<HashMap<String, CachedEntry>>,
    in_flight: AtomicUsize,
    consecutive_timeouts: AtomicUsize,
    cooldown_until: Mutex<Option<Instant>>,
    upstreams: Vec<SocketAddr>,
    use_doh_fallback: bool,
}

#[derive(Clone)]
enum CachedEntry {
    Domestic {
        wire: Vec<u8>,
        qname_end: usize,
        ttl_offsets: Vec<usize>,
        cached_at: Instant,
        expires_at: Instant,
    },
    ForwardToExit {
        expires_at: Instant,
    },
}

struct Query<'a> {
    source: [u8; 4],
    destination: [u8; 4],
    source_port: u16,
    dns: &'a [u8],
}

pub struct ParsedQuestion {
    pub qname_lower: String,
    pub qname_end: usize,
    pub qtype: u16,
    pub qclass: u16,
}

/// What to do with a domestic answer to an `A` query once every address has been checked against
/// the bypass policy.
#[derive(Debug, PartialEq, Eq)]
pub enum ValidationOutcome {
    DomesticBypass {
        ttl_secs: u32,
        ttl_offsets: Vec<usize>,
        qname_end: usize,
    },
    ForwardToExit,
    TransientFailure,
}

impl Default for ExitDnsResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl ExitDnsResolver {
    pub fn new() -> Self {
        let upstreams = DOMESTIC_UPSTREAMS
            .into_iter()
            .map(|(ip, port)| SocketAddr::from((Ipv4Addr::from(ip), port)))
            .collect();
        Self::with_upstreams(upstreams, true)
    }

    pub fn with_upstreams(upstreams: Vec<SocketAddr>, use_doh_fallback: bool) -> Self {
        Self {
            state: Arc::new(ExitDnsState {
                cache: Mutex::new(HashMap::new()),
                in_flight: AtomicUsize::new(0),
                consecutive_timeouts: AtomicUsize::new(0),
                cooldown_until: Mutex::new(None),
                upstreams,
                use_doh_fallback,
            }),
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut cache) = self.state.cache.lock() {
            cache.clear();
        }
        self.state.consecutive_timeouts.store(0, Ordering::Relaxed);
        if let Ok(mut cooldown) = self.state.cooldown_until.lock() {
            *cooldown = None;
        }
    }

    pub fn intercept(
        &self,
        packet: Vec<u8>,
        mtu: u16,
        policy: &Arc<ExitBypassPolicy>,
        suppress_aaaa: bool,
        reply_tx: &mpsc::Sender<Vec<u8>>,
        forward_tx: &mpsc::Sender<Vec<u8>>,
    ) -> InterceptOutcome {
        let Some(query) = parse_query(&packet) else {
            return InterceptOutcome::NotClaimed(packet);
        };
        let Some(question) = parse_single_question(query.dns) else {
            return InterceptOutcome::NotClaimed(packet);
        };
        if question.qtype == QTYPE_AAAA && suppress_aaaa {
            return match aaaa_reply(&packet, mtu) {
                Some(reply) => InterceptOutcome::ReplyNow(reply),
                None => InterceptOutcome::NotClaimed(packet),
            };
        }
        if question.qtype != QTYPE_A
            || question.qclass != QCLASS_IN
            || !policy.should_split_domestic_dns()
            || is_force_exit_domain(&question.qname_lower)
        {
            return InterceptOutcome::NotClaimed(packet);
        }

        let now = Instant::now();
        if let Some(cached) = self.lookup_cache(&question.qname_lower, now) {
            match cached {
                CachedEntry::ForwardToExit { .. } => {
                    return InterceptOutcome::NotClaimed(packet);
                }
                CachedEntry::Domestic {
                    wire,
                    qname_end,
                    ttl_offsets,
                    cached_at,
                    ..
                } => {
                    if let Some(reply) = build_cached_reply(
                        &query,
                        question.qname_end,
                        &wire,
                        qname_end,
                        &ttl_offsets,
                        now.saturating_duration_since(cached_at).as_secs() as u32,
                        mtu,
                    ) {
                        return InterceptOutcome::ReplyNow(reply);
                    }
                }
            }
        }

        if self.in_cooldown(now) {
            return InterceptOutcome::NotClaimed(packet);
        }
        let previous = self.state.in_flight.fetch_add(1, Ordering::Relaxed);
        if previous >= MAX_IN_FLIGHT {
            self.state.in_flight.fetch_sub(1, Ordering::Relaxed);
            return InterceptOutcome::NotClaimed(packet);
        }

        let state = Arc::clone(&self.state);
        let policy = Arc::clone(policy);
        let qname_lower = question.qname_lower;
        let reply_tx = reply_tx.clone();
        let forward_tx = forward_tx.clone();
        tokio::spawn(async move {
            struct InFlightGuard(Arc<ExitDnsState>);
            impl Drop for InFlightGuard {
                fn drop(&mut self) {
                    self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
                }
            }
            let _guard = InFlightGuard(Arc::clone(&state));
            resolve_or_forward(
                state,
                packet,
                qname_lower,
                mtu,
                policy,
                reply_tx,
                forward_tx,
            )
            .await;
        });
        InterceptOutcome::HandledAsync
    }

    fn lookup_cache(&self, key: &str, now: Instant) -> Option<CachedEntry> {
        let mut cache = self.state.cache.lock().ok()?;
        match cache.get(key) {
            Some(entry) => {
                let expires_at = match entry {
                    CachedEntry::Domestic { expires_at, .. }
                    | CachedEntry::ForwardToExit { expires_at } => *expires_at,
                };
                if now < expires_at {
                    Some(entry.clone())
                } else {
                    cache.remove(key);
                    None
                }
            }
            None => None,
        }
    }

    fn in_cooldown(&self, now: Instant) -> bool {
        let Ok(mut cooldown) = self.state.cooldown_until.lock() else {
            return false;
        };
        if let Some(until) = *cooldown {
            if now < until {
                return true;
            }
            *cooldown = None;
            self.state.consecutive_timeouts.store(0, Ordering::Relaxed);
        }
        false
    }
}

async fn resolve_or_forward(
    state: Arc<ExitDnsState>,
    packet: Vec<u8>,
    qname_lower: String,
    mtu: u16,
    policy: Arc<ExitBypassPolicy>,
    reply_tx: mpsc::Sender<Vec<u8>>,
    forward_tx: mpsc::Sender<Vec<u8>>,
) {
    let Some(query_dns) = parse_query(&packet).map(|query| query.dns.to_vec()) else {
        let _ = forward_tx.send(packet).await;
        return;
    };

    let mut raw_response = exchange_domestic_udp(&state.upstreams, &query_dns).await;
    if raw_response.is_none() && state.use_doh_fallback {
        let doh_query = query_dns.clone();
        raw_response = tokio::task::spawn_blocking(move || call_domestic_doh_fallback(&doh_query))
            .await
            .ok()
            .flatten();
    }

    let Some(response_wire) = raw_response else {
        record_domestic_timeout(&state);
        let _ = forward_tx.send(packet).await;
        return;
    };

    match validate_domestic_a_response(&query_dns, &response_wire, &policy) {
        ValidationOutcome::DomesticBypass {
            ttl_secs,
            ttl_offsets,
            qname_end,
        } => {
            reset_domestic_timeouts(&state);
            let now = Instant::now();
            let cache_ttl = Duration::from_secs(u64::from(ttl_secs))
                .clamp(MIN_DOMESTIC_CACHE_TTL, MAX_DOMESTIC_CACHE_TTL);
            insert_cache(
                &state,
                qname_lower,
                CachedEntry::Domestic {
                    wire: response_wire.clone(),
                    qname_end,
                    ttl_offsets,
                    cached_at: now,
                    expires_at: now + cache_ttl,
                },
                now,
            );
            if let Some(reply) = response_packet(&packet, &response_wire, mtu) {
                let _ = reply_tx.send(reply).await;
            } else {
                let _ = forward_tx.send(packet).await;
            }
        }
        ValidationOutcome::ForwardToExit => {
            reset_domestic_timeouts(&state);
            let now = Instant::now();
            insert_cache(
                &state,
                qname_lower,
                CachedEntry::ForwardToExit {
                    expires_at: now + FOREIGN_NEGATIVE_CACHE_TTL,
                },
                now,
            );
            let _ = forward_tx.send(packet).await;
        }
        ValidationOutcome::TransientFailure => {
            let _ = forward_tx.send(packet).await;
        }
    }
}

fn record_domestic_timeout(state: &ExitDnsState) {
    let failures = state.consecutive_timeouts.fetch_add(1, Ordering::Relaxed) + 1;
    if failures >= DOMESTIC_CONSECUTIVE_FAILURES_FOR_COOLDOWN
        && let Ok(mut cooldown) = state.cooldown_until.lock()
    {
        *cooldown = Some(Instant::now() + DOMESTIC_CIRCUIT_COOLDOWN);
    }
}

fn reset_domestic_timeouts(state: &ExitDnsState) {
    state.consecutive_timeouts.store(0, Ordering::Relaxed);
    if let Ok(mut cooldown) = state.cooldown_until.lock() {
        *cooldown = None;
    }
}

fn insert_cache(state: &ExitDnsState, key: String, entry: CachedEntry, now: Instant) {
    let Ok(mut cache) = state.cache.lock() else {
        return;
    };
    if cache.len() >= MAX_CACHE_ENTRIES && !cache.contains_key(&key) {
        cache.retain(|_, existing| match existing {
            CachedEntry::Domestic { expires_at, .. }
            | CachedEntry::ForwardToExit { expires_at } => now < *expires_at,
        });
        if cache.len() >= MAX_CACHE_ENTRIES
            && let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, existing)| match existing {
                    CachedEntry::Domestic { expires_at, .. }
                    | CachedEntry::ForwardToExit { expires_at } => *expires_at,
                })
                .map(|(oldest_key, _)| oldest_key.clone())
        {
            cache.remove(&oldest_key);
        }
    }
    cache.insert(key, entry);
}

async fn exchange_domestic_udp(upstreams: &[SocketAddr], query_dns: &[u8]) -> Option<Vec<u8>> {
    let first = *upstreams.first()?;
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    if socket.send_to(query_dns, first).await.is_err() {
        if let Some(&second) = upstreams.get(1) {
            socket.send_to(query_dns, second).await.ok()?;
        } else {
            return None;
        }
    }

    let deadline = tokio::time::Instant::now() + DOMESTIC_UDP_TIMEOUT;
    let mut hedge_sent = upstreams.len() < 2;
    let mut hedge_at = tokio::time::Instant::now() + DOMESTIC_HEDGE_DELAY;
    let mut buf = [0u8; MAX_DNS_MESSAGE];

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        let step_deadline = if !hedge_sent && hedge_at < deadline {
            hedge_at
        } else {
            deadline
        };
        match tokio::time::timeout_at(step_deadline, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, peer))) => {
                if !upstreams.contains(&peer) || len < 12 {
                    continue;
                }
                if buf[0] == query_dns[0] && buf[1] == query_dns[1] && (buf[2] & 0x80) != 0 {
                    return Some(buf[..len].to_vec());
                }
            }
            Ok(Err(_)) => return None,
            Err(_) => {
                if !hedge_sent {
                    hedge_sent = true;
                    hedge_at = deadline;
                    if let Some(&second) = upstreams.get(1) {
                        let _ = socket.send_to(query_dns, second).await;
                    }
                    continue;
                }
                return None;
            }
        }
    }
}

/// Accepts a domestic answer only when it is a clean reply and every `A` record is an address the
/// bypass policy sends direct; anything else has to be resolved through the exit.
pub fn validate_domestic_a_response(
    query: &[u8],
    response: &[u8],
    policy: &ExitBypassPolicy,
) -> ValidationOutcome {
    if query.len() < 12 || response.len() < 12 || response.len() > MAX_DNS_MESSAGE {
        return ValidationOutcome::TransientFailure;
    }
    if response[0] != query[0] || response[1] != query[1] {
        return ValidationOutcome::TransientFailure;
    }
    let flags = u16::from_be_bytes([response[2], response[3]]);
    let qr = (flags & 0x8000) != 0;
    let tc = (flags & 0x0200) != 0;
    let rcode = flags & 0x000f;
    if !qr || tc {
        return ValidationOutcome::TransientFailure;
    }
    if rcode == 2 {
        return ValidationOutcome::TransientFailure;
    }
    if rcode != 0 {
        return ValidationOutcome::ForwardToExit;
    }

    let qdcount = u16::from_be_bytes([response[4], response[5]]) as usize;
    let ancount = u16::from_be_bytes([response[6], response[7]]) as usize;
    if qdcount != 1 {
        return ValidationOutcome::TransientFailure;
    }
    if ancount == 0 {
        return ValidationOutcome::ForwardToExit;
    }

    let Some(query_qname_end) = skip_name(query, 12) else {
        return ValidationOutcome::TransientFailure;
    };
    let Some(resp_qname_end) = skip_name(response, 12) else {
        return ValidationOutcome::TransientFailure;
    };
    if resp_qname_end != query_qname_end || resp_qname_end + 4 > response.len() {
        return ValidationOutcome::TransientFailure;
    }
    let mut at = resp_qname_end + 4;

    let mut a_count = 0usize;
    let mut min_ttl = u32::MAX;
    let mut ttl_offsets = Vec::with_capacity(ancount);

    for _ in 0..ancount {
        let Some(next) = skip_name(response, at) else {
            return ValidationOutcome::TransientFailure;
        };
        if next + 10 > response.len() {
            return ValidationOutcome::TransientFailure;
        }
        let rtype = u16::from_be_bytes([response[next], response[next + 1]]);
        let rclass = u16::from_be_bytes([response[next + 2], response[next + 3]]);
        let ttl_offset = next + 4;
        let ttl = u32::from_be_bytes([
            response[ttl_offset],
            response[ttl_offset + 1],
            response[ttl_offset + 2],
            response[ttl_offset + 3],
        ]);
        let rdlength = u16::from_be_bytes([response[next + 8], response[next + 9]]) as usize;
        let rdata_start = next + 10;
        let Some(rdata_end) = rdata_start.checked_add(rdlength) else {
            return ValidationOutcome::TransientFailure;
        };
        if rdata_end > response.len() {
            return ValidationOutcome::TransientFailure;
        }
        ttl_offsets.push(ttl_offset);
        if rclass == QCLASS_IN && rtype == QTYPE_A {
            if rdlength != 4 {
                return ValidationOutcome::TransientFailure;
            }
            let ip = Ipv4Addr::new(
                response[rdata_start],
                response[rdata_start + 1],
                response[rdata_start + 2],
                response[rdata_start + 3],
            );
            if !policy.accepts_domestic_dns_ipv4(ip) {
                return ValidationOutcome::ForwardToExit;
            }
            a_count += 1;
            min_ttl = min_ttl.min(ttl);
        }
        at = rdata_end;
    }

    if a_count == 0 {
        return ValidationOutcome::ForwardToExit;
    }
    ValidationOutcome::DomesticBypass {
        ttl_secs: min_ttl,
        ttl_offsets,
        qname_end: resp_qname_end,
    }
}

fn build_cached_reply(
    query: &Query<'_>,
    query_qname_end: usize,
    cached_wire: &[u8],
    cached_qname_end: usize,
    ttl_offsets: &[usize],
    elapsed_secs: u32,
    mtu: u16,
) -> Option<Vec<u8>> {
    if query_qname_end != cached_qname_end
        || cached_wire.len() < cached_qname_end + 4
        || query.dns.len() < query_qname_end + 4
    {
        return None;
    }
    let mut message = cached_wire.to_vec();
    message[0] = query.dns[0];
    message[1] = query.dns[1];
    message[2] = (message[2] & !0x01) | (query.dns[2] & 0x01);
    message[12..query_qname_end].copy_from_slice(&query.dns[12..query_qname_end]);
    for &offset in ttl_offsets {
        if offset + 4 <= message.len() {
            let orig = u32::from_be_bytes([
                message[offset],
                message[offset + 1],
                message[offset + 2],
                message[offset + 3],
            ]);
            let remaining = orig.saturating_sub(elapsed_secs).max(1);
            message[offset..offset + 4].copy_from_slice(&remaining.to_be_bytes());
        }
    }
    reply_packet(query, &message, mtu)
}

fn aaaa_reply(packet: &[u8], mtu: u16) -> Option<Vec<u8>> {
    let query = parse_query(packet)?;
    let question = parse_single_question(query.dns)?;
    if question.qtype != QTYPE_AAAA {
        return None;
    }
    if query.dns.len() < 12 || query.dns[6..10] != [0, 0, 0, 0] {
        return None;
    }
    let mut message = query.dns.to_vec();
    let flags = u16::from_be_bytes([message[2], message[3]]);
    let response = 0x8000 | (flags & 0x0100) | 0x0080;
    message[2..4].copy_from_slice(&response.to_be_bytes());
    reply_packet(&query, &message, mtu)
}

fn response_packet(request: &[u8], message: &[u8], mtu: u16) -> Option<Vec<u8>> {
    let query = parse_query(request)?;
    if message.len() < 12
        || message[0] != query.dns[0]
        || message[1] != query.dns[1]
        || message[2] & 0x80 == 0
    {
        return None;
    }
    reply_packet(&query, message, mtu)
}

fn reply_packet(query: &Query<'_>, message: &[u8], mtu: u16) -> Option<Vec<u8>> {
    if message.len() > payload_limit(query.dns, mtu) {
        return None;
    }
    build_udp_reply(query.destination, query.source, query.source_port, message)
}

fn parse_query(packet: &[u8]) -> Option<Query<'_>> {
    if packet.len() < 20 || packet[0] >> 4 != 4 || packet[0] & 0x0f != 5 {
        return None;
    }
    let total = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if total < 28 || packet.len() < total || packet[9] != 17 {
        return None;
    }
    if u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff != 0 {
        return None;
    }
    let destination = [packet[16], packet[17], packet[18], packet[19]];
    if !EXIT_RESOLVERS.contains(&destination) {
        return None;
    }
    let udp = &packet[20..total];
    let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if u16::from_be_bytes([udp[2], udp[3]]) != DNS_PORT || udp_len < 20 || 20 + udp_len > total {
        return None;
    }
    let dns = &udp[8..udp_len];
    if dns.len() < 12 || dns.len() > MAX_DNS_MESSAGE {
        return None;
    }
    let flags = u16::from_be_bytes([dns[2], dns[3]]);
    if flags & 0x8000 != 0 || flags & 0x7800 != 0 {
        return None;
    }
    Some(Query {
        source: [packet[12], packet[13], packet[14], packet[15]],
        destination,
        source_port: u16::from_be_bytes([udp[0], udp[1]]),
        dns,
    })
}

/// Parses a query that carries exactly one question; the name is lower-cased without its final dot.
pub fn parse_single_question(message: &[u8]) -> Option<ParsedQuestion> {
    if message.len() < 12 || u16::from_be_bytes([message[4], message[5]]) != 1 {
        return None;
    }
    let mut at = 12;
    let mut qname = String::with_capacity(64);
    let mut hops = 0;
    loop {
        if at >= message.len() || hops > 128 {
            return None;
        }
        let len = message[at];
        if len == 0 {
            at += 1;
            break;
        }
        if len & 0xc0 != 0 {
            return None;
        }
        let label_end = at.checked_add(1 + len as usize)?;
        if label_end > message.len() {
            return None;
        }
        let label = std::str::from_utf8(&message[at + 1..label_end]).ok()?;
        if !qname.is_empty() {
            qname.push('.');
        }
        qname.extend(label.chars().map(|ch| ch.to_ascii_lowercase()));
        at = label_end;
        hops += 1;
    }
    if at + 4 > message.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([message[at], message[at + 1]]);
    let qclass = u16::from_be_bytes([message[at + 2], message[at + 3]]);
    Some(ParsedQuestion {
        qname_lower: qname,
        qname_end: at,
        qtype,
        qclass,
    })
}

fn payload_limit(query: &[u8], mtu: u16) -> usize {
    let by_mtu = (mtu as usize).saturating_sub(28);
    if by_mtu < 12 {
        return 0;
    }
    let advertised = edns_payload(query).unwrap_or(512).max(query.len());
    by_mtu.min(advertised.max(512)).min(MAX_DNS_MESSAGE)
}

fn edns_payload(message: &[u8]) -> Option<usize> {
    if message.len() < 12 {
        return None;
    }
    let questions = u16::from_be_bytes([message[4], message[5]]) as usize;
    let answers = u16::from_be_bytes([message[6], message[7]]) as usize;
    let authority = u16::from_be_bytes([message[8], message[9]]) as usize;
    let additional = u16::from_be_bytes([message[10], message[11]]) as usize;
    if additional == 0 {
        return None;
    }
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(message, at)?.checked_add(4)?;
    }
    for _ in 0..(answers + authority) {
        at = skip_record(message, at)?;
    }
    for _ in 0..additional {
        at = skip_name(message, at)?;
        if at + 10 > message.len() {
            return None;
        }
        let kind = u16::from_be_bytes([message[at], message[at + 1]]);
        let class = u16::from_be_bytes([message[at + 2], message[at + 3]]);
        let length = u16::from_be_bytes([message[at + 8], message[at + 9]]) as usize;
        if kind == 41 {
            return Some(class as usize);
        }
        at = at.checked_add(10 + length)?;
    }
    None
}

fn skip_record(message: &[u8], at: usize) -> Option<usize> {
    let at = skip_name(message, at)?;
    if at + 10 > message.len() {
        return None;
    }
    let length = u16::from_be_bytes([message[at + 8], message[at + 9]]) as usize;
    at.checked_add(10 + length)
        .filter(|end| *end <= message.len())
}

fn skip_name(message: &[u8], mut at: usize) -> Option<usize> {
    let mut hops = 0;
    loop {
        if at >= message.len() || hops > 128 {
            return None;
        }
        let length = message[at];
        if length == 0 {
            return Some(at + 1);
        }
        if length & 0xc0 == 0xc0 {
            return (at + 2 <= message.len()).then_some(at + 2);
        }
        if length & 0xc0 != 0 {
            return None;
        }
        at = at.checked_add(1 + length as usize)?;
        hops += 1;
    }
}

fn build_udp_reply(
    source: [u8; 4],
    destination: [u8; 4],
    destination_port: u16,
    dns: &[u8],
) -> Option<Vec<u8>> {
    let udp_len = 8usize.checked_add(dns.len())?;
    let total = 20usize.checked_add(udp_len)?;
    if total > u16::MAX as usize {
        return None;
    }
    let mut packet = vec![0u8; total];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    packet[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&source);
    packet[16..20].copy_from_slice(&destination);
    let ip_sum = internet_checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&ip_sum.to_be_bytes());
    packet[20..22].copy_from_slice(&DNS_PORT.to_be_bytes());
    packet[22..24].copy_from_slice(&destination_port.to_be_bytes());
    packet[24..26].copy_from_slice(&(udp_len as u16).to_be_bytes());
    packet[28..].copy_from_slice(dns);
    let udp_sum = udp_checksum(&packet);
    packet[26..28].copy_from_slice(&udp_sum.to_be_bytes());
    Some(packet)
}

fn udp_checksum(packet: &[u8]) -> u16 {
    let udp_len = u16::from_be_bytes([packet[24], packet[25]]) as usize;
    let mut pseudo = Vec::with_capacity(12 + udp_len);
    pseudo.extend_from_slice(&packet[12..20]);
    pseudo.push(0);
    pseudo.push(17);
    pseudo.extend_from_slice(&(udp_len as u16).to_be_bytes());
    pseudo.extend_from_slice(&packet[20..20 + udp_len]);
    pseudo[18] = 0;
    pseudo[19] = 0;
    match internet_checksum(&pseudo) {
        0 => 0xffff,
        sum => sum,
    }
}

pub fn is_virtual_dns_ip(ip: Ipv4Addr) -> bool {
    ip == VIRTUAL_DNS_PRIMARY || ip == VIRTUAL_DNS_SECONDARY
}

fn virtual_to_upstream_dns(ip: Ipv4Addr) -> Option<Ipv4Addr> {
    if ip == VIRTUAL_DNS_PRIMARY {
        Some(UPSTREAM_DNS_PRIMARY)
    } else if ip == VIRTUAL_DNS_SECONDARY {
        Some(UPSTREAM_DNS_SECONDARY)
    } else {
        None
    }
}

/// Lightweight NAT table mapping virtual Split-DNS IPs (`100.100.100.53` / `.54`) to real
/// upstream resolvers (`1.1.1.1` / `8.8.8.8`) when forwarding overseas DNS packets through the
/// exit node, and translating replies back on ingress.
#[derive(Default)]
pub struct VirtualDnsNat {
    /// Key: `(ip_proto, client_port, upstream_ip)` -> `(virtual_ip, last_seen)`
    entries: Mutex<HashMap<(u8, u16, Ipv4Addr), (Ipv4Addr, Instant)>>,
}

impl VirtualDnsNat {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.entries.lock() {
            map.clear();
        }
    }

    /// Rewrites outbound UDP/53 or TCP/53 packets addressed to `100.100.100.53`/`.54`
    /// into `1.1.1.1` / `8.8.8.8` with updated IPv4 + L4 checksums.
    /// Returns `true` if the packet was translated (and should now be routed to the exit node).
    pub fn translate_egress(&self, pkt: &mut [u8]) -> bool {
        let Some((ihl, proto, src_port, dst_port, dst_ip)) = parse_l3_l4_ports(pkt) else {
            return false;
        };
        if (proto != 17 && proto != 6) || dst_port != DNS_PORT {
            return false;
        }
        let Some(upstream_ip) = virtual_to_upstream_dns(dst_ip) else {
            return false;
        };
        rewrite_ipv4_addr(pkt, ihl, proto, false, dst_ip, upstream_ip);

        if let Ok(mut map) = self.entries.lock() {
            let now = Instant::now();
            if map.len() >= VIRTUAL_DNS_NAT_MAX {
                map.retain(|_, &mut (_, ts)| now.saturating_duration_since(ts) < VIRTUAL_DNS_NAT_TTL);
            }
            map.insert((proto, src_port, upstream_ip), (dst_ip, now));
        }
        true
    }

    /// Translates inbound UDP/53 or TCP/53 replies from `1.1.1.1` / `8.8.8.8` back to the
    /// virtual DNS IP (`100.100.100.53` / `.54`) expected by the local OS stub resolver.
    pub fn translate_ingress(&self, pkt: &mut [u8]) -> bool {
        let Some((ihl, proto, src_port, dst_port, _)) = parse_l3_l4_ports(pkt) else {
            return false;
        };
        if (proto != 17 && proto != 6) || src_port != DNS_PORT {
            return false;
        }
        let src_ip = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
        if src_ip != UPSTREAM_DNS_PRIMARY && src_ip != UPSTREAM_DNS_SECONDARY {
            return false;
        }
        let virtual_ip = {
            let Ok(mut map) = self.entries.lock() else {
                return false;
            };
            let now = Instant::now();
            match map.get_mut(&(proto, dst_port, src_ip)) {
                Some((vip, ts)) if now.saturating_duration_since(*ts) < VIRTUAL_DNS_NAT_TTL => {
                    *ts = now;
                    *vip
                }
                _ => return false,
            }
        };
        rewrite_ipv4_addr(pkt, ihl, proto, true, src_ip, virtual_ip);
        true
    }
}

/// Synthesizes an immediate TCP RST+ACK reply for non-53 TCP packets (such as Android
/// opportunistic Private DNS / DoT probes on TCP/853) sent to our virtual DNS IPs so the OS
/// falls back to plain UDP/53 Split DNS in <1ms without waiting for a TCP timeout.
pub fn build_virtual_dns_tcp_rst(pkt: &[u8]) -> Option<Vec<u8>> {
    let (ihl, proto, src_port, dst_port, dst_ip) = parse_l3_l4_ports(pkt)?;
    if proto != 6 || dst_port == DNS_PORT || !is_virtual_dns_ip(dst_ip) {
        return None;
    }
    if pkt.len() < ihl + 20 {
        return None;
    }
    let tcp_flags = pkt[ihl + 13];
    // Never send RST in response to an incoming RST.
    if (tcp_flags & 0x04) != 0 {
        return None;
    }
    let req_seq = u32::from_be_bytes([pkt[ihl + 4], pkt[ihl + 5], pkt[ihl + 6], pkt[ihl + 7]]);
    let req_ack = u32::from_be_bytes([pkt[ihl + 8], pkt[ihl + 9], pkt[ihl + 10], pkt[ihl + 11]]);
    let has_ack = (tcp_flags & 0x10) != 0;

    let mut reply = vec![0u8; 40];
    reply[0] = 0x45;
    reply[2..4].copy_from_slice(&40u16.to_be_bytes());
    reply[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
    reply[8] = 64;
    reply[9] = 6; // TCP
    reply[12..16].copy_from_slice(&pkt[16..20]); // src = virtual DNS IP
    reply[16..20].copy_from_slice(&pkt[12..16]); // dst = local VIP
    let ip_sum = internet_checksum(&reply[..20]);
    reply[10..12].copy_from_slice(&ip_sum.to_be_bytes());

    reply[20..22].copy_from_slice(&dst_port.to_be_bytes());
    reply[22..24].copy_from_slice(&src_port.to_be_bytes());
    if has_ack {
        reply[24..28].copy_from_slice(&req_ack.to_be_bytes());
        reply[33] = 0x04; // RST
    } else {
        reply[28..32].copy_from_slice(&req_seq.wrapping_add(1).to_be_bytes());
        reply[33] = 0x14; // RST | ACK
    }
    reply[32] = 0x50; // data offset = 5 (20 bytes)
    let tcp_sum = l4_checksum(&reply, 20, 6);
    reply[36..38].copy_from_slice(&tcp_sum.to_be_bytes());
    Some(reply)
}

fn parse_l3_l4_ports(pkt: &[u8]) -> Option<(usize, u8, u16, u16, Ipv4Addr)> {
    if pkt.len() < 20 || (pkt[0] >> 4) != 4 {
        return None;
    }
    let ihl = ((pkt[0] & 0x0f) as usize) * 4;
    if ihl < 20 || pkt.len() < ihl + 8 {
        return None;
    }
    let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total < ihl + 8 || total > pkt.len() {
        return None;
    }
    let proto = pkt[9];
    let src_port = u16::from_be_bytes([pkt[ihl], pkt[ihl + 1]]);
    let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
    let dst_ip = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);
    Some((ihl, proto, src_port, dst_port, dst_ip))
}

fn rewrite_ipv4_addr(
    pkt: &mut [u8],
    ihl: usize,
    proto: u8,
    is_src: bool,
    old_ip: Ipv4Addr,
    new_ip: Ipv4Addr,
) {
    let offset = if is_src { 12 } else { 16 };
    pkt[offset..offset + 4].copy_from_slice(&new_ip.octets());
    pkt[10] = 0;
    pkt[11] = 0;
    let ip_sum = internet_checksum(&pkt[..ihl]);
    pkt[10..12].copy_from_slice(&ip_sum.to_be_bytes());

    let csum_off = match proto {
        17 => ihl + 6,
        6 => ihl + 16,
        _ => return,
    };
    if csum_off + 2 > pkt.len() {
        return;
    }
    let old_csum = u16::from_be_bytes([pkt[csum_off], pkt[csum_off + 1]]);
    if proto == 17 && old_csum == 0 {
        return;
    }
    let old_o = old_ip.octets();
    let new_o = new_ip.octets();
    let hi_old = u16::from_be_bytes([old_o[0], old_o[1]]);
    let lo_old = u16::from_be_bytes([old_o[2], old_o[3]]);
    let hi_new = u16::from_be_bytes([new_o[0], new_o[1]]);
    let lo_new = u16::from_be_bytes([new_o[2], new_o[3]]);
    let mut csum = rfc1624_update_u16(old_csum, hi_old, hi_new);
    csum = rfc1624_update_u16(csum, lo_old, lo_new);
    if proto == 17 && csum == 0 {
        csum = 0xffff;
    }
    pkt[csum_off..csum_off + 2].copy_from_slice(&csum.to_be_bytes());
}

fn rfc1624_update_u16(old_checksum: u16, old_val: u16, new_val: u16) -> u16 {
    let mut sum = (!old_checksum) as u32;
    sum += (!old_val) as u32;
    sum += new_val as u32;
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn l4_checksum(packet: &[u8], ihl: usize, proto: u8) -> u16 {
    let total = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    let l4_len = total.saturating_sub(ihl);
    let mut pseudo = Vec::with_capacity(12 + l4_len);
    pseudo.extend_from_slice(&packet[12..20]);
    pseudo.push(0);
    pseudo.push(proto);
    pseudo.extend_from_slice(&(l4_len as u16).to_be_bytes());
    pseudo.extend_from_slice(&packet[ihl..ihl + l4_len]);
    match internet_checksum(&pseudo) {
        0 if proto == 17 => 0xffff,
        sum => sum,
    }
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut index = 0;
    while index + 1 < data.len() {
        sum += u16::from_be_bytes([data[index], data[index + 1]]) as u32;
        index += 2;
    }
    if index < data.len() {
        sum += (data[index] as u32) << 8;
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_qname(domain: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in domain.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn build_dns_query_pkt(dst: [u8; 4], domain: &str, qtype: u16, txid: [u8; 2]) -> Vec<u8> {
        let mut dns = vec![
            txid[0], txid[1], 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        dns.extend_from_slice(&encode_qname(domain));
        dns.extend_from_slice(&qtype.to_be_bytes());
        dns.extend_from_slice(&QCLASS_IN.to_be_bytes());

        let total = 28 + dns.len();
        let mut pkt = vec![0u8; total];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 17;
        pkt[12..16].copy_from_slice(&[100, 64, 0, 5]);
        pkt[16..20].copy_from_slice(&dst);
        pkt[20..22].copy_from_slice(&53000u16.to_be_bytes());
        pkt[22..24].copy_from_slice(&53u16.to_be_bytes());
        pkt[24..26].copy_from_slice(&((8 + dns.len()) as u16).to_be_bytes());
        pkt[28..].copy_from_slice(&dns);
        pkt
    }

    fn build_a_response(query_dns: &[u8], ip: [u8; 4], ttl: u32) -> Vec<u8> {
        let qname_end = skip_name(query_dns, 12).unwrap();
        let mut resp = query_dns[..qname_end + 4].to_vec();
        resp[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
        resp[6..8].copy_from_slice(&1u16.to_be_bytes());
        resp[8..12].copy_from_slice(&[0, 0, 0, 0]);
        resp.extend_from_slice(&0xc00cu16.to_be_bytes());
        resp.extend_from_slice(&QTYPE_A.to_be_bytes());
        resp.extend_from_slice(&QCLASS_IN.to_be_bytes());
        resp.extend_from_slice(&ttl.to_be_bytes());
        resp.extend_from_slice(&4u16.to_be_bytes());
        resp.extend_from_slice(&ip);
        resp
    }

    #[tokio::test]
    async fn split_dns_answers_domestic_cn_suppresses_aaaa_and_forces_google_to_exit() {
        let mock_cn = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_cn.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                let Ok((n, peer)) = mock_cn.recv_from(&mut buf).await else {
                    break;
                };
                let q = parse_single_question(&buf[..n]).unwrap();
                // Return China IP for servicewechat.com, foreign IP for example.org.
                let ip = if q.qname_lower == "servicewechat.com" {
                    [183, 47, 108, 49]
                } else {
                    [93, 184, 216, 34]
                };
                let resp = build_a_response(&buf[..n], ip, 120);
                let _ = mock_cn.send_to(&resp, peer).await;
            }
        });

        let resolver = ExitDnsResolver::with_upstreams(vec![mock_addr], false);
        let policy = Arc::new(ExitBypassPolicy::default());
        let (reply_tx, mut reply_rx) = mpsc::channel(16);
        let (fwd_tx, mut fwd_rx) = mpsc::channel(16);

        // 1. AAAA suppression returns immediate NODATA reply with valid IPv4 header checksum.
        let aaaa = build_dns_query_pkt([1, 1, 1, 1], "servicewechat.com", QTYPE_AAAA, [0xaa, 0x01]);
        match resolver.intercept(aaaa, 1280, &policy, true, &reply_tx, &fwd_tx) {
            InterceptOutcome::ReplyNow(reply) => {
                assert_eq!(internet_checksum(&reply[..20]), 0);
                assert_eq!(&reply[12..16], &[1, 1, 1, 1]);
                assert_eq!(&reply[16..20], &[100, 64, 0, 5]);
                assert_eq!(reply[28], 0xaa);
                assert_eq!(reply[29], 0x01);
                assert_ne!(reply[30] & 0x80, 0); // QR=1
            }
            _ => panic!("expected immediate AAAA NODATA reply"),
        }

        // 2. Force-exit overseas domain (www.google.com) is NotClaimed immediately.
        let google = build_dns_query_pkt([1, 1, 1, 1], "www.google.com", QTYPE_A, [0xbb, 0x02]);
        assert!(matches!(
            resolver.intercept(google, 1280, &policy, true, &reply_tx, &fwd_tx),
            InterceptOutcome::NotClaimed(_)
        ));

        // 3. Mainland domain (servicewechat.com) resolves via domestic upstream and caches!
        let wx = build_dns_query_pkt([1, 1, 1, 1], "servicewechat.com", QTYPE_A, [0xcc, 0x03]);
        assert!(matches!(
            resolver.intercept(wx, 1280, &policy, true, &reply_tx, &fwd_tx),
            InterceptOutcome::HandledAsync
        ));
        let reply = tokio::time::timeout(Duration::from_secs(2), reply_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(internet_checksum(&reply[..20]), 0);
        assert_eq!(&reply[reply.len() - 4..], &[183, 47, 108, 49]);

        // Second lookup hits cache synchronously with patched TXID.
        let wx2 = build_dns_query_pkt([8, 8, 8, 8], "ServiceWeChat.COM", QTYPE_A, [0xcc, 0x04]);
        match resolver.intercept(wx2, 1280, &policy, true, &reply_tx, &fwd_tx) {
            InterceptOutcome::ReplyNow(cached) => {
                assert_eq!(cached[28], 0xcc);
                assert_eq!(cached[29], 0x04);
                assert_eq!(&cached[cached.len() - 4..], &[183, 47, 108, 49]);
            }
            _ => panic!("expected synchronous cached domestic reply"),
        }

        // 4. Foreign answer from domestic DNS is rejected and original packet forwarded to exit.
        let foreign = build_dns_query_pkt([1, 1, 1, 1], "example.org", QTYPE_A, [0xdd, 0x05]);
        assert!(matches!(
            resolver.intercept(foreign.clone(), 1280, &policy, true, &reply_tx, &fwd_tx),
            InterceptOutcome::HandledAsync
        ));
        let fwd = tokio::time::timeout(Duration::from_secs(2), fwd_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fwd, foreign);

        server_task.abort();
    }

    #[test]
    fn virtual_dns_nat_roundtrip_and_dot_tcp_rst() {
        let nat = VirtualDnsNat::new();
        let mut req = build_dns_query_pkt([100, 100, 100, 53], "www.google.com", QTYPE_A, [1, 2]);
        // Set valid initial UDP checksum so we verify incremental update preserves validity.
        let init_csum = l4_checksum(&req, 20, 17);
        req[26..28].copy_from_slice(&init_csum.to_be_bytes());

        assert!(nat.translate_egress(&mut req));
        assert_eq!(&req[16..20], &[1, 1, 1, 1]);
        assert_eq!(internet_checksum(&req[..20]), 0);
        // Recompute UDP checksum from scratch (zeroing field first) to verify incremental match.
        let mut check = req.clone();
        check[26] = 0;
        check[27] = 0;
        assert_eq!(
            u16::from_be_bytes([req[26], req[27]]),
            l4_checksum(&check, 20, 17)
        );

        // Simulate reply from 1.1.1.1:53 -> 100.64.0.5:53000.
        let mut resp = build_udp_reply([1, 1, 1, 1], [100, 64, 0, 5], 53000, &req[28..]).unwrap();
        assert!(nat.translate_ingress(&mut resp));
        assert_eq!(&resp[12..16], &[100, 100, 100, 53]);
        assert_eq!(internet_checksum(&resp[..20]), 0);

        // TCP SYN to 100.100.100.53:853 (Android opportunistic DoT probe) -> immediate TCP RST+ACK!
        let mut syn = vec![0u8; 40];
        syn[0] = 0x45;
        syn[2..4].copy_from_slice(&40u16.to_be_bytes());
        syn[8] = 64;
        syn[9] = 6;
        syn[12..16].copy_from_slice(&[100, 64, 0, 6]);
        syn[16..20].copy_from_slice(&[100, 100, 100, 53]);
        syn[20..22].copy_from_slice(&45678u16.to_be_bytes());
        syn[22..24].copy_from_slice(&853u16.to_be_bytes());
        syn[24..28].copy_from_slice(&1000u32.to_be_bytes());
        syn[32] = 0x50;
        syn[33] = 0x02; // SYN
        let rst = build_virtual_dns_tcp_rst(&syn).expect("DoT SYN must get instant TCP RST");
        assert_eq!(internet_checksum(&rst[..20]), 0);
        assert_eq!(&rst[12..16], &[100, 100, 100, 53]);
        assert_eq!(&rst[16..20], &[100, 64, 0, 6]);
        assert_eq!(u16::from_be_bytes([rst[20], rst[21]]), 853);
        assert_eq!(u16::from_be_bytes([rst[22], rst[23]]), 45678);
        assert_eq!(rst[33], 0x14); // RST | ACK
        assert_eq!(u32::from_be_bytes([rst[28], rst[29], rst[30], rst[31]]), 1001);
    }
}
