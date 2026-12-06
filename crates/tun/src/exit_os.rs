//! Cross-platform OS Exit-Node Route Manager, Linux Exit-Server NAT (`iptables MASQUERADE`),
//! and Anti-Loop Policy Routing (`table 23191`, `priority 9011`).
//!
//! Safety invariants:
//! 1. NEVER modify or delete routes/rules belonging to other VPNs (e.g. `astmora-tun` / `tun2` / `wg*`).
//! 2. Pin underlay `/32` bypass routes (control server, relay(s), exit peer endpoints) + LAN + `geoip:cn`
//!    + user excludes via the physical gateway BEFORE installing `0.0.0.0/1` & `128.0.0.0/1`.
//! 3. Track ONLY routes and firewall rules created by this manager (`owned_*`) and restore/delete them
//!    cleanly on disable, shutdown, or `Drop`.

use crate::cidr::{
    ExitBypassPolicy, Ipv4Cidr, default_overlay_cidr, geoip_cn_ipv4, is_routable_public_ipv4,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::Ipv4Addr;

/// Distinct from legacy `astmora-link` (`23190` / `9010`) so both can coexist peacefully on Linux.
pub const MORALINK_FORWARD_TABLE: u32 = 23191;
/// Specific-route lookup (`suppress_prefixlength 1`) for forwarded packets arriving on `moralink0`,
/// allowing directly connected LAN/VLAN subnets in `main` (e.g. `192.168.31.0/24 dev enp6s0`) to
/// route directly at L2 while ignoring the `/0` and `/1` client exit split routes!
pub const MORALINK_FORWARD_LOCAL_PRIORITY: u32 = 9009;
pub const MORALINK_FORWARD_PRIORITY: u32 = 9011;
/// Return-path policy table ensuring NAT reply packets addressed to `100.64.0.0/10` always route
/// back into `moralink0` even when another VPN (e.g. `astmora-tun` priority 9010, WireGuard, Clash)
/// installs an `iif`-based policy rule on the exit server!
pub const MORALINK_RETURN_TABLE: u32 = 23192;
pub const MORALINK_RETURN_PRIORITY: u32 = 8900;

const PRIVATE_BYPASS_STRS: [&str; 4] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
];

fn active_overlay_cidr() -> Ipv4Cidr {
    let (net, pfx) = astmora_p2p::link::overlay_cidr();
    Ipv4Cidr::new(net, pfx).unwrap_or_else(|_| default_overlay_cidr())
}

/// Observable runtime state of OS-level L3 exit routes, NAT, and anti-loop policy routing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsExitState {
    pub tun_exit_active: bool,
    pub nat_active: bool,
    pub forward_policy_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_dev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_gw: Option<String>,
    pub bypass_route_count: usize,
    #[serde(default)]
    pub subnet_route_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Returns `true` if two IPv4 CIDR ranges share at least one IP address.
pub fn cidrs_overlap(a: Ipv4Cidr, b: Ipv4Cidr) -> bool {
    a.contains(b.network) || b.contains(a.network)
}

/// Filters remote advertised SD-WAN subnets so we NEVER install an OS TUN route that conflicts
/// with a directly connected physical LAN interface on this host (preventing local LAN outages
/// and routing loops when a node is already sitting inside the advertised site).
pub fn filter_non_conflicting_subnets(
    desired: &[Ipv4Cidr],
    local_physical_subnets: &[Ipv4Cidr],
) -> Vec<Ipv4Cidr> {
    let mut out = Vec::new();
    for &cidr in desired {
        if cidr.prefix_len < 8 {
            continue;
        }
        let [a, b, _, _] = cidr.network.octets();
        let active_overlay = active_overlay_cidr();
        if a == 0
            || a == 127
            || (a == 169 && b == 254)
            || (a == 100 && (64..=127).contains(&b))
            || a >= 224
            || cidrs_overlap(cidr, active_overlay)
        {
            continue;
        }
        if local_physical_subnets
            .iter()
            .any(|&local| cidrs_overlap(cidr, local))
        {
            continue;
        }
        if !out.contains(&cidr) {
            out.push(cidr);
        }
    }
    out.sort_unstable();
    out
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn parse_linux_local_subnets(output: &str, tun_device: &str) -> Vec<Ipv4Cidr> {
    let mut out = Vec::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let dev = fields[1].trim_end_matches(':');
        if dev == tun_device || is_virtual_tunnel_iface(dev) {
            continue;
        }
        let Some(inet_pos) = fields.iter().position(|&f| f == "inet") else {
            continue;
        };
        let Some(addr_cidr) = fields.get(inet_pos + 1) else {
            continue;
        };
        let Ok(cidr) = addr_cidr.parse::<Ipv4Cidr>() else {
            continue;
        };
        if cidr.prefix_len < 8 || cidr.prefix_len > 30 {
            continue;
        }
        let [a, b, _, _] = cidr.network.octets();
        let active_overlay = active_overlay_cidr();
        if a == 0
            || a == 127
            || (a == 169 && b == 254)
            || (a == 100 && (64..=127).contains(&b))
            || a >= 224
            || cidrs_overlap(cidr, active_overlay)
        {
            continue;
        }
        if !out.contains(&cidr) {
            out.push(cidr);
        }
    }
    out.sort_unstable();
    out
}

/// Detects directly connected IPv4 subnets on physical NICs (excluding virtual/TUN interfaces).
pub fn detect_local_physical_subnets(tun_device: &str) -> Vec<Ipv4Cidr> {
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    {
        let Ok(out) = std::process::Command::new("ip")
            .args(["-o", "-4", "addr", "show", "up"])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        parse_linux_local_subnets(&String::from_utf8_lossy(&out.stdout), tun_device)
    }
    #[cfg(target_os = "windows")]
    {
        win_routes::local_direct_subnets(tun_device)
    }
    #[cfg(not(any(
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "windows"
    )))]
    {
        let _ = tun_device;
        Vec::new()
    }
}

/// Computes the complete set of IPv4 CIDRs that must bypass the TUN split default routes
/// via the physical gateway while global TUN exit is active.
pub fn compute_desired_bypass_routes(
    policy: &ExitBypassPolicy,
    pinned_underlay_ips: &[Ipv4Addr],
) -> Vec<Ipv4Cidr> {
    let mut routes: Vec<Ipv4Cidr> = Vec::new();
    let privates: Vec<Ipv4Cidr> = PRIVATE_BYPASS_STRS
        .iter()
        .map(|s| s.parse().expect("valid static private CIDR"))
        .collect();

    // 1. Always pin PUBLIC underlay control/relay/exit-peer IPs as `/32` routes via physical gateway!
    //    NEVER pin private/RFC1918/CGNAT IPs as `/32` via the physical router, because private
    //    control-plane or overlay subnets (e.g. `10.123.45.0/24 dev astmora-tun` or connected LAN
    //    `/24`s) already have their own more-specific kernel routes that must not be shadowed!
    for &ip in pinned_underlay_ips {
        if is_routable_public_ipv4(ip) {
            routes.push(Ipv4Cidr::host(ip));
        }
    }

    // 2. Private LAN networks (when `bypass_lan` is enabled).
    if policy.bypass_lan {
        routes.extend(privates.iter().copied());
    }

    // 3. Mainland China IPv4 ranges (`geoip:cn`), skipping anything already covered by private CIDRs.
    if policy.bypass_china_ips {
        for &cidr in geoip_cn_ipv4() {
            if cidr.prefix_len >= 2
                && !privates
                    .iter()
                    .any(|p| p.prefix_len <= cidr.prefix_len && p.contains(cidr.network))
            {
                routes.push(cidr);
            }
        }
    }

    // 4. User custom exclude CIDRs (`/2`..`/32`).
    for &cidr in &policy.exclude_routes {
        if cidr.prefix_len >= 2 {
            routes.push(cidr);
        }
    }

    routes.sort_unstable();
    routes.dedup();
    routes
}

/// Computes incremental route diff: `(routes_to_add, routes_to_remove)`.
pub fn diff_bypass_routes(
    covered: &[Ipv4Cidr],
    desired: &[Ipv4Cidr],
    owned: &[Ipv4Cidr],
) -> (Vec<Ipv4Cidr>, Vec<Ipv4Cidr>) {
    let covered_set: HashSet<Ipv4Cidr> = covered.iter().copied().collect();
    let desired_set: HashSet<Ipv4Cidr> = desired.iter().copied().collect();
    let add = desired
        .iter()
        .copied()
        .filter(|r| !covered_set.contains(r))
        .collect();
    let remove = owned
        .iter()
        .copied()
        .filter(|r| !desired_set.contains(r))
        .collect();
    (add, remove)
}

