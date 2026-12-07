# Astmora Link (MoraLink)

Self-hosted, zero-trust P2P device mesh, low-latency remote desktop/mobile streaming, and unified infrastructure operations platform written in Rust.

## Overview

Astmora Link connects personal devices (Linux, Windows, macOS, Android, HarmonyOS NEXT) and infrastructure assets (SSH, MySQL, PostgreSQL, SQLite, Redis, Docker, S3, Elasticsearch, HTTP) over end-to-end encrypted Noise peer-to-peer tunnels with dual-lock local sovereignty policies.

### Core Capabilities

- **Zero-Trust P2P Mesh & Relay**: Ed25519/X25519 device identity, Noise IK/XX end-to-end encryption, NAT hole-punching with multi-WAN STUN discovery, automatic LAN/WAN direct upgrade, and stateless zero-knowledge UDP relay failover.
- **L3 TUN, Subnet Routing & Smart Exit Node**: Cross-platform virtual NIC (Linux `/dev/net/tun`, Windows Wintun, Android `VpnService`, HarmonyOS `VpnExtensionAbility`), SD-WAN subnet routing, split-DNS exit mode, and userspace TCP/UDP direct bypass.
- **Low-Latency 60fps Remote Streaming**: Hardware-accelerated capture and H.264/HEVC streaming (Linux Wayland/VAAPI, Windows WGC/Media Foundation, Android VirtualDisplay isolation & floating PiP, HarmonyOS native media bridge), clipboard sync, file drop, and GPU (`wgpu`) / Web viewers.
- **Unified Infrastructure Ops (`linkctl` & Web Workbench)**: Manage SSH/SFTP, MySQL, PostgreSQL, SQLite, Redis, Docker, S3-compatible object storage, Elasticsearch, and HTTP endpoints over direct links or encrypted PeerLink tunnels, backed by scoped Allow/Deny policies, cross-device live approvals, and audit logging.
- **Lightweight Gateway & Netcap**: Built-in HTTP/HTTPS reverse proxy with ACME TLS automation and on-demand traffic capture/inspection.
- **Remote ACP & Dual AI Agent Skills**: Expose local Agent Client Protocol (ACP) CLIs securely over the mesh and install the bundled `moralink-device` / `moralink-ops` skills (`linkctl skill install`).

## Repository Structure

| Path | Description |
| --- | --- |
| `apps/server` | `moralink-server` — Control plane API, auth, HA cluster sync, ACME gateway, and built-in stateless UDP relay |
| `apps/node` | `moralink-node` — Device daemon (P2P mesh, TUN/exit/subnet routing, port forwards, ops executor, optional streaming host) |
| `apps/console` | `moralink-console` — Desktop/Web console host embedding `web/dist` and optional native GPU stream viewer |
| `apps/ctl` | `linkctl` — Unified CLI for device control, port forwarding, remote ops, batch diagnostics, and AI skill installation |
| `apps/android` | Android client (`full` / `console` / `node` flavors) with `VpnService`, Accessibility/OCR, and VirtualDisplay host |
| `apps/harmonyos` | HarmonyOS NEXT client (ArkTS + C++ N-API native media & VPN bridge) |
| `crates/*` | Modular Rust crates (`identity`, `control-proto`, `control-server`, `p2p`, `tun`, `node-core`, `mobile-bridge`, `ops`, `gateway`, `netcap`, `acp`, `stream/*`) |
| `web/` | React + TypeScript + Vite Web Console UI (embedded into `moralink-console` and `mobile-bridge`) |
| `skills/` | Embedded AI Agent skill packs (`moralink-device`, `moralink-ops`) |

## Prerequisites

- **Rust** toolchain (edition 2024, `rustup` latest stable)
- **Node.js** >= 20 and **pnpm** (to build `web/dist` before compiling `moralink-console` or `mobile-bridge`)
- **Linux streaming host/viewer (optional, default `host-stream` feature)**: FFmpeg development libraries (`libavcodec`, `libavutil`) and `libva` (`pkg-config` discoverable). On headless servers without GPU/FFmpeg, build `moralink-node` with `--no-default-features --features local-ops`.

## Quick Start

### 1. Build the Web Console

