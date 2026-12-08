use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

use super::types::{AcpAgentInfo, AcpAgentSpec, AcpOptionItem, AcpTransport};

pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
struct CustomAcpConfigFile {
    #[serde(default)]
    agents: Vec<CustomAcpEntry>,
}

#[derive(Debug, Deserialize)]
struct CustomAcpEntry {
    id: String,
    #[serde(default)]
    name: Option<String>,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    modes: Vec<AcpOptionItem>,
    #[serde(default)]
    handshake_timeout_secs: Option<u64>,
    #[serde(default)]
    transport: AcpTransport,
}

#[derive(Clone, Debug)]
pub struct AcpCatalog {
    specs: Vec<AcpAgentSpec>,
}

impl Default for AcpCatalog {
    fn default() -> Self {
        Self::from_env()
    }
}

impl AcpCatalog {
    pub fn new(specs: Vec<AcpAgentSpec>) -> Self {
        Self { specs }
    }

    /// Perform a full local ACP discovery scan across:
    /// 1. Built-in ACP / Agent CLIs (`claude`, `codex`, `gemini`)
    /// 2. External ACP agent registry (`~/.local/share/zed/external_agents/registry/*`)
    /// 3. Generic `*-acp` binaries found on PATH / `~/.local/bin` / `~/.cargo/bin` / `~/.bun/bin`
    /// 4. User custom ACP JSON config (`~/.config/moralink/acp-agents.json`,
    ///    `~/.config/astmora/acp-agents.json`, or `ASTMORA_ACP_CONFIG`)
    pub fn from_env() -> Self {
        let mut codex_args = env_args("ASTMORA_ACP_CODEX_ARGS");
        if !codex_args_sets(&codex_args, "model_auto_compact_token_limit")
            && !codex_config_sets("model_auto_compact_token_limit")
        {
            codex_args.push("-c".to_owned());
            codex_args.push("model_auto_compact_token_limit=160000".to_owned());
        }

        let codex_modes = vec![
            opt("read-only", "只读"),
            opt("auto", "默认"),
            opt("full-access", "完全访问"),
        ];
        let claude_modes = vec![
            opt("plan", "规划(只读)"),
            opt("default", "默认"),
            opt("acceptEdits", "自动接受编辑"),
            opt("bypassPermissions", "完全访问"),
        ];
        let antigravity_modes = vec![
            opt("plan", "规划模式(只读)"),
            opt("default", "默认"),
            opt("accept-edits", "自动接受编辑"),
            opt("auto", "自动执行"),
        ];
        let mcode_modes = vec![
            opt("plan", "规划(只读)"),
            opt("default", "默认"),
            opt("auto", "自动执行"),
            opt("bypassPermissions", "完全访问"),
        ];

        let (claude_program, claude_transport, claude_source) = match resolve_env_or_path(
            "ASTMORA_ACP_CLAUDE_BIN",
            &["claude-code-acp", "claude-agent-acp"],
        ) {
            Some(acp_bin) => (Some(acp_bin), AcpTransport::AcpStdio, "builtin"),
            None => (
                resolve_env_or_path("ASTMORA_CLAUDE_BIN", &["claude"]),
                AcpTransport::ClaudeStreamJson,
                "builtin",
            ),
        };

        let (codex_program, codex_transport, codex_effective_args, codex_source) =
            match resolve_codex_acp_bin() {
                Some((acp_bin, src)) => (Some(acp_bin), AcpTransport::AcpStdio, codex_args, src),
                None => (
                    resolve_env_or_path("ASTMORA_CODEX_BIN", &["codex"]),
                    AcpTransport::CodexExecJson,
                    env_args("ASTMORA_ACP_CODEX_ARGS"),
                    "builtin",
                ),
            };

        let mut specs = vec![
            AcpAgentSpec {
                id: "claude".into(),
                name: "Claude".into(),
                program: claude_program,
                args: env_args("ASTMORA_ACP_CLAUDE_ARGS"),
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: claude_modes,
                transport: claude_transport,
                source: claude_source.into(),
            },
            AcpAgentSpec {
                id: "codex".into(),
                name: "Codex".into(),
                program: codex_program,
                args: codex_effective_args,
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: codex_modes,
                transport: codex_transport,
                source: codex_source.into(),
            },
            AcpAgentSpec {
                id: "antigravity".into(),
                name: "Antigravity".into(),
                program: resolve_env_or_path("ASTMORA_ACP_ANTIGRAVITY_BIN", &["agy"]),
                args: with_prefix(&["acp"], env_args("ASTMORA_ACP_ANTIGRAVITY_ARGS")),
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: antigravity_modes,
                transport: AcpTransport::AcpStdio,
                source: "builtin".into(),
            },
            AcpAgentSpec {
                id: "gemini".into(),
                name: "Gemini CLI".into(),
                program: resolve_env_or_path("ASTMORA_ACP_GEMINI_BIN", &["gemini"]),
                args: with_prefix(&["--acp"], env_args("ASTMORA_ACP_GEMINI_ARGS")),
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: Vec::new(),
                transport: AcpTransport::AcpStdio,
                source: "builtin".into(),
            },
            AcpAgentSpec {
                id: "mcode".into(),
                name: "MiniMax Code".into(),
                program: resolve_env_or_path("ASTMORA_ACP_MCODE_BIN", &["mcode"]),
                args: with_prefix(&["acp"], env_args("ASTMORA_ACP_MCODE_ARGS")),
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: mcode_modes,
                transport: AcpTransport::AcpStdio,
                source: "builtin".into(),
            },
        ];

        // Auto-discover additional ACP binaries from Zed's external_agents registry & local PATH (`*-acp`).
        discover_extra_zed_registry_agents(&mut specs);
        discover_extra_path_acp_binaries(&mut specs);

        // Merge user custom ACP JSON config last (highest precedence).
        for config_path in resolve_custom_acp_config_paths() {
            merge_custom_config(&mut specs, &config_path);
        }

        Self { specs }
    }