/// After the table lost routes, keeps only those still present so the next diff re-creates the
/// rest without disowning the survivors. Returns how many owned routes were lost.
fn retain_present_routes(
    owned: &mut Vec<Ipv4Cidr>,
    covered: &mut Vec<Ipv4Cidr>,
    existing: &HashSet<Ipv4Cidr>,
) -> usize {
    let before = owned.len();
    owned.retain(|r| existing.contains(r));
    covered.retain(|r| existing.contains(r));
    before - owned.len()
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
fn is_virtual_tunnel_iface(name: &str) -> bool {
    let lc = name.to_ascii_lowercase();
    lc.starts_with("moralink")
        || lc.starts_with("astmora")
        || lc.starts_with("tun")
        || lc.starts_with("tap")
        || lc.starts_with("wg")
        || lc.starts_with("tailscale")
        || lc.starts_with("utun")
        || lc.starts_with("docker")
        || lc.starts_with("br-")
        || lc.starts_with("veth")
        || lc == "lo"
}

/// Manages OS-level split default exit routes, bypass routes, Linux exit-server NAT, and
/// anti-loop policy routing for a single MoraLink TUN adapter.
pub struct OsExitManager {
    tun_device: String,
    overlay_cidr: Ipv4Cidr,
    state: OsExitState,
    owned_bypass_routes: Vec<Ipv4Cidr>,
    covered_bypass_routes: Vec<Ipv4Cidr>,
    owned_subnet_routes: Vec<Ipv4Cidr>,
    split_routes_installed: bool,
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    owned_iptables_rules: Vec<(String, Vec<String>)>,
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    previous_ip_forward: Option<String>,
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    forward_policy_installed: bool,
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    return_policy_installed: bool,
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    installed_phys_dev: Option<String>,
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    installed_phys_gw: Option<String>,
    #[cfg(target_os = "windows")]
    win_phys_ifindex: Option<u32>,
    #[cfg(target_os = "windows")]
    installed_win_phys_ifindex: Option<u32>,
    #[cfg(target_os = "windows")]
    installed_win_phys_gw: Option<String>,
    #[cfg(target_os = "windows")]
    win_tun_ifindex: Option<u32>,
}

impl OsExitManager {
    pub fn new(tun_device: impl Into<String>) -> Self {
        Self::with_overlay_cidr(tun_device, active_overlay_cidr())
    }

    pub fn with_overlay_cidr(tun_device: impl Into<String>, overlay_cidr: Ipv4Cidr) -> Self {
        Self {
            tun_device: tun_device.into(),
            overlay_cidr,
            state: OsExitState::default(),
            owned_bypass_routes: Vec::new(),
            covered_bypass_routes: Vec::new(),
            owned_subnet_routes: Vec::new(),
            split_routes_installed: false,
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            owned_iptables_rules: Vec::new(),
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            previous_ip_forward: None,
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            forward_policy_installed: false,
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            return_policy_installed: false,
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            installed_phys_dev: None,
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            installed_phys_gw: None,
            #[cfg(target_os = "windows")]
            win_phys_ifindex: None,
            #[cfg(target_os = "windows")]
            installed_win_phys_ifindex: None,
            #[cfg(target_os = "windows")]
            installed_win_phys_gw: None,
            #[cfg(target_os = "windows")]
            win_tun_ifindex: None,
        }
    }

    pub fn set_overlay_cidr(&mut self, overlay_cidr: Ipv4Cidr) {
        if self.overlay_cidr != overlay_cidr {
            self.clear_all();
            self.overlay_cidr = overlay_cidr;
        }
    }

    pub fn state(&self) -> OsExitState {
        self.state.clone()
    }

    /// Reconciles OS routing & NAT state against desired `client_exit_enabled` and `advertise_exit`.
    pub fn reconcile(
        &mut self,
        client_exit_enabled: bool,
        advertise_exit: bool,
        bypass_policy: &ExitBypassPolicy,
        pinned_underlay_ips: &[Ipv4Addr],
    ) -> OsExitState {
        self.reconcile_with_subnets(
            client_exit_enabled,
            advertise_exit,
            false,
            &[],
            bypass_policy,
            pinned_underlay_ips,
        )
    }

    /// Full SD-WAN OS reconciler supporting global exit routes, exit/subnet-router Linux NAT,
    /// AND remote accepted subnet routes (automatically skipping any CIDR overlapping local LAN NICs).
    pub fn reconcile_with_subnets(
        &mut self,
        client_exit_enabled: bool,
        advertise_exit: bool,
        advertise_subnets: bool,
        desired_remote_subnets: &[Ipv4Cidr],
        bypass_policy: &ExitBypassPolicy,
        pinned_underlay_ips: &[Ipv4Addr],
    ) -> OsExitState {
        self.state.last_error = None;

        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            self.reconcile_linux(
                client_exit_enabled,
                advertise_exit,
                advertise_subnets,
                desired_remote_subnets,
                bypass_policy,
                pinned_underlay_ips,
            );
        }

        #[cfg(target_os = "windows")]
        {
            self.reconcile_windows(
                client_exit_enabled,
                advertise_exit,
                advertise_subnets,
                desired_remote_subnets,
                bypass_policy,
                pinned_underlay_ips,
            );
        }

        #[cfg(not(any(
            all(target_os = "linux", not(target_env = "ohos")),
            target_os = "windows"
        )))]
        {
            let _ = (
                client_exit_enabled,
                advertise_exit,
                advertise_subnets,
                desired_remote_subnets,
                bypass_policy,
                pinned_underlay_ips,
            );
            if client_exit_enabled || advertise_exit {
                self.state.last_error =
                    Some("OS TUN exit routes are managed by mobile VpnService on this platform".into());
            }
        }

        self.state.bypass_route_count = self.covered_bypass_routes.len();
        self.state.subnet_route_count = self.owned_subnet_routes.len();
        self.state.clone()
    }

    /// Tears down all OS routes, policy routing rules, and NAT rules installed by this manager.
    pub fn clear_all(&mut self) {
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            self.clear_linux_subnet_routes();
            self.clear_linux_client_exit();
            self.clear_linux_exit_server_nat();
            self.clear_linux_forward_policy();
        }
        #[cfg(target_os = "windows")]
        {
            self.clear_windows_subnet_routes();
            self.clear_windows_client_exit();
        }
        self.state.tun_exit_active = false;
        self.state.nat_active = false;
        self.state.forward_policy_active = false;
        self.state.bypass_route_count = 0;
        self.state.subnet_route_count = 0;
    }
}

impl Drop for OsExitManager {
    fn drop(&mut self) {
        self.clear_all();
    }
}

