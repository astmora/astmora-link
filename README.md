---
title: README
collection: "project:astmora-link"
authority: imported
updated_at: 2026-12-07T10:21:30.561401602+00:00
---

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

Pick the lane that matches your machine and goal — both converge on the same
zero-trust mesh and share one asset catalog:

| Lane | Goal | Extra build deps | Time to first success |
| --- | --- | --- | --- |
| **A · Mesh + SSH ops (headless, no FFmpeg/GPU)** | Zero-trust networking and your first remote SSH command | none | ~5 min |
| **B · 60fps remote desktop streaming** | Experience the advertised low-latency screen streaming | FFmpeg dev libs + libva (Linux host) | a few extra minutes |

Lane-scoped build steps below are marked with `(A)` / `(B)`.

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

# (A) Headless node daemon — no FFmpeg/GPU dependencies at all
cargo build --release -p astmora-node --no-default-features --features local-ops

# (B) Full node daemon (with 60fps streaming host; needs libavcodec/libavutil + libva)
cargo build --release -p astmora-node

# Web/desktop console & CLI
cargo build --release -p moralink-console -p linkctl
```

For **Lane B** on Linux, verify the FFmpeg/VAAPI build deps before building
(`crates/stream/vaapi/build.rs` hard-fails otherwise):

```bash
# all three must resolve (libavcodec >= 58, libavutil, libva >= 1.1)
pkg-config --modversion libavcodec libavutil libva
# Debian/Ubuntu: sudo apt install libavcodec-dev libavutil-dev libva-dev
# Fedora/RHEL:   sudo dnf install ffmpeg-devel libva-devel
```

Only the *controlled* node (the machine being streamed) needs the `(B)` build;
the machine you control *from* can stay on `(A)` — the Web stream viewer ships
inside `moralink-console` and needs no FFmpeg.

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
# Join a node using the join key printed by `moralink-server init` (--name is required)
./target/release/moralink-node join --server http://<server-host>:16888 --key <join-key> --name my-laptop

# Run the node daemon; it auto-spawns `moralink-console web` on 127.0.0.1:16889
# (when a sibling moralink-console binary exists; otherwise serve the pure Node API there)
./target/release/moralink-node app

# Headless service alternative (external console; bind the pure Node API directly):
# ./target/release/moralink-node app --no-open --no-tray --local-api 127.0.0.1:16887
# ./target/release/moralink-console web --bind 127.0.0.1:16889 --node-api http://127.0.0.1:16887
```

**✅ Success marker (both lanes):** the browser at `http://127.0.0.1:16889`
shows your node **online** (green dot under `全部资产`, with the `x/y` online badge).

### 5. Pick your 5-minute lane

#### Lane A — Mesh + first remote SSH op (no-FFmpeg machine)

One-time login, register an SSH asset with a live connectivity test, then run
your first audited remote command over the tunnel:

```bash
# 1. One-time CLI login (saves your access key into the local profile)
./target/release/linkctl login --server http://127.0.0.1:16888 --user admin --password 'change-this-strong-password'

# 2. Register the SSH host you already manage (--test probes it immediately)
./target/release/linkctl asset add --name web-01 --kind ssh --host 10.0.1.12 --port 22 \
  --user deploy --password 'ssh-password' --test --ai

# 3. First zero-trust remote command over the encrypted PeerLink tunnel
./target/release/linkctl exec web-01 --type ssh --ai -- "uptime && df -h"

# 4. Verify it landed in the audit log
./target/release/linkctl list audit
```

**✅ Success markers:** step 3 echoes the remote `uptime` output back in JSON
(SSH terminal loop closed), and step 4 lists the exec entry in the audit trail.
Prefer keys over passwords: swap `--password` for
`--private-key-file ~/.ssh/id_ed25519`. Prefer UI over CLI? Open the asset in
the Web Console and click **SSH 终端 / SFTP** — same tunnel, same audit.

#### Lane B — 60fps remote desktop streaming

Prereq: the *controlled* node is built with `(B)` and joined (same
`moralink-node join` step as above). Then, from your controlling machine:

```bash
# 1. Find the joined desktop node (its actions advertise `stream.moralink`)
./target/release/linkctl list assets

# 2. Open the Web stream viewer (asset id/name from step 1)
xdg-open "http://127.0.0.1:16889/?web_control=<asset-id>&title=<node-name>"
```

The console reaches the same viewer without typing URLs: right-click a desktop
node → **网页远程桌面**（Web remote desktop）, or select it and click **Web 串流**.
Viewer options are URL parameters: `&vip=<virtual-ip>` `&stream_port=16890`
`&fps=60` `&bitrate_mbps=20` `&audio_mode=viewer|host|both` (implemented in
`web/src/components/WebStreamViewer.tsx`).

To let an AI agent drive either lane for you (asset registration, ops commands,
stream takeover), see [AI Agent Skills (`linkctl skill`)](#ai-agent-skills-linkctl-skill)
below — `linkctl skill install` is all it takes.

**✅ Success markers:** the tab title becomes `MoraLink · <node-name>`, the
first video frame renders (H.264 over UDP `:16890`, relayed through the
console's WS bridge `/ws/v1/assets/<id>/stream`), and
remote mouse/keyboard respond. `./target/release/linkctl desktop status -d
<node>` reports the live stream session. Android/HarmonyOS clients open the
same stream from the app's device list.

### 6. Daily CLI (`linkctl`) Essentials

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

## AI Agent Skills (`linkctl skill`)

Every MoraLink binary ships with two embedded agent skills — `moralink-device` (personal
device control) and `moralink-ops` (server & database operations) — so any local AI agent
(Claude Code, Codex, Antigravity, Grok, OpenCode, Cursor, Trae, ...) can drive your whole
mesh through policy-guarded, audited `linkctl` commands. Three steps, copy & run:

```bash
# 1. Install both skills into detected local AI agents (also re-runs cleanly to update)
./target/release/linkctl skill install

# 2. Verify install state (per-agent, with ctl profile readiness)
./target/release/linkctl skill status

# 3. First read-only ops command through the skill — list assets, then run a harmless
#    health check on any online SSH/server asset (default-deny stays in effect)
./target/release/linkctl list assets
./target/release/linkctl exec web-01 --type ssh --ai -- "uptime && df -h"
```

`linkctl skill install` prints the same three verification commands as next-step guidance
when run in an interactive terminal. To inspect the full skill contracts, run
`linkctl skill show` (prints the embedded markdown), read `skills/moralink-ops/SKILL.md`
(starts with a 30-second quickstart), or point your agent at the installed
`~/.<agent>/skills/moralink-ops/SKILL.md`. Prefer a custom directory or a single pack?
`linkctl skill install --dir <path> [--only device|ops]` and `linkctl skill status` /
`linkctl skill uninstall` manage the lifecycle. For agent runtimes without a skill loader,
feed commands straight into `linkctl repl` (NDJSON, one JSON request per line).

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
