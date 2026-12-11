//! Unified Exit Network manager for Astmora Link:
//! - Persisted `ExitNetworkConfig` (`<state_dir>/exit_network.json`)
//! - Exit-node capability advertisement (`advertise_exit`) with instant control-plane notification
//! - Automatic exit selection & failover when the active exit node goes offline
//! - Dual-mode execution:
//!   1. TUN-less Proxy Exit (`SOCKS5` + `HTTP CONNECT` / HTTP proxy on `:10808`, zero-admin)
//!   2. L3 TUN Global Exit (`TunRouter` + `OsExitManager` split routes, `geoip:cn` bypass, Linux NAT
//!      + anti-loop policy routing, Windows Wintun exit routes)

use crate::latency::{LatencyProber, LatencyState};
use crate::local_dns::LocalDnsServer;
use crate::proxy::{ProxyDirectory, ProxyExitConfig};
use astmora_control_proto::AssetSummary;
use astmora_identity::NodeId;
use astmora_tun::{
    ExitBypassPolicy, Ipv4Cidr, MAX_EXIT_EXCLUDE_ROUTES, OsExitManager, OsExitState, TunRouter,
    UserspaceExitPolicy, detect_local_physical_subnets, filter_non_conflicting_subnets,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tracing::{info, warn};

/// How long an exit node must stay usable in the control plane's catalog before traffic is
/// routed through it. An exit node that keeps failing its reconnect shows up online for a moment
/// on every retry, and switching routes for those few hundred milliseconds reinstalls the whole
/// table each time.
pub const EXIT_ACTIVATE_HOLD: Duration = Duration::from_millis(2500);

/// How long the current exit node keeps carrying traffic after the catalog stops listing it.
/// Mainland traffic bypasses the exit anyway, so holding the routes costs nothing and spares a
/// full reinstall when the node comes back within seconds.
pub const EXIT_REMOVE_GRACE: Duration = Duration::from_secs(10);

/// Operating mode for outbound internet exit routing on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitMode {
    /// Disabled: only mesh peers (`100.64.x.x`) and configured port forwards use Link.
    #[default]
    Off,
    /// TUN-less userspace proxy (`SOCKS5` + `HTTP CONNECT` on local loopback port, zero admin).
    Proxy,
    /// System-wide L3 TUN global exit (`0.0.0.0/1` + `128.0.0.0/1` with underlay & bypass routes).
    Tun,
    /// Both userspace proxy AND system-wide L3 TUN exit enabled simultaneously.
    Both,
}

impl ExitMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Some(Self::Off),
            "proxy" | "socks5" | "proxy_only" => Some(Self::Proxy),
            "tun" | "global" | "tun_only" | "tun_global" => Some(Self::Tun),
            "both" | "all" => Some(Self::Both),
            _ => None,
        }
    }

    pub fn uses_proxy(self) -> bool {
        matches!(self, Self::Proxy | Self::Both)
    }

    pub fn uses_tun(self) -> bool {
        matches!(self, Self::Tun | Self::Both)
    }
}

/// Persisted exit-network & SD-WAN subnet-router preferences stored in `<state_dir>/exit_network.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitNetworkConfig {
    /// Whether THIS node advertises itself as an exit node for authorized peers.
    #[serde(default)]
    pub advertise_exit: bool,
    /// Local LAN IPv4 subnets advertised by THIS node as an SD-WAN Subnet Router (e.g. `["192.168.31.0/24"]`).
    #[serde(default)]
    pub advertise_routes: Vec<String>,
    /// Whether THIS node automatically accepts non-conflicting remote advertised LAN subnets.
    #[serde(default = "default_true")]
    pub accept_routes: bool,
    /// Client outbound exit mode (`off` | `proxy` | `tun` | `both`).
    #[serde(default)]
    pub mode: ExitMode,
    /// Preferred primary exit node ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_node_id: Option<NodeId>,
    /// Optional ordered failover list of candidate exit node IDs.
    #[serde(default)]
    pub exit_nodes: Vec<NodeId>,
    /// Automatically fail over to another online advertised exit node if the selected one drops.
    #[serde(default = "default_true")]
    pub auto_select_exit: bool,
    /// Bypass LAN / private / reserved ranges (`geoip:private`, `192.168.0.0/16`, `10.0.0.0/8`, ...).
    #[serde(default = "default_true")]
    pub bypass_lan: bool,
    /// Bypass mainland China IPv4 ranges (`geoip:cn`) directly via local ISP.
    #[serde(default = "default_true")]
    pub bypass_china_ips: bool,
    /// Custom direct-bypass lines: bare IPv4 CIDRs, Clash `IP-CIDR,x,DIRECT`, V2Ray `ip:x`,
    /// or domain suffixes (`.cn`, `DOMAIN-SUFFIX,qq.com`, `domain:example.com` for proxy mode).
    #[serde(default)]
    pub exclude_routes: Vec<String>,
    /// Android per-app VPN bypass package names (e.g. `com.tencent.mm`), installed via
    /// `VpnService.Builder.addDisallowedApplication()`.
    #[serde(default)]
    pub exclude_apps: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for ExitNetworkConfig {
    fn default() -> Self {
        Self {
            advertise_exit: false,
            advertise_routes: Vec::new(),
            accept_routes: true,
            mode: ExitMode::Off,
            exit_node_id: None,
            exit_nodes: Vec::new(),
            auto_select_exit: true,
            bypass_lan: true,
            bypass_china_ips: true,
            exclude_routes: Vec::new(),
            exclude_apps: Vec::new(),
        }
    }
}

/// Partial update payload accepted by `POST /api/local/exit`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExitNetworkUpdate {
    #[serde(default)]
    pub advertise_exit: Option<bool>,
    #[serde(default)]
    pub advertise_routes: Option<Vec<String>>,
    #[serde(default)]
    pub accept_routes: Option<bool>,
    #[serde(default)]
    pub mode: Option<ExitMode>,
    /// `Some(None)` clears the selected exit node; `Some(Some(id))` sets it; `None` leaves unchanged.
    #[serde(default, deserialize_with = "deserialize_double_option_node_id")]
    pub exit_node_id: Option<Option<NodeId>>,
    #[serde(default)]
    pub exit_nodes: Option<Vec<NodeId>>,
    #[serde(default)]
    pub auto_select_exit: Option<bool>,
    #[serde(default)]
    pub bypass_lan: Option<bool>,
    #[serde(default)]
    pub bypass_china_ips: Option<bool>,
    #[serde(default)]
    pub exclude_routes: Option<Vec<String>>,
    #[serde(default)]
    pub exclude_apps: Option<Vec<String>>,
}

/// Maximum number of local LAN subnets a single node may advertise.
pub const MAX_ADVERTISE_SUBNET_ROUTES: usize = 32;

/// Validates and canonicalizes IPv4 subnet CIDRs advertised by an SD-WAN Subnet Router.
/// Rejects overly broad prefixes (`< /8`), unspecified (`0.0.0.0/8`), loopback (`127.0.0.0/8`),
/// link-local (`169.254.0.0/16`), MoraLink overlay mesh (`100.64.0.0/10`), and multicast/reserved (`>= 224`).
pub fn parse_advertise_routes(raw: &[String]) -> Result<Vec<Ipv4Cidr>, String> {
    let mut out: Vec<Ipv4Cidr> = Vec::new();
    for item in raw {
        for part in item.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let with_pfx = if trimmed.contains('/') {
                trimmed.to_string()
            } else {
                format!("{trimmed}/32")
            };
            let cidr: Ipv4Cidr = with_pfx
                .parse()
                .map_err(|_| format!("无效的宣告网段（需 IPv4 CIDR，如 192.168.31.0/24）：{trimmed}"))?;
            if cidr.prefix_len < 8 {
                return Err(format!("宣告网段前缀过宽（仅允许 /8 ~ /32）：{trimmed}"));
            }
            let [a, b, _, _] = cidr.network.octets();
            let (ov_net, ov_pfx) = astmora_p2p::link::overlay_cidr();
            let active_overlay =
                Ipv4Cidr::new(ov_net, ov_pfx).unwrap_or_else(|_| astmora_tun::default_overlay_cidr());
            if a == 0
                || a == 127
                || (a == 169 && b == 254)
                || (a == 100 && (64..=127).contains(&b))
                || a >= 224
                || astmora_tun::cidrs_overlap(cidr, active_overlay)
            {
                return Err(format!(
                    "不允许宣告保留网段或虚拟网段（127/8、169.254/16、100.64/10、{active_overlay}、组播）：{cidr}"
                ));
            }
            out.push(cidr);
        }
    }
    out.sort_unstable();
    out.dedup();
    if out.len() > MAX_ADVERTISE_SUBNET_ROUTES {
        return Err(format!(
            "单节点最多宣告 {MAX_ADVERTISE_SUBNET_ROUTES} 条子网路由"
        ));
    }
    Ok(out)
}

fn deserialize_double_option_node_id<'de, D>(
    deserializer: D,
) -> Result<Option<Option<NodeId>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(Some(None)),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Some(None))
            } else {
                let id = trimmed
                    .parse::<NodeId>()
                    .map_err(serde::de::Error::custom)?;
                Ok(Some(Some(id)))
            }
        }
        other => Err(serde::de::Error::custom(format!(
            "invalid exit_node_id value: {other}"
        ))),
    }
}

/// Parsed IPv4 CIDR bypass policy + proxy domain-suffix bypass list.
#[derive(Debug, Clone, Default)]
pub struct ParsedBypassRules {
    pub ip_policy: ExitBypassPolicy,
    pub exclude_domains: Vec<String>,
    pub normalized_lines: Vec<String>,
}

