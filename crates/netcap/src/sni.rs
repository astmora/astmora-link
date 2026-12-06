use std::net::Ipv4Addr;

/// Extracts the TLS Server Name Indication (SNI) hostname from an initial TLS ClientHello buffer.
/// Bounds-checked across arbitrary truncated buffers; returns `None` if not a TLS ClientHello
/// or if no `server_name` extension is present.
pub fn parse_client_hello_sni(buf: &[u8]) -> Option<String> {
    if buf.len() < 5 {
        return None;
    }
    // TLS Record: ContentType Handshake (22), Version 0x03 0x00..=0x04
    if buf[0] != 0x16 || buf[1] != 0x03 {
        return None;
    }
    let record_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
    let record_end = (5 + record_len).min(buf.len());
    let hs = &buf[5..record_end];
    if hs.len() < 4 || hs[0] != 0x01 {
        return None;
    }
    let hs_len = ((hs[1] as usize) << 16) | ((hs[2] as usize) << 8) | (hs[3] as usize);
    let body_end = (4 + hs_len).min(hs.len());
    let mut cur = &hs[4..body_end];

    // ClientHello: legacy_version(2) + random(32)
    if cur.len() < 34 {
        return None;
    }
    cur = &cur[34..];

    // legacy_session_id: u8 len + bytes
    let sid_len = *cur.first()? as usize;
    cur = cur.get(1 + sid_len..)?;

    // cipher_suites: u16 len + bytes
    if cur.len() < 2 {
        return None;
    }
    let cs_len = u16::from_be_bytes([cur[0], cur[1]]) as usize;
    cur = cur.get(2 + cs_len..)?;

    // compression_methods: u8 len + bytes
    let comp_len = *cur.first()? as usize;
    cur = cur.get(1 + comp_len..)?;

    // extensions: u16 len + list
    if cur.len() < 2 {
        return None;
    }
    let ext_total = u16::from_be_bytes([cur[0], cur[1]]) as usize;
    let mut ext = cur.get(2..2 + ext_total).or_else(|| cur.get(2..))?;

    while ext.len() >= 4 {
        let ext_type = u16::from_be_bytes([ext[0], ext[1]]);
        let ext_len = u16::from_be_bytes([ext[2], ext[3]]) as usize;
        let payload = ext.get(4..4 + ext_len)?;
        ext = &ext[4 + ext_len..];

        if ext_type == 0x0000 {
            // server_name list: u16 list_len + entries(u8 name_type, u16 name_len, bytes)
            if payload.len() < 2 {
                return None;
            }
            let list_len = u16::from_be_bytes([payload[0], payload[1]]) as usize;
            let mut list = payload.get(2..2 + list_len).or_else(|| payload.get(2..))?;
            while list.len() >= 3 {
                let name_type = list[0];
                let name_len = u16::from_be_bytes([list[1], list[2]]) as usize;
                let name_bytes = list.get(3..3 + name_len)?;
                list = &list[3 + name_len..];
                if name_type == 0x00 {
                    let s = std::str::from_utf8(name_bytes).ok()?.trim();
                    if !s.is_empty() {
                        return Some(s.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct ParsedDns {
    pub is_response: bool,
    pub rcode: u8,
    pub domain: String,
    pub answers: Vec<Ipv4Addr>,
}

/// Parses a UDP DNS query/response payload, extracting the primary questioned domain
/// and any IPv4 `A` record answers (with compression-pointer loop protection).
pub fn parse_dns_packet(udp_payload: &[u8]) -> Option<ParsedDns> {
    if udp_payload.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([udp_payload[2], udp_payload[3]]);
    let is_response = (flags & 0x8000) != 0;
    let rcode = (flags & 0x000F) as u8;
    let qdcount = u16::from_be_bytes([udp_payload[4], udp_payload[5]]);
    let ancount = u16::from_be_bytes([udp_payload[6], udp_payload[7]]);
    if qdcount == 0 {
        return None;
    }

    let mut pos = 12usize;
    let (domain, next_pos) = read_dns_name(udp_payload, pos)?;
    pos = next_pos;
    // Skip QTYPE(2) + QCLASS(2)
    pos = pos.checked_add(4)?;
    if pos > udp_payload.len() {
        return None;
    }
    // Skip extra questions if any
    for _ in 1..qdcount {
        let (_, np) = read_dns_name(udp_payload, pos)?;
        pos = np.checked_add(4)?;
        if pos > udp_payload.len() {
            return Some(ParsedDns {
                is_response,
                rcode,
                domain,
                answers: Vec::new(),
            });
        }
    }

    let mut answers = Vec::new();
    if is_response {
        for _ in 0..ancount {
            let Some((_, np)) = read_dns_name(udp_payload, pos) else {
                break;
            };
            if np + 10 > udp_payload.len() {
                break;
            }
            let rtype = u16::from_be_bytes([udp_payload[np], udp_payload[np + 1]]);
            let rclass = u16::from_be_bytes([udp_payload[np + 2], udp_payload[np + 3]]);
            let rdlen = u16::from_be_bytes([udp_payload[np + 8], udp_payload[np + 9]]) as usize;
            let rdata_start = np + 10;
            let rdata_end = rdata_start + rdlen;
            if rdata_end > udp_payload.len() {
                break;
            }
            if rtype == 1 && rclass == 1 && rdlen == 4 {
                answers.push(Ipv4Addr::new(
                    udp_payload[rdata_start],
                    udp_payload[rdata_start + 1],
                    udp_payload[rdata_start + 2],
                    udp_payload[rdata_start + 3],
                ));
            }
            pos = rdata_end;
        }
    }

    Some(ParsedDns {
        is_response,
        rcode,
        domain,
        answers,
    })
}

fn read_dns_name(pkt: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut end_pos = None;
    let mut jumps = 0usize;

    loop {
        let len_byte = *pkt.get(pos)?;
        if len_byte == 0 {
            if end_pos.is_none() {
                end_pos = Some(pos + 1);
            }
            break;
        }
        if (len_byte & 0xC0) == 0xC0 {
            let b2 = *pkt.get(pos + 1)?;
            let ptr = (((len_byte & 0x3F) as usize) << 8) | (b2 as usize);
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            jumps += 1;
            if jumps > 16 || ptr >= pkt.len() {
                return None;
            }
            pos = ptr;
            continue;
        }
        if (len_byte & 0xC0) != 0 {
            return None;
        }
        let label_len = len_byte as usize;
        let label_bytes = pkt.get(pos + 1..pos + 1 + label_len)?;
        let label = std::str::from_utf8(label_bytes).ok()?;
        labels.push(label.to_ascii_lowercase());
        pos += 1 + label_len;
        if labels.len() > 64 {
            return None;
        }
    }

    let domain = labels.join(".");
    if domain.is_empty() {
        return None;
    }
    Some((domain, end_pos.unwrap_or(pos)))
}
