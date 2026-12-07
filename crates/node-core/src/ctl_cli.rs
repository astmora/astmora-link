//! Reusable Console / Controller CLI & AI Agent NDJSON REPL shared by `linkctl`
//! and the unified all-in-one desktop binary (`astmora-node` / `MoraLink.exe`).

use crate::client::{HttpControlClient, NodeCoreError};
use crate::ctl_acp::{
    AcpArgs, close_acp_with_fallback, list_acp_with_fallback, probe_acp_with_fallback,
    run_acp_command,
};
use crate::ctl_desktop::DesktopArgs;
use crate::ctl_ops::{
    AssetSubCmd, GetSubCmd, GroupSubCmd, ListSubCmd, PolicySubCmd, filter_assets_by_group,
    resolve_asset_summary, run_asset_command, run_group_command,
};
use crate::desktop_console::default_unified_state_dir;
use crate::port_forward::{
    CreatePortForwardRequest, LocalForwardsClient, PortForwardProto, parse_forward_spec,
};
use crate::runtime::ControllerSession;
use astmora_control_proto::{ActionInvokeResponse, AssetKind, AssetSummary, LoginRequest};
use astmora_identity::{
    Capability, CapabilitySet, HostFingerprint, TargetRule, load_or_create_identity,
};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

const PHONE_SUBCMDS: &[&str] = &[
    "devices",
    "status",
    "boost",
    "snapshot",
    "screen",
    "capture",
    "action",
    "steps",
    "virtual",
    "power",
    "apps",
    "app",
    "url",
    "clipboard",
    "alarm",
    "timer",
    "reminder",
    "volume",
    "brightness",
    "torch",
    "notify",
    "stream-url",
    "rpc",
    "help",
];

const DESKTOP_SUBCMDS: &[&str] = &["status", "screen", "ui", "input", "clipboard", "help"];

/// Allows natural positional `<asset>` syntax on domain shortcuts:
/// - `linkctl phone <asset> <subcmd> ...`   -> `linkctl phone -d <asset> <subcmd> ...`
/// - `linkctl desktop <asset> <subcmd> ...` -> `linkctl desktop -d <asset> <subcmd> ...`
/// while preserving `-d <asset>` and single-device auto-selection (`linkctl phone status`).
pub fn normalize_cli_args(args: Vec<String>) -> Vec<String> {
    if args.len() < 3 {
        return args;
    }
    let mut i = 1usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return args;
        }
        if matches!(a, "--state-dir" | "--server" | "--key") {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        let known_subcmds = match a {
            "phone" => PHONE_SUBCMDS,
            "desktop" => DESKTOP_SUBCMDS,
            _ => return args,
        };
        let mut j = i + 1;
        let mut already_has_device = false;
        while j < args.len() {
            let tok = args[j].as_str();
            if tok == "-d" || tok == "--device" {
                already_has_device = true;
                j += 2;
                continue;
            }
            if tok.starts_with("--device=") {
                already_has_device = true;
                j += 1;
                continue;
            }
            if tok == "--timeout-ms" {
                j += 2;
                continue;
            }
            if tok.starts_with('-') {
                j += 1;
                continue;
            }
            if !already_has_device && !known_subcmds.contains(&tok) {
                let mut out = Vec::with_capacity(args.len() + 1);
                out.extend_from_slice(&args[..j]);
                out.push("-d".to_owned());
                out.extend_from_slice(&args[j..]);
                return out;
            }
            return args;
        }
        return args;
    }
    args
}

#[derive(Debug, Clone)]
pub struct CtlOptions {
    pub state_dir: PathBuf,
    pub server: Option<String>,
    pub key: Option<String>,
    pub pretty: bool,
}

