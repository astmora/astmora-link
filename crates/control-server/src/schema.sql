-- Astmora Link Personal Control Plane Schema (SQLite / PostgreSQL compatible core)

CREATE TABLE IF NOT EXISTS server_meta (
  key           TEXT PRIMARY KEY,
  value         TEXT NOT NULL
);

-- 1. Personal owner accounts
CREATE TABLE IF NOT EXISTS accounts (
  id            TEXT PRIMARY KEY,
  username      TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'active', -- 'active' | 'disabled'
  created_at    INTEGER NOT NULL
);

-- 2. Groups & interconnect (mesh) groups
CREATE TABLE IF NOT EXISTS groups (
  id            TEXT PRIMARY KEY,
  owner_id      TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name          TEXT NOT NULL UNIQUE,
  topology      TEXT NOT NULL DEFAULT 'isolated', -- 'isolated' | 'mesh'
  default_caps  TEXT NOT NULL DEFAULT '["tun","port_forward"]',
  color         TEXT NOT NULL DEFAULT '',
  description   TEXT NOT NULL DEFAULT '',
  sort_order    INTEGER NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL
);

-- 3. Unified access keys (login / join / share), stored strictly as BLAKE3 hashes
CREATE TABLE IF NOT EXISTS access_keys (
  id              TEXT PRIMARY KEY,
  key_hash        TEXT NOT NULL UNIQUE,
  kind            TEXT NOT NULL,               -- 'login' | 'join' | 'share'
  account_id      TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  label           TEXT NOT NULL DEFAULT '',
  scope_group_id  TEXT REFERENCES groups(id) ON DELETE SET NULL,
  scope_asset_ids TEXT,                        -- NULL = unrestricted; JSON array of asset IDs
  caps_mask       TEXT NOT NULL,               -- JSON array of Capability
  max_uses        INTEGER,                     -- NULL = unlimited
  used_count      INTEGER NOT NULL DEFAULT 0,
  expires_at      INTEGER,                     -- NULL = never expires
  revoked         INTEGER NOT NULL DEFAULT 0,
  created_at      INTEGER NOT NULL
);

-- 4. Cryptographic nodes (devices running astmora-node / mobile app)
CREATE TABLE IF NOT EXISTS nodes (
  id            TEXT PRIMARY KEY,
  node_code     TEXT NOT NULL UNIQUE,
  ed25519_pub   TEXT NOT NULL UNIQUE,
  x25519_pub    TEXT NOT NULL,
  owner_id      TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name          TEXT NOT NULL,
  platform      TEXT NOT NULL,
  virtual_ip     TEXT UNIQUE,
  advertise_exit INTEGER NOT NULL DEFAULT 0,
  advertise_routes TEXT NOT NULL DEFAULT '[]',
  status         TEXT NOT NULL DEFAULT 'active', -- 'active' | 'disabled'
  last_seen_at  INTEGER NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL
);

-- 5. Unified personal assets (phones, desktops, servers, NAS, MySQL, Redis, Web, IoT)
CREATE TABLE IF NOT EXISTS assets (
  id              TEXT PRIMARY KEY,
  owner_id        TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  kind            TEXT NOT NULL,
  name            TEXT NOT NULL,
  alias           TEXT NOT NULL DEFAULT '',
  host_node_id    TEXT REFERENCES nodes(id) ON DELETE SET NULL,
  is_primary_node INTEGER NOT NULL DEFAULT 0,
  target_host     TEXT,
  target_port     INTEGER,
  target_proto    TEXT NOT NULL DEFAULT 'tcp',
  actions_json    TEXT NOT NULL DEFAULT '[]',
  tags_json       TEXT NOT NULL DEFAULT '[]',
  status          TEXT NOT NULL DEFAULT 'active', -- 'active' | 'disabled'
  created_at      INTEGER NOT NULL
);

-- 6. Many-to-many asset <-> group attachment
CREATE TABLE IF NOT EXISTS group_assets (
  group_id      TEXT NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
  asset_id      TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
  caps_mask     TEXT NOT NULL,
  PRIMARY KEY (group_id, asset_id)
);

