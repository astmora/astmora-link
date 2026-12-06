//! IPv4 CIDR arithmetic, interval normalization/complement/subtraction, Clash/V2Ray bypass
//! policy parsing, and `O(log n)` `geoip:cn` lookup backed by embedded `data/geoip-cn.txt`.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;
use std::sync::OnceLock;
use thiserror::Error;

const GEOIP_CN_TEXT: &str = include_str!("../data/geoip-cn.txt");

pub const MAX_EXIT_EXCLUDE_ROUTES: usize = 256;

/// Default MoraLink overlay mesh CIDR (`10.123.45.0/24`).
pub const DEFAULT_OVERLAY_CIDR: &str = "10.123.45.0/24";

/// Returns the parsed default overlay mesh CIDR (`10.123.45.0/24`).
pub fn default_overlay_cidr() -> Ipv4Cidr {
    Ipv4Cidr::new(Ipv4Addr::new(10, 123, 45, 0), 24).expect("valid default overlay cidr")
}

/// Parses and validates an overlay mesh IPv4 CIDR (`/8..=/30`, non-loopback/non-multicast).
pub fn parse_overlay_cidr(raw: &str) -> Result<Ipv4Cidr, CidrError> {
    let cidr: Ipv4Cidr = raw.trim().parse()?;
    if !(8..=30).contains(&cidr.prefix_len) {
        return Err(CidrError::Validation(format!(
            "overlay CIDR prefix must be between /8 and /30: {raw}"
        )));
    }
    let [a, b, _, _] = cidr.network.octets();
    if a == 0 || a == 127 || (a == 169 && b == 254) || a >= 224 {
        return Err(CidrError::Validation(format!(
            "overlay CIDR cannot use reserved/loopback/link-local/multicast space: {cidr}"
        )));
    }
    Ok(cidr)
}

/// Converts an IPv4 prefix length (`0..=32`) into a dotted-quad subnet mask (e.g. `24 -> 255.255.255.0`).
pub fn prefix_mask_ipv4(prefix_len: u8) -> Ipv4Addr {
    Ipv4Addr::from(prefix_mask(prefix_len))
}

/// Reserved/private LAN CIDRs bypassed when LAN bypass is enabled.
pub const LAN_BYPASS_CIDRS: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CidrError {
    #[error("invalid IPv4 CIDR '{0}'")]
    InvalidCidr(String),
    #[error("validation error: {0}")]
    Validation(String),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ipv4Cidr {
    pub network: Ipv4Addr,
    pub prefix_len: u8,
}

impl Ipv4Cidr {
    pub fn new(ip: Ipv4Addr, prefix_len: u8) -> Result<Self, CidrError> {
        if prefix_len > 32 {
            return Err(CidrError::InvalidCidr(format!("{ip}/{prefix_len}")));
        }
        let mask = prefix_mask(prefix_len);
        let network = Ipv4Addr::from(u32::from(ip) & mask);
        Ok(Self {
            network,
            prefix_len,
        })
    }

    pub fn host(ip: Ipv4Addr) -> Self {
        Self {
            network: ip,
            prefix_len: 32,
        }
    }

    pub fn default_route() -> Self {
        Self {
            network: Ipv4Addr::UNSPECIFIED,
            prefix_len: 0,
        }
    }

    pub fn range_u32(self) -> (u32, u32) {
        let start = u32::from(self.network);
        let mask = prefix_mask(self.prefix_len);
        let end = start | !mask;
        (start, end)
    }

    pub fn size_u64(self) -> u64 {
        1u64 << (32 - self.prefix_len)
    }

    pub fn contains(self, ip: Ipv4Addr) -> bool {
        let (start, end) = self.range_u32();
        let v = u32::from(ip);
        v >= start && v <= end
    }
}

impl fmt::Display for Ipv4Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix_len)
    }
}

impl fmt::Debug for Ipv4Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ipv4Cidr({self})")
    }
}

impl FromStr for Ipv4Cidr {
    type Err = CidrError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let (ip_s, pfx_s) = trimmed
            .split_once('/')
            .ok_or_else(|| CidrError::InvalidCidr(trimmed.to_string()))?;
        let ip: Ipv4Addr = ip_s
            .trim()
            .parse()
            .map_err(|_| CidrError::InvalidCidr(trimmed.to_string()))?;
        let pfx: u8 = pfx_s
            .trim()
            .parse()
            .map_err(|_| CidrError::InvalidCidr(trimmed.to_string()))?;
        Self::new(ip, pfx)
    }
}

impl Serialize for Ipv4Cidr {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Ipv4Cidr {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

fn prefix_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        !0u32 << (32 - prefix_len)
    }
}

