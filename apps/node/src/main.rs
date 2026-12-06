#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
//! `astmora-node` / `MoraLink`: Unified All-in-One Desktop App (`ctl` + `node` + 60fps streaming
//! host + native `winit`/`wgpu` GPU viewer + Windows System Tray + full CLI Controller).
//!
//! - Double-click (no arguments) or `app`: starts persistent local console (`127.0.0.1:16889`),
//!   Windows System Tray icon, standalone desktop UI window, and background Node/60fps host
//!   supervisor — identical to Android's unified `full` all-in-one experience!
//! - Full Node CLI: `join`, `run`, `viewer`, `status`, `autostart`.
//! - Full Controller (`ctl`) CLI built into the exact same binary: `login`, `auth`, `assets`,
//!   `asset`, `connect`, `forward`, `invoke`, `exec`, `repl` (plus `ctl <subcmd>` alias).

mod approval_native;
mod win_desktop;

use astmora_control_proto::{
    AssetKind, DEFAULT_LOCAL_API_BIND, DEFAULT_PROXY_PORT_END, DEFAULT_PROXY_PORT_START,
    JoinNodeRequest, Platform,
};
use astmora_identity::{
    Capability, CapabilitySet, HostFingerprint, IdentityLoadStatus, InboundMode,
    LocalSovereigntyPolicy, load_or_create_identity,
};
use astmora_node_core::ctl_cli::{
    CtlCommand, CtlOptions, normalize_cli_args, run_ctl_command,
};
use astmora_node_core::ctl_ops::CliExitError;
use astmora_node_core::local_console::{DEFAULT_LOCAL_API_PORT, DEFAULT_STREAM_UDP_PORT};
use astmora_node_core::system_dns::remove_rules;
use astmora_node_core::{
    ActionRegistry, AutostartHook, CliForwardSpec, ExitMode, ExitNetworkUpdate, HttpControlClient,
    LocalConsoleHandle, NodeConfig, NodeRuntime, NodeTunDialer, PersistedNodeState, SupervisorCmd,
    UnifiedDesktopState, bind_high_throughput_std_udp, build_unified_desktop_router,
    default_unified_state_dir, parse_forward_spec,
};
use astmora_tun::{ExitBypassPolicy, TunDevice, TunRouter, TunRouterConfig};
use clap::{Parser, Subcommand};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "astmora-node",
    about = "MoraLink Unified All-in-One Client (Desktop Console + Node/Connector + Remote Control + Controller CLI)",
    disable_help_subcommand = true
)]
struct Cli {
    /// Directory storing `identity.key`, `node.json`, `desktop.json`, and `profile.json`.
    /// Defaults to `%LOCALAPPDATA%\\MoraLink` (Windows) or `~/.local/share/astmora-link/node` (Linux).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    /// Server HTTP URL (for Controller CLI subcommands; env: ASTMORA_SERVER).
    #[arg(long, env = "ASTMORA_SERVER", global = true)]
    server: Option<String>,

    /// Personal access key (for Controller CLI subcommands; env: ASTMORA_KEY).
    #[arg(long, env = "ASTMORA_KEY", global = true)]
    key: Option<String>,

    /// Pretty-print JSON output for CLI subcommands.
    #[arg(long, global = true)]
    pretty: bool,

    /// Do not redirect this host's DNS into the built-in split resolver while an exit is active.
    #[arg(long, global = true)]
    no_system_dns: bool,

    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Launch unified all-in-one Desktop App (Local Console + System Tray + Background Node + Remote Desktop Host).
    /// This is also the default when launched with no arguments (e.g. double-clicking on Windows).
    App {
        #[arg(long, default_value = "0.0.0.0:0")]
        udp_bind: SocketAddr,
        #[arg(long, default_value = DEFAULT_LOCAL_API_BIND)]
        local_api: SocketAddr,
        /// Mount an OS L3 TUN virtual network interface (`100.64.0.0/10` mesh; requires admin/root).
        #[arg(long, default_value_t = false)]
        tun: bool,
        #[arg(long, default_value = "moralink0")]
        tun_name: String,
        #[arg(long, default_value_t = 1380)]
        tun_mtu: u16,
        /// Optional TUN-less local proxy (SOCKS5 + HTTP CONNECT, e.g. `127.0.0.1:10808`).
        #[arg(long, alias = "proxy")]
        socks5: Option<SocketAddr>,
        /// UDP port for the built-in real-time remote desktop host.
        #[arg(long, default_value_t = DEFAULT_STREAM_UDP_PORT)]
        stream_port: u16,
        /// Disable the built-in real-time remote desktop host.
        #[arg(long, default_value_t = false)]
        no_stream: bool,
        /// Start silently in background / tray without opening the desktop window immediately.
        #[arg(long, default_value_t = false)]
        no_open: bool,
        /// Disable the Windows System Tray icon (useful in automated tests / CI).
        #[arg(long, default_value_t = false)]
        no_tray: bool,
        /// Local TCP/UDP port forwards (repeatable), e.g. `-L 13306:home-mysql:3306`.
        #[arg(short = 'L', long = "forward")]
        forwards: Vec<String>,
        /// Advertise this node as an internet exit node for authorized peers.
        #[arg(long, default_value_t = false)]
        advertise_exit: bool,
        /// Advertise local LAN IPv4 subnets as an SD-WAN Subnet Router (repeatable, e.g. `192.168.31.0/24`).
        #[arg(long = "advertise-route")]
        advertise_routes: Vec<String>,
        /// Disable automatically accepting remote advertised LAN subnets from peers.
        #[arg(long, default_value_t = false)]
        no_accept_routes: bool,
        /// Preferred exit node (node ID, name, or virtual IP).
        #[arg(long)]
        exit_node: Option<String>,
        /// Exit routing mode: off | proxy | tun | both.
        #[arg(long)]
        exit_mode: Option<String>,
        /// Disable mainland China IP bypass (`geoip:cn`) when exit routing is active.
        #[arg(long, default_value_t = false)]
        no_bypass_china: bool,
        /// Custom direct-bypass IPv4 CIDR or domain rules (repeatable).
        #[arg(long = "exclude-route")]
        exclude_routes: Vec<String>,
    },
    /// Onboard this device into your personal Server using a `join` access key.
    Join {
        #[arg(long)]
        server: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        kind: Option<String>,
    },
    /// Run the headless background Node/Agent/Connector daemon + built-in real-time remote desktop host.
    Run {
        #[arg(long, default_value = "0.0.0.0:0")]
        udp_bind: SocketAddr,
        #[arg(long, default_value = DEFAULT_LOCAL_API_BIND)]
        local_api: SocketAddr,
        /// Inbound sovereignty mode: controller-only | confirm | unattended
        #[arg(long, default_value = "unattended")]
        inbound: String,
        /// Allow AI/CLI automated actions on this node.
        #[arg(long, default_value_t = true)]
        allow_ai: bool,
        /// Mount an OS L3 TUN virtual network interface (`100.64.0.0/10` mesh).
        #[arg(long, default_value_t = false)]
        tun: bool,
        /// Interface name for the TUN adapter (Linux/Windows).
        #[arg(long, default_value = "moralink0")]
        tun_name: String,
        /// MTU for the TUN adapter.
        #[arg(long, default_value_t = 1380)]
        tun_mtu: u16,
        /// TUN-less pure-userspace local proxy (SOCKS5 + HTTP CONNECT on one port, e.g. 127.0.0.1:10808).
        #[arg(long, alias = "proxy")]
        socks5: Option<SocketAddr>,
        /// UDP port for the built-in real-time remote desktop host.
        #[arg(long, default_value_t = DEFAULT_STREAM_UDP_PORT)]
        stream_port: u16,
        /// Disable the built-in real-time remote desktop host (headless server mode).
        #[arg(long, default_value_t = false)]
        no_stream: bool,
        /// Local TCP/UDP port forwards (repeatable), e.g. `-L 13306:home-mysql:3306` or `-L udp:15182:home-pc:51820`.
        #[arg(short = 'L', long = "forward")]
        forwards: Vec<String>,
        /// Advertise this node as an internet exit node for authorized peers.
        #[arg(long, default_value_t = false)]
        advertise_exit: bool,
        /// Advertise local LAN IPv4 subnets as an SD-WAN Subnet Router (repeatable, e.g. `192.168.31.0/24`).
        #[arg(long = "advertise-route")]
        advertise_routes: Vec<String>,
        /// Disable automatically accepting remote advertised LAN subnets from peers.
        #[arg(long, default_value_t = false)]
        no_accept_routes: bool,
        /// Preferred exit node (node ID, name, or virtual IP).
        #[arg(long)]
        exit_node: Option<String>,
        /// Exit routing mode: off | proxy | tun | both.
        #[arg(long)]
        exit_mode: Option<String>,
        /// Disable mainland China IP bypass (`geoip:cn`) when exit routing is active.
        #[arg(long, default_value_t = false)]
        no_bypass_china: bool,
        /// Custom direct-bypass IPv4 CIDR or domain rules (repeatable).
        #[arg(long = "exclude-route")]
        exclude_routes: Vec<String>,
    },
    /// Open MoraLink's built-in native GPU remote desktop viewer window.
    Viewer {
        /// Remote node streaming address (e.g. `100.64.0.4:16890`).
        host_addr: String,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        #[arg(long, default_value_t = 16_000_000)]
        bitrate: u32,
        #[arg(long, default_value_t = 8)]
        parity: u8,
        #[arg(long)]
        display: Option<String>,
        #[arg(long, default_value_t = false)]
        auto_resolution: bool,
        #[arg(long, default_value = "off")]
        virtual_display_mode: String,
        #[arg(long)]
        virtual_displays: Option<u8>,
        #[arg(long, default_value = "viewer")]
        audio_mode: String,
        #[arg(long)]
        window_title: Option<String>,
        #[arg(long, default_value_t = false)]
        fullscreen: bool,
        #[arg(long, default_value_t = false)]
        gpu_decode: bool,
        #[arg(long, default_value_t = false)]
        sw: bool,
        #[arg(long, default_value_t = false)]
        headless: bool,
        #[arg(long, default_value_t = 0)]
        duration_sec: u64,
        #[arg(long)]
        json: Option<String>,
        #[arg(long, default_value_t = 60)]
        warmup_frames: usize,
    },
    /// Show live status of the running local unified MoraLink client.
    Status {
        /// Print the personal access key in full. It is masked by default so it does not end up
        /// in terminals, CI logs, or agent transcripts.
        #[arg(long)]
        show_access_key: bool,
    },
    /// Remove the host DNS redirect of a node that could not clean up after itself.
    DnsCleanup,
    /// Probe screen capture & hardware video encoding capabilities on this host.
    StreamDoctor,
    /// Query or live-update Exit Node, SD-WAN subnet routing, & split-routing settings on the running local MoraLink client.
    Exit {
        /// Enable or disable advertising this node as an exit node (`true`/`false`).
        #[arg(long)]
        advertise: Option<bool>,
        /// Set local LAN IPv4 subnets advertised by this node (comma-separated or repeatable; `none` to clear).
        #[arg(long = "advertise-route")]
        advertise_routes: Option<Vec<String>>,
        /// Toggle accepting remote advertised LAN subnets (`true`/`false`).
        #[arg(long)]
        accept_routes: Option<bool>,
        /// Set exit mode: off | proxy | tun | both.
        #[arg(long)]
        mode: Option<String>,
        /// Select target exit node by node ID, name, or virtual IP (`none` to clear).
        #[arg(long)]
        node: Option<String>,
        /// Toggle automatic failover when the selected exit node drops (`true`/`false`).
        #[arg(long)]
        auto_select: Option<bool>,
        /// Toggle LAN bypass (`true`/`false`).
        #[arg(long)]
        bypass_lan: Option<bool>,
        /// Toggle China IP (`geoip:cn`) bypass (`true`/`false`).
        #[arg(long)]
        bypass_china: Option<bool>,
    },
    /// Query or toggle OS login autostart (Windows Registry Run / macOS LaunchAgent / Linux XDG autostart).
    Autostart {
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
    },
    /// Alias namespace for all Controller CLI subcommands (`ctl login`, `ctl assets`, `ctl exec`, ...).
    Ctl {
        #[command(subcommand)]
        sub: CtlCommand,
    },
    /// Direct top-level Controller CLI subcommands (`login`, `auth`, `assets`, `asset`, `connect`, `forward`, `invoke`, `exec`, `repl`).
    #[command(flatten)]
    Controller(CtlCommand),
}

