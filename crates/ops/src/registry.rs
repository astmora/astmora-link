use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Utc;
use redis::aio::MultiplexedConnection;
use russh_sftp::client::SftpSession;
use serde::Serialize;
use sqlx::{mysql::MySqlPool, postgres::PgPool, sqlite::SqlitePool};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, watch},
};
use uuid::Uuid;

use crate::{
    backend::{OpsBackend, ResolvedOpsAsset},
    config::{
        AssetOpsConfig, CustomConfigPatch, DockerConfigPatch, ElasticsearchConfigPatch,
        MysqlConfigPatch, PostgresConfigPatch, RedisConfigPatch, S3ConfigPatch,
        SqliteConfigPatch, SshConfigPatch, StoredOpsCredential, UpdateOpsConfigInput,
        normalize_mfa_primary,
    },
    docker::{self, DockerEndpointConfig},
    elasticsearch::{self, EsEndpointConfig},
    error::{OpsError, OpsResult},
    mysql::{self, MysqlEndpointConfig},
    postgres::{self, PostgresEndpointConfig},
    redis as redis_driver,
    s3::{self, S3EndpointConfig},
    sqlite::{self, SqliteEndpointConfig},
    ssh::{
        self, InteractiveChallengeResponder, MfaPrimaryAuth, RemoteForwardTarget, SshAuthMaterial,
        SshConnectedSession, SshEndpointConfig,
    },
};

struct CachedMysqlPool {
    fingerprint: String,
    pool: MySqlPool,
    _lease: Option<Arc<dyn Send + Sync>>,
}

struct CachedPgPool {
    fingerprint: String,
    pool: PgPool,
    _lease: Option<Arc<dyn Send + Sync>>,
}

struct CachedSqlitePool {
    fingerprint: String,
    pool: SqlitePool,
    local_path: PathBuf,
    display_name: String,
    remote_ssh_asset_id: Option<String>,
    remote_path: Option<String>,
    read_only: bool,
}

#[derive(Clone)]
pub struct ActiveSqliteHandle {
    pub pool: SqlitePool,
    pub local_path: PathBuf,
    pub display_name: String,
    pub remote_ssh_asset_id: Option<String>,
    pub remote_path: Option<String>,
    pub read_only: bool,
}

struct CachedRedisConn {
    fingerprint: String,
    conn: MultiplexedConnection,
    _lease: Option<Arc<dyn Send + Sync>>,
}

pub struct RedisPubSubHandle {
    pub pubsub: ::redis::aio::PubSub,
    pub _lease: Option<Arc<dyn Send + Sync>>,
}

struct CachedSshSession {
    fingerprint: String,
    session: Arc<SshConnectedSession>,
    last_used: Instant,
}

struct CachedSftpSession {
    ssh: Arc<SshConnectedSession>,
    sftp: Arc<SftpSession>,
    last_used: Instant,
}

pub struct DialedDockerEndpoint {
    pub endpoint: String,
    pub ssh_asset_id: Option<String>,
    pub via_tunnel: bool,
    pub _lease: Option<Arc<dyn Send + Sync>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTunnelSummary {
    pub id: String,
    pub asset_id: String,
    pub asset_name: String,
    /// `"local"` (-L) | `"remote"` (-R) | `"socks5"` (-D)
    pub mode: String,
    pub local_host: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    pub active_connections: usize,
    pub bytes_transferred: u64,
    pub created_at: String,
}

struct ActiveSshTunnel {
    id: String,
    asset_id: String,
    asset_name: String,
    mode: String,
    local_host: String,
    local_port: u16,
    remote_host: String,
    remote_port: u16,
    active_connections: Arc<AtomicUsize>,
    bytes_transferred: Arc<AtomicU64>,
    created_at: String,
    shutdown_tx: watch::Sender<bool>,
}

impl ActiveSshTunnel {
    fn summary(&self) -> SshTunnelSummary {
        SshTunnelSummary {
            id: self.id.clone(),
            asset_id: self.asset_id.clone(),
            asset_name: self.asset_name.clone(),
            mode: self.mode.clone(),
            local_host: self.local_host.clone(),
            local_port: self.local_port,
            remote_host: self.remote_host.clone(),
            remote_port: self.remote_port,
            active_connections: self.active_connections.load(Ordering::Relaxed),
            bytes_transferred: self.bytes_transferred.load(Ordering::Relaxed),
            created_at: self.created_at.clone(),
        }
    }
}

struct JumpTunnelLease {
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for JumpTunnelLease {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

#[derive(Default)]
pub struct OpsDriverRegistry {
    mysql_pools: Mutex<HashMap<String, CachedMysqlPool>>,
    postgres_pools: Mutex<HashMap<(String, String), CachedPgPool>>,
    sqlite_pools: Mutex<HashMap<String, CachedSqlitePool>>,
    redis_conns: Mutex<HashMap<(String, i64), CachedRedisConn>>,
    ssh_sessions: Mutex<HashMap<String, CachedSshSession>>,
    sftp_sessions: Mutex<HashMap<String, CachedSftpSession>>,
    ssh_tunnels: Mutex<HashMap<String, ActiveSshTunnel>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub version: Option<String>,
    pub message: String,
    pub via_tunnel: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dial_origin: String,
}

impl OpsDriverRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn invalidate_mysql_pool(&self, asset_id: &str) {
        let removed = {
            let mut guard = self.mysql_pools.lock().await;
            guard.remove(asset_id)
        };
        if let Some(entry) = removed {
            entry.pool.close().await;
            drop(entry._lease);
        }
    }

    pub async fn invalidate_all_mysql_pools(&self) {
        let drained: Vec<CachedMysqlPool> = {
            let mut guard = self.mysql_pools.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            entry.pool.close().await;
            drop(entry._lease);
        }
    }

    pub async fn invalidate_sftp_session(&self, asset_id: &str) {
        let removed = {
            let mut guard = self.sftp_sessions.lock().await;
            guard.remove(asset_id)
        };
        if let Some(entry) = removed
            && let Ok(sftp) = Arc::try_unwrap(entry.sftp)
        {
            let _ = sftp.close().await;
        }
    }

    pub async fn invalidate_all_sftp_sessions(&self) {
        let drained: Vec<CachedSftpSession> = {
            let mut guard = self.sftp_sessions.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            if let Ok(sftp) = Arc::try_unwrap(entry.sftp) {
                let _ = sftp.close().await;
            }
        }
    }

    pub async fn invalidate_ssh_session(&self, asset_id: &str) {
        self.invalidate_sftp_session(asset_id).await;
        let removed = {
            let mut guard = self.ssh_sessions.lock().await;
            guard.remove(asset_id)
        };
        if let Some(entry) = removed
            && let Ok(sess) = Arc::try_unwrap(entry.session)
        {
            sess.close().await;
        }
    }

    pub async fn invalidate_all_ssh_sessions(&self) {
        self.invalidate_all_sftp_sessions().await;
        let drained: Vec<CachedSshSession> = {
            let mut guard = self.ssh_sessions.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            if let Ok(sess) = Arc::try_unwrap(entry.session) {
                sess.close().await;
            }
        }
    }

    pub async fn invalidate_postgres_pools(&self, asset_id: &str) {
        let removed: Vec<CachedPgPool> = {
            let mut guard = self.postgres_pools.lock().await;
            let keys: Vec<(String, String)> = guard
                .keys()
                .filter(|(aid, _)| aid == asset_id)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|k| guard.remove(&k))
                .collect()
        };
        for entry in removed {
            entry.pool.close().await;
            drop(entry._lease);
        }
    }

    pub async fn invalidate_all_postgres_pools(&self) {
        let drained: Vec<CachedPgPool> = {
            let mut guard = self.postgres_pools.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            entry.pool.close().await;
            drop(entry._lease);
        }
    }

    pub async fn invalidate_sqlite_pool(&self, asset_id: &str) {
        let removed = {
            let mut guard = self.sqlite_pools.lock().await;
            guard.remove(asset_id)
        };
        if let Some(entry) = removed {
            entry.pool.close().await;
        }
    }

