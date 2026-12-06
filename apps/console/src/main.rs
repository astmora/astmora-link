#![cfg_attr(
    all(
        target_os = "windows",
        any(feature = "viewer", feature = "desktop-window")
    ),
    windows_subsystem = "windows"
)]
//! `moralink-console`: Dedicated MoraLink Control Console (`web` | `gui` | `window` | `viewer`).
//!
//! Sole binary in the desktop/server stack that embeds `web/dist` and hosts the native `winit`/`wgpu`
//! native GPU floating window viewer and native WebView2 desktop shell — cleanly decoupled from
//! `moralink-server` (Auth/Data/Relay) and `moralink-node` (Mesh/TUN/Being-Controlled Host).

#[cfg(all(target_os = "windows", feature = "desktop-window"))]
mod win_window;

use astmora_identity::load_or_create_identity;
use astmora_node_core::{
    SupervisorCmd, UnifiedDesktopState, append_viewer_diagnostic_log, build_unified_desktop_router,
    default_unified_state_dir, serve_web_console_index, serve_web_console_path,
};
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tracing::{info, warn};

const DEFAULT_CONSOLE_BIND: &str = "127.0.0.1:16889";

#[derive(Parser, Debug)]
#[command(
    name = "moralink-console",
    about = "MoraLink Control Console (Web UI server, Desktop GUI launcher, and Native GPU Viewer)"
)]
struct Cli {
    /// Unified state directory (used to auto-discover local `moralink-node` via `local_console.json`).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Serve the embedded Web Console UI (`web/dist`) and proxy API/WS traffic to `moralink-node` or `moralink-server`.
    Web {
        /// HTTP listen address for the Web Console (e.g. `127.0.0.1:16889` locally or `127.0.0.1:16890` behind `moralink-server`).
        #[arg(long, env = "MORALINK_CONSOLE_BIND", default_value = DEFAULT_CONSOLE_BIND)]
        bind: SocketAddr,
        /// Remote `moralink-server` HTTP URL (e.g. `http://127.0.0.1:16888` or `https://link.example.com`).
        #[arg(long, env = "MORALINK_SERVER")]
        server: Option<String>,
        /// Local `moralink-node` loopback API URL (e.g. `http://127.0.0.1:16887`). When omitted and `--server` is unset, auto-discovers `local_console.json`.
        #[arg(long, env = "MORALINK_NODE_API")]
        node_api: Option<String>,
        /// Optional explicit bearer token for `--node-api` (auto-read from `local_console.json` when omitted).
        #[arg(long, env = "MORALINK_NODE_TOKEN")]
        node_token: Option<String>,
        /// Automatically open the Web Console URL in a desktop app window / browser after startup.
        #[arg(long, default_value_t = false)]
        open: bool,
    },
    /// Launch Desktop GUI mode (starts local Web Console and opens a dedicated desktop browser app window).
    Gui {
        #[arg(long, env = "MORALINK_CONSOLE_BIND", default_value = DEFAULT_CONSOLE_BIND)]
        bind: SocketAddr,
        #[arg(long, env = "MORALINK_SERVER")]
        server: Option<String>,
        #[arg(long, env = "MORALINK_NODE_API")]
        node_api: Option<String>,
        #[arg(long, env = "MORALINK_NODE_TOKEN")]
        node_token: Option<String>,
        /// Do not immediately open a desktop browser window on startup.
        #[arg(long, default_value_t = false)]
        no_open: bool,
    },
    /// Open MoraLink's native frameless desktop WebView window pointing at the local Web Console URL.
    Window {
        /// Console URL to load inside the native desktop window.
        #[arg(long, default_value = "http://127.0.0.1:16889")]
        url: String,
        /// Initial OS window title (used for taskbar & Alt+Tab tooltip).
        #[arg(long, default_value = "MoraLink")]
        title: String,
        /// Initial logical window width.
        #[arg(long, default_value_t = 1320)]
        width: i32,
        /// Initial logical window height.
        #[arg(long, default_value_t = 840)]
        height: i32,
        /// Do not fall back to Edge/Chrome `--app=` if native WebView2 initialization fails.
        #[arg(long, default_value_t = false)]
        no_fallback: bool,
    },
    /// Open MoraLink's native `winit`/`wgpu` GPU floating remote viewer window.
    Viewer {
        /// Remote node streaming address (e.g. `10.123.45.5:16890` or `127.0.0.1:49152`).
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
}

#[derive(Deserialize)]
struct LocalConsoleFile {
    url: String,
    token: String,
}

struct ConsoleProxyState {
    server_url: Option<String>,
    explicit_node_api: Option<String>,
    explicit_node_token: Option<String>,
    state_dir: PathBuf,
    http: reqwest::Client,
    loopback_http: reqwest::Client,
}

impl ConsoleProxyState {
    fn client_for(&self, base: &str) -> &reqwest::Client {
        let lower = base.trim().to_ascii_lowercase();
        if lower.starts_with("http://127.0.0.1")
            || lower.starts_with("http://localhost")
            || lower.starts_with("http://[::1]")
            || lower.starts_with("https://127.0.0.1")
            || lower.starts_with("https://localhost")
            || lower.starts_with("https://[::1]")
        {
            &self.loopback_http
        } else {
            &self.http
        }
    }