#[derive(Subcommand, Debug)]
pub enum CtlCommand {
    /// Login with personal username + password to obtain & save an access key.
    Login {
        #[arg(long)]
        server: String,
        #[arg(long)]
        user: String,
        #[arg(long)]
        password: String,
        #[arg(long, default_value = "linkctl")]
        label: String,
    },
    /// Save server URL and personal access key directly (Method 2: direct key).
    Auth {
        #[arg(long)]
        server: String,
        #[arg(long)]
        key: String,
    },
    /// Discover assets, credentials (metadata only), or audit logs.
    List {
        #[command(subcommand)]
        sub: ListSubCmd,
    },
    /// Inspect one asset's details and non-secret ops configuration.
    Get {
        #[command(subcommand)]
        sub: GetSubCmd,
    },
    /// Show exact command syntax and policy contract for an asset type or concrete asset.
    #[command(name = "help")]
    Help {
        /// Asset type (`ssh`, `mysql`, `postgres`, `sqlite`, `redis`, `docker`, `s3`, `es`, `http`, `node`, `cp`, `batch`, `policy`, `desktop`, `phone`) or asset name/ID.
        target: Option<String>,
    },
    /// Alias for `list assets` (lists all personal assets).
    Assets {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        group: Option<String>,
    },
    /// Manage external/service assets (add, update, config, test, rm).
    Asset {
        #[command(subcommand)]
        sub: AssetSubCmd,
    },
    /// Manage asset groups (list, create, update, delete, add/remove/set members).
    Group {
        #[command(subcommand)]
        sub: GroupSubCmd,
    },
    /// Open a zero-trust local port forward (`127.0.0.1:<port>`) to a service/SSH/RDP/UDP asset.
    Connect {
        /// Target asset ID, name, or alias (e.g. `home-mysql`, `cloud-redis`, `dev-server`).
        asset: String,
        #[arg(long, default_value = "127.0.0.1:0")]
        listen: SocketAddr,
        /// Transport protocol: `tcp` (PeerLink Ch2) or `udp` (zero-HoL PeerLink Ch1).
        #[arg(long, default_value = "tcp")]
        proto: String,
        /// Override destination port (required for terminal assets such as SSH :22 or RDP :3389).
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        host: Option<String>,
    },
    /// Manage persistent TCP/UDP port forwards hosted by a running local `astmora-node`.
    Forward {
        /// State directory of the running local node (reads `local_console.json`).
        #[arg(long)]
        node_state_dir: Option<PathBuf>,
        /// Explicit local node HTTP API URL (overrides `local_console.json`).
        #[arg(long)]
        local_api: Option<String>,
        /// Explicit local node bearer token (overrides `local_console.json`).
        #[arg(long)]
        local_token: Option<String>,
        #[command(subcommand)]
        sub: ForwardSubCmd,
    },
    /// Invoke any declarative Action on a target asset over encrypted `PeerLink Ch2 (rpc)` or control API.
    Invoke {
        asset: String,
        action: String,
        #[arg(long, default_value = "{}")]
        params: String,
        /// Read action params JSON from stdin instead of `--params` (avoids OS argv length limits).
        #[arg(long, default_value_t = false)]
        params_stdin: bool,
        #[arg(long)]
        virtual_display: Option<i32>,
        /// Execution timeout in milliseconds.
        #[arg(long, default_value_t = 25_000)]
        timeout_ms: u64,
        /// Transport route: `p2p` (PeerLink Ch2) or `control` (control-plane API).
        #[arg(long, default_value = "p2p")]
        via: String,
        /// Mark call as AI automation (enforces target node's `allow_ai_agent` / `virtual_only` guardrails).
        #[arg(long)]
        ai: bool,
    },
    /// Unified command execution across SSH hosts, databases, Redis, Docker, S3, Elasticsearch, HTTP APIs, and online Link nodes.
    Exec {
        asset: String,
        /// Optional type assertion (`ssh`, `mysql`, `postgres`, `sqlite`, `redis`, `docker`, `s3`, `es`, `http`, `node`) to prevent misrouted commands.
        #[arg(long = "type")]
        asset_type: Option<String>,
        /// Optional database name (for SQL assets).
        #[arg(long = "db")]
        database: Option<String>,
        /// Execution timeout in seconds (ops drivers).
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// Mark call as AI automation (enforces strict policy & target node sovereignty guardrails).
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
        /// Enforce strict write-approval policy even for human invocations.
        #[arg(long, default_value_t = false)]
        strict: bool,
        /// Proactively request human approval popup when AI judges this SSH command risky.
        #[arg(long, default_value_t = false)]
        review: bool,
        /// Concise risk explanation shown to the human reviewer (automatically implies `--review`).
        #[arg(long = "risk-reason")]
        risk_reason: Option<String>,
        #[arg(required = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Run multiple ops commands concurrently (`<type>:<asset>:<cmd>` args or JSON on stdin).
    Batch {
        /// Positional specs `<type>:<asset>:<command>` (omit to read `{"items":[...]}` JSON from stdin).
        specs: Vec<String>,
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
        #[arg(long, default_value_t = false)]
        strict: bool,
    },
    /// Copy files between local disk, SSH (SFTP), and S3 object storage assets (`<asset>:/path`) with isolated `cp:` policy checks.
    Cp {
        src: String,
        dst: String,
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
        #[arg(long, default_value_t = false)]
        strict: bool,
    },
    /// Inspect or manage scoped ops policy rules (`show` is read-only; write subcommands require human TTY).
    Policy {
        #[command(subcommand)]
        sub: PolicySubCmd,
    },
    /// Open an interactive SSH PTY terminal on an SSH asset (human TTY shortcut).
    Ssh {
        asset: String,
        /// Optional one-time MFA/TOTP code (prefer `ASTMORA_MFA_CODE` env var).
        #[arg(long, env = "ASTMORA_MFA_CODE")]
        mfa_code: Option<String>,
    },
    /// Desktop GUI control (`status`, `screen`, `ui`, `input`, `clipboard`) for Linux & Windows nodes.
    Desktop(DesktopArgs),
    /// Android phone automation (virtual displays, floating PiP, gesture actions, OCR screen, system controls).
    Phone(crate::ctl_phone::PhoneArgs),
    /// Remote ACP discovery, probing, session lifecycle, and NDJSON turn streaming.
    Acp(AcpArgs),
    /// Install, inspect, or remove the embedded MoraLink AI Agent Skills (`moralink-device` + `moralink-ops`).
    Skill {
        #[command(subcommand)]
        sub: SkillSubCmd,
    },
    /// Check for updates or self-update this MoraLink binary from the Astmora Release Center.
    Update {
        /// Only check if a newer version is available without downloading or installing.
        #[arg(long, default_value_t = false)]
        check: bool,
        /// Re-download and reinstall even if already on the latest version.
        #[arg(long, default_value_t = false)]
        force: bool,
        /// Override Release Center base URL (e.g. https://releases.example.com).
        #[arg(long)]
        releases_url: Option<String>,
    },
    /// NDJSON interactive REPL for AI Agents & Skills (one JSON request per line on stdin).
    Repl {
        /// Transport route: `p2p` (PeerLink Ch2) or `control` (concurrent HTTP control-plane session).
        #[arg(long, default_value = "p2p")]
        via: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum SkillSubCmd {
    /// Install or update embedded `moralink-device` + `moralink-ops` Skills into detected local AI Agents.
    Install {
        /// Specific agent target IDs (e.g. antigravity, claude-code, codex, grok, agents, opencode, cursor, trae).
        #[arg(long)]
        agent: Vec<String>,
        /// Install into a custom skills root directory.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Install into all known agent directories even if not yet detected.
        #[arg(long, default_value_t = false)]
        all: bool,
        /// Install only one skill pack (`device` | `ops`); omit to install both.
        #[arg(long)]
        only: Option<String>,
    },
    /// Show detected local AI Agents and whether `moralink-device` / `moralink-ops` Skills are installed & up to date.
    #[command(alias = "list")]
    Status,
    /// Uninstall MoraLink Skills from installed or specified AI Agents.
    Uninstall {
        #[arg(long)]
        agent: Vec<String>,
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Uninstall only one skill pack (`device` | `ops`); omit to remove both.
        #[arg(long)]
        only: Option<String>,
    },
    /// Print the embedded Skill markdown contents to stdout (`device` | `ops`, defaults to both).
    Show {
        #[arg(long)]
        only: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ForwardSubCmd {
    /// List all managed local port forwards with live path/RTT/traffic stats.
    List,
    /// Add a managed TCP or UDP port forward on the running local node.
    Add {
        /// Optional shorthand spec: `[tcp|udp:][bind_ip:]local_port:asset[:remote_port]`.
        spec: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        asset: Option<String>,
        #[arg(long)]
        dst_node_id: Option<String>,
        #[arg(long, default_value = "tcp")]
        proto: String,
        #[arg(long)]
        listen: Option<String>,
        #[arg(long)]
        local_port: Option<u16>,
        #[arg(long, default_value_t = false)]
        expose_lan: bool,
        #[arg(long)]
        remote_host: Option<String>,
        #[arg(long)]
        remote_port: Option<u16>,
        /// Persist mapping to `forwards.json` so the local node restores it on restart.
        #[arg(long, default_value_t = false)]
        persist: bool,
    },
    /// Pause or resume an existing port forward rule.
    Toggle {
        id: String,
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
    },
    /// Stop and delete a port forward rule.
    Rm {
        id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CtlProfile {
    pub server_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_urls: Vec<String>,
    pub access_key: String,
}

#[derive(Debug, Deserialize)]
struct DesktopConfigCredentials {
    #[serde(default)]
    server_url: Option<String>,
    #[serde(default)]
    server_urls: Vec<String>,
    #[serde(default)]
    access_key: Option<String>,
}

pub async fn run_ctl_command(
    opts: CtlOptions,
    cmd: CtlCommand,
) -> Result<(), Box<dyn std::error::Error>> {
    // Human-vs-machine output contract (issue #83): interactive terminals get pretty JSON
    // by default; piped/non-tty stdout (scripts, AI Agents, NDJSON tooling) stays compact.
    let out_mode = crate::ctl_output::CtlOutputMode::resolve(opts.pretty);
    let cli = cli_display_name();
    let opts = CtlOptions { pretty: out_mode.pretty, ..opts };
    if let CtlCommand::Skill { sub } = cmd {
        match sub {
            SkillSubCmd::Install {
                agent,
                dir,
                all,
                only,
            } => {
                let ids = if agent.is_empty() {
                    None
                } else {
                    Some(agent.as_slice())
                };
                let results = crate::skill_installer::install_moralink_skills_filtered(
                    ids,
                    dir.as_deref(),
                    all,
                    only.as_deref(),
                );
                let ok = results.iter().all(|r| r.ok);
                // Human TTY guidance (issue #87): print immediately-executable next-step
                // verification commands after a successful install. Machine (piped) callers
                // still get the same hints embedded as a `next_steps` JSON field, so
                // scripts/AI agents keep parsing a single compact JSON line.
                if !out_mode.is_machine() {
                    if ok {
                        eprintln!("Skill 安装完成。下一步立即验证：");
                        eprintln!("  1) {cli} skill status");
                        eprintln!("  2) {cli} list assets");
                        eprintln!(
                            "  3) {cli} exec <asset> --type ssh --ai -- \"uptime && df -h\""
                        );
                    } else {
                        eprintln!("Skill 安装存在失败项，可运行 {cli} skill status 查看各智能体安装状态。");
                    }
                }
                print_json(
                    &json!({
                        "ok": ok,
                        "skills": crate::skill_installer::active_skill_slugs(only.as_deref()),
                        "version": crate::skill_installer::MORALINK_SKILL_VERSION,
                        "results": results,
                        "next_steps": [
                            format!("{cli} skill status"),
                            format!("{cli} list assets"),
                            format!("{cli} exec <asset> --type ssh --ai -- \"uptime && df -h\""),
                        ],
                    }),
                    opts.pretty,
                );
            }
            SkillSubCmd::Status => {
                let mut snap = crate::skill_installer::build_skill_status_snapshot();
                snap.preview_md.clear();
                for p in &mut snap.skills {
                    p.preview_md.clear();
                }
                print_json(&snap, opts.pretty);
            }
            SkillSubCmd::Uninstall { agent, dir, only } => {
                let ids = if agent.is_empty() {
                    None
                } else {
                    Some(agent.as_slice())
                };
                let results = crate::skill_installer::uninstall_moralink_skills_filtered(
                    ids,
                    dir.as_deref(),
                    only.as_deref(),
                );
                let ok = results.iter().all(|r| r.ok);
                print_json(&json!({ "ok": ok, "results": results }), opts.pretty);
            }
            SkillSubCmd::Show { only } => {
                print!("{}", crate::skill_installer::render_skills_markdown(only.as_deref()));
            }
        }
        return Ok(());
    }

    if let CtlCommand::Update {
        check,
        force,
        releases_url,
    } = cmd
    {
        let _ = std::fs::create_dir_all(&opts.state_dir);
        let updater = crate::updater::SelfUpdater::new(opts.state_dir.clone());
        let snap = if check {
            updater
                .check_now_ephemeral(releases_url.as_deref(), false)
                .await
                .map_err(std::io::Error::other)?
        } else {
            updater
                .check_now(releases_url.as_deref(), false)
                .await
                .map_err(std::io::Error::other)?
        };
        let has_update = snap.latest.as_ref().is_some_and(|m| m.has_update);
        if check || (!has_update && !force) {
            print_json(&snap, opts.pretty);
            return Ok(());
        }
        let installed = updater
            .run_apply_pipeline(force)
            .await
            .map_err(std::io::Error::other)?;
        print_json(
            &json!({
                "ok": true,
                "updated": true,
                "previous_version_code": astmora_control_proto::app_version_code(),
                "previous_version_name": astmora_control_proto::app_version_name(),
                "version_code": installed.version_code,
                "version_name": installed.version_name,
                "platform": installed.platform,
                "sha256": installed.sha256,
                "status": updater.snapshot(),
            }),
            opts.pretty,
        );
        return Ok(());
    }

    std::fs::create_dir_all(&opts.state_dir)?;
    let profile_path = opts.state_dir.join("profile.json");
    // Dedicated controller identity key so one-shot `moralink` CLI commands sharing the unified
    // node state dir (`~/.local/share/astmora-link/node`) never authenticate as the resident
    // `astmora-node` daemon's `node_id` and evict it from the control plane on disconnect.
    let id_path = opts.state_dir.join("ctl-identity.key");

    match cmd {
        CtlCommand::Login {
            server,
            user,
            password,
            label,
        } => {
            let http = HttpControlClient::new(&server);
            let resp = http
                .login(&LoginRequest {
                    username: user,
                    password,
                    label,
                })
                .await?;
            save_profile(
                &profile_path,
                &CtlProfile {
                    server_url: server.clone(),
                    server_urls: Vec::new(),
                    access_key: resp.access_key.clone(),
                },
            )?;
            let _ = crate::skill_installer::write_global_ctl_profile(&server, &resp.access_key);
            sync_desktop_credentials(&opts.state_dir, &server, &resp.access_key, Some(&resp.username));
            print_json(
                &json!({
                    "ok": true,
                    "account_id": resp.account_id,
                    "username": resp.username,
                    "key_id": resp.key_id,
                    "domain_id": resp.domain_id,
                }),
                opts.pretty,
            );
            return Ok(());
        }
        CtlCommand::Auth { server, key } => {
            let http = HttpControlClient::new(&server);
            let assets = http.list_assets(&key).await?;
            save_profile(
                &profile_path,
                &CtlProfile {
                    server_url: server.clone(),
                    server_urls: Vec::new(),
                    access_key: key.clone(),
                },
            )?;
            let _ = crate::skill_installer::write_global_ctl_profile(&server, &key);
            sync_desktop_credentials(&opts.state_dir, &server, &key, None);
            print_json(
                &json!({ "ok": true, "visible_assets": assets.len() }),
                opts.pretty,
            );
            return Ok(());
        }
        CtlCommand::Forward {
            node_state_dir,
            local_api,
            local_token,
            sub,
        } => {
            let client = match (local_api, local_token) {
                (Some(url), Some(tok)) => LocalForwardsClient::new(url, tok),
                _ => resolve_local_forwards_client(node_state_dir.as_deref(), &opts.state_dir)
                    .map_err(std::io::Error::other)?,
            };
            match sub {
                ForwardSubCmd::List => {
                    let forwards = client.list().await.map_err(std::io::Error::other)?;
                    print_json(&json!({ "ok": true, "forwards": forwards }), opts.pretty);
                }
                ForwardSubCmd::Add {
                    spec,
                    name,
                    asset,
                    dst_node_id,
                    proto,
                    listen,
                    local_port,
                    expose_lan,
                    remote_host,
                    remote_port,
                    persist,
                } => {
                    let req = if let Some(raw_spec) = spec {
                        let parsed =
                            parse_forward_spec(&raw_spec).map_err(std::io::Error::other)?;
                        CreatePortForwardRequest {
                            name,
                            asset_id: Some(parsed.asset_query),
                            dst_node_id,
                            proto: Some(match parsed.proto {
                                PortForwardProto::Tcp => "tcp".into(),
                                PortForwardProto::Udp => "udp".into(),
                            }),
                            listen_addr: Some(parsed.listen_addr),
                            local_port: None,
                            expose_lan: None,
                            remote_host,
                            remote_port: remote_port.or(parsed.remote_port),
                            persist: Some(persist),
                        }
                    } else {
                        CreatePortForwardRequest {
                            name,
                            asset_id: asset,
                            dst_node_id,
                            proto: Some(proto),
                            listen_addr: listen,
                            local_port,
                            expose_lan: Some(expose_lan),
                            remote_host,
                            remote_port,
                            persist: Some(persist),
                        }
                    };
                    let fwd = client.create(&req).await.map_err(std::io::Error::other)?;
                    print_json(&json!({ "ok": true, "forward": fwd }), opts.pretty);
                }
                ForwardSubCmd::Toggle {
                    id,
                    enable,
                    disable,
                } => {
                    let state = if enable {
                        Some(true)
                    } else if disable {
                        Some(false)
                    } else {
                        None
                    };
                    let fwd = client
                        .toggle(&id, state)
                        .await
                        .map_err(std::io::Error::other)?;
                    print_json(&json!({ "ok": true, "forward": fwd }), opts.pretty);
                }
                ForwardSubCmd::Rm { id } => {
                    client.remove(&id).await.map_err(std::io::Error::other)?;
                    print_json(&json!({ "ok": true, "id": id }), opts.pretty);
                }
            }
            return Ok(());
        }
        _ => {}
    }

    let (server_url, access_key) = resolve_credentials(&opts, &profile_path).await?;
    let http = HttpControlClient::new(&server_url);

    match cmd {
        CtlCommand::List { sub } => {
            crate::ctl_ops::run_list_command(&http, &access_key, sub, opts.pretty).await?;
        }
        CtlCommand::Get { sub } => {
            crate::ctl_ops::run_get_command(&http, &access_key, sub, opts.pretty).await?;
        }
        CtlCommand::Help { target } => {
            let t = target.unwrap_or_else(|| "ssh".to_owned());
            crate::ctl_ops::run_help_command(&http, &access_key, &t, opts.pretty).await?;
        }
        CtlCommand::Assets { kind, tag, group } => {
            let mut assets = http.list_assets(&access_key).await?;
            if let Some(k) = kind.as_deref().and_then(AssetKind::parse) {
                assets.retain(|a| a.kind == k);
            }
            if let Some(t) = tag.as_deref() {
                assets.retain(|a| a.tags.iter().any(|x| x.eq_ignore_ascii_case(t)));
            }
            if let Some(g) = group.as_deref() {
                filter_assets_by_group(&http, &access_key, &mut assets, g).await;
            }
            print_json(&assets, opts.pretty);
        }
        CtlCommand::Group { sub } => {
            run_group_command(&http, &access_key, sub, opts.pretty).await?;
        }
        CtlCommand::Asset { sub } => {
            let ops_http = resolve_local_ops_http(&opts, &http, &id_path).await;
            run_asset_command(&ops_http.client, &access_key, sub, opts.pretty).await?;
        }
        CtlCommand::Connect {
            asset,
            listen,
            proto,
            port,
            host,
        } => {
            let pf_proto = PortForwardProto::parse(&proto).map_err(std::io::Error::other)?;
            let keys = load_ctl_keys(&id_path)?;
            let session = ControllerSession::connect(&server_url, access_key, keys).await?;
            let target_asset = resolve_asset(&session, &asset).await?;
            let dst_port = port
                .or(target_asset.target_port)
                .ok_or("target asset has no default port; pass --port")?;
            let dst_host = host
                .or_else(|| target_asset.target_host.clone())
                .unwrap_or_else(|| "127.0.0.1".to_string());

            let target_rule = TargetRule::new(
                if target_asset.is_primary_node && dst_host == "127.0.0.1" {
                    None
                } else {
                    Some(dst_host.clone())
                },
                pf_proto.to_identity(),
                dst_port,
                dst_port,
            )?;
            let link = session
                .connect_asset(
                    &target_asset.id,
                    CapabilitySet::from_iter([
                        Capability::PortForward,
                        Capability::Ssh,
                        Capability::Rdp,
                    ]),
                    vec![target_rule],
                    false,
                )
                .await?;
            match pf_proto {
                PortForwardProto::Tcp => {
                    let fwd = ControllerSession::start_local_port_forward(
                        link.clone(),
                        listen,
                        dst_host.clone(),
                        dst_port,
                    )
                    .await?;
                    print_json(
                        &json!({
                            "ok": true,
                            "proto": "tcp",
                            "asset_id": target_asset.id,
                            "asset_name": target_asset.name,
                            "listen_addr": fwd.local_addr(),
                            "target": format!("{dst_host}:{dst_port}"),
                            "path": link.path_snapshot(),
                        }),
                        opts.pretty,
                    );
                    tokio::signal::ctrl_c().await?;
                    fwd.stop();
                    link.close().await;
                }
                PortForwardProto::Udp => {
                    let fwd = ControllerSession::start_local_udp_port_forward(
                        link.clone(),
                        listen,
                        dst_host.clone(),
                        dst_port,
                    )
                    .await?;
                    print_json(
                        &json!({
                            "ok": true,
                            "proto": "udp",
                            "asset_id": target_asset.id,
                            "asset_name": target_asset.name,
                            "listen_addr": fwd.local_addr(),
                            "target": format!("{dst_host}:{dst_port}"),
                            "path": link.path_snapshot(),
                        }),
                        opts.pretty,
                    );
                    tokio::signal::ctrl_c().await?;
                    fwd.stop().await;
                    link.close().await;
                }
            }
        }
        CtlCommand::Invoke {
            asset,
            action,
            params,
            params_stdin,
            virtual_display,
            timeout_ms,
            via,
            ai,
        } => {
            let params_val: Value = if params_stdin {
                let mut raw = String::new();
                tokio::io::stdin().read_to_string(&mut raw).await?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(trimmed)?
                }
            } else {
                serde_json::from_str(&params)?
            };
            if via.eq_ignore_ascii_case("control") {
                let resp = invoke_via_control_with_fallback(
                    &http,
                    &access_key,
                    &asset,
                    &action,
                    params_val,
                    virtual_display,
                    timeout_ms,
                    ai,
                )
                .await?;
                print_json(&resp, opts.pretty);
            } else if via.eq_ignore_ascii_case("p2p") {
                let keys = load_ctl_keys(&id_path)?;
                let session = ControllerSession::connect(&server_url, access_key, keys).await?;
                let target_asset = resolve_asset(&session, &asset).await?;
                let link = session
                    .connect_asset(
                        &target_asset.id,
                        CapabilitySet::from_iter([
                            Capability::Observe,
                            Capability::Control,
                            Capability::Exec,
                        ]),
                        vec![],
                        ai,
                    )
                    .await?;
                let resp = ControllerSession::invoke_action(
                    &link,
                    &target_asset.id,
                    &action,
                    params_val,
                    virtual_display,
                )
                .await?;
                print_json(&resp, opts.pretty);
                link.close().await;
            } else {
                return Err(format!(
                    "unknown invoke transport `{via}` (expected `p2p` or `control`)"
                )
                .into());
            }
        }
        CtlCommand::Exec {
            asset,
            asset_type,
            database,
            timeout,
            ai,
            strict,
            review,
            risk_reason,
            command,
        } => {
            let route_to_ops = match asset_type
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("node") => false,
                Some(other) if !other.is_empty() => true,
                _ => {
                    // Auto-route: service/ops/custom assets or assets without an online Link node go to ops;
                    // online Link terminal nodes default to PeerLink `sys.exec`.
                    let assets = http.list_assets(&access_key).await?;
                    match crate::ctl_ops::resolve_asset_summary(&assets, &asset) {
                        Ok(found) => {
                            matches!(
                                found.kind,
                                AssetKind::Mysql
                                    | AssetKind::Postgres
                                    | AssetKind::Sqlite
                                    | AssetKind::Redis
                                    | AssetKind::Docker
                                    | AssetKind::S3
                                    | AssetKind::Elasticsearch
                                    | AssetKind::Ssh
                                    | AssetKind::Http
                                    | AssetKind::Custom
                            ) || !found.is_primary_node
                                || !found.online
                        }
                        Err(_) => true,
                    }
                }
            };

            if route_to_ops {
                let ops_http = resolve_local_ops_http(&opts, &http, &id_path).await;
                let joined = command.join(" ");
                crate::ctl_ops::run_ops_exec_command(
                    &ops_http.client,
                    &access_key,
                    &asset,
                    asset_type.as_deref(),
                    database.as_deref(),
                    &joined,
                    timeout,
                    ai,
                    strict,
                    review,
                    risk_reason.as_deref(),
                    opts.pretty,
                )
                .await?;
            } else {
                let keys = load_ctl_keys(&id_path)?;
                let session = ControllerSession::connect(&server_url, access_key, keys).await?;
                let target_asset = resolve_asset(&session, &asset).await?;
                let (program, args) = command
                    .split_first()
                    .ok_or("command cannot be empty")?;
                let link = session
                    .connect_asset(
                        &target_asset.id,
                        CapabilitySet::from_iter([Capability::Exec]),
                        vec![],
                        ai,
                    )
                    .await?;
                let resp = ControllerSession::invoke_action(
                    &link,
                    &target_asset.id,
                    "sys.exec",
                    json!({ "program": program, "args": args }),
                    None,
                )
                .await?;
                print_json(&resp, opts.pretty);
                link.close().await;
            }
        }
        CtlCommand::Batch { specs, ai, strict } => {
            let ops_http = resolve_local_ops_http(&opts, &http, &id_path).await;
            crate::ctl_ops::run_ops_batch_command(
                &ops_http.client,
                &access_key,
                specs,
                ai,
                strict,
                opts.pretty,
            )
            .await?;
        }
        CtlCommand::Cp {
            src,
            dst,
            ai,
            strict,
        } => {
            let ops_http = resolve_local_ops_http(&opts, &http, &id_path).await;
            crate::ctl_ops::run_ops_cp_command(
                &ops_http.client,
                &access_key,
                &src,
                &dst,
                ai,
                strict,
                opts.pretty,
            )
            .await?;
        }
        CtlCommand::Policy { sub } => {
            crate::ctl_ops::run_policy_command(&http, &access_key, sub, opts.pretty).await?;
        }
        CtlCommand::Ssh { asset, mfa_code } => {
            let ops_http = resolve_local_ops_http(&opts, &http, &id_path).await;
            crate::ctl_ops::run_interactive_ssh_command(
                &ops_http.client,
                &access_key,
                &asset,
                mfa_code.as_deref(),
            )
            .await?;
        }
        CtlCommand::Desktop(desktop_args) => {
            crate::ctl_desktop::run_desktop_command(&http, &access_key, desktop_args, out_mode)
                .await?;
        }
        CtlCommand::Phone(phone_args) => {
            crate::ctl_phone::run_phone_command(&http, &access_key, phone_args, out_mode).await?;
        }
        CtlCommand::Acp(acp_args) => {
            run_acp_command(&http, &access_key, acp_args, out_mode).await?;
        }
        CtlCommand::Repl { via } => {
            if via.eq_ignore_ascii_case("control") {
                run_control_ndjson_repl(
                    http,
                    access_key,
                    tokio::io::stdin(),
                    tokio::io::stdout(),
                )
                .await?;
            } else if via.eq_ignore_ascii_case("p2p") {
                let keys = load_ctl_keys(&id_path)?;
                let session = ControllerSession::connect(&server_url, access_key, keys).await?;
                run_ndjson_repl(&session).await?;
            } else {
                return Err(
                    format!("unknown repl transport `{via}` (expected `p2p` or `control`)").into(),
                );
            }
        }
        CtlCommand::Login { .. }
        | CtlCommand::Auth { .. }
        | CtlCommand::Forward { .. }
        | CtlCommand::Skill { .. }
        | CtlCommand::Update { .. } => {
            unreachable!()
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn invoke_via_control_with_fallback(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    action: &str,
    params: Value,
    virtual_display: Option<i32>,
    timeout_ms: u64,
    ai: bool,
) -> Result<ActionInvokeResponse, Box<dyn std::error::Error>> {
    match http
        .invoke_asset(
            access_key,
            asset,
            action,
            params.clone(),
            virtual_display,
            timeout_ms,
            ai,
        )
        .await
    {
        Ok(resp) => Ok(resp),
        Err(NodeCoreError::ServerHttp { status: 404, .. }) => {
            let assets = http.list_assets(access_key).await?;
            let found = resolve_asset_summary(&assets, asset).map_err(std::io::Error::other)?;
            if found.id == asset.trim() {
                return Err(Box::new(std::io::Error::other(format!(
                    "asset '{asset}' not found (404)"
                ))));
            }
            Ok(http
                .invoke_asset(
                    access_key,
                    &found.id,
                    action,
                    params,
                    virtual_display,
                    timeout_ms,
                    ai,
                )
                .await?)
        }
        Err(err) => Err(Box::new(err)),
    }
}

#[derive(Deserialize)]
struct ControlReplCommand {
    #[serde(default)]
    id: Value,
    op: String,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    virtual_display: Option<i32>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    ai: Option<bool>,
    #[serde(default)]
    refresh: Option<bool>,
    #[serde(default)]
    acp_agent: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    window_id: Option<String>,
}

pub async fn run_control_ndjson_repl<R, W>(
    http: HttpControlClient,
    access_key: String,
    stdin: R,
    mut stdout: W,
) -> Result<(), Box<dyn std::error::Error>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let http = Arc::new(http);
    let access_key = Arc::new(access_key);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(mut line) = out_rx.recv().await {
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdout.flush().await.is_err() {
                break;
            }
        }
    });

    let mut lines = BufReader::new(stdin).lines();
    let mut tasks = JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        while tasks.try_join_next().is_some() {}
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: ControlReplCommand = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let _ = out_tx.send(json!({"ok": false, "error": format!("bad JSON: {e}")}).to_string());
                continue;
            }
        };

        let http = Arc::clone(&http);
        let access_key = Arc::clone(&access_key);
        let out_tx = out_tx.clone();
        tasks.spawn(async move {
            let reply = match req.op.as_str() {
                "ping" => json!({"id": req.id, "ok": true, "result": {"pong": true}}),
                "assets" => match http.list_assets_json(&access_key).await {
                    Ok(val) => json!({"id": req.id, "ok": true, "result": val}),
                    Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                },
                "invoke" => {
                    let asset_key = req.asset.as_deref().unwrap_or("");
                    let action_name = req.action.as_deref().unwrap_or("");
                    let timeout_ms = req.timeout_ms.unwrap_or(25_000).clamp(1_000, 120_000);
                    let params = if req.params.is_null() {
                        json!({})
                    } else {
                        req.params
                    };
                    let ai = req.ai.unwrap_or(false);
                    match invoke_via_control_with_fallback(
                        &http,
                        &access_key,
                        asset_key,
                        action_name,
                        params,
                        req.virtual_display,
                        timeout_ms,
                        ai,
                    )
                    .await
                    {
                        Ok(resp) => json!({
                            "id": req.id,
                            "ok": resp.ok,
                            "result": resp.result,
                            "error": resp.error,
                        }),
                        Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                    }
                }
                "acp_list" => {
                    let asset_key = req.asset.as_deref().unwrap_or("");
                    let refresh = req.refresh.unwrap_or(false);
                    let ai = req.ai.unwrap_or(true);
                    match list_acp_with_fallback(&http, &access_key, asset_key, refresh, ai).await {
                        Ok(val) => json!({"id": req.id, "ok": true, "result": val}),
                        Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                    }
                }
                "acp_probe" => {
                    let asset_key = req.asset.as_deref().unwrap_or("");
                    let acp_agent = req.acp_agent.as_deref().unwrap_or("");
                    let refresh = req.refresh.unwrap_or(true);
                    let ai = req.ai.unwrap_or(true);
                    match probe_acp_with_fallback(
                        &http,
                        &access_key,
                        asset_key,
                        acp_agent,
                        refresh,
                        ai,
                    )
                    .await
                    {
                        Ok(val) => json!({"id": req.id, "ok": true, "result": val}),
                        Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                    }
                }
                "acp_close" => {
                    let asset_key = req.asset.as_deref().unwrap_or("");
                    let agent_id = req.agent_id.as_deref().unwrap_or("");
                    let window_id = req.window_id.as_deref().unwrap_or("");
                    match close_acp_with_fallback(&http, &access_key, asset_key, agent_id, window_id)
                        .await
                    {
                        Ok(val) => json!({"id": req.id, "ok": true, "result": val}),
                        Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                    }
                }
                other => json!({"id": req.id, "ok": false, "error": format!("unknown op '{other}'")}),
            };
            let _ = out_tx.send(reply.to_string());
        });
    }

    while tasks.join_next().await.is_some() {}
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

#[derive(Deserialize)]
struct ReplCommand {
    #[serde(default)]
    id: Value,
    op: String,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    virtual_display: Option<i32>,
    #[serde(default)]
    ai: bool,
}

async fn run_ndjson_repl(session: &ControllerSession) -> Result<(), Box<dyn std::error::Error>> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: ReplCommand = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                println!(
                    "{}",
                    json!({"ok": false, "error": format!("bad JSON: {e}")})
                );
                continue;
            }
        };
        let reply = match req.op.as_str() {
            "assets" => match session.list_assets().await {
                Ok(list) => json!({"id": req.id, "ok": true, "result": list}),
                Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
            },
            "invoke" => {
                let asset_key = req.asset.as_deref().unwrap_or("");
                let action_name = req.action.as_deref().unwrap_or("");
                match resolve_asset(session, asset_key).await {
                    Ok(asset) => match session
                        .connect_asset(
                            &asset.id,
                            CapabilitySet::from_iter([
                                Capability::Observe,
                                Capability::Control,
                                Capability::Exec,
                            ]),
                            vec![],
                            req.ai,
                        )
                        .await
                    {
                        Ok(link) => {
                            let r = ControllerSession::invoke_action(
                                &link,
                                &asset.id,
                                action_name,
                                req.params,
                                req.virtual_display,
                            )
                            .await;
                            link.close().await;
                            match r {
                                Ok(resp) => json!({"id": req.id, "ok": resp.ok, "result": resp}),
                                Err(e) => {
                                    json!({"id": req.id, "ok": false, "error": e.to_string()})
                                }
                            }
                        }
                        Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                    },
                    Err(e) => json!({"id": req.id, "ok": false, "error": e.to_string()}),
                }
            }
            other => json!({"id": req.id, "ok": false, "error": format!("unknown op '{other}'")}),
        };
        println!("{reply}");
    }
    Ok(())
}

