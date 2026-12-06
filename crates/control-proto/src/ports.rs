//! Canonical port allocations shared across `astmora-server`, `astmora-node`,
//! `astmora-control-server`, `astmora-node-core`, and `astmora-mobile-bridge`.
//!
//! ## Server Port Plan
//! - **Mesh / 组网端口 (UDP)**:
//!   - `16880` (`DEFAULT_RELAY_PORT`): Built-in stateless UDP Relay & STUN (`astmora-server --relay-listen`)
//!   - `16881` (`DEFAULT_SERVER_NODE_UDP_PORT`): Co-located server exit / mesh node (`astmora-node --udp-bind`)
//! - **Service / 服务端口 (TCP)**:
//!   - `16888` (`DEFAULT_SERVER_PORT`): Unified Control Plane HTTP/WS + Web Console (`astmora-server --listen`)
//!
//! ## Client Local Ports
//! - `16889` (`DEFAULT_LOCAL_API_PORT`): Desktop loopback console HTTP/WS (`127.0.0.1:16889`)
//! - `16890..=16898` (`DEFAULT_STREAM_UDP_PORT`..=`STREAM_UDP_PORT_MAX`): 60fps streaming host & virtual displays
//! - `16899` (`DEFAULT_LAN_WEB_PORT`): Optional password-protected LAN Web Console
//! - `10808..=10818` (`DEFAULT_PROXY_PORT_START`..=`DEFAULT_PROXY_PORT_END`): Local SOCKS5 + HTTP CONNECT exit proxy
//! - `15353` (`DEFAULT_LOCAL_DNS_PORT`): Local split-DNS resolver (UDP + TCP)

/// Server Mesh Port 1 (UDP): Built-in stateless zero-knowledge Relay & STUN.
pub const DEFAULT_RELAY_PORT: u16 = 16880;
/// Default bind string for [`DEFAULT_RELAY_PORT`].
pub const DEFAULT_RELAY_BIND: &str = "0.0.0.0:16880";

/// Server Mesh Port 2 (UDP): Co-located managed server node / default exit gateway.
pub const DEFAULT_SERVER_NODE_UDP_PORT: u16 = 16881;
/// Default bind string for [`DEFAULT_SERVER_NODE_UDP_PORT`].
pub const DEFAULT_SERVER_NODE_UDP_BIND: &str = "0.0.0.0:16881";

/// Unified Server Service Port (TCP): Control Plane HTTP/WebSocket API + embedded Web Console.
pub const DEFAULT_SERVER_PORT: u16 = 16888;
/// Default bind string for [`DEFAULT_SERVER_PORT`].
pub const DEFAULT_SERVER_BIND: &str = "0.0.0.0:16888";

/// Desktop local loopback console HTTP/WS API port (`127.0.0.1:16889`).
pub const DEFAULT_LOCAL_API_PORT: u16 = 16889;
/// Default bind string for [`DEFAULT_LOCAL_API_PORT`].
pub const DEFAULT_LOCAL_API_BIND: &str = "127.0.0.1:16889";

/// Built-in 60fps hardware streaming host primary UDP port (desktop loopback / Android host).
pub const DEFAULT_STREAM_UDP_PORT: u16 = 16890;
/// Default bind string for [`DEFAULT_STREAM_UDP_PORT`] when exposed on all interfaces (Android).
pub const DEFAULT_STREAM_UDP_BIND: &str = "0.0.0.0:16890";
/// Inclusive start of the streaming + virtual-display UDP port block.
pub const STREAM_UDP_PORT_MIN: u16 = 16890;
/// Inclusive end of the streaming + virtual-display UDP port block.
pub const STREAM_UDP_PORT_MAX: u16 = 16898;

/// Self-hosted Astmora Release Center HTTP port.
pub const DEFAULT_RELEASES_PORT: u16 = 16895;
/// Default Release Center base URL (empty by default; inject at build time via `MORALINK_RELEASES_URL`
/// or configure at runtime).
pub const DEFAULT_RELEASES_BASE_URL: &str = "";
/// Canonical product slug on `astmora-releases`.
pub const RELEASES_APP_SLUG: &str = "moralink";
/// Default pinned Ed25519 signing public key (base64) of the Release Center
/// (empty by default; inject at build time via `MORALINK_RELEASES_PUBKEY`).
pub const RELEASES_SIGNING_PUBKEY: &str = "";
/// Default monotonic integer build version code (override at compile time via `MORALINK_VERSION_CODE`).
pub const DEFAULT_APP_VERSION_CODE: u32 = 41;
/// Default display semver version name (override at compile time via `MORALINK_VERSION_NAME`).
pub const DEFAULT_APP_VERSION_NAME: &str = "0.1.38";