fn default_app_command() -> Command {
    Command::App {
        udp_bind: "0.0.0.0:0".parse().unwrap(),
        local_api: SocketAddr::from(([127, 0, 0, 1], DEFAULT_LOCAL_API_PORT)),
        tun: false,
        tun_name: "moralink0".into(),
        tun_mtu: 1380,
        socks5: None,
        stream_port: DEFAULT_STREAM_UDP_PORT,
        no_stream: false,
        no_open: false,
        no_tray: false,
        forwards: Vec::new(),
        advertise_exit: false,
        advertise_routes: Vec::new(),
        no_accept_routes: false,
        exit_node: None,
        exit_mode: None,
        no_bypass_china: false,
        exclude_routes: Vec::new(),
    }
}

fn resolve_state_dir(explicit: Option<PathBuf>, cmd: &Command) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    // Preserve 100% backwards compatibility with existing scripts/tests using `./.astmora-node`.
    if matches!(cmd, Command::Run { .. } | Command::Join { .. }) {
        let legacy = PathBuf::from(".astmora-node");
        if legacy.join("node.json").is_file() || legacy.join("identity.key").is_file() {
            return legacy;
        }
    }
    default_unified_state_dir()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let raw_args: Vec<String> = std::env::args().collect();
    let wants_console = match raw_args.get(1).map(String::as_str) {
        None => false,
        Some(
            "app"
            | "viewer"
            | "--internal-display-watchdog"
            | "--install-vdd-driver"
            | "--uninstall-vdd-driver",
        ) => false,
        Some(_) => true,
    };
    win_desktop::init_console_for_launch(wants_console);

    astmora_node_core::remote::init_platform_desktop();
    #[cfg(feature = "host-stream")]
    if let Some(res) = stream_host::maybe_run_display_watchdog_from_env() {
        return res.map_err(|e| e.to_string().into());
    }
    #[cfg(feature = "host-stream")]
    if let Some(res) = stream_host::maybe_run_vdd_driver_action_from_env() {
        return res.map_err(|e| e.to_string().into());
    }
    #[cfg(feature = "host-stream")]
    if let Some(res) = stream_host::maybe_run_session0_broker() {
        match res {
            Ok(()) => return Ok(()),
            Err(err) => {
                eprintln!("[session-broker] falling back to direct run: {err:#}");
            }
        }
    }

    let cli = Cli::parse_from(normalize_cli_args(raw_args));
    let cmd = cli.cmd.unwrap_or_else(default_app_command);
    let state_dir = resolve_state_dir(cli.state_dir, &cmd);

    // Native viewer MUST run its `winit` event loop directly on the OS main thread.
    if let Command::Viewer {
        host_addr,
        fps,
        bitrate,
        parity,
        display,
        auto_resolution,
        virtual_display_mode,
        virtual_displays,
        audio_mode,
        window_title,
        fullscreen,
        gpu_decode,
        sw,
        headless,
        duration_sec,
        json,
        warmup_frames,
    } = cmd
    {
        return run_builtin_viewer(
            &host_addr,
            fps,
            bitrate,
            parity,
            display,
            auto_resolution,
            &virtual_display_mode,
            virtual_displays,
            &audio_mode,
            window_title,
            fullscreen,
            gpu_decode,
            sw,
            headless,
            duration_sec,
            json,
            warmup_frames,
        );
    }

    let default_log = if matches!(
        cmd,
        Command::Ctl { .. }
            | Command::Controller(_)
            | Command::Status { .. }
            | Command::DnsCleanup
            | Command::StreamDoctor
            | Command::Exit { .. }
            | Command::Autostart { .. }
    ) {
        "warn"
    } else {
        "info"
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_log.into()),
        )
        .init();

    let is_desktop_app = matches!(cmd, Command::App { .. });
    if is_desktop_app {
        win_desktop::ensure_cli_dir_on_user_path();
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    if let Err(err) = rt.block_on(run_async_command(
        state_dir,
        cli.server,
        cli.key,
        cli.pretty,
        !cli.no_system_dns,
        cmd,
    )) {
        if let Some(cli_err) = err.downcast_ref::<CliExitError>() {
            if !cli_err.message.is_empty() {
                eprintln!("{}", cli_err.message);
            }
            std::process::exit(cli_err.code);
        }
        if is_desktop_app && win_desktop::is_orphan_console_hidden() {
            win_desktop::show_fatal_error_dialog(
                "MoraLink 启动失败",
                &format!(
                    "MoraLink 桌面客户端启动失败：\n\n{err}\n\n请检查本地控制台端口是否被其他程序占用，或尝试在终端中运行以查看详细日志。"
                ),
            );
        }
        return Err(err);
    }
    // Bound Tokio runtime teardown so lingering blocking tasks (e.g. tray/stream/TUN cleanup)
    // can never delay process exit during Windows/Unix in-app self-update restarts.
    rt.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_builtin_viewer(
    host_addr: &str,
    fps: u32,
    bitrate: u32,
    parity: u8,
    display: Option<String>,
    auto_resolution: bool,
    virtual_display_mode: &str,
    virtual_displays: Option<u8>,
    audio_mode: &str,
    window_title: Option<String>,
    fullscreen: bool,
    gpu_decode: bool,
    sw: bool,
    headless: bool,
    duration_sec: u64,
    json: Option<String>,
    warmup_frames: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(console_exe) = astmora_node_core::find_native_viewer_executable(false) else {
        return Err(
            "native GPU viewer lives in `moralink-console` (install `moralink-console` and run `moralink-console viewer ...`)".into(),
        );
    };
    let mut cmd = std::process::Command::new(console_exe);
    cmd.arg("viewer")
        .arg(host_addr)
        .arg("--fps")
        .arg(fps.to_string())
        .arg("--bitrate")
        .arg(bitrate.to_string())
        .arg("--parity")
        .arg(parity.to_string())
        .arg("--virtual-display-mode")
        .arg(virtual_display_mode)
        .arg("--audio-mode")
        .arg(audio_mode)
        .arg("--duration-sec")
        .arg(duration_sec.to_string())
        .arg("--warmup-frames")
        .arg(warmup_frames.to_string());
    if let Some(d) = display {
        cmd.arg("--display").arg(d);
    }
    if auto_resolution {
        cmd.arg("--auto-resolution");
    }
    if let Some(vc) = virtual_displays {
        cmd.arg("--virtual-displays").arg(vc.to_string());
    }
    if let Some(t) = window_title {
        cmd.arg("--window-title").arg(t);
    }
    if fullscreen {
        cmd.arg("--fullscreen");
    }
    if gpu_decode {
        cmd.arg("--gpu-decode");
    }
    if sw {
        cmd.arg("--sw");
    }
    if headless {
        cmd.arg("--headless");
    }
    if let Some(j) = json {
        cmd.arg("--json").arg(j);
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("moralink-console viewer exited with {status}").into())
    }
}