fn load_ctl_keys(
    path: &Path,
) -> Result<Arc<astmora_identity::NodeKeypair>, Box<dyn std::error::Error>> {
    let fp = HostFingerprint::detect_current();
    let loaded = load_or_create_identity(path, fp.as_ref())?;
    Ok(Arc::new(loaded.keypair))
}

pub fn save_profile(path: &Path, profile: &CtlProfile) -> Result<(), std::io::Error> {
    let bytes = serde_json::to_vec_pretty(profile).unwrap();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(&bytes)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

fn sync_desktop_credentials(
    state_dir: &Path,
    server_url: &str,
    access_key: &str,
    username: Option<&str>,
) {
    let desktop_path = state_dir.join("desktop.json");
    let mut obj = std::fs::read(&desktop_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Map<String, Value>>(&b).ok())
        .unwrap_or_default();
    obj.insert("server_url".into(), Value::String(server_url.to_string()));
    obj.insert("access_key".into(), Value::String(access_key.to_string()));
    if let Some(u) = username {
        obj.insert("username".into(), Value::String(u.to_string()));
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&Value::Object(obj)) {
        let _ = std::fs::write(desktop_path, bytes);
    }
}

fn load_credentials_from_dir(dir: &Path) -> Option<(Vec<String>, String)> {
    if let Ok(bytes) = std::fs::read(dir.join("profile.json"))
        && let Ok(p) = serde_json::from_slice::<CtlProfile>(&bytes)
        && !p.server_url.trim().is_empty()
        && !p.access_key.trim().is_empty()
    {
        return Some((
            crate::client::dedup_server_urls(&p.server_url, &p.server_urls),
            p.access_key,
        ));
    }
    if let Ok(bytes) = std::fs::read(dir.join("desktop.json"))
        && let Ok(d) = serde_json::from_slice::<DesktopConfigCredentials>(&bytes)
        && let (Some(s), Some(k)) = (d.server_url, d.access_key)
        && !s.trim().is_empty()
        && !k.trim().is_empty()
    {
        return Some((
            crate::client::dedup_server_urls(&s, &d.server_urls),
            k,
        ));
    }
    None
}

async fn resolve_credentials(
    opts: &CtlOptions,
    profile_path: &Path,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let mut fallback_dirs = vec![default_unified_state_dir()];
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let h = PathBuf::from(home);
        fallback_dirs.push(h.join(".local/share/astmora-link"));
        fallback_dirs.push(h.join(".local/share/astmora-link/node"));
        fallback_dirs.push(h.join(".config/astmora-link"));
        fallback_dirs.push(h.join(".moralink"));
    }
    let saved = profile_path
        .parent()
        .and_then(load_credentials_from_dir)
        .or_else(|| {
            fallback_dirs
                .iter()
                .find_map(|dir| load_credentials_from_dir(dir))
        });
    let candidates: Vec<String> = if let Some(ref explicit) = opts.server {
        crate::client::dedup_server_urls(explicit, &[])
    } else if let Some((ref urls, _)) = saved {
        urls.clone()
    } else {
        return Err(
            "missing server URL; run `login` or `auth` (or sign in via the Desktop Console UI)"
                .into(),
        );
    };
    let server = if candidates.len() > 1 {
        let probe = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(2))
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        if let Some((active, _)) =
            crate::client::resolve_active_server_url(&probe, &candidates).await
        {
            active
        } else {
            candidates[0].clone()
        }
    } else {
        candidates[0].clone()
    };
    let key = opts
        .key
        .clone()
        .or_else(|| saved.map(|(_, k)| k))
        .ok_or("missing access key; run `login` or `auth` (or sign in via the Desktop Console UI)")?;
    Ok((server, key))
}