    pub async fn invalidate_all_sqlite_pools(&self) {
        let drained: Vec<CachedSqlitePool> = {
            let mut guard = self.sqlite_pools.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in drained {
            entry.pool.close().await;
        }
    }

    pub async fn invalidate_redis_conns(&self, asset_id: &str) {
        let mut guard = self.redis_conns.lock().await;
        guard.retain(|(aid, _), _| aid != asset_id);
    }

    pub async fn invalidate_all_redis_conns(&self) {
        let mut guard = self.redis_conns.lock().await;
        guard.clear();
    }

    pub async fn invalidate_asset_drivers(&self, asset_id: &str) {
        self.invalidate_mysql_pool(asset_id).await;
        self.invalidate_postgres_pools(asset_id).await;
        self.invalidate_sqlite_pool(asset_id).await;
        self.invalidate_redis_conns(asset_id).await;
        self.invalidate_ssh_session(asset_id).await;
    }

    pub async fn invalidate_all_drivers(&self) {
        self.invalidate_all_ssh_sessions().await;
        self.invalidate_all_mysql_pools().await;
        self.invalidate_all_postgres_pools().await;
        self.invalidate_all_sqlite_pools().await;
        self.invalidate_all_redis_conns().await;
    }

    pub async fn resolve_ssh_config_async<B: OpsBackend>(
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<SshConfigPatch>,
    ) -> OpsResult<(SshEndpointConfig, Option<String>)> {
        let transient_otp = override_patch
            .as_ref()
            .and_then(|p| p.one_time_code.clone())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                ssh: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.ssh.unwrap_or_default();

        let host = if !cfg.host.trim().is_empty() {
            cfg.host.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            th.to_owned()
        } else if asset.has_host_node {
            "127.0.0.1".to_owned()
        } else if let Some(vip) = asset
            .virtual_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            vip.to_owned()
        } else {
            return Err(OpsError::Validation(
                "未配置 SSH 主机地址，请先在「连接设置」中填写主机地址".to_owned(),
            ));
        };

        let port = if cfg.port > 0 {
            cfg.port
        } else {
            asset.target_port.filter(|&p| p > 0).unwrap_or(22)
        };

        let auth_kind_norm = cfg.auth_kind.trim().to_ascii_lowercase();
        let (username, auth) = if auth_kind_norm == "credential" {
            let cred_id = cfg
                .credential_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    OpsError::Validation(
                        "当前认证方式为「凭据」，请先在「连接设置」中选择一个已保存的凭据"
                            .to_owned(),
                    )
                })?;
            let cred: StoredOpsCredential = backend.get_credential(raw_key, cred_id).await?;
            let eff_user = if !cfg.username.trim().is_empty() {
                cfg.username.trim().to_owned()
            } else if !cred.username.trim().is_empty() {
                cred.username.trim().to_owned()
            } else {
                "root".to_owned()
            };
            let auth = build_ssh_auth_material(
                &cred.auth_kind,
                cred.secret.password.as_deref(),
                cred.secret.private_key.as_deref(),
                cred.secret.passphrase.as_deref(),
                &cred.secret.mfa_primary_auth,
                cred.secret.totp_secret.as_deref(),
                transient_otp.as_deref(),
            )?;
            (eff_user, auth)
        } else {
            let eff_user = if cfg.username.trim().is_empty() {
                "root".to_owned()
            } else {
                cfg.username.trim().to_owned()
            };
            let auth = build_ssh_auth_material(
                &auth_kind_norm,
                cfg.password.as_deref(),
                cfg.private_key.as_deref(),
                cfg.passphrase.as_deref(),
                &cfg.mfa_primary_auth,
                cfg.totp_secret.as_deref(),
                transient_otp.as_deref(),
            )?;
            (eff_user, auth)
        };

        let jump_id = cfg
            .jump_host_asset_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        Ok((
            SshEndpointConfig {
                host,
                port,
                username,
                default_dir: cfg.default_dir,
                auth,
            },
            jump_id,
        ))
    }

    pub async fn resolve_mysql_config_async<B: OpsBackend>(
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<MysqlConfigPatch>,
    ) -> OpsResult<MysqlEndpointConfig> {
        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                mysql: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.mysql.unwrap_or_default();

        let host = if !cfg.host.trim().is_empty() {
            cfg.host.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            th.to_owned()
        } else if asset.has_host_node {
            "127.0.0.1".to_owned()
        } else {
            return Err(OpsError::Validation(
                "未配置 MySQL 主机地址，请先在「连接设置」中填写主机地址".to_owned(),
            ));
        };

        let port = if cfg.port > 0 {
            cfg.port
        } else {
            asset.target_port.filter(|&p| p > 0).unwrap_or(3306)
        };

        let (username, password) = if let Some(cid) = cfg
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cred: StoredOpsCredential = backend.get_credential(raw_key, cid).await?;
            let eff_user = if !cred.username.trim().is_empty() {
                cred.username.trim().to_owned()
            } else if !cfg.username.trim().is_empty() {
                cfg.username.trim().to_owned()
            } else {
                "root".to_owned()
            };
            let eff_pass = cred
                .secret
                .password
                .filter(|s| !s.is_empty())
                .or_else(|| cfg.password.filter(|s| !s.is_empty()));
            (eff_user, eff_pass)
        } else {
            let eff_user = if cfg.username.trim().is_empty() {
                "root".to_owned()
            } else {
                cfg.username.trim().to_owned()
            };
            (eff_user, cfg.password.filter(|s| !s.is_empty()))
        };

        Ok(MysqlEndpointConfig {
            host,
            port,
            username,
            password,
            database: cfg.database,
            tls: cfg.tls,
        })
    }

    pub async fn resolve_postgres_config_async<B: OpsBackend>(
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<PostgresConfigPatch>,
    ) -> OpsResult<PostgresEndpointConfig> {
        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                postgres: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.postgres.unwrap_or_default();

        let host = if !cfg.host.trim().is_empty() {
            cfg.host.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            th.to_owned()
        } else if asset.has_host_node {
            "127.0.0.1".to_owned()
        } else {
            return Err(OpsError::Validation(
                "未配置 PostgreSQL 主机地址，请先在「连接设置」中填写主机地址".to_owned(),
            ));
        };

        let port = if cfg.port > 0 {
            cfg.port
        } else {
            asset.target_port.filter(|&p| p > 0).unwrap_or(5432)
        };

        let (username, password) = if let Some(cid) = cfg
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cred: StoredOpsCredential = backend.get_credential(raw_key, cid).await?;
            let eff_user = if !cred.username.trim().is_empty() {
                cred.username.trim().to_owned()
            } else if !cfg.username.trim().is_empty() {
                cfg.username.trim().to_owned()
            } else {
                "postgres".to_owned()
            };
            let eff_pass = cred
                .secret
                .password
                .filter(|s| !s.is_empty())
                .or_else(|| cfg.password.filter(|s| !s.is_empty()));
            (eff_user, eff_pass)
        } else {
            let eff_user = if cfg.username.trim().is_empty() {
                "postgres".to_owned()
            } else {
                cfg.username.trim().to_owned()
            };
            (eff_user, cfg.password.filter(|s| !s.is_empty()))
        };

        let database = if cfg.database.trim().is_empty() {
            "postgres".to_owned()
        } else {
            cfg.database.trim().to_owned()
        };

        Ok(PostgresEndpointConfig {
            host,
            port,
            username,
            password,
            database,
            tls: cfg.tls,
        })
    }

    pub fn resolve_sqlite_config(
        asset: &ResolvedOpsAsset,
        override_patch: Option<SqliteConfigPatch>,
    ) -> OpsResult<SqliteEndpointConfig> {
        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                sqlite: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.sqlite.unwrap_or_default();
        let path = if !cfg.path.trim().is_empty() {
            cfg.path.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            th.to_owned()
        } else {
            return Err(OpsError::Validation(
                "未配置 SQLite 数据库文件路径，请先在「连接设置」中填写 path".to_owned(),
            ));
        };
        Ok(SqliteEndpointConfig {
            path,
            ssh_asset_id: cfg
                .ssh_asset_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            read_only: cfg.read_only,
        })
    }

    pub async fn resolve_redis_config_async<B: OpsBackend>(
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<RedisConfigPatch>,
    ) -> OpsResult<redis_driver::RedisEndpointConfig> {
        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                redis: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.redis.unwrap_or_default();

        let host = if !cfg.host.trim().is_empty() {
            cfg.host.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            th.to_owned()
        } else if asset.has_host_node {
            "127.0.0.1".to_owned()
        } else {
            return Err(OpsError::Validation(
                "未配置 Redis 主机地址，请先在「连接设置」中填写主机地址".to_owned(),
            ));
        };

        let port = if cfg.port > 0 {
            cfg.port
        } else {
            asset.target_port.filter(|&p| p > 0).unwrap_or(6379)
        };

        let (username, password) = if let Some(cid) = cfg
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cred: StoredOpsCredential = backend.get_credential(raw_key, cid).await?;
            let eff_user = if !cred.username.trim().is_empty() {
                cred.username.trim().to_owned()
            } else {
                cfg.username.trim().to_owned()
            };
            let eff_pass = cred
                .secret
                .password
                .filter(|s| !s.is_empty())
                .or_else(|| cfg.password.filter(|s| !s.is_empty()));
            (eff_user, eff_pass)
        } else {
            (
                cfg.username.trim().to_owned(),
                cfg.password.filter(|s| !s.is_empty()),
            )
        };

        Ok(redis_driver::RedisEndpointConfig {
            host,
            port,
            username,
            password,
            database: cfg.database.clamp(0, 1024),
            tls: cfg.tls,
            tls_skip_verify: cfg.tls_skip_verify,
        })
    }

    pub fn resolve_docker_config(
        asset: &ResolvedOpsAsset,
        override_patch: Option<DockerConfigPatch>,
    ) -> DockerEndpointConfig {
        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                docker: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.docker.unwrap_or_default();
        let endpoint = if !cfg.endpoint.trim().is_empty() {
            cfg.endpoint.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if th.starts_with("unix://") || th.starts_with("tcp://") || th.starts_with("http://") {
                th.to_owned()
            } else {
                format!("tcp://{th}:{}", asset.target_port.filter(|&p| p > 0).unwrap_or(2375))
            }
        } else {
            "unix:///var/run/docker.sock".to_owned()
        };
        DockerEndpointConfig {
            endpoint,
            ssh_asset_id: cfg
                .ssh_asset_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        }
    }

    pub async fn resolve_s3_config_async<B: OpsBackend>(
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<S3ConfigPatch>,
    ) -> OpsResult<S3EndpointConfig> {
        let effective = match override_patch {
            Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
                s3: Some(p),
                ..Default::default()
            }),
            None => asset.config.clone(),
        };
        let cfg = effective.s3.unwrap_or_default();

        let endpoint = if !cfg.endpoint.trim().is_empty() {
            cfg.endpoint.trim().to_owned()
        } else if let Some(th) = asset
            .target_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if th.starts_with("http://") || th.starts_with("https://") {
                th.to_owned()
            } else {
                let port = asset.target_port.filter(|&p| p > 0).unwrap_or(443);
                if port == 443 {
                    format!("https://{th}")
                } else if port == 80 {
                    format!("http://{th}")
                } else {
                    format!("https://{th}:{port}")
                }
            }
        } else {
            return Err(OpsError::Validation(
                "未配置 S3 Endpoint，请先在「连接设置」中填写 Endpoint URL".to_owned(),
            ));
        };

        let region = if cfg.region.trim().is_empty() {
            "us-east-1".to_owned()
        } else {
            cfg.region.trim().to_owned()
        };

        let default_bucket = if cfg.bucket.trim().is_empty() {
            None
        } else {
            Some(cfg.bucket.trim().to_owned())
        };

        let (access_key_id, secret_access_key) = if let Some(cid) = cfg
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cred: StoredOpsCredential = backend.get_credential(raw_key, cid).await?;
            let eff_ak = if !cred.username.trim().is_empty() {
                cred.username.trim().to_owned()
            } else {
                cfg.access_key_id.trim().to_owned()
            };
            let eff_sk = cred
                .secret
                .password
                .filter(|s| !s.is_empty())
                .or_else(|| cfg.secret_access_key.filter(|s| !s.is_empty()));
            (eff_ak, eff_sk)
        } else {
            (
                cfg.access_key_id.trim().to_owned(),
                cfg.secret_access_key.filter(|s| !s.is_empty()),
            )
        };

        if access_key_id.is_empty() {
            return Err(OpsError::Validation(
                "缺少 S3 Access Key ID，请在「连接设置」中填写或绑定凭据".to_owned(),
            ));
        }
        let secret_access_key = secret_access_key.ok_or_else(|| {
            OpsError::Validation(
                "缺少 S3 Secret Access Key，请在「连接设置」中填写或绑定凭据".to_owned(),
            )
        })?;

        Ok(S3EndpointConfig {
            endpoint,
            region,
            default_bucket,
            access_key_id,
            secret_access_key,
            session_token: cfg.session_token.filter(|s| !s.is_empty()),
            path_style: cfg.path_style,
            tls_skip_verify: cfg.tls_skip_verify,
        })
    }

