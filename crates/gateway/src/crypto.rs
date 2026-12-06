//! AES-256-GCM at-rest secret encryption, ECDSA P-256 PKCS#8 generation,
//! PKCS#10 CSR encoding (for ACME), self-signed X.509 v3 generation, and
//! minimal ASN.1 DER X.509 certificate metadata inspection.

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use rand::RngCore;
use ring::{
    rand::SystemRandom,
    signature::{
        ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair,
    },
};

use crate::error::{GatewayError, GatewayResult};

const ENC_PREFIX: &str = "enc:v1:";

#[derive(Clone)]
pub struct SecretBox {
    key: [u8; 32],
}

impl SecretBox {
    pub fn from_master_material(master: &[u8]) -> Self {
        let key = blake3::derive_key("astmora-gateway/secret-box/v1", master);
        Self { key }
    }

    pub fn seal(&self, plaintext: &str) -> GatewayResult<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|e| GatewayError::Internal(format!("cipher init failed: {e}")))?;
        let mut nonce_bytes = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_bytes())
            .map_err(|e| GatewayError::Internal(format!("secret encrypt failed: {e}")))?;
        let mut buf = Vec::with_capacity(12 + ciphertext.len());
        buf.extend_from_slice(&nonce_bytes);
        buf.extend_from_slice(&ciphertext);
        Ok(format!("{ENC_PREFIX}{}", B64.encode(buf)))
    }

    pub fn open(&self, stored: &str) -> GatewayResult<String> {
        let Some(encoded) = stored.strip_prefix(ENC_PREFIX) else {
            return Err(GatewayError::Internal(
                "invalid encrypted secret envelope".to_owned(),
            ));
        };
        let raw = B64
            .decode(encoded)
            .map_err(|e| GatewayError::Internal(format!("secret base64 decode failed: {e}")))?;
        if raw.len() < 13 {
            return Err(GatewayError::Internal(
                "encrypted secret payload truncated".to_owned(),
            ));
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|e| GatewayError::Internal(format!("cipher init failed: {e}")))?;
        let nonce = Nonce::from_slice(&raw[..12]);
        let plain = cipher
            .decrypt(nonce, &raw[12..])
            .map_err(|e| GatewayError::Internal(format!("secret decrypt failed: {e}")))?;
        String::from_utf8(plain)
            .map_err(|e| GatewayError::Internal(format!("decrypted secret not utf8: {e}")))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedCertInfo {
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    pub issuer: String,
    pub subject_cn: Option<String>,
    pub san_dns_names: Vec<String>,
}

/// Generates a fresh ECDSA P-256 keypair in PKCS#8 DER and PEM format.
pub fn generate_ec_p256_pkcs8() -> GatewayResult<(Vec<u8>, String)> {
    let rng = SystemRandom::new();
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|e| GatewayError::Tls(format!("generate ECDSA P-256 key failed: {e}")))?;
    let der = doc.as_ref().to_vec();
    let pem = encode_pem("PRIVATE KEY", &der);
    Ok((der, pem))
}

pub fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = B64.encode(der);
    let mut out = String::new();
    out.push_str(&format!("-----BEGIN {label}-----\n"));
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// Parses PEM private key (PKCS#8 or SEC1 EC) to raw DER bytes.
pub fn parse_private_key_pem_der(key_pem: &str) -> GatewayResult<Vec<u8>> {
    let mut cursor = std::io::Cursor::new(key_pem.as_bytes());
    let key = rustls_pemfile::private_key(&mut cursor)
        .map_err(|e| GatewayError::Validation(format!("解析私钥 PEM 失败: {e}")))?
        .ok_or_else(|| GatewayError::Validation("私钥 PEM 中未找到有效的 PRIVATE KEY".to_owned()))?;
    Ok(key.secret_der().to_vec())
}

/// Parses the leaf X.509 certificate from a PEM chain and extracts validity, issuer, CN, and SANs.
pub fn parse_x509_cert_pem(cert_pem: &str) -> GatewayResult<ParsedCertInfo> {
    let mut cursor = std::io::Cursor::new(cert_pem.as_bytes());
    let certs: Vec<_> = rustls_pemfile::certs(&mut cursor)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| GatewayError::Validation(format!("解析证书 PEM 失败: {e}")))?;
    let leaf = certs
        .first()
        .ok_or_else(|| GatewayError::Validation("证书 PEM 中未找到有效 CERTIFICATE".to_owned()))?;
    parse_x509_der(leaf.as_ref())
}