async fn run_async_command(
    state_dir: PathBuf,
    server: Option<String>,
    key: Option<String>,
    pretty: bool,
    system_dns: bool,
    cmd: Command,
) -> Result<(), Box<dyn std::error::Error>> {
    // Handle pure CLI controller / utility commands first (don't even need node.json!).
    match cmd {
        Command::Ctl { sub } | Command::Controller(sub) => {
            return run_ctl_command(
                CtlOptions {
                    state_dir,
                    server,
                    key,
                    pretty,
                },
                sub,
            )
            .await;
        }
        Command::DnsCleanup => {
            remove_rules();
            println!("{}", serde_json::json!({ "ok": true, "removed": "host DNS redirect" }));
            return Ok(());
        }
        Command::StreamDoctor => {
            #[cfg(feature = "host-stream")]
            {
                stream_host::doctor().map_err(|e| std::io::Error::other(format!("{e:#}")))?;
                return Ok(());
            }
            #[cfg(not(feature = "host-stream"))]
            {
                return Err(std::io::Error::other(
                    "此二进制编译时未启用 host-stream 特性",
                )
                .into());
            }
        }
        Command::Autostart { enable, disable } => {
            let enabled = if enable {
                win_desktop::set_autostart(true).map_err(std::io::Error::other)?
            } else if disable {
                win_desktop::set_autostart(false).map_err(std::io::Error::other)?
            } else {
                win_desktop::query_autostart().map_err(std::io::Error::other)?
            };
            let val = serde_json::json!({ "ok": true, "autostart_enabled": enabled });
            println!(
                "{}",
                if pretty {
                    serde_json::to_string_pretty(&val)?
                } else {
                    serde_json::to_string(&val)?
                }
            );
            return Ok(());
        }
        Command::Status { show_access_key } => {
            return run_status_command(&state_dir, pretty, show_access_key).await;
        }
        Command::Exit {
            advertise,
            advertise_routes,
            accept_routes,
            mode,
            node,
            auto_select,
            bypass_lan,
            bypass_china,
        } => {
            return run_exit_command(
                &state_dir,
                pretty,
                advertise,
                advertise_routes,
                accept_routes,
                mode,
                node,
                auto_select,
                bypass_lan,
                bypass_china,
            )
            .await;
        }
        _ => {}
    }

    std::fs::create_dir_all(&state_dir)?;
    let id_path = state_dir.join("identity.key");
    let state_path = state_dir.join("node.json");

    let host_fp = HostFingerprint::detect_current();
    let loaded = load_or_create_identity(&id_path, host_fp.as_ref())?;
    if let IdentityLoadStatus::RotatedDueToClone { previous_node_id } = loaded.status {
        info!(%previous_node_id, new_node_id = %loaded.keypair.node_id(), "detected VM clone and rotated node identity");
    }
    let keys = Arc::new(loaded.keypair);

    match cmd {
        Command::App {
            udp_bind,
            local_api,
            tun,
            tun_name,
            tun_mtu,
            socks5,
            stream_port,
            no_stream,
            no_open,
            no_tray,
            forwards,
            advertise_exit,
            advertise_routes,
            no_accept_routes,
            exit_node,
            exit_mode,
            no_bypass_china,
            exclude_routes,
        } => {
            let cli_exit = CliExitArgs {
                advertise_exit,
                advertise_routes,
                no_accept_routes,
                exit_node,
                exit_mode,
                no_bypass_china,
                exclude_routes,
            };
            run_unified_desktop_app(
                state_dir,
                keys,
                udp_bind,
                local_api,
                tun,
                tun_name,
                tun_mtu,
                socks5,
                stream_port,
                no_stream,
                no_open,
                no_tray,
                forwards,
                system_dns,
                cli_exit,
            )
            .await
        }
        Command::Join {
            server,
            key,
            name,
            kind,
        } => {
            let platform = current_platform();
            let default_kind = match platform {
                Platform::Windows | Platform::Macos => AssetKind::Desktop,
                Platform::Android | Platform::Harmonyos => AssetKind::Phone,
                _ => AssetKind::Server,
            };
            let asset_kind = kind
                .as_deref()
                .and_then(AssetKind::parse)
                .unwrap_or(default_kind);
            let actions = ActionRegistry::with_defaults(keys.node_id(), name.clone()).specs();
            let http = HttpControlClient::new(&server);
            let resp = http
                .join_node(&JoinNodeRequest {
                    join_key: key,
                    ed25519_pub: keys.ed25519_public(),
                    x25519_pub: keys.x25519_public(),
                    name: name.clone(),
                    platform,
                    asset_kind,
                    actions,
                })
                .await?;
            let saved = PersistedNodeState {
                server_url: server,
                server_urls: Vec::new(),
                node_name: name,
                domain_id: resp.domain_id.clone(),
                virtual_ip: resp.virtual_ip.clone(),
                overlay_cidr: resp.overlay_cidr.clone(),
                primary_asset_id: resp.primary_asset_id.clone(),
            };
            std::fs::write(&state_path, serde_json::to_vec_pretty(&saved)?)?;
            println!("Joined Astmora Link personal network:");
            println!("  node_id:          {}", resp.node_id);
            println!("  node_code:        {}", resp.node_code.formatted());
            println!("  primary_asset_id: {}", resp.primary_asset_id);
            println!("  virtual_ip:       {}", resp.virtual_ip);
            Ok(())
        }
        Command::Run {
            udp_bind,
            local_api,
            inbound,
            allow_ai,
            tun,
            tun_name,
            tun_mtu,
            socks5,
            stream_port,
            no_stream,
            forwards,
            advertise_exit,
            advertise_routes,
            no_accept_routes,
            exit_node,
            exit_mode,
            no_bypass_china,
            exclude_routes,
        } => {
            let cli_exit = CliExitArgs {
                advertise_exit,
                advertise_routes,
                no_accept_routes,
                exit_node,
                exit_mode,
                no_bypass_china,
                exclude_routes,
            };
            run_headless_node(
                state_dir,
                state_path,
                keys,
                udp_bind,
                local_api,
                inbound,
                allow_ai,
                tun,
                tun_name,
                tun_mtu,
                socks5,
                stream_port,
                no_stream,
                forwards,
                system_dns,
                cli_exit,
            )
            .await
        }
        Command::Viewer { .. }
        | Command::Ctl { .. }
        | Command::Controller(_)
        | Command::Status { .. }
        | Command::DnsCleanup
        | Command::StreamDoctor
        | Command::Exit { .. }
        | Command::Autostart { .. } => unreachable!(),
    }
}

#[derive(Debug, Clone, Default)]
struct CliExitArgs {
    advertise_exit: bool,
    advertise_routes: Vec<String>,
    no_accept_routes: bool,
    exit_node: Option<String>,
    exit_mode: Option<String>,
    no_bypass_china: bool,
    exclude_routes: Vec<String>,
}

impl CliExitArgs {
    fn to_immediate_override(&self) -> Option<ExitNetworkUpdate> {
        let mut any = false;
        let mut upd = ExitNetworkUpdate::default();
        if self.advertise_exit {
            upd.advertise_exit = Some(true);
            any = true;
        }
        if !self.advertise_routes.is_empty() {
            upd.advertise_routes = Some(self.advertise_routes.clone());
            any = true;
        }
        if self.no_accept_routes {
            upd.accept_routes = Some(false);
            any = true;
        }
        if let Some(ref mode_str) = self.exit_mode
            && let Some(mode) = ExitMode::parse(mode_str)
        {
            upd.mode = Some(mode);
            any = true;
        } else if self.exit_node.is_some() {
            upd.mode = Some(ExitMode::Both);
            any = true;
        }
        if let Some(ref target) = self.exit_node
            && let Ok(nid) = target.trim().parse::<astmora_identity::NodeId>()
        {
            upd.exit_node_id = Some(Some(nid));
            any = true;
        }
        if self.no_bypass_china {
            upd.bypass_china_ips = Some(false);
            any = true;
        }
        if !self.exclude_routes.is_empty() {
            upd.exclude_routes = Some(self.exclude_routes.clone());
            any = true;
        }
        any.then_some(upd)
    }

    fn unresolved_exit_node_selector(&self) -> Option<String> {
        let raw = self.exit_node.as_deref()?.trim();
        if raw.is_empty() || raw.parse::<astmora_identity::NodeId>().is_ok() {
            return None;
        }
        Some(raw.to_string())
    }
}

