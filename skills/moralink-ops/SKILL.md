---
name: moralink-ops
description: "Unified server and infrastructure operations via `linkctl` (registering/configuring/tagging/grouping/testing SSH/DB/Redis/Docker/S3/Elasticsearch/HTTP assets, SSH command execution, SFTP & S3-compatible object storage file transfer, MySQL/PostgreSQL/SQLite queries including SSH Remote SQLite, Redis commands, Docker container management, Elasticsearch/OpenSearch queries & cluster diagnostics, parallel multi-asset batch diagnostics, scoped Allow/Deny policy rules, cross-device live approvals, and audit logs over direct links or zero-trust PeerLink tunnels). Use when adding/configuring/tagging/grouping infrastructure assets, inspecting servers, checking logs, querying databases or Redis or Elasticsearch, inspecting Docker containers, managing S3/MinIO/R2/OSS/COS/TOS buckets, copying files (`cp`), inspecting policies, or reviewing audit logs. Anti-trigger: for Android phone automation, desktop GUI screenshot/UIA/mouse/keyboard control, or raw P2P port forwarding, use `moralink-device` instead."
---

# MoraLink Infrastructure Ops (`moralink-ops`)

`linkctl` provides unified, policy-guarded, audited infrastructure operations directly over the MoraLink control plane and `PeerLink` encrypted tunnels — sharing the same asset catalog, reusable credential vault (including TOTP/MFA), jump hosts, SFTP session reuse, S3 object storage, and audit logs.

## 0. Quickstart (30 Seconds)

1. Ensure the user ran `linkctl login` (or `linkctl auth --server ... --key ...`) on this machine, then install the skill if not present: `linkctl skill status` → `linkctl skill install`.
2. Discover assets: `linkctl list assets` (compact single-line JSON when piped — your default).
3. Run one read-only ops command right away, e.g. `linkctl exec web-01 --type ssh --ai -- "uptime && df -h"` (replace `web-01` with an asset name/ID from step 2). Read-only commands pass the default policy; anything mutating needs an Allow rule, a 24h session grant, or a live human approval — see §6.

> **Output-mode convention (always applies)**: `linkctl` prints **pretty multi-line JSON by default when stdout is a TTY** and **compact single-line JSON when piped** — no need to remember `--pretty`. Because Agent/skill shells almost always run with piped stdout, read-only commands get machine-stable single-line JSON automatically; only pass `--pretty` explicitly when the human you are assisting asks for a readable dump, and pass `MORALINK_COMPACT=1` to force single-line JSON even on a TTY.

## 1. Discovery & Context Efficiency

Always inspect minimal data first and check driver/asset contracts when needed:

```bash
linkctl list assets [--type ssh|mysql|postgres|sqlite|redis|docker|s3|elasticsearch|server|...] [--tag <tag>] [--online]
linkctl get asset <asset_id_or_name>                   # metadata + non-secret ops config only
linkctl list credentials                               # metadata only — zero secrets exposed
linkctl list audit [--asset <asset>] [--limit 20]      # compact JSON when piped (agent default)
linkctl help <ssh|mysql|postgres|sqlite|redis|docker|s3|es|drivers|node|cp|batch|policy|asset_name]
```

> `--pretty` is now optional everywhere: TTY sessions already default to pretty JSON, and
> piped (agent) sessions stay compact single-line JSON — the machine-stable shape below.

> **Windows CLI Path**: Always invoke the Console-subsystem CLI `linkctl` (`%LOCALAPPDATA%\moralink\linkctl.exe`, automatically added to User `PATH`). If an already-open shell has not refreshed `PATH` yet, invoke `& "$env:LOCALAPPDATA\moralink\linkctl.exe" ...` directly. Do **not** invoke desktop GUI `MoraLink.exe` directly from a shell without redirecting stdout (its Windows GUI subsystem detaches from parent terminals and returns empty output unless piped).

### Local-First Dialing & `dialOrigin`

