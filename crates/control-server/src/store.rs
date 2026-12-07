//! SQLite storage layer for the personal control plane.

use crate::error::ServerError;
use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use astmora_control_proto::{
    AccessKeyKind, ActionSpec, AssetKind, DenyCode, GroupTopology, LinkDestination, LinkDirection,
    LinkPrincipal, LinkRule, Platform, RuleEffect,
};
use astmora_identity::{
    CapabilitySet, Ed25519PublicKey, NodeCode, NodeId, NodeKeypair, PortProtocol, X25519PublicKey,
};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64_URL};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const SCHEMA_SQL: &str = include_str!("schema.sql");
const ACCESS_KEY_HASH_DOMAIN: &[u8] = b"astmora-link/access-key/v1\0";
const OPS_SECRET_ENC_PREFIX: &str = "enc:v1:";
const OPS_SECRET_KDF_CONTEXT: &str = "astmora-control-server/ops-secret/v1";

pub(crate) fn is_protected_personal_mesh(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("personal-mesh")
}

pub(crate) fn is_reserved_virtual_group_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "默认分组" | "default" | "ungrouped" | "未分组" | "all" | "全部资产" | "全部分组"
    )
}

#[derive(Debug, Clone)]
pub struct AccountRecord {
    pub id: String,
    pub username: String,
    pub password_hash: String,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct AccessKeyRecord {
    pub id: String,
    pub key_hash: String,
    pub kind: AccessKeyKind,
    pub account_id: String,
    pub label: String,
    pub scope_group_id: Option<String>,
    pub scope_asset_ids: Option<Vec<String>>,
    pub caps_mask: CapabilitySet,
    pub max_uses: Option<i64>,
    pub used_count: i64,
    pub expires_at: Option<i64>,
    pub revoked: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct NodeRecord {
    pub id: NodeId,
    pub node_code: NodeCode,
    pub ed25519_pub: Ed25519PublicKey,
    pub x25519_pub: X25519PublicKey,
    pub owner_id: String,
    pub name: String,
    pub platform: Platform,
    pub virtual_ip: Option<String>,
    pub advertise_exit: bool,
    pub advertise_routes: Vec<String>,
    pub status: String,
    pub last_seen_at: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct AssetRecord {
    pub id: String,
    pub owner_id: String,
    pub kind: AssetKind,
    pub name: String,
    pub alias: String,
    /// `Some(node_id)` for registered terminal assets or assets reached via a Connector node;
    /// `None` for unregistered service assets (MySQL/Redis/Web) reachable directly from the Server.
    pub host_node_id: Option<NodeId>,
    pub is_primary_node: bool,
    pub target_host: Option<String>,
    pub target_port: Option<u16>,
    pub target_proto: PortProtocol,
    pub actions: Vec<ActionSpec>,
    pub tags: Vec<String>,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct GroupRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub topology: GroupTopology,
    pub default_caps: CapabilitySet,
    pub color: String,
    pub description: String,
    pub sort_order: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct AuditLogRecord {
    pub id: i64,
    pub ts: i64,
    pub event: String,
    pub actor_id: Option<String>,
    pub key_id: Option<String>,
    pub src_node_id: Option<String>,
    pub dst_node_id: Option<String>,
    pub asset_id: Option<String>,
    pub caps: Option<String>,
    pub detail: Option<String>,
}

pub struct ControlStore {
    conn: Connection,
    db_path: Option<PathBuf>,
    domain_id: String,
    overlay_cidr: String,
    server_key: NodeKeypair,
}

impl ControlStore {
    pub fn open(path: &Path, domain_id: impl Into<String>) -> Result<Self, ServerError> {
        Self::open_with_overlay_cidr(path, domain_id, None)
    }

    pub fn open_with_overlay_cidr(
        path: &Path,
        domain_id: impl Into<String>,
        overlay_cidr: Option<&str>,
    ) -> Result<Self, ServerError> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init_connection(conn, Some(path.to_path_buf()), domain_id.into(), overlay_cidr)
    }

    pub fn open_in_memory(domain_id: impl Into<String>) -> Result<Self, ServerError> {
        Self::open_in_memory_with_overlay_cidr(domain_id, None)
    }

    pub fn open_in_memory_with_overlay_cidr(
        domain_id: impl Into<String>,
        overlay_cidr: Option<&str>,
    ) -> Result<Self, ServerError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn, None, domain_id.into(), overlay_cidr)
    }

    fn init_connection(
        conn: Connection,
        db_path: Option<PathBuf>,
        domain_id: String,
        requested_overlay_cidr: Option<&str>,
    ) -> Result<Self, ServerError> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA_SQL)?;
        // Idempotent schema upgrade for existing databases created before `advertise_exit` / `advertise_routes`.
        let _ = conn.execute(
            "ALTER TABLE nodes ADD COLUMN advertise_exit INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE nodes ADD COLUMN advertise_routes TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        // Idempotent schema upgrade for existing databases created before group display metadata columns.
        let _ = conn.execute(
            "ALTER TABLE groups ADD COLUMN color TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE groups ADD COLUMN description TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE groups ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0",
            [],
        );

        let stored_domain: Option<String> = conn
            .query_row(
                "SELECT value FROM server_meta WHERE key = 'domain_id'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let final_domain = match stored_domain {
            Some(existing) => existing,
            None => {
                conn.execute(
                    "INSERT INTO server_meta(key, value) VALUES ('domain_id', ?1)",
                    params![&domain_id],
                )?;
                domain_id
            }
        };

        let stored_overlay: Option<String> = conn
            .query_row(
                "SELECT value FROM server_meta WHERE key = 'overlay_cidr'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let final_overlay = if let Some(req) = requested_overlay_cidr {
            let (net, pfx) = astmora_p2p::link::parse_overlay_cidr(req).ok_or_else(|| {
                ServerError::InvalidInput(format!(
                    "invalid --overlay-cidr '{req}' (expected IPv4 CIDR /8..=/30, e.g. 10.123.45.0/24)"
                ))
            })?;
            let canonical = format!("{net}/{pfx}");
            conn.execute(
                "INSERT INTO server_meta(key, value) VALUES ('overlay_cidr', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![&canonical],
            )?;
            canonical
        } else if let Some(existing) = stored_overlay
            .as_deref()
            .and_then(astmora_p2p::link::parse_overlay_cidr)
        {
            format!("{}/{}", existing.0, existing.1)
        } else {
            let default_cidr = astmora_p2p::link::DEFAULT_OVERLAY_CIDR.to_string();
            conn.execute(
                "INSERT INTO server_meta(key, value) VALUES ('overlay_cidr', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![&default_cidr],
            )?;
            default_cidr
        };
        let _ = astmora_p2p::link::set_overlay_cidr_str(&final_overlay);

        let server_key = load_or_init_server_key(&conn)?;
        Ok(Self {
            conn,
            db_path,
            domain_id: final_domain,
            overlay_cidr: final_overlay,
            server_key,
        })
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Cheap fingerprint of durable control-plane configuration/topology tables so standby Servers
    /// only download a full SQLite snapshot when actual durable state has changed (deliberately
    /// excludes high-churn `audit_logs` and `access_keys.used_count`, which replicate lazily).
    pub fn state_fingerprint(&self) -> Result<String, ServerError> {
        let sql = "SELECT
            (SELECT COUNT(*) || ':' || COALESCE(MAX(created_at),0) FROM accounts),
            (SELECT COUNT(*) || ':' || COALESCE(SUM(revoked),0) FROM access_keys),
            (SELECT COUNT(*) || ':' || COALESCE(SUM(advertise_exit),0) || ':' || COALESCE(GROUP_CONCAT(id || ':' || status || ':' || name || ':' || COALESCE(virtual_ip,'') || ':' || COALESCE(advertise_routes,'[]'), ','), '') FROM nodes),
            (SELECT COUNT(*) || ':' || COALESCE(GROUP_CONCAT(id || ':' || status || ':' || name || ':' || alias || ':' || COALESCE(target_host,'') || ':' || COALESCE(target_port,0) || ':' || COALESCE(tags_json,'[]'), ','), '') FROM assets),
            (SELECT COUNT(*) || ':' || COALESCE(GROUP_CONCAT(id || ':' || name || ':' || topology || ':' || COALESCE(color,'') || ':' || COALESCE(description,'') || ':' || sort_order, ','), '') FROM (SELECT id, name, topology, color, description, sort_order FROM groups ORDER BY id)),
            (SELECT COUNT(*) || ':' || COALESCE(GROUP_CONCAT(group_id || ':' || asset_id || ':' || caps_mask, ','), '') FROM (SELECT group_id, asset_id, caps_mask FROM group_assets ORDER BY group_id, asset_id)),
            (SELECT COUNT(*) || ':' || COALESCE(SUM(enabled),0) FROM link_rules),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM asset_ops_configs),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM ops_credentials),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM ops_snippets),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(created_at),0) FROM ops_policy_rules),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM ops_custom_types),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM ops_account_settings),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM gateway_routes),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM gateway_certs),
            (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at),0) FROM gateway_dns_providers)";
        let parts: Vec<String> = self.conn.query_row(sql, [], |r| {
            Ok(vec![
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
                r.get::<_, String>(15)?,
            ])
        })?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(self.domain_id.as_bytes());
        hasher.update(b"|");
        hasher.update(self.overlay_cidr.as_bytes());
        hasher.update(self.server_root_pubkey().as_bytes());
        for p in parts {
            hasher.update(b"|");
            hasher.update(p.as_bytes());
        }
        Ok(hasher.finalize().to_hex().to_string())
    }

    /// Exports a consistent, WAL-folded standalone SQLite snapshot using `VACUUM INTO`, returning
    /// `(sqlite_bytes, blake3_hex)`.
    pub fn export_snapshot_bytes(&self) -> Result<(Vec<u8>, String), ServerError> {
        let base_dir = self
            .db_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let tmp_path = base_dir.join(format!(".astmora-snap-{}.db", Uuid::now_v7().simple()));
        let _ = std::fs::remove_file(&tmp_path);
        let tmp_str = tmp_path.to_string_lossy().to_string();
        let res = self.conn.execute("VACUUM INTO ?1", params![&tmp_str]);
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        let bytes = std::fs::read(&tmp_path)
            .map_err(|e| ServerError::InvalidInput(format!("read snapshot failed: {e}")))?;
        let _ = std::fs::remove_file(&tmp_path);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok((bytes, hash))
    }

    /// Atomically replaces this file-backed `ControlStore` with a verified snapshot received from
    /// the Active cluster leader. Validates SQLite integrity, schema, and `domain_id` first.
    pub fn replace_from_snapshot(&mut self, bytes: &[u8]) -> Result<String, ServerError> {
        let Some(target_path) = self.db_path.clone() else {
            return Err(ServerError::InvalidInput(
                "cannot hot-reload snapshot into an in-memory ControlStore".into(),
            ));
        };
        if bytes.len() < 100 || !bytes.starts_with(b"SQLite format 3\0") {
            return Err(ServerError::InvalidInput(
                "invalid SQLite snapshot payload".into(),
            ));
        }
        let parent = target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| ServerError::InvalidInput(format!("create db dir failed: {e}")))?;
        let tmp_path = parent.join(format!(".astmora-sync-{}.db", Uuid::now_v7().simple()));
        std::fs::write(&tmp_path, bytes)
            .map_err(|e| ServerError::InvalidInput(format!("write temp snapshot failed: {e}")))?;

        // Validate the downloaded snapshot before touching the live DB file.
        let validated = match ControlStore::open(&tmp_path, self.domain_id.clone()) {
            Ok(s) => s,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                let _ = std::fs::remove_file(format!("{}-wal", tmp_path.display()));
                let _ = std::fs::remove_file(format!("{}-shm", tmp_path.display()));
                return Err(e);
            }
        };
        if validated.domain_id != self.domain_id {
            let got_domain = validated.domain_id.clone();
            drop(validated);
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::remove_file(format!("{}-wal", tmp_path.display()));
            let _ = std::fs::remove_file(format!("{}-shm", tmp_path.display()));
            return Err(ServerError::InvalidInput(format!(
                "snapshot domain mismatch: expected '{}', got '{}'",
                self.domain_id, got_domain
            )));
        }
        drop(validated);
        let _ = std::fs::remove_file(format!("{}-wal", tmp_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", tmp_path.display()));

        // Close current SQLite connection cleanly before replacing file + stale WAL/SHM.
        let placeholder = Connection::open_in_memory()?;
        let old_conn = std::mem::replace(&mut self.conn, placeholder);
        drop(old_conn);
        let _ = std::fs::remove_file(format!("{}-wal", target_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", target_path.display()));

        if let Err(e) = std::fs::rename(&tmp_path, &target_path) {
            // Rollback: reopen previous DB if rename failed.
            let _ = std::fs::remove_file(&tmp_path);
            if let Ok(reopened) = ControlStore::open(&target_path, self.domain_id.clone()) {
                *self = reopened;
            }
            return Err(ServerError::InvalidInput(format!(
                "atomic rename snapshot failed: {e}"
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&target_path, std::fs::Permissions::from_mode(0o600));
        }
        let fresh = ControlStore::open(&target_path, self.domain_id.clone())?;
        let fp = fresh.state_fingerprint()?;
        *self = fresh;
        Ok(fp)
    }

    pub fn domain_id(&self) -> &str {
        &self.domain_id
    }

    pub fn overlay_cidr(&self) -> &str {
        &self.overlay_cidr
    }

    pub fn server_key(&self) -> &NodeKeypair {
        &self.server_key
    }

    pub fn server_root_pubkey(&self) -> Ed25519PublicKey {
        self.server_key.ed25519_public()
    }

    fn ops_secret_key(&self) -> [u8; 32] {
        blake3::derive_key(
            OPS_SECRET_KDF_CONTEXT,
            &*self.server_key.ed25519_secret_bytes(),
        )
    }

    fn seal_ops_secret(&self, plaintext: &str) -> Result<String, ServerError> {
        if plaintext.starts_with(OPS_SECRET_ENC_PREFIX) {
            return Ok(plaintext.to_owned());
        }
        let key = self.ops_secret_key();
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| ServerError::InvalidInput(format!("ops secret cipher init failed: {e}")))?;
        let mut nonce_bytes = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_bytes())
            .map_err(|e| ServerError::InvalidInput(format!("ops secret encrypt failed: {e}")))?;
        let mut buf = Vec::with_capacity(12 + ciphertext.len());
        buf.extend_from_slice(&nonce_bytes);
        buf.extend_from_slice(&ciphertext);
        Ok(format!("{OPS_SECRET_ENC_PREFIX}{}", B64.encode(buf)))
    }

    fn open_ops_secret(&self, stored: &str) -> Result<String, ServerError> {
        let Some(encoded) = stored.strip_prefix(OPS_SECRET_ENC_PREFIX) else {
            return Ok(stored.to_owned());
        };
        let raw = B64
            .decode(encoded)
            .map_err(|e| ServerError::InvalidInput(format!("ops secret decode failed: {e}")))?;
        if raw.len() < 13 {
            return Err(ServerError::InvalidInput(
                "encrypted ops secret payload truncated".to_owned(),
            ));
        }
        let key = self.ops_secret_key();
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| ServerError::InvalidInput(format!("ops secret cipher init failed: {e}")))?;
        let nonce = Nonce::from_slice(&raw[..12]);
        let plain = cipher
            .decrypt(nonce, &raw[12..])
            .map_err(|e| ServerError::InvalidInput(format!("ops secret decrypt failed: {e}")))?;
        String::from_utf8(plain)
            .map_err(|e| ServerError::InvalidInput(format!("decrypted ops secret not utf8: {e}")))
    }

    pub fn create_account(
        &self,
        username: &str,
        password: &str,
        now_ts: i64,
    ) -> Result<AccountRecord, ServerError> {
        let id = format!("acc_{}", Uuid::now_v7().simple());
        let password_hash = hash_password(password)?;
        self.conn.execute(
            "INSERT INTO accounts(id, username, password_hash, status, created_at)
             VALUES (?1, ?2, ?3, 'active', ?4)",
            params![&id, username.trim(), &password_hash, now_ts],
        )?;
        Ok(AccountRecord {
            id,
            username: username.trim().to_string(),
            password_hash,
            status: "active".to_string(),
            created_at: now_ts,
        })
    }

    pub fn get_account_by_username(
        &self,
        username: &str,
    ) -> Result<Option<AccountRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, username, password_hash, status, created_at
                 FROM accounts WHERE username = ?1",
                params![username.trim()],
                |r| {
                    Ok(AccountRecord {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        password_hash: r.get(2)?,
                        status: r.get(3)?,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_account(&self, id: &str) -> Result<Option<AccountRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, username, password_hash, status, created_at
                 FROM accounts WHERE id = ?1",
                params![id],
                |r| {
                    Ok(AccountRecord {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        password_hash: r.get(2)?,
                        status: r.get(3)?,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_account_status(&self, account_id: &str, status: &str) -> Result<(), ServerError> {
        self.conn.execute(
            "UPDATE accounts SET status = ?1 WHERE id = ?2",
            params![status, account_id],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_access_key(
        &self,
        kind: AccessKeyKind,
        account_id: &str,
        label: &str,
        scope_group_id: Option<&str>,
        scope_asset_ids: Option<&[String]>,
        caps_mask: &CapabilitySet,
        max_uses: Option<i64>,
        expires_at: Option<i64>,
        now_ts: i64,
    ) -> Result<(AccessKeyRecord, String), ServerError> {
        let id = format!("key_{}", Uuid::now_v7().simple());
        let raw_key = generate_raw_access_key(kind);
        let key_hash = hash_access_key(&raw_key);
        let scope_assets_json = scope_asset_ids.map(serde_json::to_string).transpose()?;
        let caps_json = serde_json::to_string(caps_mask)?;

        self.conn.execute(
            "INSERT INTO access_keys(
                id, key_hash, kind, account_id, label, scope_group_id, scope_asset_ids,
                caps_mask, max_uses, used_count, expires_at, revoked, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, 0, ?11)",
            params![
                &id,
                &key_hash,
                kind.as_str(),
                account_id,
                label,
                scope_group_id,
                scope_assets_json,
                &caps_json,
                max_uses,
                expires_at,
                now_ts,
            ],
        )?;

        Ok((
            AccessKeyRecord {
                id,
                key_hash,
                kind,
                account_id: account_id.to_string(),
                label: label.to_string(),
                scope_group_id: scope_group_id.map(str::to_string),
                scope_asset_ids: scope_asset_ids.map(|s| s.to_vec()),
                caps_mask: caps_mask.clone(),
                max_uses,
                used_count: 0,
                expires_at,
                revoked: false,
                created_at: now_ts,
            },
            raw_key,
        ))
    }

    pub fn get_access_key_by_raw(
        &self,
        raw_key: &str,
    ) -> Result<Option<AccessKeyRecord>, ServerError> {
        let hash = hash_access_key(raw_key);
        self.conn
            .query_row(
                "SELECT id, key_hash, kind, account_id, label, scope_group_id, scope_asset_ids,
                        caps_mask, max_uses, used_count, expires_at, revoked, created_at
                 FROM access_keys WHERE key_hash = ?1",
                params![hash],
                row_to_access_key,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_access_key_by_id(
        &self,
        key_id: &str,
    ) -> Result<Option<AccessKeyRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, key_hash, kind, account_id, label, scope_group_id, scope_asset_ids,
                        caps_mask, max_uses, used_count, expires_at, revoked, created_at
                 FROM access_keys WHERE id = ?1",
                params![key_id],
                row_to_access_key,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn increment_access_key_uses(&self, key_id: &str) -> Result<(), ServerError> {
        self.conn.execute(
            "UPDATE access_keys SET used_count = used_count + 1 WHERE id = ?1",
            params![key_id],
        )?;
        Ok(())
    }

    pub fn revoke_access_key(
        &self,
        account_id: &str,
        key_id: &str,
    ) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "UPDATE access_keys SET revoked = 1 WHERE id = ?1 AND account_id = ?2",
            params![key_id, account_id],
        )?;
        Ok(affected > 0)
    }

    pub fn allocate_virtual_ip(&self) -> Result<String, ServerError> {
        let mut stmt = self
            .conn
            .prepare("SELECT virtual_ip FROM nodes WHERE virtual_ip IS NOT NULL")?;
        let used: HashSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        let (net, pfx) = astmora_p2p::link::parse_overlay_cidr(&self.overlay_cidr)
            .unwrap_or((std::net::Ipv4Addr::new(10, 123, 45, 0), 24));
        let start = u32::from(net).saturating_add(1);
        let mask = !0u32 << (32 - pfx);
        let broadcast = u32::from(net) | !mask;
        let end = broadcast.saturating_sub(1);
        for candidate in start..=end {
            let octets = candidate.to_be_bytes();
            // Skip `.0` and `.255` host octets even inside wider subnets (e.g. /10, /16).
            if octets[3] == 0 || octets[3] == 255 {
                continue;
            }
            let ip = std::net::Ipv4Addr::from(candidate).to_string();
            if !used.contains(&ip) {
                return Ok(ip);
            }
        }
        Err(ServerError::VirtualIpExhausted)
    }

    pub fn set_node_virtual_ip(
        &self,
        node_id: &NodeId,
        virtual_ip: &str,
    ) -> Result<(), ServerError> {
        let ip: std::net::Ipv4Addr = virtual_ip
            .trim()
            .parse()
            .map_err(|_| ServerError::InvalidInput(format!("invalid virtual_ip '{virtual_ip}'")))?;
        let (net, pfx) = astmora_p2p::link::parse_overlay_cidr(&self.overlay_cidr)
            .unwrap_or((std::net::Ipv4Addr::new(10, 123, 45, 0), 24));
        let mask = !0u32 << (32 - pfx);
        if (u32::from(ip) & mask) != u32::from(net) || ip.octets()[3] == 0 || ip.octets()[3] == 255
        {
            return Err(ServerError::InvalidInput(format!(
                "virtual_ip {ip} is outside overlay CIDR {}",
                self.overlay_cidr
            )));
        }
        self.conn.execute(
            "UPDATE nodes SET virtual_ip = ?1 WHERE id = ?2",
            params![ip.to_string(), node_id.to_string()],
        )?;
        Ok(())
    }

    pub fn allocate_node_code(&self, pubkey: &Ed25519PublicKey) -> Result<NodeCode, ServerError> {
        let base = NodeCode::from_ed25519_hint(pubkey).as_u32();
        for offset in 0..1000u32 {
            let candidate_num = 100_000_000 + ((base - 100_000_000 + offset) % 900_000_000);
            let candidate = NodeCode::from_raw(candidate_num)?;
            let exists: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM nodes WHERE node_code = ?1",
                    params![candidate.canonical_digits()],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Ok(candidate);
            }
        }
        Err(ServerError::InvalidInput(
            "unable to allocate unique 9-digit node code".into(),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_node(
        &self,
        ed25519_pub: Ed25519PublicKey,
        x25519_pub: X25519PublicKey,
        owner_id: &str,
        name: &str,
        platform: Platform,
        now_ts: i64,
    ) -> Result<NodeRecord, ServerError> {
        let id = ed25519_pub.node_id();
        let node_code = self.allocate_node_code(&ed25519_pub)?;
        let virtual_ip = self.allocate_virtual_ip()?;
        self.conn.execute(
            "INSERT INTO nodes(
                id, node_code, ed25519_pub, x25519_pub, owner_id, name, platform,
                virtual_ip, status, last_seen_at, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active', ?9, ?9)",
            params![
                id.to_string(),
                node_code.canonical_digits(),
                ed25519_pub.to_base64(),
                x25519_pub.to_base64(),
                owner_id,
                name.trim(),
                platform.as_str(),
                &virtual_ip,
                now_ts,
            ],
        )?;
        Ok(NodeRecord {
            id,
            node_code,
            ed25519_pub,
            x25519_pub,
            owner_id: owner_id.to_string(),
            name: name.trim().to_string(),
            platform,
            virtual_ip: Some(virtual_ip),
            advertise_exit: false,
            advertise_routes: Vec::new(),
            status: "active".to_string(),
            last_seen_at: now_ts,
            created_at: now_ts,
        })
    }

    pub fn get_node(&self, node_id: &NodeId) -> Result<Option<NodeRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, node_code, ed25519_pub, x25519_pub, owner_id, name, platform,
                        virtual_ip, status, last_seen_at, created_at, advertise_exit, advertise_routes
                 FROM nodes WHERE id = ?1",
                params![node_id.to_string()],
                row_to_node,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_node_status(&self, node_id: &NodeId, status: &str) -> Result<(), ServerError> {
        self.conn.execute(
            "UPDATE nodes SET status = ?1 WHERE id = ?2",
            params![status, node_id.to_string()],
        )?;
        Ok(())
    }

    pub fn set_node_advertise_exit(
        &self,
        node_id: &NodeId,
        advertise_exit: bool,
    ) -> Result<(), ServerError> {
        self.conn.execute(
            "UPDATE nodes SET advertise_exit = ?1 WHERE id = ?2",
            params![i64::from(advertise_exit), node_id.to_string()],
        )?;
        Ok(())
    }

    pub fn set_node_advertise_routes(
        &self,
        node_id: &NodeId,
        advertise_routes: &[String],
    ) -> Result<(), ServerError> {
        let json = serde_json::to_string(advertise_routes).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "UPDATE nodes SET advertise_routes = ?1 WHERE id = ?2",
            params![json, node_id.to_string()],
        )?;
        Ok(())
    }

    pub fn update_node_last_seen(&self, node_id: &NodeId, now_ts: i64) -> Result<(), ServerError> {
        self.conn.execute(
            "UPDATE nodes SET last_seen_at = ?1 WHERE id = ?2",
            params![now_ts, node_id.to_string()],
        )?;
        Ok(())
    }

    pub fn update_node_identity_meta(
        &self,
        node_id: &NodeId,
        x25519_pub: X25519PublicKey,
        name: &str,
        platform: Platform,
        now_ts: i64,
    ) -> Result<NodeRecord, ServerError> {
        self.conn.execute(
            "UPDATE nodes
             SET x25519_pub = ?1, name = ?2, platform = ?3, status = 'active', last_seen_at = ?4
             WHERE id = ?5",
            params![
                x25519_pub.to_base64(),
                name.trim(),
                platform.as_str(),
                now_ts,
                node_id.to_string(),
            ],
        )?;
        self.get_node(node_id)?
            .ok_or_else(|| ServerError::NodeNotFound(node_id.to_string()))
    }

    pub fn update_primary_asset_meta(
        &self,
        asset_id: &str,
        kind: AssetKind,
        name: &str,
        actions: &[ActionSpec],
    ) -> Result<AssetRecord, ServerError> {
        let actions_json = serde_json::to_string(actions)?;
        self.conn.execute(
            "UPDATE assets
             SET kind = ?1, name = ?2, actions_json = ?3, status = 'active'
             WHERE id = ?4",
            params![kind.as_str(), name.trim(), &actions_json, asset_id],
        )?;
        self.get_asset(asset_id)?
            .ok_or_else(|| ServerError::AssetNotFound(asset_id.to_string()))
    }

    pub fn update_primary_asset_actions(
        &self,
        node_id: &NodeId,
        actions: &[ActionSpec],
    ) -> Result<(), ServerError> {
        let json = serde_json::to_string(actions)?;
        self.conn.execute(
            "UPDATE assets SET actions_json = ?1 WHERE host_node_id = ?2 AND is_primary_node = 1",
            params![json, node_id.to_string()],
        )?;
        Ok(())
    }

    /// Ensures a controller node (e.g. `moralink` or Console app authenticated with a personal
    /// access key) exists in `nodes` so it can receive signed `CapabilityTicket` grants.
    pub fn ensure_controller_node(
        &self,
        ed25519_pub: Ed25519PublicKey,
        x25519_pub: X25519PublicKey,
        owner_id: &str,
        name: &str,
        platform: Platform,
        now_ts: i64,
    ) -> Result<NodeRecord, ServerError> {
        let id = ed25519_pub.node_id();
        if let Some(existing) = self.get_node(&id)? {
            if existing.owner_id != owner_id {
                return Err(ServerError::AccessDenied {
                    code: DenyCode::Unauthorized,
                    reason: "node identity belongs to a different account".into(),
                });
            }
            if existing.status != "active" {
                return Err(ServerError::NodeDisabled(id.to_string()));
            }
            self.update_node_last_seen(&id, now_ts)?;
            return Ok(existing);
        }
        self.insert_node(ed25519_pub, x25519_pub, owner_id, name, platform, now_ts)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_asset(
        &self,
        owner_id: &str,
        kind: AssetKind,
        name: &str,
        alias: &str,
        host_node_id: Option<NodeId>,
        is_primary_node: bool,
        target_host: Option<&str>,
        target_port: Option<u16>,
        target_proto: PortProtocol,
        actions: &[ActionSpec],
        tags: &[String],
        now_ts: i64,
    ) -> Result<AssetRecord, ServerError> {
        let id = format!("ast_{}", Uuid::now_v7().simple());
        let actions_json = serde_json::to_string(actions)?;
        let tags_json = serde_json::to_string(tags)?;
        let proto_str = match target_proto {
            PortProtocol::Tcp => "tcp",
            PortProtocol::Udp => "udp",
            PortProtocol::Any => "any",
        };
        let norm_host = target_host
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty());
        let host_node_s = host_node_id.map(|id| id.to_string());

        self.conn.execute(
            "INSERT INTO assets(
                id, owner_id, kind, name, alias, host_node_id, is_primary_node,
                target_host, target_port, target_proto, actions_json, tags_json, status, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'active', ?13)",
            params![
                &id,
                owner_id,
                kind.as_str(),
                name.trim(),
                alias.trim(),
                host_node_s.as_deref(),
                if is_primary_node { 1 } else { 0 },
                norm_host.as_deref(),
                target_port.map(i64::from),
                proto_str,
                &actions_json,
                &tags_json,
                now_ts,
            ],
        )?;
        Ok(AssetRecord {
            id,
            owner_id: owner_id.to_string(),
            kind,
            name: name.trim().to_string(),
            alias: alias.trim().to_string(),
            host_node_id,
            is_primary_node,
            target_host: norm_host,
            target_port,
            target_proto,
            actions: actions.to_vec(),
            tags: tags.to_vec(),
            status: "active".to_string(),
            created_at: now_ts,
        })
    }

    pub fn get_asset(&self, asset_id: &str) -> Result<Option<AssetRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, owner_id, kind, name, alias, host_node_id, is_primary_node,
                        target_host, target_port, target_proto, actions_json, tags_json,
                        status, created_at
                 FROM assets WHERE id = ?1",
                params![asset_id],
                row_to_asset,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_primary_asset_for_node(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<AssetRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, owner_id, kind, name, alias, host_node_id, is_primary_node,
                        target_host, target_port, target_proto, actions_json, tags_json,
                        status, created_at
                 FROM assets WHERE host_node_id = ?1 AND is_primary_node = 1",
                params![node_id.to_string()],
                row_to_asset,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_assets_by_owner(&self, owner_id: &str) -> Result<Vec<AssetRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, kind, name, alias, host_node_id, is_primary_node,
                    target_host, target_port, target_proto, actions_json, tags_json,
                    status, created_at
             FROM assets WHERE owner_id = ?1 AND status = 'active' ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![owner_id], row_to_asset)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub fn update_asset(
        &self,
        owner_id: &str,
        asset_id: &str,
        name: Option<&str>,
        alias: Option<&str>,
        tags: Option<&[String]>,
        target_host: Option<Option<&str>>,
        target_port: Option<Option<u16>>,
        connector_node_id: Option<Option<NodeId>>,
    ) -> Result<AssetRecord, ServerError> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<AssetRecord, ServerError> {
            let Some(mut asset) = self.get_asset(asset_id)? else {
                return Err(ServerError::AssetNotFound(asset_id.to_string()));
            };
            if asset.owner_id != owner_id {
                return Err(ServerError::AssetNotFound(asset_id.to_string()));
            }
            if let Some(raw_name) = name {
                let trimmed = raw_name.trim();
                if trimmed.is_empty() {
                    return Err(ServerError::InvalidInput("资产名称不能为空".into()));
                }
                if trimmed.chars().count() > 80 {
                    return Err(ServerError::InvalidInput("资产名称最长 80 个字符".into()));
                }
                asset.name = trimmed.to_string();
            }
            if let Some(raw_alias) = alias {
                let trimmed = raw_alias.trim();
                if trimmed.chars().count() > 80 {
                    return Err(ServerError::InvalidInput("资产别名最长 80 个字符".into()));
                }
                asset.alias = trimmed.to_string();
            }
            if let Some(raw_tags) = tags {
                let mut clean_tags: Vec<String> = Vec::new();
                let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                for raw in raw_tags {
                    let t = raw.trim();
                    if t.is_empty() {
                        continue;
                    }
                    if t.chars().count() > 32 {
                        return Err(ServerError::InvalidInput("单个标签最长 32 个字符".into()));
                    }
                    let key = t.to_ascii_lowercase();
                    if seen.insert(key) {
                        clean_tags.push(t.to_string());
                        if clean_tags.len() > 32 {
                            return Err(ServerError::InvalidInput("单个资产最多支持 32 个标签".into()));
                        }
                    }
                }
                asset.tags = clean_tags;
            }
            if target_host.is_some() || target_port.is_some() || connector_node_id.is_some() {
                if asset.is_primary_node {
                    return Err(ServerError::InvalidInput(
                        "主机节点资产不支持修改目标地址、端口或代理路由".into(),
                    ));
                }
                if let Some(host_opt) = target_host {
                    let norm = host_opt
                        .map(|h| h.trim().to_ascii_lowercase())
                        .filter(|h| !h.is_empty());
                    if let Some(ref h) = norm
                        && h.chars().count() > 253
                    {
                        return Err(ServerError::InvalidInput("目标地址长度不能超过 253 个字符".into()));
                    }
                    asset.target_host = norm;
                }
                if let Some(port_opt) = target_port {
                    if port_opt == Some(0) {
                        return Err(ServerError::InvalidInput("目标端口必须在 1-65535 之间".into()));
                    }
                    asset.target_port = port_opt;
                }
                if let Some(conn_opt) = connector_node_id {
                    asset.host_node_id = conn_opt;
                }
            }
            let tags_json = serde_json::to_string(&asset.tags)?;
            let host_node_id_str = asset.host_node_id.map(|n| n.to_string());
            self.conn.execute(
                "UPDATE assets
                 SET name = ?1, alias = ?2, tags_json = ?3, target_host = ?4, target_port = ?5, host_node_id = ?6
                 WHERE id = ?7 AND owner_id = ?8",
                params![
                    &asset.name,
                    &asset.alias,
                    &tags_json,
                    asset.target_host.as_deref(),
                    asset.target_port.map(i64::from),
                    host_node_id_str.as_deref(),
                    &asset.id,
                    owner_id,
                ],
            )?;
            if name.is_some()
                && asset.is_primary_node
                && let Some(nid) = asset.host_node_id
            {
                self.conn.execute(
                    "UPDATE nodes SET name = ?1 WHERE id = ?2 AND owner_id = ?3",
                    params![&asset.name, nid.to_string(), owner_id],
                )?;
            }
            Ok(asset)
        })();
        match res {
            Ok(out) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(out)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Atomically deletes an asset inside `BEGIN IMMEDIATE ... COMMIT`:
    /// - Cleans up asset-scoped `ops_policy_rules` and `link_rules`
    /// - Deletes the `assets` row (cascades `group_assets` and `asset_ops_configs`)
    /// - For primary node assets, also removes node-scoped `link_rules` and deletes the `nodes` row
    ///   (foreign keys set `host_node_id = NULL` on any connector-attached external assets)
    pub fn delete_asset(
        &self,
        owner_id: &str,
        asset_id: &str,
    ) -> Result<(AssetRecord, Option<NodeId>), ServerError> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(AssetRecord, Option<NodeId>), ServerError> {
            let Some(asset) = self.get_asset(asset_id)? else {
                return Err(ServerError::AssetNotFound(asset_id.to_string()));
            };
            if asset.owner_id != owner_id {
                return Err(ServerError::AssetNotFound(asset_id.to_string()));
            }
            self.conn.execute(
                "DELETE FROM ops_policy_rules WHERE owner_id = ?1 AND scope_kind = 'asset' AND scope_id = ?2",
                params![owner_id, asset_id],
            )?;
            self.conn.execute(
                "DELETE FROM link_rules WHERE dst_type = 'asset' AND dst_id = ?1",
                params![asset_id],
            )?;
            let deleted_node_id = if asset.is_primary_node {
                asset.host_node_id
            } else {
                None
            };
            if let Some(nid) = deleted_node_id {
                let nid_s = nid.to_string();
                self.conn.execute(
                    "DELETE FROM link_rules
                     WHERE (src_type = 'node' AND src_id = ?1)
                        OR (dst_type = 'node' AND dst_id = ?1)",
                    params![&nid_s],
                )?;
            }
            self.conn.execute(
                "DELETE FROM assets WHERE id = ?1 AND owner_id = ?2",
                params![asset_id, owner_id],
            )?;
            if let Some(nid) = deleted_node_id {
                self.conn.execute(
                    "DELETE FROM nodes WHERE id = ?1 AND owner_id = ?2",
                    params![nid.to_string(), owner_id],
                )?;
            }
            Ok((asset, deleted_node_id))
        })();
        match res {
            Ok(out) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(out)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    pub fn create_group(
        &self,
        owner_id: &str,
        name: &str,
        topology: GroupTopology,
        default_caps: &CapabilitySet,
        now_ts: i64,
    ) -> Result<GroupRecord, ServerError> {
        self.create_group_with_meta(owner_id, name, topology, default_caps, "", "", 0, now_ts)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_group_with_meta(
        &self,
        owner_id: &str,
        name: &str,
        topology: GroupTopology,
        default_caps: &CapabilitySet,
        color: &str,
        description: &str,
        sort_order: i64,
        now_ts: i64,
    ) -> Result<GroupRecord, ServerError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(ServerError::InvalidInput("分组名称不能为空".into()));
        }
        if trimmed.chars().count() > 64 {
            return Err(ServerError::InvalidInput("分组名称最长 64 个字符".into()));
        }
        if is_reserved_virtual_group_name(trimmed) {
            return Err(ServerError::InvalidInput(format!(
                "分组名称 `{trimmed}` 为系统保留虚拟分组名，请更换其他名称"
            )));
        }
        if is_protected_personal_mesh(trimmed) && topology != GroupTopology::Mesh {
            return Err(ServerError::InvalidInput(
                "内置互联分组 `personal-mesh` 拓扑模式必须为 mesh".into(),
            ));
        }
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM groups WHERE LOWER(name) = LOWER(?1)",
                params![trimmed],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Err(ServerError::InvalidInput(format!(
                "分组名称 `{trimmed}` 已存在"
            )));
        }
        let id = format!("grp_{}", Uuid::now_v7().simple());
        let caps_json = serde_json::to_string(default_caps)?;
        let clean_color = color.trim().chars().take(32).collect::<String>();
        let clean_desc = description.trim().chars().take(256).collect::<String>();
        self.conn.execute(
            "INSERT INTO groups(id, owner_id, name, topology, default_caps, color, description, sort_order, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                &id,
                owner_id,
                trimmed,
                topology.as_str(),
                &caps_json,
                &clean_color,
                &clean_desc,
                sort_order,
                now_ts
            ],
        )?;
        Ok(GroupRecord {
            id,
            owner_id: owner_id.to_string(),
            name: trimmed.to_string(),
            topology,
            default_caps: default_caps.clone(),
            color: clean_color,
            description: clean_desc,
            sort_order,
            created_at: now_ts,
        })
    }

    pub fn get_group(&self, group_id: &str) -> Result<Option<GroupRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, owner_id, name, topology, default_caps, color, description, sort_order, created_at
                 FROM groups WHERE id = ?1",
                params![group_id],
                |r| {
                    let topo_s: String = r.get(3)?;
                    let def_caps_s: String = r.get(4)?;
                    let topology = GroupTopology::parse(&topo_s).unwrap_or(GroupTopology::Isolated);
                    let default_caps: CapabilitySet =
                        serde_json::from_str(&def_caps_s).unwrap_or_default();
                    Ok(GroupRecord {
                        id: r.get(0)?,
                        owner_id: r.get(1)?,
                        name: r.get(2)?,
                        topology,
                        default_caps,
                        color: r.get(5)?,
                        description: r.get(6)?,
                        sort_order: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_group(
        &self,
        owner_id: &str,
        group_id: &str,
        name: Option<&str>,
        topology: Option<GroupTopology>,
        color: Option<&str>,
        description: Option<&str>,
        sort_order: Option<i64>,
    ) -> Result<GroupRecord, ServerError> {
        let Some(mut grp) = self.get_group(group_id)? else {
            return Err(ServerError::GroupNotFound(group_id.to_string()));
        };
        if grp.owner_id != owner_id {
            return Err(ServerError::GroupNotFound(group_id.to_string()));
        }
        let protected_mesh = is_protected_personal_mesh(&grp.name);
        if protected_mesh {
            if let Some(raw_name) = name {
                let trimmed = raw_name.trim();
                if trimmed != grp.name {
                    return Err(ServerError::InvalidInput(
                        "内置互联分组 `personal-mesh` 受保护，禁止重命名".into(),
                    ));
                }
            }
            if let Some(topo) = topology
                && topo != GroupTopology::Mesh
            {
                return Err(ServerError::InvalidInput(
                    "内置互联分组 `personal-mesh` 受保护，拓扑模式必须保持为 mesh".into(),
                ));
            }
        }
        if let Some(raw_name) = name {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                return Err(ServerError::InvalidInput("分组名称不能为空".into()));
            }
            if trimmed.chars().count() > 64 {
                return Err(ServerError::InvalidInput("分组名称最长 64 个字符".into()));
            }
            if is_reserved_virtual_group_name(trimmed) {
                return Err(ServerError::InvalidInput(format!(
                    "分组名称 `{trimmed}` 为系统保留虚拟分组名，请更换其他名称"
                )));
            }
            let final_topo = topology.unwrap_or(grp.topology);
            if is_protected_personal_mesh(trimmed) && final_topo != GroupTopology::Mesh {
                return Err(ServerError::InvalidInput(
                    "内置互联分组 `personal-mesh` 拓扑模式必须为 mesh".into(),
                ));
            }
            let conflict: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM groups WHERE LOWER(name) = LOWER(?1) AND id != ?2",
                    params![trimmed, group_id],
                    |r| r.get(0),
                )
                .optional()?;
            if conflict.is_some() {
                return Err(ServerError::InvalidInput(format!(
                    "分组名称 `{trimmed}` 已存在"
                )));
            }
            grp.name = trimmed.to_string();
        }
        if let Some(topo) = topology {
            grp.topology = topo;
        }
        if let Some(c) = color {
            grp.color = c.trim().chars().take(32).collect();
        }
        if let Some(d) = description {
            grp.description = d.trim().chars().take(256).collect();
        }
        if let Some(order) = sort_order {
            grp.sort_order = order;
        }
        self.conn.execute(
            "UPDATE groups
             SET name = ?1, topology = ?2, color = ?3, description = ?4, sort_order = ?5
             WHERE id = ?6 AND owner_id = ?7",
            params![
                &grp.name,
                grp.topology.as_str(),
                &grp.color,
                &grp.description,
                grp.sort_order,
                &grp.id,
                owner_id,
            ],
        )?;
        Ok(grp)
    }

    /// Atomically deletes a group inside a single `BEGIN IMMEDIATE ... COMMIT` transaction:
    /// - Protects `personal-mesh` (case-insensitive) from deletion
    /// - Revokes all non-revoked `access_keys` referencing `scope_group_id = group_id` before
    ///   `ON DELETE SET NULL` can turn them into unrestricted keys, returning the revoked key IDs
    /// - Cleans up orphaned group-scoped `ops_policy_rules` and `link_rules`
    pub fn delete_group(
        &self,
        owner_id: &str,
        group_id: &str,
    ) -> Result<(GroupRecord, Vec<String>), ServerError> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(GroupRecord, Vec<String>), ServerError> {
            let Some(grp) = self.get_group(group_id)? else {
                return Err(ServerError::GroupNotFound(group_id.to_string()));
            };
            if grp.owner_id != owner_id {
                return Err(ServerError::GroupNotFound(group_id.to_string()));
            }
            if is_protected_personal_mesh(&grp.name) {
                return Err(ServerError::InvalidInput(
                    "内置互联分组 `personal-mesh` 受保护，禁止删除".into(),
                ));
            }

            let revoked_key_ids: Vec<String> = {
                let mut stmt = self.conn.prepare(
                    "SELECT id FROM access_keys WHERE scope_group_id = ?1 AND revoked = 0",
                )?;
                let rows = stmt.query_map(params![group_id], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            if !revoked_key_ids.is_empty() {
                self.conn.execute(
                    "UPDATE access_keys SET revoked = 1 WHERE scope_group_id = ?1 AND revoked = 0",
                    params![group_id],
                )?;
            }

            self.conn.execute(
                "DELETE FROM ops_policy_rules WHERE scope_kind = 'group' AND scope_id = ?1",
                params![group_id],
            )?;
            self.conn.execute(
                "DELETE FROM link_rules
                 WHERE (src_type = 'group' AND src_id = ?1)
                    OR (dst_type = 'group' AND dst_id = ?1)",
                params![group_id],
            )?;
            self.conn.execute(
                "DELETE FROM groups WHERE id = ?1 AND owner_id = ?2",
                params![group_id, owner_id],
            )?;
            Ok((grp, revoked_key_ids))
        })();
        match res {
            Ok(out) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(out)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn attach_asset_to_group(
        &self,
        group_id: &str,
        asset_id: &str,
        caps_mask: &CapabilitySet,
    ) -> Result<(), ServerError> {
        let caps_json = serde_json::to_string(caps_mask)?;
        self.conn.execute(
            "INSERT INTO group_assets(group_id, asset_id, caps_mask)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(group_id, asset_id) DO UPDATE SET caps_mask = excluded.caps_mask",
            params![group_id, asset_id, &caps_json],
        )?;
        Ok(())
    }

    pub fn detach_asset_from_group(
        &self,
        owner_id: &str,
        group_id: &str,
        asset_id: &str,
    ) -> Result<(), ServerError> {
        let Some(grp) = self.get_group(group_id)? else {
            return Err(ServerError::GroupNotFound(group_id.to_string()));
        };
        if grp.owner_id != owner_id {
            return Err(ServerError::GroupNotFound(group_id.to_string()));
        }
        self.conn.execute(
            "DELETE FROM group_assets WHERE group_id = ?1 AND asset_id = ?2",
            params![group_id, asset_id],
        )?;
        Ok(())
    }

    pub fn set_asset_groups(
        &self,
        owner_id: &str,
        asset_id: &str,
        group_ids: &[String],
        default_caps: &CapabilitySet,
    ) -> Result<Vec<String>, ServerError> {
        let Some(asset) = self.get_asset(asset_id)? else {
            return Err(ServerError::AssetNotFound(asset_id.to_string()));
        };
        if asset.owner_id != owner_id {
            return Err(ServerError::AssetNotFound(asset_id.to_string()));
        }
        let mut unique_ids = Vec::new();
        let mut seen = HashSet::new();
        for raw_gid in group_ids {
            let gid = raw_gid.trim();
            if gid.is_empty() || !seen.insert(gid.to_string()) {
                continue;
            }
            let Some(grp) = self.get_group(gid)? else {
                return Err(ServerError::GroupNotFound(gid.to_string()));
            };
            if grp.owner_id != owner_id {
                return Err(ServerError::GroupNotFound(gid.to_string()));
            }
            unique_ids.push(gid.to_string());
        }

        // Preserve any existing per-membership caps_mask for groups the asset remains in.
        let existing_caps: std::collections::HashMap<String, String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT group_id, caps_mask FROM group_assets WHERE asset_id = ?1")?;
            let rows = stmt.query_map(params![asset_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        let fallback_caps_json = serde_json::to_string(default_caps)?;

        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), ServerError> {
            self.conn.execute(
                "DELETE FROM group_assets WHERE asset_id = ?1",
                params![asset_id],
            )?;
            for gid in &unique_ids {
                let caps_json = existing_caps
                    .get(gid)
                    .map(String::as_str)
                    .unwrap_or(&fallback_caps_json);
                self.conn.execute(
                    "INSERT INTO group_assets(group_id, asset_id, caps_mask) VALUES (?1, ?2, ?3)",
                    params![gid, asset_id, caps_json],
                )?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(unique_ids)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn list_groups_for_asset(
        &self,
        asset_id: &str,
    ) -> Result<Vec<(GroupRecord, CapabilitySet)>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT g.id, g.owner_id, g.name, g.topology, g.default_caps,
                    g.color, g.description, g.sort_order, g.created_at, ga.caps_mask
             FROM groups g
             INNER JOIN group_assets ga ON ga.group_id = g.id
             WHERE ga.asset_id = ?1
             ORDER BY g.sort_order ASC, g.created_at ASC, g.id ASC",
        )?;
        let rows = stmt.query_map(params![asset_id], |r| {
            let topo_s: String = r.get(3)?;
            let def_caps_s: String = r.get(4)?;
            let ga_caps_s: String = r.get(9)?;
            let topology = GroupTopology::parse(&topo_s).unwrap_or(GroupTopology::Isolated);
            let default_caps: CapabilitySet = serde_json::from_str(&def_caps_s).unwrap_or_default();
            let ga_caps: CapabilitySet = serde_json::from_str(&ga_caps_s).unwrap_or_default();
            Ok((
                GroupRecord {
                    id: r.get(0)?,
                    owner_id: r.get(1)?,
                    name: r.get(2)?,
                    topology,
                    default_caps,
                    color: r.get(5)?,
                    description: r.get(6)?,
                    sort_order: r.get(7)?,
                    created_at: r.get(8)?,
                },
                ga_caps,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn list_groups_with_assets_by_owner(
        &self,
        owner_id: &str,
    ) -> Result<Vec<(GroupRecord, Vec<String>)>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, topology, default_caps, color, description, sort_order, created_at
             FROM groups WHERE owner_id = ?1 ORDER BY sort_order ASC, created_at ASC, id ASC",
        )?;
        let groups: Vec<GroupRecord> = stmt
            .query_map(params![owner_id], |r| {
                let topo_s: String = r.get(3)?;
                let def_caps_s: String = r.get(4)?;
                let topology = GroupTopology::parse(&topo_s).unwrap_or(GroupTopology::Isolated);
                let default_caps: CapabilitySet =
                    serde_json::from_str(&def_caps_s).unwrap_or_default();
                Ok(GroupRecord {
                    id: r.get(0)?,
                    owner_id: r.get(1)?,
                    name: r.get(2)?,
                    topology,
                    default_caps,
                    color: r.get(5)?,
                    description: r.get(6)?,
                    sort_order: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut asset_stmt = self.conn.prepare(
            "SELECT asset_id FROM group_assets WHERE group_id = ?1 ORDER BY asset_id ASC",
        )?;
        let mut out = Vec::with_capacity(groups.len());
        for grp in groups {
            let asset_ids: Vec<String> = asset_stmt
                .query_map(params![&grp.id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            out.push((grp, asset_ids));
        }
        Ok(out)
    }

    pub fn insert_link_rule(&self, rule: &LinkRule) -> Result<(), ServerError> {
        let (src_type, src_id) = match &rule.src {
            LinkPrincipal::Node(n) => ("node", n.to_string()),
            LinkPrincipal::Group(g) => ("group", g.clone()),
        };
        let (dst_type, dst_id) = match &rule.dst {
            LinkDestination::Node(n) => ("node", n.to_string()),
            LinkDestination::Asset(a) => ("asset", a.clone()),
            LinkDestination::Group(g) => ("group", g.clone()),
        };
        let caps_json = serde_json::to_string(&rule.caps)?;
        let targets_json = serde_json::to_string(&rule.targets)?;

        self.conn.execute(
            "INSERT INTO link_rules(
                id, priority, src_type, src_id, dst_type, dst_id,
                direction, caps, targets_json, effect, enabled
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                &rule.id,
                rule.priority,
                src_type,
                &src_id,
                dst_type,
                &dst_id,
                rule.direction.as_str(),
                &caps_json,
                &targets_json,
                rule.effect.as_str(),
                if rule.enabled { 1 } else { 0 },
            ],
        )?;
        Ok(())
    }

    pub fn list_enabled_link_rules(&self) -> Result<Vec<LinkRule>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, priority, src_type, src_id, dst_type, dst_id,
                    direction, caps, targets_json, effect, enabled
             FROM link_rules WHERE enabled = 1 ORDER BY priority ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_link_rule)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_audit(
        &self,
        ts: i64,
        event: &str,
        actor_id: Option<&str>,
        key_id: Option<&str>,
        src_node_id: Option<&NodeId>,
        dst_node_id: Option<&NodeId>,
        asset_id: Option<&str>,
        caps: Option<&CapabilitySet>,
        detail: Option<&str>,
    ) -> Result<(), ServerError> {
        let caps_json = caps.map(serde_json::to_string).transpose()?;
        let src_s = src_node_id.map(ToString::to_string);
        let dst_s = dst_node_id.map(ToString::to_string);
        self.conn.execute(
            "INSERT INTO audit_logs(
                ts, event, actor_id, key_id, src_node_id, dst_node_id, asset_id, caps, detail
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                ts,
                event,
                actor_id,
                key_id,
                src_s.as_deref(),
                dst_s.as_deref(),
                asset_id,
                caps_json.as_deref(),
                detail,
            ],
        )?;
        Ok(())
    }

    pub fn list_audit_logs(&self) -> Result<Vec<AuditLogRecord>, ServerError> {
        self.list_audit_logs_limited(500, 0)
    }

    pub fn list_audit_logs_limited(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditLogRecord>, ServerError> {
        self.list_audit_logs_filtered(None, limit, offset, None, None, None, None)
    }

    pub fn list_audit_logs_filtered(
        &self,
        account_id: Option<&str>,
        limit: i64,
        offset: i64,
        asset_id: Option<&str>,
        event_prefix: Option<&str>,
        since_secs: Option<i64>,
        until_secs: Option<i64>,
    ) -> Result<Vec<AuditLogRecord>, ServerError> {
        let clamped_limit = limit.clamp(1, 2000);
        let clamped_offset = offset.max(0);
        let asset_filter = asset_id.map(str::trim).unwrap_or("");
        let event_like = event_prefix
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("{s}%"))
            .unwrap_or_default();
        let mut stmt = self.conn.prepare(
            "SELECT id, ts, event, actor_id, key_id, src_node_id, dst_node_id, asset_id, caps, detail
             FROM audit_logs
             WHERE (?1 = '' OR asset_id = ?1)
               AND (?2 = '' OR event LIKE ?2)
               AND (?6 IS NULL OR ts >= ?6)
               AND (?7 IS NULL OR ts <= ?7)
               AND (
                    ?3 IS NULL
                    OR actor_id = ?3
                    OR (
                        actor_id IS NULL AND (
                            (key_id IS NOT NULL AND EXISTS (SELECT 1 FROM access_keys k WHERE k.id = audit_logs.key_id AND k.account_id = ?3))
                            OR (src_node_id IS NOT NULL AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = audit_logs.src_node_id AND n.owner_id = ?3))
                            OR (src_node_id IS NULL AND dst_node_id IS NOT NULL AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = audit_logs.dst_node_id AND n.owner_id = ?3))
                            OR (src_node_id IS NULL AND asset_id IS NOT NULL AND EXISTS (SELECT 1 FROM assets a WHERE a.id = audit_logs.asset_id AND a.owner_id = ?3))
                        )
                    )
               )
             ORDER BY id DESC LIMIT ?4 OFFSET ?5",
        )?;
        let rows = stmt.query_map(
            params![
                asset_filter,
                event_like,
                account_id,
                clamped_limit,
                clamped_offset,
                since_secs,
                until_secs
            ],
            |r| {
                Ok(AuditLogRecord {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    event: r.get(2)?,
                    actor_id: r.get(3)?,
                    key_id: r.get(4)?,
                    src_node_id: r.get(5)?,
                    dst_node_id: r.get(6)?,
                    asset_id: r.get(7)?,
                    caps: r.get(8)?,
                    detail: r.get(9)?,
                })
            },
        )?;
        let mut out = rows.collect::<Result<Vec<_>, _>>()?;
        out.reverse();
        Ok(out)
    }

    pub fn get_asset_ops_config(&self, asset_id: &str) -> Result<Option<String>, ServerError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT config_json FROM asset_ops_configs WHERE asset_id = ?1",
                params![asset_id],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|s| self.open_ops_secret(&s)).transpose()
    }

    pub fn upsert_asset_ops_config(
        &self,
        asset_id: &str,
        config_json: &str,
        now_ts: i64,
    ) -> Result<(), ServerError> {
        let sealed = self.seal_ops_secret(config_json)?;
        self.conn.execute(
            "INSERT INTO asset_ops_configs(asset_id, config_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(asset_id) DO UPDATE SET
               config_json = excluded.config_json,
               updated_at = excluded.updated_at",
            params![asset_id, sealed, now_ts],
        )?;
        Ok(())
    }

    pub fn get_account_ops_settings(&self, account_id: &str) -> Result<Option<String>, ServerError> {
        self.conn
            .query_row(
                "SELECT settings_json FROM ops_account_settings WHERE account_id = ?1",
                params![account_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_account_ops_settings(
        &self,
        account_id: &str,
        settings_json: &str,
        now_ts: i64,
    ) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO ops_account_settings(account_id, settings_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id) DO UPDATE SET
               settings_json = excluded.settings_json,
               updated_at = excluded.updated_at",
            params![account_id, settings_json, now_ts],
        )?;
        Ok(())
    }

    pub fn list_ops_credentials(
        &self,
        owner_id: &str,
    ) -> Result<Vec<OpsCredentialRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, auth_kind, username, secret_json, note, created_at, updated_at
             FROM ops_credentials
             WHERE owner_id = ?1
             ORDER BY updated_at DESC, name ASC",
        )?;
        let rows = stmt.query_map(params![owner_id], |r| {
            Ok(OpsCredentialRecord {
                id: r.get(0)?,
                owner_id: r.get(1)?,
                name: r.get(2)?,
                auth_kind: r.get(3)?,
                username: r.get(4)?,
                secret_json: r.get(5)?,
                note: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            let mut rec = row?;
            rec.secret_json = self.open_ops_secret(&rec.secret_json)?;
            out.push(rec);
        }
        Ok(out)
    }

    pub fn get_ops_credential(
        &self,
        owner_id: &str,
        credential_id: &str,
    ) -> Result<Option<OpsCredentialRecord>, ServerError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, owner_id, name, auth_kind, username, secret_json, note, created_at, updated_at
                 FROM ops_credentials
                 WHERE owner_id = ?1 AND id = ?2",
                params![owner_id, credential_id],
                |r| {
                    Ok(OpsCredentialRecord {
                        id: r.get(0)?,
                        owner_id: r.get(1)?,
                        name: r.get(2)?,
                        auth_kind: r.get(3)?,
                        username: r.get(4)?,
                        secret_json: r.get(5)?,
                        note: r.get(6)?,
                        created_at: r.get(7)?,
                        updated_at: r.get(8)?,
                    })
                },
            )
            .optional()?;
        row.map(|mut rec| {
            rec.secret_json = self.open_ops_secret(&rec.secret_json)?;
            Ok(rec)
        })
        .transpose()
    }

    pub fn upsert_ops_credential(
        &self,
        record: &OpsCredentialRecord,
    ) -> Result<(), ServerError> {
        let sealed_secret = self.seal_ops_secret(&record.secret_json)?;
        self.conn.execute(
            "INSERT INTO ops_credentials(id, owner_id, name, auth_kind, username, secret_json, note, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               auth_kind = excluded.auth_kind,
               username = excluded.username,
               secret_json = excluded.secret_json,
               note = excluded.note,
               updated_at = excluded.updated_at",
            params![
                record.id,
                record.owner_id,
                record.name,
                record.auth_kind,
                record.username,
                sealed_secret,
                record.note,
                record.created_at,
                record.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_ops_credential(
        &self,
        owner_id: &str,
        credential_id: &str,
    ) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM ops_credentials WHERE owner_id = ?1 AND id = ?2",
            params![owner_id, credential_id],
        )?;
        Ok(affected > 0)
    }

    pub fn list_ops_snippets(&self, owner_id: &str) -> Result<Vec<OpsSnippetRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, category, command, description, created_at, updated_at
             FROM ops_snippets
             WHERE owner_id = ?1
             ORDER BY category ASC, updated_at DESC, name ASC",
        )?;
        let rows = stmt.query_map(params![owner_id], |r| {
            Ok(OpsSnippetRecord {
                id: r.get(0)?,
                owner_id: r.get(1)?,
                name: r.get(2)?,
                category: r.get(3)?,
                command: r.get(4)?,
                description: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn upsert_ops_snippet(&self, rec: &OpsSnippetRecord) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO ops_snippets(id, owner_id, name, category, command, description, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               category = excluded.category,
               command = excluded.command,
               description = excluded.description,
               updated_at = excluded.updated_at",
            params![
                rec.id,
                rec.owner_id,
                rec.name,
                rec.category,
                rec.command,
                rec.description,
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_ops_snippet(
        &self,
        owner_id: &str,
        snippet_id: &str,
    ) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM ops_snippets WHERE owner_id = ?1 AND id = ?2",
            params![owner_id, snippet_id],
        )?;
        Ok(affected > 0)
    }

    pub fn list_ops_policy_rules(
        &self,
        owner_id: &str,
        scope_kind: Option<&str>,
        scope_id: Option<&str>,
        resource_kind: Option<&str>,
    ) -> Result<Vec<OpsPolicyRuleRecord>, ServerError> {
        let sk = scope_kind.map(str::trim).unwrap_or("");
        let sid = scope_id.map(str::trim).unwrap_or("");
        let rk = resource_kind.map(str::trim).unwrap_or("");
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, scope_kind, scope_id, resource_kind, effect, pattern, note, created_by, created_at
             FROM ops_policy_rules
             WHERE owner_id = ?1
               AND (?2 = '' OR scope_kind = ?2)
               AND (?3 = '' OR scope_id = ?3)
               AND (?4 = '' OR resource_kind = '' OR resource_kind = ?4)
             ORDER BY
               CASE scope_kind WHEN 'asset' THEN 1 WHEN 'group' THEN 2 ELSE 3 END,
               created_at DESC,
               id DESC",
        )?;
        let rows = stmt.query_map(params![owner_id, sk, sid, rk], |r| {
            Ok(OpsPolicyRuleRecord {
                id: r.get(0)?,
                owner_id: r.get(1)?,
                scope_kind: r.get(2)?,
                scope_id: r.get(3)?,
                resource_kind: r.get(4)?,
                effect: r.get(5)?,
                pattern: r.get(6)?,
                note: r.get(7)?,
                created_by: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn insert_ops_policy_rule(&self, rec: &OpsPolicyRuleRecord) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO ops_policy_rules(id, owner_id, scope_kind, scope_id, resource_kind, effect, pattern, note, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                rec.id,
                rec.owner_id,
                rec.scope_kind,
                rec.scope_id,
                rec.resource_kind,
                rec.effect,
                rec.pattern,
                rec.note,
                rec.created_by,
                rec.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_ops_policy_rule(
        &self,
        owner_id: &str,
        rule_id: &str,
    ) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM ops_policy_rules WHERE owner_id = ?1 AND id = ?2",
            params![owner_id, rule_id],
        )?;
        Ok(affected > 0)
    }

    pub fn list_ops_custom_types(
        &self,
        owner_id: &str,
    ) -> Result<Vec<OpsCustomTypeRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT owner_id, slug, name, exec_mode, description, default_base_url, spec_json, created_at, updated_at
             FROM ops_custom_types
             WHERE owner_id = ?1
             ORDER BY slug ASC",
        )?;
        let rows = stmt.query_map(params![owner_id], |r| {
            Ok(OpsCustomTypeRecord {
                owner_id: r.get(0)?,
                slug: r.get(1)?,
                name: r.get(2)?,
                exec_mode: r.get(3)?,
                description: r.get(4)?,
                default_base_url: r.get(5)?,
                spec_json: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_ops_custom_type(
        &self,
        owner_id: &str,
        slug: &str,
    ) -> Result<Option<OpsCustomTypeRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT owner_id, slug, name, exec_mode, description, default_base_url, spec_json, created_at, updated_at
                 FROM ops_custom_types
                 WHERE owner_id = ?1 AND slug = ?2",
                params![owner_id, slug],
                |r| {
                    Ok(OpsCustomTypeRecord {
                        owner_id: r.get(0)?,
                        slug: r.get(1)?,
                        name: r.get(2)?,
                        exec_mode: r.get(3)?,
                        description: r.get(4)?,
                        default_base_url: r.get(5)?,
                        spec_json: r.get(6)?,
                        created_at: r.get(7)?,
                        updated_at: r.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_ops_custom_type(&self, rec: &OpsCustomTypeRecord) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO ops_custom_types(owner_id, slug, name, exec_mode, description, default_base_url, spec_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(owner_id, slug) DO UPDATE SET
               name = excluded.name,
               exec_mode = excluded.exec_mode,
               description = excluded.description,
               default_base_url = excluded.default_base_url,
               spec_json = excluded.spec_json,
               updated_at = excluded.updated_at",
            params![
                rec.owner_id,
                rec.slug,
                rec.name,
                rec.exec_mode,
                rec.description,
                rec.default_base_url,
                rec.spec_json,
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_ops_custom_type(&self, owner_id: &str, slug: &str) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM ops_custom_types WHERE owner_id = ?1 AND slug = ?2",
            params![owner_id, slug],
        )?;
        Ok(affected > 0)
    }

    // ── Server Meta Key-Value Helpers ────────────────────────────────────────

    pub fn get_server_meta(&self, key: &str) -> Result<Option<String>, ServerError> {
        self.conn
            .query_row(
                "SELECT value FROM server_meta WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_server_meta(&self, key: &str, value: &str) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO server_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ── Lightweight Gateway Storage (Routes / Certs / DNS Providers) ─────────

    pub fn list_all_gateway_routes(&self) -> Result<Vec<GatewayRouteRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, domains_json, path_prefix, strip_prefix,
                    upstream_kind, upstream_scheme, upstream_host, upstream_port,
                    upstream_node_id, upstream_tls_insecure, cert_id, force_https,
                    websocket_enabled, preserve_host, custom_headers_json, auth_mode,
                    auth_config_json, enabled, created_at, updated_at
             FROM gateway_routes ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], row_to_gateway_route)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn list_owner_gateway_routes(
        &self,
        owner_id: &str,
    ) -> Result<Vec<GatewayRouteRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, domains_json, path_prefix, strip_prefix,
                    upstream_kind, upstream_scheme, upstream_host, upstream_port,
                    upstream_node_id, upstream_tls_insecure, cert_id, force_https,
                    websocket_enabled, preserve_host, custom_headers_json, auth_mode,
                    auth_config_json, enabled, created_at, updated_at
             FROM gateway_routes WHERE owner_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![owner_id], row_to_gateway_route)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_owner_gateway_route(
        &self,
        owner_id: &str,
        id: &str,
    ) -> Result<Option<GatewayRouteRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, owner_id, name, domains_json, path_prefix, strip_prefix,
                        upstream_kind, upstream_scheme, upstream_host, upstream_port,
                        upstream_node_id, upstream_tls_insecure, cert_id, force_https,
                        websocket_enabled, preserve_host, custom_headers_json, auth_mode,
                        auth_config_json, enabled, created_at, updated_at
                 FROM gateway_routes WHERE owner_id = ?1 AND id = ?2",
                params![owner_id, id],
                row_to_gateway_route,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_gateway_route(&self, rec: &GatewayRouteRecord) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO gateway_routes(
                id, owner_id, name, domains_json, path_prefix, strip_prefix,
                upstream_kind, upstream_scheme, upstream_host, upstream_port,
                upstream_node_id, upstream_tls_insecure, cert_id, force_https,
                websocket_enabled, preserve_host, custom_headers_json, auth_mode,
                auth_config_json, enabled, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22
             )
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                domains_json = excluded.domains_json,
                path_prefix = excluded.path_prefix,
                strip_prefix = excluded.strip_prefix,
                upstream_kind = excluded.upstream_kind,
                upstream_scheme = excluded.upstream_scheme,
                upstream_host = excluded.upstream_host,
                upstream_port = excluded.upstream_port,
                upstream_node_id = excluded.upstream_node_id,
                upstream_tls_insecure = excluded.upstream_tls_insecure,
                cert_id = excluded.cert_id,
                force_https = excluded.force_https,
                websocket_enabled = excluded.websocket_enabled,
                preserve_host = excluded.preserve_host,
                custom_headers_json = excluded.custom_headers_json,
                auth_mode = excluded.auth_mode,
                auth_config_json = excluded.auth_config_json,
                enabled = excluded.enabled,
                updated_at = excluded.updated_at",
            params![
                &rec.id,
                &rec.owner_id,
                &rec.name,
                &rec.domains_json,
                &rec.path_prefix,
                i64::from(rec.strip_prefix),
                &rec.upstream_kind,
                &rec.upstream_scheme,
                &rec.upstream_host,
                i64::from(rec.upstream_port),
                &rec.upstream_node_id,
                i64::from(rec.upstream_tls_insecure),
                &rec.cert_id,
                i64::from(rec.force_https),
                i64::from(rec.websocket_enabled),
                i64::from(rec.preserve_host),
                &rec.custom_headers_json,
                &rec.auth_mode,
                &rec.auth_config_json,
                i64::from(rec.enabled),
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_gateway_route(&self, owner_id: &str, id: &str) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM gateway_routes WHERE owner_id = ?1 AND id = ?2",
            params![owner_id, id],
        )?;
        Ok(affected > 0)
    }

    pub fn list_all_gateway_certs(&self) -> Result<Vec<GatewayCertRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, domains_json, source, dns_provider_id, acme_email,
                    acme_staging, cert_pem, key_pem_enc, not_before, not_after, issuer,
                    auto_renew, last_error, created_at, updated_at
             FROM gateway_certs ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], row_to_gateway_cert)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn list_owner_gateway_certs(
        &self,
        owner_id: &str,
    ) -> Result<Vec<GatewayCertRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, domains_json, source, dns_provider_id, acme_email,
                    acme_staging, cert_pem, key_pem_enc, not_before, not_after, issuer,
                    auto_renew, last_error, created_at, updated_at
             FROM gateway_certs WHERE owner_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![owner_id], row_to_gateway_cert)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_owner_gateway_cert(
        &self,
        owner_id: &str,
        id: &str,
    ) -> Result<Option<GatewayCertRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, owner_id, name, domains_json, source, dns_provider_id, acme_email,
                        acme_staging, cert_pem, key_pem_enc, not_before, not_after, issuer,
                        auto_renew, last_error, created_at, updated_at
                 FROM gateway_certs WHERE owner_id = ?1 AND id = ?2",
                params![owner_id, id],
                row_to_gateway_cert,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_gateway_cert(&self, rec: &GatewayCertRecord) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO gateway_certs(
                id, owner_id, name, domains_json, source, dns_provider_id, acme_email,
                acme_staging, cert_pem, key_pem_enc, not_before, not_after, issuer,
                auto_renew, last_error, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17
             )
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                domains_json = excluded.domains_json,
                source = excluded.source,
                dns_provider_id = excluded.dns_provider_id,
                acme_email = excluded.acme_email,
                acme_staging = excluded.acme_staging,
                cert_pem = excluded.cert_pem,
                key_pem_enc = excluded.key_pem_enc,
                not_before = excluded.not_before,
                not_after = excluded.not_after,
                issuer = excluded.issuer,
                auto_renew = excluded.auto_renew,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at",
            params![
                &rec.id,
                &rec.owner_id,
                &rec.name,
                &rec.domains_json,
                &rec.source,
                &rec.dns_provider_id,
                &rec.acme_email,
                i64::from(rec.acme_staging),
                &rec.cert_pem,
                &rec.key_pem_enc,
                rec.not_before,
                rec.not_after,
                &rec.issuer,
                i64::from(rec.auto_renew),
                &rec.last_error,
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_gateway_cert(&self, owner_id: &str, id: &str) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM gateway_certs WHERE owner_id = ?1 AND id = ?2",
            params![owner_id, id],
        )?;
        Ok(affected > 0)
    }

    pub fn list_owner_gateway_dns_providers(
        &self,
        owner_id: &str,
    ) -> Result<Vec<GatewayDnsProviderRecord>, ServerError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_id, name, provider, api_base_url, credentials_enc, created_at, updated_at
             FROM gateway_dns_providers WHERE owner_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![owner_id], row_to_gateway_dns_provider)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_owner_gateway_dns_provider(
        &self,
        owner_id: &str,
        id: &str,
    ) -> Result<Option<GatewayDnsProviderRecord>, ServerError> {
        self.conn
            .query_row(
                "SELECT id, owner_id, name, provider, api_base_url, credentials_enc, created_at, updated_at
                 FROM gateway_dns_providers WHERE owner_id = ?1 AND id = ?2",
                params![owner_id, id],
                row_to_gateway_dns_provider,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_gateway_dns_provider(
        &self,
        rec: &GatewayDnsProviderRecord,
    ) -> Result<(), ServerError> {
        self.conn.execute(
            "INSERT INTO gateway_dns_providers(
                id, owner_id, name, provider, api_base_url, credentials_enc, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                provider = excluded.provider,
                api_base_url = excluded.api_base_url,
                credentials_enc = excluded.credentials_enc,
                updated_at = excluded.updated_at",
            params![
                &rec.id,
                &rec.owner_id,
                &rec.name,
                &rec.provider,
                &rec.api_base_url,
                &rec.credentials_enc,
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_gateway_dns_provider(
        &self,
        owner_id: &str,
        id: &str,
    ) -> Result<bool, ServerError> {
        let affected = self.conn.execute(
            "DELETE FROM gateway_dns_providers WHERE owner_id = ?1 AND id = ?2",
            params![owner_id, id],
        )?;
        Ok(affected > 0)
    }
}

#[derive(Debug, Clone)]
pub struct GatewayRouteRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub domains_json: String,
    pub path_prefix: String,
    pub strip_prefix: bool,
    pub upstream_kind: String,
    pub upstream_scheme: String,
    pub upstream_host: String,
    pub upstream_port: u16,
    pub upstream_node_id: Option<String>,
    pub upstream_tls_insecure: bool,
    pub cert_id: Option<String>,
    pub force_https: bool,
    pub websocket_enabled: bool,
    pub preserve_host: bool,
    pub custom_headers_json: String,
    pub auth_mode: String,
    pub auth_config_json: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct GatewayCertRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub domains_json: String,
    pub source: String,
    pub dns_provider_id: Option<String>,
    pub acme_email: String,
    pub acme_staging: bool,
    pub cert_pem: String,
    pub key_pem_enc: String,
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    pub issuer: String,
    pub auto_renew: bool,
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct GatewayDnsProviderRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub provider: String,
    pub api_base_url: String,
    pub credentials_enc: String,
    pub created_at: i64,
    pub updated_at: i64,
}

fn row_to_gateway_route(r: &rusqlite::Row<'_>) -> rusqlite::Result<GatewayRouteRecord> {
    let port_i: i64 = r.get(9)?;
    Ok(GatewayRouteRecord {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        domains_json: r.get(3)?,
        path_prefix: r.get(4)?,
        strip_prefix: r.get::<_, i64>(5)? != 0,
        upstream_kind: r.get(6)?,
        upstream_scheme: r.get(7)?,
        upstream_host: r.get(8)?,
        upstream_port: u16::try_from(port_i).unwrap_or(80),
        upstream_node_id: r.get(10)?,
        upstream_tls_insecure: r.get::<_, i64>(11)? != 0,
        cert_id: r.get(12)?,
        force_https: r.get::<_, i64>(13)? != 0,
        websocket_enabled: r.get::<_, i64>(14)? != 0,
        preserve_host: r.get::<_, i64>(15)? != 0,
        custom_headers_json: r.get(16)?,
        auth_mode: r.get(17)?,
        auth_config_json: r.get(18)?,
        enabled: r.get::<_, i64>(19)? != 0,
        created_at: r.get(20)?,
        updated_at: r.get(21)?,
    })
}

fn row_to_gateway_cert(r: &rusqlite::Row<'_>) -> rusqlite::Result<GatewayCertRecord> {
    Ok(GatewayCertRecord {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        domains_json: r.get(3)?,
        source: r.get(4)?,
        dns_provider_id: r.get(5)?,
        acme_email: r.get(6)?,
        acme_staging: r.get::<_, i64>(7)? != 0,
        cert_pem: r.get(8)?,
        key_pem_enc: r.get(9)?,
        not_before: r.get(10)?,
        not_after: r.get(11)?,
        issuer: r.get(12)?,
        auto_renew: r.get::<_, i64>(13)? != 0,
        last_error: r.get(14)?,
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
    })
}

fn row_to_gateway_dns_provider(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<GatewayDnsProviderRecord> {
    Ok(GatewayDnsProviderRecord {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        provider: r.get(3)?,
        api_base_url: r.get(4)?,
        credentials_enc: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

#[derive(Debug, Clone)]
pub struct OpsCustomTypeRecord {
    pub owner_id: String,
    pub slug: String,
    pub name: String,
    pub exec_mode: String,
    pub description: String,
    pub default_base_url: String,
    pub spec_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct OpsPolicyRuleRecord {
    pub id: String,
    pub owner_id: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub resource_kind: String,
    pub effect: String,
    pub pattern: String,
    pub note: String,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct OpsCredentialRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub auth_kind: String,
    pub username: String,
    pub secret_json: String,
    pub note: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct OpsSnippetRecord {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub category: String,
    pub command: String,
    pub description: String,
    pub created_at: i64,
    pub updated_at: i64,
}

fn load_or_init_server_key(conn: &Connection) -> Result<NodeKeypair, ServerError> {
    let ed_b64: Option<String> = conn
        .query_row(
            "SELECT value FROM server_meta WHERE key = 'server_ed25519_secret'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let x_b64: Option<String> = conn
        .query_row(
            "SELECT value FROM server_meta WHERE key = 'server_x25519_secret'",
            [],
            |r| r.get(0),
        )
        .optional()?;

    if let (Some(ed), Some(x)) = (ed_b64, x_b64) {
        let ed_raw = B64
            .decode(ed.trim())
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
        let x_raw = B64
            .decode(x.trim())
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
        let ed_arr: [u8; 32] = ed_raw
            .try_into()
            .map_err(|_| ServerError::InvalidInput("bad server ed25519 secret length".into()))?;
        let x_arr: [u8; 32] = x_raw
            .try_into()
            .map_err(|_| ServerError::InvalidInput("bad server x25519 secret length".into()))?;
        return Ok(NodeKeypair::from_secret_bytes(ed_arr, x_arr));
    }

    let kp = NodeKeypair::generate();
    conn.execute(
        "INSERT OR REPLACE INTO server_meta(key, value) VALUES ('server_ed25519_secret', ?1)",
        params![B64.encode(*kp.ed25519_secret_bytes())],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO server_meta(key, value) VALUES ('server_x25519_secret', ?1)",
        params![B64.encode(*kp.x25519_secret_bytes())],
    )?;
    Ok(kp)
}

pub fn hash_password(password: &str) -> Result<String, ServerError> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| ServerError::PasswordHash(e.to_string()))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn generate_raw_access_key(kind: AccessKeyKind) -> String {
    let mut bytes = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let prefix = match kind {
        AccessKeyKind::Login => "amk_key_",
        AccessKeyKind::Join => "amk_join_",
        AccessKeyKind::Share => "amk_share_",
    };
    format!("{prefix}{}", B64_URL.encode(bytes))
}

pub fn hash_access_key(raw_key: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(ACCESS_KEY_HASH_DOMAIN);
    hasher.update(raw_key.trim().as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn row_to_access_key(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccessKeyRecord> {
    let kind_s: String = r.get(2)?;
    let scope_assets_s: Option<String> = r.get(6)?;
    let caps_s: String = r.get(7)?;
    let revoked_i: i64 = r.get(11)?;
    Ok(AccessKeyRecord {
        id: r.get(0)?,
        key_hash: r.get(1)?,
        kind: AccessKeyKind::parse(&kind_s).unwrap_or(AccessKeyKind::Login),
        account_id: r.get(3)?,
        label: r.get(4)?,
        scope_group_id: r.get(5)?,
        scope_asset_ids: scope_assets_s.and_then(|s| serde_json::from_str(&s).ok()),
        caps_mask: serde_json::from_str(&caps_s).unwrap_or_default(),
        max_uses: r.get(8)?,
        used_count: r.get(9)?,
        expires_at: r.get(10)?,
        revoked: revoked_i != 0,
        created_at: r.get(12)?,
    })
}

fn row_to_node(r: &rusqlite::Row<'_>) -> rusqlite::Result<NodeRecord> {
    let id_s: String = r.get(0)?;
    let code_s: String = r.get(1)?;
    let ed_s: String = r.get(2)?;
    let x_s: String = r.get(3)?;
    let plat_s: String = r.get(6)?;
    let id = id_s.parse::<NodeId>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let node_code = code_s.parse::<NodeCode>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let ed25519_pub = Ed25519PublicKey::from_base64(&ed_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let x25519_pub = X25519PublicKey::from_base64(&x_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let adv_exit_i: i64 = r.get(11).unwrap_or(0);
    let adv_routes_s: String = r.get(12).unwrap_or_else(|_| "[]".to_string());
    let advertise_routes: Vec<String> = serde_json::from_str(&adv_routes_s).unwrap_or_default();
    Ok(NodeRecord {
        id,
        node_code,
        ed25519_pub,
        x25519_pub,
        owner_id: r.get(4)?,
        name: r.get(5)?,
        platform: Platform::parse(&plat_s).unwrap_or(Platform::Linux),
        virtual_ip: r.get(7)?,
        advertise_exit: adv_exit_i != 0,
        advertise_routes,
        status: r.get(8)?,
        last_seen_at: r.get(9)?,
        created_at: r.get(10)?,
    })
}

fn row_to_asset(r: &rusqlite::Row<'_>) -> rusqlite::Result<AssetRecord> {
    let kind_s: String = r.get(2)?;
    let node_opt: Option<String> = r.get(5)?;
    let is_primary_i: i64 = r.get(6)?;
    let port_i: Option<i64> = r.get(8)?;
    let proto_s: String = r.get(9)?;
    let actions_s: String = r.get(10)?;
    let tags_s: String = r.get(11)?;

    let host_node_id = node_opt
        .map(|s| {
            s.parse::<NodeId>().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    5,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()?;
    let target_proto = match proto_s.as_str() {
        "udp" => PortProtocol::Udp,
        "any" => PortProtocol::Any,
        _ => PortProtocol::Tcp,
    };
    Ok(AssetRecord {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        kind: AssetKind::parse(&kind_s).unwrap_or(AssetKind::Custom),
        name: r.get(3)?,
        alias: r.get(4)?,
        host_node_id,
        is_primary_node: is_primary_i != 0,
        target_host: r.get(7)?,
        target_port: port_i.and_then(|p| u16::try_from(p).ok()),
        target_proto,
        actions: serde_json::from_str(&actions_s).unwrap_or_default(),
        tags: serde_json::from_str(&tags_s).unwrap_or_default(),
        status: r.get(12)?,
        created_at: r.get(13)?,
    })
}

fn row_to_link_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<LinkRule> {
    let src_type: String = r.get(2)?;
    let src_id: String = r.get(3)?;
    let dst_type: String = r.get(4)?;
    let dst_id: String = r.get(5)?;
    let dir_s: String = r.get(6)?;
    let caps_s: String = r.get(7)?;
    let targets_s: String = r.get(8)?;
    let eff_s: String = r.get(9)?;
    let enabled_i: i64 = r.get(10)?;

    let src = match src_type.as_str() {
        "node" => LinkPrincipal::Node(src_id.parse::<NodeId>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
        })?),
        _ => LinkPrincipal::Group(src_id),
    };
    let dst = match dst_type.as_str() {
        "node" => LinkDestination::Node(dst_id.parse::<NodeId>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
        })?),
        "asset" => LinkDestination::Asset(dst_id),
        _ => LinkDestination::Group(dst_id),
    };
    Ok(LinkRule {
        id: r.get(0)?,
        priority: r.get(1)?,
        src,
        dst,
        direction: LinkDirection::parse(&dir_s).unwrap_or(LinkDirection::OneWay),
        caps: serde_json::from_str(&caps_s).unwrap_or_default(),
        targets: serde_json::from_str(&targets_s).unwrap_or_default(),
        effect: RuleEffect::parse(&eff_s).unwrap_or(RuleEffect::Deny),
        enabled: enabled_i != 0,
    })
}

#[cfg(test)]
mod audit_filter_tests {
    use super::*;
    use astmora_control_proto::AssetKind;

    fn seeded_store() -> (ControlStore, String, String) {
        let store = ControlStore::open_in_memory("test.audit.filter").unwrap();
        let acc = store.create_account("alice", "pass-1234", 1_000).unwrap();
        let asset = store
            .insert_asset(
                &acc.id,
                AssetKind::Ssh,
                "edge-ssh",
                "",
                None,
                false,
                None,
                None,
                PortProtocol::Tcp,
                &[],
                &[],
                1_000,
            )
            .unwrap();
        // Three rows at t=100 / t=200 / t=300 with distinct events.
        for (ts, event) in [(100, "ops.exec"), (200, "ops.exec"), (300, "connect_grant")] {
            store
                .record_audit(
                    ts,
                    event,
                    Some(&acc.id),
                    None,
                    None,
                    None,
                    Some(&asset.id),
                    None,
                    Some(r#"{"assetName":"edge-ssh","decision":"allow"}"#),
                )
                .unwrap();
        }
        (store, acc.id, asset.id)
    }

    #[test]
    fn audit_filters_by_since_and_until_bounds() {
        let (store, acc, _asset) = seeded_store();
        let rows = store
            .list_audit_logs_filtered(Some(&acc), 100, 0, None, None, Some(150), Some(250))
            .unwrap();
        assert_eq!(rows.len(), 1, "only the t=200 row must match: {rows:?}");
        assert_eq!(rows[0].ts, 200);
    }

    #[test]
    fn audit_since_is_inclusive_lower_bound() {
        let (store, acc, _asset) = seeded_store();
        let rows = store
            .list_audit_logs_filtered(Some(&acc), 100, 0, None, None, Some(100), Some(200))
            .unwrap();
        assert_eq!(rows.len(), 2, "ts=100 and ts=200 both match inclusively");
    }

    #[test]
    fn audit_event_and_asset_filters_still_combine_with_time() {
        let (store, acc, asset) = seeded_store();
        let rows = store
            .list_audit_logs_filtered(
                Some(&acc),
                100,
                0,
                Some(&asset),
                Some("ops.exec"),
                Some(0),
                Some(199),
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event, "ops.exec");
    }

    #[test]
    fn audit_time_filter_without_bounds_returns_all() {
        let (store, acc, _asset) = seeded_store();
        let rows = store
            .list_audit_logs_filtered(Some(&acc), 100, 0, None, None, None, None)
            .unwrap();
        assert_eq!(rows.len(), 3);
    }
}

#[cfg(test)]
mod ops_secret_tests {
    use super::*;
    use astmora_control_proto::AssetKind;

    #[test]
    fn ops_credentials_and_configs_encrypt_at_rest_and_read_legacy_plaintext() {
        let store = ControlStore::open_in_memory("test.ops.secret").unwrap();
        let acc = store.create_account("alice", "pass-1234", 100).unwrap();
        let asset = store
            .insert_asset(
                &acc.id,
                AssetKind::Ssh,
                "prod-web",
                "",
                None,
                false,
                Some("10.0.0.5"),
                Some(22),
                PortProtocol::Tcp,
                &[],
                &[],
                100,
            )
            .unwrap();

        let cred_plain = r#"{"password":"super-secret-password","privateKey":"-----BEGIN OPENSSH PRIVATE KEY-----\nabc"}"#;
        let cred = OpsCredentialRecord {
            id: "cred_1".into(),
            owner_id: acc.id.clone(),
            name: "prod-root".into(),
            auth_kind: "password".into(),
            username: "root".into(),
            secret_json: cred_plain.into(),
            note: "test".into(),
            created_at: 100,
            updated_at: 100,
        };
        store.upsert_ops_credential(&cred).unwrap();

        let raw_cred: String = store
            .conn
            .query_row(
                "SELECT secret_json FROM ops_credentials WHERE id = 'cred_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(raw_cred.starts_with(OPS_SECRET_ENC_PREFIX));
        assert!(!raw_cred.contains("super-secret-password"));
        assert!(!raw_cred.contains("BEGIN OPENSSH PRIVATE KEY"));

        let got_cred = store.get_ops_credential(&acc.id, "cred_1").unwrap().unwrap();
        assert_eq!(got_cred.secret_json, cred_plain);
        let listed = store.list_ops_credentials(&acc.id).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].secret_json, cred_plain);

        let cfg_plain = r#"{"ssh":{"host":"10.0.0.5","password":"ssh-inline-secret"}}"#;
        store
            .upsert_asset_ops_config(&asset.id, cfg_plain, 100)
            .unwrap();
        let raw_cfg: String = store
            .conn
            .query_row(
                "SELECT config_json FROM asset_ops_configs WHERE asset_id = ?1",
                params![&asset.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(raw_cfg.starts_with(OPS_SECRET_ENC_PREFIX));
        assert!(!raw_cfg.contains("ssh-inline-secret"));
        assert_eq!(
            store.get_asset_ops_config(&asset.id).unwrap().as_deref(),
            Some(cfg_plain)
        );

        // Legacy plaintext rows inserted before encryption was enabled remain readable
        // and get transparently upgraded to enc:v1: on next upsert.
        let legacy_json = r#"{"password":"legacy-plain-password"}"#;
        store
            .conn
            .execute(
                "INSERT INTO ops_credentials(id, owner_id, name, auth_kind, username, secret_json, note, created_at, updated_at)
                 VALUES ('cred_legacy', ?1, 'legacy', 'password', 'admin', ?2, '', 50, 50)",
                params![&acc.id, legacy_json],
            )
            .unwrap();
        let mut legacy = store
            .get_ops_credential(&acc.id, "cred_legacy")
            .unwrap()
            .unwrap();
        assert_eq!(legacy.secret_json, legacy_json);
        legacy.updated_at = 200;
        store.upsert_ops_credential(&legacy).unwrap();
        let upgraded_raw: String = store
            .conn
            .query_row(
                "SELECT secret_json FROM ops_credentials WHERE id = 'cred_legacy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(upgraded_raw.starts_with(OPS_SECRET_ENC_PREFIX));
        assert!(!upgraded_raw.contains("legacy-plain-password"));
        assert_eq!(
            store
                .get_ops_credential(&acc.id, "cred_legacy")
                .unwrap()
                .unwrap()
                .secret_json,
            legacy_json
        );
    }

    #[test]
    fn ops_secrets_survive_snapshot_export_and_reload() {
        let dir = std::env::temp_dir().join(format!("astmora-ops-snap-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let primary_path = dir.join("primary.db");
        let standby_path = dir.join("standby.db");

        let primary = ControlStore::open(&primary_path, "test.snap").unwrap();
        let acc = primary.create_account("bob", "pass-5678", 100).unwrap();
        let asset = primary
            .insert_asset(
                &acc.id,
                AssetKind::Mysql,
                "prod-db",
                "",
                None,
                false,
                Some("10.0.0.9"),
                Some(3306),
                PortProtocol::Tcp,
                &[],
                &[],
                100,
            )
            .unwrap();
        let cred_plain = r#"{"password":"ha-sync-db-password"}"#;
        primary
            .upsert_ops_credential(&OpsCredentialRecord {
                id: "cred_ha".into(),
                owner_id: acc.id.clone(),
                name: "db-root".into(),
                auth_kind: "password".into(),
                username: "root".into(),
                secret_json: cred_plain.into(),
                note: String::new(),
                created_at: 100,
                updated_at: 100,
            })
            .unwrap();
        let cfg_plain = r#"{"mysql":{"host":"10.0.0.9","password":"cfg-db-password"}}"#;
        primary
            .upsert_asset_ops_config(&asset.id, cfg_plain, 100)
            .unwrap();

        let (snap_bytes, _) = primary.export_snapshot_bytes().unwrap();
        let mut standby = ControlStore::open(&standby_path, "test.snap").unwrap();
        standby.replace_from_snapshot(&snap_bytes).unwrap();

        assert_eq!(
            standby
                .get_ops_credential(&acc.id, "cred_ha")
                .unwrap()
                .unwrap()
                .secret_json,
            cred_plain
        );
        assert_eq!(
            standby.get_asset_ops_config(&asset.id).unwrap().as_deref(),
            Some(cfg_plain)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