    pub fn list(&self) -> Vec<AcpAgentInfo> {
        self.specs.iter().map(AcpAgentSpec::info).collect()
    }

    pub fn get(&self, id: &str) -> Option<&AcpAgentSpec> {
        let lowered = id.trim().to_ascii_lowercase();
        let needle = match lowered.as_str() {
            "agy" => "antigravity",
            "claude-code" | "claude_code" | "claudecode" => "claude",
            "codex-acp" | "codex_acp" => "codex",
            "minimax-code" | "minimax_code" | "minimaxcode" => "mcode",
            other => other,
        };
        self.specs
            .iter()
            .find(|spec| spec.id.eq_ignore_ascii_case(needle))
    }

    pub fn upsert(&mut self, spec: AcpAgentSpec) {
        if let Some(existing) = self.specs.iter_mut().find(|s| s.id == spec.id) {
            *existing = spec;
        } else {
            self.specs.push(spec);
        }
    }
}

fn opt(id: &str, name: &str) -> AcpOptionItem {
    AcpOptionItem {
        id: id.to_owned(),
        name: name.to_owned(),
    }
}

fn with_prefix(prefix: &[&str], extra: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = prefix.iter().map(|s| (*s).to_owned()).collect();
    out.extend(extra);
    out
}

fn resolve_custom_acp_config_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = home_dir() {
        for rel in [
            ".config/astmora-next/acp-agents.json",
            ".config/astmora/acp-agents.json",
            ".config/moralink/acp-agents.json",
        ] {
            let candidate = home.join(rel);
            if candidate.is_file() {
                out.push(candidate);
            }
        }
    }
    for var in ["ASTMORA_NEXT_ACP_CONFIG", "ASTMORA_ACP_CONFIG", "MORALINK_ACP_CONFIG"] {
        if let Ok(raw) = std::env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if path.is_file() && !out.contains(&path) {
                    out.push(path);
                }
            }
        }
    }
    out
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

