//! Unified ops CLI commands (`list`, `get`, `help`, `exec`, `batch`, `cp`, `policy`, `ssh`)
//! for `moralink`, implementing the contract in `docs/07-unified-ops-and-cli-contract.md`.
//!
//! Exit code contract:
//! - `0`: success
//! - `1`: runtime error or `POLICY_BLOCKED`
//! - `3`: non-interactive `NEEDS AUTHORIZATION` or `NEEDS TTY` (first line of stderr is fixed ASCII)
//! - `4`: `USER DENIED` (human rejected interactively at TTY prompt)

use crate::client::{HttpControlClient, NodeCoreError, RegisterExternalAssetRequest};
use astmora_control_proto::{AssetKind, AssetSummary};
use astmora_identity::{NodeId, PortProtocol};
use clap::{Args, Subcommand};
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use std::fmt;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

/// Structured CLI error carrying an exact process exit code and clean stderr text.
#[derive(Debug)]
pub struct CliExitError {
    pub code: i32,
    pub message: String,
}

impl CliExitError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn needs_authorization(reason: &str, auth_cmd: Option<&str>) -> Self {
        let mut msg = format!("NEEDS AUTHORIZATION\nReason: {reason}");
        if let Some(cmd) = auth_cmd.filter(|s| !s.trim().is_empty()) {
            msg.push_str(&format!("\nAuthorize in your terminal:\n  {cmd}"));
        }
        Self::new(3, msg)
    }

    pub fn needs_tty(reason: &str) -> Self {
        Self::new(3, format!("NEEDS TTY\nReason: {reason}"))
    }

    pub fn policy_blocked(reason: &str) -> Self {
        Self::new(1, format!("POLICY_BLOCKED\nReason: {reason}"))
    }

    pub fn user_denied() -> Self {
        Self::new(4, "USER DENIED")
    }
}

impl fmt::Display for CliExitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliExitError {}

/// Interactive approval criterion (conservative):
/// BOTH stdin and stderr must be TTYs, and `MORALINK_NON_INTERACTIVE` must not be set.
pub fn is_interactive_tty() -> bool {
    if std::env::var("MORALINK_NON_INTERACTIVE")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
    {
        return false;
    }
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn require_human_tty(action_desc: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !is_interactive_tty() {
        return Err(Box::new(CliExitError::needs_tty(&format!(
            "`{action_desc}` 仅允许由人类在交互式终端 (TTY) 中执行"
        ))));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TtyApprovalChoice {
    AllowOnce,
    AllowAlways,
    Deny,
}

fn prompt_tty_approval(
    asset_name: &str,
    driver: &str,
    subject: &str,
    reason: &str,
    suggested_pattern: Option<&str>,
    allow_permanent: bool,
) -> TtyApprovalChoice {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "\n── MoraLink 操作审批 ─────────────────────────────");
    let _ = writeln!(err, "资产:   {asset_name} ({driver})");
    let _ = writeln!(err, "主体:   {subject}");
    let _ = writeln!(err, "原因:   {reason}");
    if allow_permanent
        && let Some(pat) = suggested_pattern.filter(|s| !s.is_empty())
    {
        let _ = writeln!(err, "永久规则: {pat}");
    }
    if allow_permanent {
        let _ = write!(err, "请选择 [a] 仅本次允许 / [p] 永久放行 / [d] 拒绝 (默认 d): ");
    } else {
        let _ = write!(err, "请选择 [a] 仅本次允许 / [d] 拒绝 (默认 d): ");
    }
    let _ = err.flush();

    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return TtyApprovalChoice::Deny;
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "a" | "y" | "yes" | "allow" => TtyApprovalChoice::AllowOnce,
        "p" | "always" if allow_permanent => TtyApprovalChoice::AllowAlways,
        _ => TtyApprovalChoice::Deny,
    }
}

#[derive(Subcommand, Debug)]
pub enum ListSubCmd {
    /// List visible assets (filterable by `--type`, `--tag`, `--group`, `--online`).
    Assets {
        #[arg(long = "type", alias = "kind")]
        asset_type: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        online: bool,
    },
    /// List asset groups and their member counts.
    Groups,
    /// List saved credential metadata (zero secrets exposed).
    Credentials,
    /// List registered ops driver descriptors and capabilities.
    Drivers,
    /// List recent execution, policy, and access audit logs.
    Audit {
        #[arg(long)]
        asset: Option<String>,
        #[arg(long)]
        event: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: i64,
    },
}

#[derive(Args, Debug, Default, Clone)]
pub struct AssetOpsPatchArgs {
    /// Bind an existing credential from the vault by ID (`cred_...`) or exact name (zero secrets in CLI/prompt).
    #[arg(long)]
    pub credential: Option<String>,
    /// Login username for SSH / MySQL / PostgreSQL / Redis.
    #[arg(long)]
    pub user: Option<String>,
    /// Login password (prefer `--credential` or env `ASTMORA_ASSET_PASSWORD`).
    #[arg(long, env = "ASTMORA_ASSET_PASSWORD")]
    pub password: Option<String>,
    /// Path to an SSH PEM private key file on disk (sets SSH `authKind=private_key`).
    #[arg(long)]
    pub private_key_file: Option<PathBuf>,
    /// Optional passphrase for `--private-key-file` (env `ASTMORA_ASSET_PASSPHRASE`).
    #[arg(long, env = "ASTMORA_ASSET_PASSPHRASE")]
    pub passphrase: Option<String>,
    /// Database name (MySQL/PostgreSQL) or numeric DB index (Redis).
    #[arg(long = "db")]
    pub database: Option<String>,
    /// Enable TLS for MySQL / PostgreSQL / Redis.
    #[arg(long, default_value_t = false)]
    pub tls: bool,
    /// SSH bastion / jump host asset ID or name (for SSH assets).
    #[arg(long)]
    pub jump_host: Option<String>,
    /// SSH host asset ID or name for SSH-delegated Docker or Remote SQLite.
    #[arg(long)]
    pub ssh_host: Option<String>,
    /// File path for SQLite database (local path or remote path when `--ssh-host` is set).
    #[arg(long)]
    pub path: Option<String>,
    /// Endpoint URL for Docker (`unix:///var/run/docker.sock` / `tcp://...`), S3 (`https://...`), or HTTP (`https://...`).
    #[arg(long)]
    pub endpoint: Option<String>,
    /// S3 region (e.g. `us-east-1`, `auto`).
    #[arg(long)]
    pub region: Option<String>,
    /// Default S3 bucket name.
    #[arg(long)]
    pub bucket: Option<String>,
    /// S3 Access Key ID (prefer `--credential`).
    #[arg(long)]
    pub access_key_id: Option<String>,
    /// S3 Secret Access Key (prefer `--credential` or env `ASTMORA_S3_SECRET`).
    #[arg(long, env = "ASTMORA_S3_SECRET")]
    pub secret_access_key: Option<String>,
    /// Use path-style S3 addressing (recommended for MinIO / self-hosted S3).
    #[arg(long, default_value_t = false)]
    pub path_style: bool,
    /// Elasticsearch API Key (`id:secret` or Base64, env `ASTMORA_ES_API_KEY`).
    #[arg(long, env = "ASTMORA_ES_API_KEY")]
    pub api_key: Option<String>,
    /// Elasticsearch Bearer Token (env `ASTMORA_ES_BEARER_TOKEN`).
    #[arg(long, env = "ASTMORA_ES_BEARER_TOKEN")]
    pub bearer_token: Option<String>,
    /// Skip TLS certificate verification (useful for ES 8.x self-signed HTTPS).
    #[arg(long, default_value_t = false)]
    pub tls_skip_verify: bool,
    /// Enable read-only protection mode (for Elasticsearch / Redis).
    #[arg(long, default_value_t = false)]
    pub read_only: bool,
    /// Default Elasticsearch index or pattern (e.g. `logs-*`).
    #[arg(long)]
    pub default_index: Option<String>,
    /// Raw `UpdateOpsConfigInput` JSON patch merged cleanly (server still rejects CLI/AI changes to `approvalMode`/`modelReviewer`).
    #[arg(long)]
    pub ops_json: Option<String>,
    /// Immediately run a live connectivity test after saving.
    #[arg(long, default_value_t = false)]
    pub test: bool,
    /// Mark call as AI automation.
    #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
    pub ai: bool,
}

#[derive(Subcommand, Debug)]
pub enum AssetSubCmd {
    /// Register an external/service asset (SSH, MySQL, PostgreSQL, SQLite, Redis, Docker, S3, Elasticsearch, HTTP, TCP, IoT) with optional ops config & connectivity test.
    Add {
        #[arg(long)]
        name: String,
        /// Asset kind (`ssh`, `mysql`, `postgres`, `sqlite`, `redis`, `docker`, `s3`, `es`, `elasticsearch`, `http`, `tcp`, `iot`, `custom`).
        #[arg(long, alias = "type")]
        kind: String,
        #[arg(long, default_value = "")]
        alias: String,
        /// Optional Connector node ID (`node_...`) or online node name for reaching private networks behind that peer via PeerLink; omit to dial directly from this local machine (`local-ops`).
        #[arg(long)]
        connector: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        /// Target transport protocol (`tcp` or `udp`).
        #[arg(long, default_value = "tcp")]
        proto: String,
        /// Optional tag(s) (repeatable or comma-separated).
        #[arg(long)]
        tag: Vec<String>,
        /// Optional group name(s) or ID(s) to assign the new asset to.
        #[arg(long)]
        group: Vec<String>,
        #[command(flatten)]
        ops: AssetOpsPatchArgs,
    },
    /// Update an asset's name, alias, target host/port, tags, or group memberships.
    Update {
        /// Asset ID, exact name, or alias.
        asset: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        /// Replace all tags with these values (repeatable or comma-separated).
        #[arg(long)]
        tag: Vec<String>,
        /// Append tags to the asset (repeatable or comma-separated).
        #[arg(long)]
        add_tag: Vec<String>,
        /// Remove tags from the asset (repeatable or comma-separated).
        #[arg(long)]
        rm_tag: Vec<String>,
        /// Replace user group memberships (preserves internal `personal-mesh`).
        #[arg(long)]
        group: Vec<String>,
    },
    /// Configure or update ops driver connection parameters on an existing asset.
    Config {
        /// Asset ID, exact name, or alias.
        asset: String,
        /// Optional ops driver kind override (defaults to the asset's kind).
        #[arg(long, alias = "type")]
        kind: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[command(flatten)]
        ops: AssetOpsPatchArgs,
    },
    /// Run a live connectivity test against an asset's saved ops driver configuration.
    Test {
        /// Asset ID, exact name, or alias.
        asset: String,
        /// Optional ops driver kind override (defaults to the asset's kind).
        #[arg(long = "type", alias = "kind")]
        asset_type: Option<String>,
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
    },
    /// Delete an asset from the Server catalog (human TTY required).
    Rm {
        /// Asset ID, exact name, or alias.
        asset: String,
        /// Force-delete even if the asset is a currently online primary node.
        #[arg(long, default_value_t = false)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum GroupSubCmd {
    /// List all visible asset groups.
    List,
    /// Create a new asset group (default `isolated` organizational group, or `--topology mesh`).
    Create {
        name: String,
        #[arg(long, default_value = "isolated")]
        topology: String,
        #[arg(long, default_value = "")]
        color: String,
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Rename or update an existing group's metadata (`--name`, `--topology`, `--color`, `--description`).
    Update {
        /// Group ID or exact group name.
        group: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        topology: Option<String>,
        #[arg(long)]
        color: Option<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// Delete a group (member assets themselves are preserved).
    Delete {
        /// Group ID or exact group name.
        group: String,
    },
    /// Add one or more assets to a group.
    Add {
        /// Group ID or exact group name.
        group: String,
        /// One or more asset IDs, names, or aliases.
        #[arg(required = true)]
        assets: Vec<String>,
    },
    /// Remove an asset from a group.
    Remove {
        /// Group ID or exact group name.
        group: String,
        /// Asset ID, name, or alias.
        asset: String,
    },
    /// Replace an asset's organizational group memberships (preserves existing `mesh` groups unless `--replace-mesh` is passed).
    Set {
        /// Asset ID, name, or alias.
        asset: String,
        /// Group IDs or exact names (pass none to clear all organizational groups).
        groups: Vec<String>,
        /// Also replace existing `topology == "mesh"` group memberships instead of preserving them.
        #[arg(long, default_value_t = false)]
        replace_mesh: bool,
    },
}

pub async fn filter_assets_by_group(
    http: &HttpControlClient,
    access_key: &str,
    assets: &mut Vec<AssetSummary>,
    group_ref: &str,
) {
    let g = group_ref.trim();
    if g.eq_ignore_ascii_case("default")
        || g == "默认分组"
        || g.eq_ignore_ascii_case("ungrouped")
        || g == "未分组"
    {
        // "默认分组" includes all assets not assigned to any custom organizational (`topology != "mesh"`) group.
        match http.list_groups(access_key).await {
            Ok(val) => {
                let org_group_names: std::collections::HashSet<String> = val
                    .get("groups")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter(|grp| {
                                grp.get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(|n| !n.eq_ignore_ascii_case("personal-mesh"))
                            })
                            .filter_map(|grp| grp.get("name").and_then(Value::as_str))
                            .map(|n| n.to_ascii_lowercase())
                            .collect()
                    })
                    .unwrap_or_default();
                assets.retain(|a| {
                    !a.groups
                        .iter()
                        .any(|gn| org_group_names.contains(&gn.to_ascii_lowercase()))
                });
            }
            Err(_) => {
                // Fallback when `list_groups` fails: treat any group other than `personal-mesh`
                // as an organizational group rather than returning all assets unfiltered.
                assets.retain(|a| {
                    !a.groups
                        .iter()
                        .any(|gn| !gn.eq_ignore_ascii_case("personal-mesh"))
                });
            }
        }
    } else {
        // Resolve both group IDs (`grp_...`) and exact group names.
        let resolved_group = match http.list_groups(access_key).await {
            Ok(val) => val
                .get("groups")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|grp| grp.get("id").and_then(Value::as_str) == Some(g))
                        .or_else(|| {
                            arr.iter().find(|grp| {
                                grp.get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(|n| n.eq_ignore_ascii_case(g))
                            })
                        })
                        .cloned()
                }),
            Err(_) => None,
        };
        if let Some(grp) = resolved_group {
            let matched_name = grp.get("name").and_then(Value::as_str).unwrap_or("");
            let matched_ids: std::collections::HashSet<String> = grp
                .get("asset_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            assets.retain(|a| {
                matched_ids.contains(&a.id)
                    || (!matched_name.is_empty()
                        && a.groups
                            .iter()
                            .any(|x| x.eq_ignore_ascii_case(matched_name)))
                    || a.groups.iter().any(|x| x.eq_ignore_ascii_case(g))
            });
        } else {
            assets.retain(|a| a.groups.iter().any(|x| x.eq_ignore_ascii_case(g)));
        }
    }
}

