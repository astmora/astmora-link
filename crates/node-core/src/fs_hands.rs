//! Native cross-platform Workspace Hands actions (`fs.*` and `sys.shell`) for MoraLink nodes.
//!
//! Enables any desktop/server `astmora-node` (Windows / Linux / macOS) to serve structured file
//! management and AI Agent workspace tools (`read`, `glob`, `grep`, `write`, `edit`, `bash`)
//! directly over encrypted `PeerLink` / Control Plane RPC — with zero SSHD requirement, strict
//! workspace jail enforcement, optimistic revision concurrency, and sensitive-path protection.

use crate::actions::{ActionExecutor, ActionRegistry, BoxActionFuture};
use astmora_control_proto::{ActionInvokeRequest, ActionSpec, Platform};
use astmora_identity::Capability;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const DEFAULT_PREVIEW_BYTES: usize = 512 * 1024;
const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;
const MAX_BLOB_BYTES: usize = 16 * 1024 * 1024;
const MAX_LIST_LIMIT: usize = 2_000;
const MAX_GLOB_LIMIT: usize = 2_000;
const MAX_GREP_MATCHES: usize = 200;
const MAX_GREP_FILES: usize = 5_000;
const MAX_GREP_FILE_BYTES: u64 = 1024 * 1024;
const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 30;
const MAX_SHELL_TIMEOUT_SECS: u64 = 120;
const DEFAULT_SHELL_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_SHELL_OUTPUT_BYTES: usize = 256 * 1024;

/// Configuration governing which directory tree a node exposes to remote file/shell actions.
#[derive(Debug, Clone)]
pub struct FsHandsConfig {
    pub workspace_root: PathBuf,
    pub read_only: bool,
}

