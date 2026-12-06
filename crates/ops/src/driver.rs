//! Descriptor-driven Ops Driver Registry and unified `SqlDbDriver` abstraction.
//!
//! All SQL database drivers (`mysql`, `postgres`, `sqlite`) implement `SqlDbDriver` and register
//! a self-describing `DriverDescriptor` exposed at `GET /api/v1/ops/drivers` so both CLI and Web
//! workbenches adapt to driver capabilities without hardcoded `if driver === 'mysql'` checks.

use astmora_control_proto::AssetKind;
use serde::Serialize;

use crate::{
    backend::{OpsBackend, OpsFuture, ResolvedOpsAsset},
    error::{OpsError, OpsResult},
    mysql::{
        self, MysqlQueryResult, MysqlRowCommitInput, MysqlSchemaOverview, MysqlTableDdl,
    },
    postgres,
    registry::OpsDriverRegistry,
    sqlite,
};

/// Neutral aliases for shared SQL DTOs (preserving existing MySQL JSON wire format).
pub type SqlSchemaOverview = MysqlSchemaOverview;
pub type SqlTableDdl = MysqlTableDdl;
pub type SqlQueryResult = MysqlQueryResult;
pub type SqlRowCommitInput = MysqlRowCommitInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverCategory {
    Shell,
    Sql,
    Kv,
    Container,
    Storage,
    Search,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverCapabilities {
    pub supports_sql: bool,
    pub supports_multi_database: bool,
    pub supports_schema_inspect: bool,
    pub supports_ddl_inspect: bool,
    pub supports_row_commit: bool,
    pub supports_remote_refresh: bool,
    pub supports_ssh_delegation: bool,
    pub supports_pty: bool,
    pub supports_sftp: bool,
    pub supports_tunnel: bool,
    pub supports_credential_ref: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverFieldDescriptor {
    pub name: &'static str,
    pub label: &'static str,
    /// `"text"` | `"number"` | `"password"` | `"boolean"` | `"asset_ref"` | `"credential_ref"`
    pub field_type: &'static str,
    pub required: bool,
    pub placeholder: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub category: DriverCategory,
    pub description: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_dialect: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_identifier: Option<&'static str>,
    pub capabilities: DriverCapabilities,
    pub fields: Vec<DriverFieldDescriptor>,
    pub help_examples: Vec<&'static str>,
}

pub fn list_driver_descriptors() -> Vec<DriverDescriptor> {
    vec![
        DriverDescriptor {
            id: "ssh",
            label: "SSH / SFTP Host",
            category: DriverCategory::Shell,
            description: "远端 Linux/Unix 主机命令执行、交互式 PTY、SFTP 文件管理与端口隧道",
            default_port: Some(22),
            sql_dialect: None,
            quote_identifier: None,
            capabilities: DriverCapabilities {
                supports_pty: true,
                supports_sftp: true,
                supports_tunnel: true,
                supports_credential_ref: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "host",
                    label: "主机地址",
                    field_type: "text",
                    required: true,
                    placeholder: "10.0.0.10 或留空自动经节点隧道",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "port",
                    label: "SSH 端口",
                    field_type: "number",
                    required: false,
                    placeholder: "22",
                    default_value: Some("22"),
                },
                DriverFieldDescriptor {
                    name: "username",
                    label: "用户名",
                    field_type: "text",
                    required: false,
                    placeholder: "root",
                    default_value: Some("root"),
                },
                DriverFieldDescriptor {
                    name: "credentialId",
                    label: "复用凭据",
                    field_type: "credential_ref",
                    required: false,
                    placeholder: "可选已保存凭据",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "jumpHostAssetId",
                    label: "跳板机资产",
                    field_type: "asset_ref",
                    required: false,
                    placeholder: "可选 SSH 跳板机",
                    default_value: None,
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type ssh -- \"uptime && df -h\"",
                "linkctl ssh <asset>",
                "linkctl cp <asset>:/var/log/app.log ./app.log",
            ],
        },
        DriverDescriptor {
            id: "mysql",
            label: "MySQL / MariaDB",
            category: DriverCategory::Sql,
            description: "MySQL 协议数据库查询、表结构/DDL 检查、行内编辑与跨库结构对比",
            default_port: Some(3306),
            sql_dialect: Some("mysql"),
            quote_identifier: Some("`"),
            capabilities: DriverCapabilities {
                supports_sql: true,
                supports_multi_database: true,
                supports_schema_inspect: true,
                supports_ddl_inspect: true,
                supports_row_commit: true,
                supports_tunnel: true,
                supports_credential_ref: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "host",
                    label: "主机地址",
                    field_type: "text",
                    required: true,
                    placeholder: "127.0.0.1",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "port",
                    label: "端口",
                    field_type: "number",
                    required: false,
                    placeholder: "3306",
                    default_value: Some("3306"),
                },
                DriverFieldDescriptor {
                    name: "username",
                    label: "用户名",
                    field_type: "text",
                    required: false,
                    placeholder: "root",
                    default_value: Some("root"),
                },
                DriverFieldDescriptor {
                    name: "password",
                    label: "密码",
                    field_type: "password",
                    required: false,
                    placeholder: "留空保持现有密码",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "credentialId",
                    label: "复用凭据",
                    field_type: "credential_ref",
                    required: false,
                    placeholder: "可选已保存凭据",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "database",
                    label: "默认数据库",
                    field_type: "text",
                    required: false,
                    placeholder: "app",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "tls",
                    label: "启用 TLS",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type mysql -- \"SHOW DATABASES\"",
                "linkctl exec <asset> --type mysql --db app -- \"SELECT COUNT(*) FROM orders\"",
            ],
        },
        DriverDescriptor {
            id: "postgres",
            label: "PostgreSQL",
            category: DriverCategory::Sql,
            description: "PostgreSQL 数据库查询、多库切换、Schema/DDL 检查与事务行编辑",
            default_port: Some(5432),
            sql_dialect: Some("postgres"),
            quote_identifier: Some("\""),
            capabilities: DriverCapabilities {
                supports_sql: true,
                supports_multi_database: true,
                supports_schema_inspect: true,
                supports_ddl_inspect: true,
                supports_row_commit: true,
                supports_tunnel: true,
                supports_credential_ref: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "host",
                    label: "主机地址",
                    field_type: "text",
                    required: true,
                    placeholder: "127.0.0.1",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "port",
                    label: "端口",
                    field_type: "number",
                    required: false,
                    placeholder: "5432",
                    default_value: Some("5432"),
                },
                DriverFieldDescriptor {
                    name: "username",
                    label: "用户名",
                    field_type: "text",
                    required: false,
                    placeholder: "postgres",
                    default_value: Some("postgres"),
                },
                DriverFieldDescriptor {
                    name: "password",
                    label: "密码",
                    field_type: "password",
                    required: false,
                    placeholder: "留空保持现有密码",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "credentialId",
                    label: "复用凭据",
                    field_type: "credential_ref",
                    required: false,
                    placeholder: "可选已保存凭据",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "database",
                    label: "默认数据库",
                    field_type: "text",
                    required: false,
                    placeholder: "postgres",
                    default_value: Some("postgres"),
                },
                DriverFieldDescriptor {
                    name: "tls",
                    label: "启用 TLS",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type postgres -- \"SELECT datname FROM pg_database\"",
                "linkctl exec <asset> --type postgres --db app -- \"SELECT * FROM users LIMIT 20\"",
            ],
        },
        DriverDescriptor {
            id: "sqlite",
            label: "SQLite (Local / SSH Remote)",
            category: DriverCategory::Sql,
            description: "本地或 SSH 远端 SQLite 文件查询与编辑（远端文件自动经 SFTP 拉取缓存，写操作自动回传）",
            default_port: None,
            sql_dialect: Some("sqlite"),
            quote_identifier: Some("\""),
            capabilities: DriverCapabilities {
                supports_sql: true,
                supports_multi_database: false,
                supports_schema_inspect: true,
                supports_ddl_inspect: true,
                supports_row_commit: true,
                supports_remote_refresh: true,
                supports_ssh_delegation: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "path",
                    label: "SQLite 文件路径",
                    field_type: "text",
                    required: true,
                    placeholder: "/var/lib/app/data.db",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "sshAssetId",
                    label: "远端 SSH 主机（可选）",
                    field_type: "asset_ref",
                    required: false,
                    placeholder: "留空为服务端本机文件；填写 SSH 资产 ID 则经 SFTP 透明同步",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "readOnly",
                    label: "只读模式",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type sqlite -- \"SELECT name FROM sqlite_master WHERE type='table'\"",
                "linkctl exec <asset> --type sqlite -- \"SELECT * FROM settings LIMIT 20\"",
            ],
        },
        DriverDescriptor {
            id: "redis",
            label: "Redis",
            category: DriverCategory::Kv,
            description: "Redis 键值扫描、多类型详情查看/编辑、TTL 管理与安全 CLI（长连接复用）",
            default_port: Some(6379),
            sql_dialect: None,
            quote_identifier: None,
            capabilities: DriverCapabilities {
                supports_tunnel: true,
                supports_credential_ref: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "host",
                    label: "主机地址",
                    field_type: "text",
                    required: true,
                    placeholder: "127.0.0.1",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "port",
                    label: "端口",
                    field_type: "number",
                    required: false,
                    placeholder: "6379",
                    default_value: Some("6379"),
                },
                DriverFieldDescriptor {
                    name: "username",
                    label: "ACL 用户名（可选）",
                    field_type: "text",
                    required: false,
                    placeholder: "default",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "password",
                    label: "密码",
                    field_type: "password",
                    required: false,
                    placeholder: "留空保持现有密码",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "credentialId",
                    label: "复用凭据",
                    field_type: "credential_ref",
                    required: false,
                    placeholder: "可选已保存凭据",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "database",
                    label: "默认 DB",
                    field_type: "number",
                    required: false,
                    placeholder: "0",
                    default_value: Some("0"),
                },
                DriverFieldDescriptor {
                    name: "tls",
                    label: "启用 TLS",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
                DriverFieldDescriptor {
                    name: "tlsSkipVerify",
                    label: "允许自签名 TLS 证书",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
                DriverFieldDescriptor {
                    name: "keySeparator",
                    label: "Key 分隔符",
                    field_type: "text",
                    required: false,
                    placeholder: ":",
                    default_value: Some(":"),
                },
                DriverFieldDescriptor {
                    name: "readOnly",
                    label: "只读保护模式",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
                DriverFieldDescriptor {
                    name: "markColor",
                    label: "环境标记色",
                    field_type: "text",
                    required: false,
                    placeholder: "#ef4444",
                    default_value: None,
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type redis -- \"INFO server\"",
                "linkctl exec <asset> --type redis -- \"SCAN 0 MATCH session:* COUNT 50\"",
            ],
        },
        DriverDescriptor {
            id: "docker",
            label: "Docker Engine",
            category: DriverCategory::Container,
            description: "Docker 容器列表、日志、监控统计、启停重启与镜像管理（支持 Unix Socket / TCP / PeerLink / SSH 代理）",
            default_port: Some(2375),
            sql_dialect: None,
            quote_identifier: None,
            capabilities: DriverCapabilities {
                supports_ssh_delegation: true,
                supports_tunnel: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "endpoint",
                    label: "Docker Endpoint",
                    field_type: "text",
                    required: false,
                    placeholder: "unix:///var/run/docker.sock 或 tcp://127.0.0.1:2375",
                    default_value: Some("unix:///var/run/docker.sock"),
                },
                DriverFieldDescriptor {
                    name: "sshAssetId",
                    label: "SSH 代理主机（可选）",
                    field_type: "asset_ref",
                    required: false,
                    placeholder: "填写 SSH 资产 ID 则经 SSH 执行 docker 命令",
                    default_value: None,
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type docker -- \"ps -a\"",
                "linkctl exec <asset> --type docker -- \"logs --tail 100 api\"",
            ],
        },
        DriverDescriptor {
            id: "s3",
            label: "S3 Object Storage",
            category: DriverCategory::Storage,
            description: "兼容 AWS S3 / MinIO / Cloudflare R2 / 阿里云 OSS / 腾讯云 COS / 火山 TOS 的对象存储浏览、上传下载、预览与预签名分享",
            default_port: Some(443),
            sql_dialect: None,
            quote_identifier: None,
            capabilities: DriverCapabilities {
                supports_tunnel: true,
                supports_credential_ref: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "endpoint",
                    label: "Endpoint URL",
                    field_type: "text",
                    required: true,
                    placeholder: "https://s3.us-east-1.amazonaws.com 或 http://127.0.0.1:9000",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "region",
                    label: "Region",
                    field_type: "text",
                    required: false,
                    placeholder: "us-east-1",
                    default_value: Some("us-east-1"),
                },
                DriverFieldDescriptor {
                    name: "bucket",
                    label: "默认 Bucket（可选）",
                    field_type: "text",
                    required: false,
                    placeholder: "my-bucket",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "accessKeyId",
                    label: "Access Key ID",
                    field_type: "text",
                    required: false,
                    placeholder: "AKIA... 或绑定凭据",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "secretAccessKey",
                    label: "Secret Access Key",
                    field_type: "password",
                    required: false,
                    placeholder: "留空保持现有密钥",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "credentialId",
                    label: "复用凭据",
                    field_type: "credential_ref",
                    required: false,
                    placeholder: "可选已保存凭据（用户名=AccessKey，密码=SecretKey）",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "pathStyle",
                    label: "Path-Style URL（MinIO / 自建兼容）",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("true"),
                },
                DriverFieldDescriptor {
                    name: "tlsSkipVerify",
                    label: "跳过 TLS 证书校验（自签名测试）",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type s3 -- \"buckets\"",
                "linkctl exec <asset> --type s3 -- \"ls my-bucket/logs/\"",
                "linkctl exec <asset> --type s3 -- \"cat my-bucket/config.json\"",
                "linkctl exec <asset> --type s3 -- \"presign my-bucket/report.pdf 900\"",
            ],
        },
        DriverDescriptor {
            id: "elasticsearch",
            label: "Elasticsearch / OpenSearch",
            category: DriverCategory::Search,
            description: "Elasticsearch / OpenSearch 集群健康监控、索引分组管理、表格化文档浏览、Bool 查询构建、DevTool REST 控制台与分词诊断",
            default_port: Some(9200),
            sql_dialect: None,
            quote_identifier: None,
            capabilities: DriverCapabilities {
                supports_tunnel: true,
                supports_credential_ref: true,
                ..Default::default()
            },
            fields: vec![
                DriverFieldDescriptor {
                    name: "endpoint",
                    label: "Endpoint URL",
                    field_type: "text",
                    required: true,
                    placeholder: "https://127.0.0.1:9200 或 http://10.0.0.8:9200",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "authType",
                    label: "认证方式",
                    field_type: "text",
                    required: false,
                    placeholder: "none / basic / api_key / bearer",
                    default_value: Some("none"),
                },
                DriverFieldDescriptor {
                    name: "username",
                    label: "用户名（Basic）",
                    field_type: "text",
                    required: false,
                    placeholder: "elastic",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "password",
                    label: "密码（Basic）",
                    field_type: "password",
                    required: false,
                    placeholder: "留空保持现有密码",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "apiKey",
                    label: "API Key（id:secret 或 Base64）",
                    field_type: "password",
                    required: false,
                    placeholder: "可选 API Key",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "bearerToken",
                    label: "Bearer Token",
                    field_type: "password",
                    required: false,
                    placeholder: "可选 Bearer Token",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "credentialId",
                    label: "复用凭据",
                    field_type: "credential_ref",
                    required: false,
                    placeholder: "可选已保存凭据（用于 Basic 认证）",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "defaultIndex",
                    label: "默认索引 / 模式",
                    field_type: "text",
                    required: false,
                    placeholder: "logs-*",
                    default_value: None,
                },
                DriverFieldDescriptor {
                    name: "tlsSkipVerify",
                    label: "跳过 TLS 证书校验（ES 8.x 自签名）",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
                DriverFieldDescriptor {
                    name: "readOnly",
                    label: "只读保护模式",
                    field_type: "boolean",
                    required: false,
                    placeholder: "",
                    default_value: Some("false"),
                },
                DriverFieldDescriptor {
                    name: "markColor",
                    label: "环境标记色",
                    field_type: "text",
                    required: false,
                    placeholder: "#10b981",
                    default_value: None,
                },
            ],
            help_examples: vec![
                "linkctl exec <asset> --type es -- \"health\"",
                "linkctl exec <asset> --type es -- \"indices logs-*\"",
                "linkctl exec <asset> --type es -- \"POST /logs-*/_search {\\\"size\\\":10}\"",
                "linkctl exec <asset> --type es -- \"sql SELECT * FROM logs LIMIT 10\"",
            ],
        },
    ]
}

// ── Unified SQL DbDriver Trait ─────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbDriverId {
    Mysql,
    Postgres,
    Sqlite,
}

impl DbDriverId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mysql => "mysql",
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mysql" | "mariadb" => Some(Self::Mysql),
            "postgres" | "postgresql" | "pg" => Some(Self::Postgres),
            "sqlite" | "sqlite3" => Some(Self::Sqlite),
            _ => None,
        }
    }

    pub fn resolve_for_asset(
        asset: &ResolvedOpsAsset,
        override_driver: Option<&str>,
    ) -> OpsResult<Self> {
        if let Some(raw) = override_driver.map(str::trim).filter(|s| !s.is_empty()) {
            return Self::parse(raw).ok_or_else(|| {
                OpsError::Validation(format!(
                    "不支持的 SQL 数据库驱动 `{raw}`（支持 mysql / postgres / sqlite）"
                ))
            });
        }
        match asset.kind {
            AssetKind::Mysql => Ok(Self::Mysql),
            AssetKind::Postgres => Ok(Self::Postgres),
            AssetKind::Sqlite => Ok(Self::Sqlite),
            _ => {
                if asset.config.mysql.is_some() {
                    Ok(Self::Mysql)
                } else if asset.config.postgres.is_some() {
                    Ok(Self::Postgres)
                } else if asset.config.sqlite.is_some() {
                    Ok(Self::Sqlite)
                } else {
                    Err(OpsError::Validation(format!(
                        "资产 `{}`（{}）未配置 MySQL / PostgreSQL / SQLite 数据库驱动",
                        asset.name,
                        asset.kind.as_str()
                    )))
                }
            }
        }
    }
}

pub struct DbExecContext<'a, B: OpsBackend> {
    pub backend: &'a B,
    pub drivers: &'a OpsDriverRegistry,
    pub token: &'a str,
    pub asset: &'a ResolvedOpsAsset,
}

pub trait SqlDbDriver<B: OpsBackend>: Send + Sync {
    fn id(&self) -> &'static str;

    fn list_databases<'a>(&'a self, ctx: DbExecContext<'a, B>) -> OpsFuture<'a, Vec<String>>;

    fn inspect_schema<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
    ) -> OpsFuture<'a, SqlSchemaOverview>;

    fn inspect_ddl<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
        table: &'a str,
    ) -> OpsFuture<'a, SqlTableDdl>;

    fn execute_sql<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
        sql: &'a str,
        max_rows: usize,
    ) -> OpsFuture<'a, SqlQueryResult>;

    fn commit_rows<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        input: &'a SqlRowCommitInput,
    ) -> OpsFuture<'a, u64>;
}