fn resolve_group_id_from_list(
    groups: &[Value],
    group_ref: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let q = group_ref.trim();
    if q.is_empty() {
        return Err("分组标识不能为空".into());
    }
    if let Some(found) = groups
        .iter()
        .find(|g| g.get("id").and_then(Value::as_str) == Some(q))
    {
        return Ok(found["id"].as_str().unwrap_or(q).to_string());
    }
    if let Some(found) = groups.iter().find(|g| {
        g.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case(q))
    }) {
        return Ok(found["id"].as_str().unwrap_or(q).to_string());
    }
    Err(format!("未找到分组 `{q}`").into())
}

pub async fn resolve_group_id(
    http: &HttpControlClient,
    access_key: &str,
    group_ref: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let q = group_ref.trim();
    if q.is_empty() {
        return Err("分组标识不能为空".into());
    }
    let val = http.list_groups(access_key).await?;
    let groups = val
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    resolve_group_id_from_list(&groups, q)
}

pub async fn run_group_command(
    http: &HttpControlClient,
    access_key: &str,
    sub: GroupSubCmd,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match sub {
        GroupSubCmd::List => {
            let val = http.list_groups(access_key).await?;
            print_val(&val, pretty);
        }
        GroupSubCmd::Create {
            name,
            topology,
            color,
            description,
        } => {
            let val = http
                .create_group(
                    access_key,
                    &json!({
                        "name": name,
                        "topology": topology,
                        "color": color,
                        "description": description,
                    }),
                )
                .await?;
            print_val(&val, pretty);
        }
        GroupSubCmd::Update {
            group,
            name,
            topology,
            color,
            description,
        } => {
            let gid = resolve_group_id(http, access_key, &group).await?;
            let mut map = serde_json::Map::new();
            if let Some(n) = name {
                map.insert("name".into(), json!(n));
            }
            if let Some(t) = topology {
                map.insert("topology".into(), json!(t));
            }
            if let Some(c) = color {
                map.insert("color".into(), json!(c));
            }
            if let Some(d) = description {
                map.insert("description".into(), json!(d));
            }
            let val = http
                .update_group(access_key, &gid, &Value::Object(map))
                .await?;
            print_val(&val, pretty);
        }
        GroupSubCmd::Delete { group } => {
            let gid = resolve_group_id(http, access_key, &group).await?;
            let val = http.delete_group(access_key, &gid).await?;
            print_val(&val, pretty);
        }
        GroupSubCmd::Add { group, assets } => {
            let gid = resolve_group_id(http, access_key, &group).await?;
            let catalog = http.list_assets(access_key).await?;
            let mut ids = Vec::with_capacity(assets.len());
            for a_ref in &assets {
                let resolved = resolve_asset_summary(&catalog, a_ref)?;
                ids.push(resolved.id.clone());
            }
            let val = http.attach_group_assets(access_key, &gid, &ids).await?;
            print_val(&val, pretty);
        }
        GroupSubCmd::Remove { group, asset } => {
            let gid = resolve_group_id(http, access_key, &group).await?;
            let catalog = http.list_assets(access_key).await?;
            let resolved = resolve_asset_summary(&catalog, &asset)?;
            let val = http
                .detach_group_asset(access_key, &gid, &resolved.id)
                .await?;
            print_val(&val, pretty);
        }
        GroupSubCmd::Set {
            asset,
            groups,
            replace_mesh,
        } => {
            let catalog = http.list_assets(access_key).await?;
            let resolved = resolve_asset_summary(&catalog, &asset)?;
            let groups_val = http.list_groups(access_key).await?;
            let all_groups = groups_val
                .get("groups")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut gids = Vec::with_capacity(groups.len());
            for g_ref in &groups {
                let gid = resolve_group_id_from_list(&all_groups, g_ref)?;
                if !gids.contains(&gid) {
                    gids.push(gid);
                }
            }
            if !replace_mesh {
                for grp in &all_groups {
                    if grp.get("topology").and_then(Value::as_str) != Some("mesh") {
                        continue;
                    }
                    let Some(gid) = grp.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let gname = grp.get("name").and_then(Value::as_str).unwrap_or("");
                    let is_member_by_id = grp
                        .get("asset_ids")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|v| v.as_str() == Some(resolved.id.as_str()))
                        });
                    let is_member_by_name = !gname.is_empty()
                        && resolved
                            .groups
                            .iter()
                            .any(|gn| gn.eq_ignore_ascii_case(gname));
                    if (is_member_by_id || is_member_by_name) && !gids.iter().any(|x| x == gid) {
                        gids.push(gid.to_string());
                    }
                }
            }
            let val = http
                .set_asset_groups(access_key, &resolved.id, &gids)
                .await?;
            print_val(&val, pretty);
        }
    }
    Ok(())
}

pub fn default_port_for_asset_kind(kind: AssetKind) -> Option<u16> {
    match kind {
        AssetKind::Ssh => Some(22),
        AssetKind::Mysql => Some(3306),
        AssetKind::Postgres => Some(5432),
        AssetKind::Redis => Some(6379),
        AssetKind::Docker => Some(2375),
        AssetKind::Elasticsearch => Some(9200),
        AssetKind::Http => Some(80),
        _ => None,
    }
}