/// Converts a list of CIDRs into sorted, disjoint, merged `[start, end]` u32 intervals.
pub fn merge_intervals(cidrs: &[Ipv4Cidr]) -> Vec<(u32, u32)> {
    let mut intervals: Vec<(u32, u32)> = cidrs.iter().map(|c| c.range_u32()).collect();
    intervals.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        if let Some(last) = merged.last_mut()
            && start <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

/// Decomposes an inclusive `[start, end]` IPv4 range into canonical minimal aligned CIDRs.
pub fn range_to_cidrs(mut start: u64, end: u64) -> Vec<Ipv4Cidr> {
    let mut out = Vec::new();
    while start <= end {
        let mut size = 1u64;
        let mut prefix = 32u8;
        while prefix > 0 && start.is_multiple_of(size * 2) && (start + size * 2 - 1 <= end) {
            size *= 2;
            prefix -= 1;
        }
        out.push(Ipv4Cidr {
            network: Ipv4Addr::from(start as u32),
            prefix_len: prefix,
        });
        start += size;
    }
    out
}

/// Normalizes overlapping/adjacent CIDRs into minimal canonical disjoint CIDRs.
pub fn normalize_ipv4_cidrs(cidrs: &[Ipv4Cidr]) -> Vec<Ipv4Cidr> {
    let mut out = Vec::new();
    for (start, end) in merge_intervals(cidrs) {
        out.extend(range_to_cidrs(u64::from(start), u64::from(end)));
    }
    out
}

/// Computes the exact IPv4 space complement `~exclusions` as canonical disjoint CIDRs.
pub fn complement_ipv4(exclusions: &[Ipv4Cidr]) -> Vec<Ipv4Cidr> {
    let merged = merge_intervals(exclusions);
    let mut out = Vec::new();
    let mut cursor = 0u64;
    for (start, end) in merged {
        let s = u64::from(start);
        let e = u64::from(end);
        if cursor < s {
            out.extend(range_to_cidrs(cursor, s - 1));
        }
        cursor = cursor.max(e + 1);
    }
    if cursor <= u64::from(u32::MAX) {
        out.extend(range_to_cidrs(cursor, u64::from(u32::MAX)));
    }
    out
}

/// Computes exact set difference `lhs \ rhs` via double complement (`~(~lhs ∪ rhs)`).
pub fn subtract_ipv4(lhs: &[Ipv4Cidr], rhs: &[Ipv4Cidr]) -> Vec<Ipv4Cidr> {
    let mut combined = complement_ipv4(lhs);
    combined.extend_from_slice(rhs);
    complement_ipv4(&combined)
}

/// Static parsed `geoip:cn` IPv4 prefix list (`data/geoip-cn.txt`).
pub fn geoip_cn_ipv4() -> &'static [Ipv4Cidr] {
    static ROUTES: OnceLock<Vec<Ipv4Cidr>> = OnceLock::new();
    ROUTES.get_or_init(|| {
        let mut routes = Vec::new();
        for line in GEOIP_CN_TEXT.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Ok(cidr) = line.parse::<Ipv4Cidr>()
                && cidr.prefix_len >= 2
            {
                routes.push(cidr);
            }
        }
        routes.sort_unstable();
        routes.dedup();
        routes
    })
}

fn geoip_cn_intervals() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| merge_intervals(geoip_cn_ipv4()))
}

/// `O(log n)` check whether an IPv4 address belongs to mainland China (`geoip:cn`).
pub fn is_geoip_cn_ipv4(ip: Ipv4Addr) -> bool {
    let target = u32::from(ip);
    let ranges = geoip_cn_intervals();
    let idx = ranges.partition_point(|&(start, _)| start <= target);
    idx > 0 && target <= ranges[idx - 1].1
}

pub fn lan_bypass_cidrs() -> Vec<Ipv4Cidr> {
    LAN_BYPASS_CIDRS
        .iter()
        .map(|s| s.parse().expect("valid static LAN CIDR"))
        .collect()
}

pub fn is_routable_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || a == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 240)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitBypassPolicy {
    pub bypass_lan: bool,
    pub bypass_china_ips: bool,
    #[serde(default)]
    pub exclude_routes: Vec<Ipv4Cidr>,
}

impl Default for ExitBypassPolicy {
    fn default() -> Self {
        Self {
            bypass_lan: true,
            bypass_china_ips: true,
            exclude_routes: Vec::new(),
        }
    }
}

