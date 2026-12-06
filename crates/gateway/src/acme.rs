//! Pure-Rust RFC 8555 ACME v2 client supporting both HTTP-01 and DNS-01 (Spaceship wildcard).

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64URL};
use reqwest::Client;
use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::{
    crypto::{build_pkcs10_csr_der, generate_ec_p256_pkcs8},
    error::{GatewayError, GatewayResult},
    spaceship::{SpaceshipClient, SpaceshipDnsRecord},
};

pub const LETS_ENCRYPT_PROD_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
pub const LETS_ENCRYPT_STAGING_DIRECTORY: &str =
    "https://acme-staging-v02.api.letsencrypt.org/directory";

/// Shared in-memory HTTP-01 challenge map served at `/.well-known/acme-challenge/{token}`.
#[derive(Default, Clone)]
pub struct Http01ChallengeStore {
    tokens: Arc<RwLock<HashMap<String, String>>>,
}

impl Http01ChallengeStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, token: String, key_authorization: String) {
        if let Ok(mut guard) = self.tokens.write() {
            guard.insert(token, key_authorization);
        }
    }

    pub fn remove(&self, token: &str) {
        if let Ok(mut guard) = self.tokens.write() {
            guard.remove(token);
        }
    }

    pub fn get(&self, token: &str) -> Option<String> {
        self.tokens.read().ok()?.get(token).cloned()
    }
}

#[derive(Debug, Clone)]
pub struct IssuedAcmeCert {
    pub cert_pem: String,
    pub key_pem: String,
    pub account_key_pkcs8_pem: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AcmeDirectory {
    new_nonce: String,
    new_account: String,
    new_order: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AcmeOrder {
    status: String,
    #[serde(default)]
    authorizations: Vec<String>,
    finalize: String,
    #[serde(default)]
    certificate: Option<String>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct AcmeAuthorization {
    identifier: AcmeIdentifier,
    status: String,
    #[serde(default)]
    challenges: Vec<AcmeChallenge>,
}

#[derive(Debug, Deserialize)]
struct AcmeIdentifier {
    #[serde(rename = "type")]
    _kind: String,
    value: String,
}

#[derive(Debug, Deserialize)]
struct AcmeChallenge {
    #[serde(rename = "type")]
    kind: String,
    url: String,
    token: String,
    #[serde(default)]
    error: Option<Value>,
}

struct AcmeSession {
    http: Client,
    dir: AcmeDirectory,
    rng: SystemRandom,
    account_kp: EcdsaKeyPair,
    account_jwk: Value,
    thumbprint: String,
    account_kid: Option<String>,
    nonce: Option<String>,
}

impl AcmeSession {
    async fn connect(
        directory_url: &str,
        existing_account_pkcs8_der: Option<&[u8]>,
    ) -> GatewayResult<(Self, String)> {
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| GatewayError::Acme(format!("构造 ACME HTTP 客户端失败: {e}")))?;

        let (pkcs8_der, pkcs8_pem) = match existing_account_pkcs8_der {
            Some(der) => (
                der.to_vec(),
                crate::crypto::encode_pem("PRIVATE KEY", der),
            ),
            None => generate_ec_p256_pkcs8()?,
        };

        let rng = SystemRandom::new();
        let account_kp =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_der, &rng)
                .map_err(|e| GatewayError::Acme(format!("加载 ACME 账户密钥失败: {e}")))?;

        let pub_bytes = account_kp.public_key().as_ref();
        if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
            return Err(GatewayError::Acme(
                "ACME P-256 公钥格式异常".to_owned(),
            ));
        }
        let x = B64URL.encode(&pub_bytes[1..33]);
        let y = B64URL.encode(&pub_bytes[33..65]);
        // RFC 7638 canonical JSON key ordering: crv, kty, x, y
        let canonical_jwk = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        let thumbprint = B64URL.encode(digest(&SHA256, canonical_jwk.as_bytes()).as_ref());
        let account_jwk = json!({
            "crv": "P-256",
            "kty": "EC",
            "x": x,
            "y": y,
        });

        let dir: AcmeDirectory = http
            .get(directory_url)
            .send()
            .await
            .map_err(|e| GatewayError::Acme(format!("获取 ACME Directory 失败: {e}")))?
            .error_for_status()
            .map_err(|e| GatewayError::Acme(format!("ACME Directory 返回错误: {e}")))?
            .json()
            .await
            .map_err(|e| GatewayError::Acme(format!("解析 ACME Directory 失败: {e}")))?;

        Ok((
            Self {
                http,
                dir,
                rng,
                account_kp,
                account_jwk,
                thumbprint,
                account_kid: None,
                nonce: None,
            },
            pkcs8_pem,
        ))
    }

