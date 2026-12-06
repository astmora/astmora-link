//! Spaceship Public API v1 client for domain discovery, DNS / wildcard record management,
//! and automated ACME DNS-01 challenge TXT provisioning.

use std::{collections::BTreeMap, time::Duration};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    error::{GatewayError, GatewayResult},
    models::{DEFAULT_SPACESHIP_BASE_URL, SpaceshipCredentials, normalize_host},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceshipDomainSummary {
    pub name: String,
    #[serde(default)]
    pub unicode_name: Option<String>,
    #[serde(default)]
    pub lifecycle_status: Option<String>,
    #[serde(default)]
    pub expiration_date: Option<String>,
    #[serde(default)]
    pub auto_renew: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceshipDomainsPage {
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceshipDnsRecord {
    #[serde(rename = "type")]
    pub record_type: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<u32>,
    #[serde(flatten)]
    pub data: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceshipDnsRecordsPage {
    #[serde(default)]
    pub items: Vec<SpaceshipDnsRecord>,
    #[serde(default)]
    pub total: Option<u64>,
}

#[derive(Clone)]
pub struct SpaceshipClient {
    http: Client,
    base_url: String,
    api_key: String,
    api_secret: String,
}

impl SpaceshipClient {
    pub fn new(base_url: Option<&str>, creds: SpaceshipCredentials) -> GatewayResult<Self> {
        let key = creds.api_key.trim().to_owned();
        let secret = creds.api_secret.trim().to_owned();
        if key.is_empty() || secret.is_empty() {
            return Err(GatewayError::Validation(
                "Spaceship API Key 和 API Secret 不能为空".to_owned(),
            ));
        }
        let base = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SPACESHIP_BASE_URL)
            .trim_end_matches('/')
            .to_owned();
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(GatewayError::Validation(format!(
                "无效的 Spaceship API Base URL: {base}"
            )));
        }
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| GatewayError::Internal(format!("构造 Spaceship HTTP 客户端失败: {e}")))?;
        Ok(Self {
            http,
            base_url: base,
            api_key: key,
            api_secret: secret,
        })
    }

    fn redact(&self, text: &str) -> String {
        let mut s = text.to_owned();
        if self.api_key.len() >= 4 {
            s = s.replace(&self.api_key, "[REDACTED_KEY]");
        }
        if self.api_secret.len() >= 4 {
            s = s.replace(&self.api_secret, "[REDACTED_SECRET]");
        }
        s
    }

    pub async fn list_domains(&self, take: u32, skip: u32) -> GatewayResult<SpaceshipDomainsPage> {
        let take = take.clamp(1, 100);
        let url = format!("{}/domains?take={take}&skip={skip}", self.base_url);
        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", &self.api_key)
            .header("X-API-Secret", &self.api_secret)
            .send()
            .await
            .map_err(|e| GatewayError::DnsProvider(self.redact(&format!("请求 Spaceship 失败: {e}"))))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| GatewayError::DnsProvider(self.redact(&e.to_string())))?;
        if !status.is_success() {
            return Err(GatewayError::DnsProvider(self.redact(&format!(
                "Spaceship list_domains 返回 HTTP {}: {}",
                status.as_u16(),
                truncate_body(&body)
            ))));
        }
        serde_json::from_str(&body).map_err(|e| {
            GatewayError::DnsProvider(format!("解析 Spaceship 域名列表失败: {e}"))
        })
    }

    pub async fn list_dns_records(
        &self,
        domain: &str,
        take: u32,
        skip: u32,
    ) -> GatewayResult<SpaceshipDnsRecordsPage> {
        let dom = validate_domain_segment(domain)?;
        let take = take.clamp(1, 500);
        let url = format!(
            "{}/dns/records/{dom}?take={take}&skip={skip}",
            self.base_url
        );
        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", &self.api_key)
            .header("X-API-Secret", &self.api_secret)
            .send()
            .await
            .map_err(|e| GatewayError::DnsProvider(self.redact(&format!("请求 Spaceship 失败: {e}"))))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| GatewayError::DnsProvider(self.redact(&e.to_string())))?;
        if !status.is_success() {
            return Err(GatewayError::DnsProvider(self.redact(&format!(
                "Spaceship list_dns_records({dom}) 返回 HTTP {}: {}",
                status.as_u16(),
                truncate_body(&body)
            ))));
        }
        serde_json::from_str(&body).map_err(|e| {
            GatewayError::DnsProvider(format!("解析 Spaceship DNS 记录失败: {e}"))
        })
    }

    /// Saves (adds/updates) DNS resource records via `PUT /dns/records/{domain}`.
    /// Supports wildcard `name: "*"` or `"*.sub"` as well as root `"@"`.
    pub async fn save_dns_records(
        &self,
        domain: &str,
        force: bool,
        items: &[SpaceshipDnsRecord],
    ) -> GatewayResult<()> {
        let dom = validate_domain_segment(domain)?;
        if items.is_empty() {
            return Err(GatewayError::Validation("DNS 记录列表不能为空".to_owned()));
        }
        let url = format!("{}/dns/records/{dom}", self.base_url);
        let payload = json!({
            "force": force,
            "items": items,
        });
        let resp = self
            .http
            .put(&url)
            .header("X-API-Key", &self.api_key)
            .header("X-API-Secret", &self.api_secret)
            .json(&payload)
            .send()
            .await
            .map_err(|e| GatewayError::DnsProvider(self.redact(&format!("请求 Spaceship 失败: {e}"))))?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(GatewayError::DnsProvider(self.redact(&format!(
                "Spaceship save_dns_records({dom}) 返回 HTTP {}: {}",
                status.as_u16(),
                truncate_body(&body)
            ))));
        }
        Ok(())
    }

    /// Deletes DNS resource records via `DELETE /dns/records/{domain}`.
    /// Spaceship expects record matching items without `ttl` as a JSON array.
    pub async fn delete_dns_records(
        &self,
        domain: &str,
        items: &[SpaceshipDnsRecord],
    ) -> GatewayResult<()> {
        let dom = validate_domain_segment(domain)?;
        if items.is_empty() {
            return Err(GatewayError::Validation("待删除 DNS 记录不能为空".to_owned()));
        }
        let stripped: Vec<SpaceshipDnsRecord> = items
            .iter()
            .cloned()
            .map(|mut r| {
                r.ttl = None;
                r
            })
            .collect();
        let url = format!("{}/dns/records/{dom}", self.base_url);
        let resp = self
            .http
            .delete(&url)
            .header("X-API-Key", &self.api_key)
            .header("X-API-Secret", &self.api_secret)
            .json(&stripped)
            .send()
            .await
            .map_err(|e| GatewayError::DnsProvider(self.redact(&format!("请求 Spaceship 失败: {e}"))))?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(GatewayError::DnsProvider(self.redact(&format!(
                "Spaceship delete_dns_records({dom}) 返回 HTTP {}: {}",
                status.as_u16(),
                truncate_body(&body)
            ))));
        }
        Ok(())
    }

    /// Resolves the managed apex zone in Spaceship for an arbitrary FQDN (e.g.
    /// `sub.example.com` -> zone `example.com`, relative prefix `sub`).
    pub async fn resolve_zone(&self, domain_or_wildcard: &str) -> GatewayResult<(String, String)> {
        let clean = normalize_host(domain_or_wildcard);
        let clean = clean.strip_prefix("*.").unwrap_or(&clean).to_owned();
        if clean.is_empty() || !clean.contains('.') {
            return Err(GatewayError::Validation(format!(
                "无效的域名 `{domain_or_wildcard}`"
            )));
        }

        // Fetch domains from Spaceship to find the longest matching managed zone.
        let mut known_zones: Vec<String> = Vec::new();
        let mut skip = 0u32;
        for _ in 0..5 {
            let page = self.list_domains(100, skip).await?;
            let count = page.items.len();
            for item in page.items {
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    known_zones.push(normalize_host(name));
                }
            }
            if count < 100 {
                break;
            }
            skip += 100;
        }

        // Longest suffix match against managed domains
        if let Some(zone) = find_best_zone(&clean, &known_zones) {
            let rel = if clean == zone {
                String::new()
            } else {
                clean
                    .strip_suffix(&format!(".{zone}"))
                    .unwrap_or("")
                    .to_owned()
            };
            return Ok((zone, rel));
        }

        // Fallback to last two labels (e.g. example.com) if domain list permission wasn't granted
        let labels: Vec<&str> = clean.split('.').collect();
        if labels.len() >= 2 {
            let zone = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
            let rel = if labels.len() > 2 {
                labels[..labels.len() - 2].join(".")
            } else {
                String::new()
            };
            return Ok((zone, rel));
        }

        Err(GatewayError::DnsProvider(format!(
            "无法确定域名 `{domain_or_wildcard}` 对应的 Spaceship 主域"
        )))
    }

    /// Convenience helper for ACME DNS-01: creates `_acme-challenge` TXT record.
    pub async fn upsert_acme_txt(
        &self,
        domain: &str,
        txt_value: &str,
    ) -> GatewayResult<(String, SpaceshipDnsRecord)> {
        let (zone, rel) = self.resolve_zone(domain).await?;
        let record_name = if rel.is_empty() {
            "_acme-challenge".to_owned()
        } else {
            format!("_acme-challenge.{rel}")
        };
        let mut data = BTreeMap::new();
        data.insert("value".to_owned(), Value::String(txt_value.to_owned()));
        let rec = SpaceshipDnsRecord {
            record_type: "TXT".to_owned(),
            name: record_name,
            ttl: Some(120),
            data,
        };
        self.save_dns_records(&zone, false, std::slice::from_ref(&rec))
            .await?;
        Ok((zone, rec))
    }
}

