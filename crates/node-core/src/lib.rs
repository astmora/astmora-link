#![recursion_limit = "256"]
//! Unified Node/Agent/Connector runtime and Controller session engine.

pub mod acp_chat;
pub mod actions;
pub mod android_shell_boost;
pub mod client;
pub(crate) mod console_common;
#[cfg(feature = "ctl-cli")]
pub mod ctl_acp;
#[cfg(feature = "ctl-cli")]
pub mod ctl_cli;
#[cfg(feature = "ctl-cli")]
pub mod ctl_desktop;
#[cfg(feature = "ctl-cli")]
pub mod ctl_ops;
#[cfg(feature = "ctl-cli")]
pub mod ctl_output;
#[cfg(feature = "ctl-cli")]
pub mod ctl_phone;
pub mod desktop_console;
pub mod exit_network;
pub mod fs_hands;
pub mod lan_web;
pub mod latency;
pub mod local_dns;
pub mod local_console;
#[cfg(feature = "local-ops")]
pub mod local_ops;
pub mod netcap_api;
pub mod netcap_remote;
pub mod peer_dial;
pub mod port_forward;
pub mod proxy;
pub mod qoa;
pub mod remote;
pub mod remote_acp;
pub mod runtime;
pub mod skill_installer;
pub mod system_dns;
pub mod tun_bridge;
pub mod udp_tunnel;
pub mod updater;
pub mod ws_bridge;

pub use remote::{complete_remote, take_remote};

pub use actions::{ActionExecutor, ActionRegistry, FnAction};
pub use astmora_p2p::bind_high_throughput_std_udp;
pub use client::{ControlClient, HttpControlClient, NodeCoreError};
#[cfg(feature = "ctl-cli")]
pub use ctl_output::{CtlOutputMode, print_json_mode};
pub use console_common::{
    append_viewer_diagnostic_log, constant_time_eq, detect_native_viewers,
    enforce_loopback_guard, find_native_viewer_executable, proxy_control_plane_api_simple,
    proxy_ws_asset_acp_to, proxy_ws_ops_to, validate_proxy_subpath,
};
#[cfg(feature = "web-console")]
pub use console_common::{serve_web_console_index, serve_web_console_path};
pub use desktop_console::{
    AutostartHook, DesktopAppConfig, DesktopStatusSnapshot, PersistedNodeState, SupervisorCmd,
    UnifiedDesktopState, build_unified_desktop_router, default_device_name,
    default_unified_state_dir,
};
pub use exit_network::{
    ActiveSubnetRouteView, ExitMode, ExitNetworkConfig, ExitNetworkManager, ExitNetworkStatus,
    ExitNetworkUpdate, ExitNodeCandidateView, ParsedBypassRules, parse_advertise_routes,
    parse_bypass_rules,
};
pub use latency::{LatencyProber, LatencyState, PeerLatency};
pub use local_dns::LocalDnsServer;
pub use peer_dial::PeerDialer;
pub use port_forward::{
    CliForwardSpec, CreatePortForwardRequest, LocalConsoleHandle, LocalForwardsClient,
    PortForwardManager, PortForwardProto, PortForwardRule, PortForwardView, parse_forward_spec,
};
pub use proxy::{ProxyDecision, ProxyDirectory, ProxyExitConfig, ProxyRouteTarget, UserspaceProxy};
pub use remote_acp::RemoteAcpHost;
pub use runtime::{ControllerSession, LocalPortForward, NodeConfig, NodeRuntime};
pub use tun_bridge::NodeTunDialer;
pub use udp_tunnel::LocalCh1UdpTunnel;
pub use updater::{LatestReleaseManifest, SelfUpdater, UpdateStatusSnapshot};