    fn resolve_local_node(&self) -> Option<(String, Option<String>)> {
        let from_file = read_local_console_file(&self.state_dir);
        if let Some(ref explicit) = self.explicit_node_api {
            let base = explicit.trim().trim_end_matches('/').to_string();
            if base.is_empty() {
                return None;
            }
            let tok = self
                .explicit_node_token
                .clone()
                .or_else(|| from_file.map(|f| f.token));
            return Some((base, tok));
        }
        // In pure cloud server mode (`--server` explicitly provided without `--node-api`),
        // never auto-attach to an arbitrary node's loopback console file.
        if self.server_url.is_some() {
            return None;
        }
        from_file.map(|f| (f.url.trim_end_matches('/').to_string(), Some(f.token)))
    }

    fn resolve_api_upstream(&self) -> Option<String> {
        self.resolve_local_node()
            .map(|(url, _)| url)
            .or_else(|| self.server_url.clone())
    }
}

fn read_local_console_file(state_dir: &FsPath) -> Option<LocalConsoleFile> {
    #[allow(unused_mut)]
    let mut candidates = vec![state_dir.join("local_console.json")];
    #[cfg(not(windows))]
    if let Ok(home) = std::env::var("HOME") {
        let legacy = PathBuf::from(home).join(".local/share/astmora-link/node/local_console.json");
        if !candidates.contains(&legacy) {
            candidates.push(legacy);
        }
    }
    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(parsed) = serde_json::from_slice::<LocalConsoleFile>(&bytes)
            && !parsed.url.trim().is_empty()
        {
            return Some(parsed);
        }
    }
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let state_dir = cli.state_dir.unwrap_or_else(default_unified_state_dir);
    let cmd = cli.cmd.unwrap_or(Command::Gui {
        bind: DEFAULT_CONSOLE_BIND.parse().unwrap(),
        server: std::env::var("MORALINK_SERVER").ok(),
        node_api: std::env::var("MORALINK_NODE_API").ok(),
        node_token: std::env::var("MORALINK_NODE_TOKEN").ok(),
        no_open: false,
    });