pub fn get_sql_driver<B: OpsBackend>(id: DbDriverId) -> Box<dyn SqlDbDriver<B>> {
    match id {
        DbDriverId::Mysql => Box::new(MysqlDbDriver),
        DbDriverId::Postgres => Box::new(PostgresDbDriver),
        DbDriverId::Sqlite => Box::new(SqliteDbDriver),
    }
}

struct MysqlDbDriver;

impl<B: OpsBackend> SqlDbDriver<B> for MysqlDbDriver {
    fn id(&self) -> &'static str {
        "mysql"
    }

    fn list_databases<'a>(&'a self, ctx: DbExecContext<'a, B>) -> OpsFuture<'a, Vec<String>> {
        Box::pin(async move {
            let pool = ctx
                .drivers
                .mysql_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            match mysql::list_databases(&pool).await {
                Ok(dbs) => Ok(dbs),
                Err(err) => {
                    ctx.drivers.invalidate_mysql_pool(&ctx.asset.id).await;
                    Err(err)
                }
            }
        })
    }

    fn inspect_schema<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
    ) -> OpsFuture<'a, SqlSchemaOverview> {
        Box::pin(async move {
            let db = database
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| OpsError::Validation("MySQL 查询表结构必须指定 database".to_owned()))?;
            let pool = ctx
                .drivers
                .mysql_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            mysql::inspect_schema(&pool, db).await
        })
    }

    fn inspect_ddl<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
        table: &'a str,
    ) -> OpsFuture<'a, SqlTableDdl> {
        Box::pin(async move {
            let db = database
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| OpsError::Validation("MySQL 查询 DDL 必须指定 database".to_owned()))?;
            let pool = ctx
                .drivers
                .mysql_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            mysql::inspect_table_ddl(&pool, db, table).await
        })
    }

    fn execute_sql<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
        sql: &'a str,
        max_rows: usize,
    ) -> OpsFuture<'a, SqlQueryResult> {
        Box::pin(async move {
            let pool = ctx
                .drivers
                .mysql_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            mysql::execute_sql(&pool, database, sql, max_rows).await
        })
    }

    fn commit_rows<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        input: &'a SqlRowCommitInput,
    ) -> OpsFuture<'a, u64> {
        Box::pin(async move {
            let pool = ctx
                .drivers
                .mysql_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            mysql::commit_row_edits(&pool, input).await
        })
    }
}

