//! `astmora-server`: Single-binary personal Server (`all` | `control` | `relay` | `init`).

use astmora_control_proto::{AccessKeyKind, DEFAULT_RELAY_BIND, DEFAULT_SERVER_BIND};
use astmora_control_server::{
    ClusterConfig, ControlEngine, ControlStore, GatewayListenerConfig, RunningServer,
};
use astmora_identity::{Capability, Ed25519PublicKey};
use astmora_p2p::RelayServer;
use clap::{Parser, Subcommand};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::info;

#[derive(Parser, Debug)]
#[command(
    name = "moralink-server",
    about = "MoraLink Server (Auth + Cloud Data + Control Plane API + Stateless Zero-Knowledge Relay)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Initialize database, owner account, initial personal access key, and node join key.
    Init {
        #[arg(long, default_value = "astmora-server.db")]
        db: PathBuf,
        #[arg(long, default_value = "personal.astmora.local")]
        domain: String,
        /// Overlay IPv4 CIDR allocated to nodes (default: `10.123.45.0/24`).
        #[arg(long, env = "ASTMORA_OVERLAY_CIDR")]
        overlay_cidr: Option<String>,
        #[arg(long)]
        user: String,
        #[arg(long)]
        password: String,
    },
    /// Run unified Server (Control Plane + Built-in Stateless UDP Relay + Console; supports HA cluster).
    All {
        /// Unified HTTP/WebSocket Service & Web Console listen address (default: `0.0.0.0:16888`).
        #[arg(long, default_value = DEFAULT_SERVER_BIND)]
        listen: SocketAddr,
        /// Optional extra Web Console HTTP listen alias (by default `--listen` already serves the Web Console).
        #[arg(long, env = "ASTMORA_CONSOLE_LISTEN")]
        console_listen: Option<SocketAddr>,
        /// Optional upstream `moralink-console web` URL to proxy Web UI assets (e.g. `http://127.0.0.1:16890`).
        #[arg(long, env = "MORALINK_CONSOLE_UPSTREAM")]
        console_upstream: Option<String>,
        /// Optional legacy compatibility HTTP/WS listen address(es) (does not override advertised `console_port` or `service_port`).
        #[arg(long = "compat-listen", env = "ASTMORA_COMPAT_LISTEN")]
        compat_listen: Vec<SocketAddr>,
        /// Mesh Port 1: Built-in stateless UDP Relay & STUN listen address (default: `0.0.0.0:16880`).
        #[arg(long, default_value = DEFAULT_RELAY_BIND)]
        relay_listen: SocketAddr,
        /// Publicly reachable built-in relay address(es) advertised to nodes (auto-derived from `--cluster-server` when omitted).
        #[arg(long = "relay-advertise")]
        relay_advertise: Vec<SocketAddr>,
        #[arg(long, default_value = "astmora-server.db")]
        db: PathBuf,
        #[arg(long, default_value = "personal.astmora.local")]
        domain: String,
        /// Overlay IPv4 CIDR allocated to nodes (e.g. `10.123.45.0/24`; persists in server_meta).
        #[arg(long, env = "ASTMORA_OVERLAY_CIDR")]
        overlay_cidr: Option<String>,
        /// This server's canonical HTTP URL in the cluster (e.g. `https://link.example.com:16888`).
        #[arg(long)]
        self_url: Option<String>,
        /// Priority-ordered Server HTTP URLs forming an HA cluster (first = primary, others = hot standby; all serve relay).
        #[arg(long = "cluster-server")]
        cluster_servers: Vec<String>,
        /// Shared cluster secret authenticating peer status probes & SQLite hot-sync snapshots.
        #[arg(long, env = "ASTMORA_CLUSTER_SECRET")]
        cluster_secret: Option<String>,
        /// Consecutive 3s missed probes before standby auto-promotes to Active (default: 4 = ~12s).
        #[arg(long, default_value_t = 4)]
        cluster_failover_threshold: u32,
        /// Enable embedded NPM-style Lightweight Gateway listeners on startup.
        #[arg(long, env = "ASTMORA_GATEWAY_ENABLE")]
        gateway_enable: bool,
        /// HTTP reverse proxy listen address (e.g. `0.0.0.0:80`). Setting this implies `--gateway-enable`.
        #[arg(long, env = "ASTMORA_GATEWAY_HTTP")]
        gateway_http: Option<String>,
        /// HTTPS reverse proxy listen address (e.g. `0.0.0.0:443`). Setting this implies `--gateway-enable`.
        #[arg(long, env = "ASTMORA_GATEWAY_HTTPS")]
        gateway_https: Option<String>,
    },
    /// Run Control Plane HTTP/WS only (pair with external stateless relay nodes).
    Control {
        /// Unified HTTP/WebSocket Service & Web Console listen address (default: `0.0.0.0:16888`).
        #[arg(long, default_value = DEFAULT_SERVER_BIND)]
        listen: SocketAddr,
        /// Optional extra Web Console HTTP listen alias (by default `--listen` already serves the Web Console).
        #[arg(long, env = "ASTMORA_CONSOLE_LISTEN")]
        console_listen: Option<SocketAddr>,
        /// Optional upstream `moralink-console web` URL to proxy Web UI assets (e.g. `http://127.0.0.1:16890`).
        #[arg(long, env = "MORALINK_CONSOLE_UPSTREAM")]
        console_upstream: Option<String>,
        /// Optional legacy compatibility HTTP/WS listen address(es) (does not override advertised `console_port` or `service_port`).
        #[arg(long = "compat-listen", env = "ASTMORA_COMPAT_LISTEN")]
        compat_listen: Vec<SocketAddr>,
        #[arg(long = "relay-advertise")]
        relay_advertise: Vec<SocketAddr>,
        #[arg(long, default_value = "astmora-server.db")]
        db: PathBuf,
        #[arg(long, default_value = "personal.astmora.local")]
        domain: String,
        /// Overlay IPv4 CIDR allocated to nodes (e.g. `10.123.45.0/24`; persists in server_meta).
        #[arg(long, env = "ASTMORA_OVERLAY_CIDR")]
        overlay_cidr: Option<String>,
        /// Enable embedded NPM-style Lightweight Gateway listeners on startup.
        #[arg(long, env = "ASTMORA_GATEWAY_ENABLE")]
        gateway_enable: bool,
        /// HTTP reverse proxy listen address (e.g. `0.0.0.0:80`). Setting this implies `--gateway-enable`.
        #[arg(long, env = "ASTMORA_GATEWAY_HTTP")]
        gateway_http: Option<String>,
        /// HTTPS reverse proxy listen address (e.g. `0.0.0.0:443`). Setting this implies `--gateway-enable`.
        #[arg(long, env = "ASTMORA_GATEWAY_HTTPS")]
        gateway_https: Option<String>,
    },
    /// Run pure stateless zero-knowledge UDP Relay node (needs no database).
    Relay {
        #[arg(long, default_value = DEFAULT_RELAY_BIND)]
        listen: SocketAddr,
        #[arg(long)]
        domain: String,
        #[arg(long)]
        server_root_pubkey: String,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    match cli.cmd {
        Command::Init {
            db,
            domain,
            overlay_cidr,
            user,
            password,
        } => {
            let store =
                ControlStore::open_with_overlay_cidr(&db, domain, overlay_cidr.as_deref())?;
            let engine = ControlEngine::new(store);
            let (account, login) = engine.bootstrap_owner(&user, &password, now)?;
            let (_, join_key) = engine.create_access_key(
                AccessKeyKind::Join,
                &account.id,
                "initial-join",
                None,
                None,
                &Capability::all(),
                Some(32),
                None,
                now,
            )?;
            println!("Initialized Astmora Link personal server:");
            println!("  db:                 {}", db.display());
            println!("  domain_id:          {}", login.domain_id);
            println!("  overlay_cidr:       {}", engine.overlay_cidr());
            println!("  server_root_pubkey: {}", login.server_root_pubkey.to_base64());
            println!("  owner_username:     {}", login.username);
            println!("  personal_key:       {}", login.access_key);
            println!("  node_join_key:      {}", join_key);
        }
        Command::All {
            listen,
            console_listen,
            console_upstream,
            compat_listen,
            relay_listen,
            mut relay_advertise,
            db,
            domain,
            overlay_cidr,
            self_url,
            cluster_servers,
            cluster_secret,
            cluster_failover_threshold,
            gateway_enable,
            gateway_http,
            gateway_https,
        } => {
            // Unified Server = Built-in Relay: derive each cluster server's UDP relay endpoint
            // automatically when `--relay-advertise` was not explicitly overridden.
            if relay_advertise.is_empty() && !cluster_servers.is_empty() {
                for url in &cluster_servers {
                    if let Some(addr) = derive_relay_addr_from_server_url(url, relay_listen.port())
                        && !relay_advertise.contains(&addr)
                    {
                        relay_advertise.push(addr);
                    }
                }
            }
            let cluster_cfg = if cluster_servers.len() > 1 {
                let canonical_self = self_url.unwrap_or_else(|| cluster_servers[0].clone());
                let secret = cluster_secret.unwrap_or_default();
                if secret.trim().is_empty() {
                    return Err(
                        "multi-server cluster requires `--cluster-secret` (or ASTMORA_CLUSTER_SECRET)"
                            .into(),
                    );
                }
                Some(ClusterConfig {
                    self_url: canonical_self,
                    server_urls: cluster_servers,
                    cluster_secret: secret,
                    failover_threshold: cluster_failover_threshold,
                    probe_interval_secs: 3,
                })
            } else {
                None
            };
            let gateway_override =
                build_gateway_cli_override(gateway_enable, gateway_http, gateway_https);
            let store =
                ControlStore::open_with_overlay_cidr(&db, domain, overlay_cidr.as_deref())?;
            let active_overlay = store.overlay_cidr().to_string();
            let engine = ControlEngine::new(store);
            let server = RunningServer::start_with_cluster_gateway_and_compat(
                listen,
                console_listen,
                compat_listen,
                Some(relay_listen),
                relay_advertise,
                engine,
                cluster_cfg,
                gateway_override,
            )
            .await?;
            server.hub.set_console_upstream(console_upstream.clone());
            info!(
                http = %server.http_addr,
                console = ?server.console_addr,
                console_upstream = ?console_upstream,
                relay = ?server.relay_addr,
                overlay_cidr = %active_overlay,
                role = server.hub.cluster().role().as_str(),
                "moralink-server unified running; press Ctrl+C or SIGTERM to stop"
            );
            wait_shutdown_signal().await;
            server.shutdown();
        }
        Command::Control {
            listen,
            console_listen,
            console_upstream,
            compat_listen,
            relay_advertise,
            db,
            domain,
            overlay_cidr,
            gateway_enable,
            gateway_http,
            gateway_https,
        } => {
            let gateway_override =
                build_gateway_cli_override(gateway_enable, gateway_http, gateway_https);
            let store =
                ControlStore::open_with_overlay_cidr(&db, domain, overlay_cidr.as_deref())?;
            let active_overlay = store.overlay_cidr().to_string();
            let engine = ControlEngine::new(store);
            let server = RunningServer::start_with_cluster_gateway_and_compat(
                listen,
                console_listen,
                compat_listen,
                None,
                relay_advertise,
                engine,
                None,
                gateway_override,
            )
            .await?;
            server.hub.set_console_upstream(console_upstream.clone());
            info!(
                http = %server.http_addr,
                console = ?server.console_addr,
                console_upstream = ?console_upstream,
                overlay_cidr = %active_overlay,
                "moralink-server control running; press Ctrl+C or SIGTERM to stop"
            );
            wait_shutdown_signal().await;
            server.shutdown();
        }
        Command::Relay {
            listen,
            domain,
            server_root_pubkey,
        } => {
            let root_pub = Ed25519PublicKey::from_base64(&server_root_pubkey)?;
            let relay = RelayServer::bind(listen, domain, root_pub).await?;
            info!(addr = %relay.local_addr(), "stateless relay running; press Ctrl+C or SIGTERM to stop");
            wait_shutdown_signal().await;
            relay.shutdown();
        }
    }

    Ok(())
}

fn build_gateway_cli_override(
    enable: bool,
    http: Option<String>,
    https: Option<String>,
) -> Option<GatewayListenerConfig> {
    if !enable && http.is_none() && https.is_none() {
        return None;
    }
    Some(GatewayListenerConfig {
        enabled: true,
        http_bind: http.unwrap_or_else(|| "0.0.0.0:80".to_owned()),
        https_bind: https.unwrap_or_else(|| "0.0.0.0:443".to_owned()),
    })
}

fn derive_relay_addr_from_server_url(url: &str, relay_port: u16) -> Option<SocketAddr> {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next()?;
    // Handle IPv6 `[::1]:16888` or IPv4 `1.2.3.4:16888` / `1.2.3.4`.
    let host = if authority.starts_with('[') {
        authority.split(']').next()?.trim_start_matches('[')
    } else {
        authority.split(':').next()?
    };
    let ip: IpAddr = host.parse().ok()?;
    Some(SocketAddr::new(ip, relay_port))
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