    // Native GPU viewer MUST run its `winit` event loop directly on the OS main thread.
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
        let interactive_dialog = !headless && duration_sec == 0;
        let pid = std::process::id();
        let panic_state_dir = state_dir.clone();
        let panic_target = host_addr.clone();
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_string());
            let log_path = append_viewer_diagnostic_log(
                &panic_state_dir,
                &format!("[PANIC] pid={pid} target={panic_target} loc={loc} msg={msg}"),
            );
            prev_hook(info);
            let _ = (&log_path, interactive_dialog);
            #[cfg(target_os = "windows")]
            if interactive_dialog {
                show_windows_viewer_error_dialog(
                    "MoraLink 远程窗口异常退出",
                    &format!(
                        "远程控制窗口发生异常并退出：\n\n{msg}\n\n日志文件：\n{}",
                        log_path.display()
                    ),
                );
            }
        }));
        append_viewer_diagnostic_log(
            &state_dir,
            &format!(
                "[START] pid={pid} target={host_addr} fps={fps} bitrate={bitrate} vmode={virtual_display_mode} vcount={virtual_displays:?} auto_res={auto_resolution} sw={sw} gpu_decode={gpu_decode} audio={audio_mode}"
            ),
        );
        match run_viewer(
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
        ) {
            Ok(()) => {
                append_viewer_diagnostic_log(
                    &state_dir,
                    &format!("[EXIT] pid={pid} target={host_addr} ok"),
                );
                return Ok(());
            }
            Err(err) => {
                let err_str = err.to_string();
                let log_path = append_viewer_diagnostic_log(
                    &state_dir,
                    &format!("[ERROR] pid={pid} target={host_addr} err={err_str}"),
                );
                eprintln!("MoraLink 远程窗口退出: {err_str}");
                let _ = (&log_path, interactive_dialog);
                #[cfg(target_os = "windows")]
                if interactive_dialog {
                    show_windows_viewer_error_dialog(
                        "MoraLink 远程窗口异常退出",
                        &format!(
                            "远程桌面连接中断或启动失败：\n\n{err_str}\n\n日志文件：\n{}",
                            log_path.display()
                        ),
                    );
                }
                return Err(err);
            }
        }
    }

    if let Command::Window {
        url,
        title,
        width,
        height,
        no_fallback,
    } = cmd
    {
        #[cfg(all(target_os = "windows", feature = "desktop-window"))]
        {
            return win_window::run_native_window(
                &url,
                &title,
                width,
                height,
                &state_dir,
                !no_fallback,
            );
        }
        #[cfg(not(all(target_os = "windows", feature = "desktop-window")))]
        {
            let _ = (title, width, height, no_fallback);
            open_desktop_browser_app(&url, &state_dir);
            return Ok(());
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        match cmd {
            Command::Web {
                bind,
                server,
                node_api,
                node_token,
                open,
            } => run_web_console(bind, server, node_api, node_token, state_dir, open).await,
            Command::Gui {
                bind,
                server,
                node_api,
                node_token,
                no_open,
            } => run_web_console(bind, server, node_api, node_token, state_dir, !no_open).await,
            Command::Viewer { .. } | Command::Window { .. } => unreachable!(),
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_viewer(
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
    #[cfg(feature = "viewer")]
    {
        let vmode = match virtual_display_mode.trim().to_ascii_lowercase().as_str() {
            "exclusive" => session::control::VirtualDisplayMode::Exclusive,
            "extend" => session::control::VirtualDisplayMode::Extend,
            _ => session::control::VirtualDisplayMode::Off,
        };
        let amode = match audio_mode.trim().to_ascii_lowercase().as_str() {
            "host" => session::control::AudioMode::Host,
            "both" => session::control::AudioMode::Both,
            _ => session::control::AudioMode::Viewer,
        };
        let effective_sw = !headless && (sw || !gpu_decode);
        let opts = stream_viewer::ViewerOpts {
            fps,
            bitrate,
            parity,
            display,
            auto_resolution,
            virtual_display_mode: vmode,
            virtual_displays: virtual_displays.map(|n| n.clamp(1, 4)),
            audio_mode: amode,
            window_title: Some(window_title.unwrap_or_else(|| format!("MoraLink · {host_addr}"))),
            sw: effective_sw,
            gpu_decode: !headless && gpu_decode,
            fullscreen,
            headless,
            duration_sec,
            json: json.unwrap_or_default(),
            warmup_frames,
            ..Default::default()
        };
        stream_viewer::run_viewer(host_addr, opts).map_err(|e| format!("{e:#}").into())
    }
    #[cfg(not(feature = "viewer"))]
    {
        let _ = (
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
        );
        Err("this moralink-console binary was built headless (without the `viewer` feature)".into())
    }
}

#[cfg(target_os = "windows")]
fn show_windows_viewer_error_dialog(title: &str, body: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;
    const MB_TOPMOST: u32 = 0x0004_0000;
    let text_w: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            std::ptr::null_mut(),
            text_w.as_ptr(),
            title_w.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

async fn probe_local_node_alive(http: &reqwest::Client, base_url: &str) -> bool {
    let ping_url = format!("{}/api/local/ping", base_url.trim_end_matches('/'));
    matches!(
        http.get(&ping_url)
            .timeout(Duration::from_millis(400))
            .send()
            .await,
        Ok(resp) if resp.status().is_success()
    )
}

async fn run_web_console(
    bind: SocketAddr,
    server: Option<String>,
    node_api: Option<String>,
    node_token: Option<String>,
    state_dir: PathBuf,
    open_browser: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let server_url = server
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());
    let explicit_node_api = node_api
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());
    let explicit_node_token = node_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(15))
        .build()?;
    let loopback_http = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(15))
        .build()?;

    let listener = TcpListener::bind(bind).await?;
    let bound = listener.local_addr()?;

    // Mode selection:
    //   1. Cloud Stateless Web Console: `--server` provided without `--node-api`.
    //      NEVER reads personal `profile.json`/`desktop.json`/`local_console.json`.
    //   2. Local Node Companion Proxy: `--node-api` provided OR live `local_console.json` responding.
    //      Proxies all `/api/local/*`, `/api/v1/*`, `/ws/local/*`, `/ws/v1/*`, `/internal/ws/*` to
    //      local `moralink-node` (which shares `desktop.json` + `profile.json` with `linkctl`).
    //   3. Pure Controller Standalone: neither `--server` nor running local `moralink-node`.
    //      Hosts `UnifiedDesktopState` in controller-only mode (no `NodeRuntime`, never joins/hosts),
    //      directly sharing `desktop.json` & `profile.json` with `linkctl`!
    let live_discovered_node = if server_url.is_none() && explicit_node_api.is_none() {
        if let Some(local_file) = read_local_console_file(&state_dir) {
            if probe_local_node_alive(&loopback_http, &local_file.url).await {
                Some(local_file)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let (router, mode_name, standalone_state) =
        if server_url.is_none() && explicit_node_api.is_none() && live_discovered_node.is_none() {
            std::fs::create_dir_all(&state_dir)?;
            let id_path = state_dir.join("identity.key");
            let loaded = load_or_create_identity(&id_path, None)?;
            let keys = Arc::new(loaded.keypair);
            let (supervisor_tx, mut supervisor_rx) =
                tokio::sync::mpsc::unbounded_channel::<SupervisorCmd>();
            // Drain supervisor signals cleanly without ever starting a local NodeRuntime.
            tokio::spawn(async move {
                while supervisor_rx.recv().await.is_some() {}
            });
            let desktop_state = UnifiedDesktopState::new(
                state_dir.clone(),
                keys,
                bound.port(),
                None,
                cfg!(feature = "viewer"),
                supervisor_tx,
                None,
            );
            let _acp_reaper = desktop_state.acp_chat.spawn_idle_reaper();
            let health_router = Router::new()
                .route("/__ui/index.html", get(handle_raw_index))
                .route(
                    "/api/console/health",
                    get(|| async move {
                        Json(json!({
                            "ok": true,
                            "service": "moralink-console",
                            "role": "console",
                            "mode": "controller",
                            "web_console": true,
                            "viewer_builtin": cfg!(feature = "viewer"),
                            "shared_state_dir": true,
                        }))
                    }),
                );
            let router = build_unified_desktop_router(desktop_state.clone()).merge(health_router);
            (router, "controller", Some(desktop_state))
        } else {
            let mode = if server_url.is_some() && explicit_node_api.is_none() {
                "cloud"
            } else {
                "local-node"
            };
            let st = Arc::new(ConsoleProxyState {
                server_url: server_url.clone(),
                explicit_node_api: explicit_node_api.clone(),
                explicit_node_token,
                state_dir: state_dir.clone(),
                http,
                loopback_http,
            });
            (build_console_router(st), mode, None)
        };

    info!(
        %bound,
        mode = mode_name,
        server = ?server_url,
        node_api = ?explicit_node_api,
        state_dir = %state_dir.display(),
        viewer_builtin = cfg!(feature = "viewer"),
        "moralink-console web running; press Ctrl+C or SIGTERM to stop"
    );

    if open_browser {
        let url = format!("http://{bound}");
        open_desktop_browser_app(&url, &state_dir);
    }

    use axum::serve::ListenerExt as _;
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    axum::serve(listener, router)
        .with_graceful_shutdown(wait_shutdown_signal())
        .await?;
    if let Some(st) = standalone_state {
        st.acp_chat.shutdown().await;
    }
    Ok(())
}

fn build_console_router(st: Arc<ConsoleProxyState>) -> Router {
    Router::new()
        .route("/", get(handle_index))
        .route("/__ui/index.html", get(handle_raw_index))
        .route("/favicon.svg", get(handle_favicon))
        .route("/favicon.ico", get(handle_favicon_ico))
        .route("/manifest.webmanifest", get(handle_manifest))
        .route("/assets/{*path}", get(handle_asset))
        .route("/api/console/health", get(handle_console_health))
        .route(
            "/api/local/{*path}",
            any(proxy_local_api).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/{*path}",
            any(proxy_v1_api).layer(DefaultBodyLimit::disable()),
        )
        .route("/ws/local/{*path}", get(proxy_ws_local))
        .route("/ws/v1/{*path}", get(proxy_ws_v1))
        .route("/internal/ws/{*path}", get(proxy_ws_internal))
        .with_state(st)
}

async fn handle_console_health(State(st): State<Arc<ConsoleProxyState>>) -> impl IntoResponse {
    let local_node = st.resolve_local_node().map(|(u, _)| u);
    let mode = if local_node.is_some() {
        "local-node"
    } else {
        "cloud"
    };
    Json(json!({
        "ok": true,
        "service": "moralink-console",
        "role": "console",
        "mode": mode,
        "web_console": true,
        "viewer_builtin": cfg!(feature = "viewer"),
        "server_url": st.server_url,
        "node_api": local_node,
    }))
}

async fn handle_index(State(st): State<Arc<ConsoleProxyState>>) -> Response {
    if let Some((_, Some(token))) = st.resolve_local_node() {
        let token_json = serde_json::to_string(&token).unwrap_or_else(|_| "\"\"".into());
        serve_web_console_index(Some(&format!(
            "window.__MORALINK_LOCAL_TOKEN__={token_json};window.__MORALINK_DESKTOP_UNIFIED__=true;"
        )))
    } else {
        serve_web_console_index(None)
    }
}

async fn handle_raw_index() -> Response {
    serve_web_console_index(None)
}

async fn handle_favicon(headers: HeaderMap) -> Response {
    serve_web_console_path("favicon.svg", &headers, "public, max-age=86400")
}

async fn handle_favicon_ico(headers: HeaderMap) -> Response {
    serve_web_console_path("favicon.ico", &headers, "public, max-age=86400")
}

async fn handle_manifest(headers: HeaderMap) -> Response {
    serve_web_console_path("manifest.webmanifest", &headers, "public, max-age=86400")
}

async fn handle_asset(Path(path): Path<String>, headers: HeaderMap) -> Response {
    if path.contains("..") || path.contains('\\') || path.contains('?') || path.contains('#') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    serve_web_console_path(
        &format!("assets/{path}"),
        &headers,
        "public, max-age=31536000, immutable",
    )
}

async fn proxy_local_api(
    State(st): State<Arc<ConsoleProxyState>>,
    Path(path): Path<String>,
    req: Request,
) -> Response {
    let Some((node_base, _)) = st.resolve_local_node() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "local moralink-node is not running",
            })),
        )
            .into_response();
    };
    proxy_http_request(st.client_for(&node_base), &node_base, &format!("/api/local/{path}"), req).await
}