- **No `--connector` = local direct dial**: `linkctl` (`exec`, `batch`, `cp`, `ssh`, `asset test`) always dials targets **from the current local machine's network** (`local-ops`) unless a `--connector` or jump host is configured. You do **not** need to configure the local machine as a Connector.
- **`dialOrigin` in JSON responses & errors**:
  - `"local-node"`: dialed from the running local `moralink-node` / `MoraLink.exe` daemon (`local_ops: true`).
  - `"local-cli"`: dialed directly in-process by standalone `linkctl` when no compatible local node daemon is running.
  - `"control-server"`: dialed from the remote MoraLink control server (e.g. cloud Web Console without local node).
- Only set `--connector <peer_node>` when the target sits in a private LAN/VPC reachable only through another MoraLink peer node (`PeerLink` tunnel). Always inspect `dialOrigin` before diagnosing network reachability or IP allowlist errors.

## 2. Type-Asserted Unified Execution (`exec`)

Always pass **`--ai`** and **`--type <kind>`** when you know the asset type so mismatches fail before policy checks or dialing:

```bash
# SSH / Server host
linkctl exec web-01 --type ssh --ai -- "uptime && df -h"
linkctl exec web-01 --type ssh --ai -- "tail -n 100 /var/log/nginx/error.log"
# Risky / sensitive SSH command -> proactively request live human review popup with clear reason
linkctl exec web-01 --type ssh --ai --review --risk-reason "重启 Nginx 服务，可能导致短暂连接中断" -- "systemctl reload nginx"

# MySQL / MariaDB
linkctl exec prod-mysql --type mysql --db app_db --ai -- "SELECT COUNT(*) FROM orders"
linkctl exec prod-mysql --type mysql --ai -- "SHOW DATABASES"

# PostgreSQL
linkctl exec prod-pg --type postgres --ai -- "SELECT datname FROM pg_database WHERE datistemplate = false"
linkctl exec prod-pg --type postgres --db app_db --ai -- "SELECT COUNT(*) FROM users"

# SQLite (local file OR SSH Remote SQLite — auto-pulls via SFTP & syncs back on authorized writes)
linkctl exec edge-db --type sqlite --ai -- "SELECT name FROM sqlite_master WHERE type='table'"
linkctl exec edge-db --type sqlite --ai -- "SELECT * FROM settings LIMIT 20"

# Redis (pooled MultiplexedConnection reuse)
linkctl exec cache-01 --type redis --ai -- "INFO server"
linkctl exec cache-01 --type redis --db 0 --ai -- "SCAN 0 MATCH session:* COUNT 50"
linkctl exec cache-01 --type redis --ai -- "GET app:feature_flags"

# Docker Engine (Unix socket / TCP / PeerLink / SSH-delegated)
linkctl exec prod-docker --type docker --ai -- "ps -a"
linkctl exec prod-docker --type docker --ai -- "logs --tail 100 api"
linkctl exec prod-docker --type docker --ai -- "images"

# S3-Compatible Object Storage (AWS S3 / MinIO / Cloudflare R2 / OSS / COS / TOS)
linkctl exec s3-backup --type s3 --ai -- "buckets"
linkctl exec s3-backup --type s3 --ai -- "ls my-bucket/backups/"
linkctl exec s3-backup --type s3 --ai -- "cat my-bucket/backups/manifest.json"
linkctl exec s3-backup --type s3 --ai -- "presign my-bucket/backups/db.tar.gz 900"

# Elasticsearch / OpenSearch (REST & ergonomic shorthands; Basic / ApiKey / Bearer + tlsSkipVerify)
linkctl exec prod-es --type es --ai -- "health"
linkctl exec prod-es --type es --ai -- "indices logs-*"
linkctl exec prod-es --type es --ai -- "POST /logs-*/_search {\"size\":10}"
linkctl exec prod-es --type es --ai -- "sql SELECT * FROM orders LIMIT 10"

# Custom / Generic HTTP API (host-side `authtmpl` secret injection + multi-hop `proxy_chain`)
linkctl list drivers                                   # includes user-defined custom HTTP types
linkctl help <custom_slug>                             # shows custom type docs, fields, and examples
linkctl exec grafana-ops --type grafana-api --ai -- "GET /api/health"
linkctl exec internal-api --type http --ai -- "GET /v1/status"

# Online Link Node (direct PeerLink sys.exec)
linkctl exec dev-pc --type node --ai -- uname -a
```