// ================================ LINUX IMPLEMENTATION ================================

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinuxDefaultRoute {
    pub device: String,
    pub gateway: Option<String>,
    pub metric: u64,
    pub wireless: bool,
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn parse_linux_default_routes(output: &str) -> Vec<LinuxDefaultRoute> {
    output
        .lines()
        .filter(|line| line.split_whitespace().next() == Some("default"))
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let gateway = fields
                .windows(2)
                .find_map(|p| (p[0] == "via").then(|| p[1].to_string()));
            let device = fields
                .windows(2)
                .find_map(|p| (p[0] == "dev").then(|| p[1].to_string()))
                .unwrap_or_default();
            let metric = fields
                .windows(2)
                .find_map(|p| (p[0] == "metric").then(|| p[1].parse::<u64>().ok()))
                .flatten()
                .unwrap_or(0);
            LinuxDefaultRoute {
                device,
                gateway,
                metric,
                wireless: false,
            }
        })
        .collect()
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn select_linux_physical_gateway(
    routes: &[LinuxDefaultRoute],
    tun_device: &str,
) -> Option<LinuxDefaultRoute> {
    routes
        .iter()
        .filter(|r| {
            !r.device.is_empty() && r.device != tun_device && !is_virtual_tunnel_iface(&r.device)
        })
        .min_by(|a, b| {
            a.metric
                .cmp(&b.metric)
                .then_with(|| a.wireless.cmp(&b.wireless))
                .then_with(|| a.device.cmp(&b.device))
        })
        .cloned()
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn linux_forward_policy_commands(
    gateway: Option<&str>,
    phys_dev: &str,
    tun_dev: &str,
    overlay_cidr: Ipv4Cidr,
) -> String {
    let mut cmds = String::new();
    cmds.push_str(&format!(
        "route replace {overlay_cidr} dev {tun_dev} table {MORALINK_FORWARD_TABLE}\n"
    ));
    match gateway {
        Some(gw) => cmds.push_str(&format!(
            "route replace default via {gw} dev {phys_dev} table {MORALINK_FORWARD_TABLE}\n"
        )),
        None => cmds.push_str(&format!(
            "route replace default dev {phys_dev} table {MORALINK_FORWARD_TABLE}\n"
        )),
    }
    cmds.push_str(&format!(
        "rule del priority {MORALINK_FORWARD_LOCAL_PRIORITY} iif {tun_dev} lookup main suppress_prefixlength 1\n"
    ));
    cmds.push_str(&format!(
        "rule add priority {MORALINK_FORWARD_LOCAL_PRIORITY} iif {tun_dev} lookup main suppress_prefixlength 1\n"
    ));
    cmds.push_str(&format!(
        "rule del priority {MORALINK_FORWARD_PRIORITY} iif {tun_dev} lookup {MORALINK_FORWARD_TABLE}\n"
    ));
    cmds.push_str(&format!(
        "rule add priority {MORALINK_FORWARD_PRIORITY} iif {tun_dev} lookup {MORALINK_FORWARD_TABLE}\n"
    ));
    cmds
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn linux_forward_policy_teardown(tun_dev: &str) -> String {
    format!(
        "rule del priority {MORALINK_FORWARD_LOCAL_PRIORITY} iif {tun_dev} lookup main suppress_prefixlength 1\n\
         rule del priority {MORALINK_FORWARD_PRIORITY} iif {tun_dev} lookup {MORALINK_FORWARD_TABLE}\n\
         route flush table {MORALINK_FORWARD_TABLE}\n"
    )
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn linux_return_policy_commands(tun_dev: &str, overlay_cidr: Ipv4Cidr) -> String {
    format!(
        "route replace {overlay_cidr} dev {tun_dev} table {MORALINK_RETURN_TABLE}\n\
         rule del priority {MORALINK_RETURN_PRIORITY} to {overlay_cidr} lookup {MORALINK_RETURN_TABLE}\n\
         rule add priority {MORALINK_RETURN_PRIORITY} to {overlay_cidr} lookup {MORALINK_RETURN_TABLE}\n"
    )
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn linux_return_policy_teardown(overlay_cidr: Ipv4Cidr) -> String {
    format!(
        "rule del priority {MORALINK_RETURN_PRIORITY} to {overlay_cidr} lookup {MORALINK_RETURN_TABLE}\n\
         route flush table {MORALINK_RETURN_TABLE}\n"
    )
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn linux_bypass_batch_commands(
    add: &[Ipv4Cidr],
    remove: &[Ipv4Cidr],
    gateway: Option<&str>,
    phys_dev: &str,
) -> String {
    let mut batch = String::new();
    let dev = phys_dev.trim();
    let gw = gateway.map(str::trim).filter(|s| !s.is_empty());
    for route in remove {
        if route.prefix_len < 2 {
            continue;
        }
        // Qualify `route del` with `via <gw> dev <phys_dev>` whenever available so an overlapping
        // SD-WAN `dev moralink0` subnet route is never accidentally deleted!
        match (gw, dev.is_empty()) {
            (Some(g), false) => batch.push_str(&format!("route del {route} via {g} dev {dev}\n")),
            (None, false) => batch.push_str(&format!("route del {route} dev {dev}\n")),
            (Some(g), true) => batch.push_str(&format!("route del {route} via {g}\n")),
            (None, true) => batch.push_str(&format!("route del {route}\n")),
        }
    }
    for route in add {
        if route.prefix_len < 2 {
            continue;
        }
        match gw {
            Some(g) => batch.push_str(&format!("route replace {route} via {g} dev {dev}\n")),
            None => batch.push_str(&format!("route replace {route} dev {dev}\n")),
        }
    }
    batch
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn parse_linux_route_keys(output: &str) -> HashSet<Ipv4Cidr> {
    let mut keys = HashSet::new();
    for line in output.lines() {
        let Some(tok) = line.split_whitespace().next() else {
            continue;
        };
        let parsed = if tok.contains('/') {
            tok.parse::<Ipv4Cidr>().ok()
        } else {
            tok.parse::<Ipv4Addr>().ok().map(Ipv4Cidr::host)
        };
        if let Some(c) = parsed
            && c.prefix_len >= 2
        {
            keys.insert(c);
        }
    }
    keys
}

#[cfg(any(test, all(target_os = "linux", not(target_env = "ohos"))))]
pub(crate) fn parse_proc_net_route_gateway_fingerprint(
    content: &str,
    tun_device: &str,
) -> Option<String> {
    let mut best: Option<(u64, bool, String, String)> = None;
    for (idx, line) in content.lines().enumerate() {
        if idx == 0 {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 8 {
            continue;
        }
        let iface = cols[0];
        let dest = cols[1];
        let gw = cols[2];
        let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
        let metric = cols[6].parse::<u64>().unwrap_or(0);
        let mask = cols[7];
        if dest != "00000000"
            || mask != "00000000"
            || (flags & 0x1) == 0
            || iface.is_empty()
            || iface == tun_device
            || is_virtual_tunnel_iface(iface)
        {
            continue;
        }
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        let wireless = std::path::Path::new("/sys/class/net")
            .join(iface)
            .join("wireless")
            .exists();
        #[cfg(not(all(target_os = "linux", not(target_env = "ohos"))))]
        let wireless = iface.starts_with("wl");

        let cand = (metric, wireless, iface.to_string(), gw.to_ascii_uppercase());
        if best
            .as_ref()
            .is_none_or(|cur| (cand.0, cand.1, &cand.2) < (cur.0, cur.1, &cur.2))
        {
            best = Some(cand);
        }
    }
    best.map(|(_, _, iface, gw)| format!("{iface}:{gw}"))
}

/// Returns a lightweight OS fingerprint representing the current physical default NIC/gateway
/// (`None` when unavailable or unsupported on this platform) without spawning any subprocesses.
pub fn detect_physical_gateway_fingerprint(tun_device: &str) -> Option<String> {
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    {
        return std::fs::read_to_string("/proc/net/route")
            .ok()
            .and_then(|c| parse_proc_net_route_gateway_fingerprint(&c, tun_device));
    }
    #[cfg(target_os = "windows")]
    {
        let tun_idx = win_routes::lookup_interface_index(tun_device).unwrap_or(0);
        return win_routes::discover_physical_gateway(tun_idx)
            .ok()
            .map(|(idx, gw)| format!("if#{idx}:{gw}"));
    }
    #[cfg(not(any(all(target_os = "linux", not(target_env = "ohos")), target_os = "windows")))]
    {
        let _ = tun_device;
        None
    }
}

#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
impl OsExitManager {
    fn discover_linux_gateway(&self) -> Result<LinuxDefaultRoute, String> {
        let out = std::process::Command::new("ip")
            .args(["route", "show", "default"])
            .output()
            .map_err(|e| format!("执行 ip route show default 失败: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "读取默认路由失败: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let mut defaults = parse_linux_default_routes(&String::from_utf8_lossy(&out.stdout));
        for r in &mut defaults {
            r.wireless = std::path::Path::new("/sys/class/net")
                .join(&r.device)
                .join("wireless")
                .exists();
        }
        select_linux_physical_gateway(&defaults, &self.tun_device)
            .ok_or_else(|| "未检测到可用的物理默认网卡网关".into())
    }

    /// Whether `route` is currently in the main table. A failed lookup reads as absent: the
    /// caller then re-creates routes, and replacing one that exists is harmless.
    fn linux_route_present(route: Ipv4Cidr) -> bool {
        std::process::Command::new("ip")
            .args(["-o", "route", "show", "exact", &route.to_string()])
            .output()
            .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
    }

    /// Upper bound for one `ip -batch` run. Callers include the node supervisor, which a wedged
    /// `ip` must not be able to pin forever.
    const IP_BATCH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
    /// How much of `ip`'s stderr is kept for `last_error`. Tearing down an exit after a link flap
    /// fails thousands of commands at once.
    const IP_BATCH_STDERR_KEEP: usize = 2048;

    fn run_ip_batch(commands: &str) -> Result<(), String> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        if commands.trim().is_empty() {
            return Ok(());
        }
        let mut child = Command::new("ip")
            .args(["-force", "-batch", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动 ip -batch 失败: {e}"))?;
        // `ip -batch` executes while it reads, so stdin is fed from a helper thread. Writing it
        // inline deadlocks once the batch fails often enough to fill the stderr pipe: each side
        // then waits for the other to drain it.
        let feeder = child.stdin.take().map(|mut stdin| {
            let payload = commands.as_bytes().to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&payload);
            })
        });
        let reader = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let (mut kept, mut dropped) = (Vec::new(), 0usize);
                let mut buf = [0u8; 4096];
                loop {
                    let n = match stderr.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let keep = n.min(Self::IP_BATCH_STDERR_KEEP.saturating_sub(kept.len()));
                    kept.extend_from_slice(&buf[..keep]);
                    dropped += n - keep;
                }
                (kept, dropped)
            })
        });
        let deadline = Instant::now() + Self::IP_BATCH_DEADLINE;
        let mut wait_error = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    wait_error = Some("ip -batch 超时，已终止".to_string());
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    wait_error = Some(format!("等待 ip -batch 失败: {e}"));
                    break None;
                }
            }
        };
        if let Some(handle) = feeder {
            let _ = handle.join();
        }
        let (stderr, dropped) = reader.and_then(|h| h.join().ok()).unwrap_or_default();
        if let Some(e) = wait_error {
            return Err(e);
        }
        let mut message = String::from_utf8_lossy(&stderr).trim().to_string();
        if dropped > 0 {
            message.push_str(&format!("（另有 {dropped} 字节省略）"));
        }
        match status {
            Some(status) if status.success() => Ok(()),
            Some(status) if message.is_empty() => Err(format!("ip -batch 退出状态 {status}")),
            Some(_) => Err(message),
            None => Err("ip -batch 未返回状态".to_string()),
        }
    }

    fn linux_existing_route_keys() -> HashSet<Ipv4Cidr> {
        let Ok(out) = std::process::Command::new("ip")
            .args(["-o", "route", "show"])
            .output()
        else {
            return HashSet::new();
        };
        parse_linux_route_keys(&String::from_utf8_lossy(&out.stdout))
    }

    fn linux_existing_dev_route_keys(dev: &str) -> HashSet<Ipv4Cidr> {
        let Ok(out) = std::process::Command::new("ip")
            .args(["-o", "route", "show", "dev", dev])
            .output()
        else {
            return HashSet::new();
        };
        parse_linux_route_keys(&String::from_utf8_lossy(&out.stdout))
    }

    fn reconcile_linux(
        &mut self,
        client_exit_enabled: bool,
        advertise_exit: bool,
        advertise_subnets: bool,
        desired_remote_subnets: &[Ipv4Cidr],
        bypass_policy: &ExitBypassPolicy,
        pinned_underlay_ips: &[Ipv4Addr],
    ) {
        let need_server_nat = advertise_exit || advertise_subnets;
        let phys_gw = if client_exit_enabled || need_server_nat {
            match self.discover_linux_gateway() {
                Ok(gw) => {
                    self.state.physical_dev = Some(gw.device.clone());
                    self.state.physical_gw = gw.gateway.clone();
                    Some(gw)
                }
                Err(e) => {
                    self.state.last_error = Some(e);
                    None
                }
            }
        } else {
            None
        };

        // 1. Exit / Subnet-Router Server NAT + Anti-Loop Forward Policy.
        //    Anti-loop policy table #23191 is ONLY needed when THIS node is simultaneously BOTH
        //    an exit/subnet server AND a Link TUN exit client, so forwarded traffic arriving on
        //    `moralink0` never loops back into `0.0.0.0/1 dev moralink0`.
        if need_server_nat {
            if let Err(e) = self.ensure_linux_exit_server_nat() {
                self.state.last_error = Some(e);
            }
            if client_exit_enabled {
                if let Some(ref gw) = phys_gw {
                    if let Err(e) =
                        self.ensure_linux_forward_policy(gw.gateway.as_deref(), &gw.device)
                    {
                        self.state.last_error = Some(e);
                    }
                }
            } else {
                self.clear_linux_forward_policy();
            }
        } else {
            self.clear_linux_exit_server_nat();
            self.clear_linux_forward_policy();
        }

        // 2. Client Global Exit Split Routes + Bypass Routes.
        if client_exit_enabled {
            let Some(ref gw) = phys_gw else {
                self.clear_linux_client_exit();
                self.reconcile_linux_subnet_routes(desired_remote_subnets);
                return;
            };
            // If the host switched physical NIC or default gateway (e.g. Ethernet <-> Wi-Fi or
            // DHCP gateway change), remove bypass routes installed on the old NIC/gateway so they
            // are cleanly reinstalled via the new physical gateway.
            let phys_changed = self.installed_phys_dev.as_deref().is_some_and(|prev_dev| {
                prev_dev != gw.device || self.installed_phys_gw != gw.gateway
            });
            if phys_changed {
                tracing::info!(
                    old_dev = ?self.installed_phys_dev,
                    old_gw = ?self.installed_phys_gw,
                    new_dev = %gw.device,
                    new_gw = ?gw.gateway,
                    "physical NIC/gateway changed; migrating Linux exit bypass routes"
                );
                if !self.owned_bypass_routes.is_empty() {
                    let old_dev = self.installed_phys_dev.as_deref().unwrap_or("");
                    let old_gw = self.installed_phys_gw.as_deref();
                    let cleanup = linux_bypass_batch_commands(
                        &[],
                        &self.owned_bypass_routes,
                        old_gw,
                        old_dev,
                    );
                    let _ = Self::run_ip_batch(&cleanup);
                    self.owned_bypass_routes.clear();
                }
                self.covered_bypass_routes.clear();
                self.installed_phys_dev = None;
                self.installed_phys_gw = None;
            }
            // Dropping the physical link makes the kernel flush every route through it while
            // `covered_bypass_routes` still lists them all. One owned route tells whether the set
            // survived; if not, forget only what the table really lost. Clearing the lists instead
            // disowns the survivors, and a later teardown leaves them behind.
            if self
                .owned_bypass_routes
                .first()
                .is_some_and(|probe| !Self::linux_route_present(*probe))
            {
                let existing = Self::linux_existing_route_keys();
                if !existing.is_empty() {
                    let owned = self.owned_bypass_routes.len();
                    let lost = retain_present_routes(
                        &mut self.owned_bypass_routes,
                        &mut self.covered_bypass_routes,
                        &existing,
                    );
                    tracing::warn!(
                        "physical link dropped {lost} of {owned} exit bypass routes; re-creating them"
                    );
                }
            }
            let desired = compute_desired_bypass_routes(bypass_policy, pinned_underlay_ips);
            let (add, remove) =
                diff_bypass_routes(&self.covered_bypass_routes, &desired, &self.owned_bypass_routes);
            let existing = Self::linux_existing_route_keys();
            let mut already_present = Vec::new();
            let mut to_create = Vec::new();
            for r in add {
                if existing.contains(&r) {
                    already_present.push(r);
                } else {
                    to_create.push(r);
                }
            }
            let batch = linux_bypass_batch_commands(
                &to_create,
                &remove,
                gw.gateway.as_deref(),
                &gw.device,
            );
            let _batch_res = Self::run_ip_batch(&batch);
            let after = Self::linux_existing_route_keys();
            let mut created = Vec::new();
            for r in to_create {
                if after.contains(&r) {
                    created.push(r);
                }
            }
            let removed_set: HashSet<Ipv4Cidr> = remove.into_iter().collect();
            self.owned_bypass_routes
                .retain(|r| !removed_set.contains(r));
            self.owned_bypass_routes.extend(created.iter().copied());
            self.owned_bypass_routes.sort_unstable();
            self.owned_bypass_routes.dedup();
            self.installed_phys_dev = Some(gw.device.clone());
            self.installed_phys_gw = gw.gateway.clone();

            let desired_set: HashSet<Ipv4Cidr> = desired.iter().copied().collect();
            self.covered_bypass_routes
                .retain(|r| desired_set.contains(r) && !removed_set.contains(r));
            self.covered_bypass_routes.extend(created);
            self.covered_bypass_routes.extend(already_present);
            self.covered_bypass_routes.sort_unstable();
            self.covered_bypass_routes.dedup();

            // Install split default routes ONLY after underlay & bypass routes are in place!
            // A teardown that outlived its runtime may have removed them since, so the routing
            // table wins over the flag.
            let split_present = self.split_routes_installed
                && Self::linux_route_present(
                    "0.0.0.0/1".parse::<Ipv4Cidr>().expect("valid split route"),
                );
            if !split_present {
                let split_cmds = format!(
                    "route replace 0.0.0.0/1 dev {}\nroute replace 128.0.0.0/1 dev {}\n",
                    self.tun_device, self.tun_device
                );
                match Self::run_ip_batch(&split_cmds) {
                    Ok(()) => {
                        self.split_routes_installed = true;
                        self.state.tun_exit_active = true;
                    }
                    Err(e) => {
                        self.state.last_error = Some(format!("安装 TUN 出口默认路由失败: {e}"));
                        self.state.tun_exit_active = false;
                    }
                }
            } else {
                self.state.tun_exit_active = true;
            }
        } else {
            self.clear_linux_client_exit();
        }

        // 3. Remote SD-WAN Subnet Routes (automatically skipping any CIDR overlapping local LAN NICs).
        self.reconcile_linux_subnet_routes(desired_remote_subnets);
    }

    fn reconcile_linux_subnet_routes(&mut self, desired_remote_subnets: &[Ipv4Cidr]) {
        let local_subnets = detect_local_physical_subnets(&self.tun_device);
        let safe_desired = filter_non_conflicting_subnets(desired_remote_subnets, &local_subnets);
        let desired_set: HashSet<Ipv4Cidr> = safe_desired.iter().copied().collect();
        let owned_set: HashSet<Ipv4Cidr> = self.owned_subnet_routes.iter().copied().collect();
        let present_on_tun = Self::linux_existing_dev_route_keys(&self.tun_device);

        let to_remove: Vec<Ipv4Cidr> = self
            .owned_subnet_routes
            .iter()
            .copied()
            .filter(|r| !desired_set.contains(r))
            .collect();
        // Verify actual kernel presence on `self.tun_device` so routes flushed by an interface
        // bounce or external teardown are automatically re-installed.
        let to_add: Vec<Ipv4Cidr> = safe_desired
            .iter()
            .copied()
            .filter(|r| !owned_set.contains(r) || !present_on_tun.contains(r))
            .collect();

        let mut batch = String::new();
        for r in &to_remove {
            batch.push_str(&format!("route del {r} dev {}\n", self.tun_device));
        }
        for r in &to_add {
            batch.push_str(&format!("route replace {r} dev {}\n", self.tun_device));
        }
        if !batch.is_empty() {
            if let Err(e) = Self::run_ip_batch(&batch) {
                if self.state.last_error.is_none() {
                    self.state.last_error = Some(format!("更新 SD-WAN 子网路由失败: {e}"));
                }
            }
        }
        let after_on_tun = Self::linux_existing_dev_route_keys(&self.tun_device);
        let removed_set: HashSet<Ipv4Cidr> = to_remove.into_iter().collect();
        self.owned_subnet_routes
            .retain(|r| !removed_set.contains(r) && after_on_tun.contains(r));
        for r in to_add {
            if after_on_tun.contains(&r) {
                self.owned_subnet_routes.push(r);
            }
        }
        self.owned_subnet_routes.sort_unstable();
        self.owned_subnet_routes.dedup();
    }

    fn clear_linux_subnet_routes(&mut self) {
        if !self.owned_subnet_routes.is_empty() {
            let mut batch = String::new();
            for r in self.owned_subnet_routes.drain(..) {
                batch.push_str(&format!("route del {r} dev {}\n", self.tun_device));
            }
            let _ = Self::run_ip_batch(&batch);
        }
    }

    fn clear_linux_client_exit(&mut self) {
        if self.split_routes_installed {
            let split_del = format!(
                "route del 0.0.0.0/1 dev {}\nroute del 128.0.0.0/1 dev {}\n",
                self.tun_device, self.tun_device
            );
            let _ = Self::run_ip_batch(&split_del);
            self.split_routes_installed = false;
        }
        if !self.owned_bypass_routes.is_empty() {
            let old_dev = self.installed_phys_dev.as_deref().unwrap_or("");
            let old_gw = self.installed_phys_gw.as_deref();
            let batch =
                linux_bypass_batch_commands(&[], &self.owned_bypass_routes, old_gw, old_dev);
            let _ = Self::run_ip_batch(&batch);
            self.owned_bypass_routes.clear();
        }
        self.covered_bypass_routes.clear();
        self.installed_phys_dev = None;
        self.installed_phys_gw = None;
        self.state.tun_exit_active = false;
    }

    fn ensure_linux_exit_server_nat(&mut self) -> Result<(), String> {
        let forward_path = "/proc/sys/net/ipv4/ip_forward";
        let current = std::fs::read_to_string(forward_path).ok();
        if current.as_deref().map(str::trim) != Some("1") {
            std::fs::write(forward_path, "1\n").map_err(|e| {
                format!(
                    "开启 net.ipv4.ip_forward=1 失败（请提前 sysctl -w net.ipv4.ip_forward=1 或以 root 运行）: {e}"
                )
            })?;
            if self.previous_ip_forward.is_none() {
                self.previous_ip_forward = current;
            }
        }

        let desired_rules: Vec<(&str, Vec<String>, bool)> = vec![
            (
                "filter",
                vec![
                    "FORWARD".into(),
                    "-i".into(),
                    self.tun_device.clone(),
                    "-j".into(),
                    "ACCEPT".into(),
                ],
                true,
            ),
            (
                "filter",
                vec![
                    "FORWARD".into(),
                    "-o".into(),
                    self.tun_device.clone(),
                    "-m".into(),
                    "conntrack".into(),
                    "--ctstate".into(),
                    "ESTABLISHED,RELATED".into(),
                    "-j".into(),
                    "ACCEPT".into(),
                ],
                true,
            ),
            (
                "nat",
                vec![
                    "POSTROUTING".into(),
                    "-s".into(),
                    self.overlay_cidr.to_string(),
                    "!".into(),
                    "-o".into(),
                    self.tun_device.clone(),
                    "-j".into(),
                    "MASQUERADE".into(),
                ],
                false,
            ),
        ];

        for (table, rule, insert_first) in desired_rules {
            let check = std::process::Command::new("iptables")
                .args(["-t", table, "-C"])
                .args(&rule)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if matches!(check, Ok(s) if s.success()) {
                continue;
            }
            let out = if insert_first {
                let (chain, rest) = rule.split_first().unwrap();
                std::process::Command::new("iptables")
                    .args(["-t", table, "-I", chain, "1"])
                    .args(rest)
                    .output()
            } else {
                std::process::Command::new("iptables")
                    .args(["-t", table, "-A"])
                    .args(&rule)
                    .output()
            }
            .map_err(|e| format!("执行 iptables 失败: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "安装出口 NAT/FORWARD iptables 规则失败: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            self.owned_iptables_rules.push((table.to_string(), rule));
        }

        // Install return-path policy rule so NAT reply packets targeting `self.overlay_cidr` always
        // route back into `moralink0`, even if an upstream VPN (e.g. WireGuard, Clash)
        // has its own `iif`-based policy routing rule!
        if !self.return_policy_installed {
            let _ = Self::run_ip_batch(&linux_return_policy_commands(
                &self.tun_device,
                self.overlay_cidr,
            ));
            self.return_policy_installed = true;
        }

        self.state.nat_active = true;
        Ok(())
    }

    fn clear_linux_exit_server_nat(&mut self) {
        if self.return_policy_installed {
            let _ = Self::run_ip_batch(&linux_return_policy_teardown(self.overlay_cidr));
            self.return_policy_installed = false;
        }
        for (table, rule) in self.owned_iptables_rules.drain(..).rev() {
            let _ = std::process::Command::new("iptables")
                .args(["-t", &table, "-D"])
                .args(&rule)
                .status();
        }
        if let Some(prev) = self.previous_ip_forward.take() {
            let _ = std::fs::write("/proc/sys/net/ipv4/ip_forward", prev);
        }
        self.state.nat_active = false;
    }

    fn ensure_linux_forward_policy(
        &mut self,
        gateway: Option<&str>,
        phys_dev: &str,
    ) -> Result<(), String> {
        let cmds = linux_forward_policy_commands(
            gateway,
            phys_dev,
            &self.tun_device,
            self.overlay_cidr,
        );
        let res = Self::run_ip_batch(&cmds);
        // Verify rule presence even if `rule del` emitted a harmless error under `-force`.
        let present = std::process::Command::new("ip")
            .args(["rule", "show"])
            .output()
            .ok()
            .is_some_and(|out| {
                let prio = MORALINK_FORWARD_PRIORITY.to_string();
                let tbl = MORALINK_FORWARD_TABLE.to_string();
                String::from_utf8_lossy(&out.stdout).lines().any(|line| {
                    let has_prio = line
                        .split(':')
                        .next()
                        .is_some_and(|h| h.trim() == prio);
                    let tokens: Vec<&str> = line.split_whitespace().collect();
                    let has_iif = tokens
                        .windows(2)
                        .any(|w| w[0] == "iif" && w[1] == self.tun_device);
                    let has_tbl = tokens
                        .windows(2)
                        .any(|w| w[0] == "lookup" && w[1] == tbl);
                    has_prio && has_iif && has_tbl
                })
            });
        if present {
            self.forward_policy_installed = true;
            self.state.forward_policy_active = true;
            Ok(())
        } else {
            self.state.forward_policy_active = false;
            Err(res.err().unwrap_or_else(|| "安装防环路策略路由失败".into()))
        }
    }

    fn clear_linux_forward_policy(&mut self) {
        if self.forward_policy_installed {
            let _ = Self::run_ip_batch(&linux_forward_policy_teardown(&self.tun_device));
            self.forward_policy_installed = false;
        }
        self.state.forward_policy_active = false;
    }
}

// ================================ WINDOWS IMPLEMENTATION ================================

#[cfg(any(test, target_os = "windows"))]
pub(crate) fn windows_client_exit_install_script(tun_idx: u32) -> String {
    format!(
        "interface ipv4 set interface interface={tun_idx} metric=3 store=active\r\n\
         interface ipv4 set dnsservers name={tun_idx} source=static address=100.100.100.53 register=none validate=no\r\n\
         interface ipv4 add dnsservers name={tun_idx} address=100.100.100.54 index=2 validate=no\r\n\
         interface ipv4 add route prefix=100.100.100.53/32 interface={tun_idx} metric=1 store=active\r\n\
         interface ipv4 add route prefix=100.100.100.54/32 interface={tun_idx} metric=1 store=active\r\n\
         interface ipv4 add route prefix=0.0.0.0/1 interface={tun_idx} metric=5 store=active\r\n\
         interface ipv4 add route prefix=128.0.0.0/1 interface={tun_idx} metric=5 store=active\r\n"
    )
}

#[cfg(any(test, target_os = "windows"))]
pub(crate) fn windows_client_exit_teardown_script(tun_idx: u32) -> String {
    format!(
        "interface ipv4 delete route prefix=0.0.0.0/1 interface={tun_idx} store=active\r\n\
         interface ipv4 delete route prefix=128.0.0.0/1 interface={tun_idx} store=active\r\n\
         interface ipv4 delete route prefix=100.100.100.53/32 interface={tun_idx} store=active\r\n\
         interface ipv4 delete route prefix=100.100.100.54/32 interface={tun_idx} store=active\r\n\
         interface ipv4 delete dnsservers name={tun_idx} address=all validate=no\r\n"
    )
}

#[cfg(target_os = "windows")]
mod win_routes {
    use super::*;
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibIpForwardRow {
        dw_forward_dest: u32,
        dw_forward_mask: u32,
        dw_forward_policy: u32,
        dw_forward_next_hop: u32,
        dw_forward_if_index: u32,
        dw_forward_type: u32,
        dw_forward_proto: u32,
        dw_forward_age: u32,
        dw_forward_next_hop_as: u32,
        dw_forward_metric1: u32,
        dw_forward_metric2: u32,
        dw_forward_metric3: u32,
        dw_forward_metric4: u32,
        dw_forward_metric5: u32,
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetIpForwardTable(table: *mut u8, size: *mut u32, order: i32) -> u32;
        fn ConvertInterfaceAliasToLuid(alias: *const u16, luid: *mut u64) -> u32;
        fn ConvertInterfaceLuidToIndex(luid: *const u64, index: *mut u32) -> u32;
    }

    pub(super) fn lookup_interface_index(alias: &str) -> Option<u32> {
        let wide: Vec<u16> = alias.encode_utf16().chain(Some(0)).collect();
        let mut luid = 0u64;
        let rc = unsafe { ConvertInterfaceAliasToLuid(wide.as_ptr(), &mut luid) };
        if rc != 0 {
            return None;
        }
        let mut idx = 0u32;
        let rc = unsafe { ConvertInterfaceLuidToIndex(&luid, &mut idx) };
        if rc == 0 && idx > 0 { Some(idx) } else { None }
    }

    fn read_forward_rows() -> Result<Vec<MibIpForwardRow>, String> {
        let mut size = 0u32;
        unsafe { GetIpForwardTable(std::ptr::null_mut(), &mut size, 0) };
        if size == 0 {
            return Err("GetIpForwardTable 返回空表".into());
        }
        let mut buf = vec![0u8; size as usize + 4096];
        let mut cap = buf.len() as u32;
        let rc = unsafe { GetIpForwardTable(buf.as_mut_ptr(), &mut cap, 0) };
        if rc != 0 {
            return Err(format!("GetIpForwardTable 失败: error={rc}"));
        }
        if buf.len() < 4 {
            return Ok(Vec::new());
        }
        let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let row_size = std::mem::size_of::<MibIpForwardRow>();
        let max_count = (buf.len().saturating_sub(4)) / row_size;
        let actual = count.min(max_count);
        let ptr = unsafe { buf.as_ptr().add(4) as *const MibIpForwardRow };
        let slice = unsafe { std::slice::from_raw_parts(ptr, actual) };
        Ok(slice.to_vec())
    }

    fn dotted_ne(v: u32) -> String {
        let b = v.to_ne_bytes();
        format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
    }

    pub(super) fn discover_physical_gateway(tun_ifindex: u32) -> Result<(u32, String), String> {
        let rows = read_forward_rows()?;
        let best = rows
            .iter()
            .filter(|r| {
                r.dw_forward_dest == 0
                    && r.dw_forward_mask == 0
                    && r.dw_forward_next_hop != 0
                    && r.dw_forward_if_index != 0
                    && r.dw_forward_if_index != tun_ifindex
            })
            .min_by_key(|r| (r.dw_forward_metric1, r.dw_forward_if_index))
            .ok_or_else(|| "Windows 未检测到可用的物理默认网卡网关".to_string())?;
        Ok((best.dw_forward_if_index, dotted_ne(best.dw_forward_next_hop)))
    }

    pub(super) fn local_direct_subnets(tun_device: &str) -> Vec<Ipv4Cidr> {
        let tun_idx = lookup_interface_index(tun_device).unwrap_or(0);
        let Ok(rows) = read_forward_rows() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for r in rows {
            // MIB_IPROUTE_TYPE_DIRECT = 3 (directly connected on-link LAN subnet)
            if r.dw_forward_type != 3 || (tun_idx != 0 && r.dw_forward_if_index == tun_idx) {
                continue;
            }
            let mask_host = u32::from_be_bytes(r.dw_forward_mask.to_ne_bytes());
            let pfx = mask_host.leading_ones();
            if !(8..=30).contains(&pfx) || mask_host != (u32::MAX << (32 - pfx)) {
                continue;
            }
            let dest_host = u32::from_be_bytes(r.dw_forward_dest.to_ne_bytes());
            let Ok(cidr) = Ipv4Cidr::new(Ipv4Addr::from(dest_host), pfx as u8) else {
                continue;
            };
            let [a, b, _, _] = cidr.network.octets();
            if a == 0
                || a == 127
                || (a == 169 && b == 254)
                || (a == 100 && (64..=127).contains(&b))
                || a >= 224
            {
                continue;
            }
            if !out.contains(&cidr) {
                out.push(cidr);
            }
        }
        out.sort_unstable();
        out
    }

    pub(super) fn existing_route_cidrs() -> HashSet<Ipv4Cidr> {
        let Ok(rows) = read_forward_rows() else {
            return HashSet::new();
        };
        let mut out = HashSet::new();
        for r in rows {
            let mask_host = u32::from_be_bytes(r.dw_forward_mask.to_ne_bytes());
            if mask_host == 0 {
                continue;
            }
            let pfx = mask_host.leading_ones();
            if !(2..=32).contains(&pfx) || mask_host != (u32::MAX << (32 - pfx)) {
                continue;
            }
            let dest_host = u32::from_be_bytes(r.dw_forward_dest.to_ne_bytes());
            if let Ok(c) = Ipv4Cidr::new(Ipv4Addr::from(dest_host), pfx as u8) {
                out.insert(c);
            }
        }
        out
    }

    pub(super) fn has_split_routes(tun_idx: u32) -> bool {
        let Ok(rows) = read_forward_rows() else {
            return false;
        };
        let mut has_low = false;
        let mut has_high = false;
        for r in rows {
            if r.dw_forward_if_index != tun_idx {
                continue;
            }
            let dest_host = u32::from_be_bytes(r.dw_forward_dest.to_ne_bytes());
            let mask_host = u32::from_be_bytes(r.dw_forward_mask.to_ne_bytes());
            if dest_host == 0 && mask_host == 0x8000_0000 {
                has_low = true;
            } else if dest_host == 0x8000_0000 && mask_host == 0x8000_0000 {
                has_high = true;
            }
        }
        has_low && has_high
    }

    pub(super) fn flush_dns_cache() {
        let _ = Command::new("ipconfig")
            .arg("/flushdns")
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub(super) fn run_netsh_script(script: &str) -> Result<(), String> {
        if script.trim().is_empty() {
            return Ok(());
        }
        let mut child = Command::new("netsh")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动 netsh 失败: {e}"))?;
        let bytes = script.as_bytes().to_vec();
        let writer = child.stdin.take().map(|mut stdin| {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            })
        });
        let out = child
            .wait_with_output()
            .map_err(|e| format!("等待 netsh 失败: {e}"))?;
        if let Some(handle) = writer {
            let _ = handle.join();
        }
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

#[cfg(target_os = "windows")]
impl OsExitManager {
    fn reconcile_windows(
        &mut self,
        client_exit_enabled: bool,
        advertise_exit: bool,
        _advertise_subnets: bool,
        desired_remote_subnets: &[Ipv4Cidr],
        bypass_policy: &ExitBypassPolicy,
        pinned_underlay_ips: &[Ipv4Addr],
    ) {
        // Windows does not use kernel ICS/RRAS L3 NAT; both Ch2 proxy exit and Ch3 L3 TUN
        // exit/subnet forwarding run purely in userspace without requiring admin privileges.
        self.state.nat_active = false;
        self.state.forward_policy_active = false;
        if advertise_exit && !client_exit_enabled {
            // Userspace L3 NAT + Ch2 proxy exit run automatically without OS kernel NAT.
        }
        if !client_exit_enabled {
            self.clear_windows_client_exit();
            self.reconcile_windows_subnet_routes(desired_remote_subnets);
            return;
        }
        let Some(tun_idx) = win_routes::lookup_interface_index(&self.tun_device) else {
            self.clear_windows_client_exit();
            self.win_tun_ifindex = None;
            self.state.tun_exit_active = false;
            self.state.last_error = Some(format!(
                "未找到 Windows Wintun 网卡 {}（请以管理员权限并使用 --tun 启动，或直接使用免管理员代理出口）",
                self.tun_device
            ));
            return;
        };
        self.win_tun_ifindex = Some(tun_idx);
        let (phys_idx, phys_gw) = match win_routes::discover_physical_gateway(tun_idx) {
            Ok(v) => v,
            Err(e) => {
                self.state.last_error = Some(e);
                self.clear_windows_client_exit();
                self.reconcile_windows_subnet_routes(desired_remote_subnets);
                return;
            }
        };
        // If Windows switched physical NIC or default gateway (e.g. Ethernet <-> Wi-Fi), clean up
        // bypass routes installed on the old physical NIC so they are cleanly reinstalled on the new one.
        let phys_changed = self.installed_win_phys_ifindex.is_some_and(|prev_idx| {
            prev_idx != phys_idx
                || self.installed_win_phys_gw.as_deref() != Some(phys_gw.as_str())
        });
        if phys_changed {
            tracing::info!(
                old_ifindex = ?self.installed_win_phys_ifindex,
                old_gw = ?self.installed_win_phys_gw,
                new_ifindex = phys_idx,
                new_gw = %phys_gw,
                "Windows physical NIC/gateway changed; migrating exit bypass routes"
            );
            if !self.owned_bypass_routes.is_empty()
                && let Some(old_idx) = self.installed_win_phys_ifindex
            {
                let mut cleanup = String::new();
                for r in self.owned_bypass_routes.drain(..) {
                    cleanup.push_str(&format!(
                        "interface ipv4 delete route prefix={r} interface={old_idx} store=active\r\n"
                    ));
                }
                let _ = win_routes::run_netsh_script(&cleanup);
            } else {
                self.owned_bypass_routes.clear();
            }
            self.covered_bypass_routes.clear();
            self.installed_win_phys_ifindex = None;
            self.installed_win_phys_gw = None;
        }
        self.win_phys_ifindex = Some(phys_idx);
        self.state.physical_dev = Some(format!("if#{phys_idx}"));
        self.state.physical_gw = Some(phys_gw.clone());

        let existing = win_routes::existing_route_cidrs();
        if self
            .owned_bypass_routes
            .first()
            .is_some_and(|probe| !existing.contains(probe))
            && !existing.is_empty()
        {
            let owned = self.owned_bypass_routes.len();
            let lost = retain_present_routes(
                &mut self.owned_bypass_routes,
                &mut self.covered_bypass_routes,
                &existing,
            );
            tracing::warn!(
                "Windows physical link dropped {lost} of {owned} exit bypass routes; re-creating them"
            );
        }

        let desired = compute_desired_bypass_routes(bypass_policy, pinned_underlay_ips);
        let (add, remove) =
            diff_bypass_routes(&self.covered_bypass_routes, &desired, &self.owned_bypass_routes);
        let mut script = String::new();
        for r in &remove {
            script.push_str(&format!(
                "interface ipv4 delete route prefix={r} interface={phys_idx} store=active\r\n"
            ));
        }
        let mut already_present = Vec::new();
        let mut to_create = Vec::new();
        for r in add {
            if existing.contains(&r) {
                already_present.push(r);
            } else {
                script.push_str(&format!(
                    "interface ipv4 add route prefix={r} interface={phys_idx} nexthop={phys_gw} metric=1 store=active\r\n"
                ));
                to_create.push(r);
            }
        }
        let _ = win_routes::run_netsh_script(&script);
        let after = win_routes::existing_route_cidrs();
        let created: Vec<Ipv4Cidr> = to_create
            .into_iter()
            .filter(|r| after.contains(r))
            .collect();
        let removed_set: HashSet<Ipv4Cidr> = remove.into_iter().collect();
        self.owned_bypass_routes
            .retain(|r| !removed_set.contains(r));
        self.owned_bypass_routes.extend(created.iter().copied());
        self.owned_bypass_routes.sort_unstable();
        self.owned_bypass_routes.dedup();
        self.installed_win_phys_ifindex = Some(phys_idx);
        self.installed_win_phys_gw = Some(phys_gw);

        let desired_set: HashSet<Ipv4Cidr> = desired.iter().copied().collect();
        self.covered_bypass_routes
            .retain(|r| desired_set.contains(r) && !removed_set.contains(r));
        self.covered_bypass_routes.extend(created);
        self.covered_bypass_routes.extend(already_present);
        self.covered_bypass_routes.sort_unstable();
        self.covered_bypass_routes.dedup();

        // Always re-verify split routes in the kernel table on reconcile so externally dropped
        // split routes are restored automatically.
        let split_present = self.split_routes_installed && win_routes::has_split_routes(tun_idx);
        if !split_present {
            let split = windows_client_exit_install_script(tun_idx);
            let res = win_routes::run_netsh_script(&split);
            if win_routes::has_split_routes(tun_idx) {
                self.split_routes_installed = true;
                self.state.tun_exit_active = true;
                win_routes::flush_dns_cache();
            } else {
                // Immediately roll back partially applied DNS / split routes so Windows never
                // stays stuck pointing DNS at 100.100.100.53 without active split routes.
                let _ = win_routes::run_netsh_script(&windows_client_exit_teardown_script(tun_idx));
                win_routes::flush_dns_cache();
                self.split_routes_installed = false;
                self.state.tun_exit_active = false;
                self.state.last_error = Some(match res {
                    Err(e) if !e.is_empty() => format!("安装 Windows TUN 出口路由失败: {e}"),
                    _ => format!("安装 Windows TUN 出口路由失败（网卡 index={tun_idx}）"),
                });
            }
        } else {
            self.state.tun_exit_active = true;
        }
        self.reconcile_windows_subnet_routes(desired_remote_subnets);
    }

    fn reconcile_windows_subnet_routes(&mut self, desired_remote_subnets: &[Ipv4Cidr]) {
        let Some(tun_idx) = self
            .win_tun_ifindex
            .or_else(|| win_routes::lookup_interface_index(&self.tun_device))
        else {
            return;
        };
        self.win_tun_ifindex = Some(tun_idx);
        let local_subnets = win_routes::local_direct_subnets(&self.tun_device);
        let safe_desired = filter_non_conflicting_subnets(desired_remote_subnets, &local_subnets);
        let desired_set: HashSet<Ipv4Cidr> = safe_desired.iter().copied().collect();
        let owned_set: HashSet<Ipv4Cidr> = self.owned_subnet_routes.iter().copied().collect();

        let to_remove: Vec<Ipv4Cidr> = self
            .owned_subnet_routes
            .iter()
            .copied()
            .filter(|r| !desired_set.contains(r))
            .collect();
        let to_add: Vec<Ipv4Cidr> = safe_desired
            .iter()
            .copied()
            .filter(|r| !owned_set.contains(r))
            .collect();

        let mut script = String::new();
        for r in &to_remove {
            script.push_str(&format!(
                "interface ipv4 delete route prefix={r} interface={tun_idx} store=active\r\n"
            ));
        }
        for r in &to_add {
            script.push_str(&format!(
                "interface ipv4 add route prefix={r} interface={tun_idx} metric=10 store=active\r\n"
            ));
        }
        let _ = win_routes::run_netsh_script(&script);
        let after = win_routes::existing_route_cidrs();
        let removed_set: HashSet<Ipv4Cidr> = to_remove.into_iter().collect();
        self.owned_subnet_routes.retain(|r| !removed_set.contains(r));
        for r in to_add {
            if after.contains(&r) {
                self.owned_subnet_routes.push(r);
            }
        }
        self.owned_subnet_routes.sort_unstable();
        self.owned_subnet_routes.dedup();
    }

    fn clear_windows_subnet_routes(&mut self) {
        if !self.owned_subnet_routes.is_empty()
            && let Some(tun_idx) = self.win_tun_ifindex
        {
            let mut script = String::new();
            for r in self.owned_subnet_routes.drain(..) {
                script.push_str(&format!(
                    "interface ipv4 delete route prefix={r} interface={tun_idx} store=active\r\n"
                ));
            }
            let _ = win_routes::run_netsh_script(&script);
        } else {
            self.owned_subnet_routes.clear();
        }
    }

    fn clear_windows_client_exit(&mut self) {
        let mut script = String::new();
        let had_split = self.split_routes_installed;
        if self.split_routes_installed
            && let Some(tun_idx) = self.win_tun_ifindex
        {
            script.push_str(&windows_client_exit_teardown_script(tun_idx));
        }
        self.split_routes_installed = false;
        let phys_idx_opt = self.installed_win_phys_ifindex.or(self.win_phys_ifindex);
        if !self.owned_bypass_routes.is_empty()
            && let Some(phys_idx) = phys_idx_opt
        {
            for r in self.owned_bypass_routes.drain(..) {
                script.push_str(&format!(
                    "interface ipv4 delete route prefix={r} interface={phys_idx} store=active\r\n"
                ));
            }
        } else {
            self.owned_bypass_routes.clear();
        }
        let _ = win_routes::run_netsh_script(&script);
        if had_split {
            win_routes::flush_dns_cache();
        }
        self.covered_bypass_routes.clear();
        self.installed_win_phys_ifindex = None;
        self.installed_win_phys_gw = None;
        self.state.tun_exit_active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    #[test]
    fn ip_batch_survives_thousands_of_failing_commands() {
        // Tearing an exit down after a link flap deletes thousands of routes the kernel already
        // flushed. Their error flood must come back as a bounded message, not wedge the caller.
        let has_ip = std::process::Command::new("ip")
            .args(["-Version"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok();
        if !has_ip {
            return;
        }
        let commands: String = (0..6226)
            .map(|i| format!("route del 198.18.{}/32 via 192.168.31.1 dev wlan0\n", octets(i)))
            .collect();
        let started = std::time::Instant::now();
        let err = OsExitManager::run_ip_batch(&commands).expect_err("routes that do not exist");
        assert!(
            started.elapsed() < OsExitManager::IP_BATCH_DEADLINE,
            "batch took {:?}",
            started.elapsed()
        );
        assert!(err.contains("Command failed"), "unexpected stderr: {err}");
        assert!(
            err.len() <= 2 * OsExitManager::IP_BATCH_STDERR_KEEP,
            "stderr was not truncated: {err}"
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    #[test]
    fn ip_batch_reports_the_first_parse_error_of_an_abandoned_batch() {
        // `ip` gives up on a line it cannot parse; the caller must still reap it and see why.
        // The bad prefix must be numeric: a non-numeric token makes `ip` try a DNS lookup.
        let has_ip = std::process::Command::new("ip")
            .args(["-Version"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok();
        if !has_ip {
            return;
        }
        let commands: String = "route replace 198.18.256.1/32 dev moralink0\n".to_string()
            + &"route replace 198.18.0.1/32 dev moralink0\n".repeat(3000);
        let err = OsExitManager::run_ip_batch(&commands).expect_err("unparseable command");
        assert!(!err.contains("Broken pipe"), "child was not reaped: {err}");
    }

    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    fn octets(i: usize) -> String {
        format!("{}.{}", i / 256, i % 256)
    }

    #[test]
    fn subnet_conflict_filter_skips_overlapping_local_physical_lans() {
        let addr_out = "\
1: lo    inet 127.0.0.1/8 scope host lo
2: enp6s0    inet 192.168.31.110/24 brd 192.168.31.255 scope global enp6s0
3: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0
4: moralink0    inet 100.64.0.1/10 scope global moralink0
";
        let local = parse_linux_local_subnets(addr_out, "moralink0");
        assert_eq!(local, vec!["192.168.31.0/24".parse::<Ipv4Cidr>().unwrap()]);

        let desired: Vec<Ipv4Cidr> = vec![
            "192.168.31.0/24".parse().unwrap(),   // overlaps local enp6s0 -> MUST skip
            "192.168.31.128/25".parse().unwrap(), // sub-prefix of local -> MUST skip
            "10.20.0.0/16".parse().unwrap(),      // remote office LAN -> KEEP
            "127.0.0.0/8".parse().unwrap(),       // loopback -> MUST skip
            "100.64.0.0/10".parse().unwrap(),     // overlay CGNAT -> MUST skip
        ];
        let safe = filter_non_conflicting_subnets(&desired, &local);
        assert_eq!(safe, vec!["10.20.0.0/16".parse::<Ipv4Cidr>().unwrap()]);
    }

    #[test]
    fn physical_gateway_selection_ignores_tunnel_devices() {
        let output = "\
default dev astmora-tun scope link
default dev moralink0 scope link
default via 192.168.31.1 dev wlan0 proto dhcp metric 600
default via 192.168.31.1 dev enp6s0 proto dhcp metric 100
";
        let mut routes = parse_linux_default_routes(output);
        routes[2].wireless = true;
        let selected = select_linux_physical_gateway(&routes, "moralink0").unwrap();
        assert_eq!(selected.device, "enp6s0");
        assert_eq!(selected.gateway.as_deref(), Some("192.168.31.1"));
    }

    #[test]
    fn forward_policy_uses_distinct_table_and_priority() {
        let overlay: Ipv4Cidr = "10.123.45.0/24".parse().unwrap();
        let cmds =
            linux_forward_policy_commands(Some("192.168.31.1"), "enp6s0", "moralink0", overlay);
        assert!(cmds.contains("route replace 10.123.45.0/24 dev moralink0 table 23191"));
        assert!(cmds.contains("route replace default via 192.168.31.1 dev enp6s0 table 23191"));
        assert!(cmds.contains("rule add priority 9009 iif moralink0 lookup main suppress_prefixlength 1"));
        assert!(cmds.contains("rule add priority 9011 iif moralink0 lookup 23191"));
        let td = linux_forward_policy_teardown("moralink0");
        assert!(td.contains("rule del priority 9009 iif moralink0 lookup main suppress_prefixlength 1"));
        assert!(td.contains("rule del priority 9011 iif moralink0 lookup 23191"));
        assert!(td.contains("route flush table 23191"));

        let ret = linux_return_policy_commands("moralink0", overlay);
        assert!(ret.contains("route replace 10.123.45.0/24 dev moralink0 table 23192"));
        assert!(ret.contains("rule add priority 8900 to 10.123.45.0/24 lookup 23192"));
        let ret_td = linux_return_policy_teardown(overlay);
        assert!(ret_td.contains("rule del priority 8900 to 10.123.45.0/24 lookup 23192"));
        assert!(ret_td.contains("route flush table 23192"));
    }

    #[test]
    fn desired_bypass_routes_always_pin_underlay_and_respect_flags() {
        let policy = ExitBypassPolicy {
            bypass_lan: true,
            bypass_china_ips: true,
            exclude_routes: vec!["203.0.114.0/24".parse().unwrap()],
        };
        let pinned = vec![
            Ipv4Addr::new(144, 225, 124, 184),
            Ipv4Addr::new(10, 123, 45, 184),
            Ipv4Addr::new(192, 168, 31, 1),
        ];
        let routes = compute_desired_bypass_routes(&policy, &pinned);
        assert!(routes.contains(&Ipv4Cidr::host(Ipv4Addr::new(144, 225, 124, 184))));
        assert!(
            !routes.contains(&Ipv4Cidr::host(Ipv4Addr::new(10, 123, 45, 184))),
            "private overlay IPs must NOT be pinned as /32 via physical gateway"
        );
        assert!(routes.contains(&"192.168.0.0/16".parse().unwrap()));
        assert!(routes.contains(&"203.0.114.0/24".parse().unwrap()));
        assert!(routes.len() > 1000, "geoip:cn routes should be included");

        let no_cn = ExitBypassPolicy {
            bypass_lan: false,
            bypass_china_ips: false,
            exclude_routes: vec![],
        };
        let routes_min = compute_desired_bypass_routes(&no_cn, &pinned);
        assert_eq!(
            routes_min,
            vec![Ipv4Cidr::host(Ipv4Addr::new(144, 225, 124, 184))]
        );
    }

    #[test]
    fn diff_bypass_routes_never_removes_preexisting_non_owned_routes() {
        let r1: Ipv4Cidr = "192.168.0.0/16".parse().unwrap();
        let r2: Ipv4Cidr = "203.0.114.0/24".parse().unwrap();
        let r3: Ipv4Cidr = "198.51.101.0/24".parse().unwrap();
        // r1 was pre-existing (covered, not owned); r2 was owned by us.
        let (add, remove) = diff_bypass_routes(&[r1, r2], &[r3], &[r2]);
        assert_eq!(add, vec![r3]);
        assert_eq!(remove, vec![r2]);
        assert!(!remove.contains(&r1));
    }

    #[test]
    fn recovering_from_a_link_flush_keeps_the_survivors_owned() {
        let a: Ipv4Cidr = "1.0.1.0/24".parse().unwrap();
        let b: Ipv4Cidr = "1.0.2.0/23".parse().unwrap();
        let preexisting: Ipv4Cidr = "192.168.0.0/16".parse().unwrap();
        let gone: Ipv4Cidr = "1.0.8.0/24".parse().unwrap();
        let mut owned = vec![a, b, gone];
        let mut covered = vec![a, b, preexisting, gone];
        // The kernel dropped `gone`; everything else is still in the table.
        let lost = retain_present_routes(
            &mut owned,
            &mut covered,
            &[a, b, preexisting].into_iter().collect(),
        );
        assert_eq!(lost, 1);
        // The survivors keep their owner, so a later teardown removes them again.
        assert_eq!(owned, vec![a, b]);
        assert_eq!(covered, vec![a, b, preexisting]);
        let (add, remove) = diff_bypass_routes(&covered, &[a, b, preexisting, gone], &owned);
        assert_eq!(add, vec![gone]);
        assert!(remove.is_empty());
    }

    #[test]
    fn windows_client_exit_scripts_configure_virtual_dns_metric_and_split_routes() {
        let install = windows_client_exit_install_script(42);
        assert!(install.contains("interface ipv4 set interface interface=42 metric=3 store=active"));
        assert!(install.contains(
            "interface ipv4 set dnsservers name=42 source=static address=100.100.100.53 register=none validate=no"
        ));
        assert!(install.contains(
            "interface ipv4 add dnsservers name=42 address=100.100.100.54 index=2 validate=no"
        ));
        assert!(install.contains(
            "interface ipv4 add route prefix=100.100.100.53/32 interface=42 metric=1 store=active"
        ));
        assert!(install.contains(
            "interface ipv4 add route prefix=100.100.100.54/32 interface=42 metric=1 store=active"
        ));
        assert!(install.contains(
            "interface ipv4 add route prefix=0.0.0.0/1 interface=42 metric=5 store=active"
        ));
        assert!(install.contains(
            "interface ipv4 add route prefix=128.0.0.0/1 interface=42 metric=5 store=active"
        ));

        let teardown = windows_client_exit_teardown_script(42);
        assert!(teardown.contains("interface ipv4 delete route prefix=0.0.0.0/1 interface=42 store=active"));
        assert!(teardown.contains("interface ipv4 delete route prefix=128.0.0.0/1 interface=42 store=active"));
        assert!(teardown.contains("interface ipv4 delete route prefix=100.100.100.53/32 interface=42 store=active"));
        assert!(teardown.contains("interface ipv4 delete route prefix=100.100.100.54/32 interface=42 store=active"));
        assert!(teardown.contains("interface ipv4 delete dnsservers name=42 address=all validate=no"));
    }

    #[test]
    fn linux_bypass_batch_qualifies_route_del_with_gw_and_dev() {
        let r_del: Ipv4Cidr = "192.168.0.0/16".parse().unwrap();
        let r_add: Ipv4Cidr = "203.0.114.0/24".parse().unwrap();

        let with_gw_dev = linux_bypass_batch_commands(
            &[r_add],
            &[r_del],
            Some("192.168.31.1"),
            "enp6s0",
        );
        assert!(with_gw_dev.contains("route del 192.168.0.0/16 via 192.168.31.1 dev enp6s0\n"));
        assert!(with_gw_dev.contains("route replace 203.0.114.0/24 via 192.168.31.1 dev enp6s0\n"));

        let dev_only = linux_bypass_batch_commands(&[], &[r_del], None, "ppp0");
        assert_eq!(dev_only, "route del 192.168.0.0/16 dev ppp0\n");

        let bare = linux_bypass_batch_commands(&[], &[r_del], None, "");
        assert_eq!(bare, "route del 192.168.0.0/16\n");
    }

    #[test]
    fn parse_linux_route_keys_parses_device_subnets_and_hosts() {
        let sample = "\
0.0.0.0/1 scope link
10.123.45.0/24 proto kernel scope link src 10.123.45.2
10.77.0.0/16 scope link
198.51.100.42 via 192.168.31.1 dev enp6s0
";
        let keys = parse_linux_route_keys(sample);
        assert!(!keys.contains(&"0.0.0.0/1".parse().unwrap()));
        assert!(keys.contains(&"10.123.45.0/24".parse().unwrap()));
        assert!(keys.contains(&"10.77.0.0/16".parse().unwrap()));
        assert!(keys.contains(&"198.51.100.42/32".parse().unwrap()));
    }

    #[test]
    fn proc_net_route_gateway_fingerprint_tracks_best_physical_gateway() {
        let wired_and_split_tun = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
moralink0\t00000000\t00000000\t0001\t0\t0\t0\t00000080\t0\t0\t0
tun9\t00000000\t00000000\t0001\t0\t0\t10\t00000000\t0\t0\t0
enp6s0\t00000000\t011FA8C0\t0003\t0\t0\t50\t00000000\t0\t0\t0
wlp4s0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
";
        let fp1 =
            parse_proc_net_route_gateway_fingerprint(wired_and_split_tun, "moralink0").unwrap();
        assert_eq!(fp1, "enp6s0:011FA8C0");

        let down_wired_only_wifi = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
enp6s0\t00000000\t011FA8C0\t0002\t0\t0\t50\t00000000\t0\t0\t0
wlp4s0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
";
        let fp2 =
            parse_proc_net_route_gateway_fingerprint(down_wired_only_wifi, "moralink0").unwrap();
        assert_eq!(fp2, "wlp4s0:0101A8C0");
        assert_ne!(fp1, fp2);
    }
}