/// Builds a valid RFC 2986 PKCS#10 CSR (DER) signed with ECDSA P-256 SHA-256 for the given domains.
pub fn build_pkcs10_csr_der(pkcs8_der: &[u8], domains: &[String]) -> GatewayResult<Vec<u8>> {
    if domains.is_empty() {
        return Err(GatewayError::Validation("CSR 至少需要一个域名".to_owned()));
    }
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8_der, &rng)
        .map_err(|e| GatewayError::Tls(format!("加载 PKCS#8 私钥失败: {e}")))?;
    let pub_uncompressed = kp.public_key().as_ref();

    let cn = &domains[0];
    let subject = der_name_cn(cn);
    let spki = der_ec_p256_spki(pub_uncompressed);
    let san_ext = der_san_extension(domains);
    let ext_seq = der_wrap(0x30, &san_ext);
    // extensionRequest attribute: OID 1.2.840.113549.1.9.14 + SET { Extensions }
    let mut attr_body = der_oid(&[1, 2, 840, 113549, 1, 9, 14]);
    attr_body.extend_from_slice(&der_wrap(0x31, &ext_seq));
    let attr = der_wrap(0x30, &attr_body);
    let attrs_ctx0 = der_wrap(0xA0, &attr);

    // CertificationRequestInfo ::= SEQUENCE { version(0), subject, subjectPKInfo, attributes[0] }
    let mut cri_body = der_integer_u64(0);
    cri_body.extend_from_slice(&subject);
    cri_body.extend_from_slice(&spki);
    cri_body.extend_from_slice(&attrs_ctx0);
    let cri = der_wrap(0x30, &cri_body);

    let sig = kp
        .sign(&rng, &cri)
        .map_err(|e| GatewayError::Tls(format!("CSR 签名失败: {e}")))?;

    let sig_alg = der_ecdsa_sha256_alg_id();
    let mut csr_body = cri;
    csr_body.extend_from_slice(&sig_alg);
    csr_body.extend_from_slice(&der_bit_string(sig.as_ref()));
    Ok(der_wrap(0x30, &csr_body))
}

/// Generates a self-signed X.509 v3 certificate + ECDSA P-256 private key PEM (useful for tests/local dev).
pub fn generate_self_signed_cert_pem(
    domains: &[String],
    valid_days: i64,
) -> GatewayResult<(String, String)> {
    if domains.is_empty() {
        return Err(GatewayError::Validation(
            "自签证书至少需要一个域名".to_owned(),
        ));
    }
    let (pkcs8_der, key_pem) = generate_ec_p256_pkcs8()?;
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_der, &rng)
        .map_err(|e| GatewayError::Tls(format!("加载自签密钥失败: {e}")))?;

    let now = Utc::now().timestamp() - 60;
    let not_after = now + valid_days.max(1) * 86_400;
    let mut serial = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut serial);
    serial[0] &= 0x7F;
    if serial[0] == 0 {
        serial[0] = 1;
    }

    let sig_alg = der_ecdsa_sha256_alg_id();
    let name = der_name_cn(&domains[0]);
    let spki = der_ec_p256_spki(kp.public_key().as_ref());

    let mut validity_body = der_generalized_time(now);
    validity_body.extend_from_slice(&der_generalized_time(not_after));
    let validity = der_wrap(0x30, &validity_body);

    let san_ext = der_san_extension(domains);
    let exts_seq = der_wrap(0x30, &san_ext);
    let exts_ctx3 = der_wrap(0xA3, &exts_seq);

    let mut tbs_body = der_wrap(0xA0, &der_integer_u64(2)); // v3
    tbs_body.extend_from_slice(&der_integer_bytes(&serial));
    tbs_body.extend_from_slice(&sig_alg);
    tbs_body.extend_from_slice(&name); // issuer
    tbs_body.extend_from_slice(&validity);
    tbs_body.extend_from_slice(&name); // subject
    tbs_body.extend_from_slice(&spki);
    tbs_body.extend_from_slice(&exts_ctx3);
    let tbs = der_wrap(0x30, &tbs_body);

    let sig = kp
        .sign(&rng, &tbs)
        .map_err(|e| GatewayError::Tls(format!("自签证书签名失败: {e}")))?;

    let mut cert_body = tbs;
    cert_body.extend_from_slice(&sig_alg);
    cert_body.extend_from_slice(&der_bit_string(sig.as_ref()));
    let cert_der = der_wrap(0x30, &cert_body);
    let cert_pem = encode_pem("CERTIFICATE", &cert_der);
    Ok((cert_pem, key_pem))
}