async fn proxy_v1_api(
    State(st): State<Arc<ConsoleProxyState>>,
    Path(path): Path<String>,
    req: Request,
) -> Response {
    let Some(base) = st.resolve_api_upstream() else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "error": "no upstream moralink-server or local moralink-node configured",
            })),
        )
            .into_response();
    };
    proxy_http_request(st.client_for(&base), &base, &format!("/api/v1/{path}"), req).await
}

async fn proxy_http_request(
    client: &reqwest::Client,
    upstream_base: &str,
    path: &str,
    req: Request,
) -> Response {
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let url = format!("{upstream_base}{path}{query}");
    let axum_method = req.method().clone();
    let method = reqwest::Method::from_bytes(axum_method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let headers = req.headers().clone();

    let mut rb = client.request(method, &url);
    for (k, v) in &headers {
        let name = k.as_str().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "host" | "connection" | "transfer-encoding" | "upgrade"
        ) {
            continue;
        }
        if let Ok(s) = v.to_str() {
            rb = rb.header(k.as_str(), s);
        }
    }
    if !matches!(axum_method, axum::http::Method::GET | axum::http::Method::HEAD) {
        let has_zero_len = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            == Some("0");
        if !has_zero_len {
            rb = rb.body(reqwest::Body::wrap_stream(req.into_body().into_data_stream()));
        }
    }

    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(%url, err = %e, "console HTTP proxy error");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("upstream unreachable: {e}") })),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out_headers = HeaderMap::new();
    for (k, v) in resp.headers() {
        let name = k.as_str().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "connection" | "content-length" | "transfer-encoding" | "keep-alive"
        ) {
            continue;
        }
        if let (Ok(hk), Ok(hv)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            out_headers.append(hk, hv);
        }
    }
    let body = Body::from_stream(resp.bytes_stream());
    (status, out_headers, body).into_response()
}