    async fn fetch_nonce(&mut self) -> GatewayResult<String> {
        if let Some(n) = self.nonce.take() {
            return Ok(n);
        }
        let resp = self
            .http
            .head(&self.dir.new_nonce)
            .send()
            .await
            .map_err(|e| GatewayError::Acme(format!("获取 ACME Nonce 失败: {e}")))?;
        resp.headers()
            .get("replay-nonce")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| GatewayError::Acme("ACME 服务器未返回 Replay-Nonce".to_owned()))
    }

    async fn signed_post(
        &mut self,
        url: &str,
        payload: Option<&Value>,
        use_jwk: bool,
    ) -> GatewayResult<(u16, Option<String>, String)> {
        // Retry once on badNonce as recommended by RFC 8555 §6.5
        for attempt in 0..2 {
            let nonce = self.fetch_nonce().await?;
            let protected = if use_jwk {
                json!({
                    "alg": "ES256",
                    "jwk": self.account_jwk,
                    "nonce": nonce,
                    "url": url,
                })
            } else {
                let kid = self
                    .account_kid
                    .as_deref()
                    .ok_or_else(|| GatewayError::Acme("ACME 尚未完成账户注册".to_owned()))?;
                json!({
                    "alg": "ES256",
                    "kid": kid,
                    "nonce": nonce,
                    "url": url,
                })
            };

            let protected_b64 = B64URL.encode(
                serde_json::to_vec(&protected)
                    .map_err(|e| GatewayError::Acme(e.to_string()))?,
            );
            let payload_b64 = match payload {
                Some(v) => B64URL.encode(
                    serde_json::to_vec(v).map_err(|e| GatewayError::Acme(e.to_string()))?,
                ),
                None => String::new(), // POST-as-GET
            };
            let signing_input = format!("{protected_b64}.{payload_b64}");
            let sig = self
                .account_kp
                .sign(&self.rng, signing_input.as_bytes())
                .map_err(|e| GatewayError::Acme(format!("ACME JWS 签名失败: {e}")))?;
            let sig_b64 = B64URL.encode(sig.as_ref());

            let body = json!({
                "protected": protected_b64,
                "payload": payload_b64,
                "signature": sig_b64,
            });

            let resp = self
                .http
                .post(url)
                .header("Content-Type", "application/jose+json")
                .json(&body)
                .send()
                .await
                .map_err(|e| GatewayError::Acme(format!("ACME 请求 {url} 失败: {e}")))?;

            if let Some(next_nonce) = resp
                .headers()
                .get("replay-nonce")
                .and_then(|v| v.to_str().ok())
            {
                self.nonce = Some(next_nonce.to_owned());
            }
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();

            if status == 400 && text.contains("badNonce") && attempt == 0 {
                continue;
            }
            return Ok((status, location, text));
        }
        Err(GatewayError::Acme("ACME Nonce 重试耗尽".to_owned()))
    }

    async fn register_account(&mut self, email: &str) -> GatewayResult<()> {
        let contact = if email.trim().is_empty() {
            vec![]
        } else {
            vec![format!("mailto:{}", email.trim())]
        };
        let payload = json!({
            "termsOfServiceAgreed": true,
            "contact": contact,
        });
        let (status, location, body) = self
            .signed_post(&self.dir.new_account.clone(), Some(&payload), true)
            .await?;
        if !(200..300).contains(&status) {
            return Err(GatewayError::Acme(format!(
                "ACME 账户注册失败 (HTTP {status}): {body}"
            )));
        }
        let kid = location.ok_or_else(|| {
            GatewayError::Acme("ACME newAccount 响应缺少 Location 头".to_owned())
        })?;
        self.account_kid = Some(kid);
        Ok(())
    }
}