struct PostgresDbDriver;

impl<B: OpsBackend> SqlDbDriver<B> for PostgresDbDriver {
    fn id(&self) -> &'static str {
        "postgres"
    }

    fn list_databases<'a>(&'a self, ctx: DbExecContext<'a, B>) -> OpsFuture<'a, Vec<String>> {
        Box::pin(async move {
            let (pool, _) = ctx
                .drivers
                .postgres_pool(ctx.backend, ctx.token, ctx.asset, None)
                .await?;
            match postgres::list_databases(&pool).await {
                Ok(dbs) => Ok(dbs),
                Err(err) => {
                    ctx.drivers.invalidate_postgres_pools(&ctx.asset.id).await;
                    Err(err)
                }
            }
        })
    }

    fn inspect_schema<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
    ) -> OpsFuture<'a, SqlSchemaOverview> {
        Box::pin(async move {
            let (pool, eff_db) = ctx
                .drivers
                .postgres_pool(ctx.backend, ctx.token, ctx.asset, database)
                .await?;
            postgres::inspect_schema(&pool, &eff_db).await
        })
    }

    fn inspect_ddl<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
        table: &'a str,
    ) -> OpsFuture<'a, SqlTableDdl> {
        Box::pin(async move {
            let (pool, eff_db) = ctx
                .drivers
                .postgres_pool(ctx.backend, ctx.token, ctx.asset, database)
                .await?;
            postgres::inspect_ddl(&pool, &eff_db, table).await
        })
    }

    fn execute_sql<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        database: Option<&'a str>,
        sql: &'a str,
        max_rows: usize,
    ) -> OpsFuture<'a, SqlQueryResult> {
        Box::pin(async move {
            let (pool, eff_db) = ctx
                .drivers
                .postgres_pool(ctx.backend, ctx.token, ctx.asset, database)
                .await?;
            postgres::execute_sql(&pool, Some(&eff_db), sql, max_rows).await
        })
    }

    fn commit_rows<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        input: &'a SqlRowCommitInput,
    ) -> OpsFuture<'a, u64> {
        Box::pin(async move {
            let db_opt = if input.database.trim().is_empty() {
                None
            } else {
                Some(input.database.as_str())
            };
            let (pool, _) = ctx
                .drivers
                .postgres_pool(ctx.backend, ctx.token, ctx.asset, db_opt)
                .await?;
            postgres::commit_rows(&pool, input).await
        })
    }
}