> Interactive shell login (`linkctl ssh <asset>`) requires a human TTY; AI Agents must always use `linkctl exec <asset> --type ssh --ai -- "<cmd>"`.

## 3. Parallel Multi-Asset Diagnostics (`batch`)

Prefer `linkctl batch` over sequential `exec` calls when checking multiple assets — runs policy checks and executes concurrently, returning structured JSON:

```bash
# Positional syntax: <type>:<asset>:<command>
linkctl batch --ai \
  'ssh:web-01:uptime && free -h' \
  'postgres:prod-pg:SELECT 1' \
  'redis:cache-01:DBSIZE' \
  'docker:prod-docker:ps'

# JSON stdin syntax (ideal for scripts & AI agents)
echo '{"items":[
  {"asset":"web-01","type":"ssh","command":"df -h"},
  {"asset":"prod-mysql","type":"mysql","database":"app_db","command":"SHOW TABLES"},
  {"asset":"cache-01","type":"redis","database":"0","command":"INFO memory"}
]}' | linkctl batch --ai
```

## 4. File Transfer (`cp`)

Copy files between local disk, SSH hosts (cached SFTP), and S3-compatible object storage (`<s3-asset>:/<bucket>/<key>` or `/<key>` if a default bucket is configured), including direct SSH ↔ S3 and S3 ↔ S3 relays:

```bash
linkctl cp web-01:/var/log/nginx/error.log ./error.log --ai
linkctl cp ./app.conf web-01:/etc/myapp/app.conf --ai
linkctl cp staging:/tmp/dump.sql prod:/tmp/dump.sql --ai
linkctl cp s3-backup:/my-bucket/path/file.gz ./file.gz --ai
linkctl cp ./dump.sql.gz s3-backup:/my-bucket/db/dump.sql.gz --ai
linkctl cp web-01:/tmp/dump.sql.gz s3-backup:/bucket/dump.sql.gz --ai
```

File transfer uses an isolated policy surface (`cp:read:<glob>` and `cp:write:<glob>`): shell allow rules (even `*`) never authorize file copies, and `cp:` rules never authorize shell commands.

## 5. Asset Provisioning, Tagging, Grouping & Connectivity Testing (`asset` / `group`)

When the user asks to register, configure, tag, group, or test a server/database/cache/Docker/S3/HTTP asset, use `linkctl asset` and `linkctl group`. **Prefer binding saved vault credentials (`linkctl list credentials` → `--credential <id_or_name>`)** so raw secrets stay out of prompts; when the user explicitly provides connection credentials, pass `--password` (or env `ASTMORA_ASSET_PASSWORD`) / `--private-key-file` and add `--test` to verify connectivity immediately:

