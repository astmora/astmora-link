//! Optional system-level TUN engine, zero-trust L3/L4 ingress firewall, TCP MSS clamping,
//! on-demand first-packet `TunRouter`, and unified 4-platform `RoutePlanner` (`Desktop`,
//! `Android`, `HarmonyOS NEXT`) with embedded `geoip:cn` bypass.

pub mod cidr;
pub mod device;
pub mod direct_bypass;
pub mod exit_dns;
pub mod exit_os;
pub mod firewall;
pub mod route_planner;
pub mod router;
pub mod tap;

pub use cidr::{
    DEFAULT_OVERLAY_CIDR, ExitBypassPolicy, Ipv4Cidr, MAX_EXIT_EXCLUDE_ROUTES, complement_ipv4,
    default_overlay_cidr, geoip_cn_ipv4, is_geoip_cn_ipv4, is_routable_public_ipv4,
    normalize_ipv4_cidrs, parse_overlay_cidr, prefix_mask_ipv4, subtract_ipv4,
};
pub use device::{MemoryTun, TunDevice, TunError, memory_tun_pair};
pub use direct_bypass::DirectBypassStack;
#[cfg(unix)]
pub use device::FdTunDevice;
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
pub use device::configure_linux_tun;
#[cfg(target_os = "windows")]
pub use device::{WintunDevice, configure_windows_tun};
pub use exit_dns::{
    DomesticDohCallback, ExitDnsResolver, ParsedQuestion, ValidationOutcome,
    is_force_exit_domain, parse_single_question, set_domestic_doh_callback,
    validate_domestic_a_response,
};
pub use exit_os::{
    MORALINK_FORWARD_PRIORITY, MORALINK_FORWARD_TABLE, OsExitManager, OsExitState, cidrs_overlap,
    compute_desired_bypass_routes, detect_local_physical_subnets,
    detect_physical_gateway_fingerprint, diff_bypass_routes, filter_non_conflicting_subnets,
};
pub use firewall::{
    FirewallVerdict, L4Proto, ParsedIpv4Packet, TunFirewall, clamp_tcp_syn_mss, parse_ipv4_packet,
};
pub use route_planner::{
    EXIT_DNS_SERVERS, MAX_ANDROID_VPN_ROUTES, PlatformRouteBudget, RoutePlan, RoutePlanRequest,
    RoutePlannerError, plan_routes,
};
pub use router::{
    PeerTunEntry, TunDialer, TunPeerLink, TunRouter, TunRouterConfig, USERSPACE_EXIT_MTU,
    UserspaceExitPolicy, spawn_userspace_ch3_exit_pump,
};
pub use tap::{PacketTap, TunPacketDir};