fn merge_custom_config(specs: &mut Vec<AcpAgentSpec>, path: &Path) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let entries: Vec<CustomAcpEntry> =
        if let Ok(list) = serde_json::from_str::<Vec<CustomAcpEntry>>(&raw) {
            list
        } else if let Ok(wrapper) = serde_json::from_str::<CustomAcpConfigFile>(&raw) {
            wrapper.agents
        } else {
            tracing::warn!(path = %path.display(), "invalid custom ACP config JSON");
            return;
        };

    for entry in entries {
        let id = entry.id.trim().to_ascii_lowercase();
        if id.is_empty() {
            continue;
        }
        let command = entry.command.trim();
        let program = if command.is_empty() {
            None
        } else {
            let as_path = PathBuf::from(command);
            if as_path.is_file() {
                Some(as_path)
            } else {
                find_on_path(command)
            }
        };
        let spec = AcpAgentSpec {
            name: entry
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&id)
                .to_owned(),
            id: id.clone(),
            program,
            args: entry.args,
            env: entry.env,
            handshake_timeout: Duration::from_secs(
                entry
                    .handshake_timeout_secs
                    .unwrap_or(DEFAULT_HANDSHAKE_TIMEOUT.as_secs())
                    .clamp(5, 300),
            ),
            default_modes: entry.modes,
            transport: entry.transport,
            source: "custom_config".into(),
        };
        if let Some(existing) = specs.iter_mut().find(|s| s.id == id) {
            *existing = spec;
        } else {
            specs.push(spec);
        }
    }
}

/// Scans Zed's `external_agents/registry/*` for any extra ACP binaries not already covered.
fn discover_extra_zed_registry_agents(specs: &mut Vec<AcpAgentSpec>) {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        roots.push(home.join(".local/share/zed/external_agents/registry"));
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        roots.push(
            PathBuf::from(local_app_data)
                .join("Zed")
                .join("external_agents")
                .join("registry"),
        );
    }

    let known_ids: HashSet<String> = specs.iter().map(|s| s.id.to_ascii_lowercase()).collect();
    let mut seen_extra: HashSet<String> = HashSet::new();

    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let raw_name = entry.file_name().to_string_lossy().to_string();
            if raw_name.starts_with('.') {
                continue;
            }
            let normalized = raw_name
                .trim_end_matches("-acp")
                .trim_end_matches("_acp")
                .to_ascii_lowercase();
            if normalized.is_empty()
                || known_ids.contains(&normalized)
                || known_ids.contains(&raw_name.to_ascii_lowercase())
                || !seen_extra.insert(normalized.clone())
            {
                continue;
            }
            let bin = latest_zed_registry_binary(&dir, &raw_name)
                .or_else(|| latest_zed_registry_binary(&dir, &normalized));
            let Some(program) = bin else {
                continue;
            };
            specs.push(AcpAgentSpec {
                id: normalized.clone(),
                name: humanize_agent_id(&raw_name),
                program: Some(program),
                args: Vec::new(),
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: Vec::new(),
                transport: AcpTransport::AcpStdio,
                source: "zed_registry".into(),
            });
        }
    }
}

/// Scans standard PATH & user bin dirs for any standalone `*-acp` executables not already in `specs`.
fn discover_extra_path_acp_binaries(specs: &mut Vec<AcpAgentSpec>) {
    let known_bins: HashSet<String> = specs
        .iter()
        .filter_map(|s| {
            s.program
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|n| strip_exe_ext(n).to_ascii_lowercase())
        })
        .collect();
    let known_ids: HashSet<String> = specs.iter().map(|s| s.id.to_ascii_lowercase()).collect();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for dir in candidate_search_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            let stem = strip_exe_ext(&fname);
            let stem_lower = stem.to_ascii_lowercase();
            if !stem_lower.ends_with("-acp") || stem_lower.len() <= 4 {
                continue;
            }
            if known_bins.contains(&stem_lower) {
                continue;
            }
            let base_id = stem_lower.trim_end_matches("-acp").to_string();
            if base_id.is_empty()
                || known_ids.contains(&base_id)
                || known_ids.contains(&stem_lower)
                || !seen_ids.insert(base_id.clone())
            {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            specs.push(AcpAgentSpec {
                id: base_id.clone(),
                name: humanize_agent_id(&base_id),
                program: Some(path),
                args: Vec::new(),
                env: HashMap::new(),
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                default_modes: Vec::new(),
                transport: AcpTransport::AcpStdio,
                source: "path_scan".into(),
            });
        }
    }
}