/// Parses mixed IPv4 CIDR + domain bypass lines (bare, Clash, V2Ray syntax).
pub fn parse_bypass_rules(
    bypass_lan: bool,
    bypass_china_ips: bool,
    lines: &[String],
) -> Result<ParsedBypassRules, String> {
    let mut cidrs: Vec<Ipv4Cidr> = Vec::new();
    let mut domains: Vec<String> = Vec::new();
    let mut normalized: Vec<String> = Vec::new();

    for (idx, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("//")
            || line.starts_with(';')
        {
            continue;
        }
        if line.len() > 256 {
            return Err(format!("第 {} 行过长", idx + 1));
        }
        let clean = line.trim_matches(|c| c == '"' || c == '\'');
        let lower = clean.to_ascii_lowercase();

        if lower == "geoip:cn"
            || lower.starts_with("geoip:cn,")
            || lower == "geoip,cn"
            || lower.starts_with("geoip,cn,")
        {
            return Err(format!(
                "第 {} 行：中国大陆 IP 请直接使用上方「绕行中国大陆 IP」开关",
                idx + 1
            ));
        }
        if lower.starts_with("geoip:private") || lower.starts_with("geoip,private") {
            return Err(format!(
                "第 {} 行：局域网地址请使用上方「绕行局域网」开关",
                idx + 1
            ));
        }
        if lower.starts_with("geosite:") || lower.starts_with("regexp:") {
            return Err(format!(
                "第 {} 行：暂不支持 geosite / regexp，请填写 IPv4 网段或域名后缀",
                idx + 1
            ));
        }

        // Domain rules (used by TUN-less Proxy Exit mode).
        if let Some(dom) = extract_domain_rule(&lower) {
            if !domains.contains(&dom) {
                domains.push(dom.clone());
                normalized.push(format!("domain:{dom}"));
            }
            continue;
        }

        // IPv4 CIDR rules (used by BOTH TUN Exit and Proxy Exit).
        let cidr_text = if let Some(rest) = lower.strip_prefix("ip-cidr,") {
            let mut parts = rest.split(',');
            let cidr = parts.next().unwrap_or("").trim();
            let outbound = parts.next().unwrap_or("direct").trim();
            if !outbound.is_empty() && outbound != "direct" && outbound != "直连" {
                return Err(format!(
                    "第 {} 行：排除规则仅接受 DIRECT 直连出站",
                    idx + 1
                ));
            }
            cidr.to_string()
        } else if let Some(rest) = lower.strip_prefix("ip:") {
            rest.trim().to_string()
        } else {
            lower.clone()
        };

        // Bare domain without prefix (contains letters and a dot, not an IPv4/CIDR).
        if !cidr_text.contains('/')
            && cidr_text.parse::<Ipv4Addr>().is_err()
            && is_plausible_domain_suffix(&cidr_text)
        {
            let dom = cidr_text.trim_start_matches('.').to_string();
            if !domains.contains(&dom) {
                domains.push(dom.clone());
                normalized.push(dom);
            }
            continue;
        }

        let with_pfx = if cidr_text.contains('/') {
            cidr_text
        } else {
            format!("{cidr_text}/32")
        };
        let cidr: Ipv4Cidr = with_pfx
            .parse()
            .map_err(|_| format!("第 {} 行无法识别为 IPv4 网段或域名：{line}", idx + 1))?;
        if cidr.prefix_len < 2 {
            return Err(format!(
                "第 {} 行：/0 和 /1 前缀由出口默认路由使用，不能写入排除列表",
                idx + 1
            ));
        }
        cidrs.push(cidr);
    }

    cidrs.sort_unstable();
    cidrs.dedup();
    if cidrs.len() > MAX_EXIT_EXCLUDE_ROUTES {
        return Err(format!(
            "自定义排除 IP 网段最多 {MAX_EXIT_EXCLUDE_ROUTES} 条"
        ));
    }
    for c in &cidrs {
        normalized.push(c.to_string());
    }
    normalized.sort();
    normalized.dedup();

    Ok(ParsedBypassRules {
        ip_policy: ExitBypassPolicy {
            bypass_lan,
            bypass_china_ips,
            exclude_routes: cidrs,
        },
        exclude_domains: domains,
        normalized_lines: normalized,
    })
}

fn extract_domain_rule(lower: &str) -> Option<String> {
    let raw = if let Some(rest) = lower.strip_prefix("domain-suffix,") {
        rest.split(',').next().unwrap_or("").trim()
    } else if let Some(rest) = lower.strip_prefix("domain,") {
        rest.split(',').next().unwrap_or("").trim()
    } else if let Some(rest) = lower.strip_prefix("domain:") {
        rest.trim()
    } else if let Some(rest) = lower.strip_prefix("domain-suffix:") {
        rest.trim()
    } else if let Some(rest) = lower.strip_prefix("*.") {
        rest.trim()
    } else if let Some(rest) = lower.strip_prefix('.') {
        rest.trim()
    } else {
        return None;
    };
    let cleaned = raw.trim_matches('.').trim();
    if is_plausible_domain_suffix(cleaned) {
        Some(cleaned.to_string())
    } else {
        None
    }
}