pub async fn resolve_elasticsearch_config_async<B: OpsBackend>(
    backend: &B,
    raw_key: &str,
    asset: &ResolvedOpsAsset,
    override_patch: Option<ElasticsearchConfigPatch>,
) -> OpsResult<EsEndpointConfig> {
    let effective = match override_patch {
        Some(p) => asset.config.merge_patch(UpdateOpsConfigInput {
            elasticsearch: Some(p),
            ..Default::default()
        }),
        None => asset.config.clone(),
    };
    let cfg = effective.elasticsearch.unwrap_or_default();

    let endpoint = if !cfg.endpoint.trim().is_empty() {
        cfg.endpoint.trim().to_owned()
    } else if let Some(th) = asset
        .target_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        derive_es_endpoint_from_host_port(th, asset.target_port)
    } else {
        return Err(OpsError::Validation(
            "未配置 Elasticsearch Endpoint，请先在「连接设置」中填写 Endpoint URL".to_owned(),
        ));
    };

        let mut auth_type = cfg.auth_type.trim().to_ascii_lowercase();
        let (username, password) = if let Some(cid) = cfg
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cred: StoredOpsCredential = backend.get_credential(raw_key, cid).await?;
            if auth_type.is_empty() || auth_type == "none" {
                auth_type = "basic".to_owned();
            }
            let eff_user = if !cred.username.trim().is_empty() {
                cred.username.trim().to_owned()
            } else {
                cfg.username.trim().to_owned()
            };
            let eff_pass = cred
                .secret
                .password
                .filter(|s| !s.is_empty())
                .or_else(|| cfg.password.filter(|s| !s.is_empty()));
            (eff_user, eff_pass)
        } else {
            (
                cfg.username.trim().to_owned(),
                cfg.password.filter(|s| !s.is_empty()),
            )
        };

        if auth_type.is_empty() {
            auth_type = "none".to_owned();
        }

        Ok(EsEndpointConfig {
            endpoint,
            auth_type,
            username,
            password,
            api_key: cfg.api_key.filter(|s| !s.trim().is_empty()),
            bearer_token: cfg.bearer_token.filter(|s| !s.trim().is_empty()),
            default_index: cfg.default_index.trim().to_owned(),
            tls_skip_verify: cfg.tls_skip_verify,
            read_only: cfg.read_only,
            timeout_secs: if cfg.timeout_secs == 0 {
                30
            } else {
                cfg.timeout_secs.clamp(1, 300)
            },
        })
    }

    /// Resolves a Docker endpoint and, when targeting a TCP endpoint behind a PeerLink node,
    /// transparently establishes a loopback tunnel lease.
    pub async fn dial_docker_endpoint<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<DockerConfigPatch>,
    ) -> OpsResult<DialedDockerEndpoint> {
        let cfg = Self::resolve_docker_config(asset, override_patch);
        if let Some(ssh_id) = cfg.ssh_asset_id.clone() {
            return Ok(DialedDockerEndpoint {
                endpoint: cfg.endpoint,
                ssh_asset_id: Some(ssh_id),
                via_tunnel: false,
                _lease: None,
            });
        }
        if let Some((host, port)) = docker::parse_tcp_endpoint(&cfg.endpoint) {
            let ep = crate::proxy_chain::dial_for_asset(self, backend, raw_key, asset, &host, port)
                .await?;
            return Ok(DialedDockerEndpoint {
                endpoint: format!("tcp://{}:{}", ep.dial_host, ep.dial_port),
                ssh_asset_id: None,
                via_tunnel: ep.via_tunnel,
                _lease: ep.lease,
            });
        }
        Ok(DialedDockerEndpoint {
            endpoint: cfg.endpoint,
            ssh_asset_id: None,
            via_tunnel: false,
            _lease: None,
        })
    }

    /// Opens a fresh dedicated SSH session (used by tests and tunnels).
    /// Supports both PeerLink tunneling and multi-hop SSH Bastion jump hosts (up to 4 hops).
    pub async fn open_ssh_session<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<SshConfigPatch>,
    ) -> OpsResult<SshConnectedSession> {
        self.open_ssh_session_with_depth(backend, raw_key, asset, override_patch, None, 0)
            .await
    }

    /// Opens a fresh SSH session with an interactive keyboard-interactive / MFA responder
    /// (used by WebSocket PTY tabs so users without a saved TOTP secret can answer live 2FA challenges).
    pub async fn open_ssh_session_interactive<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<SshConfigPatch>,
        interactive_responder: Option<InteractiveChallengeResponder>,
    ) -> OpsResult<SshConnectedSession> {
        self.open_ssh_session_with_depth(
            backend,
            raw_key,
            asset,
            override_patch,
            interactive_responder,
            0,
        )
        .await
    }

    fn open_ssh_session_with_depth<'a, B: OpsBackend>(
        &'a self,
        backend: &'a B,
        raw_key: &'a str,
        asset: &'a ResolvedOpsAsset,
        override_patch: Option<SshConfigPatch>,
        interactive_responder: Option<InteractiveChallengeResponder>,
        depth: u8,
    ) -> Pin<Box<dyn Future<Output = OpsResult<SshConnectedSession>> + Send + 'a>> {
        Box::pin(async move {
            if depth > 4 {
                return Err(OpsError::Validation(
                    "SSH 跳板机链过深或存在循环引用（最多支持 4 跳）".to_owned(),
                ));
            }
            let (cfg, jump_id) =
                Self::resolve_ssh_config_async(backend, raw_key, asset, override_patch).await?;

            if let Some(jump_asset_id) = jump_id {
                if jump_asset_id == asset.id {
                    return Err(OpsError::Validation("SSH 跳板机不能指向自身".to_owned()));
                }
                let jump_asset = backend.resolve_asset(raw_key, &jump_asset_id).await?;
                let jump_session = self
                    .open_ssh_session_with_depth(
                        backend,
                        raw_key,
                        &jump_asset,
                        None,
                        None,
                        depth + 1,
                    )
                    .await?;

                let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
                    OpsError::Internal(format!("绑定跳板机本地转发端口失败: {e}"))
                })?;
                let local_port = listener
                    .local_addr()
                    .map_err(|e| OpsError::Internal(e.to_string()))?
                    .port();
                let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
                let target_host = cfg.host.clone();
                let target_port = cfg.port;

                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                let Ok((mut tcp_stream, peer_addr)) = accepted else {
                                    break;
                                };
                                let Ok(channel) = jump_session
                                    .handle
                                    .channel_open_direct_tcpip(
                                        target_host.clone(),
                                        u32::from(target_port),
                                        peer_addr.ip().to_string(),
                                        u32::from(peer_addr.port()),
                                    )
                                    .await
                                else {
                                    break;
                                };
                                let mut ch_stream = channel.into_stream();
                                let mut conn_shutdown = shutdown_rx.clone();
                                tokio::spawn(async move {
                                    tokio::select! {
                                        _ = tokio::io::copy_bidirectional(&mut tcp_stream, &mut ch_stream) => {}
                                        _ = conn_shutdown.changed() => {}
                                    }
                                });
                            }
                        }
                    }
                    jump_session.close().await;
                });

                let lease: Arc<dyn Send + Sync> = Arc::new(JumpTunnelLease { shutdown_tx });
                return ssh::connect_and_authenticate_via_interactive(
                    &cfg,
                    "127.0.0.1",
                    local_port,
                    true,
                    Some(lease),
                    interactive_responder,
                )
                .await;
            }

            let endpoint = crate::proxy_chain::dial_for_asset(
                self, backend, raw_key, asset, &cfg.host, cfg.port,
            )
            .await?;
            ssh::connect_and_authenticate_via_interactive(
                &cfg,
                &endpoint.dial_host,
                endpoint.dial_port,
                endpoint.via_tunnel,
                endpoint.lease,
                interactive_responder,
            )
            .await
        })
    }

    /// Returns a cached multiplexed SSH session for instant SFTP/telemetry/exec operations,
    /// transparently reconnecting if closed, idle > 5 min, or config changed.
    pub async fn ssh_session_cached<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
    ) -> OpsResult<Arc<SshConnectedSession>> {
        let (cfg, jump_id) = Self::resolve_ssh_config_async(backend, raw_key, asset, None).await?;
        let fp = ssh_config_fingerprint(asset, &cfg, jump_id.as_deref());
        {
            let mut guard = self.ssh_sessions.lock().await;
            if let Some(entry) = guard.get_mut(&asset.id)
                && entry.fingerprint == fp
                && !entry.session.handle.is_closed()
                && entry.last_used.elapsed() < Duration::from_secs(300)
            {
                entry.last_used = Instant::now();
                return Ok(entry.session.clone());
            }
        }

        let fresh = Arc::new(
            self.open_ssh_session(backend, raw_key, asset, None)
                .await?,
        );
        let old = {
            let mut guard = self.ssh_sessions.lock().await;
            guard.insert(
                asset.id.clone(),
                CachedSshSession {
                    fingerprint: fp,
                    session: fresh.clone(),
                    last_used: Instant::now(),
                },
            )
        };
        if let Some(prev) = old
            && let Ok(sess) = Arc::try_unwrap(prev.session)
        {
            sess.close().await;
        }
        Ok(fresh)
    }

    /// Returns a cached SFTP subsystem handle bound to the cached SSH session,
    /// avoiding per-request SFTP channel open/close roundtrips.
    pub async fn sftp_session_cached<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
    ) -> OpsResult<(Arc<SshConnectedSession>, Arc<SftpSession>)> {
        let ssh = self.ssh_session_cached(backend, raw_key, asset).await?;
        {
            let mut guard = self.sftp_sessions.lock().await;
            if let Some(entry) = guard.get_mut(&asset.id)
                && Arc::ptr_eq(&entry.ssh, &ssh)
                && !ssh.handle.is_closed()
                && entry.last_used.elapsed() < Duration::from_secs(300)
            {
                entry.last_used = Instant::now();
                return Ok((ssh, entry.sftp.clone()));
            }
        }

        let sftp = Arc::new(ssh::open_sftp(&ssh).await?);
        let old = {
            let mut guard = self.sftp_sessions.lock().await;
            guard.insert(
                asset.id.clone(),
                CachedSftpSession {
                    ssh: ssh.clone(),
                    sftp: sftp.clone(),
                    last_used: Instant::now(),
                },
            )
        };
        if let Some(prev) = old
            && let Ok(prev_sftp) = Arc::try_unwrap(prev.sftp)
        {
            let _ = prev_sftp.close().await;
        }
        Ok((ssh, sftp))
    }

    // ── SSH Tunnels: -L Local Forward / -R Remote Forward / -D SOCKS5 Proxy ──

    pub async fn list_ssh_tunnels(&self, asset_id: Option<&str>) -> Vec<SshTunnelSummary> {
        let mut guard = self.ssh_tunnels.lock().await;
        // Automatically prune tunnels whose background task has exited
        guard.retain(|_, t| t.shutdown_tx.receiver_count() > 0);
        let mut out: Vec<SshTunnelSummary> = guard
            .values()
            .filter(|t| asset_id.is_none_or(|aid| t.asset_id == aid))
            .map(ActiveSshTunnel::summary)
            .collect();
        out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_ssh_tunnel<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        mode: &str,
        local_host: Option<String>,
        local_port: u16,
        remote_host: String,
        remote_port: u16,
    ) -> OpsResult<SshTunnelSummary> {
        let norm_mode = match mode.trim().to_ascii_lowercase().as_str() {
            "remote" | "r" | "-r" => "remote",
            "socks5" | "socks" | "dynamic" | "d" | "-d" => "socks5",
            _ => "local",
        };
        let local_host = local_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("127.0.0.1")
            .to_owned();
        let remote_host = remote_host.trim().to_owned();

        match norm_mode {
            "local" => {
                if remote_host.is_empty() {
                    return Err(OpsError::Validation("隧道目标主机地址不能为空".to_owned()));
                }
                if remote_port == 0 {
                    return Err(OpsError::Validation("隧道目标端口无效".to_owned()));
                }
                if local_port != 0 && local_port < 1024 {
                    return Err(OpsError::Validation(
                        "本地转发端口必须 >= 1024（或填 0 自动分配）".to_owned(),
                    ));
                }
            }
            "socks5" => {
                if local_port != 0 && local_port < 1024 {
                    return Err(OpsError::Validation(
                        "SOCKS5 本地监听端口必须 >= 1024（或填 0 自动分配）".to_owned(),
                    ));
                }
            }
            "remote" => {
                if local_port == 0 {
                    return Err(OpsError::Validation(
                        "远程转发 (-R) 需要填写要暴露的本地目标端口".to_owned(),
                    ));
                }
                if remote_port != 0 && remote_port < 1024 {
                    return Err(OpsError::Validation(
                        "远程监听端口必须 >= 1024（或填 0 由远端自动分配）".to_owned(),
                    ));
                }
            }
            _ => {}
        }

        let session = self.open_ssh_session(backend, raw_key, asset, None).await?;
        let id = Uuid::now_v7().simple().to_string();
        let created_at = Utc::now().to_rfc3339();
        let active_connections = Arc::new(AtomicUsize::new(0));
        let bytes_transferred = Arc::new(AtomicU64::new(0));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        if norm_mode == "remote" {
            let bind_host = if remote_host.is_empty() {
                "127.0.0.1".to_owned()
            } else {
                remote_host
            };
            let target = RemoteForwardTarget {
                local_host: local_host.clone(),
                local_port,
                active_connections: active_connections.clone(),
                bytes_transferred: bytes_transferred.clone(),
            };
            if let Ok(mut guard) = session.remote_forwards.lock() {
                guard.insert(u32::from(remote_port), target.clone());
            }

            let bound_remote_u32 = session
                .handle
                .tcpip_forward(bind_host.clone(), u32::from(remote_port))
                .await
                .map_err(|err| {
                    OpsError::DriverConnection(format!(
                        "远端端口转发 (-R {bind_host}:{remote_port}) 被拒绝或失败（请检查远端 sshd_config AllowTcpForwarding）: {err}"
                    ))
                })?;
            let bound_remote_port = if bound_remote_u32 > 0 && bound_remote_u32 <= u32::from(u16::MAX)
            {
                bound_remote_u32 as u16
            } else {
                remote_port
            };
            if let Ok(mut guard) = session.remote_forwards.lock() {
                guard.insert(u32::from(bound_remote_port), target);
            }

            let entry = ActiveSshTunnel {
                id: id.clone(),
                asset_id: asset.id.clone(),
                asset_name: asset.name.clone(),
                mode: "remote".to_owned(),
                local_host,
                local_port,
                remote_host: bind_host.clone(),
                remote_port: bound_remote_port,
                active_connections,
                bytes_transferred,
                created_at,
                shutdown_tx,
            };
            let summary = entry.summary();
            {
                let mut guard = self.ssh_tunnels.lock().await;
                guard.insert(id, entry);
            }

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {
                            if session.handle.is_closed() {
                                break;
                            }
                        }
                    }
                }
                let _ = session
                    .handle
                    .cancel_tcpip_forward(bind_host, u32::from(bound_remote_port))
                    .await;
                session.close().await;
            });

            return Ok(summary);
        }

        // Local (-L) or Dynamic SOCKS5 (-D) binds a loopback TcpListener
        let listener = TcpListener::bind(("127.0.0.1", local_port))
            .await
            .map_err(|err| {
                OpsError::DriverConnection(format!(
                    "本地隧道端口 127.0.0.1:{local_port} 绑定失败: {err}"
                ))
            })?;
        let bound_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(local_port);

        let entry = ActiveSshTunnel {
            id: id.clone(),
            asset_id: asset.id.clone(),
            asset_name: asset.name.clone(),
            mode: norm_mode.to_owned(),
            local_host: "127.0.0.1".to_owned(),
            local_port: bound_port,
            remote_host: if norm_mode == "socks5" {
                "SOCKS5".to_owned()
            } else {
                remote_host.clone()
            },
            remote_port: if norm_mode == "socks5" { 0 } else { remote_port },
            active_connections: active_connections.clone(),
            bytes_transferred: bytes_transferred.clone(),
            created_at,
            shutdown_tx,
        };
        let summary = entry.summary();
        {
            let mut guard = self.ssh_tunnels.lock().await;
            guard.insert(id, entry);
        }

        let is_socks5 = norm_mode == "socks5";
        let session = Arc::new(session);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((mut tcp_stream, peer_addr)) = accepted else {
                            break;
                        };
                        if session.handle.is_closed() {
                            break;
                        }
                        let active_counter = active_connections.clone();
                        let bytes_counter = bytes_transferred.clone();
                        let mut shutdown_conn_rx = shutdown_rx.clone();

                        if is_socks5 {
                            let sess_c = session.clone();
                            tokio::spawn(async move {
                                let Ok((dst_host, dst_port)) = socks5_handshake(&mut tcp_stream).await else {
                                    return;
                                };
                                let Ok(channel) = sess_c
                                    .handle
                                    .channel_open_direct_tcpip(
                                        dst_host,
                                        u32::from(dst_port),
                                        peer_addr.ip().to_string(),
                                        u32::from(peer_addr.port()),
                                    )
                                    .await
                                else {
                                    let _ = tcp_stream.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await;
                                    return;
                                };
                                if tcp_stream.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await.is_err() {
                                    return;
                                }
                                active_counter.fetch_add(1, Ordering::Relaxed);
                                let mut ch_stream = channel.into_stream();
                                tokio::select! {
                                    res = tokio::io::copy_bidirectional(&mut tcp_stream, &mut ch_stream) => {
                                        if let Ok((up, down)) = res {
                                            bytes_counter.fetch_add(up.saturating_add(down), Ordering::Relaxed);
                                        }
                                    }
                                    _ = shutdown_conn_rx.changed() => {}
                                }
                                active_counter.fetch_sub(1, Ordering::Relaxed);
                            });
                        } else {
                            let Ok(channel) = session
                                .handle
                                .channel_open_direct_tcpip(
                                    remote_host.clone(),
                                    u32::from(remote_port),
                                    peer_addr.ip().to_string(),
                                    u32::from(peer_addr.port()),
                                )
                                .await
                            else {
                                continue;
                            };
                            active_counter.fetch_add(1, Ordering::Relaxed);
                            tokio::spawn(async move {
                                let mut ch_stream = channel.into_stream();
                                tokio::select! {
                                    res = tokio::io::copy_bidirectional(&mut tcp_stream, &mut ch_stream) => {
                                        if let Ok((up, down)) = res {
                                            bytes_counter.fetch_add(up.saturating_add(down), Ordering::Relaxed);
                                        }
                                    }
                                    _ = shutdown_conn_rx.changed() => {}
                                }
                                active_counter.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                    }
                }
            }
            if let Ok(sess) = Arc::try_unwrap(session) {
                sess.close().await;
            }
        });

        Ok(summary)
    }

    pub async fn stop_ssh_tunnel(&self, asset_id: &str, tunnel_id: &str) -> OpsResult<SshTunnelSummary> {
        let removed = {
            let mut guard = self.ssh_tunnels.lock().await;
            let matches_asset = guard
                .get(tunnel_id)
                .is_some_and(|t| t.asset_id == asset_id);
            if !matches_asset {
                return Err(OpsError::NotFound("未找到属于该主机的活跃 SSH 隧道".to_owned()));
            }
            guard.remove(tunnel_id)
        };
        let Some(tunnel) = removed else {
            return Err(OpsError::NotFound("活跃 SSH 隧道不存在".to_owned()));
        };
        let summary = tunnel.summary();
        let _ = tunnel.shutdown_tx.send(true);
        Ok(summary)
    }

    pub async fn mysql_pool<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
    ) -> OpsResult<MySqlPool> {
        let logical_cfg = Self::resolve_mysql_config_async(backend, raw_key, asset, None).await?;
        let fp = mysql_config_fingerprint(asset, &logical_cfg);

        {
            let guard = self.mysql_pools.lock().await;
            if let Some(cached) = guard.get(&asset.id)
                && cached.fingerprint == fp
                && !cached.pool.is_closed()
            {
                return Ok(cached.pool.clone());
            }
        }

        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;

        let dial_cfg = MysqlEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: logical_cfg.database.clone(),
            tls: logical_cfg.tls,
        };
        let pool = mysql::connect_pool(&dial_cfg, 6).await?;

        let old = {
            let mut guard = self.mysql_pools.lock().await;
            guard.insert(
                asset.id.clone(),
                CachedMysqlPool {
                    fingerprint: fp,
                    pool: pool.clone(),
                    _lease: endpoint.lease,
                },
            )
        };
        if let Some(prev) = old {
            prev.pool.close().await;
            drop(prev._lease);
        }

        Ok(pool)
    }

    pub async fn postgres_pool<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        db_override: Option<&str>,
    ) -> OpsResult<(PgPool, String)> {
        let logical_cfg = Self::resolve_postgres_config_async(backend, raw_key, asset, None).await?;
        let eff_db = db_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&logical_cfg.database)
            .to_owned();
        let fp = postgres_config_fingerprint(asset, &logical_cfg, &eff_db);
        let cache_key = (asset.id.clone(), eff_db.clone());

        {
            let guard = self.postgres_pools.lock().await;
            if let Some(cached) = guard.get(&cache_key)
                && cached.fingerprint == fp
                && !cached.pool.is_closed()
            {
                return Ok((cached.pool.clone(), eff_db));
            }
        }

        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;
        let dial_cfg = PostgresEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: eff_db.clone(),
            tls: logical_cfg.tls,
        };
        let pool = postgres::connect_pool(&dial_cfg, Some(&eff_db), 6).await?;

        let old = {
            let mut guard = self.postgres_pools.lock().await;
            guard.insert(
                cache_key,
                CachedPgPool {
                    fingerprint: fp,
                    pool: pool.clone(),
                    _lease: endpoint.lease,
                },
            )
        };
        if let Some(prev) = old {
            prev.pool.close().await;
            drop(prev._lease);
        }
        Ok((pool, eff_db))
    }

    /// Returns a cached SQLite pool. If the SQLite asset configures `ssh_asset_id`,
    /// transparently pulls the remote `.db` file via cached SFTP to a per-asset local temp cache.
    pub async fn sqlite_pool<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
    ) -> OpsResult<ActiveSqliteHandle> {
        let cfg = Self::resolve_sqlite_config(asset, None)?;
        let fp = sqlite_config_fingerprint(asset, &cfg);

        {
            let guard = self.sqlite_pools.lock().await;
            if let Some(cached) = guard.get(&asset.id)
                && cached.fingerprint == fp
                && !cached.pool.is_closed()
            {
                return Ok(ActiveSqliteHandle {
                    pool: cached.pool.clone(),
                    local_path: cached.local_path.clone(),
                    display_name: cached.display_name.clone(),
                    remote_ssh_asset_id: cached.remote_ssh_asset_id.clone(),
                    remote_path: cached.remote_path.clone(),
                    read_only: cached.read_only,
                });
            }
        }

        let display_name = sqlite::display_db_name(&cfg.path);
        let (local_path, self_contained) = if let Some(ssh_id) = cfg.ssh_asset_id.as_deref() {
            let ssh_asset = backend.resolve_asset(raw_key, ssh_id).await?;
            let remote_path = ssh::normalize_sftp_path(&cfg.path)?;
            let (_ssh, sftp) = self
                .sftp_session_cached(backend, raw_key, &ssh_asset)
                .await?;
            let (_fname, bytes) = ssh::sftp_download_file(&sftp, &remote_path, 64 * 1024 * 1024)
                .await
                .map_err(|e| {
                    OpsError::DriverConnection(format!(
                        "从 SSH 主机 `{}` 拉取远端 SQLite 文件 `{remote_path}` 失败: {e}",
                        ssh_asset.name
                    ))
                })?;

            let cache_dir = std::env::temp_dir().join("moralink-remote-sqlite");
            tokio::fs::create_dir_all(&cache_dir)
                .await
                .map_err(|e| OpsError::Internal(format!("创建远端 SQLite 缓存目录失败: {e}")))?;
            let safe_id: String = asset
                .id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                .collect();
            let cache_file = cache_dir.join(format!("{safe_id}.db"));
            tokio::fs::write(&cache_file, &bytes)
                .await
                .map_err(|e| OpsError::Internal(format!("写入远端 SQLite 本地缓存失败: {e}")))?;
            (cache_file, true)
        } else {
            let p = PathBuf::from(&cfg.path);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
                && !parent.exists()
            {
                return Err(OpsError::Validation(format!(
                    "SQLite 文件父目录不存在: {}",
                    parent.display()
                )));
            }
            (p, false)
        };

        let pool = sqlite::connect_pool(&local_path, 4, cfg.read_only, self_contained).await?;
        let handle = ActiveSqliteHandle {
            pool: pool.clone(),
            local_path: local_path.clone(),
            display_name: display_name.clone(),
            remote_ssh_asset_id: cfg.ssh_asset_id.clone(),
            remote_path: if cfg.ssh_asset_id.is_some() {
                Some(cfg.path.clone())
            } else {
                None
            },
            read_only: cfg.read_only,
        };

        let old = {
            let mut guard = self.sqlite_pools.lock().await;
            guard.insert(
                asset.id.clone(),
                CachedSqlitePool {
                    fingerprint: fp,
                    pool,
                    local_path,
                    display_name,
                    remote_ssh_asset_id: cfg.ssh_asset_id,
                    remote_path: handle.remote_path.clone(),
                    read_only: cfg.read_only,
                },
            )
        };
        if let Some(prev) = old {
            prev.pool.close().await;
        }
        Ok(handle)
    }

    /// Uploads modified local cache of an SSH Remote SQLite database back to the remote host via SFTP.
    pub async fn sync_remote_sqlite_push<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        handle: &ActiveSqliteHandle,
    ) -> OpsResult<Option<u64>> {
        let (Some(ssh_id), Some(remote_raw)) = (
            handle.remote_ssh_asset_id.as_deref(),
            handle.remote_path.as_deref(),
        ) else {
            return Ok(None);
        };
        if handle.read_only {
            return Ok(None);
        }
        // Flush any pending WAL frames before reading the file bytes
        let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&handle.pool)
            .await;
        let bytes = tokio::fs::read(&handle.local_path)
            .await
            .map_err(|e| OpsError::Internal(format!("读取本地 SQLite 缓存以回传失败: {e}")))?;
        if bytes.len() < 16 || &bytes[..16] != b"SQLite format 3\0" {
            return Err(OpsError::Internal(
                "远端 SQLite 缓存校验失败（非有效 SQLite 文件头），已中止回传以防损坏远端文件"
                    .to_owned(),
            ));
        }
        let remote_path = ssh::normalize_sftp_path(remote_raw)?;
        let ssh_asset = backend.resolve_asset(raw_key, ssh_id).await?;
        let (_ssh, sftp) = self
            .sftp_session_cached(backend, raw_key, &ssh_asset)
            .await?;
        let written = ssh::sftp_write_file(&sftp, &remote_path, &bytes).await?;
        Ok(Some(written))
    }

    /// Returns a cached pooled `MultiplexedConnection` keyed by `(asset_id, db)`.
    pub async fn redis_conn<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        db_override: Option<i64>,
    ) -> OpsResult<(MultiplexedConnection, i64)> {
        let logical_cfg = Self::resolve_redis_config_async(backend, raw_key, asset, None).await?;
        let eff_db = db_override.unwrap_or(logical_cfg.database).clamp(0, 1024);
        let fp = redis_config_fingerprint(asset, &logical_cfg, eff_db);
        let cache_key = (asset.id.clone(), eff_db);

        {
            let guard = self.redis_conns.lock().await;
            if let Some(cached) = guard.get(&cache_key)
                && cached.fingerprint == fp
            {
                return Ok((cached.conn.clone(), eff_db));
            }
        }

        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;
        let dial_cfg = redis_driver::RedisEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: eff_db,
            tls: logical_cfg.tls,
            tls_skip_verify: logical_cfg.tls_skip_verify,
        };
        let conn = redis_driver::connect(&dial_cfg, Some(eff_db)).await?;

        {
            let mut guard = self.redis_conns.lock().await;
            guard.insert(
                cache_key,
                CachedRedisConn {
                    fingerprint: fp,
                    conn: conn.clone(),
                    _lease: endpoint.lease,
                },
            );
        }
        Ok((conn, eff_db))
    }

    /// Opens a dedicated unpooled `PubSub` connection for real-time subscriptions, holding the
    /// underlying PeerLink / proxy tunnel lease alive until the returned handle is dropped.
    pub async fn redis_pubsub<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        db_override: Option<i64>,
    ) -> OpsResult<RedisPubSubHandle> {
        let logical_cfg = Self::resolve_redis_config_async(backend, raw_key, asset, None).await?;
        let eff_db = db_override.unwrap_or(logical_cfg.database).clamp(0, 1024);
        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;
        let dial_cfg = redis_driver::RedisEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: eff_db,
            tls: logical_cfg.tls,
            tls_skip_verify: logical_cfg.tls_skip_verify,
        };
        let pubsub = redis_driver::connect_pubsub(&dial_cfg, Some(eff_db)).await?;
        Ok(RedisPubSubHandle {
            pubsub,
            _lease: endpoint.lease,
        })
    }

    pub async fn test_ssh<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<SshConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let sess = self
            .open_ssh_session(backend, raw_key, asset, override_patch)
            .await?;
        let via_tunnel = sess.via_tunnel;
        let version = ssh::exec_command(&sess, "uname -sr", 6)
            .await
            .ok()
            .map(|r| r.stdout.trim().to_owned())
            .filter(|s| !s.is_empty());
        let fp = sess.fingerprint.clone();
        let target_desc = format!("{}@{}:{}", sess.username, sess.host, sess.port);
        sess.close().await;

        Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version,
            message: format!(
                "SSH 连接成功 ({target_desc}{}{})",
                if via_tunnel { " · 经隧道" } else { "" },
                if fp.is_empty() {
                    String::new()
                } else {
                    format!(" · {fp}")
                }
            ),
            via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_mysql<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<MysqlConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let logical_cfg =
            Self::resolve_mysql_config_async(backend, raw_key, asset, override_patch).await?;
        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;

        let dial_cfg = MysqlEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: logical_cfg.database.clone(),
            tls: logical_cfg.tls,
        };
        let pool = mysql::connect_pool(&dial_cfg, 1).await?;
        let ver = mysql::ping_version(&pool, &logical_cfg.host, logical_cfg.port).await;
        pool.close().await;
        drop(endpoint.lease);
        let version = ver?;

        Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(version.clone()),
            message: format!(
                "MySQL 连接成功 ({}:{}, v{}{})",
                logical_cfg.host,
                logical_cfg.port,
                version,
                if endpoint.via_tunnel {
                    " · 经 PeerLink 加密隧道"
                } else {
                    ""
                }
            ),
            via_tunnel: endpoint.via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_postgres<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<PostgresConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let logical_cfg =
            Self::resolve_postgres_config_async(backend, raw_key, asset, override_patch).await?;
        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;

        let dial_cfg = PostgresEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: logical_cfg.database.clone(),
            tls: logical_cfg.tls,
        };
        let pool = postgres::connect_pool(&dial_cfg, None, 1).await?;
        let ver = postgres::ping_version(&pool, &logical_cfg.host, logical_cfg.port).await;
        pool.close().await;
        drop(endpoint.lease);
        let version = ver?;

        Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(version.clone()),
            message: format!(
                "PostgreSQL 连接成功 ({}:{}, v{}{})",
                logical_cfg.host,
                logical_cfg.port,
                version,
                if endpoint.via_tunnel {
                    " · 经 PeerLink 加密隧道"
                } else {
                    ""
                }
            ),
            via_tunnel: endpoint.via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_sqlite<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<SqliteConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let mut temp_asset = asset.clone();
        if let Some(p) = override_patch {
            temp_asset.config = temp_asset.config.merge_patch(UpdateOpsConfigInput {
                sqlite: Some(p),
                ..Default::default()
            });
        }
        let cfg = Self::resolve_sqlite_config(&temp_asset, None)?;
        let via_remote = cfg.ssh_asset_id.is_some();
        // Force fresh open for test
        let handle = if via_remote {
            self.invalidate_sqlite_pool(&temp_asset.id).await;
            self.sqlite_pool(backend, raw_key, &temp_asset).await?
        } else {
            let p = PathBuf::from(&cfg.path);
            let pool = sqlite::connect_pool(&p, 1, cfg.read_only, false).await?;
            let ver = sqlite::ping_version(&pool).await;
            pool.close().await;
            let version = ver?;
            return Ok(DriverTestResult {
                ok: true,
                latency_ms: started.elapsed().as_millis() as u64,
                version: Some(version.clone()),
                message: format!("SQLite 打开成功 ({}, v{version})", cfg.path),
                via_tunnel: false,
                dial_origin: backend.dial_origin().to_owned(),
            });
        };
        let version = sqlite::ping_version(&handle.pool).await?;
        Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(version.clone()),
            message: format!(
                "远端 SSH SQLite 连接成功 ({}, v{version} · 经 SFTP 同步)",
                cfg.path
            ),
            via_tunnel: true,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_redis<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<RedisConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let logical_cfg =
            Self::resolve_redis_config_async(backend, raw_key, asset, override_patch).await?;
        let endpoint = crate::proxy_chain::dial_for_asset(
            self,
            backend,
            raw_key,
            asset,
            &logical_cfg.host,
            logical_cfg.port,
        )
        .await?;
        let dial_cfg = redis_driver::RedisEndpointConfig {
            host: endpoint.dial_host.clone(),
            port: endpoint.dial_port,
            username: logical_cfg.username.clone(),
            password: logical_cfg.password.clone(),
            database: logical_cfg.database,
            tls: logical_cfg.tls,
            tls_skip_verify: logical_cfg.tls_skip_verify,
        };
        let mut conn = redis_driver::connect(&dial_cfg, Some(logical_cfg.database)).await?;
        let info = redis_driver::ping_info(&mut conn, logical_cfg.database).await;
        drop(conn);
        drop(endpoint.lease);
        let info = info?;

        Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(info.version.clone()),
            message: format!(
                "Redis 连接成功 ({}:{}, db{}, v{}, keys={}{})",
                logical_cfg.host,
                logical_cfg.port,
                info.db,
                info.version,
                info.dbsize,
                if endpoint.via_tunnel {
                    " · 经 PeerLink 加密隧道"
                } else {
                    ""
                }
            ),
            via_tunnel: endpoint.via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_docker<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<DockerConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let dialed = self
            .dial_docker_endpoint(backend, raw_key, asset, override_patch)
            .await?;
        if let Some(ssh_id) = dialed.ssh_asset_id.as_deref() {
            let ssh_asset = backend.resolve_asset(raw_key, ssh_id).await?;
            let sess = self.ssh_session_cached(backend, raw_key, &ssh_asset).await?;
            let res = ssh::exec_command(
                &sess,
                "docker version --format '{{.Server.Version}}'",
                8,
            )
            .await?;
            if res.exit_code != 0 {
                return Err(OpsError::DriverConnection(format!(
                    "远端 SSH Docker 检测失败: {}",
                    res.stderr.trim()
                )));
            }
            let ver = res.stdout.trim().to_owned();
            return Ok(DriverTestResult {
                ok: true,
                latency_ms: started.elapsed().as_millis() as u64,
                version: Some(ver.clone()),
                message: format!(
                    "Docker (经 SSH `{}`) 连接成功 (v{ver})",
                    ssh_asset.name
                ),
                via_tunnel: sess.via_tunnel,
                dial_origin: backend.dial_origin().to_owned(),
            });
        }
        let info = docker::get_info(&dialed.endpoint).await?;
        Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(info.version.clone()),
            message: format!(
                "Docker 连接成功 ({}, v{}, {} running / {} containers{})",
                dialed.endpoint,
                info.version,
                info.containers_running,
                info.containers,
                if dialed.via_tunnel {
                    " · 经 PeerLink 加密隧道"
                } else {
                    ""
                }
            ),
            via_tunnel: dialed.via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_custom<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<CustomConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let started = Instant::now();
        let mut temp_asset = asset.clone();
        if let Some(p) = override_patch {
            temp_asset.config = temp_asset.config.merge_patch(UpdateOpsConfigInput {
                custom: Some(p),
                ..Default::default()
            });
        }
        let slug = temp_asset
            .config
            .custom
            .as_ref()
            .map(|c| c.type_slug.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && !matches!(s.as_str(), "http" | "custom" | "generic"));
        let custom_type = match slug.as_deref() {
            Some(s) => backend.get_custom_type(raw_key, s).await.ok().flatten(),
            None => None,
        };
        let res = crate::generic::execute_custom_http(
            self,
            backend,
            raw_key,
            &temp_asset,
            custom_type.as_ref(),
            "GET /",
            8,
        )
        .await?;
        let ok = res.status_code < 500;
        Ok(DriverTestResult {
            ok,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(format!("HTTP {}", res.status_code)),
            message: format!(
                "HTTP {} ({}{})",
                res.status_code,
                res.url,
                if res.via_tunnel { " · 经代理/隧道" } else { "" }
            ),
            via_tunnel: res.via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        })
    }

    pub async fn test_s3<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<S3ConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let cfg = Self::resolve_s3_config_async(backend, raw_key, asset, override_patch).await?;
        s3::test_connection(self, backend, raw_key, asset, &cfg).await
    }

    pub async fn test_elasticsearch<B: OpsBackend>(
        &self,
        backend: &B,
        raw_key: &str,
        asset: &ResolvedOpsAsset,
        override_patch: Option<ElasticsearchConfigPatch>,
    ) -> OpsResult<DriverTestResult> {
        let cfg = Self::resolve_elasticsearch_config_async(backend, raw_key, asset, override_patch)
            .await?;
        elasticsearch::test_connection(self, backend, raw_key, asset, &cfg).await
    }
}

