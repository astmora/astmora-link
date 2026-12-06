//! Pure-Rust RFC 5389 STUN codec (IPv4 & IPv6 `XOR-MAPPED-ADDRESS`).
//! Adapted cleanly from `astmora-link` without any TUN or mesh coupling.

use rand::RngCore;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;

const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS_RESPONSE: u16 = 0x0101;
const MAGIC_COOKIE: u32 = 0x2112_A442;
const MAPPED_ADDRESS: u16 = 0x0001;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const HEADER_BYTES: usize = 20;

pub type TransactionId = [u8; 12];

pub fn is_stun_message(packet: &[u8]) -> bool {
    packet.len() >= HEADER_BYTES
        && (packet[0] & 0b1100_0000) == 0
        && packet[4..8] == MAGIC_COOKIE.to_be_bytes()
}

pub fn binding_request() -> (TransactionId, [u8; HEADER_BYTES]) {
    let mut tx_id = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut tx_id);
    let mut pkt = [0u8; HEADER_BYTES];
    pkt[..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    pkt[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(&tx_id);
    (tx_id, pkt)
}

pub fn parse_binding_request(packet: &[u8]) -> Option<TransactionId> {
    let (msg_type, tx_id, attrs) = parse_header(packet).ok()?;
    (msg_type == BINDING_REQUEST && attrs.len().is_multiple_of(4)).then_some(tx_id)
}

pub fn binding_success_response(tx_id: TransactionId, mapped_addr: SocketAddr) -> Vec<u8> {
    let attr_val = encode_xor_mapped_address(tx_id, mapped_addr);
    let attr_len = attr_val.len();
    let msg_len = 4 + attr_len;
    let mut pkt = Vec::with_capacity(HEADER_BYTES + msg_len);
    pkt.extend_from_slice(&BINDING_SUCCESS_RESPONSE.to_be_bytes());
    pkt.extend_from_slice(&(msg_len as u16).to_be_bytes());
    pkt.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    pkt.extend_from_slice(&tx_id);
    pkt.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
    pkt.extend_from_slice(&(attr_len as u16).to_be_bytes());
    pkt.extend_from_slice(&attr_val);
    pkt
}

pub fn parse_binding_success(
    packet: &[u8],
) -> Result<Option<(TransactionId, SocketAddr)>, String> {
    let (msg_type, tx_id, attrs) = parse_header(packet)?;
    if msg_type != BINDING_SUCCESS_RESPONSE {
        return Ok(None);
    }
    let mut offset = 0;
    let mut fallback_mapped: Option<SocketAddr> = None;
    while offset + 4 <= attrs.len() {
        let attr_type = u16::from_be_bytes([attrs[offset], attrs[offset + 1]]);
        let length = u16::from_be_bytes([attrs[offset + 2], attrs[offset + 3]]) as usize;
        let val_start = offset + 4;
        let val_end = val_start + length;
        if val_end > attrs.len() {
            return Err("STUN attribute out of bounds".into());
        }
        if attr_type == XOR_MAPPED_ADDRESS {
            return decode_xor_mapped_address(tx_id, &attrs[val_start..val_end])
                .map(|addr| Some((tx_id, addr)));
        }
        if attr_type == MAPPED_ADDRESS && fallback_mapped.is_none() {
            fallback_mapped = decode_mapped_address(&attrs[val_start..val_end]).ok();
        }
        offset = val_end + (4 - length % 4) % 4;
    }
    if let Some(addr) = fallback_mapped {
        return Ok(Some((tx_id, addr)));
    }
    Err("STUN response missing XOR-MAPPED-ADDRESS".into())
}

fn normalize_socket_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
        SocketAddr::V4(_) => addr,
    }
}

fn is_transient_udp_recv_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::NetworkUnreachable
    )
}

/// Probes a STUN server using an already-bound UDP socket to discover its external NAT mapping.
pub async fn probe_mapped_addr(
    socket: &UdpSocket,
    stun_server: SocketAddr,
    timeout: Duration,
) -> std::io::Result<SocketAddr> {
    let (tx_id, req) = binding_request();
    socket.send_to(&req, stun_server).await?;
    let expected_peer = normalize_socket_addr(stun_server);
    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "STUN probe timed out",
            ));
        }
        let (n, from) = match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) if is_transient_udp_recv_err(&e) => continue,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "STUN probe timed out",
                ));
            }
        };
        if normalize_socket_addr(from) != expected_peer {
            continue;
        }
        if let Ok(Some((resp_id, mapped))) = parse_binding_success(&buf[..n])
            && resp_id == tx_id
        {
            return Ok(mapped);
        }
    }
}

fn parse_header(packet: &[u8]) -> Result<(u16, TransactionId, &[u8]), String> {
    if packet.len() < HEADER_BYTES {
        return Err("STUN message shorter than header".into());
    }
    if (packet[0] & 0b1100_0000) != 0 {
        return Err("invalid STUN header bits".into());
    }
    let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if !msg_len.is_multiple_of(4) || packet.len() != HEADER_BYTES + msg_len {
        return Err("invalid STUN message length".into());
    }
    if u32::from_be_bytes(packet[4..8].try_into().unwrap()) != MAGIC_COOKIE {
        return Err("invalid STUN magic cookie".into());
    }
    let tx_id: TransactionId = packet[8..20].try_into().unwrap();
    Ok((
        u16::from_be_bytes([packet[0], packet[1]]),
        tx_id,
        &packet[HEADER_BYTES..],
    ))
}