pub fn parse_cli_tags(raw_items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in raw_items {
        for piece in item.split(|c: char| c == ',' || c == '，' || c.is_whitespace()) {
            let clean = piece.trim().trim_start_matches('#').trim();
            if clean.is_empty() || clean.chars().count() > 32 {
                continue;
            }
            let key = clean.to_ascii_lowercase();
            if seen.insert(key) && out.len() < 32 {
                out.push(clean.to_owned());
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
struct ResolvedCredentialMeta {
    id: String,
    username: Option<String>,
}

async fn resolve_credential_ref(
    ops_http: &OpsCliHttp,
    cred_ref: &str,
) -> Result<ResolvedCredentialMeta, Box<dyn std::error::Error>> {
    let q = cred_ref.trim();
    if q.is_empty() {
        return Err("凭据引用不能为空".into());
    }
    let val = ops_http.ops_list_credentials().await?;
    let list = val
        .as_array()
        .or_else(|| val.get("credentials").and_then(Value::as_array))
        .ok_or("服务端返回的凭据列表格式异常")?;

    let pick_meta = |item: &Value| -> Option<ResolvedCredentialMeta> {
        let id = item.get("id").and_then(Value::as_str)?.trim().to_owned();
        if id.is_empty() {
            return None;
        }
        let username = item
            .get("username")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(ResolvedCredentialMeta { id, username })
    };

    if let Some(found) = list
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(q))
        .and_then(pick_meta)
    {
        return Ok(found);
    }

    let name_matches: Vec<ResolvedCredentialMeta> = list
        .iter()
        .filter(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(q))
        })
        .filter_map(pick_meta)
        .collect();
    match name_matches.len() {
        1 => Ok(name_matches.into_iter().next().unwrap()),
        0 => Err(format!(
            "未找到凭据 `{q}`，可先运行 `linkctl list credentials --pretty` 查看可用凭据"
        )
        .into()),
        _ => Err(format!(
            "凭据名称 `{q}` 匹配多条记录：{}，请使用凭据 ID (`cred_...`) 精确指定",
            name_matches
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into()),
    }
}

fn resolve_connector_node_id(
    catalog: &[AssetSummary],
    connector_ref: &str,
) -> Result<NodeId, Box<dyn std::error::Error>> {
    let q = connector_ref.trim();
    if let Ok(nid) = q.parse::<NodeId>() {
        return Ok(nid);
    }
    let resolved = resolve_asset_summary(catalog, q)?;
    let Some(nid) = resolved.host_node_id else {
        return Err(format!("资产 `{q}` 不是已入网节点，不能作为 Connector").into());
    };
    Ok(nid)
}

#[derive(Debug, Default)]
struct OpsPatchResolvedRefs {
    credential: Option<ResolvedCredentialMeta>,
    jump_host_asset_id: Option<String>,
    ssh_host_asset_id: Option<String>,
    private_key_pem: Option<String>,
}

fn build_ops_config_patch(
    driver_kind: &str,
    host: Option<&str>,
    port: Option<u16>,
    ops: &AssetOpsPatchArgs,
    refs: &OpsPatchResolvedRefs,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let mut root: Map<String, Value> = if let Some(raw_json) = ops.ops_json.as_deref() {
        let parsed: Value = serde_json::from_str(raw_json)
            .map_err(|e| format!("`--ops-json` 不是合法 JSON: {e}"))?;
        parsed
            .as_object()
            .cloned()
            .ok_or("`--ops-json` 必须是 JSON 对象")?
    } else {
        Map::new()
    };

    let kind_norm = driver_kind.trim().to_ascii_lowercase();
    let effective_user = ops
        .user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            refs.credential
                .as_ref()
                .and_then(|c| c.username.as_deref())
        });

    let mut section = Map::new();
    match kind_norm.as_str() {
        "ssh" | "server" | "nas" | "router" | "edge" | "desktop" => {
            if let Some(h) = host.map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("host".into(), json!(h));
            }
            if let Some(p) = port {
                section.insert("port".into(), json!(p));
            }
            if let Some(u) = effective_user {
                section.insert("username".into(), json!(u));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
                section.insert("authKind".into(), json!("credential"));
            }
            if let Some(pem) = refs.private_key_pem.as_deref() {
                section.insert("privateKey".into(), json!(pem));
                section.insert("authKind".into(), json!("private_key"));
            }
            if let Some(pp) = ops.passphrase.as_deref().filter(|s| !s.is_empty()) {
                section.insert("passphrase".into(), json!(pp));
            }
            if let Some(pw) = ops.password.as_deref().filter(|s| !s.is_empty()) {
                section.insert("password".into(), json!(pw));
                if !section.contains_key("authKind") {
                    section.insert("authKind".into(), json!("password"));
                }
            }
            if let Some(jump_id) = refs.jump_host_asset_id.as_deref() {
                section.insert("jumpHostAssetId".into(), json!(jump_id));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "ssh", section);
            }
        }
        "mysql" => {
            if let Some(h) = host.map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("host".into(), json!(h));
            }
            if let Some(p) = port {
                section.insert("port".into(), json!(p));
            }
            if let Some(u) = effective_user {
                section.insert("username".into(), json!(u));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
            }
            if let Some(pw) = ops.password.as_deref().filter(|s| !s.is_empty()) {
                section.insert("password".into(), json!(pw));
            }
            if let Some(db) = ops.database.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("database".into(), json!(db));
            }
            if ops.tls {
                section.insert("tls".into(), json!(true));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "mysql", section);
            }
        }
        "postgres" | "postgresql" | "pg" => {
            if let Some(h) = host.map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("host".into(), json!(h));
            }
            if let Some(p) = port {
                section.insert("port".into(), json!(p));
            }
            if let Some(u) = effective_user {
                section.insert("username".into(), json!(u));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
            }
            if let Some(pw) = ops.password.as_deref().filter(|s| !s.is_empty()) {
                section.insert("password".into(), json!(pw));
            }
            if let Some(db) = ops.database.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("database".into(), json!(db));
            }
            if ops.tls {
                section.insert("tls".into(), json!(true));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "postgres", section);
            }
        }
        "sqlite" | "sqlite3" => {
            if let Some(p) = ops.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("path".into(), json!(p));
            }
            if let Some(ssh_id) = refs.ssh_host_asset_id.as_deref() {
                section.insert("sshAssetId".into(), json!(ssh_id));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "sqlite", section);
            }
        }
        "redis" => {
            if let Some(h) = host.map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("host".into(), json!(h));
            }
            if let Some(p) = port {
                section.insert("port".into(), json!(p));
            }
            if let Some(u) = effective_user {
                section.insert("username".into(), json!(u));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
            }
            if let Some(pw) = ops.password.as_deref().filter(|s| !s.is_empty()) {
                section.insert("password".into(), json!(pw));
            }
            if let Some(db_str) = ops.database.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let db_idx = db_str
                    .parse::<i64>()
                    .map_err(|_| format!("Redis `--db` 必须是整数（收到 `{db_str}`）"))?;
                section.insert("database".into(), json!(db_idx));
            }
            if ops.tls {
                section.insert("tls".into(), json!(true));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "redis", section);
            }
        }
        "docker" => {
            if let Some(ep) = ops.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("endpoint".into(), json!(ep));
            }
            if let Some(ssh_id) = refs.ssh_host_asset_id.as_deref() {
                section.insert("sshAssetId".into(), json!(ssh_id));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "docker", section);
            }
        }
        "s3" | "oss" | "cos" | "minio" | "r2" => {
            if let Some(ep) = ops.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("endpoint".into(), json!(ep));
            }
            if let Some(reg) = ops.region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("region".into(), json!(reg));
            }
            if let Some(b) = ops.bucket.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("bucket".into(), json!(b));
            }
            if let Some(ak) = ops
                .access_key_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    refs.credential
                        .as_ref()
                        .and_then(|c| c.username.as_deref())
                })
            {
                section.insert("accessKeyId".into(), json!(ak));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
            }
            if let Some(sk) = ops.secret_access_key.as_deref().filter(|s| !s.is_empty()) {
                section.insert("secretAccessKey".into(), json!(sk));
            }
            if ops.path_style {
                section.insert("pathStyle".into(), json!(true));
            }
            if !section.is_empty() {
                section.entry("region".to_owned()).or_insert_with(|| json!("us-east-1"));
                merge_json_section(&mut root, "s3", section);
            }
        }
        "elasticsearch" | "es" | "opensearch" => {
            if let Some(ep) = ops.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("endpoint".into(), json!(ep));
            } else if let Some(h) = host.map(str::trim).filter(|s| !s.is_empty()) {
                let has_explicit_port = |authority: &str| {
                    let hp = authority.rsplit_once('@').map(|(_, v)| v).unwrap_or(authority);
                    if hp.starts_with('[') {
                        hp.contains("]:")
                    } else {
                        hp.contains(':')
                    }
                };
                let derived = if let Some((scheme, rest)) = h
                    .strip_prefix("https://")
                    .map(|r| ("https", r))
                    .or_else(|| h.strip_prefix("http://").map(|r| ("http", r)))
                {
                    let (authority, suffix) = match rest.find('/') {
                        Some(idx) => (&rest[..idx], &rest[idx..]),
                        None => (rest, ""),
                    };
                    let default_port = if scheme == "https" { 443 } else { 80 };
                    if !authority.is_empty() && !has_explicit_port(authority) {
                        if let Some(p) = port.filter(|&p| p > 0 && p != default_port) {
                            format!("{scheme}://{authority}:{p}{suffix}")
                        } else {
                            h.to_owned()
                        }
                    } else {
                        h.to_owned()
                    }
                } else {
                    let (authority, suffix) = match h.find('/') {
                        Some(idx) => (&h[..idx], &h[idx..]),
                        None => (h, ""),
                    };
                    let eff_port = port.filter(|&p| p > 0).unwrap_or(9200);
                    let scheme = if ops.tls || eff_port == 443 {
                        "https"
                    } else {
                        "http"
                    };
                    if has_explicit_port(authority) {
                        format!("{scheme}://{h}")
                    } else if eff_port == 443 {
                        format!("{scheme}://{authority}{suffix}")
                    } else {
                        format!("{scheme}://{authority}:{eff_port}{suffix}")
                    }
                };
                section.insert("endpoint".into(), json!(derived));
            }
            if let Some(ak) = ops.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("authType".into(), json!("api_key"));
                section.insert("apiKey".into(), json!(ak));
            } else if let Some(bt) = ops
                .bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                section.insert("authType".into(), json!("bearer"));
                section.insert("bearerToken".into(), json!(bt));
            } else if refs.credential.is_some()
                || effective_user.is_some()
                || ops.password.as_deref().is_some_and(|s| !s.is_empty())
            {
                section.insert("authType".into(), json!("basic"));
            }
            if let Some(u) = effective_user {
                section.insert("username".into(), json!(u));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
            }
            if let Some(pw) = ops.password.as_deref().filter(|s| !s.is_empty()) {
                section.insert("password".into(), json!(pw));
            }
            if let Some(di) = ops
                .default_index
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                section.insert("defaultIndex".into(), json!(di));
            }
            if ops.tls_skip_verify {
                section.insert("tlsSkipVerify".into(), json!(true));
            }
            if ops.read_only {
                section.insert("readOnly".into(), json!(true));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "elasticsearch", section);
            }
        }
        "http" | "custom" => {
            if let Some(ep) = ops.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                section.insert("baseUrl".into(), json!(ep));
            }
            if let Some(cred) = refs.credential.as_ref() {
                section.insert("credentialId".into(), json!(cred.id));
            }
            if !section.is_empty() {
                merge_json_section(&mut root, "custom", section);
            }
        }
        _ => {}
    }

    if root.is_empty() {
        return Ok(None);
    }
    if ops.ai {
        root.insert("ai".into(), json!(true));
    }
    Ok(Some(Value::Object(root)))
}

fn merge_json_section(root: &mut Map<String, Value>, key: &str, patch: Map<String, Value>) {
    match root.get_mut(key).and_then(Value::as_object_mut) {
        Some(existing) => {
            for (k, v) in patch {
                existing.entry(k).or_insert(v);
            }
        }
        None => {
            root.insert(key.to_owned(), Value::Object(patch));
        }
    }
}

async fn resolve_ops_patch_refs(
    http: &HttpControlClient,
    ops_http: &OpsCliHttp,
    access_key: &str,
    catalog: Option<&[AssetSummary]>,
    ops: &AssetOpsPatchArgs,
) -> Result<OpsPatchResolvedRefs, Box<dyn std::error::Error>> {
    let mut out = OpsPatchResolvedRefs::default();
    if let Some(cred_ref) = ops.credential.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.credential = Some(resolve_credential_ref(ops_http, cred_ref).await?);
    }
    if let Some(key_path) = ops.private_key_file.as_ref() {
        let pem = std::fs::read_to_string(key_path)
            .map_err(|e| format!("读取私钥文件 `{}` 失败: {e}", key_path.display()))?;
        if pem.trim().is_empty() {
            return Err(format!("私钥文件 `{}` 为空", key_path.display()).into());
        }
        out.private_key_pem = Some(pem);
    }
    if ops.jump_host.is_some() || ops.ssh_host.is_some() {
        let owned_catalog;
        let assets: &[AssetSummary] = match catalog {
            Some(c) => c,
            None => {
                owned_catalog = http.list_assets(access_key).await?;
                &owned_catalog
            }
        };
        if let Some(jh) = ops.jump_host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            out.jump_host_asset_id = Some(resolve_asset_summary(assets, jh)?.id.clone());
        }
        if let Some(sh) = ops.ssh_host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            out.ssh_host_asset_id = Some(resolve_asset_summary(assets, sh)?.id.clone());
        }
    }
    Ok(out)
}