struct SqliteDbDriver;

impl<B: OpsBackend> SqlDbDriver<B> for SqliteDbDriver {
    fn id(&self) -> &'static str {
        "sqlite"
    }

    fn list_databases<'a>(&'a self, ctx: DbExecContext<'a, B>) -> OpsFuture<'a, Vec<String>> {
        Box::pin(async move {
            let handle = ctx
                .drivers
                .sqlite_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            Ok(vec![handle.display_name])
        })
    }

    fn inspect_schema<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        _database: Option<&'a str>,
    ) -> OpsFuture<'a, SqlSchemaOverview> {
        Box::pin(async move {
            let handle = ctx
                .drivers
                .sqlite_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            sqlite::inspect_schema(&handle.pool, &handle.display_name).await
        })
    }

    fn inspect_ddl<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        _database: Option<&'a str>,
        table: &'a str,
    ) -> OpsFuture<'a, SqlTableDdl> {
        Box::pin(async move {
            let handle = ctx
                .drivers
                .sqlite_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            sqlite::inspect_ddl(&handle.pool, &handle.display_name, table).await
        })
    }

    fn execute_sql<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        _database: Option<&'a str>,
        sql: &'a str,
        max_rows: usize,
    ) -> OpsFuture<'a, SqlQueryResult> {
        Box::pin(async move {
            let handle = ctx
                .drivers
                .sqlite_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            let res = sqlite::execute_sql(&handle.pool, &handle.display_name, sql, max_rows).await?;
            if handle.remote_ssh_asset_id.is_some()
                && (res.rows_affected > 0 || sqlite::sql_may_mutate(sql))
            {
                ctx.drivers
                    .sync_remote_sqlite_push(ctx.backend, ctx.token, &handle)
                    .await?;
            }
            Ok(res)
        })
    }

    fn commit_rows<'a>(
        &'a self,
        ctx: DbExecContext<'a, B>,
        input: &'a SqlRowCommitInput,
    ) -> OpsFuture<'a, u64> {
        Box::pin(async move {
            let handle = ctx
                .drivers
                .sqlite_pool(ctx.backend, ctx.token, ctx.asset)
                .await?;
            let affected = sqlite::commit_rows(&handle.pool, input).await?;
            if handle.remote_ssh_asset_id.is_some() && affected > 0 {
                ctx.drivers
                    .sync_remote_sqlite_push(ctx.backend, ctx.token, &handle)
                    .await?;
            }
            Ok(affected)
        })
    }
}
