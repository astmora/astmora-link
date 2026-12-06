---
name: moralink-device
description: "Control and automate personal devices across Linux, Windows, macOS, and Android over end-to-end encrypted P2P (`linkctl` / `astmora-node`). Use when discovering personal devices, capturing screens, inspecting Windows UI Automation or Android Accessibility/OCR trees, operating Android apps inside isolated virtual displays, controlling clipboard/mouse/keyboard, or opening zero-trust TCP/UDP port forwards. Anti-trigger: for SSH server troubleshooting, SFTP file transfers, MySQL/SQL queries, batch server diagnostics, or ops policy/audit management, use `moralink-ops` instead."
---

# MoraLink Device Control (`moralink-device`)

Every device with `linkctl` or `astmora-node` acts as a zero-trust **P2P control center** (`PeerLink` Noise IK encrypted, LAN/NAT-punched direct P2P with Relay failover). All subcommands work identically via `linkctl <cmd>` or `astmora-node <cmd>`.

## 1. Quick Readiness & Device Discovery

Always discover online personal devices first:

```bash
linkctl list assets --type phone --pretty
linkctl list assets --type desktop --pretty
linkctl list assets --online --pretty
```

> **Windows CLI Path**: Always invoke the Console-subsystem CLI `linkctl` (`%LOCALAPPDATA%\moralink\linkctl.exe`, automatically added to User `PATH`). If an already-open shell has not refreshed `PATH` yet, invoke `& "$env:LOCALAPPDATA\moralink\linkctl.exe" ...` directly. Do **not** invoke desktop GUI `MoraLink.exe` directly from a shell without redirecting stdout (its Windows GUI subsystem detaches from parent terminals and returns empty output unless piped).

If credentials are missing on a new machine, configure once (stored globally in `~/.local/share/astmora-link/node/profile.json` on Linux, `%LOCALAPPDATA%\moralink\profile.json` on Windows, or pass `ASTMORA_SERVER` / `ASTMORA_KEY`):

```bash
linkctl auth --server http://<server>:16888 --key <personal_access_key>
```

## 2. Linux & Windows Desktop GUI Control (`desktop`)

Always pass `--ai` when acting as an AI Agent so target nodes enforce local sovereignty guardrails (`--allow-ai`, human takeover priority):

```bash
# Inspect displays & human-takeover lock
linkctl desktop <device> status --ai --pretty

# Capture screenshot (prefer `--save /tmp/screen.jpg` to keep stdout low-token)
linkctl desktop <device> screen --save /tmp/screen.jpg --ai --pretty

# Windows UI Automation semantic tree & actions (prefer over raw coordinates!)
linkctl desktop <win_device> ui snapshot --ai --pretty
linkctl desktop <win_device> ui click "搜索" --ai

# Keyboard / Unicode text / mouse input
linkctl desktop <device> input text "hello" --submit --ai
linkctl desktop <device> input hotkey "ctrl+s" --ai
linkctl desktop <device> input click 640 400 --ai

# Clipboard read / write
linkctl desktop <device> clipboard get --ai
linkctl desktop <device> clipboard set "copied from agent" --ai

# Raw node command or declarative Action fallback (IoT / custom node plugins)
linkctl exec <device> --type node --ai -- uname -a
linkctl invoke <device> node.status --ai --pretty
```

## 3. Android Phone Automation (`phone`)

Use `linkctl phone <phone> ...` (also accepts `-d <phone>`; always pass `--ai`). On phones with `agentVirtualOnly: true`, always open an isolated virtual display first and pass `--display <id>` to actions:

```bash
# Check ShellHost / Accessibility / VirtualDisplay / PiP status
linkctl phone <phone> status --ai --pretty

# Inspect UI (prefer `screen --omit-image` for low-token OCR + targets, or `--save /tmp/screen.jpg`)
linkctl phone <phone> screen --display <id> --omit-image --ai --pretty
linkctl phone <phone> screen --display <id> --save /tmp/screen.jpg --ai --pretty
linkctl phone <phone> snapshot --display <id> --ai --pretty

# Execute UI actions (click by shortId or visible text, tap x y, type Unicode, scroll, key) or batches
linkctl phone <phone> action click n12 --display <id> --ai
linkctl phone <phone> action click "搜索" --display <id> --ai
linkctl phone <phone> action tap 540 960 --display <id> --ai
linkctl phone <phone> action type "蓝牙" --submit --display <id> --ai
linkctl phone <phone> action scroll down --display <id> --ai
linkctl phone <phone> action key back --display <id> --ai
linkctl phone <phone> steps --display <id> --ai --json '[{"operation":"click","text":"搜索"},{"operation":"type","text":"咖啡","submit":true}]'

# Background isolated virtual display (auto-shows floating PiP & mutes app audio by default)
linkctl phone <phone> virtual open <package_name> --ai --pretty
linkctl phone <phone> virtual mute off --display <id> --ai
linkctl phone <phone> virtual list --ai --pretty
linkctl phone <phone> virtual close --display <id> --ai

# System utilities
linkctl phone <phone> apps --ai
linkctl phone <phone> app open <package_name_or_label> --ai
linkctl phone <phone> url "https://example.com" --ai
linkctl phone <phone> notify --title "Task Done" --body "Completed" --ai
```

## 4. Zero-Trust P2P Port Forwarding (No TUN Required)

Reach internal SSH / MySQL / Redis / RDP / HTTP ports on any remote device or Connector over encrypted `PeerLink`:

```bash
# Ephemeral local port forward (prints bound 127.0.0.1:<port>)
linkctl connect <asset_or_node> --port 3306 --listen 127.0.0.1:13306

# Managed persistent forwards on the running local `astmora-node`
linkctl forward list --pretty
linkctl forward add tcp:13306:<asset>:3306 --persist
linkctl forward rm <forward_id>
```

## 5. High-Speed Multi-Step Sessions (`repl`)

For multi-step automation loops, run `linkctl repl` (NDJSON on stdin/stdout) to reuse a single authenticated P2P `ControllerSession` across actions without reconnect overhead.

## 6. Safety & Human Takeover Rules

1. **Always pass `--ai`** on automated `desktop`, `phone`, `invoke`, and `exec` calls.
2. **Require human takeover for payment and financial confirmations.** Whenever a flow involves payments, purchases, transfers, or other fund-related authorizations, stop and hand over to the user (on Android, run `linkctl phone <phone> stream-url`; on Desktop, stop and notify the user). Routine login or automated testing flows do not require MoraLink takeover on their own.
3. **Respect human takeover**: if `desktop status` or `input` reports a human is actively streaming/controlling the desktop, pause until released.
4. **Install/Update Skills on any device**: run `linkctl skill install` (installs both `moralink-device` and `moralink-ops`).