pub async fn run_asset_command(
    http: &HttpControlClient,
    access_key: &str,
    sub: AssetSubCmd,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match sub {
        AssetSubCmd::Add {
            name,
            kind,
            alias,
            connector,
            host,
            port,
            proto,
            tag,
            group,
            ops,
        } => {
            let parsed_kind = AssetKind::parse(&kind)
                .ok_or_else(|| format!("未知资产类型 `{kind}`（支持 ssh / mysql / postgres / sqlite / redis / docker / s3 / es / http / tcp / iot / custom）"))?;
            let target_proto = match proto.trim().to_ascii_lowercase().as_str() {
                "tcp" => PortProtocol::Tcp,
                "udp" => PortProtocol::Udp,
                other => return Err(format!("未知协议 `{other}`（支持 tcp 或 udp）").into()),
            };
            let need_catalog = connector.is_some() || ops.jump_host.is_some() || ops.ssh_host.is_some();
            let catalog = if need_catalog {
                Some(http.list_assets(access_key).await?)
            } else {
                None
            };
            let connector_node_id = match connector.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(c_ref) => Some(resolve_connector_node_id(catalog.as_deref().unwrap_or(&[]), c_ref)?),
                None => None,
            };
            let mut group_ids = Vec::with_capacity(group.len());
            for g_ref in &group {
                let gid = resolve_group_id(http, access_key, g_ref).await?;
                if !group_ids.contains(&gid) {
                    group_ids.push(gid);
                }
            }
            let tags = parse_cli_tags(&tag);
            let effective_port = port.or_else(|| {
                if host.as_deref().is_some_and(|h| !h.trim().is_empty()) {
                    default_port_for_asset_kind(parsed_kind)
                } else {
                    None
                }
            });

            let ops_http = OpsCliHttp::new(http, access_key, ops.ai);
            let refs = resolve_ops_patch_refs(http, &ops_http, access_key, catalog.as_deref(), &ops).await?;
            let ops_patch = build_ops_config_patch(
                parsed_kind.as_str(),
                host.as_deref(),
                effective_port,
                &ops,
                &refs,
            )?;

            let created = http
                .register_external_asset(
                    access_key,
                    &RegisterExternalAssetRequest {
                        connector_node_id,
                        kind: parsed_kind,
                        name,
                        alias,
                        target_host: host,
                        target_port: effective_port,
                        target_proto,
                        actions: vec![],
                        tags: tags.clone(),
                        group_ids,
                    },
                )
                .await?;
            let asset_id = created
                .get("id")
                .and_then(Value::as_str)
                .ok_or("服务端未返回新资产 ID")?
                .to_owned();

            let ops_config_view = if let Some(patch) = ops_patch {
                Some(ops_http.ops_update_asset_config(&asset_id, &patch).await?)
            } else {
                None
            };

            let test_result = if ops.test {
                Some(
                    ops_http
                        .ops_test_asset(&asset_id, &json!({ "kind": parsed_kind.as_str() }))
                        .await?,
                )
            } else {
                None
            };

            let mut out = created.as_object().cloned().unwrap_or_default();
            out.insert("ok".into(), json!(true));
            out.insert("tags".into(), json!(tags));
            if let Some(cfg) = ops_config_view {
                out.insert("opsConfig".into(), cfg);
            }
            if let Some(test) = test_result {
                out.insert("test".into(), test);
            }
            print_val(&Value::Object(out), pretty);
        }
        AssetSubCmd::Update {
            asset,
            name,
            alias,
            host,
            port,
            tag,
            add_tag,
            rm_tag,
            group,
        } => {
            let catalog = http.list_assets(access_key).await?;
            let resolved = resolve_asset_summary(&catalog, &asset)?;
            let mut payload = Map::new();
            if let Some(n) = name {
                payload.insert("name".into(), json!(n.trim()));
            }
            if let Some(al) = alias {
                payload.insert("alias".into(), json!(al.trim()));
            }
            if let Some(h) = host {
                let trimmed = h.trim();
                payload.insert(
                    "target_host".into(),
                    if trimmed.is_empty() {
                        Value::Null
                    } else {
                        json!(trimmed)
                    },
                );
            }
            if let Some(p) = port {
                payload.insert("target_port".into(), json!(p));
            }

            let mut next_tags: Option<Vec<String>> = if !tag.is_empty() {
                Some(parse_cli_tags(&tag))
            } else if !add_tag.is_empty() || !rm_tag.is_empty() {
                Some(resolved.tags.clone())
            } else {
                None
            };
            if let Some(ref mut list) = next_tags {
                if !add_tag.is_empty() {
                    let mut combined = list.clone();
                    combined.extend(add_tag);
                    *list = parse_cli_tags(&combined);
                }
                if !rm_tag.is_empty() {
                    let to_remove: std::collections::HashSet<String> = parse_cli_tags(&rm_tag)
                        .into_iter()
                        .map(|t| t.to_ascii_lowercase())
                        .collect();
                    list.retain(|t| !to_remove.contains(&t.to_ascii_lowercase()));
                }
                payload.insert("tags".into(), json!(list));
            }

            if payload.is_empty() && group.is_empty() {
                return Err("请至少指定一项要更新的字段（--name / --alias / --host / --port / --tag / --add-tag / --rm-tag / --group）".into());
            }

            let mut result = if !payload.is_empty() {
                http.update_asset(access_key, &resolved.id, &Value::Object(payload))
                    .await?
            } else {
                json!({ "ok": true, "id": resolved.id })
            };

            if !group.is_empty() {
                let groups_val = http.list_groups(access_key).await?;
                let all_groups = groups_val
                    .get("groups")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut gids = Vec::with_capacity(group.len());
                for g_ref in &group {
                    let gid = resolve_group_id_from_list(&all_groups, g_ref)?;
                    if !gids.contains(&gid) {
                        gids.push(gid);
                    }
                }
                for grp in &all_groups {
                    if grp
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case("personal-mesh"))
                        && let Some(gid) = grp.get("id").and_then(Value::as_str)
                        && (grp
                            .get("asset_ids")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter().any(|v| v.as_str() == Some(resolved.id.as_str()))
                            })
                            || resolved
                                .groups
                                .iter()
                                .any(|gn| gn.eq_ignore_ascii_case("personal-mesh")))
                        && !gids.iter().any(|x| x == gid)
                    {
                        gids.push(gid.to_owned());
                    }
                }
                let grp_resp = http.set_asset_groups(access_key, &resolved.id, &gids).await?;
                if let Some(obj) = result.as_object_mut() {
                    obj.insert("groups".into(), grp_resp);
                }
            }
            print_val(&result, pretty);
        }
        AssetSubCmd::Config {
            asset,
            kind,
            host,
            port,
            ops,
        } => {
            let catalog = http.list_assets(access_key).await?;
            let resolved = resolve_asset_summary(&catalog, &asset)?;
            let driver_kind = kind
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| resolved.kind.as_str());
            let ops_http = OpsCliHttp::new(http, access_key, ops.ai);
            let refs =
                resolve_ops_patch_refs(http, &ops_http, access_key, Some(&catalog), &ops).await?;
            let patch = build_ops_config_patch(
                driver_kind,
                host.as_deref(),
                port,
                &ops,
                &refs,
            )?
            .ok_or("未指定任何运维配置项（如 --host / --port / --credential / --user / --db / --endpoint / --ops-json）")?;

            let saved = ops_http.ops_update_asset_config(&resolved.id, &patch).await?;
            if ops.test {
                let test = ops_http
                    .ops_test_asset(&resolved.id, &json!({ "kind": driver_kind }))
                    .await?;
                print_val(
                    &json!({
                        "ok": true,
                        "assetId": resolved.id,
                        "asset": resolved.name,
                        "opsConfig": saved,
                        "test": test,
                    }),
                    pretty,
                );
            } else {
                print_val(&saved, pretty);
            }
        }
        AssetSubCmd::Test {
            asset,
            asset_type,
            ai,
        } => {
            let catalog = http.list_assets(access_key).await?;
            let resolved = resolve_asset_summary(&catalog, &asset)?;
            let driver_kind = asset_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| resolved.kind.as_str());
            let ops_http = OpsCliHttp::new(http, access_key, ai);
            let res = ops_http
                .ops_test_asset(&resolved.id, &json!({ "kind": driver_kind }))
                .await?;
            print_val(&res, pretty);
        }
        AssetSubCmd::Rm { asset, force } => {
            require_human_tty("linkctl asset rm")?;
            let catalog = http.list_assets(access_key).await?;
            let resolved = resolve_asset_summary(&catalog, &asset)?;
            let val = http.delete_asset(access_key, &resolved.id, force).await?;
            print_val(&val, pretty);
        }
    }
    Ok(())
}

#[derive(Subcommand, Debug)]
pub enum GetSubCmd {
    /// Inspect one asset's metadata and non-secret ops configuration.
    Asset {
        asset: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum PolicySubCmd {
    /// Inspect effective policy rules (read-only; safe for AI Agents without TTY).
    Show {
        /// Target asset name/ID (omit if using `--group` or `--global`).
        asset: Option<String>,
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        global: bool,
        #[arg(long = "type")]
        resource_kind: Option<String>,
    },
    /// Add an Allow rule (human interactive TTY required).
    Allow {
        /// Target asset name/ID (omit if using `--group` or `--global`).
        target: Option<String>,
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        global: bool,
        #[arg(long = "type", default_value = "")]
        resource_kind: String,
        #[arg(long, default_value = "")]
        note: String,
        #[arg(required = true, last = true)]
        patterns: Vec<String>,
    },
    /// Add a Deny rule (human interactive TTY required).
    Deny {
        /// Target asset name/ID (omit if using `--group` or `--global`).
        target: Option<String>,
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        global: bool,
        #[arg(long = "type", default_value = "")]
        resource_kind: String,
        #[arg(long, default_value = "")]
        note: String,
        #[arg(required = true, last = true)]
        patterns: Vec<String>,
    },
    /// Remove a policy rule by ID (human interactive TTY required).
    Rm {
        rule_id: String,
    },
}

fn print_val(val: &impl serde::Serialize, pretty: bool) {
    let s = if pretty {
        serde_json::to_string_pretty(val).unwrap_or_default()
    } else {
        serde_json::to_string(val).unwrap_or_default()
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{s}");
}

// ── Ops CLI HTTP Helper, Headers, Timeouts & Approval Response Mapping ────

fn pct_encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Builds mandatory CLI caller headers (`X-MoraLink-Client: cli` and optional `X-MoraLink-AI: 1`)
/// so the server strictly enforces UI-only `approvalMode` mutations and AI guardrails.
pub fn build_ops_cli_headers(ai: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-moralink-client"),
        HeaderValue::from_static("cli"),
    );
    if ai {
        headers.insert(
            HeaderName::from_static("x-moralink-ai"),
            HeaderValue::from_static("1"),
        );
    }
    headers
}

/// Computes a generous HTTP client timeout for `POST /api/v1/ops/exec` so cross-device
/// Web/Desktop live approval cards (up to 60s wait) plus command execution are never
/// prematurely aborted. Defaults (`timeout_secs = 30`) yield `100s` (`>= 90s`).
pub fn ops_exec_http_timeout_secs(timeout_secs: u64) -> u64 {
    timeout_secs.saturating_add(70).clamp(75, 300)
}

/// Returns `true` if a JSON response payload indicates an explicit human rejection (`USER_DENIED`).
pub fn is_user_denied_value(val: &Value) -> bool {
    if val.get("deniedByUser").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if val
        .get("code")
        .and_then(Value::as_str)
        .is_some_and(|c| c.eq_ignore_ascii_case("USER_DENIED"))
    {
        return true;
    }
    if val
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("user_denied"))
    {
        return true;
    }
    false
}

/// Parses an ops HTTP JSON body, mapping `USER_DENIED` responses (whether HTTP 403 or 200)
/// to `CliExitError::user_denied()` (exit code `4`, stderr `USER DENIED`).
pub fn parse_ops_json_body(
    status_code: u16,
    body: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if is_user_denied_value(&val) {
            return Err(Box::new(CliExitError::user_denied()));
        }
        if (200..300).contains(&status_code) {
            return Ok(val);
        }
        if val
            .get("code")
            .and_then(Value::as_str)
            .is_some_and(|c| c.eq_ignore_ascii_case("POLICY_BLOCKED"))
        {
            let reason = val
                .get("error")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("策略拦截");
            return Err(Box::new(CliExitError::policy_blocked(reason)));
        }
        return Err(Box::new(NodeCoreError::ServerHttp {
            status: status_code,
            body: body.to_owned(),
        }));
    }
    if !(200..300).contains(&status_code) {
        return Err(Box::new(NodeCoreError::ServerHttp {
            status: status_code,
            body: body.to_owned(),
        }));
    }
    let val: Value = serde_json::from_str(body)?;
    Ok(val)
}