fn spawn_cli_exit_node_resolver(runtime: &NodeRuntime, selector: Option<String>) {
    let Some(selector) = selector else {
        return;
    };
    let exit_mgr = runtime.exit_manager().clone();
    let ctrl = runtime.control().clone();
    tokio::spawn(async move {
        let needle = selector.to_ascii_lowercase();
        for _ in 0..40 {
            let assets = ctrl.cached_assets();
            if let Some(found) = assets.iter().find(|a| {
                a.is_primary_node
                    && a.host_node_id.is_some()
                    && (a.name.to_ascii_lowercase() == needle
                        || a.alias.to_ascii_lowercase() == needle
                        || a.virtual_ip.as_deref() == Some(selector.as_str()))
            }) && let Some(nid) = found.host_node_id
            {
                let _ = exit_mgr.update_config(ExitNetworkUpdate {
                    exit_node_id: Some(Some(nid)),
                    ..Default::default()
                });
                info!(exit_node = %found.name, %nid, "resolved CLI --exit-node selector");
                return;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        warn!(selector = %selector, "CLI --exit-node target was not found in asset catalog");
    });
}

fn resolve_desktop_proxy_bind(explicit: Option<SocketAddr>) -> Option<SocketAddr> {
    if let Some(addr) = explicit {
        return Some(addr);
    }
    for port in DEFAULT_PROXY_PORT_START..=DEFAULT_PROXY_PORT_END {
        let candidate = SocketAddr::from(([127, 0, 0, 1], port));
        if std::net::TcpListener::bind(candidate).is_ok() {
            return Some(candidate);
        }
    }
    Some(SocketAddr::from(([127, 0, 0, 1], 0)))
}

#[allow(clippy::too_many_arguments)]
async fn run_exit_command(
    state_dir: &Path,
    pretty: bool,
    advertise: Option<bool>,
    advertise_routes: Option<Vec<String>>,
    accept_routes: Option<bool>,
    mode: Option<String>,
    node: Option<String>,
    auto_select: Option<bool>,
    bypass_lan: Option<bool>,
    bypass_china: Option<bool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle_path = state_dir.join("local_console.json");
    let h = LocalConsoleHandle::read_from(&handle_path).or_else(|_| {
        LocalConsoleHandle::read_from(&default_unified_state_dir().join("local_console.json"))
    })?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let url = format!("{}/api/local/exit", h.url.trim_end_matches('/'));
    let has_patch = advertise.is_some()
        || advertise_routes.is_some()
        || accept_routes.is_some()
        || mode.is_some()
        || node.is_some()
        || auto_select.is_some()
        || bypass_lan.is_some()
        || bypass_china.is_some();

    let val: serde_json::Value = if !has_patch {
        client.get(&url).bearer_auth(&h.token).send().await?.json().await?
    } else {
        let mut body = serde_json::Map::new();
        if let Some(v) = advertise {
            body.insert("advertise_exit".into(), serde_json::json!(v));
        }
        if let Some(routes) = advertise_routes {
            let cleaned: Vec<String> = if routes.len() == 1
                && (routes[0].trim().eq_ignore_ascii_case("none") || routes[0].trim().is_empty())
            {
                Vec::new()
            } else {
                routes
            };
            body.insert("advertise_routes".into(), serde_json::json!(cleaned));
        }
        if let Some(v) = accept_routes {
            body.insert("accept_routes".into(), serde_json::json!(v));
        }
        if let Some(ref m) = mode {
            let parsed = ExitMode::parse(m)
                .ok_or_else(|| format!("无效出口模式 '{m}'（可选: off | proxy | tun | both）"))?;
            body.insert("mode".into(), serde_json::json!(parsed));
        }
        if let Some(ref n) = node {
            let trimmed = n.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                body.insert("exit_node_id".into(), serde_json::Value::Null);
            } else if trimmed.parse::<astmora_identity::NodeId>().is_ok() {
                body.insert("exit_node_id".into(), serde_json::json!(trimmed));
            } else {
                let current: serde_json::Value =
                    client.get(&url).bearer_auth(&h.token).send().await?.json().await?;
                let needle = trimmed.to_ascii_lowercase();
                let resolved_id = current
                    .get("available_exit_nodes")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find_map(|item| {
                            let name = item.get("name")?.as_str()?.to_ascii_lowercase();
                            let alias = item
                                .get("alias")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let vip = item
                                .get("virtual_ip")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("");
                            if name == needle || alias == needle || vip == trimmed {
                                item.get("node_id")?.as_str().map(str::to_string)
                            } else {
                                None
                            }
                        })
                    })
                    .ok_or_else(|| format!("未在可用出口节点中找到 '{trimmed}'"))?;
                body.insert("exit_node_id".into(), serde_json::json!(resolved_id));
            }
        }
        if let Some(v) = auto_select {
            body.insert("auto_select_exit".into(), serde_json::json!(v));
        }
        if let Some(v) = bypass_lan {
            body.insert("bypass_lan".into(), serde_json::json!(v));
        }
        if let Some(v) = bypass_china {
            body.insert("bypass_china_ips".into(), serde_json::json!(v));
        }
        client
            .post(&url)
            .bearer_auth(&h.token)
            .json(&body)
            .send()
            .await?
            .json()
            .await?
    };
    println!(
        "{}",
        if pretty {
            serde_json::to_string_pretty(&val)?
        } else {
            serde_json::to_string(&val)?
        }
    );
    Ok(())
}