fn strip_exe_ext(name: &str) -> &str {
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stripped) = name.strip_suffix(ext) {
            return stripped;
        }
    }
    name
}

fn humanize_agent_id(raw: &str) -> String {
    raw.split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn env_args(var: &str) -> Vec<String> {
    std::env::var(var)
        .ok()
        .map(|raw| raw.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn codex_args_sets(args: &[String], key: &str) -> bool {
    args.iter()
        .any(|arg| arg.trim_start().starts_with(key) && arg.contains('='))
}

fn codex_config_sets(key: &str) -> bool {
    let Some(home) = home_dir() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(home.join(".codex/config.toml")) else {
        return false;
    };
    raw.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.starts_with('#') && trimmed.starts_with(key) && trimmed.contains('=')
    })
}

fn resolve_env_or_path(env_var: &str, binaries: &[&str]) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    for bin in binaries {
        if let Some(path) = find_on_path(bin) {
            return Some(path);
        }
    }
    None
}

pub fn resolve_codex_acp_bin() -> Option<(PathBuf, &'static str)> {
    if let Some(path) = resolve_env_or_path("ASTMORA_ACP_CODEX_BIN", &["codex-acp"]) {
        return Some((path, "builtin"));
    }
    for dir in zed_registry_dirs("codex-acp") {
        if let Some(bin) = latest_zed_registry_binary(&dir, "codex-acp") {
            return Some((bin, "zed_registry"));
        }
    }
    None
}

fn zed_registry_dirs(agent_name: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home_dir() {
        dirs.push(
            home.join(".local/share/zed/external_agents/registry")
                .join(agent_name),
        );
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        dirs.push(
            PathBuf::from(local_app_data)
                .join("Zed")
                .join("external_agents")
                .join("registry")
                .join(agent_name),
        );
    }
    dirs
}

fn candidate_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path_var) {
            push(p);
        }
    }
    if let Some(home) = home_dir() {
        push(home.join(".local").join("bin"));
        push(home.join(".cargo").join("bin"));
        push(home.join(".bun").join("bin"));
        push(home.join(".npm-global").join("bin"));
        push(home.join(".local").join("share").join("pnpm"));
        #[cfg(windows)]
        {
            push(home.join("scoop").join("shims"));
            push(home.join(".volta").join("bin"));
        }
    }
    #[cfg(not(windows))]
    {
        push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            push(PathBuf::from(&appdata).join("npm"));
        }
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            push(PathBuf::from(&local_app).join("pnpm"));
            push(
                PathBuf::from(&local_app)
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links"),
            );
        }
    }
    dirs
}

fn find_in_dir(dir: &Path, binary: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let has_ext = Path::new(binary).extension().is_some();
        if has_ext {
            let direct = dir.join(binary);
            if direct.is_file() {
                return Some(direct);
            }
        }
        for ext in [".exe", ".cmd", ".bat", ".com"] {
            let candidate = dir.join(format!("{binary}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let bare = dir.join(binary);
        if bare.is_file() {
            return Some(bare);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let candidate = dir.join(binary);
        candidate.is_file().then_some(candidate)
    }
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    for dir in candidate_search_dirs() {
        if let Some(found) = find_in_dir(&dir, binary) {
            return Some(found);
        }
    }
    None
}

fn latest_zed_registry_binary(dir: &Path, binary_name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<((u64, u64, u64), String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let Some(bin) = find_in_dir(&path, binary_name) else {
            continue;
        };
        let version = parse_zed_version(&name);
        candidates.push((version, name, bin));
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.pop().map(|(_, _, path)| path)
}

fn parse_zed_version(dir_name: &str) -> (u64, u64, u64) {
    let trimmed = dir_name
        .strip_prefix("v_")
        .or_else(|| dir_name.strip_prefix('v'))
        .unwrap_or(dir_name);
    let version_part = trimmed.split('_').next().unwrap_or(trimmed);
    let mut parts = version_part
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}