/// Inspects a `POST /api/v1/ops/batch` response payload for `USER_DENIED`,
/// `needs_authorization`, or `needs_tty` items and returns the corresponding `CliExitError`.
pub fn check_batch_response_error(resp: &Value) -> Option<CliExitError> {
    if is_user_denied_value(resp) {
        return Some(CliExitError::user_denied());
    }
    let arr = resp.get("results").and_then(Value::as_array)?;
    if arr.iter().any(is_user_denied_value) {
        return Some(CliExitError::user_denied());
    }
    let auth_cmds: Vec<String> = arr
        .iter()
        .filter(|r| r.get("status").and_then(Value::as_str) == Some("needs_authorization"))
        .filter_map(|r| {
            r.get("authCommand")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    let has_needs_auth = arr
        .iter()
        .any(|r| r.get("status").and_then(Value::as_str) == Some("needs_authorization"));
    let has_needs_tty = arr
        .iter()
        .any(|r| r.get("status").and_then(Value::as_str) == Some("needs_tty"));
    if has_needs_auth {
        let joined = if auth_cmds.is_empty() {
            None
        } else {
            Some(auth_cmds.join("\n  "))
        };
        return Some(CliExitError::needs_authorization(
            "batch 中存在尚未授权的写操作",
            joined.as_deref(),
        ));
    }
    if has_needs_tty {
        return Some(CliExitError::needs_tty(
            "batch 中存在无法通过规则预授权的操作",
        ));
    }
    None
}

struct OpsCliHttp {
    base_url: String,
    access_key: String,
    ai: bool,
    client: reqwest::Client,
}

impl OpsCliHttp {
    fn new(http: &HttpControlClient, access_key: &str, ai: bool) -> Self {
        let base_url = http.base_url().trim_end_matches('/').to_owned();
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15));
        if crate::client::is_loopback_http_url(&base_url) {
            builder = builder.no_proxy();
        }
        let client = builder.build().expect("reqwest ops cli client");
        Self {
            base_url,
            access_key: access_key.trim().to_owned(),
            ai,
            client,
        }
    }

    fn apply_headers(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.bearer_auth(&self.access_key)
            .headers(build_ops_cli_headers(self.ai))
    }

    async fn read_json_response(
        resp: reqwest::Response,
        map_forbidden_to_policy: bool,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        if map_forbidden_to_policy
            && status == 403
            && let Ok(val) = serde_json::from_str::<Value>(&body)
            && !is_user_denied_value(&val)
            && val
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|c| c.eq_ignore_ascii_case("FORBIDDEN"))
        {
            let reason = val
                .get("error")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("策略拦截");
            return Err(Box::new(CliExitError::policy_blocked(reason)));
        }
        parse_ops_json_body(status, &body)
    }

    async fn ops_help(&self, target: &str) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.get(format!(
                "{}/api/v1/ops/help/{}",
                self.base_url,
                pct_encode_segment(target.trim())
            )))
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_list_credentials(&self) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(
                self.client
                    .get(format!("{}/api/v1/ops/credentials", self.base_url)),
            )
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_list_drivers(&self) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(
                self.client
                    .get(format!("{}/api/v1/ops/drivers", self.base_url)),
            )
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_get_asset_config(
        &self,
        asset_id: &str,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.get(format!(
                "{}/api/v1/ops/assets/{}/config",
                self.base_url,
                pct_encode_segment(asset_id)
            )))
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_update_asset_config(
        &self,
        asset_id: &str,
        payload: &Value,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.put(format!(
                "{}/api/v1/ops/assets/{}/config",
                self.base_url,
                pct_encode_segment(asset_id)
            )))
            .json(payload)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_test_asset(
        &self,
        asset_id: &str,
        payload: &Value,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.post(format!(
                "{}/api/v1/ops/assets/{}/test",
                self.base_url,
                pct_encode_segment(asset_id)
            )))
            .json(payload)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_list_policies(
        &self,
        query: &[(&str, String)],
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let mut req = self.apply_headers(
            self.client
                .get(format!("{}/api/v1/ops/policies", self.base_url)),
        );
        if !query.is_empty() {
            req = req.query(query);
        }
        let resp = req.send().await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_create_policy(&self, payload: &Value) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(
                self.client
                    .post(format!("{}/api/v1/ops/policies", self.base_url)),
            )
            .json(payload)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_delete_policy(&self, rule_id: &str) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.delete(format!(
                "{}/api/v1/ops/policies/{}",
                self.base_url,
                pct_encode_segment(rule_id)
            )))
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_exec(
        &self,
        payload: &Value,
        timeout_secs: u64,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(
                self.client
                    .post(format!("{}/api/v1/ops/exec", self.base_url)),
            )
            .timeout(Duration::from_secs(ops_exec_http_timeout_secs(timeout_secs)))
            .json(payload)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_batch(&self, payload: &Value) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(
                self.client
                    .post(format!("{}/api/v1/ops/batch", self.base_url)),
            )
            .timeout(Duration::from_secs(180))
            .json(payload)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_cp_check(&self, payload: &Value) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(
                self.client
                    .post(format!("{}/api/v1/ops/cp/check", self.base_url)),
            )
            .timeout(Duration::from_secs(90))
            .json(payload)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_sftp_download(
        &self,
        asset_id: &str,
        remote_path: &str,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.get(format!(
                "{}/api/v1/ops/ssh/{}/sftp/download",
                self.base_url,
                pct_encode_segment(asset_id),
            )))
            .query(&[("path", remote_path)])
            .timeout(Duration::from_secs(180))
            .send()
            .await?;
        Self::read_binary_response(resp, false).await
    }

    async fn ops_sftp_upload(
        &self,
        asset_id: &str,
        remote_path: &str,
        data: Vec<u8>,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.post(format!(
                "{}/api/v1/ops/ssh/{}/sftp/upload",
                self.base_url,
                pct_encode_segment(asset_id),
            )))
            .query(&[("path", remote_path)])
            .timeout(Duration::from_secs(180))
            .body(data)
            .send()
            .await?;
        Self::read_json_response(resp, false).await
    }

    async fn ops_s3_download(
        &self,
        asset_id: &str,
        bucket: &str,
        key: &str,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let resp = self
            .apply_headers(self.client.get(format!(
                "{}/api/v1/ops/s3/{}/object",
                self.base_url,
                pct_encode_segment(asset_id),
            )))
            .query(&[("bucket", bucket), ("key", key)])
            .timeout(Duration::from_secs(180))
            .send()
            .await?;
        Self::read_binary_response(resp, true).await
    }

    async fn ops_s3_upload(
        &self,
        asset_id: &str,
        bucket: &str,
        key: &str,
        data: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let mut req = self
            .apply_headers(self.client.post(format!(
                "{}/api/v1/ops/s3/{}/object",
                self.base_url,
                pct_encode_segment(asset_id),
            )))
            .query(&[("bucket", bucket), ("key", key)])
            .timeout(Duration::from_secs(180));
        if let Some(ct) = content_type.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header(CONTENT_TYPE, ct);
        }
        let resp = req.body(data).send().await?;
        Self::read_json_response(resp, true).await
    }

    async fn read_binary_response(
        resp: reqwest::Response,
        map_forbidden_to_policy: bool,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            let body_text = String::from_utf8_lossy(&bytes);
            if let Ok(val) = serde_json::from_str::<Value>(&body_text) {
                if is_user_denied_value(&val) {
                    return Err(Box::new(CliExitError::user_denied()));
                }
                if status.as_u16() == 403
                    && val.get("code").and_then(Value::as_str).is_some_and(|c| {
                        c.eq_ignore_ascii_case("POLICY_BLOCKED")
                            || (map_forbidden_to_policy && c.eq_ignore_ascii_case("FORBIDDEN"))
                    })
                {
                    let reason = val
                        .get("error")
                        .or_else(|| val.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("策略拦截");
                    return Err(Box::new(CliExitError::policy_blocked(reason)));
                }
            }
            return Err(Box::new(NodeCoreError::ServerHttp {
                status: status.as_u16(),
                body: body_text.into_owned(),
            }));
        }
        Ok(bytes.to_vec())
    }
}

