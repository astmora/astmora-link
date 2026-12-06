use std::{
    collections::{HashMap, VecDeque},
    net::Ipv4Addr,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    models::{DnsRecordSummary, L3FlowSummary, PcapStatsSnapshot},
    sni::{parse_client_hello_sni, parse_dns_packet},
};

const MAX_PCAP_PACKETS: usize = 8192;
const MAX_PCAP_BYTES: usize = 16 * 1024 * 1024;
const MAX_FLOWS: usize = 2048;
const MAX_DNS_RECORDS: usize = 200;
const MAX_IP_DOMAIN_CACHE: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FlowKey {
    proto: u8,
    local_ip: Ipv4Addr,
    local_port: u16,
    remote_ip: Ipv4Addr,
    remote_port: u16,
}

impl FlowKey {
    fn key_string(&self) -> String {
        format!(
            "{}:{}:{}->{}:{}",
            proto_name(self.proto),
            self.local_ip,
            self.local_port,
            self.remote_ip,
            self.remote_port
        )
    }
}

struct RecordedPacket {
    ts_sec: u32,
    ts_usec: u32,
    data: Vec<u8>,
}

struct PcapInner {
    packets: VecDeque<RecordedPacket>,
    total_bytes: usize,
    dropped_packets: u64,
    flows: HashMap<FlowKey, L3FlowSummary>,
    dns_records: VecDeque<DnsRecordSummary>,
    ip_to_domain: HashMap<Ipv4Addr, String>,
    ip_to_domain_order: VecDeque<Ipv4Addr>,
}

impl PcapInner {
    fn new() -> Self {
        Self {
            packets: VecDeque::with_capacity(256),
            total_bytes: 0,
            dropped_packets: 0,
            flows: HashMap::new(),
            dns_records: VecDeque::with_capacity(64),
            ip_to_domain: HashMap::new(),
            ip_to_domain_order: VecDeque::new(),
        }
    }
}

/// Bounded L3 packet ring buffer + bidirectional 5-tuple flow table + DNS/SNI correlation
/// exporting standard Wireshark libpcap v2.4 (`LINKTYPE_RAW = 101`).
pub struct PcapRing {
    inner: Mutex<PcapInner>,
}

impl Default for PcapRing {
    fn default() -> Self {
        Self::new()
    }
}