// ── Minimal ASN.1 DER Encoder helpers ───────────────────────────────────────

fn der_wrap(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_integer_u64(v: u64) -> Vec<u8> {
    let bytes = v.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    der_integer_bytes(&bytes[first_nz..])
}

fn der_integer_bytes(bytes: &[u8]) -> Vec<u8> {
    if bytes.is_empty() {
        return der_wrap(0x02, &[0]);
    }
    if bytes[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(bytes.len() + 1);
        padded.push(0);
        padded.extend_from_slice(bytes);
        der_wrap(0x02, &padded)
    } else {
        der_wrap(0x02, bytes)
    }
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(0); // unused bits = 0
    body.extend_from_slice(bytes);
    der_wrap(0x03, &body)
}

fn der_oid(arcs: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    if arcs.len() >= 2 {
        body.push((arcs[0] * 40 + arcs[1]) as u8);
        for &arc in &arcs[2..] {
            let mut stack = [0u8; 5];
            let mut n = 0usize;
            let mut v = arc;
            stack[n] = (v & 0x7F) as u8;
            n += 1;
            v >>= 7;
            while v > 0 {
                stack[n] = ((v & 0x7F) as u8) | 0x80;
                n += 1;
                v >>= 7;
            }
            for i in (0..n).rev() {
                body.push(stack[i]);
            }
        }
    }
    der_wrap(0x06, &body)
}

fn der_ecdsa_sha256_alg_id() -> Vec<u8> {
    // ecdsa-with-SHA256 = 1.2.840.10045.4.3.2
    der_wrap(0x30, &der_oid(&[1, 2, 840, 10045, 4, 3, 2]))
}

fn der_ec_p256_spki(pub_uncompressed: &[u8]) -> Vec<u8> {
    // id-ecPublicKey (1.2.840.10045.2.1) + prime256v1 (1.2.840.10045.3.1.7)
    let mut alg_body = der_oid(&[1, 2, 840, 10045, 2, 1]);
    alg_body.extend_from_slice(&der_oid(&[1, 2, 840, 10045, 3, 1, 7]));
    let alg = der_wrap(0x30, &alg_body);
    let mut spki_body = alg;
    spki_body.extend_from_slice(&der_bit_string(pub_uncompressed));
    der_wrap(0x30, &spki_body)
}

fn der_name_cn(cn: &str) -> Vec<u8> {
    // SEQUENCE { SET { SEQUENCE { OID(2.5.4.3), UTF8String(cn) } } }
    let mut atv = der_oid(&[2, 5, 4, 3]);
    atv.extend_from_slice(&der_wrap(0x0C, cn.as_bytes()));
    let rdn = der_wrap(0x31, &der_wrap(0x30, &atv));
    der_wrap(0x30, &rdn)
}

fn der_san_extension(domains: &[String]) -> Vec<u8> {
    let mut names_body = Vec::new();
    for d in domains {
        names_body.extend_from_slice(&der_wrap(0x82, d.as_bytes()));
    }
    let general_names = der_wrap(0x30, &names_body);
    // Extension ::= SEQUENCE { extnID (2.5.29.17), extnValue OCTET STRING }
    let mut ext_body = der_oid(&[2, 5, 29, 17]);
    ext_body.extend_from_slice(&der_wrap(0x04, &general_names));
    der_wrap(0x30, &ext_body)
}

fn der_generalized_time(unix_ts: i64) -> Vec<u8> {
    let dt = Utc
        .timestamp_opt(unix_ts, 0)
        .single()
        .unwrap_or_else(Utc::now);
    let s = dt.format("%Y%m%d%H%M%SZ").to_string();
    der_wrap(0x18, s.as_bytes())
}

// ── Minimal ASN.1 DER X.509 Reader ──────────────────────────────────────────

struct DerElem<'a> {
    tag: u8,
    content: &'a [u8],
    rest: &'a [u8],
}

fn read_der(input: &[u8]) -> Option<DerElem<'_>> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let first_len = input[1];
    let (len, hdr_len) = if first_len < 0x80 {
        (first_len as usize, 2usize)
    } else {
        let num_bytes = (first_len & 0x7F) as usize;
        if num_bytes == 0 || num_bytes > 4 || input.len() < 2 + num_bytes {
            return None;
        }
        let mut l = 0usize;
        for &b in &input[2..2 + num_bytes] {
            l = (l << 8) | (b as usize);
        }
        (l, 2 + num_bytes)
    };
    if input.len() < hdr_len + len {
        return None;
    }
    Some(DerElem {
        tag,
        content: &input[hdr_len..hdr_len + len],
        rest: &input[hdr_len + len..],
    })
}