fn is_plausible_domain_suffix(s: &str) -> bool {
    let trimmed = s.trim_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let has_alpha = trimmed.chars().any(|c| c.is_ascii_alphabetic());
    let valid_chars = trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    has_alpha && valid_chars
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitNodeCandidateView {
    pub asset_id: String,
    pub node_id: NodeId,
    pub name: String,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
    pub online: bool,
    pub advertise_exit: bool,
    pub selected: bool,
    pub active: bool,
    /// Latency from this node once a link to the exit has been measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    /// `direct` or `relay`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_state: Option<LatencyState>,
}

/// Summary of an advertised remote LAN subnet discovered via the control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSubnetRouteView {
    pub cidr: String,
    pub node_id: NodeId,
    pub node_name: String,
    pub active: bool,
    pub skipped_local_conflict: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitNetworkStatus {
    pub ok: bool,
    pub config: ExitNetworkConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_exit_node_id: Option<NodeId>,
    /// Exit node the control plane selects but that has not proven stable enough to carry traffic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_exit_node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_exit_node_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_exit_virtual_ip: Option<String>,
    pub proxy_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_addr: Option<String>,
    pub tun_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tun_ifname: Option<String>,
    pub tun_exit_active: bool,
    pub nat_active: bool,
    /// True when L3 TUN exit/subnet forwarding is served by the cross-platform userspace TCP/UDP
    /// NAT stack (Windows, macOS, mobile, or Linux without kernel iptables NAT privileges).
    #[serde(default)]
    pub userspace_nat_active: bool,
    pub forward_policy_active: bool,
    pub bypass_route_count: usize,
    #[serde(default)]
    pub subnet_route_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_dev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_gw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Loopback address of this node's built-in split DNS resolver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_dns_addr: Option<String>,
    /// Whether the host's own DNS traffic is currently redirected into the built-in resolver.
    #[serde(default)]
    pub system_dns_active: bool,
    pub available_exit_nodes: Vec<ExitNodeCandidateView>,
    #[serde(default)]
    pub active_subnet_routes: Vec<ActiveSubnetRouteView>,
    /// Non-virtual IPv4 LAN subnets detected on this host's physical network interfaces
    /// (useful for one-click subnet router advertisement in the UI).
    #[serde(default)]
    pub local_physical_subnets: Vec<String>,
    /// True on mobile VPN platforms when active remote subnets differ from the CIDRs
    /// currently installed in the OS VpnService / VpnExtensionAbility tunnel.
    #[serde(default)]
    pub subnet_routes_sync_needed: bool,
}

/// Live coordinator owning exit-node config persistence, auto-failover, proxy exit binding,
/// `TunRouter` hot reconfiguration, SD-WAN subnet routing, and OS route/NAT reconciliation.
pub struct ExitNetworkManager {
    self_node_id: NodeId,
    server_url: String,
    extra_server_urls: RwLock<Vec<String>>,
    relay_addrs: RwLock<Vec<SocketAddr>>,
    config: RwLock<ExitNetworkConfig>,
    parsed_rules: RwLock<ParsedBypassRules>,
    store_path: RwLock<Option<PathBuf>>,
    proxy_dir: Arc<RwLock<ProxyDirectory>>,
    proxy_addr: RwLock<Option<SocketAddr>>,
    tun_router: Arc<RwLock<Option<Arc<TunRouter>>>>,
    tun_ifname: RwLock<Option<String>>,
    os_manager: Mutex<Option<OsExitManager>>,
    os_state: RwLock<OsExitState>,
    active_subnet_routes: RwLock<Vec<ActiveSubnetRouteView>>,
    accepted_subnet_cidrs: RwLock<Vec<Ipv4Cidr>>,
    local_physical_subnets: RwLock<Vec<Ipv4Cidr>>,
    local_physical_subnets_override: RwLock<Option<Vec<Ipv4Cidr>>>,
    catalog: Arc<RwLock<Vec<AssetSummary>>>,
    peer_underlay_ips: RwLock<HashMap<NodeId, Vec<Ipv4Addr>>>,
    local_dns: RwLock<Option<Arc<LocalDnsServer>>>,
    latency: RwLock<Option<Arc<LatencyProber>>>,
    /// Set while the exit in service is not what the catalog selects any more.
    exit_missing: Mutex<bool>,
    effective_exit: RwLock<Option<NodeId>>,
    wanted_exit: RwLock<Option<NodeId>>,
    /// `(activate hold, remove grace)`; the defaults are tightened by unit tests.
    damping: RwLock<(Duration, Duration)>,
    /// When each currently usable exit node was first seen usable without a gap.
    usable_since: Mutex<HashMap<NodeId, Instant>>,
    missing_since: Mutex<Option<Instant>>,
    settled_config: Mutex<Option<ExitNetworkConfig>>,
    this: Weak<Self>,
    last_error: RwLock<Option<String>>,
    allow_loopback_targets_test: std::sync::atomic::AtomicBool,
    userspace_exit_policy_tx: watch::Sender<UserspaceExitPolicy>,
    heartbeat_notify: Arc<Notify>,
}

impl ExitNetworkManager {
    pub fn new(
        self_node_id: NodeId,
        server_url: String,
        relay_addrs: Vec<SocketAddr>,
        proxy_dir: Arc<RwLock<ProxyDirectory>>,
        tun_router: Arc<RwLock<Option<Arc<TunRouter>>>>,
        catalog: Arc<RwLock<Vec<AssetSummary>>>,
        initial: Option<ExitNetworkConfig>,
    ) -> Arc<Self> {
        let cfg = initial.unwrap_or_default();
        let parsed = parse_bypass_rules(cfg.bypass_lan, cfg.bypass_china_ips, &cfg.exclude_routes)
            .unwrap_or_default();
        let (userspace_exit_policy_tx, _) = watch::channel(UserspaceExitPolicy::default());
        let mgr = Arc::new_cyclic(|this| Self {
            self_node_id,
            server_url,
            extra_server_urls: RwLock::new(Vec::new()),
            relay_addrs: RwLock::new(relay_addrs),
            config: RwLock::new(cfg.clone()),
            parsed_rules: RwLock::new(parsed),
            store_path: RwLock::new(None),
            proxy_dir,
            proxy_addr: RwLock::new(None),
            tun_router,
            tun_ifname: RwLock::new(None),
            os_manager: Mutex::new(None),
            os_state: RwLock::new(OsExitState::default()),
            active_subnet_routes: RwLock::new(Vec::new()),
            accepted_subnet_cidrs: RwLock::new(Vec::new()),
            local_physical_subnets: RwLock::new(Vec::new()),
            local_physical_subnets_override: RwLock::new(None),
            catalog,
            peer_underlay_ips: RwLock::new(HashMap::new()),
            local_dns: RwLock::new(None),
            latency: RwLock::new(None),
            exit_missing: Mutex::new(false),
            effective_exit: RwLock::new(None),
            wanted_exit: RwLock::new(None),
            damping: RwLock::new((EXIT_ACTIVATE_HOLD, EXIT_REMOVE_GRACE)),
            usable_since: Mutex::new(HashMap::new()),
            missing_since: Mutex::new(None),
            settled_config: Mutex::new(Some(cfg)),
            this: this.clone(),
            last_error: RwLock::new(None),
            allow_loopback_targets_test: std::sync::atomic::AtomicBool::new(false),
            userspace_exit_policy_tx,
            heartbeat_notify: Arc::new(Notify::new()),
        });
        mgr.reconcile();
        mgr
    }

    /// Test-only override of the exit switching hold and grace periods.
    pub fn set_exit_damping_for_test(&self, activate_hold: Duration, remove_grace: Duration) {
        *self.damping.write().unwrap() = (activate_hold, remove_grace);
    }

    /// Attaches this node's built-in split DNS resolver; it then follows the effective exit.
    pub fn set_local_dns(&self, dns: Option<Arc<LocalDnsServer>>) {
        *self.local_dns.write().unwrap() = dns;
        self.reconcile();
    }

    /// Attaches the latency prober whose readings are reported for each exit candidate.
    pub fn set_latency_prober(&self, prober: Arc<LatencyProber>) {
        *self.latency.write().unwrap() = Some(prober);
    }

    /// Test-only escape hatch allowing an exit server to connect to loopback targets in localhost E2E tests.
    pub fn set_allow_loopback_targets_for_test(&self, allow: bool) {
        self.allow_loopback_targets_test
            .store(allow, std::sync::atomic::Ordering::Release);
        self.reconcile();
    }

    pub fn allow_loopback_targets_for_test(&self) -> bool {
        self.allow_loopback_targets_test
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Subscribes to live exit/subnet server policy updates for TUN-less userspace Ch3 pumps.
    pub fn subscribe_userspace_exit_policy(&self) -> watch::Receiver<UserspaceExitPolicy> {
        self.userspace_exit_policy_tx.subscribe()
    }

    pub fn heartbeat_notify(&self) -> Arc<Notify> {
        self.heartbeat_notify.clone()
    }

    pub fn set_proxy_addr(&self, addr: Option<SocketAddr>) {
        *self.proxy_addr.write().unwrap() = addr;
        self.reconcile();
    }

    pub fn is_advertising_exit(&self) -> bool {
        self.config.read().unwrap().advertise_exit
    }

    pub fn advertised_routes(&self) -> Vec<String> {
        self.advertised_route_cidrs()
            .into_iter()
            .map(|c| c.to_string())
            .collect()
    }

    pub fn advertised_route_cidrs(&self) -> Vec<Ipv4Cidr> {
        let raw = self.config.read().unwrap().advertise_routes.clone();
        parse_advertise_routes(&raw).unwrap_or_default()
    }

    /// Returns `true` when `ip` falls within any LAN subnet currently advertised by THIS node.
    pub fn advertises_subnet_ip(&self, ip: Ipv4Addr) -> bool {
        self.advertised_route_cidrs()
            .iter()
            .any(|cidr| cidr.contains(ip))
    }

    /// Returns a snapshot of currently accepted remote SD-WAN subnets as `(network, prefix_len)`
    /// pairs so `PeerLinkEndpoint` can exclude them from in-band candidate refreshes too.
    pub fn accepted_subnet_cidrs(&self) -> Vec<(Ipv4Addr, u8)> {
        self.accepted_subnet_cidrs
            .read()
            .unwrap()
            .iter()
            .map(|c| (c.network, c.prefix_len))
            .collect()
    }

    /// Filters P2P direct candidates so we NEVER send underlay UDP hole-punch/data packets into:
    /// 1. MoraLink's own overlay virtual IP range (`100.64.0.0/10`) or APIPA (`169.254.0.0/16`), OR
    /// 2. Any remote SD-WAN subnet currently accepted by THIS node (e.g. `192.168.31.0/24 dev moralink0`),
    /// which would otherwise create recursive tunnel-in-tunnel encapsulation!
    pub fn filter_direct_candidates(&self, addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
        let accepted = self.accepted_subnet_cidrs.read().unwrap().clone();
        addrs
            .into_iter()
            .filter(|addr| {
                if astmora_p2p::link::is_overlay_virtual_addr(*addr) {
                    return false;
                }
                if let std::net::IpAddr::V4(v4) = addr.ip()
                    && accepted.iter().any(|cidr| cidr.contains(v4))
                {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Test-only override of detected local physical NIC subnets for deterministic LAN-conflict tests.
    pub fn set_local_physical_subnets_for_test(&self, subnets: Option<Vec<Ipv4Cidr>>) {
        *self.local_physical_subnets_override.write().unwrap() = subnets;
        self.reconcile();
    }

    pub fn current_config(&self) -> ExitNetworkConfig {
        self.config.read().unwrap().clone()
    }

    pub fn tun_ifname(&self) -> Option<String> {
        self.tun_ifname.read().unwrap().clone()
    }

    /// Loads persisted `<state_dir>/exit_network.json`, optionally overlaying CLI flags, and reconciles.
    pub fn attach_store_and_restore(
        &self,
        path: PathBuf,
        cli_override: Option<ExitNetworkUpdate>,
    ) {
        *self.store_path.write().unwrap() = Some(path.clone());
        let mut loaded = if let Ok(bytes) = std::fs::read(&path) {
            serde_json::from_slice::<ExitNetworkConfig>(&bytes).unwrap_or_default()
        } else {
            self.config.read().unwrap().clone()
        };
        if let Some(ov) = cli_override {
            let _ = apply_update_to_config(&mut loaded, ov, self.self_node_id);
        }
        if let Ok(parsed) = parse_bypass_rules(
            loaded.bypass_lan,
            loaded.bypass_china_ips,
            &loaded.exclude_routes,
        ) {
            *self.parsed_rules.write().unwrap() = parsed;
            *self.config.write().unwrap() = loaded;
        }
        self.save_store();
        self.reconcile();
        self.heartbeat_notify.notify_one();
    }

    /// Attaches an OS TUN interface name so `OsExitManager` can manage split routes & Linux NAT.
    pub fn attach_tun_interface(&self, if_name: Option<String>) {
        *self.tun_ifname.write().unwrap() = if_name.clone();
        {
            let mut guard = self.os_manager.lock().unwrap();
            if let Some(mut old) = guard.take() {
                old.clear_all();
            }
            if let Some(name) = if_name {
                *guard = Some(OsExitManager::new(name));
            }
        }
        self.reconcile();
    }

    /// Detaches TUN interface and cleanly removes any installed OS exit routes / NAT rules.
    pub fn detach_tun_interface(&self) {
        *self.tun_ifname.write().unwrap() = None;
        if let Some(mut mgr) = self.os_manager.lock().unwrap().take() {
            mgr.clear_all();
        }
        *self.os_state.write().unwrap() = OsExitState::default();
        self.reconcile();
    }

    /// Records a peer's discovered direct IPv4 underlay endpoints so global TUN exit always pins
    /// `/32` physical-gateway routes to public peer endpoints (preventing P2P UDP tunnel loops
    /// when this node is simultaneously using a global TUN exit node!).
    pub fn record_peer_underlay_endpoints(&self, peer_id: NodeId, addrs: &[SocketAddr]) {
        let mut v4s: Vec<Ipv4Addr> = addrs
            .iter()
            .filter_map(|sa| match sa {
                SocketAddr::V4(v4)
                    if !v4.ip().is_loopback()
                        && !v4.ip().is_unspecified()
                        && !astmora_p2p::link::is_overlay_virtual_addr(*sa) =>
                {
                    Some(*v4.ip())
                }
                _ => None,
            })
            .collect();
        v4s.sort_unstable();
        v4s.dedup();
        if v4s.is_empty() {
            return;
        }
        let has_public = v4s.iter().any(|ip| astmora_tun::is_routable_public_ipv4(*ip));
        let changed = {
            let mut map = self.peer_underlay_ips.write().unwrap();
            let prev = map.get(&peer_id).cloned().unwrap_or_default();
            if prev == v4s {
                false
            } else {
                map.insert(peer_id, v4s);
                true
            }
        };
        if changed
            && (has_public || *self.effective_exit.read().unwrap() == Some(peer_id))
            && self.config.read().unwrap().mode.uses_tun()
        {
            self.reconcile();
        }
    }

    /// Called whenever `AssetCatalogSnapshot` arrives from the control plane; triggers instant
    /// failover if the active exit node went offline or stopped advertising exit.
    pub fn on_catalog_updated(&self) {
        self.reconcile();
    }

    /// Validates, persists, and hot-applies an exit-network & SD-WAN subnet configuration update.
    pub fn update_config(&self, update: ExitNetworkUpdate) -> Result<ExitNetworkStatus, String> {
        let prev_adv = self.is_advertising_exit();
        let prev_routes = self.advertised_routes();
        let mut next = self.config.read().unwrap().clone();
        apply_update_to_config(&mut next, update, self.self_node_id)?;

        let parsed = parse_bypass_rules(next.bypass_lan, next.bypass_china_ips, &next.exclude_routes)?;

        *self.config.write().unwrap() = next;
        *self.parsed_rules.write().unwrap() = parsed;
        self.save_store();
        self.reconcile();

        let next_adv = self.is_advertising_exit();
        let next_routes = self.advertised_routes();
        if next_adv != prev_adv || next_routes != prev_routes {
            info!(
                advertise_exit = next_adv,
                advertise_routes = ?next_routes,
                "exit/subnet advertisement updated; notifying control plane immediately"
            );
            self.heartbeat_notify.notify_one();
        }

        Ok(self.status())
    }

    /// Reconciles effective exit selection, SD-WAN subnet routes, `ProxyDirectory`, `TunRouter`,
    /// and `OsExitManager`.
    pub fn reconcile(&self) {
        let cfg = self.config.read().unwrap().clone();
        let rules = self.parsed_rules.read().unwrap().clone();
        let catalog = self.catalog.read().unwrap().clone();
        let local_adv_cidrs = parse_advertise_routes(&cfg.advertise_routes).unwrap_or_default();

        // Discover remote advertised LAN subnets from online peers (deterministic ordering, LPM-deduped).
        let mut peer_candidates: Vec<(String, NodeId, Vec<Ipv4Cidr>)> = catalog
            .iter()
            .filter(|a| a.is_primary_node && a.online && !a.advertise_routes.is_empty())
            .filter_map(|a| {
                let nid = a.host_node_id?;
                if nid == self.self_node_id {
                    return None;
                }
                let cidrs = parse_advertise_routes(&a.advertise_routes).ok()?;
                if cidrs.is_empty() {
                    return None;
                }
                let display_name = if !a.alias.trim().is_empty() {
                    a.alias.clone()
                } else {
                    a.name.clone()
                };
                Some((display_name, nid, cidrs))
            })
            .collect();
        peer_candidates.sort_by(|a, b| {
            a.0.to_ascii_lowercase()
                .cmp(&b.0.to_ascii_lowercase())
                .then_with(|| a.1.cmp(&b.1))
        });

        let mut seen_cidrs: HashSet<Ipv4Cidr> = HashSet::new();
        let mut raw_remote_subnets: Vec<(Ipv4Cidr, NodeId, String)> = Vec::new();
        for (name, nid, cidrs) in peer_candidates {
            for cidr in cidrs {
                if seen_cidrs.insert(cidr) {
                    raw_remote_subnets.push((cidr, nid, name.clone()));
                }
            }
        }
        raw_remote_subnets.sort_by(|a, b| {
            b.0.prefix_len
                .cmp(&a.0.prefix_len)
                .then_with(|| a.0.network.cmp(&b.0.network))
                .then_with(|| a.1.cmp(&b.1))
        });

        let local_physical_subnets =
            if let Some(ov) = self.local_physical_subnets_override.read().unwrap().clone() {
                ov
            } else {
                let tun_name = self.tun_ifname.read().unwrap().clone().unwrap_or_default();
                detect_local_physical_subnets(&tun_name)
            };
        *self.local_physical_subnets.write().unwrap() = local_physical_subnets.clone();
        let candidate_cidrs: Vec<Ipv4Cidr> = raw_remote_subnets.iter().map(|(c, _, _)| *c).collect();
        let accepted_set: HashSet<Ipv4Cidr> = if cfg.accept_routes {
            filter_non_conflicting_subnets(&candidate_cidrs, &local_physical_subnets)
                .into_iter()
                .collect()
        } else {
            HashSet::new()
        };

        let mut active_subnet_pairs: Vec<(Ipv4Cidr, NodeId)> = Vec::new();
        let mut active_subnet_cidrs: Vec<Ipv4Cidr> = Vec::new();
        let mut subnet_views: Vec<ActiveSubnetRouteView> = Vec::with_capacity(raw_remote_subnets.len());
        for (cidr, nid, node_name) in raw_remote_subnets {
            let conflicts_local = !filter_non_conflicting_subnets(&[cidr], &local_physical_subnets)
                .contains(&cidr);
            let active = cfg.accept_routes && accepted_set.contains(&cidr);
            if active {
                active_subnet_pairs.push((cidr, nid));
                active_subnet_cidrs.push(cidr);
            }
            subnet_views.push(ActiveSubnetRouteView {
                cidr: cidr.to_string(),
                node_id: nid,
                node_name,
                active,
                skipped_local_conflict: cfg.accept_routes && conflicts_local,
            });
        }
        *self.accepted_subnet_cidrs.write().unwrap() = active_subnet_cidrs.clone();
        *self.active_subnet_routes.write().unwrap() = subnet_views;

        let denied_nodes: HashSet<NodeId> = self
            .latency
            .read()
            .unwrap()
            .as_ref()
            .map(|prober| prober.current())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.state == LatencyState::Denied)
            .map(|r| r.node_id)
            .collect();
        let (wanted_exit, selection_error) =
            resolve_effective_exit_with_denied(self.self_node_id, &cfg, &catalog, &denied_nodes);
        // A config edit is the user's own call and applies at once; only catalog-driven changes
        // wait for the node to prove itself.
        let config_changed = {
            let mut settled = self.settled_config.lock().unwrap();
            settled.replace(cfg.clone()) != Some(cfg.clone())
        };
        let current_denied = self
            .effective_exit
            .read()
            .unwrap()
            .is_some_and(|id| denied_nodes.contains(&id));
        let usable: Vec<NodeId> = usable_exit_nodes(self.self_node_id, &catalog)
            .into_iter()
            .filter(|id| !denied_nodes.contains(id))
            .collect();
        *self.wanted_exit.write().unwrap() = wanted_exit;
        let effective_exit =
            self.settle_exit(wanted_exit, &usable, config_changed || current_denied);
        let prev_effective = *self.effective_exit.read().unwrap();
        if prev_effective != effective_exit {
            info!(
                from = ?prev_effective,
                to = ?effective_exit,
                mode = ?cfg.mode,
                "active exit node changed"
            );
            *self.effective_exit.write().unwrap() = effective_exit;
        }

        // 1. Apply TUN-less Proxy Exit + SD-WAN subnet routes immediately.
        let proxy_exit_node = if cfg.mode.uses_proxy() {
            effective_exit
        } else {
            None
        };
        {
            let mut pdir = self.proxy_dir.write().unwrap();
            pdir.set_subnet_routes(active_subnet_pairs.clone());
            pdir.set_exit_config(ProxyExitConfig {
                exit_node_id: proxy_exit_node,
                ip_policy: rules.ip_policy.clone(),
                exclude_domains: rules.exclude_domains.clone(),
            });
        }

        // 2. Apply client-side L3 TunRouter settings BEFORE installing OS client split routes.
        let tun_exit_node = if cfg.mode.uses_tun() {
            effective_exit
        } else {
            None
        };
        let live_router = self.tun_router.read().unwrap().clone();
        let has_tun_router = if let Some(ref router) = live_router {
            router.set_subnet_routes(active_subnet_pairs);
            router.set_bypass_policy(rules.ip_policy.clone());
            router.set_exit_node(tun_exit_node);
            true
        } else {
            false
        };

        // 3. Apply OS routes + Linux exit/subnet-router NAT + anti-loop forward policy.
        let mut final_error = selection_error;
        if cfg.mode.uses_tun() && !has_tun_router {
            final_error = Some(
                "当前未挂载系统 TUN 网卡（请先在「设置 → 内网组网 TUN」开启虚拟网卡，或以管理员/root 权限 --tun 启动；若仅需应用出网可使用「仅本地代理」）"
                    .into(),
            );
        }

        let pinned_ips = self.collect_pinned_underlay_ips(tun_exit_node);
        let mut os_state = OsExitState::default();
        if let Some(ref mut os_mgr) = *self.os_manager.lock().unwrap() {
            os_state = os_mgr.reconcile_with_subnets(
                tun_exit_node.is_some() && has_tun_router,
                cfg.advertise_exit && has_tun_router,
                !local_adv_cidrs.is_empty() && has_tun_router,
                if has_tun_router {
                    &active_subnet_cidrs
                } else {
                    &[]
                },
                &rules.ip_policy,
                &pinned_ips,
            );
            if final_error.is_none() && os_state.last_error.is_some() {
                final_error = os_state.last_error.clone();
            }
        }
        // Apply server-side L3 TunRouter & TUN-less userspace NAT settings AFTER OS NAT reconciliation
        // so Linux hosts with active kernel iptables NAT stay on the kernel fast path, while Windows,
        // macOS, mobile, and unprivileged Linux hosts automatically serve L3 TUN clients in userspace!
        let allow_loopback = self.allow_loopback_targets_for_test();
        if let Some(ref router) = live_router {
            router.set_allow_loopback_exit_for_test(allow_loopback);
            router.set_kernel_nat_active(os_state.nat_active);
            router.set_advertise_routes(local_adv_cidrs.clone());
            router.set_advertise_exit(cfg.advertise_exit);
        }
        let next_userspace_policy = UserspaceExitPolicy {
            advertise_exit: cfg.advertise_exit,
            advertise_routes: local_adv_cidrs.clone(),
            client_exit_node: tun_exit_node,
            allow_loopback_exit_for_test: allow_loopback,
        };
        if *self.userspace_exit_policy_tx.borrow() != next_userspace_policy {
            // Use `send_replace` (not `send`) so the stored policy updates even when zero peers
            // are currently subscribed!
            self.userspace_exit_policy_tx
                .send_replace(next_userspace_policy);
        }
        if final_error.is_none()
            && cfg.mode.uses_proxy()
            && self.proxy_addr.read().unwrap().is_none()
        {
            final_error = Some(
                "当前未启动本地代理监听端口（请使用 --socks5 启动或在设置中启用本地代理）"
                    .into(),
            );
        }

        // 4. Reconcile the built-in split DNS resolver AFTER OS route reconciliation:
        //    only enable exit DNS takeover when L3 TUN exit is genuinely mounted and active,
        //    so Proxy-only mode or an unmounted/failed TUN never hijacks host DNS.
        if let Some(dns) = self.local_dns.read().unwrap().clone() {
            dns.set_policy(Arc::new(rules.ip_policy.clone()));
            let dns_exit = if cfg.mode.uses_tun() && has_tun_router && os_state.tun_exit_active {
                effective_exit
            } else {
                None
            };
            dns.set_exit_node(dns_exit);
            // The exit dropped out of the catalog and came back while the grace kept it in
            // service. To this node that is a restarted peer, and the old link to it is dead.
            let returned = {
                let mut missing = self.exit_missing.lock().unwrap();
                let now_missing = dns_exit.is_some() && wanted_exit != dns_exit;
                std::mem::replace(&mut *missing, now_missing) && !now_missing
            };
            if returned {
                dns.refresh_exit_link();
            }
        }

        *self.os_state.write().unwrap() = os_state;
        *self.last_error.write().unwrap() = final_error;
    }

    /// Decides which exit node carries traffic right now. A node only takes over after staying
    /// usable for the activate hold, so an exit that merely flickers online is never routed
    /// through; the outgoing node keeps the traffic for the remove grace before it is dropped.
    fn settle_exit(
        &self,
        wanted: Option<NodeId>,
        usable: &[NodeId],
        config_changed: bool,
    ) -> Option<NodeId> {
        let current = *self.effective_exit.read().unwrap();
        let (activate_hold, remove_grace) = *self.damping.read().unwrap();
        let now = Instant::now();
        // Usability history is kept across config edits, so a standby that has been online all
        // along can take over the moment it is selected.
        let ready_at = {
            let mut since = self.usable_since.lock().unwrap();
            since.retain(|id, _| usable.contains(id));
            for id in usable {
                since.entry(*id).or_insert(now);
            }
            wanted.and_then(|id| since.get(&id).map(|first_seen| *first_seen + activate_hold))
        };
        if config_changed {
            *self.missing_since.lock().unwrap() = None;
            return wanted;
        }
        if let Some(ready_at) = ready_at {
            if now >= ready_at {
                *self.missing_since.lock().unwrap() = None;
                return wanted;
            }
            self.schedule_reconcile(ready_at - now);
        }

        let Some(current_id) = current else {
            return None;
        };
        let since = match *self.missing_since.lock().unwrap() {
            Some(since) => since,
            None => {
                self.schedule_reconcile(remove_grace);
                now
            }
        };
        let keeps = now.duration_since(since) < remove_grace;
        *self.missing_since.lock().unwrap() = keeps.then_some(since);
        keeps.then_some(current_id)
    }

    fn schedule_reconcile(&self, delay: Duration) {
        let Some(mgr) = self.this.upgrade() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::time::sleep(delay).await;
                mgr.reconcile();
            });
        }
    }

    pub fn status(&self) -> ExitNetworkStatus {
        let cfg = self.config.read().unwrap().clone();
        let catalog = self.catalog.read().unwrap().clone();
        let effective = *self.effective_exit.read().unwrap();
        let pending_exit_node_id = match *self.wanted_exit.read().unwrap() {
            Some(id) if Some(id) != effective => Some(id),
            _ => None,
        };
        let os_state = self.os_state.read().unwrap().clone();
        let tun_available = self.tun_router.read().unwrap().is_some();
        let tun_ifname = self.tun_ifname.read().unwrap().clone();
        let proxy_addr = self.proxy_addr.read().unwrap().map(|a| a.to_string());
        let last_error = self.last_error.read().unwrap().clone();
        let latency: HashMap<NodeId, crate::latency::PeerLatency> = self
            .latency
            .read()
            .unwrap()
            .as_ref()
            .map(|prober| prober.current())
            .unwrap_or_default()
            .into_iter()
            .map(|probe| (probe.node_id, probe))
            .collect();
        let (local_dns_addr, system_dns_active) = match self.local_dns.read().unwrap().clone() {
            Some(dns) => (Some(dns.local_addr().to_string()), dns.system_dns_active()),
            None => (None, false),
        };

        let mut available_exit_nodes = Vec::new();
        let mut effective_name = None;
        let mut effective_vip = None;

        for a in &catalog {
            if !a.is_primary_node {
                continue;
            }
            let Some(nid) = a.host_node_id else {
                continue;
            };
            if nid == self.self_node_id {
                continue;
            }
            let is_selected = cfg.exit_node_id == Some(nid) || cfg.exit_nodes.contains(&nid);
            let is_active = effective == Some(nid);
            if is_active {
                effective_name = Some(if !a.alias.trim().is_empty() {
                    a.alias.clone()
                } else {
                    a.name.clone()
                });
                effective_vip = a.virtual_ip.clone();
            }
            if a.advertise_exit || is_selected || is_active {
                let probe = latency.get(&nid);
                available_exit_nodes.push(ExitNodeCandidateView {
                    asset_id: a.id.clone(),
                    node_id: nid,
                    name: a.name.clone(),
                    alias: a.alias.clone(),
                    platform: a.host_platform.map(|p| p.as_str().to_string()),
                    virtual_ip: a.virtual_ip.clone(),
                    online: a.online,
                    advertise_exit: a.advertise_exit,
                    selected: is_selected,
                    active: is_active,
                    rtt_ms: probe.and_then(|probe| probe.rtt_ms),
                    path_kind: probe.and_then(|probe| {
                        probe.path_kind.map(|kind| match kind {
                            astmora_p2p::PeerPathKind::Direct => "direct",
                            astmora_p2p::PeerPathKind::Relay => "relay",
                        }.to_string())
                    }),
                    latency_state: probe.map(|probe| probe.state),
                });
            }
        }
        available_exit_nodes.sort_by(|a, b| {
            b.active
                .cmp(&a.active)
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| b.advertise_exit.cmp(&a.advertise_exit))
                .then_with(|| a.name.cmp(&b.name))
        });

        let active_subnet_routes = self.active_subnet_routes.read().unwrap().clone();
        let active_subnet_count = if tun_available && os_state.subnet_route_count > 0 {
            os_state.subnet_route_count
        } else {
            active_subnet_routes.iter().filter(|r| r.active).count()
        };
        let detected_local = {
            let cached = self.local_physical_subnets.read().unwrap().clone();
            if !cached.is_empty() {
                cached
            } else if let Some(ov) = self.local_physical_subnets_override.read().unwrap().clone() {
                ov
            } else {
                detect_local_physical_subnets(tun_ifname.as_deref().unwrap_or(""))
            }
        };
        let mut local_physical_subnets: Vec<String> = detected_local
            .into_iter()
            .filter(|c| {
                // Exclude overlay/loopback/link-local/CGNAT; keep advertisable LAN subnets.
                parse_advertise_routes(&[c.to_string()]).is_ok()
            })
            .map(|c| c.to_string())
            .collect();
        local_physical_subnets.sort();
        local_physical_subnets.dedup();

        let userspace_nat_active =
            (cfg.advertise_exit || !self.advertised_route_cidrs().is_empty()) && !os_state.nat_active;

        ExitNetworkStatus {
            ok: true,
            proxy_enabled: cfg.mode.uses_proxy() && effective.is_some() && proxy_addr.is_some(),
            config: cfg,
            effective_exit_node_id: effective,
            pending_exit_node_id,
            effective_exit_node_name: effective_name,
            effective_exit_virtual_ip: effective_vip,
            proxy_addr,
            tun_available,
            tun_ifname,
            tun_exit_active: os_state.tun_exit_active,
            nat_active: os_state.nat_active,
            userspace_nat_active,
            forward_policy_active: os_state.forward_policy_active,
            bypass_route_count: os_state.bypass_route_count,
            subnet_route_count: active_subnet_count,
            physical_dev: os_state.physical_dev,
            physical_gw: os_state.physical_gw,
            last_error,
            local_dns_addr,
            system_dns_active,
            available_exit_nodes,
            active_subnet_routes,
            local_physical_subnets,
            subnet_routes_sync_needed: false,
        }
    }

    pub fn clear_os_state(&self) {
        if let Some(ref mut os_mgr) = *self.os_manager.lock().unwrap() {
            os_mgr.clear_all();
        }
        *self.os_state.write().unwrap() = OsExitState::default();
        *self.local_dns.write().unwrap() = None;
        *self.latency.write().unwrap() = None;
    }

    pub fn set_cluster_server_urls(&self, urls: Vec<String>) {
        *self.extra_server_urls.write().unwrap() = urls;
    }

    pub fn set_relay_addrs(&self, addrs: Vec<SocketAddr>) {
        *self.relay_addrs.write().unwrap() = addrs;
    }

    fn collect_pinned_underlay_ips(&self, active_exit: Option<NodeId>) -> Vec<Ipv4Addr> {
        let mut ips: HashSet<Ipv4Addr> = HashSet::new();

        // 1. Control server IPv4(s) from `server_url` + all cluster Server URLs.
        let extra_urls = self.extra_server_urls.read().unwrap().clone();
        for url in std::iter::once(self.server_url.as_str())
            .chain(extra_urls.iter().map(String::as_str))
        {
            if let Some(host) = extract_url_host(url) {
                if let Ok(ip) = host.parse::<Ipv4Addr>() {
                    ips.insert(ip);
                } else if let Ok(iter) =
                    std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), 443))
                {
                    for sa in iter {
                        if let SocketAddr::V4(v4) = sa {
                            ips.insert(*v4.ip());
                        }
                    }
                }
            }
        }

        // 2. All Relay server IPv4(s).
        for sa in self.relay_addrs.read().unwrap().iter() {
            if let SocketAddr::V4(v4) = sa {
                ips.insert(*v4.ip());
            }
        }

        // 3. Active exit peer + all discovered peer public IPv4 underlay endpoints (capped at 64)
        //    so P2P handshakes/probes to other mesh servers (e.g. standby exit nodes) always exit
        //    directly via the physical ISP gateway instead of looping inside `moralink0`!
        let peer_map = self.peer_underlay_ips.read().unwrap();
        if let Some(exit_id) = active_exit
            && let Some(peer_ips) = peer_map.get(&exit_id)
        {
            ips.extend(peer_ips.iter().copied());
        }
        let mut extra_public: Vec<Ipv4Addr> = peer_map
            .values()
            .flat_map(|v| v.iter().copied())
            .filter(|ip| astmora_tun::is_routable_public_ipv4(*ip))
            .collect();
        extra_public.sort_unstable();
        extra_public.dedup();
        ips.extend(extra_public.into_iter().take(64));

        let mut out: Vec<Ipv4Addr> = ips
            .into_iter()
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
            .collect();
        out.sort_unstable();
        out
    }

    fn save_store(&self) {
        let Some(path) = self.store_path.read().unwrap().clone() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let cfg = self.config.read().unwrap().clone();
        if let Ok(bytes) = serde_json::to_vec_pretty(&cfg) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::write(&path, &bytes);
                    let _ = std::fs::remove_file(&tmp);
                }
            } else if let Err(e) = std::fs::write(&path, &bytes) {
                warn!(path = %path.display(), "failed to persist exit_network.json: {e}");
            }
        }
    }
}

