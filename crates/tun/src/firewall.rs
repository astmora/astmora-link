//! Zero-trust L3/L4 TUN ingress firewall + TCP SYN MSS clamping (RFC 1624 incremental checksum).

use crate::cidr::Ipv4Cidr;
use astmora_identity::{Capability, EffectivePermissions, PortProtocol};
use std::net::Ipv4Addr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum L4Proto {
    Icmp,
    Tcp,
    Udp,
    Other(u8),
}

impl L4Proto {
    pub fn to_port_protocol(self) -> Option<PortProtocol> {
        match self {
            Self::Tcp => Some(PortProtocol::Tcp),
            Self::Udp => Some(PortProtocol::Udp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedIpv4Packet {
    pub ihl_bytes: usize,
    pub src_ip: Ipv4Addr,
    pub dst_ip: Ipv4Addr,
    pub proto: L4Proto,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
}

/// Parses an IPv4 packet's L3 + L4 port fields without allocation.
pub fn parse_ipv4_packet(pkt: &[u8]) -> Option<ParsedIpv4Packet> {
    if pkt.len() < 20 {
        return None;
    }
    let version = pkt[0] >> 4;
    if version != 4 {
        return None;
    }
    let ihl_bytes = ((pkt[0] & 0x0f) as usize) * 4;
    if ihl_bytes < 20 || pkt.len() < ihl_bytes {
        return None;
    }
    let total_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total_len < ihl_bytes || total_len > pkt.len() {
        return None;
    }
    let src_ip = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
    let dst_ip = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);
    let proto = match pkt[9] {
        1 => L4Proto::Icmp,
        6 => L4Proto::Tcp,
        17 => L4Proto::Udp,
        other => L4Proto::Other(other),
    };
    let (src_port, dst_port) = match proto {
        L4Proto::Tcp | L4Proto::Udp if pkt.len() >= ihl_bytes + 4 => (
            Some(u16::from_be_bytes([pkt[ihl_bytes], pkt[ihl_bytes + 1]])),
            Some(u16::from_be_bytes([pkt[ihl_bytes + 2], pkt[ihl_bytes + 3]])),
        ),
        _ => (None, None),
    };

    Some(ParsedIpv4Packet {
        ihl_bytes,
        src_ip,
        dst_ip,
        proto,
        src_port,
        dst_port,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirewallVerdict {
    Allow,
    DropMalformed,
    DropSpoofedSource,
    DropMissingTunCapability,
    DropUnauthorizedTarget,
}

/// Evaluates incoming `PeerLink Ch3 (TunIp)` packets before they are injected into the OS TUN.
pub struct TunFirewall;

impl TunFirewall {
    pub fn check_ingress(
        packet: &[u8],
        local_vip: Ipv4Addr,
        expected_peer_vip: Ipv4Addr,
        peer_is_active_exit: bool,
        permissions: &EffectivePermissions,
    ) -> FirewallVerdict {
        Self::check_ingress_with_exit(
            packet,
            local_vip,
            expected_peer_vip,
            peer_is_active_exit,
            false,
            permissions,
        )
    }

    /// Full ingress check supporting BOTH exit-client return traffic (`peer_is_active_exit`)
    /// and exit-server outbound forwarding (`local_is_exit_server`).
    pub fn check_ingress_with_exit(
        packet: &[u8],
        local_vip: Ipv4Addr,
        expected_peer_vip: Ipv4Addr,
        peer_is_active_exit: bool,
        local_is_exit_server: bool,
        permissions: &EffectivePermissions,
    ) -> FirewallVerdict {
        Self::check_ingress_with_routes(
            packet,
            local_vip,
            expected_peer_vip,
            peer_is_active_exit,
            local_is_exit_server,
            &[],
            &[],
            permissions,
        )
    }

    /// Full zero-trust SD-WAN ingress check supporting mesh peers, exit nodes, AND
    /// site-to-site subnet routers (`peer_advertised_subnets` for return packets,
    /// `local_advertised_subnets` for inbound forwarding to local LAN subnets).
    #[allow(clippy::too_many_arguments)]
    pub fn check_ingress_with_routes(
        packet: &[u8],
        local_vip: Ipv4Addr,
        expected_peer_vip: Ipv4Addr,
        peer_is_active_exit: bool,
        local_is_exit_server: bool,
        peer_advertised_subnets: &[Ipv4Cidr],
        local_advertised_subnets: &[Ipv4Cidr],
        permissions: &EffectivePermissions,
    ) -> FirewallVerdict {
        Self::check_ingress_with_routes_and_loopback(
            packet,
            local_vip,
            expected_peer_vip,
            peer_is_active_exit,
            local_is_exit_server,
            peer_advertised_subnets,
            local_advertised_subnets,
            permissions,
            false,
        )
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn check_ingress_with_routes_and_loopback(
        packet: &[u8],
        local_vip: Ipv4Addr,
        expected_peer_vip: Ipv4Addr,
        peer_is_active_exit: bool,
        local_is_exit_server: bool,
        peer_advertised_subnets: &[Ipv4Cidr],
        local_advertised_subnets: &[Ipv4Cidr],
        permissions: &EffectivePermissions,
        allow_loopback_exit_for_test: bool,
    ) -> FirewallVerdict {
        let Some(parsed) = parse_ipv4_packet(packet) else {
            return FirewallVerdict::DropMalformed;
        };

        let src_in_peer_subnet = peer_advertised_subnets
            .iter()
            .any(|cidr| cidr.contains(parsed.src_ip));

        // 1. Source IP anti-spoofing: a peer may emit packets from its assigned virtual IP,
        //    from one of its accepted remote LAN subnets, or from public IPs when acting as exit.
        if !peer_is_active_exit && !src_in_peer_subnet && parsed.src_ip != expected_peer_vip {
            return FirewallVerdict::DropSpoofedSource;
        }

        // 2. Return traffic from an active exit node or accepted remote subnet router to local_vip.
        if (peer_is_active_exit || src_in_peer_subnet) && parsed.dst_ip == local_vip {
            return FirewallVerdict::Allow;
        }

        // 3. If THIS node is advertising exit OR specific LAN subnets and the peer sends packets
        //    addressed to external destinations (not local_vip), permit IP forwarding + NAT
        //    (kernel NAT on Linux or userspace L3 NAT on Windows/macOS/non-root hosts) when
        //    authorized, while always blocking loopback/link-local/multicast/CGNAT targets.
        if parsed.src_ip == expected_peer_vip && parsed.dst_ip != local_vip {
            let dst_in_local_subnet = local_advertised_subnets
                .iter()
                .any(|cidr| cidr.contains(parsed.dst_ip));
            if local_is_exit_server || dst_in_local_subnet {
                if !(allow_loopback_exit_for_test && parsed.dst_ip.is_loopback())
                    && is_forbidden_exit_dst(parsed.dst_ip)
                {
                    return FirewallVerdict::DropUnauthorizedTarget;
                }
                if permissions.allowed_targets.is_empty()
                    && (permissions.caps.contains(Capability::ExitNode)
                        || permissions.caps.contains(Capability::Tun))
                {
                    return FirewallVerdict::Allow;
                }
            }
        }

        // 4. Enforce `Ticket.allowed_targets` if the session carries an explicit target/port whitelist!
        if !permissions.allowed_targets.is_empty() {
            let (Some(proto), Some(dst_port)) = (parsed.proto.to_port_protocol(), parsed.dst_port)
            else {
                return FirewallVerdict::DropUnauthorizedTarget;
            };
            let dst_host_str = if parsed.dst_ip == local_vip {
                "127.0.0.1".to_string()
            } else {
                parsed.dst_ip.to_string()
            };
            if permissions.allows_target(&dst_host_str, proto, dst_port)
                || permissions.allows_target(&parsed.dst_ip.to_string(), proto, dst_port)
            {
                return FirewallVerdict::Allow;
            }
            return FirewallVerdict::DropUnauthorizedTarget;
        }

        // 5. Unrestricted L3 TUN peer (e.g. shared Mesh interconnect group) may only reach `local_vip`
        //    unless explicitly authorized as exit server or subnet router in step 3 above.
        if parsed.dst_ip != local_vip {
            return FirewallVerdict::DropUnauthorizedTarget;
        }
        if permissions.caps.contains(Capability::Tun) {
            FirewallVerdict::Allow
        } else {
            FirewallVerdict::DropMissingTunCapability
        }
    }
}

fn is_forbidden_exit_dst(ip: Ipv4Addr) -> bool {
    let [a, _, _, _] = ip.octets();
    ip.is_unspecified()
        || a == 0
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || a >= 240
        || astmora_p2p::link::is_overlay_virtual_ip(std::net::IpAddr::V4(ip))
}

/// Clamps the TCP SYN / SYN-ACK MSS option in-place and updates the TCP checksum incrementally.
pub fn clamp_tcp_syn_mss(pkt: &mut [u8], max_mss: u16) -> bool {
    let Some(parsed) = parse_ipv4_packet(pkt) else {
        return false;
    };
    if parsed.proto != L4Proto::Tcp {
        return false;
    }
    let tcp_off = parsed.ihl_bytes;
    if pkt.len() < tcp_off + 20 {
        return false;
    }
    // Check SYN bit (0x02) in TCP flags byte (offset 13).
    if (pkt[tcp_off + 13] & 0x02) == 0 {
        return false;
    }
    let data_offset_bytes = ((pkt[tcp_off + 12] >> 4) as usize) * 4;
    if data_offset_bytes <= 20 || pkt.len() < tcp_off + data_offset_bytes {
        return false;
    }

    let mut opt_idx = tcp_off + 20;
    let opt_end = tcp_off + data_offset_bytes;
    while opt_idx < opt_end {
        match pkt[opt_idx] {
            0 => break,             // End of options
            1 => opt_idx += 1,      // NOP
            2 => {
                // MSS option: kind=2, len=4, value=u16 BE
                if opt_idx + 4 <= opt_end && pkt[opt_idx + 1] == 4 {
                    let old_mss = u16::from_be_bytes([pkt[opt_idx + 2], pkt[opt_idx + 3]]);
                    if old_mss > max_mss {
                        pkt[opt_idx + 2..opt_idx + 4].copy_from_slice(&max_mss.to_be_bytes());
                        let csum_off = tcp_off + 16;
                        let old_csum = u16::from_be_bytes([pkt[csum_off], pkt[csum_off + 1]]);
                        let new_csum = rfc1624_update_u16(old_csum, old_mss, max_mss);
                        pkt[csum_off..csum_off + 2].copy_from_slice(&new_csum.to_be_bytes());
                        return true;
                    }
                }
                break;
            }
            _ => {
                if opt_idx + 1 >= opt_end {
                    break;
                }
                let len = pkt[opt_idx + 1] as usize;
                if len < 2 || opt_idx + len > opt_end {
                    break;
                }
                opt_idx += len;
            }
        }
    }
    false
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

#[cfg(test)]
pub(crate) fn build_test_ipv4_tcp(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    syn_mss: Option<u16>,
    payload: &[u8],
) -> Vec<u8> {
    let tcp_hdr_len = if syn_mss.is_some() { 24 } else { 20 };
    let total_len = (20 + tcp_hdr_len + payload.len()) as u16;
    let mut pkt = vec![0u8; total_len as usize];
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&total_len.to_be_bytes());
    pkt[8] = 64;
    pkt[9] = 6; // TCP
    pkt[12..16].copy_from_slice(&src_ip.octets());
    pkt[16..20].copy_from_slice(&dst_ip.octets());

    pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
    pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
    pkt[32] = ((tcp_hdr_len / 4) as u8) << 4;
    if let Some(mss) = syn_mss {
        pkt[33] = 0x02; // SYN
        pkt[40] = 2;
        pkt[41] = 4;
        pkt[42..44].copy_from_slice(&mss.to_be_bytes());
    }
    pkt[20 + tcp_hdr_len..].copy_from_slice(payload);
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::{CapabilitySet, TargetRule};

    #[test]
    fn firewall_enforces_spoofing_and_port_whitelist() {
        let local_vip: Ipv4Addr = "100.64.0.2".parse().unwrap();
        let peer_vip: Ipv4Addr = "100.64.0.1".parse().unwrap();
        let spoof_vip: Ipv4Addr = "100.64.0.99".parse().unwrap();

        let perms = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::Tun, Capability::PortForward]),
            allowed_targets: vec![TargetRule::local_port(PortProtocol::Tcp, 5432).unwrap()],
            allowed_actions: None,
            virtual_display_only: false,
        };

        let ok_pkt = build_test_ipv4_tcp(peer_vip, local_vip, 40000, 5432, None, b"pg");
        assert_eq!(
            TunFirewall::check_ingress(&ok_pkt, local_vip, peer_vip, false, &perms),
            FirewallVerdict::Allow
        );

        let ssh_pkt = build_test_ipv4_tcp(peer_vip, local_vip, 40001, 22, None, b"ssh");
        assert_eq!(
            TunFirewall::check_ingress(&ssh_pkt, local_vip, peer_vip, false, &perms),
            FirewallVerdict::DropUnauthorizedTarget
        );

        let spoof_pkt = build_test_ipv4_tcp(spoof_vip, local_vip, 40002, 5432, None, b"pg");
        assert_eq!(
            TunFirewall::check_ingress(&spoof_pkt, local_vip, peer_vip, false, &perms),
            FirewallVerdict::DropSpoofedSource
        );
    }

    #[test]
    fn tcp_syn_mss_clamping_updates_value() {
        let mut syn = build_test_ipv4_tcp(
            "100.64.0.1".parse().unwrap(),
            "100.64.0.2".parse().unwrap(),
            50000,
            443,
            Some(1460),
            &[],
        );
        assert!(clamp_tcp_syn_mss(&mut syn, 1200));
        assert_eq!(u16::from_be_bytes([syn[42], syn[43]]), 1200);
        // Second clamp with higher limit is a no-op.
        assert!(!clamp_tcp_syn_mss(&mut syn, 1280));
    }

    #[test]
    fn firewall_exit_server_allows_public_and_blocks_loopback_spoof() {
        let local_vip: Ipv4Addr = "100.64.0.2".parse().unwrap();
        let peer_vip: Ipv4Addr = "100.64.0.1".parse().unwrap();
        let perms = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::Tun, Capability::ExitNode]),
            allowed_targets: vec![],
            allowed_actions: None,
            virtual_display_only: false,
        };

        let public_pkt =
            build_test_ipv4_tcp(peer_vip, "1.1.1.1".parse().unwrap(), 51000, 443, None, b"hi");
        assert_eq!(
            TunFirewall::check_ingress_with_exit(&public_pkt, local_vip, peer_vip, false, true, &perms),
            FirewallVerdict::Allow
        );

        let loopback_pkt =
            build_test_ipv4_tcp(peer_vip, "127.0.0.1".parse().unwrap(), 51001, 22, None, b"ssrf");
        assert_eq!(
            TunFirewall::check_ingress_with_exit(
                &loopback_pkt,
                local_vip,
                peer_vip,
                false,
                true,
                &perms
            ),
            FirewallVerdict::DropUnauthorizedTarget
        );

        // Return traffic from active exit node to local_vip is allowed even with public src_ip.
        let return_pkt =
            build_test_ipv4_tcp("1.1.1.1".parse().unwrap(), local_vip, 443, 51000, None, b"ok");
        assert_eq!(
            TunFirewall::check_ingress_with_exit(&return_pkt, local_vip, peer_vip, true, false, &perms),
            FirewallVerdict::Allow
        );
    }

    #[test]
    fn firewall_subnet_router_enforces_advertised_boundaries_and_return_traffic() {
        let local_vip: Ipv4Addr = "100.64.0.1".parse().unwrap();
        let peer_vip: Ipv4Addr = "100.64.0.5".parse().unwrap();
        let home_lan: Ipv4Cidr = "192.168.31.0/24".parse().unwrap();
        let perms = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::Tun]),
            allowed_targets: vec![],
            allowed_actions: None,
            virtual_display_only: false,
        };

        // 1. Subnet router (advertising 192.168.31.0/24, NOT exit) allows traffic into 192.168.31.1
        let to_lan =
            build_test_ipv4_tcp(peer_vip, "192.168.31.1".parse().unwrap(), 50000, 80, None, b"get");
        assert_eq!(
            TunFirewall::check_ingress_with_routes(
                &to_lan,
                local_vip,
                peer_vip,
                false,
                false,
                &[],
                &[home_lan],
                &perms
            ),
            FirewallVerdict::Allow
        );

        // 2. Unadvertised subnet (10.0.0.5) must be strictly denied when not an exit server!
        let to_other =
            build_test_ipv4_tcp(peer_vip, "10.0.0.5".parse().unwrap(), 50001, 22, None, b"no");
        assert_eq!(
            TunFirewall::check_ingress_with_routes(
                &to_other,
                local_vip,
                peer_vip,
                false,
                false,
                &[],
                &[home_lan],
                &perms
            ),
            FirewallVerdict::DropUnauthorizedTarget
        );

        // 3. Client side accepts return traffic from peer's advertised subnet (192.168.31.1 -> client)
        let lan_reply =
            build_test_ipv4_tcp("192.168.31.1".parse().unwrap(), peer_vip, 80, 50000, None, b"200");
        assert_eq!(
            TunFirewall::check_ingress_with_routes(
                &lan_reply,
                peer_vip,
                local_vip,
                false,
                false,
                &[home_lan],
                &[],
                &perms
            ),
            FirewallVerdict::Allow
        );

        // 4. Spoofed source outside peer's advertised subnet is rejected on client side!
        let spoof_reply =
            build_test_ipv4_tcp("192.168.99.1".parse().unwrap(), peer_vip, 80, 50000, None, b"bad");
        assert_eq!(
            TunFirewall::check_ingress_with_routes(
                &spoof_reply,
                peer_vip,
                local_vip,
                false,
                false,
                &[home_lan],
                &[],
                &perms
            ),
            FirewallVerdict::DropSpoofedSource
        );
    }
}