fn encode_xor_mapped_address(tx_id: TransactionId, mapped_addr: SocketAddr) -> Vec<u8> {
    let port = mapped_addr.port() ^ (MAGIC_COOKIE >> 16) as u16;
    let mut out = vec![0, if mapped_addr.is_ipv4() { 0x01 } else { 0x02 }];
    out.extend_from_slice(&port.to_be_bytes());
    match mapped_addr.ip() {
        IpAddr::V4(ip) => {
            for (b, m) in ip.octets().into_iter().zip(MAGIC_COOKIE.to_be_bytes()) {
                out.push(b ^ m);
            }
        }
        IpAddr::V6(ip) => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(&tx_id);
            for (b, m) in ip.octets().into_iter().zip(mask) {
                out.push(b ^ m);
            }
        }
    }
    out
}

fn decode_mapped_address(value: &[u8]) -> Result<SocketAddr, String> {
    if value.len() < 4 || value[0] != 0 {
        return Err("invalid MAPPED-ADDRESS header".into());
    }
    let port = u16::from_be_bytes([value[2], value[3]]);
    let ip = match (value[1], value.len()) {
        (0x01, 8) => IpAddr::V4(Ipv4Addr::new(value[4], value[5], value[6], value[7])),
        (0x02, 20) => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&value[4..20]);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return Err("invalid MAPPED-ADDRESS family/length".into()),
    };
    Ok(SocketAddr::new(ip, port))
}

fn decode_xor_mapped_address(tx_id: TransactionId, value: &[u8]) -> Result<SocketAddr, String> {
    if value.len() < 4 || value[0] != 0 {
        return Err("invalid XOR-MAPPED-ADDRESS header".into());
    }
    let port = u16::from_be_bytes([value[2], value[3]]) ^ (MAGIC_COOKIE >> 16) as u16;
    let ip = match (value[1], value.len()) {
        (0x01, 8) => {
            let mut octets = [0u8; 4];
            let cookie = MAGIC_COOKIE.to_be_bytes();
            for i in 0..4 {
                octets[i] = value[4 + i] ^ cookie[i];
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        (0x02, 20) => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(&tx_id);
            let mut octets = [0u8; 16];
            for i in 0..16 {
                octets[i] = value[4 + i] ^ mask[i];
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return Err("invalid XOR-MAPPED-ADDRESS family/length".into()),
    };
    Ok(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_ipv4_and_ipv6_roundtrip() {
        let (tx_id, req) = binding_request();
        assert!(is_stun_message(&req));
        assert_eq!(parse_binding_request(&req), Some(tx_id));
        for addr in [
            "203.0.113.19:45678".parse().unwrap(),
            "[2001:db8::19]:45678".parse().unwrap(),
        ] {
            let resp = binding_success_response(tx_id, addr);
            assert_eq!(parse_binding_success(&resp).unwrap(), Some((tx_id, addr)));
        }
    }

    #[test]
    fn transient_udp_recv_error_classification() {
        for kind in [
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::ConnectionRefused,
            std::io::ErrorKind::HostUnreachable,
            std::io::ErrorKind::NetworkUnreachable,
            std::io::ErrorKind::Interrupted,
        ] {
            assert!(is_transient_udp_recv_err(&std::io::Error::from(kind)));
        }
        assert!(!is_transient_udp_recv_err(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
    }

    #[tokio::test]
    async fn probe_mapped_addr_rejects_spoofed_sender_and_accepts_real_server() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let spoofer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        let expected_mapped: SocketAddr = "198.51.100.7:41234".parse().unwrap();
        let spoofed_mapped: SocketAddr = "203.0.113.99:9999".parse().unwrap();

        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            let tx_id = parse_binding_request(&buf[..n]).unwrap();
            // Send spoofed reply with matching tx_id from a DIFFERENT socket first!
            let spoof_resp = binding_success_response(tx_id, spoofed_mapped);
            spoofer.send_to(&spoof_resp, peer).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            // Now send genuine reply from the real STUN server socket.
            let real_resp = binding_success_response(tx_id, expected_mapped);
            server.send_to(&real_resp, peer).await.unwrap();
        });

        let mapped = probe_mapped_addr(&client, server_addr, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(mapped, expected_mapped);
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn probe_mapped_addr_works_over_ipv6_loopback() {
        let Ok(server) = UdpSocket::bind("[::1]:0").await else {
            // Skip cleanly on environments without IPv6 loopback enabled.
            return;
        };
        let server_addr = server.local_addr().unwrap();
        let client = UdpSocket::bind("[::1]:0").await.unwrap();
        let expected_mapped: SocketAddr = "[2001:db8::42]:54321".parse().unwrap();

        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            let tx_id = parse_binding_request(&buf[..n]).unwrap();
            let resp = binding_success_response(tx_id, expected_mapped);
            server.send_to(&resp, peer).await.unwrap();
        });

        let mapped = probe_mapped_addr(&client, server_addr, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(mapped, expected_mapped);
        server_task.await.unwrap();
    }
}