`moralink-console` and `astmora-mobile-bridge` embed `web/dist` at compile time via `rust-embed`, so build the frontend first:

```bash
cd web
pnpm install
pnpm build
cd ..
```

### 2. Build Rust Binaries

```bash
# Control plane + relay server
cargo build --release -p astmora-server

# Headless node daemon (no FFmpeg/GPU dependencies)
cargo build --release -p astmora-node --no-default-features --features local-ops

# Full node daemon (with streaming host)
cargo build --release -p astmora-node

# Web/desktop console & CLI
cargo build --release -p moralink-console -p linkctl
```

### 3. Initialize & Start the Server

```bash
./target/release/moralink-server init \
  --db ./astmora-server.db \
  --domain personal.astmora.local \
  --user admin \
  --password 'change-this-strong-password'

./target/release/moralink-server all \
  --db ./astmora-server.db \
  --listen 0.0.0.0:16888 \
  --relay-listen 0.0.0.0:16880
```

See `.env.example` for optional environment variables (`ASTMORA_OVERLAY_CIDR`, `ASTMORA_CLUSTER_SECRET`, `ASTMORA_GATEWAY_ENABLE`, `MORALINK_RELEASES_URL`, etc.).

### 4. Join a Node & Open the Console

```bash
# Join a node using the join key printed by `moralink-server init`
./target/release/moralink-node join --server http://<server-host>:16888 --key <join-key>

# Run node daemon + local console API
./target/release/moralink-node app --local-api 127.0.0.1:16887

# Start local Web Console (http://127.0.0.1:16889)
./target/release/moralink-console web --bind 127.0.0.1:16889 --node-api http://127.0.0.1:16887
```

### 5. Daily CLI (`linkctl`) Essentials

Log in once, then drive the whole mesh from the terminal:

```bash
# One-time login (saves your personal access key into the local profile)
./target/release/linkctl login --server http://<server-host>:16888 --user admin --password 'change-this-strong-password'

# Browse assets / recent audit logs (pretty multi-line JSON by default on a TTY;
# piped/redirected output automatically stays single-line JSON for scripts and jq)
./target/release/linkctl list assets --tag prod
./target/release/linkctl list audit --limit 20

# Run a remote command over the zero-trust tunnel (adds --review for risky changes)
./target/release/linkctl exec web-01 --type ssh --ai -- "uptime && df -h"
```

Output mode contract: interactive terminals get human-readable pretty JSON by default;
piped stdout (scripts, AI agents, `jq`) keeps compact single-line JSON. Force a mode with
`--pretty` (or alias `--json`) / `MORALINK_COMPACT=1`.

## Optional Third-Party Drivers & Mobile Native Libraries

To keep this repository clean and license-compliant, prebuilt platform binaries and third-party Windows drivers are **not** committed to Git:

- **Windows TUN (`wintun.dll`)**: Download the official prebuilt `wintun.dll` (amd64) from [wintun.net](https://www.wintun.net/) (GPLv2) and place it next to `MoraLink.exe` (or at `apps/node/drivers/wintun/amd64/wintun.dll` when packaging).
- **Windows Virtual Display (optional)**: For headless multi-monitor virtual display streaming on Windows, install a compatible MIT-licensed virtual display driver (e.g. `ZakoVDD` + `nefconc`) into `<exe_dir>/drivers/zakovdd/`.
- **Android / HarmonyOS Native Bridge**: Cross-compile `crates/mobile-bridge` for `aarch64-linux-android` (place `libastmora_jni.so` under `apps/android/app/src/main/jniLibs/arm64-v8a/`) or `aarch64-unknown-linux-ohos` (place `libastmora_mobile_bridge.a` under `apps/harmonyos/entry/src/main/cpp/prebuilt/arm64-v8a/`).

## Self-Hosted In-App Updates (Optional)

In-app updates are disabled by default in open-source builds. To connect your own release server:

- Set `MORALINK_RELEASES_URL` (compile time and/or runtime) to your release server base URL.
- Set `MORALINK_RELEASES_PUBKEY` at compile time (or Gradle `-PreleasesBaseUrl=... -PreleasesSigningPubkey=...` on Android) to your base64-encoded 32-byte Ed25519 public key used to verify signed release manifests.

## Testing

```bash
cargo test --workspace
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