pub fn resolve_asset_summary<'a>(
    assets: &'a [AssetSummary],
    query: &str,
) -> Result<&'a AssetSummary, String> {
    let q = query.trim();
    if let Some(a) = assets.iter().find(|a| a.id == q) {
        return Ok(a);
    }
    let alias_matches: Vec<&AssetSummary> = assets
        .iter()
        .filter(|a| !a.alias.is_empty() && a.alias.eq_ignore_ascii_case(q))
        .collect();
    if alias_matches.len() == 1 {
        return Ok(alias_matches[0]);
    }
    if alias_matches.len() > 1 {
        return Err(format!(
            "资产别名 `{q}` 匹配多个资产：{}，请使用资产 ID 精确指定",
            alias_matches
                .iter()
                .map(|a| format!("{}({})", a.name, a.id))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let name_matches: Vec<&AssetSummary> = assets
        .iter()
        .filter(|a| a.name.eq_ignore_ascii_case(q))
        .collect();
    match name_matches.len() {
        1 => Ok(name_matches[0]),
        0 => Err(format!("未找到资产 `{q}`")),
        _ => Err(format!(
            "资产名 `{q}` 匹配多个资产：{}，请使用资产 ID 精确指定",
            name_matches
                .iter()
                .map(|a| format!("{}({})", a.name, a.id))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

pub async fn run_list_command(
    http: &HttpControlClient,
    access_key: &str,
    sub: ListSubCmd,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match sub {
        ListSubCmd::Assets {
            asset_type,
            tag,
            group,
            online,
        } => {
            let mut assets = http.list_assets(access_key).await?;
            if let Some(raw_k) = asset_type.as_deref() {
                let k = AssetKind::parse(raw_k)
                    .ok_or_else(|| format!("未知资产类型 `{raw_k}`"))?;
                assets.retain(|a| a.kind == k);
            }
            if let Some(t) = tag.as_deref() {
                assets.retain(|a| a.tags.iter().any(|x| x.eq_ignore_ascii_case(t)));
            }
            if let Some(g) = group.as_deref() {
                filter_assets_by_group(http, access_key, &mut assets, g).await;
            }
            if online {
                assets.retain(|a| a.online);
            }
            print_val(&assets, pretty);
        }
        ListSubCmd::Groups => {
            let val = http.list_groups(access_key).await?;
            print_val(&val, pretty);
        }
        ListSubCmd::Credentials => {
            let ops_http = OpsCliHttp::new(http, access_key, false);
            let creds = ops_http.ops_list_credentials().await?;
            print_val(&creds, pretty);
        }
        ListSubCmd::Drivers => {
            let ops_http = OpsCliHttp::new(http, access_key, false);
            let drivers = ops_http.ops_list_drivers().await?;
            print_val(&drivers, pretty);
        }
        ListSubCmd::Audit {
            asset,
            event,
            limit,
        } => {
            let asset_id = if let Some(ref a_ref) = asset {
                let assets = http.list_assets(access_key).await?;
                match resolve_asset_summary(&assets, a_ref) {
                    Ok(a) => Some(a.id.clone()),
                    Err(_) => Some(a_ref.clone()),
                }
            } else {
                None
            };
            let rows = http
                .list_audit(access_key, limit, asset_id.as_deref(), event.as_deref())
                .await?;
            print_val(&rows, pretty);
        }
    }
    Ok(())
}

pub async fn run_get_command(
    http: &HttpControlClient,
    access_key: &str,
    sub: GetSubCmd,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match sub {
        GetSubCmd::Asset { asset } => {
            let assets = http.list_assets(access_key).await?;
            let found = resolve_asset_summary(&assets, &asset).map_err(std::io::Error::other)?;
            let ops_http = OpsCliHttp::new(http, access_key, false);
            let ops_cfg = ops_http.ops_get_asset_config(&found.id).await.ok();
            print_val(
                &json!({
                    "asset": found,
                    "opsConfig": ops_cfg,
                }),
                pretty,
            );
        }
    }
    Ok(())
}

pub async fn run_help_command(
    http: &HttpControlClient,
    access_key: &str,
    target: &str,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ops_http = OpsCliHttp::new(http, access_key, false);
    let doc = ops_http.ops_help(target).await?;
    print_val(&doc, pretty);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_ops_exec_command(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    driver_type: Option<&str>,
    database: Option<&str>,
    command: &str,
    timeout_secs: u64,
    ai: bool,
    strict: bool,
    review_requested: bool,
    risk_reason: Option<&str>,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ops_http = OpsCliHttp::new(http, access_key, ai);
    let clean_risk_reason = risk_reason.map(str::trim).filter(|s| !s.is_empty());
    let mut payload = json!({
        "asset": asset,
        "type": driver_type,
        "database": database,
        "command": command,
        "timeoutSecs": timeout_secs,
        "ai": ai,
        "strict": strict,
        "confirmed": false,
        "reviewRequested": review_requested || clean_risk_reason.is_some(),
        "riskReason": clean_risk_reason,
        "source": if ai { "ai" } else { "cli" },
    });

    let mut resp = ops_http.ops_exec(&payload, timeout_secs).await?;
    if is_user_denied_value(&resp) {
        return Err(Box::new(CliExitError::user_denied()));
    }
    let status = resp
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("error")
        .to_owned();

    if status == "policy_blocked" {
        let reason = resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("策略拦截");
        return Err(Box::new(CliExitError::policy_blocked(reason)));
    }

    if status == "needs_authorization" || status == "needs_tty" {
        let reason = resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("需要人工授权")
            .to_owned();
        let auth_cmd = resp.get("authCommand").and_then(Value::as_str);
        let unauthorizable = status == "needs_tty";

        if !is_interactive_tty() {
            if unauthorizable {
                return Err(Box::new(CliExitError::needs_tty(&reason)));
            }
            return Err(Box::new(CliExitError::needs_authorization(
                &reason, auth_cmd,
            )));
        }

        let asset_name = resp
            .get("assetName")
            .and_then(Value::as_str)
            .unwrap_or(asset);
        let driver = resp.get("driver").and_then(Value::as_str).unwrap_or("ops");
        let subject = resp
            .pointer("/decision/normalizedSubject")
            .and_then(Value::as_str)
            .unwrap_or(command);
        let suggested = resp
            .pointer("/decision/suggestedPattern")
            .and_then(Value::as_str);

        match prompt_tty_approval(
            asset_name,
            driver,
            subject,
            &reason,
            suggested,
            !unauthorizable && suggested.is_some_and(|s| !s.is_empty()),
        ) {
            TtyApprovalChoice::Deny => {
                return Err(Box::new(CliExitError::user_denied()));
            }
            TtyApprovalChoice::AllowOnce => {
                payload["confirmed"] = Value::Bool(true);
                resp = ops_http.ops_exec(&payload, timeout_secs).await?;
            }
            TtyApprovalChoice::AllowAlways => {
                if let Some(pat) = suggested.filter(|s| !s.is_empty()) {
                    let _ = ops_http
                        .ops_create_policy(&json!({
                            "scopeKind": "asset",
                            "target": asset_name,
                            "type": driver,
                            "effect": "allow",
                            "pattern": pat,
                            "note": "approved via linkctl interactive TTY",
                            "createdBy": "tty",
                        }))
                        .await?;
                }
                payload["confirmed"] = Value::Bool(true);
                resp = ops_http.ops_exec(&payload, timeout_secs).await?;
            }
        }
    }

    if is_user_denied_value(&resp) {
        return Err(Box::new(CliExitError::user_denied()));
    }

    print_val(&resp, pretty);
    if resp.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = resp
            .get("exitCode")
            .and_then(Value::as_i64)
            .unwrap_or(1) as i32;
        return Err(Box::new(CliExitError::new(
            if code == 0 { 1 } else { code },
            String::new(),
        )));
    }
    Ok(())
}

pub async fn run_ops_batch_command(
    http: &HttpControlClient,
    access_key: &str,
    specs: Vec<String>,
    ai: bool,
    strict: bool,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ops_http = OpsCliHttp::new(http, access_key, ai);
    let items: Vec<Value> = if !specs.is_empty() {
        let mut parsed = Vec::with_capacity(specs.len());
        for raw in &specs {
            let parts: Vec<&str> = raw.splitn(3, ':').collect();
            if parts.len() != 3 || parts[1].trim().is_empty() || parts[2].trim().is_empty() {
                return Err(format!(
                    "batch 参数格式应为 `<type>:<asset>:<command>`，收到: `{raw}`"
                )
                .into());
            }
            parsed.push(json!({
                "type": parts[0].trim(),
                "asset": parts[1].trim(),
                "command": parts[2].trim(),
            }));
        }
        parsed
    } else {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        let val: Value = serde_json::from_str(buf.trim())
            .map_err(|e| format!("无法解析 stdin JSON（期望 `{{\"items\":[...]}}`）: {e}"))?;
        val.get("items")
            .or_else(|| val.get("commands"))
            .and_then(Value::as_array)
            .cloned()
            .ok_or("stdin JSON 缺少 `items` 数组")?
    };

    let resp = ops_http
        .ops_batch(&json!({
            "items": items,
            "ai": ai,
            "strict": strict,
            "source": if ai { "ai" } else { "cli" },
        }))
        .await?;

    if let Some(cli_err) = check_batch_response_error(&resp) {
        print_val(&resp, pretty);
        return Err(Box::new(cli_err));
    }

    print_val(&resp, pretty);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CpEndpoint {
    Local(String),
    Remote { asset: String, path: String },
}

fn parse_cp_endpoint(raw: &str) -> CpEndpoint {
    // Distinguish Windows drive letters (C:\...) or relative ./ paths from
    // `<asset>:/remote/path` or `<asset>:s3://<bucket>/<key>`.
    if let Some((left, right)) = raw.split_once(':')
        && left.len() > 1
        && !left.contains('/')
        && !left.contains('\\')
        && !left.starts_with('.')
        && (right.starts_with('/') || right.starts_with("s3://") || right.starts_with("S3://"))
    {
        return CpEndpoint::Remote {
            asset: left.to_owned(),
            path: right.to_owned(),
        };
    }
    CpEndpoint::Local(raw.to_owned())
}

/// Parses an S3 remote path (`/<bucket>/<key>`, `<bucket>/<key>`, or `s3://<bucket>/<key>`)
/// into `(bucket, key)`.
///
/// When a single segment without `/` is provided and the asset configures a `default_bucket`,
/// resolves to `(default_bucket, segment)`. Always errors when the key is missing or empty.
pub fn parse_s3_object_path(
    raw: &str,
    default_bucket: Option<&str>,
) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("s3://")
        .or_else(|| trimmed.strip_prefix("S3://"))
        .or_else(|| {
            let leading = trimmed.trim_start_matches('/');
            leading
                .strip_prefix("s3://")
                .or_else(|| leading.strip_prefix("S3://"))
        })
        .unwrap_or(trimmed);
    let stripped = without_scheme.trim_start_matches('/');
    if stripped.is_empty() {
        return Err("S3 对象路径不能为空，请使用 `<asset>:/<bucket>/<key>` 格式".to_owned());
    }
    if let Some((b, k)) = stripped.split_once('/') {
        let bucket = b.trim();
        let key = k.trim_start_matches('/');
        if bucket.is_empty() {
            return Err(format!("S3 对象路径缺少 bucket（收到 `{raw}`）"));
        }
        if key.is_empty() {
            return Err(format!(
                "S3 对象路径缺少 key（收到 `{raw}`），请使用 `<asset>:/<bucket>/<key>` 格式"
            ));
        }
        Ok((bucket.to_owned(), key.to_owned()))
    } else if let Some(def_b) = default_bucket.map(str::trim).filter(|s| !s.is_empty()) {
        Ok((def_b.to_owned(), stripped.to_owned()))
    } else {
        Err(format!(
            "S3 对象路径缺少 key（收到 `{raw}`），请使用 `<asset>:/<bucket>/<key>` 格式或在资产中配置默认 Bucket"
        ))
    }
}

enum ResolvedRemoteCp {
    Sftp {
        asset_id: String,
        norm_path: String,
    },
    S3 {
        asset_id: String,
        bucket: String,
        key: String,
        norm_path: String,
    },
}

impl ResolvedRemoteCp {
    fn display_path(&self) -> &str {
        match self {
            Self::Sftp { norm_path, .. } | Self::S3 { norm_path, .. } => norm_path,
        }
    }
}

async fn gate_cp_endpoint(
    ops_http: &OpsCliHttp,
    asset: &str,
    direction: &str,
    path: &str,
    ai: bool,
    strict: bool,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let payload = json!({
        "asset": asset,
        "direction": direction,
        "path": path,
        "ai": ai,
        "strict": strict,
        "confirmed": false,
        "source": if ai { "ai" } else { "cli" },
    });
    let resp = ops_http.ops_cp_check(&payload).await?;
    if is_user_denied_value(&resp) {
        return Err(Box::new(CliExitError::user_denied()));
    }
    let status = resp
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("error");
    let asset_id = resp
        .get("assetId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let norm_path = resp
        .get("normalizedPath")
        .and_then(Value::as_str)
        .unwrap_or(path)
        .to_owned();

    match status {
        "allowed" => Ok((asset_id, norm_path)),
        "policy_blocked" => Err(Box::new(CliExitError::policy_blocked(
            resp.get("error").and_then(Value::as_str).unwrap_or("策略拦截"),
        ))),
        "user_denied" => Err(Box::new(CliExitError::user_denied())),
        "needs_authorization" | "needs_tty" => {
            let reason = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("文件传输需要授权");
            let auth_cmd = resp.get("authCommand").and_then(Value::as_str);
            if !is_interactive_tty() {
                if status == "needs_tty" {
                    return Err(Box::new(CliExitError::needs_tty(reason)));
                }
                return Err(Box::new(CliExitError::needs_authorization(reason, auth_cmd)));
            }
            let asset_name = resp
                .get("assetName")
                .and_then(Value::as_str)
                .unwrap_or(asset);
            let subject = format!("cp:{direction}:{norm_path}");
            let suggested = resp
                .pointer("/decision/suggestedPattern")
                .and_then(Value::as_str);
            match prompt_tty_approval(
                asset_name,
                "sftp",
                &subject,
                reason,
                suggested,
                status != "needs_tty" && suggested.is_some_and(|s| !s.is_empty()),
            ) {
                TtyApprovalChoice::Deny => Err(Box::new(CliExitError::user_denied())),
                TtyApprovalChoice::AllowOnce => Ok((asset_id, norm_path)),
                TtyApprovalChoice::AllowAlways => {
                    if let Some(pat) = suggested.filter(|s| !s.is_empty()) {
                        let _ = ops_http
                            .ops_create_policy(&json!({
                                "scopeKind": "asset",
                                "target": asset_name,
                                "type": "sftp",
                                "effect": "allow",
                                "pattern": pat,
                                "note": "approved via linkctl cp interactive TTY",
                                "createdBy": "tty",
                            }))
                            .await?;
                    }
                    Ok((asset_id, norm_path))
                }
            }
        }
        other => Err(format!("cp 策略检查返回未知状态 `{other}`").into()),
    }
}

async fn resolve_and_gate_cp_endpoint(
    ops_http: &OpsCliHttp,
    assets: &[AssetSummary],
    asset_ref: &str,
    direction: &str,
    raw_path: &str,
    ai: bool,
    strict: bool,
) -> Result<ResolvedRemoteCp, Box<dyn std::error::Error>> {
    let mut is_s3 = false;
    let mut default_bucket: Option<String> = None;

    if let Ok(summary) = resolve_asset_summary(assets, asset_ref) {
        if summary.kind == AssetKind::S3 {
            is_s3 = true;
            if let Ok(cfg) = ops_http.ops_get_asset_config(&summary.id).await {
                default_bucket = cfg
                    .pointer("/s3/bucket")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
        } else if let Ok(cfg) = ops_http.ops_get_asset_config(&summary.id).await {
            let s3_configured = cfg
                .pointer("/s3/configured")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ssh_configured = cfg
                .pointer("/ssh/configured")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let explicit_s3_scheme =
                raw_path.trim().starts_with("s3://") || raw_path.trim().starts_with("S3://");
            if s3_configured && (!ssh_configured || explicit_s3_scheme) {
                is_s3 = true;
                default_bucket = cfg
                    .pointer("/s3/bucket")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
        }
    }

    if is_s3 {
        let (bucket, key) = parse_s3_object_path(raw_path, default_bucket.as_deref())
            .map_err(std::io::Error::other)?;
        let check_path = format!("/{bucket}/{key}");
        let (asset_id, norm_path) =
            gate_cp_endpoint(ops_http, asset_ref, direction, &check_path, ai, strict).await?;
        Ok(ResolvedRemoteCp::S3 {
            asset_id,
            bucket,
            key,
            norm_path,
        })
    } else {
        let (asset_id, norm_path) =
            gate_cp_endpoint(ops_http, asset_ref, direction, raw_path, ai, strict).await?;
        Ok(ResolvedRemoteCp::Sftp {
            asset_id,
            norm_path,
        })
    }
}

async fn download_remote_cp(
    ops_http: &OpsCliHttp,
    src: &ResolvedRemoteCp,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    match src {
        ResolvedRemoteCp::Sftp {
            asset_id,
            norm_path,
        } => ops_http.ops_sftp_download(asset_id, norm_path).await,
        ResolvedRemoteCp::S3 {
            asset_id,
            bucket,
            key,
            ..
        } => ops_http.ops_s3_download(asset_id, bucket, key).await,
    }
}

async fn upload_remote_cp(
    ops_http: &OpsCliHttp,
    dst: &ResolvedRemoteCp,
    data: Vec<u8>,
) -> Result<Value, Box<dyn std::error::Error>> {
    match dst {
        ResolvedRemoteCp::Sftp {
            asset_id,
            norm_path,
        } => ops_http.ops_sftp_upload(asset_id, norm_path, data).await,
        ResolvedRemoteCp::S3 {
            asset_id,
            bucket,
            key,
            ..
        } => {
            let content_type = mime_guess::from_path(key)
                .first_or_octet_stream()
                .essence_str()
                .to_owned();
            ops_http
                .ops_s3_upload(asset_id, bucket, key, data, Some(&content_type))
                .await
        }
    }
}

pub async fn run_ops_cp_command(
    http: &HttpControlClient,
    access_key: &str,
    src: &str,
    dst: &str,
    ai: bool,
    strict: bool,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ops_http = OpsCliHttp::new(http, access_key, ai);
    match (parse_cp_endpoint(src), parse_cp_endpoint(dst)) {
        (CpEndpoint::Local(_), CpEndpoint::Local(_)) => {
            Err("至少需要一个远端端点（格式 `<asset>:/abs/path` 或 `<s3-asset>:/<bucket>/<key>`）".into())
        }
        (CpEndpoint::Remote { asset, path }, CpEndpoint::Local(local_dst)) => {
            let assets = http.list_assets(access_key).await.unwrap_or_default();
            let src_ep =
                resolve_and_gate_cp_endpoint(&ops_http, &assets, &asset, "read", &path, ai, strict)
                    .await?;
            let bytes = download_remote_cp(&ops_http, &src_ep).await?;
            let norm_path = src_ep.display_path();
            let target_path = if Path::new(&local_dst).is_dir() {
                let fname = norm_path
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("download.bin");
                Path::new(&local_dst).join(fname)
            } else {
                Path::new(&local_dst).to_path_buf()
            };
            if let Some(parent) = target_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let len = bytes.len();
            std::fs::write(&target_path, bytes)?;
            print_val(
                &json!({
                    "ok": true,
                    "direction": "download",
                    "src": format!("{asset}:{norm_path}"),
                    "dst": target_path.to_string_lossy(),
                    "bytes": len,
                }),
                pretty,
            );
            Ok(())
        }
        (CpEndpoint::Local(local_src), CpEndpoint::Remote { asset, path }) => {
            let assets = http.list_assets(access_key).await.unwrap_or_default();
            let dst_ep = resolve_and_gate_cp_endpoint(
                &ops_http, &assets, &asset, "write", &path, ai, strict,
            )
            .await?;
            let data = std::fs::read(&local_src)
                .map_err(|e| format!("读取本地文件 `{local_src}` 失败: {e}"))?;
            let len = data.len();
            let resp = upload_remote_cp(&ops_http, &dst_ep, data).await?;
            print_val(
                &json!({
                    "ok": true,
                    "direction": "upload",
                    "src": local_src,
                    "dst": format!("{asset}:{}", dst_ep.display_path()),
                    "bytes": len,
                    "server": resp,
                }),
                pretty,
            );
            Ok(())
        }
        (
            CpEndpoint::Remote {
                asset: src_asset,
                path: src_path,
            },
            CpEndpoint::Remote {
                asset: dst_asset,
                path: dst_path,
            },
        ) => {
            let assets = http.list_assets(access_key).await.unwrap_or_default();
            let src_ep = resolve_and_gate_cp_endpoint(
                &ops_http, &assets, &src_asset, "read", &src_path, ai, strict,
            )
            .await?;
            let dst_ep = resolve_and_gate_cp_endpoint(
                &ops_http, &assets, &dst_asset, "write", &dst_path, ai, strict,
            )
            .await?;
            let bytes = download_remote_cp(&ops_http, &src_ep).await?;
            let len = bytes.len();
            let resp = upload_remote_cp(&ops_http, &dst_ep, bytes).await?;
            print_val(
                &json!({
                    "ok": true,
                    "direction": "relay",
                    "src": format!("{src_asset}:{}", src_ep.display_path()),
                    "dst": format!("{dst_asset}:{}", dst_ep.display_path()),
                    "bytes": len,
                    "server": resp,
                }),
                pretty,
            );
            Ok(())
        }
    }
}

pub async fn run_policy_command(
    http: &HttpControlClient,
    access_key: &str,
    sub: PolicySubCmd,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ops_http = OpsCliHttp::new(http, access_key, false);
    match sub {
        PolicySubCmd::Show {
            asset,
            group,
            global,
            resource_kind,
        } => {
            let mut query: Vec<(&str, String)> = Vec::new();
            if let Some(a) = asset {
                query.push(("asset", a));
            }
            if let Some(g) = group {
                query.push(("group", g));
            }
            if global {
                query.push(("global", "true".to_owned()));
            }
            if let Some(rk) = resource_kind {
                query.push(("type", rk));
            }
            let resp = ops_http.ops_list_policies(&query).await?;
            print_val(&resp, pretty);
        }
        PolicySubCmd::Allow {
            target,
            group,
            global,
            resource_kind,
            note,
            patterns,
        } => {
            require_human_tty("linkctl policy allow")?;
            let (scope_kind, scope_target) = resolve_policy_scope_args(target, group, global)?;
            let mut created = Vec::new();
            for pat in patterns {
                let res = ops_http
                    .ops_create_policy(&json!({
                        "scopeKind": scope_kind,
                        "target": scope_target,
                        "type": resource_kind,
                        "effect": "allow",
                        "pattern": pat,
                        "note": note,
                        "createdBy": "tty",
                    }))
                    .await?;
                created.push(res);
            }
            print_val(&json!({ "ok": true, "rules": created }), pretty);
        }
        PolicySubCmd::Deny {
            target,
            group,
            global,
            resource_kind,
            note,
            patterns,
        } => {
            require_human_tty("linkctl policy deny")?;
            let (scope_kind, scope_target) = resolve_policy_scope_args(target, group, global)?;
            let mut created = Vec::new();
            for pat in patterns {
                let res = ops_http
                    .ops_create_policy(&json!({
                        "scopeKind": scope_kind,
                        "target": scope_target,
                        "type": resource_kind,
                        "effect": "deny",
                        "pattern": pat,
                        "note": note,
                        "createdBy": "tty",
                    }))
                    .await?;
                created.push(res);
            }
            print_val(&json!({ "ok": true, "rules": created }), pretty);
        }
        PolicySubCmd::Rm { rule_id } => {
            require_human_tty("linkctl policy rm")?;
            let resp = ops_http.ops_delete_policy(&rule_id).await?;
            print_val(&resp, pretty);
        }
    }
    Ok(())
}

fn resolve_policy_scope_args(
    target: Option<String>,
    group: Option<String>,
    global: bool,
) -> Result<(&'static str, String), Box<dyn std::error::Error>> {
    if global {
        return Ok(("global", String::new()));
    }
    if let Some(g) = group.filter(|s| !s.trim().is_empty()) {
        return Ok(("group", g));
    }
    if let Some(a) = target.filter(|s| !s.trim().is_empty()) {
        return Ok(("asset", a));
    }
    Err("请指定目标资产名/ID，或使用 `--group <group>` / `--global`".into())
}

// ── Interactive SSH Terminal (`moralink ssh <asset>`) ──────────────────────

#[cfg(unix)]
struct RawTermGuard {
    fd: libc::c_int,
    orig: libc::termios,
}

#[cfg(unix)]
impl RawTermGuard {
    fn enter() -> Option<Self> {
        let fd = libc::STDIN_FILENO;
        unsafe {
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut orig) != 0 {
                return None;
            }
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(fd, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(Self { fd, orig })
        }
    }
}

#[cfg(unix)]
impl Drop for RawTermGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
        }
    }
}

fn detect_terminal_size() -> (u32, u32) {
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            return (u32::from(ws.ws_col), u32::from(ws.ws_row));
        }
    }
    (120, 32)
}

pub async fn run_interactive_ssh_command(
    http: &HttpControlClient,
    access_key: &str,
    asset_ref: &str,
    mfa_code: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !is_interactive_tty() {
        return Err(Box::new(CliExitError::needs_tty(
            "`linkctl ssh` 用于交互式终端登录；非交互执行单条命令请使用 `linkctl exec <asset> --type ssh -- <cmd>`",
        )));
    }
    let assets = http.list_assets(access_key).await?;
    let target = resolve_asset_summary(&assets, asset_ref).map_err(std::io::Error::other)?;
    let (cols, rows) = detect_terminal_size();
    let ws_url = http.ws_ops_ssh_pty_url(&target.id, access_key, cols, rows, mfa_code);

    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| format!("连接 SSH PTY WebSocket 失败: {e}"))?;
    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // Wait for `ready` (handling `connecting` / `auth_challenge` before entering raw mode)
    while let Some(msg) = ws_rx.next().await {
        let msg = msg.map_err(|e| format!("SSH 握手中断: {e}"))?;
        if let Message::Text(txt) = msg
            && let Ok(val) = serde_json::from_str::<Value>(&txt)
        {
            match val.get("type").and_then(Value::as_str) {
                Some("connecting") => {
                    let host = val.get("host").and_then(Value::as_str).unwrap_or("");
                    let port = val.get("port").and_then(Value::as_u64).unwrap_or(22);
                    eprintln!("正在连接 {} ({host}:{port})...", target.name);
                }
                Some("auth_challenge") => {
                    let mut responses = Vec::new();
                    if let Some(prompts) = val.get("prompts").and_then(Value::as_array) {
                        for p in prompts {
                            let label = p.get("prompt").and_then(Value::as_str).unwrap_or("Code: ");
                            eprint!("{label}");
                            let _ = std::io::stderr().flush();
                            let mut ans = String::new();
                            let _ = std::io::stdin().read_line(&mut ans);
                            responses.push(ans.trim_end_matches(&['\r', '\n'][..]).to_owned());
                        }
                    }
                    let frame = json!({ "type": "auth_response", "responses": responses }).to_string();
                    ws_tx.send(Message::Text(frame.into())).await?;
                }
                Some("ready") => break,
                Some("error") => {
                    let m = val
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("SSH 连接失败");
                    return Err(m.to_owned().into());
                }
                _ => {}
            }
        }
    }

    #[cfg(unix)]
    let _raw_guard = RawTermGuard::enter();

    let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if stdin_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut exit_code: i32 = 0;
    let mut stdout = std::io::stdout();
    loop {
        tokio::select! {
            maybe_in = stdin_rx.recv() => {
                match maybe_in {
                    Some(bytes) => {
                        if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            maybe_ws = ws_rx.next() => {
                match maybe_ws {
                    Some(Ok(Message::Binary(data))) => {
                        let _ = stdout.write_all(&data);
                        let _ = stdout.flush();
                    }
                    Some(Ok(Message::Text(txt))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                            match val.get("type").and_then(Value::as_str) {
                                Some("exit") => {
                                    exit_code = val.get("exitCode").and_then(Value::as_i64).unwrap_or(0) as i32;
                                    break;
                                }
                                Some("error") => {
                                    let m = val.get("message").and_then(Value::as_str).unwrap_or("SSH 错误");
                                    eprintln!("\r\n{m}");
                                    exit_code = 1;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    #[cfg(unix)]
    drop(_raw_guard);

    if exit_code != 0 {
        return Err(Box::new(CliExitError::new(exit_code, String::new())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_s3_object_path_handles_leading_slash_plain_s3_scheme_and_default_bucket() {
        assert_eq!(
            parse_s3_object_path("/my-bucket/path/file.gz", None),
            Ok(("my-bucket".to_owned(), "path/file.gz".to_owned()))
        );
        assert_eq!(
            parse_s3_object_path("my-bucket/path/file.gz", None),
            Ok(("my-bucket".to_owned(), "path/file.gz".to_owned()))
        );
        assert_eq!(
            parse_s3_object_path("s3://my-bucket/path/file.gz", None),
            Ok(("my-bucket".to_owned(), "path/file.gz".to_owned()))
        );
        assert_eq!(
            parse_s3_object_path("/s3://my-bucket/dir/sub/file.bin", None),
            Ok(("my-bucket".to_owned(), "dir/sub/file.bin".to_owned()))
        );
        assert_eq!(
            parse_s3_object_path("///my-bucket///nested/file.gz", None),
            Ok(("my-bucket".to_owned(), "nested/file.gz".to_owned()))
        );
        assert_eq!(
            parse_s3_object_path("/file.gz", Some("default-bucket")),
            Ok(("default-bucket".to_owned(), "file.gz".to_owned()))
        );
        assert_eq!(
            parse_s3_object_path("file.gz", Some("default-bucket")),
            Ok(("default-bucket".to_owned(), "file.gz".to_owned()))
        );
    }

    #[test]
    fn parse_s3_object_path_errors_on_missing_or_empty_key() {
        assert!(parse_s3_object_path("", None).is_err());
        assert!(parse_s3_object_path("/", None).is_err());
        assert!(parse_s3_object_path("/", Some("default-bucket")).is_err());
        assert!(parse_s3_object_path("s3://", Some("default-bucket")).is_err());
        assert!(parse_s3_object_path("/my-bucket", None).is_err());
        assert!(parse_s3_object_path("my-bucket", None).is_err());
        assert!(parse_s3_object_path("s3://my-bucket", None).is_err());
        assert!(parse_s3_object_path("/my-bucket/", None).is_err());
        assert!(parse_s3_object_path("/my-bucket/", Some("default-bucket")).is_err());
        assert!(parse_s3_object_path("s3://my-bucket/", Some("default-bucket")).is_err());
    }

    #[test]
    fn parse_cp_endpoint_distinguishes_remote_s3_sftp_and_local_paths() {
        assert_eq!(
            parse_cp_endpoint("web-01:/var/log/nginx/error.log"),
            CpEndpoint::Remote {
                asset: "web-01".to_owned(),
                path: "/var/log/nginx/error.log".to_owned(),
            }
        );
        assert_eq!(
            parse_cp_endpoint("s3-backup:/my-bucket/path/file.gz"),
            CpEndpoint::Remote {
                asset: "s3-backup".to_owned(),
                path: "/my-bucket/path/file.gz".to_owned(),
            }
        );
        assert_eq!(
            parse_cp_endpoint("s3-backup:s3://my-bucket/path/file.gz"),
            CpEndpoint::Remote {
                asset: "s3-backup".to_owned(),
                path: "s3://my-bucket/path/file.gz".to_owned(),
            }
        );
        assert_eq!(
            parse_cp_endpoint("./dump.sql.gz"),
            CpEndpoint::Local("./dump.sql.gz".to_owned())
        );
        assert_eq!(
            parse_cp_endpoint(r"C:\Users\admin\dump.sql.gz"),
            CpEndpoint::Local(r"C:\Users\admin\dump.sql.gz".to_owned())
        );
    }

    #[test]
    fn user_denied_responses_map_to_exit_code_4() {
        let http_403_body = json!({
            "ok": false,
            "status": "user_denied",
            "code": "USER_DENIED",
            "deniedByUser": true,
            "error": "操作已被主控台人工拒绝"
        })
        .to_string();
        let err = parse_ops_json_body(403, &http_403_body).expect_err("must return USER_DENIED");
        let cli_err = err
            .downcast_ref::<CliExitError>()
            .expect("must be CliExitError");
        assert_eq!(cli_err.code, 4);
        assert_eq!(cli_err.message, "USER DENIED");

        // Denied via `deniedByUser: true` alone
        let err2 = parse_ops_json_body(403, r#"{"ok":false,"deniedByUser":true}"#)
            .expect_err("deniedByUser must map to USER_DENIED");
        let cli_err2 = err2
            .downcast_ref::<CliExitError>()
            .expect("must be CliExitError");
        assert_eq!(cli_err2.code, 4);
        assert_eq!(cli_err2.message, "USER DENIED");

        // Denied via `code: "USER_DENIED"` alone (even on 200)
        let err3 = parse_ops_json_body(200, r#"{"ok":false,"code":"USER_DENIED"}"#)
            .expect_err("code USER_DENIED must map to USER_DENIED");
        let cli_err3 = err3
            .downcast_ref::<CliExitError>()
            .expect("must be CliExitError");
        assert_eq!(cli_err3.code, 4);
        assert_eq!(cli_err3.message, "USER DENIED");

        // Batch response containing a `USER_DENIED` item
        let batch_resp = json!({
            "ok": false,
            "total": 2,
            "succeeded": 1,
            "blocked": 1,
            "failed": 0,
            "results": [
                { "ok": true, "status": "executed" },
                { "ok": false, "status": "user_denied", "code": "USER_DENIED", "deniedByUser": true }
            ]
        });
        let batch_err = check_batch_response_error(&batch_resp).expect("batch user_denied");
        assert_eq!(batch_err.code, 4);
        assert_eq!(batch_err.message, "USER DENIED");

        // Allowed execution response succeeds cleanly
        let ok_val = parse_ops_json_body(200, r#"{"ok":true,"status":"executed"}"#)
            .expect("executed response should succeed");
        assert_eq!(ok_val.get("ok").and_then(Value::as_bool), Some(true));
        assert!(check_batch_response_error(&json!({
            "ok": true,
            "results": [{ "ok": true, "status": "executed" }]
        }))
        .is_none());
    }

    #[test]
    fn cli_headers_and_exec_timeout_support_live_approvals() {
        let human_headers = build_ops_cli_headers(false);
        assert_eq!(
            human_headers.get("x-moralink-client").and_then(|v| v.to_str().ok()),
            Some("cli")
        );
        assert!(human_headers.get("x-moralink-ai").is_none());

        let ai_headers = build_ops_cli_headers(true);
        assert_eq!(
            ai_headers.get("x-moralink-client").and_then(|v| v.to_str().ok()),
            Some("cli")
        );
        assert_eq!(
            ai_headers.get("x-moralink-ai").and_then(|v| v.to_str().ok()),
            Some("1")
        );

        assert!(ops_exec_http_timeout_secs(30) >= 90);
        assert!(ops_exec_http_timeout_secs(120) >= 180);
        assert!(ops_exec_http_timeout_secs(5) >= 75);
    }

    #[test]
    fn parse_cli_tags_deduplicates_strips_hash_and_splits_delimiters() {
        let input = vec![
            "#prod, hk，gpu".to_owned(),
            "PROD  db".to_owned(),
            "  #edge ".to_owned(),
        ];
        assert_eq!(
            parse_cli_tags(&input),
            vec!["prod", "hk", "gpu", "db", "edge"]
        );
    }

    #[test]
    fn build_ops_config_patch_handles_ssh_mysql_redis_s3_and_ops_json() {
        // SSH with vault credential + jump host
        let ssh_args = AssetOpsPatchArgs {
            credential: Some("prod-key".into()),
            ai: true,
            ..Default::default()
        };
        let ssh_refs = OpsPatchResolvedRefs {
            credential: Some(ResolvedCredentialMeta {
                id: "cred_123".into(),
                username: Some("ubuntu".into()),
            }),
            jump_host_asset_id: Some("ast_bastion".into()),
            ..Default::default()
        };
        let ssh_patch = build_ops_config_patch("ssh", Some("10.0.1.5"), Some(22), &ssh_args, &ssh_refs)
            .expect("ssh patch ok")
            .expect("ssh patch present");
        assert_eq!(ssh_patch["ai"], json!(true));
        assert_eq!(ssh_patch["ssh"]["host"], json!("10.0.1.5"));
        assert_eq!(ssh_patch["ssh"]["port"], json!(22));
        assert_eq!(ssh_patch["ssh"]["username"], json!("ubuntu"));
        assert_eq!(ssh_patch["ssh"]["credentialId"], json!("cred_123"));
        assert_eq!(ssh_patch["ssh"]["authKind"], json!("credential"));
        assert_eq!(ssh_patch["ssh"]["jumpHostAssetId"], json!("ast_bastion"));

        // MySQL with explicit user, db, tls + --ops-json merge
        let mysql_args = AssetOpsPatchArgs {
            user: Some("app".into()),
            database: Some("orders".into()),
            tls: true,
            ops_json: Some(r#"{"mysql":{"port":3307}}"#.into()),
            ..Default::default()
        };
        let mysql_patch = build_ops_config_patch(
            "mysql",
            Some("db.internal"),
            Some(3306),
            &mysql_args,
            &OpsPatchResolvedRefs::default(),
        )
        .expect("mysql patch ok")
        .expect("mysql patch present");
        assert_eq!(mysql_patch["mysql"]["host"], json!("db.internal"));
        // Explicit --ops-json key takes precedence on collision
        assert_eq!(mysql_patch["mysql"]["port"], json!(3307));
        assert_eq!(mysql_patch["mysql"]["database"], json!("orders"));
        assert_eq!(mysql_patch["mysql"]["tls"], json!(true));

        // Redis integer db validation
        let bad_redis = AssetOpsPatchArgs {
            database: Some("not-a-number".into()),
            ..Default::default()
        };
        assert!(build_ops_config_patch(
            "redis",
            Some("127.0.0.1"),
            Some(6379),
            &bad_redis,
            &OpsPatchResolvedRefs::default(),
        )
        .is_err());

        // S3 defaults region to us-east-1 when omitted
        let s3_args = AssetOpsPatchArgs {
            endpoint: Some("http://127.0.0.1:9000".into()),
            bucket: Some("backups".into()),
            path_style: true,
            ..Default::default()
        };
        let s3_patch = build_ops_config_patch(
            "s3",
            None,
            None,
            &s3_args,
            &OpsPatchResolvedRefs::default(),
        )
        .expect("s3 patch ok")
        .expect("s3 patch present");
        assert_eq!(s3_patch["s3"]["endpoint"], json!("http://127.0.0.1:9000"));
        assert_eq!(s3_patch["s3"]["region"], json!("us-east-1"));
        assert_eq!(s3_patch["s3"]["bucket"], json!("backups"));
        assert_eq!(s3_patch["s3"]["pathStyle"], json!(true));

        assert_eq!(default_port_for_asset_kind(AssetKind::Ssh), Some(22));
        assert_eq!(default_port_for_asset_kind(AssetKind::Mysql), Some(3306));
        assert_eq!(default_port_for_asset_kind(AssetKind::Postgres), Some(5432));
        assert_eq!(default_port_for_asset_kind(AssetKind::Redis), Some(6379));
        assert_eq!(default_port_for_asset_kind(AssetKind::Elasticsearch), Some(9200));

        // ES patch builds endpoint + basic auth + tlsSkipVerify + readOnly cleanly
        let es_args = AssetOpsPatchArgs {
            user: Some("elastic".into()),
            password: Some("es-pass".into()),
            tls: true,
            tls_skip_verify: true,
            read_only: true,
            default_index: Some("logs-*".into()),
            ..Default::default()
        };
        let es_patch = build_ops_config_patch(
            "es",
            Some("10.0.0.8"),
            Some(9200),
            &es_args,
            &OpsPatchResolvedRefs::default(),
        )
        .expect("es patch ok")
        .expect("es patch present");
        assert_eq!(es_patch["elasticsearch"]["endpoint"], json!("https://10.0.0.8:9200"));
        assert_eq!(es_patch["elasticsearch"]["authType"], json!("basic"));
        assert_eq!(es_patch["elasticsearch"]["username"], json!("elastic"));
        assert_eq!(es_patch["elasticsearch"]["password"], json!("es-pass"));
        assert_eq!(es_patch["elasticsearch"]["tlsSkipVerify"], json!(true));
        assert_eq!(es_patch["elasticsearch"]["readOnly"], json!(true));
        assert_eq!(es_patch["elasticsearch"]["defaultIndex"], json!("logs-*"));
    }
}