-- 7. Explicit one-way / bidirectional node interconnection rules
CREATE TABLE IF NOT EXISTS link_rules (
  id            TEXT PRIMARY KEY,
  priority      INTEGER NOT NULL DEFAULT 100,
  src_type      TEXT NOT NULL,                 -- 'node' | 'group'
  src_id        TEXT NOT NULL,
  dst_type      TEXT NOT NULL,                 -- 'node' | 'asset' | 'group'
  dst_id        TEXT NOT NULL,
  direction     TEXT NOT NULL DEFAULT 'one_way', -- 'one_way' | 'bidirectional'
  caps          TEXT NOT NULL DEFAULT '["port_forward","tun"]',
  targets_json  TEXT NOT NULL DEFAULT '[]',
  effect        TEXT NOT NULL DEFAULT 'allow', -- 'allow' | 'deny'
  enabled       INTEGER NOT NULL DEFAULT 1
);

-- 8. Connection, onboarding, action, and revocation audit logs
CREATE TABLE IF NOT EXISTS audit_logs (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  ts            INTEGER NOT NULL,
  event         TEXT NOT NULL,
  actor_id      TEXT,
  key_id        TEXT,
  src_node_id   TEXT,
  dst_node_id   TEXT,
  asset_id      TEXT,
  caps          TEXT,
  detail        TEXT
);

-- 9. Optional ops connection config & credentials attached to any asset (SSH / MySQL / etc.)
CREATE TABLE IF NOT EXISTS asset_ops_configs (
  asset_id      TEXT PRIMARY KEY REFERENCES assets(id) ON DELETE CASCADE,
  config_json   TEXT NOT NULL DEFAULT '{}',
  updated_at    INTEGER NOT NULL DEFAULT 0
);