impl PcapRing {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PcapInner::new()),
        }
    }

    pub fn record_ipv4_packet(&self, is_egress: bool, pkt: &[u8]) {
        if pkt.len() < 20 || (pkt[0] >> 4) != 4 {
            return;
        }
        let ihl = ((pkt[0] & 0x0F) as usize) * 4;
        if ihl < 20 || pkt.len() < ihl {
            return;
        }
        let total_len = (u16::from_be_bytes([pkt[2], pkt[3]]) as usize).min(pkt.len());
        if total_len < ihl {
            return;
        }

        let proto = pkt[9];
        let src_ip = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
        let dst_ip = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);
        let (src_port, dst_port, payload) = extract_ports_and_payload(proto, &pkt[ihl..total_len]);

        let (local_ip, local_port, remote_ip, remote_port) = if is_egress {
            (src_ip, src_port, dst_ip, dst_port)
        } else {
            (dst_ip, dst_port, src_ip, src_port)
        };

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let now_ms = now.as_millis() as i64;
        let ts_sec = now.as_secs().min(u32::MAX as u64) as u32;
        let ts_usec = now.subsec_micros();

        let dns_parsed = if proto == 17 && (src_port == 53 || dst_port == 53) {
            parse_dns_packet(payload)
        } else {
            None
        };

        let sni = if is_egress && proto == 6 && !payload.is_empty() {
            parse_client_hello_sni(payload)
        } else {
            None
        };

        let raw_slice = &pkt[..total_len];
        let mut guard = self.inner.lock().unwrap();

        if let Some(dns) = dns_parsed
            && dns.is_response
        {
            let answer_strs: Vec<String> = dns.answers.iter().map(ToString::to_string).collect();
            for ip in &dns.answers {
                if !guard.ip_to_domain.contains_key(ip) {
                    while guard.ip_to_domain_order.len() >= MAX_IP_DOMAIN_CACHE {
                        if let Some(old_ip) = guard.ip_to_domain_order.pop_front() {
                            guard.ip_to_domain.remove(&old_ip);
                        }
                    }
                    guard.ip_to_domain_order.push_back(*ip);
                }
                guard.ip_to_domain.insert(*ip, dns.domain.clone());
            }
            if guard.dns_records.len() >= MAX_DNS_RECORDS {
                guard.dns_records.pop_front();
            }
            guard.dns_records.push_back(DnsRecordSummary {
                timestamp_ms: now_ms,
                domain: dns.domain,
                answers: answer_strs,
                rcode: dns.rcode,
            });
        }

        let fkey = FlowKey {
            proto,
            local_ip,
            local_port,
            remote_ip,
            remote_port,
        };
        let mapped_domain = guard.ip_to_domain.get(&remote_ip).cloned();
        if !guard.flows.contains_key(&fkey) && guard.flows.len() >= MAX_FLOWS {
            if let Some(oldest_k) = guard
                .flows
                .iter()
                .min_by_key(|(_, v)| v.last_seen_ms)
                .map(|(k, _)| k.clone())
            {
                guard.flows.remove(&oldest_k);
            }
        }
        let flow = guard.flows.entry(fkey.clone()).or_insert_with(|| L3FlowSummary {
            key: fkey.key_string(),
            proto: proto_name(proto).to_string(),
            src_ip: local_ip.to_string(),
            src_port: local_port,
            dst_ip: remote_ip.to_string(),
            dst_port: remote_port,
            domain: mapped_domain.clone(),
            sni: None,
            tx_packets: 0,
            rx_packets: 0,
            tx_bytes: 0,
            rx_bytes: 0,
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
        });
        if flow.domain.is_none() {
            flow.domain = mapped_domain;
        }
        if flow.sni.is_none() && sni.is_some() {
            flow.sni = sni;
        }
        flow.last_seen_ms = now_ms;
        if is_egress {
            flow.tx_packets = flow.tx_packets.saturating_add(1);
            flow.tx_bytes = flow.tx_bytes.saturating_add(total_len as u64);
        } else {
            flow.rx_packets = flow.rx_packets.saturating_add(1);
            flow.rx_bytes = flow.rx_bytes.saturating_add(total_len as u64);
        }

        while guard.packets.len() >= MAX_PCAP_PACKETS
            || guard.total_bytes.saturating_add(raw_slice.len()) > MAX_PCAP_BYTES
        {
            if let Some(evicted) = guard.packets.pop_front() {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.data.len());
                guard.dropped_packets = guard.dropped_packets.saturating_add(1);
            } else {
                break;
            }
        }
        if raw_slice.len() <= MAX_PCAP_BYTES {
            guard.total_bytes = guard.total_bytes.saturating_add(raw_slice.len());
            guard.packets.push_back(RecordedPacket {
                ts_sec,
                ts_usec,
                data: raw_slice.to_vec(),
            });
        }
    }

    pub fn stats(&self) -> PcapStatsSnapshot {
        let guard = self.inner.lock().unwrap();
        PcapStatsSnapshot {
            packet_count: guard.packets.len(),
            total_bytes: guard.total_bytes,
            dropped_packets: guard.dropped_packets,
            flow_count: guard.flows.len(),
            dns_count: guard.dns_records.len(),
        }
    }

    pub fn flows_and_dns(&self, limit: usize) -> (Vec<L3FlowSummary>, Vec<DnsRecordSummary>) {
        let guard = self.inner.lock().unwrap();
        let mut flows: Vec<L3FlowSummary> = guard.flows.values().cloned().collect();
        flows.sort_by(|a, b| b.last_seen_ms.cmp(&a.last_seen_ms));
        flows.truncate(limit.clamp(1, MAX_FLOWS));

        let mut dns: Vec<DnsRecordSummary> = guard.dns_records.iter().rev().cloned().collect();
        dns.truncate(limit.clamp(1, MAX_DNS_RECORDS));
        (flows, dns)
    }

    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap();
        guard.packets.clear();
        guard.total_bytes = 0;
        guard.dropped_packets = 0;
        guard.flows.clear();
        guard.dns_records.clear();
    }

    /// Exports all captured L3 packets as a standard libpcap v2.4 byte stream
    /// (`magic 0xa1b2c3d4`, `LINKTYPE_RAW = 101`) ready for Wireshark.
    pub fn export_pcap(&self) -> Vec<u8> {
        let guard = self.inner.lock().unwrap();
        let est = 24 + guard.total_bytes + guard.packets.len() * 16;
        let mut out = Vec::with_capacity(est);

        // Global header (24 bytes, little-endian)
        out.extend_from_slice(&0xa1b2c3d4u32.to_le_bytes()); // magic_number
        out.extend_from_slice(&2u16.to_le_bytes()); // version_major
        out.extend_from_slice(&4u16.to_le_bytes()); // version_minor
        out.extend_from_slice(&0i32.to_le_bytes()); // thiszone
        out.extend_from_slice(&0u32.to_le_bytes()); // sigfigs
        out.extend_from_slice(&65535u32.to_le_bytes()); // snaplen
        out.extend_from_slice(&101u32.to_le_bytes()); // LINKTYPE_RAW

        for pkt in &guard.packets {
            let cap_len = pkt.data.len().min(65535) as u32;
            out.extend_from_slice(&pkt.ts_sec.to_le_bytes());
            out.extend_from_slice(&pkt.ts_usec.to_le_bytes());
            out.extend_from_slice(&cap_len.to_le_bytes());
            out.extend_from_slice(&(pkt.data.len() as u32).to_le_bytes());
            out.extend_from_slice(&pkt.data[..cap_len as usize]);
        }
        out
    }
}

fn proto_name(proto: u8) -> &'static str {
    match proto {
        1 => "ICMP",
        6 => "TCP",
        17 => "UDP",
        58 => "ICMPv6",
        _ => "IP",
    }
}

fn extract_ports_and_payload(proto: u8, l4: &[u8]) -> (u16, u16, &[u8]) {
    match proto {
        6 => {
            if l4.len() < 20 {
                return (0, 0, &[]);
            }
            let src_port = u16::from_be_bytes([l4[0], l4[1]]);
            let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
            let data_off = (((l4[12] >> 4) as usize) * 4).clamp(20, l4.len());
            (src_port, dst_port, &l4[data_off..])
        }
        17 => {
            if l4.len() < 8 {
                return (0, 0, &[]);
            }
            let src_port = u16::from_be_bytes([l4[0], l4[1]]);
            let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
            let udp_len = (u16::from_be_bytes([l4[4], l4[5]]) as usize).min(l4.len());
            let payload = if udp_len >= 8 { &l4[8..udp_len] } else { &[] };
            (src_port, dst_port, payload)
        }
        _ => (0, 0, &[]),
    }
}