fn http_to_ws_base(base: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        format!("ws://{trimmed}")
    }
}

async fn proxy_ws_local(
    State(st): State<Arc<ConsoleProxyState>>,
    Path(path): Path<String>,
    ws: WebSocketUpgrade,
    req: Request,
) -> Response {
    let Some((base, _)) = st.resolve_local_node() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    upgrade_ws_proxy(ws, &base, &format!("/ws/local/{path}"), req)
}

async fn proxy_ws_v1(
    State(st): State<Arc<ConsoleProxyState>>,
    Path(path): Path<String>,
    ws: WebSocketUpgrade,
    req: Request,
) -> Response {
    let Some(base) = st.resolve_api_upstream() else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    upgrade_ws_proxy(ws, &base, &format!("/ws/v1/{path}"), req)
}

async fn proxy_ws_internal(
    State(st): State<Arc<ConsoleProxyState>>,
    Path(path): Path<String>,
    ws: WebSocketUpgrade,
    req: Request,
) -> Response {
    let Some((base, _)) = st.resolve_local_node() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    upgrade_ws_proxy(ws, &base, &format!("/internal/ws/{path}"), req)
}

fn upgrade_ws_proxy(
    ws: WebSocketUpgrade,
    upstream_base: &str,
    path: &str,
    req: Request,
) -> Response {
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let ws_url = format!("{}{path}{query}", http_to_ws_base(upstream_base));
    let auth_hdr = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let cookie_hdr = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    ws.on_upgrade(move |client_ws| async move {
        if let Err(e) = bridge_ws(client_ws, &ws_url, auth_hdr, cookie_hdr).await {
            warn!(%ws_url, err = %e, "console WebSocket bridge ended with error");
        }
    })
}

