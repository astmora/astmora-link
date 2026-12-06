//! 局域网单播 Ping/Pong 探测（规避 Android 11+ getifaddrs netlink 限制）。

use serde::Serialize;
use session::control;
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};
use wire::{Kind, Opener, Sealer};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiscoveredPeer {
    pub addr: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub w: u16,
    pub h: u16,
    pub fps: u32,
    pub rtt_ms: u32,
}

fn parse_local_ipv4s(csv: &str) -> (HashSet<Ipv4Addr>, Vec<[u8; 3]>) {
    let mut self_ips = HashSet::new();
    let mut prefixes: Vec<[u8; 3]> = Vec::new();
    for raw in csv.split([',', ';', ' ', '\n', '\r', '\t']) {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let Ok(ip) = s.parse::<Ipv4Addr>() else {
            continue;
        };
        let [a, b, c, _] = ip.octets();
        if a == 127 || (a == 169 && b == 254) || ip.is_unspecified() {
            continue;
        }
        self_ips.insert(ip);
        let p = [a, b, c];
        if !prefixes.contains(&p) && prefixes.len() < 4 {
            prefixes.push(p);
        }
    }
    (self_ips, prefixes)
}

fn parse_extra_targets(csv: &str, default_port: u16) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for raw in csv.split([',', ';', ' ', '\n', '\r', '\t']) {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let with_port = if s.parse::<SocketAddr>().is_ok() {
            s.to_string()
        } else if s.starts_with('[') && !s.contains("]:") {
            format!("{s}:{default_port}")
        } else if !s.contains(':') {
            format!("{s}:{default_port}")
        } else {
            s.to_string()
        };
        if let Ok(addrs) = with_port.to_socket_addrs() {
            for sa in addrs {
                if sa.is_ipv4() && !out.contains(&sa) {
                    out.push(sa);
                }
            }
        }
    }
    out
}

/// 向指定目标列表发送单播 Ping 并等待 Pong 响应。
pub fn probe_targets(
    targets: &[SocketAddr],
    self_ips: &HashSet<Ipv4Addr>,
    timeout: Duration,
) -> Vec<DiscoveredPeer> {
    if targets.is_empty() {
        return Vec::new();
    }
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(20)));

    let mut sealer = Sealer::plain();
    let mut ping_pkt = Vec::with_capacity(64);
    sealer.seal(
        Kind::Control,
        &control::encode(&control::Msg::Ping { v: 1 }),
        &mut ping_pkt,
    );

    let started = Instant::now();
    let send_sock = sock.try_clone().ok();
    let send_targets = targets.to_vec();
    let send_pkt = ping_pkt.clone();
    let tx_thread = send_sock.map(|ss| {
        std::thread::Builder::new()
            .name("moradesk-andr-probe-tx".into())
            .spawn(move || {
                for sa in send_targets {
                    let _ = ss.send_to(&send_pkt, sa);
                }
            })
            .ok()
    });
    if tx_thread.is_none() {
        for sa in targets {
            let _ = sock.send_to(&ping_pkt, sa);
        }
    }

    let deadline = started + timeout.clamp(Duration::from_millis(100), Duration::from_millis(3000));
    let mut opener = Opener::plain();
    let mut rbuf = [0u8; 1024];
    let mut found: HashMap<String, DiscoveredPeer> = HashMap::new();

    while Instant::now() < deadline {
        match sock.recv_from(&mut rbuf) {
            Ok((n, from)) => {
                if let SocketAddr::V4(v4) = from {
                    if self_ips.contains(v4.ip()) {
                        continue;
                    }
                }
                let Ok((kind, body)) = opener.open(&rbuf[..n]) else {
                    continue;
                };
                if kind != Kind::Control {
                    continue;
                }
                if let Some(control::Msg::Pong {
                    w,
                    h,
                    fps,
                    device_id,
                    hostname,
                    platform,
                    ..
                }) = control::decode(&body)
                {
                    let addr = from.to_string();
                    let ip = from.ip().to_string();
                    let rtt_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                    let clean_host = hostname
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let clean_dev_id = device_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let norm_plat = platform
                        .as_deref()
                        .and_then(session::identity::normalize_platform)
                        .map(ToString::to_string);
                    let display_name = clean_host
                        .clone()
                        .unwrap_or_else(|| format!("moradesk@{ip}"));
                    found.entry(addr.clone()).or_insert(DiscoveredPeer {
                        addr,
                        name: display_name,
                        device_id: clean_dev_id,
                        hostname: clean_host,
                        platform: norm_plat,
                        w,
                        h,
                        fps,
                        rtt_ms,
                    });
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }

    if let Some(Some(handle)) = tx_thread {
        let _ = handle.join();
    }

    let mut peers: Vec<DiscoveredPeer> = found.into_values().collect();
    peers.sort_by(|a, b| a.rtt_ms.cmp(&b.rtt_ms).then_with(|| a.addr.cmp(&b.addr)));
    peers
}

/// 扫描本机所属 `/24` 网段与额外目标，返回 JSON 数组字符串。
pub fn probe_lan(
    local_ipv4_csv: &str,
    extra_targets_csv: &str,
    port: u16,
    timeout_ms: u32,
) -> String {
    let scan_port = if port == 0 { 5556 } else { port };
    let (self_ips, prefixes) = parse_local_ipv4s(local_ipv4_csv);
    let mut targets: Vec<SocketAddr> = Vec::new();
    let mut seen: HashSet<SocketAddr> = HashSet::new();

    for [a, b, c] in prefixes {
        for d in 1u8..=254u8 {
            let ip = Ipv4Addr::new(a, b, c, d);
            if self_ips.contains(&ip) {
                continue;
            }
            let sa = SocketAddr::from((ip, scan_port));
            if seen.insert(sa) {
                targets.push(sa);
            }
            if scan_port != 5556 {
                let sa_def = SocketAddr::from((ip, 5556));
                if seen.insert(sa_def) {
                    targets.push(sa_def);
                }
            }
        }
    }

    for sa in parse_extra_targets(extra_targets_csv, scan_port) {
        if seen.insert(sa) {
            targets.push(sa);
        }
    }

    let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(100, 3000)));
    let peers = probe_targets(&targets, &self_ips, timeout);
    serde_json::to_string(&peers).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_ipv4_prefixes_and_skips_loopback_and_link_local() {
        let (self_ips, prefixes) =
            parse_local_ipv4s("127.0.0.1, 169.254.1.5, 192.168.31.88, 10.0.0.4");
        assert!(self_ips.contains(&Ipv4Addr::new(192, 168, 31, 88)));
        assert!(self_ips.contains(&Ipv4Addr::new(10, 0, 0, 4)));
        assert_eq!(self_ips.len(), 2);
        assert_eq!(prefixes, vec![[192, 168, 31], [10, 0, 0]]);
    }
}