/// Returns the monotonic build version code compiled into this binary.
pub fn app_version_code() -> u32 {
    option_env!("MORALINK_VERSION_CODE")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_APP_VERSION_CODE)
}

/// Returns the human-readable semver version name compiled into this binary.
pub fn app_version_name() -> &'static str {
    match option_env!("MORALINK_VERSION_NAME") {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => DEFAULT_APP_VERSION_NAME,
    }
}

/// Returns the default Release Center base URL compiled into this binary.
pub fn default_releases_base_url() -> &'static str {
    match option_env!("MORALINK_RELEASES_URL") {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => DEFAULT_RELEASES_BASE_URL,
    }
}

/// Returns the pinned Release Center Ed25519 signing public key compiled into this binary.
pub fn releases_signing_pubkey() -> &'static str {
    match option_env!("MORALINK_RELEASES_PUBKEY") {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => RELEASES_SIGNING_PUBKEY,
    }
}

/// Canonical `astmora-releases` platform slug for the current build target.
pub const fn releases_platform_slug() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-arm64"
    }
    #[cfg(all(target_os = "linux", target_env = "ohos"))]
    {
        "harmonyos-arm64"
    }
    #[cfg(all(target_os = "linux", not(target_env = "ohos"), target_arch = "x86_64"))]
    {
        "linux-x64"
    }
    #[cfg(all(target_os = "linux", not(target_env = "ohos"), target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x64"
    }
    #[cfg(target_os = "android")]
    {
        "android-full"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "linux", target_env = "ohos"),
        all(target_os = "linux", not(target_env = "ohos"), target_arch = "x86_64"),
        all(target_os = "linux", not(target_env = "ohos"), target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        target_os = "android",
    )))]
    {
        "unknown"
    }
}

/// Optional password-protected LAN Web Console TCP port hosted by desktop `astmora-node`.
pub const DEFAULT_LAN_WEB_PORT: u16 = 16899;

/// First candidate port for the local TUN-less SOCKS5 + HTTP CONNECT exit proxy.
pub const DEFAULT_PROXY_PORT_START: u16 = 10808;
/// Last candidate port for the local TUN-less SOCKS5 + HTTP CONNECT exit proxy.
pub const DEFAULT_PROXY_PORT_END: u16 = 10818;

/// Local split-DNS resolver port (UDP + TCP on `127.0.0.1`).
pub const DEFAULT_LOCAL_DNS_PORT: u16 = 15353;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_server_and_local_ports_are_disjoint_and_consistent() {
        assert_eq!(DEFAULT_RELAY_PORT, 16880);
        assert_eq!(DEFAULT_SERVER_NODE_UDP_PORT, 16881);
        assert_eq!(DEFAULT_SERVER_PORT, 16888);
        assert_eq!(DEFAULT_RELAY_BIND, format!("0.0.0.0:{DEFAULT_RELAY_PORT}"));
        assert_eq!(
            DEFAULT_SERVER_NODE_UDP_BIND,
            format!("0.0.0.0:{DEFAULT_SERVER_NODE_UDP_PORT}")
        );
        assert_eq!(DEFAULT_SERVER_BIND, format!("0.0.0.0:{DEFAULT_SERVER_PORT}"));
        assert_eq!(
            DEFAULT_LOCAL_API_BIND,
            format!("127.0.0.1:{DEFAULT_LOCAL_API_PORT}")
        );
        assert_eq!(
            DEFAULT_STREAM_UDP_BIND,
            format!("0.0.0.0:{DEFAULT_STREAM_UDP_PORT}")
        );

        let server_ports = [
            DEFAULT_RELAY_PORT,
            DEFAULT_SERVER_NODE_UDP_PORT,
            DEFAULT_SERVER_PORT,
        ];
        for i in 0..server_ports.len() {
            for j in (i + 1)..server_ports.len() {
                assert_ne!(server_ports[i], server_ports[j]);
            }
        }
        assert!(STREAM_UDP_PORT_MIN <= DEFAULT_STREAM_UDP_PORT);
        assert!(DEFAULT_STREAM_UDP_PORT <= STREAM_UDP_PORT_MAX);
        assert!(DEFAULT_LOCAL_API_PORT < STREAM_UDP_PORT_MIN);
        assert!(DEFAULT_LAN_WEB_PORT > STREAM_UDP_PORT_MAX);
        assert!(DEFAULT_PROXY_PORT_START <= DEFAULT_PROXY_PORT_END);
    }
}