async fn run_status_command(
    state_dir: &Path,
    pretty: bool,
    show_access_key: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle_path = state_dir.join("local_console.json");
    let handle = LocalConsoleHandle::read_from(&handle_path).or_else(|_| {
        LocalConsoleHandle::read_from(&default_unified_state_dir().join("local_console.json"))
    });
    let Ok(h) = handle else {
        let val = serde_json::json!({
            "ok": false,
            "running": false,
            "error": "本地 MoraLink 客户端未运行（可直接运行无参数或 `app` 启动）"
        });
        println!("{}", serde_json::to_string_pretty(&val)?);
        return Ok(());
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;
    let url = format!("{}/api/local/status", h.url.trim_end_matches('/'));
    let resp = client.get(&url).bearer_auth(&h.token).send().await?;
    let mut val: serde_json::Value = resp.json().await?;
    // The local API hands the key to the local web console so it can bootstrap itself. What a
    // terminal prints ends up in logs and agent transcripts, so it stays masked unless asked for.
    if !show_access_key
        && let Some(serde_json::Value::String(key)) = val.get_mut("access_key")
    {
        let masked = format!("{}…", key.chars().take(4).collect::<String>());
        *key = masked;
    }
    println!(
        "{}",
        if pretty {
            serde_json::to_string_pretty(&val)?
        } else {
            serde_json::to_string(&val)?
        }
    );
    Ok(())
}

async fn is_local_console_alive(addr: SocketAddr) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(350))
        .build()
    else {
        return false;
    };
    let url = format!("http://{addr}/api/local/ping");
    let Ok(resp) = client.get(url).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    resp.json::<serde_json::Value>().await.is_ok_and(|v| {
        v.get("ok").and_then(|x| x.as_bool()) == Some(true)
            && v.get("bundle_id").and_then(|x| x.as_str()) == Some(astmora_identity::APP_BUNDLE_ID)
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_unified_desktop_app(
    state_dir: PathBuf,
    keys: Arc<astmora_identity::NodeKeypair>,
    udp_bind: SocketAddr,
    local_api: SocketAddr,
    tun: bool,
    tun_name: String,
    tun_mtu: u16,
    socks5: Option<SocketAddr>,
    stream_port: u16,
    no_stream: bool,
    no_open: bool,
    no_tray: bool,
    forwards: Vec<String>,
    system_dns: bool,
    cli_exit: CliExitArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    // 1. OS-level single-instance lock + secondary HTTP liveness check:
    //    If MoraLink is ALREADY running on this port, simply open/focus the existing
    //    desktop console window and exit cleanly (just like clicking a single-instance app!).
    let single_instance_guard = if local_api.port() != 0 {
        match win_desktop::acquire_single_instance_lock(&state_dir, local_api) {
            win_desktop::SingleInstanceAcquire::Acquired(guard) => {
                if is_local_console_alive(local_api).await {
                    let url = format!("http://{local_api}");
                    info!(%url, "MoraLink is already running; focusing existing desktop console");
                    if !no_open {
                        win_desktop::open_console_window(&url, &state_dir);
                    }
                    return Ok(());
                }
                Some(guard)
            }
            win_desktop::SingleInstanceAcquire::AlreadyRunning => {
                let url = format!("http://{local_api}");
                info!(%url, "MoraLink single-instance lock already held; focusing existing desktop console");
                if !no_open {
                    for _ in 0..15 {
                        if is_local_console_alive(local_api).await {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    win_desktop::open_console_window(&url, &state_dir);
                }
                return Ok(());
            }
        }
    } else {
        None
    };

    let parsed_forwards: Vec<CliForwardSpec> = forwards
        .iter()
        .map(|raw| parse_forward_spec(raw))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid --forward spec: {e}"))?;

    // 2. Bind persistent local node API listener ONCE (stays alive across pre-join, login, reconnects!).
    //    In interactive desktop mode (`!no_open || !no_tray`), whenever sibling `moralink-console` is
    //    present, bind our pure Node API on an internal loopback port (default 127.0.0.1:16887) and
    //    let `moralink-console web` serve the embedded Web UI on `local_api` (default 127.0.0.1:16889).
    //    In headless service mode (`--no-open --no-tray`, e.g. systemd `astmora-link-node.service`
    //    paired with an external `moralink-console.service`), bind `local_api` directly as pure Node API.
    let sibling_console_exe = if !no_open || !no_tray {
        astmora_node_core::find_native_viewer_executable(false)
    } else {
        None
    };
    let (listener, console_ui_bind) = if sibling_console_exe.is_some() {
        let internal_bind = if local_api.port() != 16887 {
            SocketAddr::from((local_api.ip(), 16887))
        } else {
            SocketAddr::from((local_api.ip(), 0))
        };
        let l = match TcpListener::bind(internal_bind).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(SocketAddr::from((local_api.ip(), 0))).await?,
        };
        (l, Some(local_api))
    } else {
        (TcpListener::bind(local_api).await?, None)
    };
    let bound_api_addr = listener.local_addr()?;
    let local_url = format!("http://{bound_api_addr}");
    let console_ui_url = console_ui_bind
        .map(|addr| format!("http://{addr}"))
        .unwrap_or_else(|| local_url.clone());

    // 3. Start built-in 60fps hardware streaming host (always ready for incoming P2P streams).
    let stream_stop = Arc::new(AtomicBool::new(false));
    let active_stream_port =
        spawn_builtin_stream_host(stream_port, no_stream, Arc::clone(&stream_stop));
    let native_viewer_supported = astmora_node_core::find_native_viewer_executable(false).is_some();

    let (supervisor_tx, mut supervisor_rx) = mpsc::unbounded_channel::<SupervisorCmd>();
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let autostart_hook: Option<AutostartHook> =
        if cfg!(any(target_os = "windows", target_os = "linux", target_os = "macos")) {
            Some(Arc::new(|set_opt: Option<bool>| match set_opt {
                Some(enable) => win_desktop::set_autostart(enable),
                None => win_desktop::query_autostart(),
            }))
        } else {
            None
        };

    let state = UnifiedDesktopState::new(
        state_dir.clone(),
        keys.clone(),
        bound_api_addr.port(),
        active_stream_port,
        native_viewer_supported,
        supervisor_tx.clone(),
        autostart_hook,
    );
    state.set_cli_tun_default(tun);
    if console_ui_bind.is_some() {
        state.set_console_ui_url(Some(console_ui_url.clone()));
    }

    let local_console_file = state_dir.join("local_console.json");
    let handle = LocalConsoleHandle {
        url: local_url.clone(),
        token: state.token.clone(),
        pid: std::process::id(),
    };
    if let Err(e) = handle.write_to(&local_console_file) {
        warn!("failed to write local_console.json: {e}");
    }

    // 4. Start persistent local Node API HTTP/WS server.
    let router = build_unified_desktop_router(state.clone());
    let mut http_shutdown_rx = shutdown_rx.clone();
    let http_task = tokio::spawn(async move {
        use axum::serve::ListenerExt as _;
        let listener = listener.tap_io(|stream| {
            let _ = stream.set_nodelay(true);
        });
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                while !*http_shutdown_rx.borrow_and_update() {
                    if http_shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
    });

    // 4a. Spawn & supervise sibling `moralink-console web` to serve the Web UI on `local_api` (default :16889).
    //     If the child fails an initial bind (e.g., old process releasing the port) or exits unexpectedly
    //     while MoraLink is running, automatically respawn it; on shutdown, terminate it cleanly.
    let console_supervisor_task = if let (Some(console_exe), Some(ui_bind)) =
        (sibling_console_exe, console_ui_bind)
    {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let mut sup_shutdown = shutdown_rx.clone();
        let sup_local_url = local_url.clone();
        let sup_ui_url = console_ui_url.clone();
        let sup_state_dir = state_dir.clone();
        let handle = tokio::spawn(async move {
            let mut ready_tx = Some(ready_tx);
            let mut active_child: Option<std::process::Child> = None;
            loop {
                if *sup_shutdown.borrow() {
                    break;
                }
                if active_child.is_none() {
                    if is_local_console_alive(ui_bind).await {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(());
                        }
                    } else {
                        let mut cmd = std::process::Command::new(&console_exe);
                        cmd.arg("web")
                            .arg("--bind")
                            .arg(ui_bind.to_string())
                            .arg("--node-api")
                            .arg(&sup_local_url)
                            .arg("--state-dir")
                            .arg(&sup_state_dir)
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null());
                        #[cfg(target_os = "windows")]
                        {
                            use std::os::windows::process::CommandExt;
                            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                            cmd.creation_flags(CREATE_NO_WINDOW);
                        }
                        match cmd.spawn() {
                            Ok(child) => {
                                info!(
                                    exe = %console_exe.display(),
                                    ui = %sup_ui_url,
                                    node_api = %sup_local_url,
                                    pid = child.id(),
                                    "spawned sibling moralink-console web server"
                                );
                                active_child = Some(child);
                                for _ in 0..25 {
                                    if *sup_shutdown.borrow() || is_local_console_alive(ui_bind).await {
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                                if let Some(tx) = ready_tx.take() {
                                    let _ = tx.send(());
                                }
                            }
                            Err(e) => {
                                warn!(
                                    exe = %console_exe.display(),
                                    "failed to spawn sibling moralink-console web server: {e}"
                                );
                                if let Some(tx) = ready_tx.take() {
                                    let _ = tx.send(());
                                }
                            }
                        }
                    }
                } else if let Some(child) = active_child.as_mut() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            warn!(?status, "sibling moralink-console exited unexpectedly; will respawn");
                            active_child = None;
                        }
                        Ok(None) => {}
                        Err(_) => {
                            active_child = None;
                        }
                    }
                }

                tokio::select! {
                    _ = sup_shutdown.changed() => {
                        if *sup_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
            }
            if let Some(mut child) = active_child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        });
        let _ = tokio::time::timeout(Duration::from_secs(3), ready_rx).await;
        Some(handle)
    } else {
        None
    };

    // 4b. Auto-start optional password-protected LAN Web Console if previously enabled.
    if let Err(e) = state.lan_web.reconcile(state.clone()).await {
        warn!("initial LAN Web Console start failed: {e}");
    }
    let _acp_reaper_task = state.acp_chat.spawn_idle_reaper();
    state.updater.bind_shutdown_sender(shutdown_tx.clone());
    let _update_check_task = state.updater.spawn_background_checker();

    // 5. Start native Windows System Tray (includes native approval watcher + topmost dialog)
    //    or Linux desktop notification watcher when a graphical display session is attached.
    let tray_handle = if !no_tray {
        Some(win_desktop::spawn_system_tray(
            state.clone(),
            tokio::runtime::Handle::current(),
            shutdown_tx.clone(),
            shutdown_rx.clone(),
        ))
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if (std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some())
        && approval_native::has_linux_approval_ui()
    {
        let linux_q = approval_native::ApprovalQueueStore::new();
        let linux_q_driver = linux_q.clone();
        let (linux_tx, linux_rx) = tokio::sync::watch::channel(0u64);
        approval_native::spawn_linux_approval_driver(
            state.clone(),
            linux_q_driver,
            console_ui_url.clone(),
            linux_rx,
            shutdown_rx.clone(),
        );
        approval_native::spawn_desktop_approval_watcher(
            state.clone(),
            linux_q,
            shutdown_rx.clone(),
            Arc::new(move |_has_new| {
                let _ = linux_tx.send_modify(|v| *v = v.wrapping_add(1));
            }),
        );
    }

    // 6. Open standalone desktop console app window immediately (works even before login/join!).
    info!(
        url = %console_ui_url,
        node_api = %local_url,
        state_dir = %state_dir.display(),
        node_id = %keys.node_id(),
        joined = state.node_state.read().unwrap().is_some(),
        stream_port = ?active_stream_port,
        "MoraLink desktop node started"
    );
    if !no_open {
        win_desktop::open_console_window(&console_ui_url, &state_dir);
    }

    // 7. Spawn OS signal handler -> drives the unified shutdown watch channel.
    let sig_shutdown_tx = shutdown_tx.clone();
    let signal_task = tokio::spawn(async move {
        wait_shutdown_signal().await;
        let _ = sig_shutdown_tx.send(true);
    });

    // 8. Background NodeRuntime supervisor loop:
    //    - Automatically connects when `node.json` exists and `node_enabled` is true.
    //    - Wakes immediately when the user clicks "一键入网" or toggles node start/stop in UI.
    //    - Never tears down the persistent `127.0.0.1:16889` console server on disconnect!
    let forwards_store_path = state_dir.join("forwards.json");
    let exit_store_path = state_dir.join("exit_network.json");
    let mut pending_cli_exit = Some(cli_exit);
    let mut tun_handle: Option<(Ipv4Addr, u8, Arc<dyn TunDevice>)> = None;
    let mut udp_socket: Option<Arc<std::net::UdpSocket>> = None;
    let mut backoff_secs: u64 = 1;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        // Drain all queued notifications so we reconcile once against the latest desired state.
        while supervisor_rx.try_recv().is_ok() {}
        if !state.is_tun_enabled_with_cli_default(tun) {
            tun_handle = None;
            state.set_tun_error(None);
        }
        let maybe_saved = state.node_state.read().unwrap().clone();
        let enabled = state.is_node_enabled();
        let Some(saved) = maybe_saved.filter(|_| enabled) else {
            tun_handle = None;
            state.set_tun_error(None);
            state.set_live_node(None);
            state.set_node_connecting(false);
            state.bump_supervisor_gen();
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                cmd = supervisor_rx.recv() => {
                    if cmd.is_none() {
                        break;
                    }
                    backoff_secs = 1;
                    continue;
                }
            }
        };

        // Optional OS L3 TUN mount is reconciled immediately after authentication so the TUN
        // interface always tracks the authoritative `virtual_ip` + `overlay_cidr` from the server.

        let policy = build_sovereignty_policy(&state.inbound_mode_str(), state.allow_ai());
        let actions = ActionRegistry::with_defaults(keys.node_id(), saved.node_name.clone());
        let effective_proxy_bind = resolve_desktop_proxy_bind(socks5);
        if udp_socket.is_none()
            && let Ok(socket) = bind_high_throughput_std_udp(udp_bind)
        {
            udp_socket = Some(Arc::new(socket));
        }
        let cfg = NodeConfig {
            server_url: saved.server_url.clone(),
            node_name: saved.node_name.clone(),
            udp_bind,
            local_api_bind: None, // Persistent UnifiedDesktopState already serves `bound_api_addr`!
            proxy_bind: effective_proxy_bind,
            stream_port: active_stream_port,
            native_viewer_supported,
            policy,
            heartbeat_secs: 25,
            udp_socket: udp_socket.clone(),
            system_dns,
        };

        state.set_node_connecting(true);
        let started_at = Instant::now();
        let candidate_urls = state.candidate_server_urls();
        let connect_res = tokio::select! {
            _ = shutdown_rx.changed() => {
                state.set_node_connecting(false);
                break;
            }
            cmd = supervisor_rx.recv() => {
                state.set_node_connecting(false);
                if cmd.is_none() {
                    break;
                }
                backoff_secs = 1;
                continue;
            }
            res = NodeRuntime::start_with_servers_and_extras(
                cfg,
                candidate_urls,
                keys.clone(),
                actions,
                None,
                Some(bound_api_addr.port()),
                astmora_node_core::runtime::NodeRuntimeExtras {
                    acp_runtime: Some(state.acp_chat.runtime.clone()),
                    state_dir: Some(state_dir.clone()),
                    shared_updater: Some(state.updater.clone()),
                    shared_netcap: Some(state.netcap.clone()),
                },
            ) => res,
        };
        match connect_res {
            Ok(runtime) => {
                if !state.is_node_enabled() || state.node_state.read().unwrap().is_none() {
                    teardown_runtime(runtime, None).await;
                    state.set_live_node(None);
                    state.set_node_connecting(false);
                    continue;
                }
                state.record_discovered_server_urls(
                    &runtime.active_server_url(),
                    &runtime.cluster_server_urls(),
                );
                let live_overlay = runtime.control().overlay_cidr().to_string();
                let live_prefix_len = overlay_prefix_len(&live_overlay);
                state.record_live_network_identity(runtime.control().virtual_ip(), &live_overlay);
                let want_tun = state.is_tun_enabled_with_cli_default(tun);
                let mut tun_retry_target: Option<(Ipv4Addr, u8)> = None;
                let mut tun_retry_remaining: u8 = 0;
                if !want_tun {
                    tun_handle = None;
                    state.set_tun_error(None);
                } else if let Some(live_vip) = runtime
                    .control()
                    .virtual_ip()
                    .and_then(|s| s.parse::<Ipv4Addr>().ok())
                    .or_else(|| saved.virtual_ip.parse::<Ipv4Addr>().ok())
                {
                    match tun_handle.as_mut() {
                        None => match open_and_configure_os_tun(&tun_name, live_vip, live_prefix_len, tun_mtu) {
                            Ok(dev) => {
                                info!(if_name = %tun_name, %live_vip, prefix = live_prefix_len, mtu = tun_mtu, "mounted OS L3 TUN adapter");
                                state.set_tun_error(None);
                                tun_handle = Some((live_vip, live_prefix_len, dev));
                            }
                            Err(e) => {
                                let err_text = e.to_string();
                                warn!("TUN mount skipped (run as Administrator/root to enable TUN): {err_text}");
                                state.set_tun_error(Some(format!(
                                    "虚拟网卡 (TUN) 挂载失败（Windows 需管理员权限且存在 wintun.dll，Linux 需 root/CAP_NET_ADMIN）：{err_text}"
                                )));
                                let permanent = err_text.contains("权限不足")
                                    || err_text.contains("os error 5")
                                    || err_text.contains("Permission denied")
                                    || err_text.contains("wintun.dll not found");
                                if !permanent {
                                    tun_retry_target = Some((live_vip, live_prefix_len));
                                    tun_retry_remaining = 6;
                                }
                            }
                        },
                        Some((cur_vip, cur_pfx, _)) if *cur_vip != live_vip || *cur_pfx != live_prefix_len => {
                            if let Err(e) = reconfigure_os_tun(&tun_name, live_vip, live_prefix_len, tun_mtu) {
                                warn!(if_name = %tun_name, %live_vip, prefix = live_prefix_len, "failed to reconfigure TUN adapter after VIP/CIDR update: {e}");
                                state.set_tun_error(Some(format!(
                                    "虚拟网卡 (TUN) 挂载失败（Windows 需管理员权限且存在 wintun.dll，Linux 需 root/CAP_NET_ADMIN）：{e}"
                                )));
                            } else {
                                info!(if_name = %tun_name, old_vip = %cur_vip, %live_vip, prefix = live_prefix_len, "reconfigured OS L3 TUN adapter");
                                state.set_tun_error(None);
                                *cur_vip = live_vip;
                                *cur_pfx = live_prefix_len;
                            }
                        }
                        Some(_) => {
                            state.set_tun_error(None);
                        }
                    }
                }
                runtime
                    .port_forwards()
                    .attach_store_and_restore(forwards_store_path.clone())
                    .await;
                let initial_cli_exit = pending_cli_exit.take();
                runtime
                    .exit_manager()
                    .attach_store_and_restore(
                        exit_store_path.clone(),
                        initial_cli_exit
                            .as_ref()
                            .and_then(CliExitArgs::to_immediate_override),
                    );
                spawn_cli_exit_node_resolver(
                    &runtime,
                    initial_cli_exit
                        .as_ref()
                        .and_then(CliExitArgs::unresolved_exit_node_selector),
                );
                if !parsed_forwards.is_empty() {
                    let pf_mgr = runtime.port_forwards().clone();
                    let cli_specs = parsed_forwards.clone();
                    tokio::spawn(async move {
                        for _ in 0..30 {
                            if pf_mgr.has_catalog() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        for spec in &cli_specs {
                            let _ = pf_mgr.add_from_cli_spec(spec).await;
                        }
                    });
                }
                let mut active_router = tun_handle.as_ref().map(|(local_vip, _, dev)| {
                    let dialer = Arc::new(
                        NodeTunDialer::new(
                            runtime.control().clone(),
                            runtime.endpoint().clone(),
                            keys.clone(),
                            CapabilitySet::from_iter([
                                Capability::Tun,
                                Capability::PortForward,
                                Capability::ExitNode,
                            ]),
                        )
                        .with_exit_manager(runtime.exit_manager().clone()),
                    );
                    let router = TunRouter::start(
                        TunRouterConfig {
                            local_vip: *local_vip,
                            exit_node: None,
                            bypass: ExitBypassPolicy::default(),
                            direct_bypass_enabled: false,
                        },
                        dev.clone(),
                        Some(dialer),
                    );
                    runtime.attach_tun_router_with_ifname(router.clone(), Some(tun_name.clone()));
                    router
                });

                state.set_live_node(Some(runtime.local_console_state()));
                state.set_node_connecting(false);
                state.set_node_error(None);
                state.bump_supervisor_gen();
                info!(
                    node_id = %runtime.node_id(),
                    server = %saved.server_url,
                    vip = ?runtime.control().virtual_ip(),
                    proxy = ?runtime.proxy_addr(),
                    "unified desktop node runtime connected and online"
                );

                let mut server_urls_rx = runtime.subscribe_server_urls();
                let mut urls_watch_open = true;
                let mut immediate_retry = false;
                let mut shutdown_now = false;
                loop {
                    tokio::select! {
                        res = server_urls_rx.changed(), if urls_watch_open => {
                            if res.is_err() {
                                urls_watch_open = false;
                            } else {
                                let (active_url, cluster_urls) = server_urls_rx.borrow().clone();
                                state.record_discovered_server_urls(&active_url, &cluster_urls);
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(4)), if tun_retry_remaining > 0 && tun_handle.is_none() => {
                            tun_retry_remaining = tun_retry_remaining.saturating_sub(1);
                            if !state.is_tun_enabled_with_cli_default(tun) {
                                tun_retry_remaining = 0;
                                state.set_tun_error(None);
                            } else if let Some((retry_vip, retry_pfx)) = tun_retry_target {
                                let retry_if = tun_name.clone();
                                let mount_res = tokio::task::spawn_blocking(move || {
                                    open_and_configure_os_tun(&retry_if, retry_vip, retry_pfx, tun_mtu)
                                        .map_err(|e| e.to_string())
                                }).await;
                                match mount_res {
                                    Ok(Ok(dev)) => {
                                        info!(if_name = %tun_name, %retry_vip, prefix = retry_pfx, mtu = tun_mtu, "mounted OS L3 TUN adapter on background retry");
                                        state.set_tun_error(None);
                                        let dialer = Arc::new(
                                            NodeTunDialer::new(
                                                runtime.control().clone(),
                                                runtime.endpoint().clone(),
                                                keys.clone(),
                                                CapabilitySet::from_iter([
                                                    Capability::Tun,
                                                    Capability::PortForward,
                                                    Capability::ExitNode,
                                                ]),
                                            )
                                            .with_exit_manager(runtime.exit_manager().clone()),
                                        );
                                        let router = TunRouter::start(
                                            TunRouterConfig {
                                                local_vip: retry_vip,
                                                exit_node: None,
                                                bypass: ExitBypassPolicy::default(),
                                                direct_bypass_enabled: false,
                                            },
                                            dev.clone(),
                                            Some(dialer),
                                        );
                                        runtime.attach_tun_router_with_ifname(router.clone(), Some(tun_name.clone()));
                                        active_router = Some(router);
                                        tun_handle = Some((retry_vip, retry_pfx, dev));
                                        tun_retry_remaining = 0;
                                    }
                                    Ok(Err(e)) => {
                                        let err_text = e.to_string();
                                        warn!(remaining = tun_retry_remaining, "TUN background retry failed: {err_text}");
                                        state.set_tun_error(Some(format!(
                                            "虚拟网卡 (TUN) 挂载失败（Windows 需管理员权限且存在 wintun.dll，Linux 需 root/CAP_NET_ADMIN）：{err_text}"
                                        )));
                                        if err_text.contains("权限不足")
                                            || err_text.contains("os error 5")
                                            || err_text.contains("Permission denied")
                                            || err_text.contains("wintun.dll not found")
                                        {
                                            tun_retry_remaining = 0;
                                        }
                                    }
                                    Err(e) => {
                                        warn!("TUN background retry task failed: {e}");
                                        tun_retry_remaining = 0;
                                    }
                                }
                            }
                        }
                        _ = shutdown_rx.changed() => {
                            state.set_live_node(None);
                            teardown_runtime(runtime, active_router).await;
                            shutdown_now = true;
                            break;
                        }
                        cmd = supervisor_rx.recv() => {
                            state.set_live_node(None);
                            teardown_runtime(runtime, active_router).await;
                            match cmd {
                                Some(SupervisorCmd::StartOrReconnect) => {
                                    backoff_secs = 1;
                                    immediate_retry = true;
                                }
                                Some(SupervisorCmd::StopNode) => {
                                    immediate_retry = true;
                                }
                                None => {
                                    shutdown_now = true;
                                }
                            }
                            break;
                        }
                        _ = runtime.wait_disconnected() => {
                            warn!("control plane disconnected; scheduling reconnect (local console stays online)");
                            state.set_live_node(None);
                            teardown_runtime(runtime, active_router).await;
                            if started_at.elapsed() >= Duration::from_secs(15) {
                                backoff_secs = 1;
                            }
                            break;
                        }
                    }
                }
                if shutdown_now {
                    break;
                }
                if immediate_retry {
                    continue;
                }
            }
            Err(e) => {
                warn!(
                    server = %saved.server_url,
                    retry_secs = backoff_secs,
                    "unified node failed to connect to control plane: {e}"
                );
                state.set_live_node(None);
                state.set_node_connecting(false);
                state.set_node_error(Some(e.to_string()));
                state.bump_supervisor_gen();
            }
        }

        // Backoff sleep — interruptible immediately by user UI action or shutdown!
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            cmd = supervisor_rx.recv() => {
                match cmd {
                    Some(SupervisorCmd::StartOrReconnect) => backoff_secs = 1,
                    Some(SupervisorCmd::StopNode) => {}
                    None => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {
                backoff_secs = (backoff_secs * 2).min(30);
            }
        }
    }

    info!("shutting down MoraLink unified desktop app");
    drop(tun_handle);
    stream_stop.store(true, Ordering::Relaxed);
    state.acp_chat.shutdown().await;
    state.lan_web.shutdown().await;
    win_desktop::close_console_window();
    let _ = shutdown_tx.send(true);
    if let Some(tray) = tray_handle {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || tray.close()),
        )
        .await;
    }
    let _ = std::fs::remove_file(&local_console_file);
    if let Some(sup_task) = console_supervisor_task {
        let _ = tokio::time::timeout(Duration::from_secs(3), sup_task).await;
    }
    signal_task.abort();
    let _ = tokio::time::timeout(Duration::from_millis(600), http_task).await;
    drop(single_instance_guard);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_headless_node(
    state_dir: PathBuf,
    state_path: PathBuf,
    keys: Arc<astmora_identity::NodeKeypair>,
    udp_bind: SocketAddr,
    local_api: SocketAddr,
    inbound: String,
    allow_ai: bool,
    tun: bool,
    tun_name: String,
    tun_mtu: u16,
    socks5: Option<SocketAddr>,
    stream_port: u16,
    no_stream: bool,
    forwards: Vec<String>,
    system_dns: bool,
    cli_exit: CliExitArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let parsed_forwards: Vec<CliForwardSpec> = forwards
        .iter()
        .map(|raw| parse_forward_spec(raw))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid --forward spec: {e}"))?;
    let mut saved: PersistedNodeState = serde_json::from_slice(&std::fs::read(&state_path)?)?;
    let policy = build_sovereignty_policy(&inbound, allow_ai);

    let mut tun_handle: Option<(Ipv4Addr, u8, Arc<dyn TunDevice>)> = None;

    let stream_stop = Arc::new(AtomicBool::new(false));
    let active_stream_port =
        spawn_builtin_stream_host(stream_port, no_stream, Arc::clone(&stream_stop));
    let native_viewer_supported = astmora_node_core::find_native_viewer_executable(false).is_some();

    let actions = ActionRegistry::with_defaults(keys.node_id(), saved.node_name.clone());
    let forwards_store_path = state_dir.join("forwards.json");
    let exit_store_path = state_dir.join("exit_network.json");
    let local_console_file = state_dir.join("local_console.json");
    let mut pending_cli_exit = Some(cli_exit);
    let updater = astmora_node_core::SelfUpdater::new(state_dir.clone());
    let (update_shutdown_tx, mut update_shutdown_rx) = watch::channel(false);
    updater.bind_shutdown_sender(update_shutdown_tx);
    let update_bg_task = updater.spawn_background_checker();
    let mut backoff_secs: u64 = 1;
    let udp_socket = Arc::new(bind_high_throughput_std_udp(udp_bind).map_err(|e| format!("绑定 UDP {udp_bind} 失败: {e}"))?);
    loop {
        if *update_shutdown_rx.borrow() {
            break;
        }
        let started_at = Instant::now();
        let cfg = NodeConfig {
            server_url: saved.server_url.clone(),
            node_name: saved.node_name.clone(),
            udp_bind,
            local_api_bind: Some(local_api),
            proxy_bind: socks5,
            stream_port: active_stream_port,
            native_viewer_supported,
            policy: policy.clone(),
            heartbeat_secs: 25,
            udp_socket: Some(udp_socket.clone()),
            system_dns,
        };
        let candidate_urls = saved.server_urls.clone();
        match NodeRuntime::start_with_servers_and_extras(
            cfg,
            candidate_urls,
            keys.clone(),
            actions.clone(),
            None,
            None,
            astmora_node_core::runtime::NodeRuntimeExtras {
                acp_runtime: None,
                state_dir: Some(state_dir.clone()),
                shared_updater: Some(updater.clone()),
                shared_netcap: None,
            },
        )
        .await
        {
            Ok(runtime) => {
                let active_url = runtime.active_server_url();
                let discovered = astmora_node_core::client::dedup_server_urls(
                    &active_url,
                    &runtime.cluster_server_urls(),
                );
                let live_overlay = runtime.control().overlay_cidr().to_string();
                let live_prefix_len = overlay_prefix_len(&live_overlay);
                let mut state_changed = false;
                if saved.server_url != active_url {
                    saved.server_url = active_url;
                    state_changed = true;
                }
                if !discovered.is_empty() && saved.server_urls != discovered {
                    saved.server_urls = discovered;
                    state_changed = true;
                }
                if let Some(live_vip_str) = runtime
                    .control()
                    .virtual_ip()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && saved.virtual_ip != live_vip_str
                {
                    saved.virtual_ip = live_vip_str.to_string();
                    state_changed = true;
                }
                if saved.overlay_cidr.as_deref() != Some(live_overlay.as_str()) {
                    saved.overlay_cidr = Some(live_overlay.clone());
                    state_changed = true;
                }
                if state_changed && let Ok(bytes) = serde_json::to_vec_pretty(&saved) {
                    let _ = std::fs::write(&state_path, bytes);
                }
                if tun {
                    let local_vip: Ipv4Addr = saved
                        .virtual_ip
                        .parse()
                        .map_err(|e| format!("invalid virtual_ip '{}': {e}", saved.virtual_ip))?;
                    match tun_handle.as_mut() {
                        None => {
                            let dev = open_and_configure_os_tun(
                                &tun_name,
                                local_vip,
                                live_prefix_len,
                                tun_mtu,
                            )?;
                            info!(if_name = %tun_name, %local_vip, prefix = live_prefix_len, mtu = tun_mtu, "mounted OS L3 TUN adapter");
                            tun_handle = Some((local_vip, live_prefix_len, dev));
                        }
                        Some((cur_vip, cur_pfx, _))
                            if *cur_vip != local_vip || *cur_pfx != live_prefix_len =>
                        {
                            reconfigure_os_tun(&tun_name, local_vip, live_prefix_len, tun_mtu)?;
                            info!(if_name = %tun_name, old_vip = %cur_vip, %local_vip, prefix = live_prefix_len, "reconfigured OS L3 TUN adapter");
                            *cur_vip = local_vip;
                            *cur_pfx = live_prefix_len;
                        }
                        Some(_) => {}
                    }
                }
                runtime
                    .port_forwards()
                    .attach_store_and_restore(forwards_store_path.clone())
                    .await;
                let initial_cli_exit = pending_cli_exit.take();
                runtime
                    .exit_manager()
                    .attach_store_and_restore(
                        exit_store_path.clone(),
                        initial_cli_exit
                            .as_ref()
                            .and_then(CliExitArgs::to_immediate_override),
                    );
                spawn_cli_exit_node_resolver(
                    &runtime,
                    initial_cli_exit
                        .as_ref()
                        .and_then(CliExitArgs::unresolved_exit_node_selector),
                );
                if let Some(api_addr) = runtime.local_api_addr() {
                    let handle = LocalConsoleHandle {
                        url: format!("http://{api_addr}"),
                        token: runtime.local_api_token().to_string(),
                        pid: std::process::id(),
                    };
                    if let Err(e) = handle.write_to(&local_console_file) {
                        warn!("failed to write local_console.json: {e}");
                    }
                }
                if !parsed_forwards.is_empty() {
                    let pf_mgr = runtime.port_forwards().clone();
                    let cli_specs = parsed_forwards.clone();
                    tokio::spawn(async move {
                        for _ in 0..30 {
                            if pf_mgr.has_catalog() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        for spec in &cli_specs {
                            match pf_mgr.add_from_cli_spec(spec).await {
                                Ok(view) => {
                                    info!(
                                        proto = ?view.proto,
                                        bound = ?view.bound_addr,
                                        target = %format!("{}:{}", view.remote_host, view.remote_port),
                                        asset = %view.asset_name,
                                        "started CLI -L port forward"
                                    );
                                }
                                Err(err) => {
                                    warn!(spec = ?spec, "failed to start CLI -L port forward: {err}");
                                }
                            }
                        }
                    });
                }
                let active_router = tun_handle.as_ref().map(|(local_vip, _, dev)| {
                    let dialer = Arc::new(
                        NodeTunDialer::new(
                            runtime.control().clone(),
                            runtime.endpoint().clone(),
                            keys.clone(),
                            CapabilitySet::from_iter([
                                Capability::Tun,
                                Capability::PortForward,
                                Capability::ExitNode,
                            ]),
                        )
                        .with_exit_manager(runtime.exit_manager().clone()),
                    );
                    let router = TunRouter::start(
                        TunRouterConfig {
                            local_vip: *local_vip,
                            exit_node: None,
                            bypass: ExitBypassPolicy::default(),
                            direct_bypass_enabled: false,
                        },
                        dev.clone(),
                        Some(dialer),
                    );
                    runtime.attach_tun_router_with_ifname(router.clone(), Some(tun_name.clone()));
                    router
                });
                info!(
                    node_id = %runtime.node_id(),
                    server = %saved.server_url,
                    udp = %runtime.udp_addr(),
                    tun = tun,
                    proxy = ?runtime.proxy_addr(),
                    local_api = ?runtime.local_api_addr(),
                    stream_port = ?active_stream_port,
                    native_viewer = native_viewer_supported,
                    "astmora-node connected and running"
                );
                let mut server_urls_rx = runtime.subscribe_server_urls();
                let mut urls_watch_open = true;
                let mut shutdown_now = false;
                loop {
                    tokio::select! {
                        res = server_urls_rx.changed(), if urls_watch_open => {
                            if res.is_err() {
                                urls_watch_open = false;
                            } else {
                                let (active_url, cluster_urls) = server_urls_rx.borrow().clone();
                                let merged = astmora_node_core::client::dedup_server_urls(
                                    &active_url,
                                    &cluster_urls,
                                );
                                let mut changed = false;
                                if saved.server_url != active_url {
                                    saved.server_url = active_url;
                                    changed = true;
                                }
                                if !merged.is_empty() && saved.server_urls != merged {
                                    saved.server_urls = merged;
                                    changed = true;
                                }
                                if changed && let Ok(bytes) = serde_json::to_vec_pretty(&saved) {
                                    let _ = std::fs::write(&state_path, bytes);
                                }
                            }
                        }
                        res = update_shutdown_rx.changed(), if !*update_shutdown_rx.borrow() => {
                            if res.is_ok() && *update_shutdown_rx.borrow() {
                                info!("in-app self-update requested clean restart, stopping astmora-node");
                                stream_stop.store(true, Ordering::Relaxed);
                                let _ = std::fs::remove_file(&local_console_file);
                                teardown_runtime(runtime, active_router).await;
                                shutdown_now = true;
                                break;
                            }
                        }
                        _ = wait_shutdown_signal() => {
                            info!("shutdown signal received, stopping astmora-node");
                            stream_stop.store(true, Ordering::Relaxed);
                            let _ = std::fs::remove_file(&local_console_file);
                            teardown_runtime(runtime, active_router).await;
                            shutdown_now = true;
                            break;
                        }
                        _ = runtime.wait_disconnected() => {
                            warn!("control plane disconnected; scheduling reconnect");
                            let _ = std::fs::remove_file(&local_console_file);
                            teardown_runtime(runtime, active_router).await;
                            if started_at.elapsed() >= Duration::from_secs(15) {
                                backoff_secs = 1;
                            }
                            break;
                        }
                    }
                }
                if shutdown_now {
                    break;
                }
            }
            Err(e) => {
                warn!(
                    server = %saved.server_url,
                    retry_secs = backoff_secs,
                    "failed to connect to control plane: {e}"
                );
            }
        }

        tokio::select! {
            res = update_shutdown_rx.changed(), if !*update_shutdown_rx.borrow() => {
                if res.is_ok() && *update_shutdown_rx.borrow() {
                    info!("in-app self-update requested clean restart during reconnect wait");
                    stream_stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
            _ = wait_shutdown_signal() => {
                info!("shutdown signal received during reconnect wait");
                stream_stop.store(true, Ordering::Relaxed);
                break;
            }
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {
                backoff_secs = (backoff_secs * 2).min(30);
            }
        }
    }
    update_bg_task.abort();
    drop(tun_handle);
    Ok(())
}

/// How long a runtime's teardown may take before the supervisor goes on reconnecting without it.
const RUNTIME_TEARDOWN_DEADLINE: Duration = Duration::from_secs(30);

/// Stops `runtime` once the control plane dropped it or the user asked for a restart. Dropping an
/// exit deletes thousands of routes through `ip`, so that part runs off the async worker and under
/// a deadline: a cleanup that hangs must not keep the node offline forever. If the deadline passes,
/// the leftover thread may still finish late and remove the split routes of whichever runtime has
/// installed them since; that runtime's next reconcile puts them back.
async fn teardown_runtime(runtime: NodeRuntime, router: Option<Arc<TunRouter>>) {
    if let Some(router) = router {
        router.shutdown().await;
    }
    let cleanup = tokio::task::spawn_blocking(move || {
        runtime.detach_tun_router();
        runtime.shutdown();
    });
    match tokio::time::timeout(RUNTIME_TEARDOWN_DEADLINE, cleanup).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!("node runtime teardown panicked: {e}"),
        Err(_) => warn!(
            "node runtime teardown did not finish within {RUNTIME_TEARDOWN_DEADLINE:?}; reconnecting without it"
        ),
    }
}

fn build_sovereignty_policy(inbound: &str, allow_ai: bool) -> LocalSovereigntyPolicy {
    let inbound_mode = match inbound.to_ascii_lowercase().as_str() {
        "controller-only" | "controller_only" => InboundMode::ControllerOnly,
        "confirm" => InboundMode::Confirm,
        _ => InboundMode::Unattended,
    };
    LocalSovereigntyPolicy {
        inbound_mode,
        managed_only: true,
        allow_ai_agent: allow_ai,
        agent_virtual_only: false,
        allowed_caps: CapabilitySet::from_iter([
            Capability::Observe,
            Capability::Control,
            Capability::Exec,
            Capability::Ssh,
            Capability::Rdp,
            Capability::PortForward,
            Capability::Tun,
            Capability::ExitNode,
        ]),
        allowed_targets: None,
        allowed_actions: None,
    }
}

fn spawn_builtin_stream_host(
    stream_port: u16,
    no_stream: bool,
    stop: Arc<AtomicBool>,
) -> Option<u16> {
    if no_stream || stream_port == 0 {
        return None;
    }
    #[cfg(feature = "host-stream")]
    {
        let res = std::thread::Builder::new()
            .name("moralink-stream-host".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let bind_addr = std::env::var("ASTMORA_STREAM_BIND")
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "127.0.0.1".into());
                    info!(
                        port = stream_port,
                        bind = %bind_addr,
                        "starting built-in MoraLink real-time remote desktop host (lazy capture)"
                    );
                    let opts = stream_host::ServeOpts {
                        port: stream_port,
                        bind_addr,
                        lazy_capture: true,
                        fps: 60,
                        bitrate: 32_000_000,
                        parity: 8,
                        adaptive_bitrate: cfg!(any(windows, target_os = "linux")),
                        ..Default::default()
                    };
                    match stream_host::serve(opts, Some(Arc::clone(&stop))) {
                        Ok(()) => break,
                        Err(e) => {
                            warn!(
                                port = stream_port,
                                "built-in stream host exited ({e:#}); retrying in 5s"
                            );
                            for _ in 0..50 {
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                    }
                }
            });
        match res {
            Ok(_) => Some(stream_port),
            Err(e) => {
                warn!("failed to spawn built-in stream host thread: {e}");
                None
            }
        }
    }
    #[cfg(not(feature = "host-stream"))]
    {
        let _ = (stream_port, stop);
        None
    }
}

fn overlay_prefix_len(overlay_cidr: &str) -> u8 {
    astmora_tun::parse_overlay_cidr(overlay_cidr)
        .map(|c| c.prefix_len)
        .unwrap_or(24)
}

fn open_and_configure_os_tun(
    if_name: &str,
    vip: Ipv4Addr,
    prefix_len: u8,
    mtu: u16,
) -> Result<Arc<dyn TunDevice>, Box<dyn std::error::Error>> {
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    {
        let dev = astmora_tun::FdTunDevice::open_linux(if_name, mtu)?;
        astmora_tun::configure_linux_tun(if_name, vip, prefix_len, mtu)?;
        Ok(Arc::new(dev))
    }
    #[cfg(target_os = "windows")]
    {
        let dev = astmora_tun::WintunDevice::open_windows(if_name, mtu)?;
        astmora_tun::configure_windows_tun(if_name, vip, prefix_len, mtu)?;
        Ok(Arc::new(dev))
    }
    #[cfg(not(any(all(target_os = "linux", not(target_env = "ohos")), target_os = "windows")))]
    {
        let _ = (if_name, vip, prefix_len, mtu);
        Err("OS TUN mounting is only supported on Linux and Windows in astmora-node".into())
    }
}

fn reconfigure_os_tun(
    if_name: &str,
    vip: Ipv4Addr,
    prefix_len: u8,
    mtu: u16,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    {
        astmora_tun::configure_linux_tun(if_name, vip, prefix_len, mtu)?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        astmora_tun::configure_windows_tun(if_name, vip, prefix_len, mtu)?;
        Ok(())
    }
    #[cfg(not(any(all(target_os = "linux", not(target_env = "ohos")), target_os = "windows")))]
    {
        let _ = (if_name, vip, prefix_len, mtu);
        Ok(())
    }
}

async fn wait_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn current_platform() -> Platform {
    if cfg!(target_env = "ohos") {
        Platform::Harmonyos
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Macos
    } else if cfg!(target_os = "android") {
        Platform::Android
    } else {
        Platform::Linux
    }
}