impl ExitBypassPolicy {
    /// Parses bare CIDRs, Clash (`IP-CIDR,1.2.3.0/24,DIRECT`), and V2Ray (`ip:1.2.3.0/24`) lines.
    pub fn from_lines(
        bypass_lan: bool,
        bypass_china_ips: bool,
        lines: &[String],
    ) -> Result<Self, CidrError> {
        let mut exclude_routes = Vec::new();
        for (idx, raw) in lines.iter().enumerate() {
            let line = raw.trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with("//")
                || line.starts_with(';')
            {
                continue;
            }
            let clean = line.trim_matches(|c| c == '"' || c == '\'');
            let lower = clean.to_ascii_lowercase();
            if lower.starts_with("geosite:")
                || lower.starts_with("domain:")
                || lower.starts_with("domain,")
                || lower.starts_with("domain-suffix")
                || lower.starts_with("domain-keyword")
            {
                return Err(CidrError::Validation(format!(
                    "line {}: domain rules are not supported in IP bypass list",
                    idx + 1
                )));
            }
            let cidr_text = if let Some(rest) = lower.strip_prefix("ip-cidr,") {
                let mut parts = rest.split(',');
                let cidr = parts.next().unwrap_or("").trim();
                let outbound = parts.next().unwrap_or("direct").trim();
                if !outbound.is_empty() && outbound != "direct" {
                    return Err(CidrError::Validation(format!(
                        "line {}: only DIRECT outbound is accepted",
                        idx + 1
                    )));
                }
                cidr.to_string()
            } else if let Some(rest) = lower.strip_prefix("ip:") {
                rest.trim().to_string()
            } else {
                lower
            };
            let with_pfx = if cidr_text.contains('/') {
                cidr_text
            } else {
                format!("{cidr_text}/32")
            };
            let cidr: Ipv4Cidr = with_pfx.parse()?;
            if cidr.prefix_len < 2 {
                return Err(CidrError::Validation(format!(
                    "line {}: /0 and /1 prefixes are reserved for exit routes",
                    idx + 1
                )));
            }
            exclude_routes.push(cidr);
        }
        exclude_routes.sort_unstable();
        exclude_routes.dedup();
        if exclude_routes.len() > MAX_EXIT_EXCLUDE_ROUTES {
            return Err(CidrError::Validation(format!(
                "at most {MAX_EXIT_EXCLUDE_ROUTES} custom exclude routes are allowed"
            )));
        }
        Ok(Self {
            bypass_lan,
            bypass_china_ips,
            exclude_routes,
        })
    }

    pub fn should_bypass(&self, ip: Ipv4Addr) -> bool {
        if self.bypass_lan && !is_routable_public_ipv4(ip) {
            return true;
        }
        if self.exclude_routes.iter().any(|r| r.contains(ip)) {
            return true;
        }
        self.bypass_china_ips && is_routable_public_ipv4(ip) && is_geoip_cn_ipv4(ip)
    }

    /// True when Split DNS should probe domestic resolvers for `geoip:cn` or user-excluded CIDRs.
    pub fn should_split_domestic_dns(&self) -> bool {
        self.bypass_china_ips || !self.exclude_routes.is_empty()
    }

    pub fn accepts_domestic_dns_ipv4(&self, ip: Ipv4Addr) -> bool {
        if ip.is_unspecified()
            || ip.octets()[0] == 0
            || ip.is_loopback()
            || ip.is_multicast()
            || ip.is_broadcast()
        {
            return false;
        }
        if self.exclude_routes.iter().any(|r| r.contains(ip)) {
            return true;
        }
        self.bypass_china_ips && is_routable_public_ipv4(ip) && is_geoip_cn_ipv4(ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geoip_cn_lookup_and_bypass_parsing() {
        assert!(!geoip_cn_ipv4().is_empty());
        // Alibaba DNS 223.5.5.5 is in China; Cloudflare 1.1.1.1 is not.
        assert!(is_geoip_cn_ipv4("223.5.5.5".parse().unwrap()));
        assert!(!is_geoip_cn_ipv4("1.1.1.1".parse().unwrap()));

        let policy = ExitBypassPolicy::from_lines(
            true,
            true,
            &[
                "# comment".into(),
                "IP-CIDR,203.0.114.0/24,DIRECT".into(),
                "ip:198.51.101.5".into(),
            ],
        )
        .unwrap();
        assert!(policy.should_bypass("223.5.5.5".parse().unwrap()));
        assert!(policy.should_bypass("192.168.1.10".parse().unwrap()));
        assert!(policy.should_bypass("203.0.114.42".parse().unwrap()));
        assert!(policy.should_bypass("198.51.101.5".parse().unwrap()));
        assert!(!policy.should_bypass("1.1.1.1".parse().unwrap()));

        // Domain rules and /1 routes must be rejected.
        assert!(ExitBypassPolicy::from_lines(true, true, &["DOMAIN,example.com".into()]).is_err());
        assert!(ExitBypassPolicy::from_lines(true, true, &["0.0.0.0/1".into()]).is_err());
    }

    #[test]
    fn complement_and_subtraction_are_exact() {
        let lan = lan_bypass_cidrs();
        let inv = complement_ipv4(&lan);
        // 1.1.1.1 is in ~LAN; 192.168.1.1 is not.
        assert!(inv.iter().any(|c| c.contains("1.1.1.1".parse().unwrap())));
        assert!(!inv.iter().any(|c| c.contains("192.168.1.1".parse().unwrap())));

        // Subtracting mandatory 100.64.0.1/32 from LAN leaves 100.64.0.1 NOT excluded!
        let mandatory = vec![Ipv4Cidr::host("100.64.0.1".parse().unwrap())];
        let diff = subtract_ipv4(&lan, &mandatory);
        assert!(!diff.iter().any(|c| c.contains("100.64.0.1".parse().unwrap())));
        assert!(diff.iter().any(|c| c.contains("192.168.1.1".parse().unwrap())));
    }
}