/// Validates and applies a partial `ExitNetworkUpdate` transactionally onto `cfg` (including
/// `advertise_routes`, `exclude_routes`, `exclude_apps`, and self-exit rejection).
pub fn apply_update_to_config(
    cfg: &mut ExitNetworkConfig,
    update: ExitNetworkUpdate,
    self_node_id: NodeId,
) -> Result<(), String> {
    let mut next = cfg.clone();
    if let Some(adv) = update.advertise_exit {
        next.advertise_exit = adv;
    }
    if let Some(routes) = update.advertise_routes {
        let parsed = parse_advertise_routes(&routes)?;
        next.advertise_routes = parsed.into_iter().map(|c| c.to_string()).collect();
    }
    if let Some(accept) = update.accept_routes {
        next.accept_routes = accept;
    }
    if let Some(mode) = update.mode {
        next.mode = mode;
    }
    if let Some(exit_opt) = update.exit_node_id {
        next.exit_node_id = exit_opt;
    }
    if let Some(mut list) = update.exit_nodes {
        let mut deduped = Vec::new();
        for id in list.drain(..) {
            if !deduped.contains(&id) {
                deduped.push(id);
            }
        }
        next.exit_nodes = deduped;
    }
    if let Some(auto) = update.auto_select_exit {
        next.auto_select_exit = auto;
    }
    if let Some(b) = update.bypass_lan {
        next.bypass_lan = b;
    }
    if let Some(b) = update.bypass_china_ips {
        next.bypass_china_ips = b;
    }
    if let Some(routes) = update.exclude_routes {
        next.exclude_routes = routes;
    }
    if let Some(apps) = update.exclude_apps {
        let mut cleaned: Vec<String> = Vec::new();
        for raw in apps {
            let pkg = raw.trim();
            if pkg.is_empty() {
                continue;
            }
            if pkg.len() > 128
                || !pkg.contains('.')
                || !pkg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err(format!("无效的应用包名：{pkg}"));
            }
            if !cleaned.iter().any(|x| x == pkg) {
                cleaned.push(pkg.to_string());
            }
        }
        if cleaned.len() > 128 {
            return Err("绕行应用列表最多 128 个".into());
        }
        next.exclude_apps = cleaned;
    }
    if next.exit_node_id == Some(self_node_id) {
        return Err("不能将本机设为自身的出口节点".into());
    }
    next.exit_nodes.retain(|id| *id != self_node_id);
    parse_bypass_rules(next.bypass_lan, next.bypass_china_ips, &next.exclude_routes)?;
    *cfg = next;
    Ok(())
}