```bash
# 1. Inspect existing credentials & groups first (zero secrets exposed)
linkctl list credentials
linkctl list groups

# 2. Register + configure + tag + group + test in ONE command
linkctl asset add --name hk-web-01 --kind ssh --host 10.0.1.12 --port 22 \
  --credential prod-ssh-key --tag prod --tag hk --group 生产环境 --test --ai

linkctl asset add --name prod-mysql --kind mysql --host 10.0.2.20 --port 3306 \
  --connector home-server --credential prod-db-cred --db app_db --tag prod --group 数据库 --test --ai

linkctl asset add --name cache-01 --kind redis --host 10.0.2.21 --port 6379 --db 0 \
  --credential redis-cred --tag prod --test --ai

linkctl asset add --name edge-sqlite --kind sqlite --path /var/lib/app/data.db \
  --ssh-host hk-web-01 --tag edge --test --ai

linkctl asset add --name prod-docker --kind docker --ssh-host hk-web-01 \
  --tag prod --test --ai

linkctl asset add --name minio-backup --kind s3 --endpoint http://10.0.2.30:9000 \
  --bucket backups --credential minio-cred --path-style --tag backup --test --ai

linkctl asset add --name prod-es --kind es --endpoint https://10.0.2.40:9200 \
  --credential es-cred --tls-skip-verify --default-index "logs-*" --tag prod --test --ai

# 3. Update metadata, tags, groups, or ops driver config on an existing asset
linkctl asset update hk-web-01 --add-tag web --add-tag nginx --alias "香港主站"
linkctl asset update hk-web-01 --rm-tag temp --group 生产环境
linkctl asset config prod-mysql --db analytics --tls --test --ai
linkctl asset test prod-mysql --ai

# 4. Create or manage asset groups
linkctl group create 生产环境 --color blue --description "核心线上资产"
linkctl group add 生产环境 hk-web-01 prod-mysql
```

> **Security boundaries**:
> - `linkctl asset config` / `asset add` can never modify UI-only `approvalMode` or `modelReviewer` (rejected by the server for CLI/AI callers).
> - `linkctl asset rm <asset>` is strictly gated to a **human TTY** (`NEEDS TTY` under AI) — never attempt to delete assets on behalf of the user without asking them to run it in their own terminal or Console UI.

## 6. Policy Inspection, Cross-Device Live Approvals & Exit Code Contract (Critical for AI Agents)

Read-only inspection commands are allowed by default unless explicitly denied:
- **SSH**: `uptime`, `df`, `ps`, `cat`, `tail`, `grep`, `systemctl status`, `docker ps`, etc.
- **SQL (MySQL/PostgreSQL/SQLite)**: `SELECT`, `SHOW`, `DESCRIBE`, `EXPLAIN`, read-only `PRAGMA`.
- **Redis**: `PING`, `GET`, `MGET`, `HGETALL`, `SCAN`, `TYPE`, `TTL`, `DBSIZE`, `INFO`, `CONFIG GET`.
- **Docker**: `ps`, `images`, `logs`, `stats`, `inspect`, `info`, `version`, `top`.
- **S3 Object Storage**: `buckets`, `ls`, `stat`, `head`, `cat` (hard guard unconditionally blocks `rm *` and whole-bucket wildcard deletes; `put`/`rm`/`presign` require an Allow rule or live approval).
- **Elasticsearch / OpenSearch**: `health`, `info`, `nodes`, `indices`, `shards`, `aliases`, `mapping`, `settings`, `count`, `sql`, `GET`/`HEAD`/`OPTIONS`, and read-only `POST` (`_search`, `_msearch`, `_count`, `_explain`, `_sql`, `_analyze`, `_mget`). Hard guard blocks `DELETE /*`, wildcard index deletes, `_all/_delete_by_query`, and node shutdown.
- **Custom / Generic HTTP**: `GET`, `HEAD`, `OPTIONS` with relative `/` paths only (`POST`/`PUT`/`PATCH`/`DELETE` require an explicit Allow rule; secrets are injected strictly on the host and redacted from responses and audit logs).

Catastrophic commands are unconditionally blocked by hard guards (`rm -rf /`, `mkfs`, `DROP DATABASE`, `TRUNCATE`, `DELETE`/`UPDATE` without `WHERE`, `FLUSHALL`/`FLUSHDB`/`SHUTDOWN`/`EVAL`/`KEYS *` for AI, `docker system prune`, `s3 rm *`, `DELETE /*` / `DELETE /logs-*` on ES, obfuscated `base64 -d | sh`).

### SSH Skill 3-Tier Human Review Gate (`none` / `risk` / `all`) & Proactive Risk Prompting