pub fn find_best_zone(fqdn: &str, zones: &[String]) -> Option<String> {
    let target = normalize_host(fqdn);
    zones
        .iter()
        .filter(|z| {
            let zn = normalize_host(z);
            target == zn || target.ends_with(&format!(".{zn}"))
        })
        .max_by_key(|z| z.len())
        .map(|z| normalize_host(z))
}

fn validate_domain_segment(domain: &str) -> GatewayResult<String> {
    let norm = normalize_host(domain);
    if norm.is_empty()
        || !norm.contains('.')
        || norm.contains('/')
        || norm.contains('?')
        || norm.contains('*')
    {
        return Err(GatewayError::Validation(format!(
            "无效的主域名 `{domain}`"
        )));
    }
    Ok(norm)
}

fn truncate_body(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() > 300 {
        format!("{}...", &trimmed[..300])
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_zone_selects_longest_matching_parent() {
        let zones = vec![
            "example.com".to_owned(),
            "sub.example.com".to_owned(),
            "other.org".to_owned(),
        ];
        assert_eq!(
            find_best_zone("api.sub.example.com", &zones).as_deref(),
            Some("sub.example.com")
        );
        assert_eq!(
            find_best_zone("www.example.com", &zones).as_deref(),
            Some("example.com")
        );
        assert_eq!(
            find_best_zone("example.com", &zones).as_deref(),
            Some("example.com")
        );
    }
}