struct ResolvedOpsHttp {
    client: HttpControlClient,
    #[cfg(feature = "local-ops")]
    _ephemeral: Option<crate::local_ops::EphemeralLocalOpsServer>,
}

/// Resolves the local data-plane Ops HTTP target for `exec`, `batch`, `cp`, `ssh`, and `asset test`:
/// 1. When `--server` is unset, prefers a running local `moralink-node` daemon that advertises
///    `local_ops: true` on `/api/local/ping`.
/// 2. Otherwise spawns an in-process ephemeral `local-ops` server (`dialOrigin = "local-cli"`)
///    so standalone `linkctl` still dials targets directly from this machine's network.
async fn resolve_local_ops_http(
    opts: &CtlOptions,
    fallback: &HttpControlClient,
    id_path: &Path,
) -> ResolvedOpsHttp {
    if opts.server.is_none() {
        #[allow(unused_mut)]
        let mut candidates = vec![
            opts.state_dir.clone(),
            PathBuf::from(".astmora-node"),
            default_unified_state_dir(),
        ];
        #[cfg(not(windows))]
        if let Ok(home) = std::env::var("HOME") {
            let linux_node = PathBuf::from(home).join(".local/share/astmora-link/node");
            if !candidates.contains(&linux_node) {
                candidates.push(linux_node);
            }
        }
        if let Ok(probe) = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_millis(250))
            .build()
        {
            for dir in candidates {
                let path = dir.join("local_console.json");
                let Ok(handle) = crate::port_forward::LocalConsoleHandle::read_from(&path) else {
                    continue;
                };
                let base = handle.url.trim().trim_end_matches('/').to_owned();
                if base.is_empty() {
                    continue;
                }
                if let Ok(resp) = probe.get(format!("{base}/api/local/ping")).send().await
                    && resp.status().is_success()
                    && resp
                        .json::<Value>()
                        .await
                        .ok()
                        .and_then(|v| v.get("local_ops").and_then(Value::as_bool))
                        == Some(true)
                {
                    return ResolvedOpsHttp {
                        client: HttpControlClient::new(&base),
                        #[cfg(feature = "local-ops")]
                        _ephemeral: None,
                    };
                }
            }
        }
    }

    #[cfg(feature = "local-ops")]
    {
        let keys = load_ctl_keys(id_path)
            .unwrap_or_else(|_| Arc::new(astmora_identity::NodeKeypair::generate()));
        let self_machine_node_id =
            astmora_identity::peek_identity_node_id(&opts.state_dir.join("identity.key"))
                .or_else(|| {
                    astmora_identity::peek_identity_node_id(
                        &default_unified_state_dir().join("identity.key"),
                    )
                });
        match crate::local_ops::spawn_ephemeral_cli_local_ops(
            fallback.base_url().to_owned(),
            keys,
            self_machine_node_id,
        )
        .await
        {
            Ok(srv) => {
                return ResolvedOpsHttp {
                    client: HttpControlClient::new(&srv.base_url),
                    _ephemeral: Some(srv),
                };
            }
            Err(e) => {
                eprintln!(
                    "Warning: failed to bind local loopback ops server ({e}); falling back to remote server {}",
                    fallback.base_url()
                );
            }
        }
    }

    #[cfg(not(feature = "local-ops"))]
    let _ = id_path;

    ResolvedOpsHttp {
        client: fallback.clone(),
        #[cfg(feature = "local-ops")]
        _ephemeral: None,
    }
}