/// Whether the catalog lists this asset as an exit node that could carry traffic right now.
fn is_usable_exit(asset: &AssetSummary, self_node_id: NodeId) -> bool {
    asset.is_primary_node
        && asset.online
        && asset.advertise_exit
        && asset.host_node_id.is_some_and(|id| id != self_node_id)
}

fn usable_exit_nodes(self_node_id: NodeId, catalog: &[AssetSummary]) -> Vec<NodeId> {
    let mut usable: Vec<NodeId> = catalog
        .iter()
        .filter(|a| is_usable_exit(a, self_node_id))
        .filter_map(|a| a.host_node_id)
        .collect();
    usable.sort();
    usable
}

/// Resolves which exit node should currently handle outbound traffic, supporting priority lists
/// and automatic failover to other online advertised exit nodes.
pub fn resolve_effective_exit(
    self_node_id: NodeId,
    cfg: &ExitNetworkConfig,
    catalog: &[AssetSummary],
) -> (Option<NodeId>, Option<String>) {
    resolve_effective_exit_with_denied(self_node_id, cfg, catalog, &HashSet::new())
}

/// Resolves which exit node should carry outbound traffic while skipping any candidate whose
/// control-plane interconnect is known to be `LatencyState::Denied` (e.g. missing mesh group),
/// preventing TUN from installing a blackhole default route.
pub fn resolve_effective_exit_with_denied(
    self_node_id: NodeId,
    cfg: &ExitNetworkConfig,
    catalog: &[AssetSummary],
    denied_nodes: &HashSet<NodeId>,
) -> (Option<NodeId>, Option<String>) {
    if cfg.mode == ExitMode::Off {
        return (None, None);
    }

    let all_online_exits: HashMap<NodeId, &AssetSummary> = catalog
        .iter()
        .filter(|a| is_usable_exit(a, self_node_id))
        .filter_map(|a| a.host_node_id.map(|id| (id, a)))
        .collect();
    let online_exits: HashMap<NodeId, &AssetSummary> = all_online_exits
        .iter()
        .filter(|(id, _)| !denied_nodes.contains(*id))
        .map(|(&id, &a)| (id, a))
        .collect();

    // 1. Check explicitly configured primary exit node + ordered failover list.
    let mut preferred: Vec<NodeId> = Vec::new();
    if let Some(primary) = cfg.exit_node_id
        && primary != self_node_id
    {
        preferred.push(primary);
    }
    for &id in &cfg.exit_nodes {
        if id != self_node_id && !preferred.contains(&id) {
            preferred.push(id);
        }
    }

    for cand in &preferred {
        if online_exits.contains_key(cand) {
            return (Some(*cand), None);
        }
    }

    // 2. Auto-select / auto-failover to any other online advertised exit node.
    if cfg.auto_select_exit {
        let mut fallback: Vec<(String, NodeId)> = online_exits
            .iter()
            .map(|(&id, a)| (a.name.to_ascii_lowercase(), id))
            .collect();
        fallback.sort();
        if let Some((_, chosen)) = fallback.first() {
            return (Some(*chosen), None);
        }
        if !all_online_exits.is_empty() {
            return (
                None,
                Some("出口节点拒绝连接（本机未加入互联分组，如 personal-mesh）；已自动跳过全局 TUN 接管以免断网".into()),
            );
        }
        return (
            None,
            Some("当前没有在线的可用出口节点（请先在任一台设备上开启「作为出口节点」）".into()),
        );
    }

    if preferred.is_empty() {
        (None, Some("尚未选择出口节点".into()))
    } else if preferred
        .iter()
        .any(|cand| all_online_exits.contains_key(cand))
    {
        (
            None,
            Some("出口节点拒绝连接（本机未加入互联分组，如 personal-mesh）；已自动跳过全局 TUN 接管以免断网".into()),
        )
    } else {
        (
            None,
            Some("已指定的出口节点当前离线或未开启出口服务".into()),
        )
    }
}