impl FsHandsConfig {
    /// Resolves the active workspace root from environment variables (`MORALINK_WORKSPACE_ROOT` /
    /// `ASTMORA_WORKSPACE_ROOT`), defaulting to the user's home directory or current working dir.
    pub fn from_env() -> Self {
        let explicit = std::env::var("MORALINK_WORKSPACE_ROOT")
            .or_else(|_| std::env::var("ASTMORA_WORKSPACE_ROOT"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let fallback_home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let root = explicit
            .filter(|p| p.is_dir())
            .or_else(|| fallback_home.filter(|p| p.is_dir()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let canonical = fs::canonicalize(&root).unwrap_or(root);
        let read_only = std::env::var("MORALINK_FS_READ_ONLY")
            .or_else(|_| std::env::var("ASTMORA_FS_READ_ONLY"))
            .ok()
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        Self {
            workspace_root: canonical,
            read_only,
        }
    }

    pub fn new(workspace_root: PathBuf, read_only: bool) -> Self {
        let canonical = fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
        Self {
            workspace_root: canonical,
            read_only,
        }
    }
}

/// Installs native `fs.*` and `sys.shell` actions on desktop/server platforms.
pub fn install(reg: &ActionRegistry) {
    install_for(reg, crate::remote::host_platform(), FsHandsConfig::from_env());
}

/// Installs native `fs.*` and `sys.shell` actions with an explicit `FsHandsConfig` (useful for tests).
pub fn install_with_config(reg: &ActionRegistry, cfg: FsHandsConfig) {
    install_for(reg, Platform::Linux, cfg);
}

pub fn install_for(reg: &ActionRegistry, platform: Platform, cfg: FsHandsConfig) {
    if !matches!(platform, Platform::Windows | Platform::Linux | Platform::Macos) {
        return;
    }
    let cfg = Arc::new(cfg);
    reg.register(Arc::new(FsListAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsReadAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsReadBytesAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsWriteAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsEditAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsGlobAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsGrepAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsMkdirAction { cfg: cfg.clone() }));
    reg.register(Arc::new(FsDeleteAction { cfg: cfg.clone() }));
    reg.register(Arc::new(SysShellAction { cfg }));
}

fn spec(
    name: &str,
    description: &str,
    required_cap: Capability,
    dangerous: bool,
    params_schema: Value,
) -> ActionSpec {
    ActionSpec {
        name: name.into(),
        description: description.into(),
        params_schema,
        dangerous,
        required_cap,
    }
}

struct FsListAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsReadAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsReadBytesAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsWriteAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsEditAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsGlobAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsGrepAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsMkdirAction {
    cfg: Arc<FsHandsConfig>,
}
struct FsDeleteAction {
    cfg: Arc<FsHandsConfig>,
}
struct SysShellAction {
    cfg: Arc<FsHandsConfig>,
}

impl ActionExecutor for FsListAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.list",
            "List directory entries inside the node workspace root",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "default": "" },
                    "q": { "type": "string", "default": "" },
                    "limit": { "type": "integer", "default": 500 },
                    "offset": { "type": "integer", "default": 0 },
                    "include_hidden": { "type": "boolean", "default": false }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_list(&cfg, &params))
                .await
                .map_err(|e| format!("fs.list worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsReadAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.read",
            "Read a UTF-8 text file (with optional line pagination and revision metadata)",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "offset_line": { "type": "integer", "minimum": 1 },
                    "limit_lines": { "type": "integer", "minimum": 1 },
                    "max_bytes": { "type": "integer", "default": 524288 }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_read(&cfg, &params))
                .await
                .map_err(|e| format!("fs.read worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsReadBytesAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.read_bytes",
            "Read raw bytes (base64 encoded) of a file inside the node workspace",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "max_bytes": { "type": "integer", "default": 8388608 }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_read_bytes(&cfg, &params))
                .await
                .map_err(|e| format!("fs.read_bytes worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsWriteAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.write",
            "Atomically write UTF-8 text or base64 bytes to a file inside the node workspace",
            Capability::Exec,
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "content_base64": { "type": "string" },
                    "expected_revision": { "type": "string" }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_write(&cfg, &params))
                .await
                .map_err(|e| format!("fs.write worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsEditAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.edit",
            "Apply an exact string replacement edit to a UTF-8 file inside the node workspace",
            Capability::Exec,
            true,
            json!({
                "type": "object",
                "required": ["path", "old_string", "new_string"],
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean", "default": false },
                    "expected_revision": { "type": "string" }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_edit(&cfg, &params))
                .await
                .map_err(|e| format!("fs.edit worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsGlobAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.glob",
            "Find files matching a wildcard glob pattern inside the node workspace",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "default": "" },
                    "pattern": { "type": "string", "default": "**/*" },
                    "limit": { "type": "integer", "default": 500 }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_glob(&cfg, &params))
                .await
                .map_err(|e| format!("fs.glob worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsGrepAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.grep",
            "Search text files inside the node workspace by substring or `|` alternation pattern",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string", "default": "" },
                    "glob": { "type": "string" },
                    "case_insensitive": { "type": "boolean", "default": false },
                    "max_matches": { "type": "integer", "default": 80 }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_grep(&cfg, &params))
                .await
                .map_err(|e| format!("fs.grep worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsMkdirAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.mkdir",
            "Create a directory inside the node workspace",
            Capability::Exec,
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": { "path": { "type": "string" } }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_mkdir(&cfg, &params))
                .await
                .map_err(|e| format!("fs.mkdir worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for FsDeleteAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "fs.delete",
            "Move a workspace file or directory into `.trash/` (safe delete with optional revision check)",
            Capability::Exec,
            true,
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "expected_revision": { "type": "string" }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || exec_fs_delete(&cfg, &params))
                .await
                .map_err(|e| format!("fs.delete worker failed: {e}"))?
        })
    }
}

impl ActionExecutor for SysShellAction {
    fn spec(&self) -> ActionSpec {
        spec(
            "sys.shell",
            "Execute a shell command inside a workspace directory with timeout and bounded output",
            Capability::Exec,
            true,
            json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string", "default": "" },
                    "timeout_secs": { "type": "integer", "default": 30 },
                    "max_output_bytes": { "type": "integer", "default": 65536 },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let cfg = self.cfg.clone();
        let params = req.params.clone();
        Box::pin(async move { exec_sys_shell(&cfg, &params).await })
    }
}

// ---------------------------------------------------------------------------
// Path jailing, sensitive-path protection, and revision helpers
// ---------------------------------------------------------------------------

fn canonical_root(cfg: &FsHandsConfig) -> PathBuf {
    fs::canonicalize(&cfg.workspace_root).unwrap_or_else(|_| cfg.workspace_root.clone())
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn rel_display(root: &Path, full: &Path) -> String {
    match full.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => full.to_string_lossy().replace('\\', "/"),
    }
}

fn is_sensitive_path(rel_slash: &str, full: &Path) -> bool {
    let lower = rel_slash.to_ascii_lowercase();
    let full_lower = full.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    for candidate in [lower.as_str(), full_lower.as_str()] {
        if candidate.contains("/.ssh/")
            || candidate.ends_with("/.ssh")
            || candidate.starts_with(".ssh/")
            || candidate == ".ssh"
            || candidate.contains("/.gnupg/")
            || candidate.starts_with(".gnupg/")
            || candidate.contains("/.aws/credentials")
            || candidate.contains("/.kube/config")
            || candidate.contains("/.astmora-ctl/")
            || candidate.contains("/astmora-link/node/identity")
            || candidate.contains("/astmora-link/node/profile")
            || candidate.ends_with("credentials.key")
            || candidate.ends_with("vault.key")
        {
            return true;
        }
    }
    false
}

/// Resolves a user-supplied path (empty, relative, or absolute-inside-root) strictly within `root`.
fn resolve_jailed(cfg: &FsHandsConfig, raw: &str, allow_missing: bool) -> Result<(PathBuf, String), String> {
    let root = canonical_root(cfg);
    let cleaned = raw.trim().replace('\\', "/");
    let candidate = if cleaned.is_empty() || cleaned == "." {
        root.clone()
    } else {
        let p = Path::new(&cleaned);
        if p.is_absolute() {
            normalize_lexical(p)
        } else {
            let trimmed = cleaned.trim_start_matches('/');
            let mut rel = PathBuf::new();
            for comp in Path::new(trimmed).components() {
                match comp {
                    Component::Normal(part) => rel.push(part),
                    Component::CurDir => {}
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err("path_escapes_workspace".into());
                    }
                }
            }
            root.join(rel)
        }
    };

    if !candidate.starts_with(&root) {
        return Err("path_escapes_workspace".into());
    }

    let resolved = if candidate.exists() {
        let canon = fs::canonicalize(&candidate).map_err(|e| format!("invalid path: {e}"))?;
        if !canon.starts_with(&root) {
            return Err("path_escapes_workspace".into());
        }
        canon
    } else if allow_missing {
        // Verify nearest existing ancestor does not symlink outside root.
        let mut cursor = candidate.as_path();
        let mut suffix = Vec::new();
        while !cursor.exists() {
            let Some(name) = cursor.file_name() else {
                return Err("path_escapes_workspace".into());
            };
            suffix.push(name.to_os_string());
            let Some(parent) = cursor.parent() else {
                return Err("path_escapes_workspace".into());
            };
            cursor = parent;
        }
        let canon_base = fs::canonicalize(cursor).map_err(|e| format!("invalid path: {e}"))?;
        if !canon_base.starts_with(&root) {
            return Err("path_escapes_workspace".into());
        }
        let mut rebuilt = canon_base;
        for part in suffix.into_iter().rev() {
            rebuilt.push(part);
        }
        rebuilt
    } else {
        return Err("file_not_found".into());
    };

    let rel = rel_display(&root, &resolved);
    if is_sensitive_path(&rel, &resolved) {
        return Err("sensitive_path_blocked".into());
    }
    Ok((resolved, rel))
}

fn file_revision(meta: &fs::Metadata) -> String {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{mtime_ns}:{}", meta.len())
}

fn format_rfc3339(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Civil date conversion from Unix seconds (Howard Hinnant's algorithm, zero external crate needed).
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("json") => "application/json; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some(
            "md" | "mdx" | "txt" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java"
            | "kt" | "c" | "cpp" | "h" | "hpp" | "yaml" | "yml" | "toml" | "ini" | "sh" | "ps1"
            | "css" | "scss" | "sql" | "xml" | "csv",
        ) => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn decode_utf8_prefix(slice: &[u8], truncated: bool) -> Option<String> {
    if slice.contains(&0) {
        return None;
    }
    match std::str::from_utf8(slice) {
        Ok(s) => Some(s.to_owned()),
        Err(err) => {
            if truncated && err.error_len().is_none() {
                let valid = &slice[..err.valid_up_to()];
                Some(String::from_utf8_lossy(valid).into_owned())
            } else {
                None
            }
        }
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create parent dirs failed: {e}"))?;
    }
    let tmp_name = format!(
        ".{}.moralink-tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        uuid::Uuid::now_v7().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, bytes).map_err(|e| format!("write temp file failed: {e}"))?;
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("atomic rename failed: {e}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Action implementations
// ---------------------------------------------------------------------------

fn exec_fs_list(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    let raw_path = params.get("path").and_then(Value::as_str).unwrap_or("");
    let q = params
        .get("q")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .clamp(1, MAX_LIST_LIMIT as u64) as usize;
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let include_hidden = params
        .get("include_hidden")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (dir_path, rel_dir) = resolve_jailed(cfg, raw_path, false)?;
    if !dir_path.is_dir() {
        return Err("path_is_not_directory".into());
    }

    let mut entries = Vec::new();
    let rd = fs::read_dir(&dir_path).map_err(|e| format!("read_dir failed: {e}"))?;
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        if matches!(name.as_str(), ".git" | ".trash" | "node_modules" | "target") {
            continue;
        }
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let child_rel = if rel_dir.is_empty() {
            name.clone()
        } else {
            format!("{rel_dir}/{name}")
        };
        if is_sensitive_path(&child_rel, &item.path()) {
            continue;
        }
        if !q.is_empty() && !name.to_ascii_lowercase().contains(&q) {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        let modified = meta
            .modified()
            .ok()
            .map(format_rfc3339)
            .unwrap_or_default();
        entries.push(json!({
            "name": name,
            "path": child_rel,
            "kind": if is_dir { "directory" } else { "file" },
            "size": if is_dir { 0 } else { meta.len() },
            "modified_at": modified,
            "revision": file_revision(&meta),
        }));
    }

    entries.sort_by(|a, b| {
        let ad = a.get("kind").and_then(Value::as_str) == Some("directory");
        let bd = b.get("kind").and_then(Value::as_str) == Some("directory");
        bd.cmp(&ad).then_with(|| {
            let an = a.get("name").and_then(Value::as_str).unwrap_or("");
            let bn = b.get("name").and_then(Value::as_str).unwrap_or("");
            an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase())
        })
    });

    let total = entries.len();
    let page: Vec<Value> = entries.into_iter().skip(offset).take(limit).collect();
    let next_offset = if offset + page.len() < total {
        Some(offset + page.len())
    } else {
        None
    };

    Ok(json!({
        "path": rel_dir,
        "root_path": canonical_root(cfg).display().to_string(),
        "items": page,
        "total": total,
        "next_offset": next_offset,
    }))
}

fn exec_fs_read(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_path".to_string())?;
    let max_bytes = params
        .get("max_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_PREVIEW_BYTES as u64)
        .clamp(1024, MAX_PREVIEW_BYTES as u64) as usize;
    let offset_line = params
        .get("offset_line")
        .or_else(|| params.get("offset"))
        .and_then(Value::as_u64)
        .map(|v| v.max(1) as usize);
    let limit_lines = params
        .get("limit_lines")
        .or_else(|| params.get("limit"))
        .and_then(Value::as_u64)
        .map(|v| v.clamp(1, 5000) as usize);

    let (file_path, rel_path) = resolve_jailed(cfg, raw_path, false)?;
    if !file_path.is_file() {
        return Err("path_is_not_file".into());
    }
    let file = File::open(&file_path).map_err(|e| format!("open failed: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("stat failed: {e}"))?;
    let rev = file_revision(&meta);
    let mime = guess_mime(&file_path);

    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes + 1));
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;

    let truncated = buf.len() > max_bytes || meta.len() > max_bytes as u64;
    let slice = if buf.len() > max_bytes {
        &buf[..max_bytes]
    } else {
        &buf[..]
    };

    let Some(full_text) = decode_utf8_prefix(slice, truncated) else {
        let kind = if mime.starts_with("image/") {
            "image"
        } else if mime == "application/pdf" {
            "pdf"
        } else if mime.starts_with("audio/") {
            "audio"
        } else if mime.starts_with("video/") {
            "video"
        } else {
            "binary"
        };
        return Ok(json!({
            "path": rel_path,
            "kind": kind,
            "mime": mime,
            "size": meta.len(),
            "revision": rev,
            "writable": false,
            "truncated": truncated,
        }));
    };

    if offset_line.is_some() || limit_lines.is_some() {
        let all_lines: Vec<&str> = full_text.lines().collect();
        let total_lines = all_lines.len();
        let start = offset_line.unwrap_or(1).saturating_sub(1).min(total_lines);
        let take = limit_lines.unwrap_or(total_lines.saturating_sub(start));
        let end = (start + take).min(total_lines);
        let slice_text = all_lines[start..end].join("\n");
        let sliced_truncated = truncated || end < total_lines;
        return Ok(json!({
            "path": rel_path,
            "kind": "text",
            "mime": mime,
            "content": slice_text,
            "size": meta.len(),
            "revision": rev,
            "truncated": sliced_truncated,
            "writable": !cfg.read_only && !truncated,
            "max_text_size": max_bytes,
            "total_lines": total_lines,
            "start_line": if total_lines == 0 { 0 } else { start + 1 },
            "end_line": end,
        }));
    }

    Ok(json!({
        "path": rel_path,
        "kind": "text",
        "mime": mime,
        "content": full_text,
        "size": meta.len(),
        "revision": rev,
        "truncated": truncated,
        "writable": !cfg.read_only && !truncated,
        "max_text_size": max_bytes,
    }))
}

fn exec_fs_read_bytes(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_path".to_string())?;
    let max_bytes = params
        .get("max_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(8 * 1024 * 1024)
        .clamp(1024, MAX_BLOB_BYTES as u64) as usize;

    let (file_path, rel_path) = resolve_jailed(cfg, raw_path, false)?;
    let meta = fs::metadata(&file_path).map_err(|e| format!("stat failed: {e}"))?;
    if !meta.is_file() {
        return Err("path_is_not_file".into());
    }
    if meta.len() > max_bytes as u64 {
        return Err("file_too_large".into());
    }
    let bytes = fs::read(&file_path).map_err(|e| format!("read failed: {e}"))?;
    Ok(json!({
        "path": rel_path,
        "size": bytes.len(),
        "mime": guess_mime(&file_path),
        "revision": file_revision(&meta),
        "content_base64": B64.encode(&bytes),
    }))
}

fn exec_fs_write(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    if cfg.read_only {
        return Err("write_forbidden".into());
    }
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_path".to_string())?;
    let bytes: Vec<u8> = if let Some(b64) = params.get("content_base64").and_then(Value::as_str) {
        let decoded = B64
            .decode(b64)
            .map_err(|e| format!("invalid content_base64: {e}"))?;
        if decoded.len() > MAX_BLOB_BYTES {
            return Err("file_too_large".into());
        }
        decoded
    } else if let Some(text) = params.get("content").and_then(Value::as_str) {
        if text.len() > MAX_BLOB_BYTES {
            return Err("text_too_large".into());
        }
        text.as_bytes().to_vec()
    } else {
        return Err("missing_content".into());
    };

    let (file_path, rel_path) = resolve_jailed(cfg, raw_path, true)?;
    if file_path.is_dir() {
        return Err("path_is_directory".into());
    }
    if let Some(expected) = params
        .get("expected_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(meta) = fs::metadata(&file_path)
    {
        if file_revision(&meta) != expected {
            return Err("file_revision_conflict".into());
        }
    }

    atomic_write_bytes(&file_path, &bytes)?;
    let meta = fs::metadata(&file_path).map_err(|e| format!("stat failed: {e}"))?;
    Ok(json!({
        "ok": true,
        "path": rel_path,
        "size": meta.len(),
        "revision": file_revision(&meta),
    }))
}

fn exec_fs_edit(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    if cfg.read_only {
        return Err("write_forbidden".into());
    }
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_path".to_string())?;
    let old_string = params
        .get("old_string")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_old_string".to_string())?;
    let new_string = params
        .get("new_string")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing_new_string".to_string())?;
    let replace_all = params
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (file_path, rel_path) = resolve_jailed(cfg, raw_path, false)?;
    if !file_path.is_file() {
        return Err("path_is_not_file".into());
    }
    let meta = fs::metadata(&file_path).map_err(|e| format!("stat failed: {e}"))?;
    if let Some(expected) = params
        .get("expected_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && file_revision(&meta) != expected
    {
        return Err("file_revision_conflict".into());
    }
    let text = fs::read_to_string(&file_path).map_err(|e| format!("read failed: {e}"))?;
    let count = text.matches(old_string).count();
    if count == 0 {
        return Err("old_string_not_found".into());
    }
    if count > 1 && !replace_all {
        return Err(format!("old_string_ambiguous: matched {count} times"));
    }
    let updated = if replace_all {
        text.replace(old_string, new_string)
    } else {
        text.replacen(old_string, new_string, 1)
    };
    atomic_write_bytes(&file_path, updated.as_bytes())?;
    let new_meta = fs::metadata(&file_path).map_err(|e| format!("stat failed: {e}"))?;
    Ok(json!({
        "ok": true,
        "path": rel_path,
        "replacements": if replace_all { count } else { 1 },
        "size": new_meta.len(),
        "revision": file_revision(&new_meta),
    }))
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    wildcard_match_slice(&p, &t)
}

fn wildcard_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            // Collapse consecutive `*` (treats `**` as cross-separator wildcard).
            let is_double = pi + 1 < p.len() && p[pi + 1] == '*';
            if is_double {
                while pi < p.len() && p[pi] == '*' {
                    pi += 1;
                }
                if pi < p.len() && p[pi] == '/' {
                    // `**/` matches zero or more directories.
                    if wildcard_match_slice(&p[pi + 1..], &t[ti..]) {
                        return true;
                    }
                    pi -= 1; // keep scanning with `*`
                }
                star_pi = Some(pi);
                star_ti = ti;
            } else {
                star_pi = Some(pi);
                star_ti = ti;
                pi += 1;
            }
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && (p[pi] == '*' || p[pi] == '/') {
        if p[pi] == '/' && (pi == 0 || p[pi - 1] != '*') {
            break;
        }
        pi += 1;
    }
    pi == p.len()
}

fn matches_glob(pattern: &str, rel_path: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    if pat.is_empty() || pat == "*" || pat == "**" || pat == "**/*" {
        return true;
    }
    if wildcard_match(&pat, rel_path) {
        return true;
    }
    if !pat.contains('/')
        && let Some(file_name) = rel_path.rsplit('/').next()
    {
        return wildcard_match(&pat, file_name);
    }
    false
}

fn walk_workspace_files(
    root: &Path,
    start: &Path,
    out: &mut Vec<(PathBuf, String, u64)>,
    max_files: usize,
) -> bool {
    let mut stack = vec![start.to_path_buf()];
    let mut truncated = false;
    while let Some(cur) = stack.pop() {
        if cur.is_file() {
            let rel = rel_display(root, &cur);
            if !is_sensitive_path(&rel, &cur) {
                let sz = fs::metadata(&cur).map(|m| m.len()).unwrap_or(0);
                out.push((cur, rel, sz));
            }
            continue;
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if matches!(
                name.as_str(),
                ".git" | ".trash" | "node_modules" | "target" | ".venv" | "__pycache__"
            ) {
                continue;
            }
            let path = entry.path();
            let Ok(canon) = fs::canonicalize(&path) else {
                continue;
            };
            if !canon.starts_with(root) {
                continue;
            }
            let rel = rel_display(root, &canon);
            if is_sensitive_path(&rel, &canon) {
                continue;
            }
            if canon.is_dir() {
                children.push(canon);
            } else if canon.is_file() {
                let sz = fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);
                out.push((canon, rel, sz));
                if out.len() >= max_files {
                    truncated = true;
                    break;
                }
            }
        }
        if truncated {
            break;
        }
        children.sort();
        stack.extend(children.into_iter().rev());
    }
    truncated
}

fn exec_fs_glob(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    let raw_path = params.get("path").and_then(Value::as_str).unwrap_or("");
    let pattern = params
        .get("pattern")
        .and_then(Value::as_str)
        .unwrap_or("**/*");
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .clamp(1, MAX_GLOB_LIMIT as u64) as usize;

    let root = canonical_root(cfg);
    let (start, rel_start) = resolve_jailed(cfg, raw_path, false)?;
    let mut files = Vec::new();
    let walk_truncated = walk_workspace_files(&root, &start, &mut files, MAX_GREP_FILES);

    let mut matched = Vec::new();
    let mut hit_limit = walk_truncated;
    for (_, rel, sz) in files {
        let match_target = if rel_start.is_empty() {
            rel.as_str()
        } else {
            rel.strip_prefix(&format!("{rel_start}/")).unwrap_or(rel.as_str())
        };
        if matches_glob(pattern, match_target) || matches_glob(pattern, &rel) {
            matched.push(json!({
                "path": rel,
                "kind": "file",
                "size": sz,
            }));
            if matched.len() >= limit {
                hit_limit = true;
                break;
            }
        }
    }
    matched.sort_by(|a, b| {
        a.get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .cmp(b.get("path").and_then(Value::as_str).unwrap_or(""))
    });
    Ok(json!({
        "path": rel_start,
        "pattern": pattern,
        "matches": matched,
        "truncated": hit_limit,
    }))
}

fn exec_fs_grep(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    let pattern = params
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_pattern".to_string())?;
    let raw_path = params.get("path").and_then(Value::as_str).unwrap_or("");
    let file_glob = params
        .get("glob")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let case_insensitive = params
        .get("case_insensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_matches = params
        .get("max_matches")
        .and_then(Value::as_u64)
        .unwrap_or(80)
        .clamp(1, MAX_GREP_MATCHES as u64) as usize;

    let root = canonical_root(cfg);
    let (start, _) = resolve_jailed(cfg, raw_path, false)?;
    let mut files = Vec::new();
    let walk_truncated = walk_workspace_files(&root, &start, &mut files, MAX_GREP_FILES);

    let needles: Vec<String> = pattern
        .split('|')
        .map(|s| if case_insensitive { s.to_ascii_lowercase() } else { s.to_owned() })
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return Err("invalid_pattern".into());
    }

    let mut matches = Vec::new();
    let mut files_scanned = 0usize;
    let mut truncated = walk_truncated;

    for (full, rel, sz) in files {
        if sz > MAX_GREP_FILE_BYTES {
            continue;
        }
        if let Some(g) = file_glob
            && !matches_glob(g, &rel)
        {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.iter().take(4096).any(|&b| b == 0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        files_scanned += 1;
        for (idx, line) in text.lines().enumerate() {
            let hit = if case_insensitive {
                let low = line.to_ascii_lowercase();
                needles.iter().any(|n| low.contains(n.as_str()))
            } else {
                needles.iter().any(|n| line.contains(n.as_str()))
            };
            if hit {
                let preview = if line.chars().count() > 400 {
                    format!("{}…", line.chars().take(400).collect::<String>())
                } else {
                    line.to_owned()
                };
                matches.push(json!({
                    "path": rel,
                    "line": idx + 1,
                    "text": preview,
                }));
                if matches.len() >= max_matches {
                    truncated = true;
                    break;
                }
            }
        }
        if matches.len() >= max_matches {
            break;
        }
    }

    Ok(json!({
        "pattern": pattern,
        "matches": matches,
        "files_scanned": files_scanned,
        "truncated": truncated,
    }))
}

fn exec_fs_mkdir(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    if cfg.read_only {
        return Err("write_forbidden".into());
    }
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_path".to_string())?;
    let (dir_path, rel_path) = resolve_jailed(cfg, raw_path, true)?;
    fs::create_dir_all(&dir_path).map_err(|e| format!("mkdir failed: {e}"))?;
    Ok(json!({
        "ok": true,
        "path": rel_path,
    }))
}

fn exec_fs_delete(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    if cfg.read_only {
        return Err("write_forbidden".into());
    }
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_path".to_string())?;
    let (target_path, rel_path) = resolve_jailed(cfg, raw_path, false)?;
    if rel_path.is_empty() || rel_path == ".trash" || rel_path.starts_with(".trash/") {
        return Err("cannot_trash_root".into());
    }
    let meta = fs::metadata(&target_path).map_err(|e| format!("stat failed: {e}"))?;
    if let Some(expected) = params
        .get("expected_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && file_revision(&meta) != expected
    {
        return Err("file_revision_conflict".into());
    }

    let root = canonical_root(cfg);
    let trash_dir = root.join(".trash");
    fs::create_dir_all(&trash_dir).map_err(|e| format!("create .trash failed: {e}"))?;
    let base_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("item");
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let short_id = &uuid::Uuid::now_v7().simple().to_string()[..8];
    let dest_name = format!("{ts_ms}-{short_id}-{base_name}");
    let dest = trash_dir.join(&dest_name);
    fs::rename(&target_path, &dest).map_err(|e| format!("move to trash failed: {e}"))?;

    Ok(json!({
        "ok": true,
        "path": rel_path,
        "trashed_to": format!(".trash/{dest_name}"),
    }))
}

async fn read_capped_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> (String, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < cap {
                    let take = (cap - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (String::from_utf8_lossy(&buf).into_owned(), truncated)
}

async fn exec_sys_shell(cfg: &FsHandsConfig, params: &Value) -> Result<Value, String> {
    if cfg.read_only {
        return Err("shell_forbidden_read_only".into());
    }
    let command = params
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_command".to_string())?
        .to_owned();
    let raw_cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("");
    let (cwd_path, rel_cwd) = resolve_jailed(cfg, raw_cwd, false)?;
    if !cwd_path.is_dir() {
        return Err("cwd_is_not_directory".into());
    }
    let timeout_secs = params
        .get("timeout_secs")
        .or_else(|| params.get("timeout"))
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_SHELL_TIMEOUT_SECS)
        .clamp(1, MAX_SHELL_TIMEOUT_SECS);
    let max_output = params
        .get("max_output_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_SHELL_OUTPUT_BYTES as u64)
        .clamp(1024, MAX_SHELL_OUTPUT_BYTES as u64) as usize;
    let extra_env: BTreeMap<String, String> = params
        .get("env")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();

    let mut cmd = build_platform_shell_command(&command);
    cmd.current_dir(&cwd_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn shell: {e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(r) => read_capped_stream(r, max_output).await,
            None => (String::new(), false),
        }
    });
    let err_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(r) => read_capped_stream(r, max_output).await,
            None => (String::new(), false),
        }
    });

    let wait_res = tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await;
    let (exit_code, timed_out) = match wait_res {
        Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
        Ok(Err(e)) => return Err(format!("wait shell failed: {e}")),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            (-1, true)
        }
    };

    let (stdout, out_trunc) = out_task.await.unwrap_or_default();
    let (stderr, err_trunc) = err_task.await.unwrap_or_default();

    Ok(json!({
        "exit_code": exit_code,
        "stdout": stdout,
        "stderr": stderr,
        "cwd": rel_cwd,
        "timed_out": timed_out,
        "truncated": out_trunc || err_trunc,
    }))
}

fn build_platform_shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::{CapabilitySet, EffectivePermissions};

    fn test_perms() -> EffectivePermissions {
        EffectivePermissions {
            caps: Capability::all(),
            allowed_targets: Vec::new(),
            allowed_actions: None,
            virtual_display_only: false,
        }
    }

    fn req(action: &str, params: Value) -> ActionInvokeRequest {
        ActionInvokeRequest {
            request_id: "t1".into(),
            asset_id: "asset-1".into(),
            action: action.into(),
            params,
            virtual_display: None,
            timeout_ms: 15_000,
        }
    }

    #[tokio::test]
    async fn fs_hands_crud_search_shell_and_guardrails() {
        let dir = std::env::temp_dir().join(format!(
            "moralink-fs-hands-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let reg = ActionRegistry::new();
        install_with_config(&reg, FsHandsConfig::new(dir.clone(), false));
        let perms = test_perms();

        // Write a nested file
        let w = reg
            .invoke(
                &req(
                    "fs.write",
                    json!({ "path": "src/hello.txt", "content": "alpha\nbeta\ngamma\n" }),
                ),
                &perms,
            )
            .await;
        assert!(w.ok, "fs.write failed: {:?}", w.error);
        let rev = w.result.as_ref().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();

        // List root & subdir
        let list = reg.invoke(&req("fs.list", json!({ "path": "src" })), &perms).await;
        assert!(list.ok);
        assert_eq!(list.result.as_ref().unwrap()["items"][0]["name"], "hello.txt");

        // Read with line pagination
        let read = reg
            .invoke(
                &req("fs.read", json!({ "path": "src/hello.txt", "offset_line": 2, "limit_lines": 1 })),
                &perms,
            )
            .await;
        assert!(read.ok);
        assert_eq!(read.result.as_ref().unwrap()["content"], "beta");

        // Edit with revision check
        let edit = reg
            .invoke(
                &req(
                    "fs.edit",
                    json!({
                        "path": "src/hello.txt",
                        "old_string": "beta",
                        "new_string": "BETA_UPDATED",
                        "expected_revision": rev,
                    }),
                ),
                &perms,
            )
            .await;
        assert!(edit.ok, "fs.edit failed: {:?}", edit.error);

        // Stale revision rejected
        let stale = reg
            .invoke(
                &req(
                    "fs.write",
                    json!({
                        "path": "src/hello.txt",
                        "content": "overwrite",
                        "expected_revision": "0:0",
                    }),
                ),
                &perms,
            )
            .await;
        assert!(!stale.ok);
        assert_eq!(stale.error.as_deref(), Some("file_revision_conflict"));

        // Glob & grep
        let glob = reg
            .invoke(&req("fs.glob", json!({ "pattern": "**/*.txt" })), &perms)
            .await;
        assert!(glob.ok);
        assert_eq!(glob.result.as_ref().unwrap()["matches"].as_array().unwrap().len(), 1);

        let grep = reg
            .invoke(&req("fs.grep", json!({ "pattern": "BETA_UPDATED" })), &perms)
            .await;
        assert!(grep.ok);
        assert_eq!(grep.result.as_ref().unwrap()["matches"][0]["line"], 2);

        // Shell inside cwd
        let sh = reg
            .invoke(
                &req("sys.shell", json!({ "command": "cat hello.txt", "cwd": "src" })),
                &perms,
            )
            .await;
        assert!(sh.ok, "sys.shell failed: {:?}", sh.error);
        assert!(
            sh.result.as_ref().unwrap()["stdout"]
                .as_str()
                .unwrap()
                .contains("BETA_UPDATED")
        );

        // Path traversal & sensitive path blocked
        let esc = reg
            .invoke(&req("fs.read", json!({ "path": "../etc/passwd" })), &perms)
            .await;
        assert!(!esc.ok);

        let ssh_block = reg
            .invoke(
                &req("fs.write", json!({ "path": ".ssh/id_rsa", "content": "nope" })),
                &perms,
            )
            .await;
        assert!(!ssh_block.ok);
        assert_eq!(ssh_block.error.as_deref(), Some("sensitive_path_blocked"));

        // Safe delete moves to .trash
        let del = reg
            .invoke(&req("fs.delete", json!({ "path": "src/hello.txt" })), &perms)
            .await;
        assert!(del.ok);
        assert!(!dir.join("src/hello.txt").exists());
        assert!(dir.join(".trash").is_dir());

        // Observe-only permissions block write & shell
        let obs_only = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::Observe]),
            allowed_targets: Vec::new(),
            allowed_actions: None,
            virtual_display_only: false,
        };
        let denied = reg
            .invoke(
                &req("fs.write", json!({ "path": "x.txt", "content": "1" })),
                &obs_only,
            )
            .await;
        assert!(!denied.ok);

        let _ = fs::remove_dir_all(&dir);
    }
}