Users control SSH human review in the MoraLink Console UI (**AI Skill → Skill 操作 SSH 人工审核** or **运维策略 → 审批模式**, UI-only — never modifiable via CLI/AI) with 3 modes:
- **`none`（无审核）**: Skill SSH commands run directly without confirmation popups (hard catastrophic guards & explicit `Deny` rules still apply).
- **`risk`（智能风险审核 · default）**: Harmless routine read-only commands (`hostname`, `uptime`, `df -h`, `free -h`, `ps`) pass automatically; **whenever YOU judge an SSH command carries operational, security, or privacy risk**, you MUST proactively pass `--review --risk-reason "<简洁中文风险与影响说明>"` so MoraLink immediately pops up a live human confirmation dialog showing your risk assessment (and server policy still fails closed on all mutating/non-readonly commands).
- **`all`（全审核）**: EVERY Skill SSH command (including read-only commands) pops up a live human confirmation dialog before running.

**When to pass `--review --risk-reason "..."` on SSH**:
- Modifying configs, files, permissions, firewall/network rules, users, cron jobs, or packages
- Restarting/stopping/reloading services, containers, or databases
- Reading sensitive credentials, keys, tokens, `.env` files, `/etc/shadow`, or production secrets (even though `cat`/`grep` is technically read-only!)
- Running multi-step shell pipelines, scripts, or commands with non-trivial blast radius

> While a human review popup is displayed on the user's MoraLink Desktop/Web Console, `linkctl exec` waits automatically (up to 60s) and immediately executes or exits (`4` = `USER DENIED`) once the user clicks Allow or Deny.

### Cross-Device Live Approval Cards, 24h Session Grants & UI-Only Approval Modes

- **Live Approval Cards & 24h Session Grants**: When a mutating command under `--ai` needs approval and a human has the MoraLink Web or Desktop Console open, the server automatically pushes a real-time cross-device approval card and waits (up to 60s) for the human to choose **Allow Once**, **Allow 24h** (caches a 24h Session Grant so matching commands run automatically without re-prompting), or **Deny** (returns exit code `4` + `USER DENIED`).
- **UI-Only `approvalMode` Security Boundary**: Asset-level `approvalMode` (`default` / `assisted` / `autopilot`) and `modelReviewer` settings can **only** be configured by a human inside the Web/Desktop Console UI — they are **never** toggleable via CLI or AI (`linkctl` always sends `X-MoraLink-Client: cli` and `X-MoraLink-AI: 1` when `--ai` is set, and the server rejects any non-UI mutation or self-approval attempt).

Under `--ai`, mutating/write operations require an existing `allow` rule (inspectable read-only via `linkctl policy show <asset>`), a 24h Session Grant, or live approval. **There is NO `--yes` or auto-approve bypass.** When no Console approver is online and no human TTY is attached (set `MORALINK_NON_INTERACTIVE=1` if running inside a PTY-allocated agent shell), `linkctl` exits with **exit code `3`** and prints a fixed ASCII marker on line 1 of `stderr`:

1. **`NEEDS AUTHORIZATION` (exit code 3)**
   - The command needs an `allow` rule and no human TTY or online Console approver approved it.
   - **Action**: STOP immediately. Relay the exact `linkctl policy allow ...` command printed on stderr to the user verbatim. Do **NOT** try to run `linkctl policy allow` yourself (it requires a human TTY and will fail with `NEEDS TTY`). Only retry after the user confirms authorization.
2. **`NEEDS TTY` (exit code 3)**
   - Either you attempted a rule-writing command (`policy allow/deny/rm`), interactive `ssh`, or the command has unparseable syntax (e.g. unclosed quote).
   - **Action**: STOP immediately. Fix syntax errors if applicable, or ask the user to run rule changes in their own terminal.
3. **`POLICY_BLOCKED` / `USER DENIED` (exit code 1 or 4)**
   - Blocked by a hard safety guard, explicit `deny` rule, or explicit human rejection (`USER DENIED`, exit code `4`).
   - **Action**: STOP and report the reason to the user. Never attempt to circumvent a `deny` rule or obfuscate commands (e.g. via base64/eval).