fn parse_x509_der(der: &[u8]) -> GatewayResult<ParsedCertInfo> {
    let cert_seq = read_der(der)
        .filter(|e| e.tag == 0x30)
        .ok_or_else(|| GatewayError::Validation("证书 DER 顶层结构无效".to_owned()))?;
    let tbs_seq = read_der(cert_seq.content)
        .filter(|e| e.tag == 0x30)
        .ok_or_else(|| GatewayError::Validation("证书 TBSCertificate 无效".to_owned()))?;

    let mut cur = tbs_seq.content;
    // Optional [0] EXPLICIT version
    if let Some(el) = read_der(cur)
        && el.tag == 0xA0
    {
        cur = el.rest;
    }
    // serialNumber
    cur = read_der(cur)
        .ok_or_else(|| GatewayError::Validation("证书缺少 serialNumber".to_owned()))?
        .rest;
    // signature alg
    cur = read_der(cur)
        .ok_or_else(|| GatewayError::Validation("证书缺少 signature".to_owned()))?
        .rest;
    // issuer
    let issuer_el = read_der(cur)
        .ok_or_else(|| GatewayError::Validation("证书缺少 issuer".to_owned()))?;
    let issuer = parse_x509_name_summary(issuer_el.content);
    cur = issuer_el.rest;
    // validity
    let validity_el = read_der(cur)
        .ok_or_else(|| GatewayError::Validation("证书缺少 validity".to_owned()))?;
    let (not_before, not_after) = parse_x509_validity(validity_el.content);
    cur = validity_el.rest;
    // subject
    let subject_el = read_der(cur)
        .ok_or_else(|| GatewayError::Validation("证书缺少 subject".to_owned()))?;
    let subject_cn = parse_x509_name_cn(subject_el.content);
    cur = subject_el.rest;
    // subjectPublicKeyInfo
    if let Some(spki) = read_der(cur) {
        cur = spki.rest;
    }
    // Optional issuerUniqueID [1], subjectUniqueID [2], extensions [3]
    let mut san_dns_names = Vec::new();
    while let Some(el) = read_der(cur) {
        if el.tag == 0xA3 {
            san_dns_names = parse_x509_extensions_san(el.content);
            break;
        }
        cur = el.rest;
    }

    Ok(ParsedCertInfo {
        not_before,
        not_after,
        issuer,
        subject_cn,
        san_dns_names,
    })
}

fn parse_x509_validity(bytes: &[u8]) -> (Option<i64>, Option<i64>) {
    let Some(t1) = read_der(bytes) else {
        return (None, None);
    };
    let nb = parse_asn1_time(t1.tag, t1.content);
    let na = read_der(t1.rest).and_then(|t2| parse_asn1_time(t2.tag, t2.content));
    (nb, na)
}

fn parse_asn1_time(tag: u8, bytes: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(bytes).ok()?.trim_end_matches('Z');
    match tag {
        // UTCTime: YYMMDDHHMMSS
        0x17 if s.len() >= 12 => {
            let yy: i32 = s[0..2].parse().ok()?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            let month: u32 = s[2..4].parse().ok()?;
            let day: u32 = s[4..6].parse().ok()?;
            let hour: u32 = s[6..8].parse().ok()?;
            let min: u32 = s[8..10].parse().ok()?;
            let sec: u32 = s[10..12].parse().ok()?;
            let date = NaiveDate::from_ymd_opt(year, month, day)?;
            let time = NaiveTime::from_hms_opt(hour, min, sec)?;
            Some(NaiveDateTime::new(date, time).and_utc().timestamp())
        }
        // GeneralizedTime: YYYYMMDDHHMMSS
        0x18 if s.len() >= 14 => {
            let year: i32 = s[0..4].parse().ok()?;
            let month: u32 = s[4..6].parse().ok()?;
            let day: u32 = s[6..8].parse().ok()?;
            let hour: u32 = s[8..10].parse().ok()?;
            let min: u32 = s[10..12].parse().ok()?;
            let sec: u32 = s[12..14].parse().ok()?;
            let date = NaiveDate::from_ymd_opt(year, month, day)?;
            let time = NaiveTime::from_hms_opt(hour, min, sec)?;
            Some(NaiveDateTime::new(date, time).and_utc().timestamp())
        }
        _ => None,
    }
}