fn build_ssh_auth_material(
    auth_kind: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    mfa_primary_auth: &str,
    totp_secret: Option<&str>,
    one_time_code: Option<&str>,
) -> OpsResult<SshAuthMaterial> {
    match auth_kind.trim().to_ascii_lowercase().as_str() {
        "private_key" => {
            let raw_key = private_key.unwrap_or("");
            if raw_key.trim().is_empty() {
                return Err(OpsError::Validation(
                    "当前认证方式为私钥，请先填写 SSH 私钥内容".to_owned(),
                ));
            }
            let (key_text, eff_passphrase) = ssh::parse_private_key_secret(raw_key, passphrase);
            Ok(SshAuthMaterial::PrivateKey {
                private_key: key_text,
                passphrase: eff_passphrase,
            })
        }
        "mfa" => {
            let primary = match normalize_mfa_primary(mfa_primary_auth) {
                "private_key" => {
                    let raw_key = private_key.unwrap_or("");
                    if raw_key.trim().is_empty() {
                        return Err(OpsError::Validation(
                            "MFA/2FA 首阶段认证为私钥，请先填写 SSH 私钥内容".to_owned(),
                        ));
                    }
                    let (key_text, eff_passphrase) =
                        ssh::parse_private_key_secret(raw_key, passphrase);
                    MfaPrimaryAuth::PrivateKey {
                        private_key: key_text,
                        passphrase: eff_passphrase,
                    }
                }
                "keyboard_interactive" => MfaPrimaryAuth::KeyboardInteractive {
                    password: password.filter(|s| !s.is_empty()).map(str::to_owned),
                },
                _ => match password.filter(|s| !s.is_empty()) {
                    Some(pw) => MfaPrimaryAuth::Password(pw.to_owned()),
                    None => MfaPrimaryAuth::KeyboardInteractive { password: None },
                },
            };
            Ok(SshAuthMaterial::Mfa {
                primary,
                totp_secret: totp_secret
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                one_time_code: one_time_code
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        }
        "none" => Ok(SshAuthMaterial::None),
        _ => match password.filter(|s| !s.is_empty()) {
            Some(pw) => Ok(SshAuthMaterial::Password(pw.to_owned())),
            None => {
                if let Some(raw_key) = private_key.filter(|s| !s.trim().is_empty()) {
                    let (key_text, eff_passphrase) =
                        ssh::parse_private_key_secret(raw_key, passphrase);
                    Ok(SshAuthMaterial::PrivateKey {
                        private_key: key_text,
                        passphrase: eff_passphrase,
                    })
                } else {
                    Ok(SshAuthMaterial::None)
                }
            }
        },
    }
}

fn ssh_config_fingerprint(
    asset: &ResolvedOpsAsset,
    cfg: &SshEndpointConfig,
    jump_host_id: Option<&str>,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(asset.id.as_bytes());
    h.update(b"\0");
    h.update(if asset.has_host_node { b"1" } else { b"0" });
    h.update(b"\0");
    h.update(cfg.host.as_bytes());
    h.update(b"\0");
    h.update(&cfg.port.to_le_bytes());
    h.update(b"\0");
    h.update(cfg.username.as_bytes());
    h.update(b"\0");
    h.update(jump_host_id.unwrap_or("").as_bytes());
    h.update(b"\0");
    match &cfg.auth {
        SshAuthMaterial::None => {
            h.update(b"none");
        }
        SshAuthMaterial::Password(pw) => {
            h.update(b"pw:");
            h.update(pw.as_bytes());
        }
        SshAuthMaterial::PrivateKey {
            private_key,
            passphrase,
        } => {
            h.update(b"pk:");
            h.update(private_key.as_bytes());
            h.update(b":");
            h.update(passphrase.as_deref().unwrap_or("").as_bytes());
        }
        SshAuthMaterial::Mfa {
            primary,
            totp_secret,
            ..
        } => {
            h.update(b"mfa:");
            match primary {
                MfaPrimaryAuth::Password(pw) => {
                    h.update(b"pw:");
                    h.update(pw.as_bytes());
                }
                MfaPrimaryAuth::PrivateKey {
                    private_key,
                    passphrase,
                } => {
                    h.update(b"pk:");
                    h.update(private_key.as_bytes());
                    h.update(b":");
                    h.update(passphrase.as_deref().unwrap_or("").as_bytes());
                }
                MfaPrimaryAuth::KeyboardInteractive { password } => {
                    h.update(b"ki:");
                    h.update(password.as_deref().unwrap_or("").as_bytes());
                }
            }
            h.update(b":totp:");
            h.update(totp_secret.as_deref().unwrap_or("").as_bytes());
        }
    }
    h.update(b"\0proxy:");
    if let Ok(pb) = serde_json::to_vec(&asset.config.proxy_chain) {
        h.update(&pb);
    }
    h.finalize().to_hex().to_string()
}

fn mysql_config_fingerprint(asset: &ResolvedOpsAsset, cfg: &MysqlEndpointConfig) -> String {
    let mut h = blake3::Hasher::new();
    h.update(asset.id.as_bytes());
    h.update(b"\0");
    h.update(if asset.has_host_node { b"1" } else { b"0" });
    h.update(b"\0");
    h.update(cfg.host.as_bytes());
    h.update(b"\0");
    h.update(&cfg.port.to_le_bytes());
    h.update(b"\0");
    h.update(cfg.username.as_bytes());
    h.update(b"\0");
    h.update(cfg.password.as_deref().unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(cfg.database.as_bytes());
    h.update(b"\0");
    h.update(&[u8::from(cfg.tls)]);
    h.update(b"\0proxy:");
    if let Ok(pb) = serde_json::to_vec(&asset.config.proxy_chain) {
        h.update(&pb);
    }
    h.finalize().to_hex().to_string()
}

fn postgres_config_fingerprint(
    asset: &ResolvedOpsAsset,
    cfg: &PostgresEndpointConfig,
    eff_db: &str,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"pg\0");
    h.update(asset.id.as_bytes());
    h.update(b"\0");
    h.update(if asset.has_host_node { b"1" } else { b"0" });
    h.update(b"\0");
    h.update(cfg.host.as_bytes());
    h.update(b"\0");
    h.update(&cfg.port.to_le_bytes());
    h.update(b"\0");
    h.update(cfg.username.as_bytes());
    h.update(b"\0");
    h.update(cfg.password.as_deref().unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(eff_db.as_bytes());
    h.update(b"\0");
    h.update(&[u8::from(cfg.tls)]);
    h.update(b"\0proxy:");
    if let Ok(pb) = serde_json::to_vec(&asset.config.proxy_chain) {
        h.update(&pb);
    }
    h.finalize().to_hex().to_string()
}

fn sqlite_config_fingerprint(asset: &ResolvedOpsAsset, cfg: &SqliteEndpointConfig) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"sqlite\0");
    h.update(asset.id.as_bytes());
    h.update(b"\0");
    h.update(cfg.path.as_bytes());
    h.update(b"\0");
    h.update(cfg.ssh_asset_id.as_deref().unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(&[u8::from(cfg.read_only)]);
    h.finalize().to_hex().to_string()
}

fn redis_config_fingerprint(
    asset: &ResolvedOpsAsset,
    cfg: &redis_driver::RedisEndpointConfig,
    eff_db: i64,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"redis\0");
    h.update(asset.id.as_bytes());
    h.update(b"\0");
    h.update(if asset.has_host_node { b"1" } else { b"0" });
    h.update(b"\0");
    h.update(cfg.host.as_bytes());
    h.update(b"\0");
    h.update(&cfg.port.to_le_bytes());
    h.update(b"\0");
    h.update(cfg.username.as_bytes());
    h.update(b"\0");
    h.update(cfg.password.as_deref().unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(&eff_db.to_le_bytes());
    h.update(b"\0");
    h.update(&[u8::from(cfg.tls), u8::from(cfg.tls_skip_verify)]);
    h.update(b"\0proxy:");
    if let Ok(pb) = serde_json::to_vec(&asset.config.proxy_chain) {
        h.update(&pb);
    }
    h.finalize().to_hex().to_string()
}

pub fn default_config_view(asset: &ResolvedOpsAsset) -> crate::config::AssetOpsConfigView {
    asset.config.to_view(
        &asset.id,
        asset.target_host.as_deref(),
        asset.target_port,
        asset.has_host_node,
    )
}

pub fn ensure_ops_config_json(cfg: &AssetOpsConfig) -> OpsResult<String> {
    serde_json::to_string(cfg).map_err(|e| OpsError::Internal(e.to_string()))
}

/// Minimal RFC 1928 SOCKS5 CONNECT handshake (no-auth method 0x00, IPv4 / Domain / IPv6).
async fn socks5_handshake(stream: &mut TcpStream) -> OpsResult<(String, u16)> {
    let mut head = [0u8; 2];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
    if head[0] != 0x05 {
        return Err(OpsError::Validation("非 SOCKS5 协议握手".to_owned()));
    }
    let nmethods = usize::from(head[1]);
    let mut methods = vec![0u8; nmethods];
    stream
        .read_exact(&mut methods)
        .await
        .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
    if !methods.contains(&0x00) {
        let _ = stream.write_all(&[0x05, 0xff]).await;
        return Err(OpsError::Validation("客户端不支持 SOCKS5 无认证模式".to_owned()));
    }
    stream
        .write_all(&[0x05, 0x00])
        .await
        .map_err(|e| OpsError::DriverConnection(e.to_string()))?;

    let mut req = [0u8; 4];
    stream
        .read_exact(&mut req)
        .await
        .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
    if req[0] != 0x05 || req[1] != 0x01 {
        let _ = stream
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Err(OpsError::Validation("SOCKS5 仅支持 CONNECT (0x01) 命令".to_owned()));
    }

    let dst_host = match req[3] {
        0x01 => {
            let mut ip = [0u8; 4];
            stream
                .read_exact(&mut ip)
                .await
                .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
            std::net::Ipv4Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
            let mut domain = vec![0u8; usize::from(len[0])];
            stream
                .read_exact(&mut domain)
                .await
                .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
            String::from_utf8_lossy(&domain).into_owned()
        }
        0x04 => {
            let mut ip = [0u8; 16];
            stream
                .read_exact(&mut ip)
                .await
                .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
            std::net::Ipv6Addr::from(ip).to_string()
        }
        _ => {
            let _ = stream
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return Err(OpsError::Validation("不支持的 SOCKS5 地址类型".to_owned()));
        }
    };

    let mut port_bytes = [0u8; 2];
    stream
        .read_exact(&mut port_bytes)
        .await
        .map_err(|e| OpsError::DriverConnection(e.to_string()))?;
    let dst_port = u16::from_be_bytes(port_bytes);

    Ok((dst_host, dst_port))
}

fn authority_has_explicit_port(authority: &str) -> bool {
    let host_port = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    if host_port.starts_with('[') {
        host_port.contains("]:")
    } else {
        host_port.contains(':')
    }
}

pub fn derive_es_endpoint_from_host_port(host: &str, target_port: Option<u16>) -> String {
    let raw = host.trim();
    if raw.is_empty() {
        return String::new();
    }
    let port_opt = target_port.filter(|&p| p > 0);
    if let Some((scheme, rest)) = raw
        .strip_prefix("https://")
        .map(|r| ("https", r))
        .or_else(|| raw.strip_prefix("http://").map(|r| ("http", r)))
    {
        let (authority, suffix) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if authority.is_empty() || authority_has_explicit_port(authority) {
            return raw.to_owned();
        }
        let default_port = if scheme == "https" { 443 } else { 80 };
        return match port_opt {
            Some(p) if p != default_port => format!("{scheme}://{authority}:{p}{suffix}"),
            _ => format!("{scheme}://{authority}{suffix}"),
        };
    }

    let (authority, suffix) = match raw.find('/') {
        Some(idx) => (&raw[..idx], &raw[idx..]),
        None => (raw, ""),
    };
    let port = port_opt.unwrap_or(9200);
    let scheme = if port == 443 { "https" } else { "http" };
    if authority_has_explicit_port(authority) {
        format!("{scheme}://{raw}")
    } else if port == 443 {
        format!("https://{authority}{suffix}")
    } else {
        format!("http://{authority}:{port}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::derive_es_endpoint_from_host_port;

    #[test]
    fn derive_es_endpoint_preserves_and_appends_ports() {
        assert_eq!(
            derive_es_endpoint_from_host_port(
                "http://search-cluster.es.example.com",
                Some(9200),
            ),
            "http://search-cluster.es.example.com:9200"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("http://es.example.com:9201", Some(9200)),
            "http://es.example.com:9201"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("https://es.example.com", Some(443)),
            "https://es.example.com"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("https://es.example.com", None),
            "https://es.example.com"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("https://es.example.com/prefix", Some(9200)),
            "https://es.example.com:9200/prefix"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("10.0.0.5", Some(9200)),
            "http://10.0.0.5:9200"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("10.0.0.5", Some(443)),
            "https://10.0.0.5"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("http://[::1]", Some(9200)),
            "http://[::1]:9200"
        );
        assert_eq!(
            derive_es_endpoint_from_host_port("http://[::1]:9201", Some(9200)),
            "http://[::1]:9201"
        );
    }
}