fn extract_url_host(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.starts_with('[') {
        host_port
            .strip_prefix('[')?
            .split(']')
            .next()
            .map(str::to_string)
    } else {
        Some(host_port.split(':').next()?.to_string())
    }
}

/// Checks whether an IPv4/IPv6 address is forbidden as an outbound exit destination (SSRF protection).
pub fn is_forbidden_proxy_exit_ip(ip: std::net::IpAddr) -> bool {
    let ip = ip.to_canonical();
    if astmora_p2p::link::is_overlay_virtual_ip(ip) {
        return true;
    }
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            v4.is_unspecified()
                || a == 0
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240
        }
        std::net::IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xffc0) == 0xfec0
                || (seg0 == 0x2001 && v6.segments()[1] == 0x0db8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_control_proto::AssetKind;
    use astmora_identity::{CapabilitySet, NodeKeypair, PortProtocol};

    fn make_primary_asset(name: &str, node_id: NodeId, online: bool, adv_exit: bool) -> AssetSummary {
        AssetSummary {
            id: format!("ast_{name}"),
            kind: AssetKind::Server,
            name: name.into(),
            alias: String::new(),
            host_node_id: Some(node_id),
            host_node_code: None,
            host_platform: None,
            is_primary_node: true,
            online,
            virtual_ip: Some("100.64.0.2".into()),
            target_host: None,
            target_port: None,
            target_proto: PortProtocol::Tcp,
            actions: vec![],
            tags: vec![],
            groups: vec![],
            advertise_exit: adv_exit,
            advertise_routes: vec![],
            acp_agents: vec![],
            effective_caps: CapabilitySet::new(),
        }
    }

    #[test]
    fn parse_bypass_rules_supports_cidrs_and_domains() {
        let parsed = parse_bypass_rules(
            true,
            true,
            &[
                "# comment".into(),
                "203.0.114.0/24".into(),
                "IP-CIDR,198.51.101.5/32,DIRECT".into(),
                "ip:198.51.102.9".into(),
                "DOMAIN-SUFFIX,qq.com,DIRECT".into(),
                ".corp.internal".into(),
                "baidu.com".into(),
            ],
        )
        .unwrap();
        assert_eq!(parsed.ip_policy.exclude_routes.len(), 3);
        assert_eq!(
            parsed.exclude_domains,
            vec![
                "qq.com".to_string(),
                "corp.internal".to_string(),
                "baidu.com".to_string()
            ]
        );
        assert!(parse_bypass_rules(true, true, &["0.0.0.0/1".into()]).is_err());
        assert!(parse_bypass_rules(true, true, &["geoip:cn".into()]).is_err());
    }

    #[test]
    fn resolve_effective_exit_auto_fails_over_when_primary_goes_offline() {
        let self_id = NodeKeypair::generate().node_id();
        let exit_a = NodeKeypair::generate().node_id();
        let exit_b = NodeKeypair::generate().node_id();

        let cfg = ExitNetworkConfig {
            advertise_exit: false,
            mode: ExitMode::Proxy,
            exit_node_id: Some(exit_a),
            exit_nodes: vec![exit_a, exit_b],
            auto_select_exit: true,
            ..Default::default()
        };

        // Both online -> selects primary exit_a.
        let cat1 = vec![
            make_primary_asset("exit-a", exit_a, true, true),
            make_primary_asset("exit-b", exit_b, true, true),
        ];
        assert_eq!(resolve_effective_exit(self_id, &cfg, &cat1).0, Some(exit_a));

        // exit_a drops offline -> automatically fails over to exit_b!
        let cat2 = vec![
            make_primary_asset("exit-a", exit_a, false, true),
            make_primary_asset("exit-b", exit_b, true, true),
        ];
        assert_eq!(resolve_effective_exit(self_id, &cfg, &cat2).0, Some(exit_b));

        // auto_select_exit = false and exit_a offline (only exit_a pinned) -> None.
        let pinned_only = ExitNetworkConfig {
            mode: ExitMode::Proxy,
            exit_node_id: Some(exit_a),
            exit_nodes: vec![],
            auto_select_exit: false,
            ..Default::default()
        };
        assert_eq!(
            resolve_effective_exit(self_id, &pinned_only, &cat2).0,
            None
        );
    }

    type Catalog = Arc<RwLock<Vec<AssetSummary>>>;

    fn set_online(catalog: &Catalog, node_id: NodeId, online: bool) {
        catalog
            .write()
            .unwrap()
            .iter_mut()
            .filter(|a| a.host_node_id == Some(node_id))
            .for_each(|a| a.online = online);
    }

    fn damped_manager(catalog: Catalog, cfg: ExitNetworkConfig) -> Arc<ExitNetworkManager> {
        let mgr = ExitNetworkManager::new(
            NodeKeypair::generate().node_id(),
            "http://127.0.0.1:16880".into(),
            vec![],
            Arc::new(RwLock::new(ProxyDirectory::default())),
            Arc::new(RwLock::new(None)),
            catalog,
            Some(cfg),
        );
        mgr.set_exit_damping_for_test(Duration::from_millis(120), Duration::from_millis(400));
        mgr
    }

    #[tokio::test]
    async fn exit_that_only_flickers_online_never_carries_traffic() {
        let exit_a = NodeKeypair::generate().node_id();
        let catalog: Catalog = Arc::new(RwLock::new(vec![make_primary_asset(
            "exit-a", exit_a, false, true,
        )]));
        let mgr = damped_manager(
            catalog.clone(),
            ExitNetworkConfig {
                mode: ExitMode::Proxy,
                ..Default::default()
            },
        );

        // What an exit node that keeps failing its reconnect looks like: online for one catalog
        // push, gone on the next.
        set_online(&catalog, exit_a, true);
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, None);
        set_online(&catalog, exit_a, false);
        mgr.on_catalog_updated();
        tokio::time::sleep(Duration::from_millis(200)).await;
        mgr.on_catalog_updated();

        let st = mgr.status();
        assert_eq!(st.effective_exit_node_id, None);
        assert_eq!(st.pending_exit_node_id, None);
    }

    #[tokio::test]
    async fn exit_carries_traffic_once_it_has_stayed_usable() {
        let exit_a = NodeKeypair::generate().node_id();
        let catalog: Catalog = Arc::new(RwLock::new(vec![make_primary_asset(
            "exit-a", exit_a, false, true,
        )]));
        let mgr = damped_manager(
            catalog.clone(),
            ExitNetworkConfig {
                mode: ExitMode::Proxy,
                ..Default::default()
            },
        );

        set_online(&catalog, exit_a, true);
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, None);
        assert_eq!(mgr.status().pending_exit_node_id, Some(exit_a));

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));
        assert_eq!(mgr.status().pending_exit_node_id, None);
    }

    #[tokio::test]
    async fn exit_that_drops_briefly_keeps_traffic_until_the_grace_runs_out() {
        let exit_a = NodeKeypair::generate().node_id();
        let catalog: Catalog = Arc::new(RwLock::new(vec![make_primary_asset(
            "exit-a", exit_a, false, true,
        )]));
        let mgr = damped_manager(
            catalog.clone(),
            ExitNetworkConfig {
                mode: ExitMode::Proxy,
                ..Default::default()
            },
        );

        set_online(&catalog, exit_a, true);
        mgr.on_catalog_updated();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));

        set_online(&catalog, exit_a, false);
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));

        // Back before the grace ends: the routes are never torn down.
        set_online(&catalog, exit_a, true);
        mgr.on_catalog_updated();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));

        set_online(&catalog, exit_a, false);
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(mgr.status().effective_exit_node_id, None);
    }

    #[tokio::test]
    async fn standby_exit_takes_over_at_once_when_the_active_one_disappears() {
        let exit_a = NodeKeypair::generate().node_id();
        let exit_b = NodeKeypair::generate().node_id();
        let catalog: Catalog = Arc::new(RwLock::new(vec![
            make_primary_asset("exit-a", exit_a, false, true),
            make_primary_asset("exit-b", exit_b, true, true),
        ]));
        let mgr = damped_manager(
            catalog.clone(),
            ExitNetworkConfig {
                mode: ExitMode::Proxy,
                ..Default::default()
            },
        );

        mgr.on_catalog_updated();
        set_online(&catalog, exit_a, true);
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, None);
        tokio::time::sleep(Duration::from_millis(200)).await;
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));

        // exit-b has been usable the whole time, so it needs no hold of its own.
        set_online(&catalog, exit_a, false);
        mgr.on_catalog_updated();
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_b));
    }

    #[tokio::test]
    async fn config_changes_apply_without_waiting() {
        let exit_a = NodeKeypair::generate().node_id();
        let catalog: Catalog = Arc::new(RwLock::new(vec![make_primary_asset(
            "exit-a", exit_a, true, true,
        )]));
        let mgr = damped_manager(catalog, ExitNetworkConfig::default());
        assert_eq!(mgr.status().effective_exit_node_id, None);

        mgr.update_config(ExitNetworkUpdate {
            mode: Some(ExitMode::Proxy),
            exit_node_id: Some(Some(exit_a)),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(mgr.status().effective_exit_node_id, Some(exit_a));

        mgr.update_config(ExitNetworkUpdate {
            mode: Some(ExitMode::Off),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(mgr.status().effective_exit_node_id, None);
    }

    #[test]
    fn subnet_router_advertises_accepts_and_skips_local_lan_conflicts() {
        let self_id = NodeKeypair::generate().node_id();
        let home_gw = NodeKeypair::generate().node_id();
        let office_gw = NodeKeypair::generate().node_id();

        let mut home_asset = make_primary_asset("home-server", home_gw, true, false);
        home_asset.advertise_routes = vec!["192.168.31.0/24".into()];
        let mut office_asset = make_primary_asset("office-gw", office_gw, true, false);
        office_asset.advertise_routes = vec!["10.77.0.0/16".into(), "10.77.5.0/24".into()];

        let proxy_dir = Arc::new(RwLock::new(ProxyDirectory::default()));
        let catalog: Catalog = Arc::new(RwLock::new(vec![home_asset, office_asset]));
        let mgr = ExitNetworkManager::new(
            self_id,
            "http://127.0.0.1:16880".into(),
            vec![],
            proxy_dir.clone(),
            Arc::new(RwLock::new(None)),
            catalog,
            None,
        );

        // Simulate client sitting on 192.168.31.0/24 physical LAN:
        // home-server's 192.168.31.0/24 MUST be skipped, while office-gw's 10.77.0.0/16 and 10.77.5.0/24 are accepted.
        mgr.set_local_physical_subnets_for_test(Some(vec!["192.168.31.0/24".parse().unwrap()]));
        let st = mgr.status();
        assert_eq!(st.subnet_route_count, 2);
        let home_view = st
            .active_subnet_routes
            .iter()
            .find(|r| r.cidr == "192.168.31.0/24")
            .unwrap();
        assert!(!home_view.active);
        assert!(home_view.skipped_local_conflict);

        // ProxyDirectory resolves remote office LAN IPs cleanly and does NOT hijack local 192.168.31.1.
        {
            let pdir = proxy_dir.read().unwrap();
            assert!(pdir.resolve("192.168.31.1", 80).is_none());
            let target = pdir.resolve("10.77.5.42", 8080).unwrap();
            assert_eq!(target.dst_node_id, office_gw);
            assert_eq!(target.remote_host, "10.77.5.42");
            assert_eq!(target.remote_port, 8080);
        }

        // filter_direct_candidates MUST drop 100.64.0.0/10 overlay IPs AND accepted remote SD-WAN
        // subnet IPs (10.77.5.42) so P2P never creates tunnel-in-tunnel loops, while preserving
        // physical LAN (192.168.10.104) and public WAN (198.51.100.18) underlays.
        let filtered = mgr.filter_direct_candidates(vec![
            "100.64.0.1:53643".parse().unwrap(),
            "10.77.5.42:44843".parse().unwrap(),
            "192.168.10.104:44843".parse().unwrap(),
            "198.51.100.18:16882".parse().unwrap(),
        ]);
        assert_eq!(
            filtered,
            vec![
                "192.168.10.104:44843".parse::<SocketAddr>().unwrap(),
                "198.51.100.18:16882".parse::<SocketAddr>().unwrap(),
            ]
        );

        // Local node advertising its own subnet validates and normalizes CIDRs and rejects reserved ranges.
        assert!(
            mgr.update_config(ExitNetworkUpdate {
                advertise_routes: Some(vec!["100.64.0.0/16".into()]),
                ..Default::default()
            })
            .is_err()
        );
        mgr.update_config(ExitNetworkUpdate {
            advertise_routes: Some(vec!["172.22.10.5/24".into()]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(mgr.advertised_routes(), vec!["172.22.10.0/24".to_string()]);
        assert!(mgr.advertises_subnet_ip(Ipv4Addr::new(172, 22, 10, 99)));
        assert!(!mgr.advertises_subnet_ip(Ipv4Addr::new(172, 22, 11, 1)));

        // Disabling accept_routes clears all accepted remote subnets cleanly.
        mgr.update_config(ExitNetworkUpdate {
            accept_routes: Some(false),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(mgr.status().subnet_route_count, 0);
        assert!(proxy_dir.read().unwrap().resolve("10.77.5.42", 8080).is_none());
    }

    #[test]
    fn clear_os_state_breaks_latency_prober_retention_on_reconnect() {
        struct WeakDialer(Weak<ExitNetworkManager>);
        impl crate::latency::LinkDialer for WeakDialer {
            fn dial<'a>(
                &'a self,
                _node_id: NodeId,
                _as_exit: bool,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<
                                Arc<dyn crate::latency::PathSource>,
                                crate::latency::ProbeFailure,
                            >,
                        > + Send
                        + 'a,
                >,
            > {
                let _ = self.0.upgrade();
                Box::pin(async { Err(crate::latency::ProbeFailure::Unreachable("noop".into())) })
            }
        }
        struct EmptyLinks;
        impl crate::latency::ExistingLinks for EmptyLinks {
            fn paths(&self) -> Vec<(NodeId, astmora_p2p::PathSnapshot)> {
                Vec::new()
            }
        }

        let self_id = astmora_identity::NodeKeypair::generate().node_id();
        let catalog = Arc::new(RwLock::new(Vec::new()));
        let mgr = ExitNetworkManager::new(
            self_id,
            "http://127.0.0.1:26881".into(),
            vec![],
            Arc::new(RwLock::new(ProxyDirectory::default())),
            Arc::new(RwLock::new(None)),
            catalog.clone(),
            None,
        );
        let prober = LatencyProber::new(
            self_id,
            catalog,
            Arc::new(EmptyLinks),
            Arc::new(WeakDialer(Arc::downgrade(&mgr))),
        );
        mgr.set_latency_prober(prober.clone());
        let mgr_weak = Arc::downgrade(&mgr);
        let prober_weak = Arc::downgrade(&prober);

        mgr.clear_os_state();
        prober.shutdown();
        drop(prober);
        drop(mgr);

        assert!(
            mgr_weak.upgrade().is_none(),
            "ExitNetworkManager leaked after shutdown"
        );
        assert!(
            prober_weak.upgrade().is_none(),
            "LatencyProber (and its PeerDialer/UDP fd) leaked after shutdown"
        );
    }

    #[test]
    fn resolve_effective_exit_skips_denied_nodes_and_avoids_blackhole() {
        let self_id = NodeKeypair::generate().node_id();
        let exit_a = NodeKeypair::generate().node_id();
        let exit_b = NodeKeypair::generate().node_id();
        let catalog = vec![
            make_primary_asset("exit-a", exit_a, true, true),
            make_primary_asset("exit-b", exit_b, true, true),
        ];

        let cfg = ExitNetworkConfig {
            mode: ExitMode::Both,
            exit_node_id: Some(exit_a),
            exit_nodes: vec![exit_a, exit_b],
            auto_select_exit: true,
            ..Default::default()
        };

        // Primary exit_a denied, secondary exit_b allowed -> skips exit_a and selects exit_b.
        let one_denied: HashSet<NodeId> = [exit_a].into_iter().collect();
        assert_eq!(
            resolve_effective_exit_with_denied(self_id, &cfg, &catalog, &one_denied),
            (Some(exit_b), None)
        );

        // All online exits denied -> returns None with personal-mesh guidance error.
        let all_denied: HashSet<NodeId> = [exit_a, exit_b].into_iter().collect();
        let (chosen, err) =
            resolve_effective_exit_with_denied(self_id, &cfg, &catalog, &all_denied);
        assert_eq!(chosen, None);
        assert!(
            err.as_deref().is_some_and(|m| m.contains("personal-mesh")),
            "expected personal-mesh guidance, got {err:?}"
        );

        // Pinned single exit denied with auto_select_exit = false -> returns None with personal-mesh guidance.
        let pinned_cfg = ExitNetworkConfig {
            mode: ExitMode::Tun,
            exit_node_id: Some(exit_a),
            exit_nodes: vec![],
            auto_select_exit: false,
            ..Default::default()
        };
        let (chosen_pinned, err_pinned) =
            resolve_effective_exit_with_denied(self_id, &pinned_cfg, &catalog, &one_denied);
        assert_eq!(chosen_pinned, None);
        assert!(
            err_pinned
                .as_deref()
                .is_some_and(|m| m.contains("personal-mesh")),
            "expected personal-mesh guidance for pinned denied exit, got {err_pinned:?}"
        );
    }

    #[test]
    fn forbidden_proxy_exit_ip_blocks_mapped_v4_private_ula_and_overlay() {
        for blocked in [
            "127.0.0.1",
            "::ffff:127.0.0.1",
            "10.0.0.1",
            "::ffff:10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "::ffff:192.168.1.1",
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "100.64.0.2",
            "10.123.45.2",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "240.0.0.1",
            "::1",
            "::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
        ] {
            let ip: std::net::IpAddr = blocked.parse().unwrap();
            assert!(
                is_forbidden_proxy_exit_ip(ip),
                "expected {blocked} to be forbidden for exit proxy"
            );
        }
        for allowed in ["1.1.1.1", "8.8.8.8", "::ffff:1.1.1.1", "2606:4700:4700::1111"] {
            let ip: std::net::IpAddr = allowed.parse().unwrap();
            assert!(
                !is_forbidden_proxy_exit_ip(ip),
                "expected {allowed} to be allowed for exit proxy"
            );
        }
    }

    #[test]
    fn apply_update_to_config_validates_self_exit_and_exclude_apps_transactionally() {
        let self_id = NodeKeypair::generate().node_id();
        let other_id = NodeKeypair::generate().node_id();
        let mut cfg = ExitNetworkConfig::default();

        // Self-exit must be rejected without mutating cfg.
        let err = apply_update_to_config(
            &mut cfg,
            ExitNetworkUpdate {
                mode: Some(ExitMode::Proxy),
                exit_node_id: Some(Some(self_id)),
                ..Default::default()
            },
            self_id,
        );
        assert!(err.is_err());
        assert_eq!(cfg.mode, ExitMode::Off);

        // Invalid package name in exclude_apps must be rejected.
        assert!(
            apply_update_to_config(
                &mut cfg,
                ExitNetworkUpdate {
                    exclude_apps: Some(vec!["not_a_package".into()]),
                    ..Default::default()
                },
                self_id,
            )
            .is_err()
        );

        // Valid update deduplicates and strips self_id from exit_nodes.
        apply_update_to_config(
            &mut cfg,
            ExitNetworkUpdate {
                mode: Some(ExitMode::Proxy),
                exit_node_id: Some(Some(other_id)),
                exit_nodes: Some(vec![self_id, other_id, other_id]),
                exclude_apps: Some(vec!["com.tencent.mm".into(), "com.tencent.mm".into()]),
                ..Default::default()
            },
            self_id,
        )
        .unwrap();
        assert_eq!(cfg.exit_nodes, vec![other_id]);
        assert_eq!(cfg.exclude_apps, vec!["com.tencent.mm".to_string()]);
    }

    #[test]
    fn reconcile_reports_missing_proxy_addr_and_updated_missing_tun_copy() {
        let self_id = NodeKeypair::generate().node_id();
        let exit_a = NodeKeypair::generate().node_id();
        let catalog: Catalog = Arc::new(RwLock::new(vec![make_primary_asset(
            "exit-a", exit_a, true, true,
        )]));
        let mgr = ExitNetworkManager::new(
            self_id,
            "http://127.0.0.1:16880".into(),
            vec![],
            Arc::new(RwLock::new(ProxyDirectory::default())),
            Arc::new(RwLock::new(None)),
            catalog,
            None,
        );

        // Proxy mode without a bound proxy_addr must report last_error.
        let st = mgr
            .update_config(ExitNetworkUpdate {
                mode: Some(ExitMode::Proxy),
                exit_node_id: Some(Some(exit_a)),
                ..Default::default()
            })
            .unwrap();
        assert!(
            st.last_error.as_deref().is_some_and(|e| e.contains("--socks5")),
            "expected missing proxy_addr error, got {:?}",
            st.last_error
        );

        // Binding proxy_addr clears the error.
        mgr.set_proxy_addr(Some("127.0.0.1:10808".parse().unwrap()));
        assert!(mgr.status().last_error.is_none());

        // TUN mode without a mounted TunRouter reports Settings UI guidance.
        let st_tun = mgr
            .update_config(ExitNetworkUpdate {
                mode: Some(ExitMode::Tun),
                ..Default::default()
            })
            .unwrap();
        assert!(
            st_tun
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("设置 → 内网组网 TUN")),
            "expected Settings UI TUN copy, got {:?}",
            st_tun.last_error
        );
    }
}