async fn bridge_ws(
    client_ws: WebSocket,
    upstream_url: &str,
    auth_hdr: Option<String>,
    cookie_hdr: Option<String>,
) -> Result<(), String> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut req = upstream_url
        .into_client_request()
        .map_err(|e| format!("invalid ws url: {e}"))?;
    if let Some(auth) = auth_hdr
        && let Ok(hv) = HeaderValue::from_str(&auth)
    {
        req.headers_mut().insert(header::AUTHORIZATION, hv);
    }
    if let Some(cookie) = cookie_hdr
        && let Ok(hv) = HeaderValue::from_str(&cookie)
    {
        req.headers_mut().insert(header::COOKIE, hv);
    }
    let (upstream_ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| format!("upstream ws connect failed: {e}"))?;

    let (mut c_tx, mut c_rx) = client_ws.split();
    let (mut u_tx, mut u_rx) = upstream_ws.split();

    let c2u = async {
        while let Some(Ok(msg)) = c_rx.next().await {
            let out = match msg {
                AxumWsMsg::Text(t) => TungMsg::Text(t.to_string()),
                AxumWsMsg::Binary(b) => TungMsg::Binary(b.to_vec()),
                AxumWsMsg::Ping(p) => TungMsg::Ping(p.to_vec()),
                AxumWsMsg::Pong(p) => TungMsg::Pong(p.to_vec()),
                AxumWsMsg::Close(_) => {
                    let _ = u_tx.send(TungMsg::Close(None)).await;
                    break;
                }
            };
            if u_tx.send(out).await.is_err() {
                break;
            }
        }
    };

    let u2c = async {
        while let Some(Ok(msg)) = u_rx.next().await {
            let out = match msg {
                TungMsg::Text(t) => AxumWsMsg::Text(t.into()),
                TungMsg::Binary(b) => AxumWsMsg::Binary(b.into()),
                TungMsg::Ping(p) => AxumWsMsg::Ping(p.into()),
                TungMsg::Pong(p) => AxumWsMsg::Pong(p.into()),
                TungMsg::Close(_) => {
                    let _ = c_tx.send(AxumWsMsg::Close(None)).await;
                    break;
                }
                TungMsg::Frame(_) => continue,
            };
            if c_tx.send(out).await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        _ = c2u => {}
        _ = u2c => {}
    }
    Ok(())
}

fn open_desktop_browser_app(url: &str, state_dir: &FsPath) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        #[cfg(feature = "desktop-window")]
        if let Ok(cur_exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(cur_exe);
            cmd.arg("window")
                .arg("--url")
                .arg(url)
                .arg("--state-dir")
                .arg(state_dir)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if cmd.spawn().is_ok() {
                return;
            }
        }

        let _ = state_dir;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    let _ = state_dir;
    #[cfg(target_os = "linux")]
    {
        for browser in [
            "chromium",
            "google-chrome-stable",
            "google-chrome",
            "brave",
            "microsoft-edge",
        ] {
            if std::process::Command::new(browser)
                .arg(format!("--app={url}"))
                .arg("--window-size=1280,820")
                .spawn()
                .is_ok()
            {
                return;
            }
        }
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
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
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