fn resolve_local_forwards_client(
    explicit_node_dir: Option<&Path>,
    ctl_state_dir: &Path,
) -> Result<LocalForwardsClient, String> {
    if let Some(dir) = explicit_node_dir {
        return LocalForwardsClient::from_state_dir(dir);
    }
    let candidates = [
        ctl_state_dir.to_path_buf(),
        PathBuf::from(".astmora-node"),
        default_unified_state_dir(),
    ];
    for dir in &candidates {
        if dir.join("local_console.json").is_file() {
            return LocalForwardsClient::from_state_dir(dir);
        }
    }
    LocalForwardsClient::from_state_dir(&candidates[0])
}

async fn resolve_asset(
    session: &ControllerSession,
    query: &str,
) -> Result<AssetSummary, Box<dyn std::error::Error>> {
    let q = query.trim().to_ascii_lowercase();
    let assets = session.list_assets().await?;
    assets
        .into_iter()
        .find(|a| {
            a.id.eq_ignore_ascii_case(&q)
                || a.name.to_ascii_lowercase() == q
                || (!a.alias.is_empty() && a.alias.to_ascii_lowercase() == q)
        })
        .ok_or_else(|| format!("asset '{query}' not found").into())
}

fn print_json<T: Serialize>(value: &T, pretty: bool) {
    use std::io::Write;
    let out = if pretty {
        serde_json::to_string_pretty(value).unwrap_or_default()
    } else {
        serde_json::to_string(value).unwrap_or_default()
    };
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{out}");
}