fn parse_x509_name_attrs(name_seq: &[u8]) -> Vec<(Vec<u8>, String)> {
    let mut out = Vec::new();
    let mut cur = name_seq;
    while let Some(rdn_set) = read_der(cur) {
        cur = rdn_set.rest;
        if rdn_set.tag != 0x31 {
            continue;
        }
        let mut rdn_cur = rdn_set.content;
        while let Some(atv_seq) = read_der(rdn_cur) {
            rdn_cur = atv_seq.rest;
            if atv_seq.tag != 0x30 {
                continue;
            }
            if let Some(oid_el) = read_der(atv_seq.content)
                && oid_el.tag == 0x06
                && let Some(val_el) = read_der(oid_el.rest)
                && let Ok(val) = std::str::from_utf8(val_el.content)
            {
                out.push((oid_el.content.to_vec(), val.to_owned()));
            }
        }
    }
    out
}

fn parse_x509_name_cn(name_seq: &[u8]) -> Option<String> {
    // OID 2.5.4.3 (CN) = [0x55, 0x04, 0x03]
    parse_x509_name_attrs(name_seq)
        .into_iter()
        .find(|(oid, _)| oid.as_slice() == [0x55, 0x04, 0x03])
        .map(|(_, v)| v)
}

fn parse_x509_name_summary(name_seq: &[u8]) -> String {
    let attrs = parse_x509_name_attrs(name_seq);
    if let Some((_, cn)) = attrs.iter().find(|(oid, _)| oid.as_slice() == [0x55, 0x04, 0x03]) {
        return cn.clone();
    }
    if let Some((_, org)) = attrs.iter().find(|(oid, _)| oid.as_slice() == [0x55, 0x04, 0x0A]) {
        return org.clone();
    }
    attrs
        .into_iter()
        .next()
        .map(|(_, v)| v)
        .unwrap_or_default()
}

fn parse_x509_extensions_san(ctx3_content: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(ext_seq) = read_der(ctx3_content).filter(|e| e.tag == 0x30) else {
        return out;
    };
    let mut cur = ext_seq.content;
    // OID 2.5.29.17 (subjectAltName) = [0x55, 0x1D, 0x11]
    while let Some(ext) = read_der(cur) {
        cur = ext.rest;
        if ext.tag != 0x30 {
            continue;
        }
        let Some(oid_el) = read_der(ext.content).filter(|e| e.tag == 0x06) else {
            continue;
        };
        if oid_el.content != [0x55, 0x1D, 0x11] {
            continue;
        }
        let mut next = oid_el.rest;
        if let Some(maybe_crit) = read_der(next)
            && maybe_crit.tag == 0x01
        {
            next = maybe_crit.rest;
        }
        let Some(octets) = read_der(next).filter(|e| e.tag == 0x04) else {
            continue;
        };
        let Some(gn_seq) = read_der(octets.content).filter(|e| e.tag == 0x30) else {
            continue;
        };
        let mut gn_cur = gn_seq.content;
        while let Some(gn) = read_der(gn_cur) {
            gn_cur = gn.rest;
            if gn.tag == 0x82
                && let Ok(dns) = std::str::from_utf8(gn.content)
            {
                let norm = dns.trim().to_ascii_lowercase();
                if !norm.is_empty() && !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_box_roundtrip_and_self_signed_cert_parse() {
        let sb = SecretBox::from_master_material(b"test-master-secret");
        let enc = sb.seal("super-secret-value").unwrap();
        assert!(enc.starts_with("enc:v1:"));
        assert_ne!(enc, "super-secret-value");
        assert_eq!(sb.open(&enc).unwrap(), "super-secret-value");

        let domains = vec!["*.example.com".to_owned(), "example.com".to_owned()];
        let (cert_pem, key_pem) = generate_self_signed_cert_pem(&domains, 30).unwrap();
        let parsed = parse_x509_cert_pem(&cert_pem).unwrap();
        assert_eq!(parsed.subject_cn.as_deref(), Some("*.example.com"));
        assert_eq!(parsed.san_dns_names, domains);
        assert!(parsed.not_before.is_some());
        assert!(parsed.not_after.is_some());

        let key_der = parse_private_key_pem_der(&key_pem).unwrap();
        let csr = build_pkcs10_csr_der(&key_der, &domains).unwrap();
        assert!(csr.len() > 100);
    }
}