-- 10. Reusable SSH/Ops credential vault entries shared across multiple assets
CREATE TABLE IF NOT EXISTS ops_credentials (
  id          TEXT PRIMARY KEY,
  owner_id    TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name        TEXT NOT NULL,
  auth_kind   TEXT NOT NULL DEFAULT 'password', -- 'password' | 'private_key' | 'mfa'
  username    TEXT NOT NULL DEFAULT '',
  secret_json TEXT NOT NULL DEFAULT '{}',
  note        TEXT NOT NULL DEFAULT '',
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

-- 11. Cloud-synced parameterized SSH command snippets (supporting {{var}} placeholders)
CREATE TABLE IF NOT EXISTS ops_snippets (
  id          TEXT PRIMARY KEY,
  owner_id    TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name        TEXT NOT NULL,
  category    TEXT NOT NULL DEFAULT '常用',
  command     TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

-- 12. Scoped ops policy rules (asset / group / global Allow & Deny rules)
CREATE TABLE IF NOT EXISTS ops_policy_rules (
  id            TEXT PRIMARY KEY,
  owner_id      TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  scope_kind    TEXT NOT NULL,               -- 'asset' | 'group' | 'global'
  scope_id      TEXT NOT NULL DEFAULT '',
  resource_kind TEXT NOT NULL DEFAULT '',    -- '' | 'ssh' | 'mysql' | 'postgres' | 'sqlite' | 'redis' | 'docker' | 'sftp' | 'node' | <custom_slug>
  effect        TEXT NOT NULL,               -- 'allow' | 'deny'
  pattern       TEXT NOT NULL,
  note          TEXT NOT NULL DEFAULT '',
  created_by    TEXT NOT NULL DEFAULT 'cli',
  created_at    INTEGER NOT NULL
);

-- 13. User-defined custom ops asset types (HTTP / host-side credential injection templates)
CREATE TABLE IF NOT EXISTS ops_custom_types (
  owner_id         TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  slug             TEXT NOT NULL,
  name             TEXT NOT NULL,
  exec_mode        TEXT NOT NULL DEFAULT 'http',
  description      TEXT NOT NULL DEFAULT '',
  default_base_url TEXT NOT NULL DEFAULT '',
  spec_json        TEXT NOT NULL DEFAULT '{}',
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  PRIMARY KEY (owner_id, slug)
);

-- 13b. Account-level ops settings (e.g. 3-tier Skill SSH human review mode: none | risk | all)
CREATE TABLE IF NOT EXISTS ops_account_settings (
  account_id    TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  settings_json TEXT NOT NULL DEFAULT '{}',
  updated_at    INTEGER NOT NULL DEFAULT 0
);

-- 14. Lightweight Gateway: DNS Providers (e.g. Spaceship) with encrypted API credentials
CREATE TABLE IF NOT EXISTS gateway_dns_providers (
  id              TEXT PRIMARY KEY,
  owner_id        TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  provider        TEXT NOT NULL DEFAULT 'spaceship',
  api_base_url    TEXT NOT NULL DEFAULT '',
  credentials_enc TEXT NOT NULL DEFAULT '',
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
);

-- 15. Lightweight Gateway: SSL/TLS Certificates (Manual / ACME HTTP-01 / ACME DNS-01)
CREATE TABLE IF NOT EXISTS gateway_certs (
  id              TEXT PRIMARY KEY,
  owner_id        TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  domains_json    TEXT NOT NULL DEFAULT '[]',
  source          TEXT NOT NULL DEFAULT 'manual', -- 'manual' | 'acme_http01' | 'acme_dns01'
  dns_provider_id TEXT REFERENCES gateway_dns_providers(id) ON DELETE SET NULL,
  acme_email      TEXT NOT NULL DEFAULT '',
  acme_staging    INTEGER NOT NULL DEFAULT 0,
  cert_pem        TEXT NOT NULL,
  key_pem_enc     TEXT NOT NULL,
  not_before      INTEGER,
  not_after       INTEGER,
  issuer          TEXT NOT NULL DEFAULT '',
  auto_renew      INTEGER NOT NULL DEFAULT 1,
  last_error      TEXT NOT NULL DEFAULT '',
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
);

-- 16. Lightweight Gateway: Reverse Proxy Hosts (NPM-style + PeerLink Zero-Trust Upstreams)
CREATE TABLE IF NOT EXISTS gateway_routes (
  id                    TEXT PRIMARY KEY,
  owner_id              TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name                  TEXT NOT NULL,
  domains_json          TEXT NOT NULL DEFAULT '[]',
  path_prefix           TEXT NOT NULL DEFAULT '/',
  strip_prefix          INTEGER NOT NULL DEFAULT 0,
  upstream_kind         TEXT NOT NULL DEFAULT 'direct', -- 'direct' | 'peerlink' | 'self_console'
  upstream_scheme       TEXT NOT NULL DEFAULT 'http',   -- 'http' | 'https'
  upstream_host         TEXT NOT NULL DEFAULT '127.0.0.1',
  upstream_port         INTEGER NOT NULL DEFAULT 80,
  upstream_node_id      TEXT,
  upstream_tls_insecure INTEGER NOT NULL DEFAULT 0,
  cert_id               TEXT REFERENCES gateway_certs(id) ON DELETE SET NULL,
  force_https           INTEGER NOT NULL DEFAULT 0,
  websocket_enabled     INTEGER NOT NULL DEFAULT 1,
  preserve_host         INTEGER NOT NULL DEFAULT 0,
  custom_headers_json   TEXT NOT NULL DEFAULT '{}',
  auth_mode             TEXT NOT NULL DEFAULT 'none',   -- 'none' | 'basic' | 'moralink'
  auth_config_json      TEXT NOT NULL DEFAULT '{}',
  enabled               INTEGER NOT NULL DEFAULT 1,
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_access_keys_account ON access_keys(account_id);
CREATE INDEX IF NOT EXISTS idx_nodes_owner ON nodes(owner_id);
CREATE INDEX IF NOT EXISTS idx_assets_host_node ON assets(host_node_id);
CREATE INDEX IF NOT EXISTS idx_assets_owner ON assets(owner_id);
CREATE INDEX IF NOT EXISTS idx_link_rules_priority ON link_rules(priority, id);
CREATE INDEX IF NOT EXISTS idx_audit_logs_ts ON audit_logs(ts);
CREATE INDEX IF NOT EXISTS idx_audit_logs_asset_ts ON audit_logs(asset_id, ts);
CREATE INDEX IF NOT EXISTS idx_audit_logs_event_ts ON audit_logs(event, ts);
CREATE INDEX IF NOT EXISTS idx_ops_credentials_owner ON ops_credentials(owner_id);
CREATE INDEX IF NOT EXISTS idx_ops_snippets_owner ON ops_snippets(owner_id);
CREATE INDEX IF NOT EXISTS idx_ops_policy_rules_owner ON ops_policy_rules(owner_id, scope_kind, scope_id);
CREATE INDEX IF NOT EXISTS idx_ops_custom_types_owner ON ops_custom_types(owner_id, slug);
CREATE INDEX IF NOT EXISTS idx_gateway_dns_owner ON gateway_dns_providers(owner_id);
CREATE INDEX IF NOT EXISTS idx_gateway_certs_owner ON gateway_certs(owner_id);
CREATE INDEX IF NOT EXISTS idx_gateway_routes_owner ON gateway_routes(owner_id);
