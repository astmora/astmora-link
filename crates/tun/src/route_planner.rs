//! Unified 4-platform TUN route planner (`Desktop`, `Android`, `HarmonyOS NEXT`).
//!
//! Consolidates the previously triplicated Rust / Java (`ProxyRoutePlanner.java`) /
//! TypeScript (`RoutePlanner.ts`) CIDR complement & platform capacity logic into one
//! single pure-Rust engine shared via `mobile-bridge`.

use crate::cidr::{
    ExitBypassPolicy, Ipv4Cidr, complement_ipv4, geoip_cn_ipv4, lan_bypass_cidrs,
    normalize_ipv4_cidrs, subtract_ipv4,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Android ConnectivityService Binder IPC ceiling (~63 KB per LinkProperties parcel).
pub const MAX_ANDROID_VPN_ROUTES: usize = 450;
pub const ANDROID_EXCLUDE_ROUTE_SDK: u32 = 33;

/// Desktop DNS resolvers outside `geoip:cn` so exit mode delivers UDP/53 into TUN.
pub const EXIT_DNS_SERVERS: &[&str] = &["1.1.1.1", "8.8.8.8"];

/// Virtual Split-DNS resolver IPs inside `100.64.0.0/10` (`mandatory_routes`) for Android/HarmonyOS.
/// Unlike `1.1.1.1` / `8.8.8.8`, these addresses are NOT in Android AOSP `DnsResolver`'s hardcoded
/// opportunistic DoH (`kDohProviderEntries`) or DoT (`:853`) lists, so Android reliably sends plain
/// UDP/53 queries into `TunRouter::exit_dns` (domestic `geoip:cn` -> direct `223.5.5.5`, overseas
/// -> transparently NAT'd to `1.1.1.1` / `8.8.8.8` through the exit node).
pub const MOBILE_EXIT_DNS_SERVERS: &[&str] = &["100.100.100.53", "100.100.100.54"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case")]
pub enum PlatformRouteBudget {
    /// Windows / Linux / macOS: split `0.0.0.0/1` + `128.0.0.0/1` and full bypass exclusions.
    Desktop,
    /// Android `VpnService.Builder`: hard 450-route Binder cap; API 33+ uses excluded throw routes.
    Android { sdk: u32 },
    /// HarmonyOS NEXT `VpnExtensionAbility`: API <18 = 64, 18..22 = 1024 (20+ excluded), 23+ = 10,000.
    HarmonyOs { api: u32 },
}

impl PlatformRouteBudget {
    pub fn harmony_route_limit(api: u32) -> usize {
        if api >= 23 {
            10_000
        } else if api >= 18 {
            1_024
        } else {
            64
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutePlanRequest {
    pub platform: PlatformRouteBudget,
    /// Authorized peer `/32` virtual IP whitelist + authorized subnet routes (`100.64.x.x`).
    pub mandatory_routes: Vec<Ipv4Cidr>,
    /// Whether full exit-node internet routing is enabled.
    pub exit_enabled: bool,
    pub bypass: ExitBypassPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub included: Vec<Ipv4Cidr>,
    pub excluded: Vec<Ipv4Cidr>,
    pub dns_servers: Vec<String>,
}

impl RoutePlan {
    pub fn total_routes(&self) -> usize {
        self.included.len() + self.excluded.len()
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RoutePlannerError {
    #[error("route plan requires {actual} routes, exceeding platform limit of {limit} routes")]
    ExceedsPlatformLimit { actual: usize, limit: usize },
}

/// Computes canonical included/excluded TUN routes honoring each platform's exact kernel/IPC budget.
pub fn plan_routes(req: &RoutePlanRequest) -> Result<RoutePlan, RoutePlannerError> {
    let mandatory = normalize_ipv4_cidrs(&req.mandatory_routes);
    if !req.exit_enabled {
        let plan = RoutePlan {
            included: mandatory,
            excluded: Vec::new(),
            dns_servers: Vec::new(),
        };
        if let PlatformRouteBudget::HarmonyOs { api } = req.platform {
            let limit = PlatformRouteBudget::harmony_route_limit(api);
            if plan.total_routes() > limit {
                return Err(RoutePlannerError::ExceedsPlatformLimit {
                    actual: plan.total_routes(),
                    limit,
                });
            }
        }
        return Ok(plan);
    }

    let desktop_dns: Vec<String> = EXIT_DNS_SERVERS.iter().map(|s| (*s).to_string()).collect();
    let mobile_dns: Vec<String> = MOBILE_EXIT_DNS_SERVERS
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    match req.platform {
        PlatformRouteBudget::Desktop => {
            let mut included = mandatory.clone();
            included.push("0.0.0.0/1".parse().unwrap());
            included.push("128.0.0.0/1".parse().unwrap());
            let raw_bypass = collect_bypass_cidrs(&req.bypass, true);
            // Subtract mandatory peer routes (`B \ M`) so overlay peers stay inside TUN!
            let excluded = subtract_ipv4(&raw_bypass, &mandatory);
            Ok(RoutePlan {
                included,
                excluded,
                dns_servers: desktop_dns,
            })
        }
        PlatformRouteBudget::Android { sdk } => {
            let mut mobile_mandatory = mandatory;
            for dns_ip in MOBILE_EXIT_DNS_SERVERS {
                if let Ok(ip) = dns_ip.parse::<std::net::Ipv4Addr>() {
                    mobile_mandatory.push(Ipv4Cidr::host(ip));
                }
            }
            let mobile_mandatory = normalize_ipv4_cidrs(&mobile_mandatory);
            plan_android_exit(sdk, &mobile_mandatory, &req.bypass, mobile_dns)
        }
        PlatformRouteBudget::HarmonyOs { api } => {
            let mut mobile_mandatory = mandatory;
            for dns_ip in MOBILE_EXIT_DNS_SERVERS {
                if let Ok(ip) = dns_ip.parse::<std::net::Ipv4Addr>() {
                    mobile_mandatory.push(Ipv4Cidr::host(ip));
                }
            }
            let mobile_mandatory = normalize_ipv4_cidrs(&mobile_mandatory);
            plan_harmony_exit(api, &mobile_mandatory, &req.bypass, mobile_dns)
        }
    }
}

fn is_android_exclude_safe(cidr: Ipv4Cidr) -> bool {
    // Android VpnService.Builder.excludeRoute() rejects loopback (127.0.0.0/8),
    // unspecified-with-prefix (0.0.0.0/8), and multicast (224.0.0.0/4) with
    // IllegalArgumentException("Bad address"). Those ranges never leave a real
    // VPN interface anyway and must not be passed to Builder.excludeRoute().
    let [first, ..] = cidr.network.octets();
    !cidr.network.is_loopback() && first != 0 && !cidr.network.is_multicast()
}

fn plan_android_exit(
    sdk: u32,
    mandatory: &[Ipv4Cidr],
    bypass: &ExitBypassPolicy,
    dns_servers: Vec<String>,
) -> Result<RoutePlan, RoutePlannerError> {
    if sdk >= ANDROID_EXCLUDE_ROUTE_SDK {
        let mut included = mandatory.to_vec();
        let default_route = Ipv4Cidr::default_route();
        if !included.contains(&default_route) {
            included.push(default_route);
        }
        let fixed_raw = collect_bypass_cidrs(bypass, false);
        let fixed_excluded: Vec<Ipv4Cidr> = subtract_ipv4(&fixed_raw, mandatory)
            .into_iter()
            .filter(|c| is_android_exclude_safe(*c))
            .collect();
        if !bypass.bypass_china_ips {
            return Ok(RoutePlan {
                included,
                excluded: fixed_excluded,
                dns_servers,
            });
        }

        let budget = MAX_ANDROID_VPN_ROUTES
            .saturating_sub(included.len())
            .saturating_sub(fixed_excluded.len());
        let selected_china = select_largest_china_routes(&fixed_raw, budget);
        let mut combined_bypass = fixed_raw;
        combined_bypass.extend(selected_china);
        let mut excluded: Vec<Ipv4Cidr> = subtract_ipv4(&combined_bypass, mandatory)
            .into_iter()
            .filter(|c| is_android_exclude_safe(*c))
            .collect();
        // Ensure strict <= MAX_ANDROID_VPN_ROUTES even if subtraction split a boundary prefix.
        let max_excl = MAX_ANDROID_VPN_ROUTES.saturating_sub(included.len());
        if excluded.len() > max_excl {
            excluded.sort_by_key(|c| (c.prefix_len, c.network));
            excluded.truncate(max_excl);
        }
        return Ok(RoutePlan {
            included,
            excluded,
            dns_servers,
        });
    }

    // Android API < 33: included-only CIDR complement with binary search over prioritized China routes.
    let fixed_bypass = collect_bypass_cidrs(bypass, false);
    let build_included = |extra_china: &[Ipv4Cidr]| -> Vec<Ipv4Cidr> {
        let mut b = fixed_bypass.clone();
        b.extend_from_slice(extra_china);
        let mut inc = mandatory.to_vec();
        for c in complement_ipv4(&b) {
            if !inc.contains(&c) {
                inc.push(c);
            }
        }
        inc
    };

    if !bypass.bypass_china_ips {
        return Ok(RoutePlan {
            included: build_included(&[]),
            excluded: Vec::new(),
            dns_servers,
        });
    }

    let candidates = prioritized_china_routes(&fixed_bypass);
    let mut best = build_included(&[]);
    let mut lo = 0usize;
    let mut hi = candidates.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let attempt = build_included(&candidates[..mid]);
        if attempt.len() <= MAX_ANDROID_VPN_ROUTES {
            best = attempt;
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }

    Ok(RoutePlan {
        included: best,
        excluded: Vec::new(),
        dns_servers,
    })
}

fn plan_harmony_exit(
    api: u32,
    mandatory: &[Ipv4Cidr],
    bypass: &ExitBypassPolicy,
    dns_servers: Vec<String>,
) -> Result<RoutePlan, RoutePlannerError> {
    let limit = PlatformRouteBudget::harmony_route_limit(api);
    let raw_bypass = collect_bypass_cidrs(bypass, true);

    let plan = if api >= 20 {
        let mut included = mandatory.to_vec();
        included.push(Ipv4Cidr::default_route());
        // Exact double-complement subtraction `B \ M` matching HarmonyOS RoutePlanner.ts!
        let excluded = subtract_ipv4(&raw_bypass, mandatory);
        RoutePlan {
            included,
            excluded,
            dns_servers,
        }
    } else {
        let mut included = mandatory.to_vec();
        for c in complement_ipv4(&raw_bypass) {
            if !included.contains(&c) {
                included.push(c);
            }
        }
        RoutePlan {
            included,
            excluded: Vec::new(),
            dns_servers,
        }
    };

    if plan.total_routes() > limit {
        return Err(RoutePlannerError::ExceedsPlatformLimit {
            actual: plan.total_routes(),
            limit,
        });
    }
    Ok(plan)
}

fn collect_bypass_cidrs(bypass: &ExitBypassPolicy, include_china: bool) -> Vec<Ipv4Cidr> {
    let mut out = Vec::new();
    if bypass.bypass_lan {
        out.extend(lan_bypass_cidrs());
    }
    if include_china && bypass.bypass_china_ips {
        out.extend_from_slice(geoip_cn_ipv4());
    }
    for c in &bypass.exclude_routes {
        if c.prefix_len >= 2 {
            out.push(*c);
        }
    }
    normalize_ipv4_cidrs(&out)
}

fn prioritized_china_routes(fixed_exclusions: &[Ipv4Cidr]) -> Vec<Ipv4Cidr> {
    let mut list: Vec<Ipv4Cidr> = geoip_cn_ipv4()
        .iter()
        .copied()
        .filter(|c| !fixed_exclusions.iter().any(|f| f.prefix_len <= c.prefix_len && f.contains(c.network)))
        .collect();
    // Largest blocks (shortest prefix_len) first to maximize China IP coverage under route caps.
    list.sort_by_key(|c| (c.prefix_len, c.network));
    list
}

fn select_largest_china_routes(fixed_exclusions: &[Ipv4Cidr], max_count: usize) -> Vec<Ipv4Cidr> {
    if max_count == 0 {
        return Vec::new();
    }
    let mut list = prioritized_china_routes(fixed_exclusions);
    list.truncate(max_count);
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_route_planner_respects_450_binder_ceiling_for_legacy_and_modern_sdk() {
        let peer_vip = Ipv4Cidr::host("100.64.0.2".parse().unwrap());

        for sdk in [30, 35] {
            let plan = plan_routes(&RoutePlanRequest {
                platform: PlatformRouteBudget::Android { sdk },
                mandatory_routes: vec![peer_vip],
                exit_enabled: true,
                bypass: ExitBypassPolicy::default(),
            })
            .unwrap();
            assert!(
                plan.total_routes() <= MAX_ANDROID_VPN_ROUTES,
                "SDK {sdk} exceeded 450 routes: {}",
                plan.total_routes()
            );
            assert!(plan.included.contains(&peer_vip));
            if sdk >= 33 {
                assert!(!plan.excluded.is_empty());
                // Peer VIP 100.64.0.2 must NOT be excluded despite 100.64.0.0/10 LAN bypass!
                assert!(!plan.excluded.iter().any(|c| c.contains("100.64.0.2".parse().unwrap())));
                // Loopback / unspecified / multicast MUST be filtered out so Android's
                // VpnService.Builder.excludeRoute() never throws IllegalArgumentException("Bad address")!
                assert!(!plan.excluded.iter().any(|c| c.network.is_loopback()));
                assert!(!plan.excluded.iter().any(|c| c.network.octets()[0] == 0));
                assert!(!plan.excluded.iter().any(|c| c.network.is_multicast()));
            } else {
                assert!(plan.excluded.is_empty());
            }
        }
    }

    #[test]
    fn harmonyos_route_planner_enforces_api_13_18_20_23_ceilings() {
        let peer_vip = Ipv4Cidr::host("100.64.0.2".parse().unwrap());
        let lan_and_cn = ExitBypassPolicy {
            bypass_lan: true,
            bypass_china_ips: true,
            exclude_routes: vec![],
        };
        let lan_only = ExitBypassPolicy {
            bypass_lan: true,
            bypass_china_ips: false,
            exclude_routes: vec![],
        };

        // API 13 (limit 64): full LAN+CN exceeds 64 -> hard error.
        assert!(matches!(
            plan_routes(&RoutePlanRequest {
                platform: PlatformRouteBudget::HarmonyOs { api: 13 },
                mandatory_routes: vec![peer_vip],
                exit_enabled: true,
                bypass: lan_and_cn.clone(),
            }),
            Err(RoutePlannerError::ExceedsPlatformLimit { limit: 64, .. })
        ));

        // API 18 (limit 1024): LAN-only passes; LAN+CN fails.
        assert!(
            plan_routes(&RoutePlanRequest {
                platform: PlatformRouteBudget::HarmonyOs { api: 18 },
                mandatory_routes: vec![peer_vip],
                exit_enabled: true,
                bypass: lan_only,
            })
            .is_ok()
        );
        assert!(matches!(
            plan_routes(&RoutePlanRequest {
                platform: PlatformRouteBudget::HarmonyOs { api: 20 },
                mandatory_routes: vec![peer_vip],
                exit_enabled: true,
                bypass: lan_and_cn.clone(),
            }),
            Err(RoutePlannerError::ExceedsPlatformLimit { limit: 1024, .. })
        ));

        // API 23 (limit 10,000): full LAN+CN with excluded routes succeeds!
        let p23 = plan_routes(&RoutePlanRequest {
            platform: PlatformRouteBudget::HarmonyOs { api: 23 },
            mandatory_routes: vec![peer_vip],
            exit_enabled: true,
            bypass: lan_and_cn,
        })
        .unwrap();
        assert!(p23.total_routes() <= 10_000);
        assert!(!p23.excluded.is_empty());
        assert!(!p23.excluded.iter().any(|c| c.contains("100.64.0.2".parse().unwrap())));
    }

    #[test]
    fn custom_rfc1918_overlay_cidr_and_mobile_split_dns_stay_inside_tun() {
        let overlay: Ipv4Cidr = "10.123.45.0/24".parse().unwrap();
        for sdk in [30, 35] {
            let plan = plan_routes(&RoutePlanRequest {
                platform: PlatformRouteBudget::Android { sdk },
                mandatory_routes: vec![overlay],
                exit_enabled: true,
                bypass: ExitBypassPolicy::default(),
            })
            .unwrap();
            assert!(
                plan.total_routes() <= MAX_ANDROID_VPN_ROUTES,
                "SDK {sdk} exceeded 450 routes: {}",
                plan.total_routes()
            );
            assert!(plan.included.contains(&overlay));
            // Overlay 10.123.45.184 must NOT be excluded despite 10.0.0.0/8 LAN bypass!
            assert!(!plan.excluded.iter().any(|c| c.contains("10.123.45.184".parse().unwrap())));
            // Virtual Split-DNS IPs (100.100.100.53 / .54) must stay inside TUN too!
            assert!(plan.included.iter().any(|c| c.contains("100.100.100.53".parse().unwrap())));
            assert!(!plan.excluded.iter().any(|c| c.contains("100.100.100.53".parse().unwrap())));
        }
    }

    #[test]
    fn mobile_remote_lan_subnet_routes_stay_included_in_both_mesh_and_exit_modes() {
        let overlay: Ipv4Cidr = "10.123.45.0/24".parse().unwrap();
        let home_lan: Ipv4Cidr = "192.168.31.0/24".parse().unwrap();

        // 1. Pure mesh + remote subnet (exit_enabled = false): only overlay + remote subnet go to TUN!
        for platform in [
            PlatformRouteBudget::Android { sdk: 34 },
            PlatformRouteBudget::HarmonyOs { api: 20 },
        ] {
            let mesh_plan = plan_routes(&RoutePlanRequest {
                platform,
                mandatory_routes: vec![overlay, home_lan],
                exit_enabled: false,
                bypass: ExitBypassPolicy::default(),
            })
            .unwrap();
            assert_eq!(mesh_plan.included, vec![overlay, home_lan]);
            assert!(mesh_plan.excluded.is_empty());
        }

        // 2. Exit mode + bypass_lan = true: remote subnet 192.168.31.0/24 MUST punch through
        //    192.168.0.0/16 LAN bypass while unrelated 192.168.1.1 stays bypassed!
        for platform in [
            PlatformRouteBudget::Android { sdk: 30 },
            PlatformRouteBudget::Android { sdk: 35 },
            PlatformRouteBudget::HarmonyOs { api: 23 },
        ] {
            let exit_plan = plan_routes(&RoutePlanRequest {
                platform,
                mandatory_routes: vec![overlay, home_lan],
                exit_enabled: true,
                bypass: ExitBypassPolicy::default(),
            })
            .unwrap();
            assert!(exit_plan.included.contains(&home_lan));
            assert!(
                !exit_plan
                    .excluded
                    .iter()
                    .any(|c| c.contains("192.168.31.104".parse().unwrap())),
                "remote advertised subnet 192.168.31.104 must NOT be excluded on {platform:?}"
            );
            // Unrelated local LAN IP 192.168.1.1 should remain bypassed (either excluded or absent from included).
            let bypasses_other_lan = exit_plan
                .excluded
                .iter()
                .any(|c| c.contains("192.168.1.1".parse().unwrap()))
                || !exit_plan
                    .included
                    .iter()
                    .any(|c| c.contains("192.168.1.1".parse().unwrap()));
            assert!(
                bypasses_other_lan,
                "unrelated LAN 192.168.1.1 should stay bypassed on {platform:?}"
            );
        }
    }
}
