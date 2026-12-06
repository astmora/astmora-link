//! Host-side credential & auth header template engine (`{{field | filter | ...}}`).
//!
//! Renders secrets exclusively on the host right before issuing a custom HTTP request or
//! whitelisted command, keeping raw credentials out of AI context, approval prompts, and audit logs.

use std::collections::HashMap;

use base64::Engine as _;
use chrono::Utc;
use uuid::Uuid;

use crate::{
    error::{OpsError, OpsResult},
    totp,
};

/// Renders a template string containing `{{expr}}` placeholders.
///
/// Supported sources:
/// - `now.unix`, `now.unix_ms`, `now.rfc3339`, `uuid`
/// - Any key present in `fields` (including `cred.username`, `cred.password`, `cred.domain`)
/// - Single- or double-quoted literals (`'foo'`, `"bar"`)
/// - Concatenation inside a placeholder via `+` (e.g. `{{ username + ':' + password | base64 }}`)
///
/// Supported pipe filters:
/// - `base64`, `base64url`, `hex`, `urlencode`, `sha256`
/// - `hmac_sha256:<key_field_or_literal>`, `hmac_sha256_b64:<key_field_or_literal>`
/// - `upper`, `lower`, `trim`
pub fn render_template(template: &str, fields: &HashMap<String, String>) -> OpsResult<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            return Err(OpsError::Validation(
                "模板语法错误：存在未闭合的 `{{`".to_owned(),
            ));
        };
        let expr = after_open[..end].trim();
        if expr.is_empty() {
            return Err(OpsError::Validation("模板占位符 `{{}}` 不能为空".to_owned()));
        }
        let rendered = eval_expr(expr, fields)?;
        out.push_str(&rendered);
        rest = &after_open[end + 2..];
    }

    out.push_str(rest);
    Ok(out)
}

fn eval_expr(expr: &str, fields: &HashMap<String, String>) -> OpsResult<String> {
    let parts = split_unquoted(expr, '|');
    let source_expr = parts[0].trim();
    let mut value = eval_concat(source_expr, fields)?;

    for raw_filter in parts.iter().skip(1) {
        let f = raw_filter.trim();
        if f.is_empty() {
            continue;
        }
        value = apply_filter(&value, f, fields)?;
    }

    Ok(value)
}

fn eval_concat(expr: &str, fields: &HashMap<String, String>) -> OpsResult<String> {
    let terms = split_unquoted(expr, '+');
    let mut acc = String::new();
    for term in terms {
        let t = term.trim();
        if t.is_empty() {
            continue;
        }
        acc.push_str(&resolve_atom(t, fields)?);
    }
    Ok(acc)
}

fn resolve_atom(atom: &str, fields: &HashMap<String, String>) -> OpsResult<String> {
    if (atom.starts_with('\'') && atom.ends_with('\'') && atom.len() >= 2)
        || (atom.starts_with('"') && atom.ends_with('"') && atom.len() >= 2)
    {
        return Ok(atom[1..atom.len() - 1].to_owned());
    }
    match atom {
        "now.unix" => Ok(Utc::now().timestamp().to_string()),
        "now.unix_ms" => Ok(Utc::now().timestamp_millis().to_string()),
        "now.rfc3339" => Ok(Utc::now().to_rfc3339()),
        "uuid" => Ok(Uuid::now_v7().to_string()),
        key => fields.get(key).cloned().ok_or_else(|| {
            OpsError::Validation(format!("模板引用的字段 `{key}` 未配置或为空"))
        }),
    }
}

fn apply_filter(val: &str, filter: &str, fields: &HashMap<String, String>) -> OpsResult<String> {
    let (name, arg) = match filter.split_once(':') {
        Some((n, a)) => (n.trim().to_ascii_lowercase(), Some(a.trim())),
        None => (filter.trim().to_ascii_lowercase(), None),
    };

    match name.as_str() {
        "base64" => Ok(base64::engine::general_purpose::STANDARD.encode(val.as_bytes())),
        "base64url" => Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(val.as_bytes())),
        "hex" => Ok(hex::encode(val.as_bytes())),
        "urlencode" => Ok(percent_encode_rfc3986(val)),
        "sha256" => Ok(hex::encode(totp::sha256(val.as_bytes()))),
        "hmac_sha256" | "hmac_sha256_b64" => {
            let key_arg = arg
                .filter(|s| !s.is_empty())
                .ok_or_else(|| OpsError::Validation(format!("过滤器 `{name}` 缺少密钥参数")))?;
            let key_str = if let Some(v) = fields.get(key_arg) {
                v.clone()
            } else if (key_arg.starts_with('\'') && key_arg.ends_with('\'') && key_arg.len() >= 2)
                || (key_arg.starts_with('"') && key_arg.ends_with('"') && key_arg.len() >= 2)
            {
                key_arg[1..key_arg.len() - 1].to_owned()
            } else {
                key_arg.to_owned()
            };
            let mac = totp::hmac_sha256(key_str.as_bytes(), val.as_bytes());
            if name == "hmac_sha256_b64" {
                Ok(base64::engine::general_purpose::STANDARD.encode(mac))
            } else {
                Ok(hex::encode(mac))
            }
        }
        "upper" => Ok(val.to_uppercase()),
        "lower" => Ok(val.to_lowercase()),
        "trim" => Ok(val.trim().to_owned()),
        other => Err(OpsError::Validation(format!(
            "不支持的模板过滤器 `{other}`"
        ))),
    }
}

fn split_unquoted(input: &str, delim: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            cur.push(ch);
        } else if ch == delim {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    parts.push(cur);
    parts
}

fn percent_encode_rfc3986(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_basic_auth_and_crypto_filters() {
        let mut fields = HashMap::new();
        fields.insert("user".into(), "alice".into());
        fields.insert("pass".into(), "s3cr3t!".into());
        fields.insert("secret_key".into(), "my-key".into());
        fields.insert("msg".into(), "hello world".into());

        let basic = render_template("Basic {{ user + ':' + pass | base64 }}", &fields).unwrap();
        assert_eq!(basic, "Basic YWxpY2U6czNjcjN0IQ==");

        let sha = render_template("{{ msg | sha256 }}", &fields).unwrap();
        assert_eq!(
            sha,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );

        let hmac_hex = render_template("{{ msg | hmac_sha256:secret_key }}", &fields).unwrap();
        assert_eq!(hmac_hex.len(), 64);

        let url = render_template("q={{ msg | urlencode }}", &fields).unwrap();
        assert_eq!(url, "q=hello%20world");

        let ts = render_template("{{ now.unix_ms }}", &fields).unwrap();
        assert!(ts.parse::<i64>().unwrap() > 1_700_000_000_000);
    }

    #[test]
    fn missing_field_returns_validation_error() {
        let fields = HashMap::new();
        let err = render_template("Bearer {{ missing_token }}", &fields).unwrap_err();
        assert!(matches!(err, OpsError::Validation(_)));
    }
}