/// Issues a certificate via ACME v2 (HTTP-01 or Spaceship DNS-01).
#[allow(clippy::too_many_arguments)]
pub async fn issue_certificate(
    domains: &[String],
    email: &str,
    challenge_mode: &str,
    staging: bool,
    custom_directory_url: Option<&str>,
    existing_account_key_der: Option<&[u8]>,
    http01_store: &Http01ChallengeStore,
    spaceship: Option<&SpaceshipClient>,
    propagation_secs: u64,
) -> GatewayResult<IssuedAcmeCert> {
    if domains.is_empty() {
        return Err(GatewayError::Validation(
            "ACME 签发至少需要一个域名".to_owned(),
        ));
    }
    let mode = challenge_mode.trim().to_ascii_lowercase();
    if mode != "http01" && mode != "dns01" {
        return Err(GatewayError::Validation(
            "ACME 验证方式仅支持 `http01` 或 `dns01`".to_owned(),
        ));
    }
    if mode == "http01" && domains.iter().any(|d| d.starts_with("*.")) {
        return Err(GatewayError::Validation(
            "泛域名证书（*.example.com）必须使用 `dns01` 验证方式（如 Spaceship DNS）".to_owned(),
        ));
    }
    if mode == "dns01" && spaceship.is_none() {
        return Err(GatewayError::Validation(
            "使用 `dns01` 签发证书必须绑定有效的 DNS 服务商（Spaceship）".to_owned(),
        ));
    }

    let directory_url = custom_directory_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if staging {
            LETS_ENCRYPT_STAGING_DIRECTORY
        } else {
            LETS_ENCRYPT_PROD_DIRECTORY
        });

    let (mut session, account_key_pkcs8_pem) =
        AcmeSession::connect(directory_url, existing_account_key_der).await?;
    session.register_account(email).await?;

    let identifiers: Vec<Value> = domains
        .iter()
        .map(|d| json!({"type": "dns", "value": d}))
        .collect();
    let order_payload = json!({ "identifiers": identifiers });
    let (status, order_location, order_body) = session
        .signed_post(&session.dir.new_order.clone(), Some(&order_payload), false)
        .await?;
    if !(200..300).contains(&status) {
        return Err(GatewayError::Acme(format!(
            "ACME 创建订单失败 (HTTP {status}): {order_body}"
        )));
    }
    let order_url = order_location.ok_or_else(|| {
        GatewayError::Acme("ACME newOrder 响应缺少 Location 头".to_owned())
    })?;
    let mut order: AcmeOrder = serde_json::from_str(&order_body)
        .map_err(|e| GatewayError::Acme(format!("解析 ACME 订单失败: {e}")))?;

    let mut installed_http_tokens: Vec<String> = Vec::new();
    let mut installed_dns_records: Vec<(String, SpaceshipDnsRecord)> = Vec::new();

    let result: GatewayResult<IssuedAcmeCert> = async {
        let mut pending_triggers: Vec<(String, String)> = Vec::new();

        for authz_url in &order.authorizations {
            let (st, _, body) = session.signed_post(authz_url, None, false).await?;
            if !(200..300).contains(&st) {
                return Err(GatewayError::Acme(format!(
                    "获取 ACME 授权失败 (HTTP {st}): {body}"
                )));
            }
            let authz: AcmeAuthorization = serde_json::from_str(&body)
                .map_err(|e| GatewayError::Acme(format!("解析 ACME 授权失败: {e}")))?;
            if authz.status == "valid" {
                continue;
            }

            let target_type = if mode == "dns01" {
                "dns-01"
            } else {
                "http-01"
            };
            let ch = authz
                .challenges
                .iter()
                .find(|c| c.kind == target_type)
                .ok_or_else(|| {
                    GatewayError::Acme(format!(
                        "域名 `{}` 的 ACME 授权中不包含 `{target_type}` 挑战",
                        authz.identifier.value
                    ))
                })?;

            let key_auth = format!("{}.{}", ch.token, session.thumbprint);
            if mode == "http01" {
                http01_store.insert(ch.token.clone(), key_auth);
                installed_http_tokens.push(ch.token.clone());
            } else {
                let txt_val = B64URL.encode(digest(&SHA256, key_auth.as_bytes()).as_ref());
                let sp = spaceship.expect("checked above");
                let (zone, rec) = sp.upsert_acme_txt(&authz.identifier.value, &txt_val).await?;
                info!(
                    zone = %zone,
                    record = %rec.name,
                    "ACME DNS-01 TXT record provisioned on Spaceship"
                );
                installed_dns_records.push((zone, rec));
            }
            pending_triggers.push((authz_url.clone(), ch.url.clone()));
        }

        if mode == "dns01" && !installed_dns_records.is_empty() && propagation_secs > 0 {
            tokio::time::sleep(Duration::from_secs(propagation_secs.min(120))).await;
        }

        // Trigger all prepared challenges
        let empty_obj = json!({});
        for (_, ch_url) in &pending_triggers {
            let (st, _, body) = session.signed_post(ch_url, Some(&empty_obj), false).await?;
            if !(200..300).contains(&st) {
                return Err(GatewayError::Acme(format!(
                    "触发 ACME 挑战校验失败 (HTTP {st}): {body}"
                )));
            }
        }

        // Poll each authorization until valid or invalid
        for (authz_url, _) in &pending_triggers {
            let mut validated = false;
            for _ in 0..30 {
                let (st, _, body) = session.signed_post(authz_url, None, false).await?;
                if !(200..300).contains(&st) {
                    return Err(GatewayError::Acme(format!(
                        "轮询 ACME 授权状态失败 (HTTP {st}): {body}"
                    )));
                }
                let authz: AcmeAuthorization = serde_json::from_str(&body)
                    .map_err(|e| GatewayError::Acme(format!("解析 ACME 授权状态失败: {e}")))?;
                match authz.status.as_str() {
                    "valid" => {
                        validated = true;
                        break;
                    }
                    "invalid" => {
                        let detail = authz
                            .challenges
                            .iter()
                            .find_map(|c| c.error.as_ref())
                            .map(Value::to_string)
                            .unwrap_or_else(|| body.clone());
                        return Err(GatewayError::Acme(format!(
                            "域名 `{}` 校验失败: {detail}",
                            authz.identifier.value
                        )));
                    }
                    _ => {
                        let wait = if propagation_secs == 0 {
                            Duration::from_millis(100)
                        } else {
                            Duration::from_secs(2)
                        };
                        tokio::time::sleep(wait).await;
                    }
                }
            }
            if !validated {
                return Err(GatewayError::Acme("ACME 域名校验超时".to_owned()));
            }
        }

        // Generate fresh leaf ECDSA P-256 keypair and PKCS#10 CSR
        let (leaf_key_der, leaf_key_pem) = generate_ec_p256_pkcs8()?;
        let csr_der = build_pkcs10_csr_der(&leaf_key_der, domains)?;
        let finalize_payload = json!({ "csr": B64URL.encode(&csr_der) });
        let (st, _, fin_body) = session
            .signed_post(&order.finalize, Some(&finalize_payload), false)
            .await?;
        if !(200..300).contains(&st) {
            return Err(GatewayError::Acme(format!(
                "ACME finalize 提交 CSR 失败 (HTTP {st}): {fin_body}"
            )));
        }
        if let Ok(updated) = serde_json::from_str::<AcmeOrder>(&fin_body) {
            order = updated;
        }

        // Poll order until certificate URL is ready
        for _ in 0..30 {
            if order.status == "valid" && order.certificate.is_some() {
                break;
            }
            if order.status == "invalid" {
                return Err(GatewayError::Acme(format!(
                    "ACME 订单签发失败: {:?}",
                    order.error
                )));
            }
            let wait = if propagation_secs == 0 {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(2)
            };
            tokio::time::sleep(wait).await;
            let (st, _, obody) = session.signed_post(&order_url, None, false).await?;
            if !(200..300).contains(&st) {
                return Err(GatewayError::Acme(format!(
                    "轮询 ACME 订单状态失败 (HTTP {st}): {obody}"
                )));
            }
            order = serde_json::from_str(&obody)
                .map_err(|e| GatewayError::Acme(format!("解析 ACME 订单状态失败: {e}")))?;
        }

        let cert_url = order
            .certificate
            .ok_or_else(|| GatewayError::Acme("ACME 订单未返回证书下载地址".to_owned()))?;
        let (st, _, cert_pem) = session.signed_post(&cert_url, None, false).await?;
        if !(200..300).contains(&st) || !cert_pem.contains("BEGIN CERTIFICATE") {
            return Err(GatewayError::Acme(format!(
                "下载 ACME 证书链失败 (HTTP {st})"
            )));
        }

        Ok(IssuedAcmeCert {
            cert_pem,
            key_pem: leaf_key_pem,
            account_key_pkcs8_pem,
        })
    }
    .await;

    // Best-effort cleanup of HTTP-01 tokens and Spaceship DNS-01 TXT records
    for tok in installed_http_tokens {
        http01_store.remove(&tok);
    }
    if let Some(sp) = spaceship {
        for (zone, rec) in installed_dns_records {
            if let Err(e) = sp.delete_dns_records(&zone, std::slice::from_ref(&rec)).await {
                warn!(zone = %zone, record = %rec.name, "cleanup ACME TXT record failed: {e}");
            }
        }
    }

    result
}