/// Best-effort CLI invocation name for human guidance messages (`linkctl` when invoked via
/// the standalone CLI, `moralink-node ctl` / `astmora-node ctl` style when embedded in the
/// node binary, falling back to `linkctl` when argv0 is unavailable).
fn cli_display_name() -> String {
    std::env::args_os()
        .next()
        .map(|a| {
            std::path::Path::new(&a)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| a.to_string_lossy().to_string())
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "linkctl".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn normalize_cli_args_supports_positional_and_flag_device_styles() {
        assert_eq!(
            normalize_cli_args(v(&["moralink", "phone", "oppo", "screen", "--ai"])),
            v(&["moralink", "phone", "-d", "oppo", "screen", "--ai"])
        );
        assert_eq!(
            normalize_cli_args(v(&["moralink", "phone", "-d", "oppo", "screen"])),
            v(&["moralink", "phone", "-d", "oppo", "screen"])
        );
        assert_eq!(
            normalize_cli_args(v(&["moralink", "phone", "status", "--ai"])),
            v(&["moralink", "phone", "status", "--ai"])
        );
        assert_eq!(
            normalize_cli_args(v(&["moralink", "desktop", "win-pc", "ui", "snapshot", "--ai"])),
            v(&["moralink", "desktop", "-d", "win-pc", "ui", "snapshot", "--ai"])
        );
        assert_eq!(
            normalize_cli_args(v(&["moralink", "desktop", "status", "--ai"])),
            v(&["moralink", "desktop", "status", "--ai"])
        );
    }

    #[tokio::test]
    async fn control_ndjson_repl_handles_concurrent_ops_and_error_propagation() {
        use axum::{
            Json, Router,
            extract::{Path as AxumPath, State},
            http::{HeaderMap, StatusCode},
            routing::{get, post},
        };
        use std::collections::HashMap;

        #[derive(Clone, Default)]
        struct MockState;

        async fn assets_h(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
            if auth != "Bearer k1" {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(Json(json!([{
                "id": "asset-pc-1",
                "kind": "desktop",
                "name": "Office",
                "alias": "office",
                "is_primary_node": true,
                "online": true,
                "target_proto": "tcp",
                "acp_agents": [{ "id": "codex", "available": true }]
            }])))
        }

        async fn invoke_h(
            State(_): State<MockState>,
            AxumPath(asset_id): AxumPath<String>,
            Json(body): Json<Value>,
        ) -> Result<Json<Value>, StatusCode> {
            if asset_id != "asset-pc-1" {
                return Err(StatusCode::NOT_FOUND);
            }
            let action = body["action"].as_str().unwrap_or("");
            if action == "slow.echo" {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                return Ok(Json(json!({
                    "request_id": "r1",
                    "ok": true,
                    "result": { "echo": body["params"]["msg"] },
                    "duration_ms": 80
                })));
            }
            if action == "fs.fail" {
                return Ok(Json(json!({
                    "request_id": "r2",
                    "ok": false,
                    "error": "file_not_found",
                    "duration_ms": 1
                })));
            }
            Ok(Json(json!({
                "request_id": "r3",
                "ok": true,
                "result": { "ok": true, "ai": body["ai"] },
                "duration_ms": 1
            })))
        }

        async fn acp_agents_h() -> Json<Value> {
            Json(json!({ "ok": true, "online": true, "agents": [{ "id": "codex" }] }))
        }
        async fn acp_probe_h(Json(body): Json<Value>) -> Json<Value> {
            Json(json!({ "ok": true, "agent": { "id": body["acp_agent"], "probed": true }, "agents": [] }))
        }
        async fn acp_close_h() -> Json<Value> {
            Json(json!({ "ok": true, "delivered": true }))
        }

        let app = Router::new()
            .route("/api/v1/assets", get(assets_h))
            .route("/api/v1/assets/{id}/invoke", post(invoke_h))
            .route("/api/v1/assets/{id}/acp/agents", get(acp_agents_h))
            .route("/api/v1/assets/{id}/acp/probe", post(acp_probe_h))
            .route("/api/v1/assets/{id}/acp/close", post(acp_close_h))
            .with_state(MockState);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = HttpControlClient::new(format!("http://{addr}"));
        let reqs = [
            json!({"id": "1", "op": "invoke", "asset": "asset-pc-1", "action": "slow.echo", "params": {"msg": "hi"}}),
            json!({"id": "2", "op": "ping"}),
            json!({"id": "3", "op": "assets"}),
            json!({"id": "4", "op": "invoke", "asset": "asset-pc-1", "action": "fs.fail", "params": {}, "ai": true}),
            json!({"id": "5", "op": "acp_list", "asset": "asset-pc-1"}),
            json!({"id": "6", "op": "acp_probe", "asset": "asset-pc-1", "acp_agent": "codex"}),
            json!({"id": "7", "op": "acp_close", "asset": "asset-pc-1", "agent_id": "hub", "window_id": "main"}),
        ];
        let mut input = String::new();
        for r in &reqs {
            input.push_str(&r.to_string());
            input.push('\n');
        }

        let (tx_out, rx_out) = tokio::io::duplex(16 * 1024);
        let handle = tokio::spawn(async move {
            run_control_ndjson_repl(http, "k1".into(), std::io::Cursor::new(input), tx_out)
                .await
                .unwrap();
        });

        let mut reader = BufReader::new(rx_out).lines();
        let mut order = Vec::new();
        let mut replies: HashMap<String, Value> = HashMap::new();
        while let Some(line) = reader.next_line().await.unwrap() {
            let val: Value = serde_json::from_str(&line).unwrap();
            let id = val["id"].as_str().unwrap().to_owned();
            order.push(id.clone());
            replies.insert(id, val);
        }
        handle.await.unwrap();

        assert_eq!(replies.len(), 7);
        // Ping (id "2") should complete before the 80ms slow.echo (id "1") proving concurrency.
        let pos_ping = order.iter().position(|x| x == "2").unwrap();
        let pos_slow = order.iter().position(|x| x == "1").unwrap();
        assert!(pos_ping < pos_slow, "expected concurrent ping before slow.echo: {order:?}");

        assert_eq!(replies["2"]["ok"], true);
        assert_eq!(replies["2"]["result"]["pong"], true);
        assert_eq!(replies["1"]["ok"], true);
        assert_eq!(replies["1"]["result"]["echo"], "hi");
        assert_eq!(replies["3"]["ok"], true);
        assert_eq!(replies["3"]["result"][0]["id"], "asset-pc-1");
        assert_eq!(replies["4"]["ok"], false);
        assert_eq!(replies["4"]["error"], "file_not_found");
        assert_eq!(replies["5"]["ok"], true);
        assert_eq!(replies["5"]["result"]["agents"][0]["id"], "codex");
        assert_eq!(replies["6"]["ok"], true);
        assert_eq!(replies["6"]["result"]["agent"]["probed"], true);
        assert_eq!(replies["7"]["ok"], true);
        assert_eq!(replies["7"]["result"]["delivered"], true);

        srv.abort();
    }
}
