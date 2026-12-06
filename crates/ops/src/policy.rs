//! Unified policy & safety guard engine for Astmora Link integrated ops (`ssh`, `mysql`, `cp`,
//! `node`, and future drivers).
//!
//! Design principles:
//! - Hard safety guards (catastrophic SQL/Shell, obfuscated decode-exec) + explicit `Deny` rules
//!   apply unconditionally to every caller (`web`, `cli`, `ai`).
//! - Personal relaxed default vs AI strict gate:
//!   - Human interactive calls (`ai == false && strict == false`) pass non-catastrophic commands
//!     unless blocked by an explicit `Deny` rule, while still recording full audit logs.
//!   - AI automation (`ai == true`) or explicit `--strict` calls allow read-only inspection by
//!     default, allow commands matching an `Allow` rule, and return `NeedConfirm` (CLI exit code 3
//!     + `NEEDS AUTHORIZATION` / `NEEDS TTY` when non-interactive) for unauthorized mutations.
//! - Isolated `cp:` policy surface: `cp:read:<glob>` / `cp:write:<glob>` rules never authorize
//!   shell commands, and shell rules (even `*`) never authorize `cp` transfers.

use serde::{Deserialize, Serialize};

use crate::error::{OpsError, OpsResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyScopeKind {
    Asset,
    Group,
    Global,
}

impl PolicyScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "asset",
            Self::Group => "group",
            Self::Global => "global",
        }
    }

    pub fn parse(raw: &str) -> OpsResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "asset" | "resource" => Ok(Self::Asset),
            "group" => Ok(Self::Group),
            "global" => Ok(Self::Global),
            other => Err(OpsError::Validation(format!(
                "无效的策略作用域 `{other}`，仅支持 asset / group / global"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyEffect {
    Allow,
    Deny,
}

impl PolicyEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(raw: &str) -> OpsResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            other => Err(OpsError::Validation(format!(
                "无效的策略动作 `{other}`，仅支持 allow / deny"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpsPolicyRule {
    pub id: String,
    pub scope_kind: PolicyScopeKind,
    pub scope_id: String,
    pub scope_name: String,
    /// `""` (any) | `"ssh"` | `"mysql"` | `"postgres"` | `"sqlite"` | `"redis"` | `"docker"` | `"sftp"` | `"node"`
    pub resource_kind: String,
    pub effect: PolicyEffect,
    pub pattern: String,
    pub note: String,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowedRuleNotice {
    pub allow_rule_id: String,
    pub allow_pattern: String,
    pub shadowed_by_rule_id: String,
    pub shadowed_by_scope: String,
    pub shadowed_by_pattern: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PolicyEvalOptions {
    /// True when invoked by an AI Agent (`--ai`). Enforces read-only-or-allowlist discipline.
    pub ai: bool,
    /// Explicit strict enforcement even for non-AI CLI invocations.
    pub strict: bool,
    /// Caller confirmed this specific operation interactively in a human TTY.
    pub confirmed: bool,
}

impl PolicyEvalOptions {
    pub fn requires_write_approval(self) -> bool {
        (self.ai || self.strict) && !self.confirmed
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "decision", rename_all = "camelCase")]
pub enum PolicyDecision {
    Allow {
        source: String,
        matched_rule: String,
    },
    Deny {
        source: String,
        reason: String,
        matched_rule: Option<String>,
    },
    NeedConfirm {
        reason: String,
        normalized_subject: String,
        suggested_pattern: String,
        #[serde(default)]
        hint_rules: Vec<String>,
        /// True when no reusable allow rule can cover this command (e.g. syntax error / obfuscation).
        #[serde(default)]
        unauthorizable: bool,
    },
}

pub fn normalize_policy_kind(raw: &str) -> OpsResult<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    match trimmed.as_str() {
        "ssh" | "host" => Ok("ssh".to_owned()),
        "mysql" => Ok("mysql".to_owned()),
        "pg" | "postgres" | "postgresql" => Ok("postgres".to_owned()),
        "sqlite" => Ok("sqlite".to_owned()),
        "redis" => Ok("redis".to_owned()),
        "docker" => Ok("docker".to_owned()),
        "s3" | "oss" | "cos" | "minio" | "r2" => Ok("s3".to_owned()),
        "elasticsearch" | "es" | "opensearch" => Ok("elasticsearch".to_owned()),
        "sftp" | "cp" => Ok("sftp".to_owned()),
        "node" => Ok("node".to_owned()),
        "http" | "custom" | "generic" => Ok("generic".to_owned()),
        other => {
            if crate::generic::validate_custom_type_slug(other).is_ok() {
                Ok(other.to_owned())
            } else {
                Err(OpsError::Validation(format!(
                    "不支持的策略类型 `{other}`（支持 ssh / mysql / postgres / sqlite / redis / docker / s3 / elasticsearch / sftp / node / generic 或自定义类型 slug）"
                )))
            }
        }
    }
}

pub fn normalize_pattern(raw: &str) -> OpsResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OpsError::Validation("策略规则 pattern 不能为空".to_owned()));
    }
    if trimmed.len() > 256 {
        return Err(OpsError::Validation(
            "策略规则 pattern 长度不能超过 256 字符".to_owned(),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(OpsError::Validation(
            "策略规则 pattern 不能包含换行符或空字节".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Wildcard glob matcher supporting `*` (0+ chars) and `?` (1 char).
pub fn glob_match(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let p_chars: Vec<char> = if case_insensitive {
        pattern.to_ascii_lowercase().chars().collect()
    } else {
        pattern.chars().collect()
    };
    let t_chars: Vec<char> = if case_insensitive {
        text.to_ascii_lowercase().chars().collect()
    } else {
        text.chars().collect()
    };

    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < t_chars.len() {
        if pi < p_chars.len() && (p_chars[pi] == '?' || p_chars[pi] == t_chars[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p_chars.len() && p_chars[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p_chars.len() && p_chars[pi] == '*' {
        pi += 1;
    }
    pi == p_chars.len()
}

/// Returns true if `deny_pattern` unconditionally shadows `allow_pattern` on the same surface.
pub fn pattern_shadowed_by_deny(
    allow_pattern: &str,
    deny_pattern: &str,
    case_insensitive: bool,
) -> bool {
    let allow_cp = allow_pattern.starts_with("cp:");
    let deny_cp = deny_pattern.starts_with("cp:");
    if allow_cp != deny_cp {
        return false;
    }
    if deny_pattern == "*" {
        return true;
    }
    if allow_cp && deny_pattern == "cp:*" {
        return true;
    }
    glob_match(deny_pattern, allow_pattern, case_insensitive)
}

pub fn find_shadowing_deny<'a>(
    allow_pattern: &str,
    resource_kind: &str,
    effective_rules: &'a [OpsPolicyRule],
) -> Option<&'a OpsPolicyRule> {
    let case_insensitive = !matches!(resource_kind, "ssh" | "sftp" | "node" | "docker");
    effective_rules.iter().find(|r| {
        r.effect == PolicyEffect::Deny
            && (r.resource_kind.is_empty()
                || resource_kind.is_empty()
                || r.resource_kind == resource_kind)
            && pattern_shadowed_by_deny(allow_pattern, &r.pattern, case_insensitive)
    })
}

pub fn find_shadowed_allows(rules: &[OpsPolicyRule]) -> Vec<ShadowedRuleNotice> {
    let mut out = Vec::new();
    for allow in rules.iter().filter(|r| r.effect == PolicyEffect::Allow) {
        if let Some(deny) = find_shadowing_deny(&allow.pattern, &allow.resource_kind, rules) {
            out.push(ShadowedRuleNotice {
                allow_rule_id: allow.id.clone(),
                allow_pattern: allow.pattern.clone(),
                shadowed_by_rule_id: deny.id.clone(),
                shadowed_by_scope: format!("{}:{}", deny.scope_kind.as_str(), deny.scope_name),
                shadowed_by_pattern: deny.pattern.clone(),
            });
        }
    }
    out
}

// ── Shell Parser & Safety Guard ────────────────────────────────────────────

const CRITICAL_SYSTEM_DIRS: &[&str] = &[
    "/", "/bin", "/sbin", "/usr", "/lib", "/lib64", "/boot", "/etc", "/proc", "/sys", "/dev",
    "/root", "/var", "/home",
];

const READONLY_SHELL_BINS: &[&str] = &[
    "uptime", "uname", "hostname", "whoami", "id", "pwd", "ls", "ll", "dir", "stat", "file",
    "cat", "head", "tail", "grep", "egrep", "fgrep", "rg", "wc", "df", "du", "free", "ps",
    "ss", "netstat", "date", "which", "whereis", "lscpu", "lsblk", "lsmem", "nproc", "vmstat",
    "iostat", "mpstat", "sar", "dmesg", "env", "printenv", "true", "echo", "printf", "sort",
    "uniq", "cut", "tr", "awk", "jq", "readlink", "realpath", "basename", "dirname", "md5sum",
    "sha256sum", "test", "groups", "last", "w", "who",
];

/// Split a shell command into segments while detecting unclosed quotes or empty inputs.
pub fn parse_shell_segments_strict(command: &str) -> Result<Vec<Vec<String>>, String> {
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;

    let flush_tok = |tokens: &mut Vec<String>, current: &mut String| {
        if !current.is_empty() {
            tokens.push(std::mem::take(current));
        }
    };
    let flush_seg = |segments: &mut Vec<Vec<String>>, tokens: &mut Vec<String>| {
        if !tokens.is_empty() {
            segments.push(std::mem::take(tokens));
        }
    };

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' && q == '"' && i + 1 < chars.len() {
                i += 1;
                current.push(chars[i]);
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            i += 1;
            continue;
        }

        match ch {
            '\'' | '"' => quote = Some(ch),
            '\\' if i + 1 < chars.len() => {
                i += 1;
                current.push(chars[i]);
            }
            ';' | '\n' | '|' => {
                if ch == '|' && i + 1 < chars.len() && chars[i + 1] == '|' {
                    i += 1;
                }
                flush_tok(&mut tokens, &mut current);
                flush_seg(&mut segments, &mut tokens);
            }
            '&' if i + 1 < chars.len() && chars[i + 1] == '&' => {
                i += 1;
                flush_tok(&mut tokens, &mut current);
                flush_seg(&mut segments, &mut tokens);
            }
            c if c.is_whitespace() => flush_tok(&mut tokens, &mut current),
            other => current.push(other),
        }
        i += 1;
    }

    if let Some(q) = quote {
        return Err(format!("Shell 命令语法错误：存在未闭合引号 `{q}`"));
    }

    flush_tok(&mut tokens, &mut current);
    flush_seg(&mut segments, &mut tokens);

    if segments.is_empty() {
        return Err("Shell 命令为空，未包含可执行语句".to_owned());
    }
    Ok(segments)
}

fn has_shell_redirection_or_substitution(raw: &str) -> bool {
    let chars: Vec<char> = raw.chars().collect();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' && q == '"' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            } else if q == '"'
                && (ch == '`' || (ch == '$' && i + 1 < chars.len() && chars[i + 1] == '('))
            {
                return true;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '\\' if i + 1 < chars.len() => {
                i += 2;
                continue;
            }
            '>' | '`' => return true,
            '$' if i + 1 < chars.len() && chars[i + 1] == '(' => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn base_cmd(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

fn strip_wrappers(tokens: &[String]) -> &[String] {
    let mut idx = 0;
    while idx < tokens.len() {
        let b = base_cmd(&tokens[idx]);
        if matches!(b, "sudo" | "env" | "nohup" | "time" | "command" | "nice") {
            idx += 1;
            while idx < tokens.len() && tokens[idx].starts_with('-') {
                let flag = tokens[idx].as_str();
                idx += 1;
                if matches!(flag, "-u" | "-g" | "-C" | "-n") && idx < tokens.len() {
                    idx += 1;
                }
            }
            continue;
        }
        break;
    }
    &tokens[idx..]
}

/// Detect obfuscated decode-and-execute chains (e.g. `base64 -d | sh`, `xxd -r | bash`).
pub fn detects_obfuscated_decode_exec(raw: &str, segments: &[Vec<String>]) -> bool {
    let lower = raw.to_ascii_lowercase();
    let has_decoder = segments.iter().any(|seg| {
        let stripped = strip_wrappers(seg);
        let cmd = stripped.first().map(|s| base_cmd(s)).unwrap_or("");
        matches!(cmd, "base64" | "base32" | "xxd" | "uudecode")
            || (cmd == "openssl"
                && stripped
                    .iter()
                    .any(|a| a == "enc" || a == "-d" || a == "-base64"))
    }) || lower.contains("b64decode")
        || lower.contains("base64.decode")
        || lower.contains("frombase64string");

    if !has_decoder {
        return false;
    }

    segments.iter().any(|seg| {
        let stripped = strip_wrappers(seg);
        let cmd = stripped.first().map(|s| base_cmd(s)).unwrap_or("");
        matches!(
            cmd,
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ksh"
                | "fish"
                | "eval"
                | "source"
                | "."
                | "python"
                | "python3"
                | "perl"
                | "ruby"
                | "node"
                | "php"
                | "pwsh"
                | "powershell"
        )
    })
}

fn is_rm_recursive_flag(arg: &str) -> bool {
    arg == "--recursive"
        || (arg.starts_with('-')
            && !arg.starts_with("--")
            && arg.len() > 1
            && arg[1..].chars().any(|c| c == 'r' || c == 'R'))
}

fn normalize_path_for_guard(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "/" {
        return "/".to_owned();
    }
    let no_trailing = trimmed.trim_end_matches('/');
    if no_trailing.is_empty() {
        "/".to_owned()
    } else {
        no_trailing.to_owned()
    }
}

fn check_shell_hard_guard(raw: &str, segments: &[Vec<String>]) -> Option<String> {
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains(":(){:|:&};:") || compact.contains(":(){:|:&};") {
        return Some("硬护栏拦截：检测到 Fork Bomb 恶意命令".to_owned());
    }

    for seg in segments {
        let stripped = strip_wrappers(seg);
        let Some(first) = stripped.first() else {
            continue;
        };
        let cmd = base_cmd(first);

        if cmd == "rm" {
            let mut recursive = false;
            let mut targets = Vec::new();
            let mut after_double_dash = false;
            for arg in &stripped[1..] {
                if !after_double_dash && arg == "--" {
                    after_double_dash = true;
                    continue;
                }
                if !after_double_dash && arg.starts_with('-') {
                    if is_rm_recursive_flag(arg) {
                        recursive = true;
                    }
                    continue;
                }
                targets.push(arg.as_str());
            }
            if recursive {
                for target in targets {
                    let norm = normalize_path_for_guard(target);
                    if CRITICAL_SYSTEM_DIRS.contains(&norm.as_str())
                        || norm == "/*"
                        || norm == "~"
                        || norm == "$HOME"
                    {
                        return Some(format!(
                            "硬护栏拦截：禁止对关键目录 `{target}` 执行递归删除 (rm -r)"
                        ));
                    }
                }
            }
        }

        if cmd.starts_with("mkfs") || matches!(cmd, "fdisk" | "parted" | "wipefs" | "shred") {
            return Some(format!("硬护栏拦截：禁止执行磁盘格式化/擦除命令 `{cmd}`"));
        }

        if cmd == "dd"
            && stripped.iter().any(|a| {
                a.starts_with("of=/dev/sd")
                    || a.starts_with("of=/dev/nvme")
                    || a.starts_with("of=/dev/vd")
                    || a.starts_with("of=/dev/hd")
            })
        {
            return Some("硬护栏拦截：禁止使用 `dd` 直接覆盖块设备".to_owned());
        }

        if matches!(cmd, "chmod" | "chown")
            && stripped.iter().any(|a| a == "-R" || a == "--recursive")
            && stripped
                .iter()
                .skip(1)
                .any(|a| !a.starts_with('-') && normalize_path_for_guard(a) == "/")
        {
            return Some(format!(
                "硬护栏拦截：禁止对根目录 `/` 递归执行 `{cmd} -R`"
            ));
        }
    }

    None
}

fn is_builtin_readonly_shell_segment(seg: &[String]) -> bool {
    let stripped = strip_wrappers(seg);
    let Some(first) = stripped.first() else {
        return false;
    };
    let cmd = base_cmd(first);
    if READONLY_SHELL_BINS.contains(&cmd) {
        if cmd == "env" && stripped.len() > 1 {
            return false;
        }
        return true;
    }

    let sub = stripped.get(1).map(String::as_str).unwrap_or("");
    match cmd {
        "systemctl" => {
            matches!(
                sub,
                "status"
                    | "is-active"
                    | "is-enabled"
                    | "is-failed"
                    | "list-units"
                    | "list-unit-files"
                    | "list-timers"
                    | "cat"
                    | "show"
            ) || (sub == "--user"
                && stripped.get(2).map(String::as_str).is_some_and(|s| {
                    matches!(
                        s,
                        "status"
                            | "is-active"
                            | "is-enabled"
                            | "list-units"
                            | "list-timers"
                            | "cat"
                    )
                }))
        }
        "journalctl" => !stripped
            .iter()
            .any(|a| a.starts_with("--vacuum") || a == "--rotate" || a == "--flush"),
        "docker" | "podman" => matches!(
            sub,
            "ps" | "images" | "logs" | "stats" | "inspect" | "info" | "version" | "top"
        ),
        "kubectl" => matches!(
            sub,
            "get" | "describe" | "logs" | "top" | "version" | "cluster-info"
        ),
        "ip" => matches!(
            sub,
            "addr" | "a" | "route" | "r" | "link" | "neigh" | "-4" | "-6" | "-br"
        ),
        "git" => matches!(
            sub,
            "status" | "log" | "diff" | "branch" | "rev-parse" | "show" | "tag"
        ),
        "sed" => {
            stripped.iter().any(|a| a == "-n")
                && !stripped.iter().any(|a| a == "-i" || a.starts_with("-i"))
        }
        "top" => stripped.iter().any(|a| a == "-b"),
        "nginx" | "sshd" => stripped
            .iter()
            .any(|a| a == "-t" || a == "-T" || a == "-v" || a == "-V"),
        _ => false,
    }
}

fn suggest_shell_pattern(segments: &[Vec<String>]) -> String {
    if segments.len() == 1 {
        let seg = &segments[0];
        if seg.len() >= 2 {
            let stripped = strip_wrappers(seg);
            if matches!(
                stripped.first().map(|s| base_cmd(s)).unwrap_or(""),
                "systemctl" | "docker" | "kubectl" | "service" | "git"
            ) {
                return format!("{} {} *", seg[0], seg[1]);
            }
            return format!("{} *", seg[0]);
        }
        return seg.join(" ");
    }
    segments
        .iter()
        .map(|s| s.join(" "))
        .collect::<Vec<_>>()
        .join(" && ")
}

pub fn evaluate_shell_command(
    command: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return PolicyDecision::Deny {
            source: "validation".to_owned(),
            reason: "执行命令不能为空".to_owned(),
            matched_rule: None,
        };
    }

    let segments = match parse_shell_segments_strict(trimmed) {
        Ok(s) => s,
        Err(parse_err) => {
            if opts.requires_write_approval() {
                return PolicyDecision::NeedConfirm {
                    reason: parse_err,
                    normalized_subject: trimmed.to_owned(),
                    suggested_pattern: String::new(),
                    hint_rules: Vec::new(),
                    unauthorizable: true,
                };
            }
            return PolicyDecision::Allow {
                source: "human_relaxed".to_owned(),
                matched_rule: "human_unparsed".to_owned(),
            };
        }
    };

    // 1. Obfuscated decode-and-execute check (always blocked / unauthorizable for AI)
    if detects_obfuscated_decode_exec(trimmed, &segments) {
        if opts.ai {
            return PolicyDecision::Deny {
                source: "hard_guard".to_owned(),
                reason: "硬护栏拦截：禁止 AI 执行混淆解码后立即执行的命令（如 base64 -d | sh）"
                    .to_owned(),
                matched_rule: Some("obfuscated_decode_exec".to_owned()),
            };
        }
        if opts.requires_write_approval() {
            return PolicyDecision::NeedConfirm {
                reason: "检测到解码并执行链（如 base64 -d | sh），无法通过规则预授权，仅允许人工交互确认"
                    .to_owned(),
                normalized_subject: trimmed.to_owned(),
                suggested_pattern: String::new(),
                hint_rules: Vec::new(),
                unauthorizable: true,
            };
        }
    }

    // 2. Hard disaster guard (always blocks everyone)
    if let Some(reason) = check_shell_hard_guard(trimmed, &segments) {
        return PolicyDecision::Deny {
            source: "hard_guard".to_owned(),
            reason,
            matched_rule: Some("builtin_shell_hard_guard".to_owned()),
        };
    }

    // Filter out `cp:` rules — path rules never apply to shell commands.
    let shell_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:"))
        .collect();

    // 3. Explicit Deny rules (always win, even in relaxed human mode)
    for seg in &segments {
        let seg_str = seg.join(" ");
        for rule in shell_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
            if glob_match(&rule.pattern, &seg_str, false)
                || glob_match(&rule.pattern, trimmed, false)
            {
                return PolicyDecision::Deny {
                    source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                    reason: format!(
                        "被拒绝策略拦截（{} 作用域规则 `{}`）",
                        rule.scope_name, rule.pattern
                    ),
                    matched_rule: Some(rule.pattern.clone()),
                };
            }
        }
    }

    // 4. Read-only check (no redirection or command substitution)
    let has_redir_or_sub = has_shell_redirection_or_substitution(trimmed);
    if !has_redir_or_sub
        && segments
            .iter()
            .all(|seg| is_builtin_readonly_shell_segment(seg))
    {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: "readonly_shell".to_owned(),
        };
    }

    // 5. Explicit Allow rules: every segment must be covered (either read-only or allow-matched)
    let allow_rules: Vec<&&OpsPolicyRule> = shell_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .collect();
    if let Some(full_match) = allow_rules
        .iter()
        .find(|r| glob_match(&r.pattern, trimmed, false))
    {
        return PolicyDecision::Allow {
            source: format!(
                "policy_allow:{}:{}",
                full_match.scope_kind.as_str(),
                full_match.scope_name
            ),
            matched_rule: full_match.pattern.clone(),
        };
    }
    if !has_redir_or_sub {
        let mut matched_patterns = Vec::new();
        let all_covered = segments.iter().all(|seg| {
            if is_builtin_readonly_shell_segment(seg) {
                return true;
            }
            let seg_str = seg.join(" ");
            if let Some(r) = allow_rules
                .iter()
                .find(|r| glob_match(&r.pattern, &seg_str, false))
            {
                matched_patterns.push(r.pattern.clone());
                true
            } else {
                false
            }
        });
        if all_covered && !matched_patterns.is_empty() {
            return PolicyDecision::Allow {
                source: "policy_allow".to_owned(),
                matched_rule: matched_patterns.join(", "),
            };
        }
    }

    // 6. Relaxed mode for human non-AI interactive usage
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    // 7. NeedConfirm (for --ai / --strict)
    let suggested = suggest_shell_pattern(&segments);
    let normalized = segments
        .iter()
        .map(|s| s.join(" "))
        .collect::<Vec<_>>()
        .join(" && ");
    PolicyDecision::NeedConfirm {
        reason: "非只读 Shell 命令尚未配置放行规则，需要人工授权".to_owned(),
        normalized_subject: normalized,
        suggested_pattern: suggested.clone(),
        hint_rules: vec![suggested],
        unauthorizable: false,
    }
}

// ── SQL Lexical Parser & Safety Guard ──────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlStatementKind {
    ReadOnly,
    Session,
    Dml,
    Ddl,
}

pub fn split_sql_statements(raw_sql: &str) -> Vec<String> {
    let cleaned = strip_sql_comments(raw_sql);
    let mut statements = Vec::new();
    let mut current = String::new();

    let chars: Vec<char> = cleaned.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            current.push(ch);
            if ch == '\\' && q != '`' && i + 1 < chars.len() {
                i += 1;
                current.push(chars[i]);
            } else if ch == q {
                if i + 1 < chars.len() && chars[i + 1] == q {
                    i += 1;
                    current.push(chars[i]);
                } else {
                    quote = None;
                }
            }
            i += 1;
            continue;
        }

        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                current.push(ch);
            }
            ';' => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    statements.push(trimmed.to_owned());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
        i += 1;
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        statements.push(trimmed.to_owned());
    }
    statements
}

fn strip_sql_comments(raw_sql: &str) -> String {
    let chars: Vec<char> = raw_sql.chars().collect();
    let mut out = String::with_capacity(raw_sql.len());
    let mut i = 0;
    let mut quote: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            out.push(ch);
            if ch == '\\' && q != '`' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if ch == q {
                if i + 1 < chars.len() && chars[i + 1] == q {
                    i += 1;
                    out.push(chars[i]);
                } else {
                    quote = None;
                }
            }
            i += 1;
            continue;
        }

        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            out.push(ch);
            i += 1;
            continue;
        }

        if ch == '#' || (ch == '-' && i + 1 < chars.len() && chars[i + 1] == '-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            if i < chars.len() && chars[i] == '\n' {
                out.push('\n');
                i += 1;
            }
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2;
            } else {
                break;
            }
            out.push(' ');
            continue;
        }

        out.push(ch);
        i += 1;
    }

    out
}

fn sql_keywords_upper(stmt: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = stmt.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' && q != '`' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == q {
                if i + 1 < chars.len() && chars[i + 1] == q {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur).to_ascii_uppercase());
            }
            quote = Some(ch);
            i += 1;
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur).to_ascii_uppercase());
        }
        i += 1;
    }
    if !cur.is_empty() {
        words.push(cur.to_ascii_uppercase());
    }
    words
}

pub fn classify_sql_statement(stmt: &str) -> (SqlStatementKind, String) {
    let words = sql_keywords_upper(stmt);
    let first = words.first().map(String::as_str).unwrap_or("");
    let second = words.get(1).map(String::as_str).unwrap_or("");
    match first {
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "PRAGMA" => {
            if first == "SELECT"
                && words.windows(2).any(|w| w[0] == "INTO" && (w[1] == "OUTFILE" || w[1] == "DUMPFILE"))
            {
                return (SqlStatementKind::Dml, "SELECT_INTO_FILE".to_owned());
            }
            (SqlStatementKind::ReadOnly, first.to_owned())
        }
        "WITH" => {
            if words
                .iter()
                .any(|w| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE"))
            {
                (SqlStatementKind::Dml, "WITH_DML".to_owned())
            } else {
                (SqlStatementKind::ReadOnly, "SELECT".to_owned())
            }
        }
        "USE" | "SET" => (SqlStatementKind::Session, first.to_owned()),
        "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "MERGE" | "CALL" => {
            (SqlStatementKind::Dml, first.to_owned())
        }
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "GRANT" | "REVOKE" => {
            let verb = if !second.is_empty() {
                format!("{first} {second}")
            } else {
                first.to_owned()
            };
            (SqlStatementKind::Ddl, verb)
        }
        other => (SqlStatementKind::Dml, other.to_owned()),
    }
}

fn check_sql_hard_guard(stmt: &str) -> Option<String> {
    let words = sql_keywords_upper(stmt);
    let first = words.first().map(String::as_str).unwrap_or("");
    let second = words.get(1).map(String::as_str).unwrap_or("");

    if first == "DROP" && matches!(second, "DATABASE" | "SCHEMA") {
        return Some("硬护栏拦截：禁止执行 `DROP DATABASE / SCHEMA`".to_owned());
    }
    if first == "TRUNCATE" {
        return Some("硬护栏拦截：禁止执行 `TRUNCATE` 清空整表".to_owned());
    }
    if matches!(first, "DELETE" | "UPDATE") && !words.iter().any(|w| w == "WHERE") {
        return Some(format!(
            "硬护栏拦截：`{first}` 语句缺少 `WHERE` 条件，禁止全表删改"
        ));
    }
    if first == "SELECT"
        && words
            .windows(2)
            .any(|w| w[0] == "INTO" && (w[1] == "OUTFILE" || w[1] == "DUMPFILE"))
    {
        return Some("硬护栏拦截：禁止执行 `SELECT INTO OUTFILE / DUMPFILE`".to_owned());
    }
    None
}

pub fn evaluate_sql_command(
    sql: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let statements = split_sql_statements(sql);
    if statements.is_empty() {
        return PolicyDecision::Deny {
            source: "validation".to_owned(),
            reason: "SQL 语句不能为空".to_owned(),
            matched_rule: None,
        };
    }

    let sql_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:"))
        .collect();

    // 1. Hard guard on every statement (unconditional for everyone)
    for stmt in &statements {
        if let Some(reason) = check_sql_hard_guard(stmt) {
            return PolicyDecision::Deny {
                source: "hard_guard".to_owned(),
                reason,
                matched_rule: Some("builtin_sql_hard_guard".to_owned()),
            };
        }
    }

    // 2. Explicit Deny rules
    for stmt in &statements {
        let (_kind, verb) = classify_sql_statement(stmt);
        for rule in sql_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
            if glob_match(&rule.pattern, stmt, true) || glob_match(&rule.pattern, &verb, true) {
                return PolicyDecision::Deny {
                    source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                    reason: format!(
                        "SQL 被拒绝策略拦截（{} 作用域规则 `{}`）",
                        rule.scope_name, rule.pattern
                    ),
                    matched_rule: Some(rule.pattern.clone()),
                };
            }
        }
    }

    // 3. Check if all statements are read-only
    let classified: Vec<(SqlStatementKind, String, &str)> = statements
        .iter()
        .map(|s| {
            let (k, v) = classify_sql_statement(s);
            (k, v, s.as_str())
        })
        .collect();

    if classified
        .iter()
        .all(|(k, _, _)| matches!(k, SqlStatementKind::ReadOnly | SqlStatementKind::Session))
    {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: "readonly_sql".to_owned(),
        };
    }

    // 4. Explicit Allow rules
    let allow_rules: Vec<&&OpsPolicyRule> = sql_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .collect();
    let mut matched = Vec::new();
    let all_allowed = classified.iter().all(|(kind, verb, stmt)| {
        if matches!(kind, SqlStatementKind::ReadOnly | SqlStatementKind::Session) {
            return true;
        }
        if let Some(r) = allow_rules
            .iter()
            .find(|r| glob_match(&r.pattern, stmt, true) || glob_match(&r.pattern, verb, true))
        {
            matched.push(r.pattern.clone());
            true
        } else {
            false
        }
    });
    if all_allowed && !matched.is_empty() {
        return PolicyDecision::Allow {
            source: "policy_allow".to_owned(),
            matched_rule: matched.join(", "),
        };
    }

    // 5. Relaxed mode for human non-AI usage
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    // 6. NeedConfirm
    let verbs: Vec<String> = classified
        .iter()
        .filter(|(k, _, _)| !matches!(k, SqlStatementKind::ReadOnly | SqlStatementKind::Session))
        .map(|(_, v, _)| v.clone())
        .collect();
    let primary_verb = verbs.first().cloned().unwrap_or_else(|| "DML".to_owned());
    let suggested = format!("{primary_verb} *");
    PolicyDecision::NeedConfirm {
        reason: format!("非只读 SQL（{}）尚未配置放行规则，需要人工授权", verbs.join(", ")),
        normalized_subject: statements.join("; "),
        suggested_pattern: suggested.clone(),
        hint_rules: vec![suggested, primary_verb],
        unauthorizable: false,
    }
}

// ── Isolated SFTP / `cp` Policy Surface ────────────────────────────────────

fn is_sensitive_remote_read_path(path: &str) -> bool {
    let p = path.trim();
    p == "/etc/shadow"
        || p == "/etc/gshadow"
        || p.ends_with("/id_rsa")
        || p.ends_with("/id_ed25519")
        || p.ends_with("/id_ecdsa")
        || p.contains("/.ssh/id_")
}

/// Evaluates `cp:read:<path>` or `cp:write:<path>` on an isolated policy surface.
/// Shell rules (including `*`) NEVER authorize `cp` transfers.
pub fn evaluate_cp_operation(
    direction: &str,
    remote_path: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let op = match direction.trim().to_ascii_lowercase().as_str() {
        "read" | "download" => "read",
        "write" | "upload" => "write",
        other => {
            return PolicyDecision::Deny {
                source: "validation".to_owned(),
                reason: format!("不支持的传输方向 `{other}`"),
                matched_rule: None,
            };
        }
    };
    let path = remote_path.trim();
    let subject = format!("cp:{op}:{path}");

    let cp_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| r.pattern.starts_with("cp:"))
        .collect();

    // 1. Explicit Deny rules
    for rule in cp_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
        if rule.pattern == "cp:*" || glob_match(&rule.pattern, &subject, false) {
            return PolicyDecision::Deny {
                source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                reason: format!(
                    "文件传输被拒绝策略拦截（{} 作用域规则 `{}`）",
                    rule.scope_name, rule.pattern
                ),
                matched_rule: Some(rule.pattern.clone()),
            };
        }
    }

    // 2. Explicit Allow rules
    for rule in cp_rules.iter().filter(|r| r.effect == PolicyEffect::Allow) {
        if rule.pattern == "cp:*" || glob_match(&rule.pattern, &subject, false) {
            return PolicyDecision::Allow {
                source: format!(
                    "policy_allow:{}:{}",
                    rule.scope_kind.as_str(),
                    rule.scope_name
                ),
                matched_rule: rule.pattern.clone(),
            };
        }
    }

    // 3. Default read-only allowance (except sensitive secret files under --ai)
    if op == "read" && (!opts.ai || !is_sensitive_remote_read_path(path)) {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: "cp:read:*".to_owned(),
        };
    }

    // 4. Relaxed mode for human non-AI usage
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    let parent_glob = match path.rsplit_once('/') {
        Some(("", _)) => format!("cp:{op}:{path}"),
        Some((dir, _)) => format!("cp:{op}:{dir}/*"),
        None => subject.clone(),
    };
    PolicyDecision::NeedConfirm {
        reason: if op == "read" {
            format!("敏感文件 `{path}` 读取需要人工授权")
        } else {
            format!("远端文件写入 `{path}` 尚未配置 `cp:write:` 放行规则，需要人工授权")
        },
        normalized_subject: subject.clone(),
        suggested_pattern: parent_glob.clone(),
        hint_rules: vec![subject, parent_glob],
        unauthorizable: false,
    }
}

// ── Redis Policy Engine ────────────────────────────────────────────────────

const READONLY_REDIS_OPS: &[&str] = &[
    "PING",
    "ECHO",
    "GET",
    "MGET",
    "STRLEN",
    "GETBIT",
    "BITCOUNT",
    "HEXISTS",
    "HGET",
    "HGETALL",
    "HMGET",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HSCAN",
    "LLEN",
    "LINDEX",
    "LRANGE",
    "SCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SSCAN",
    "ZCARD",
    "ZSCORE",
    "ZRANGE",
    "ZREVRANGE",
    "ZRANGEBYSCORE",
    "ZREVRANGEBYSCORE",
    "ZRANK",
    "ZREVRANK",
    "ZCOUNT",
    "ZLEXCOUNT",
    "ZSCAN",
    "TYPE",
    "TTL",
    "PTTL",
    "EXISTS",
    "SCAN",
    "DBSIZE",
    "INFO",
    "XLEN",
    "XRANGE",
    "XREVRANGE",
    "JSON.GET",
    "MEMORY",
    "SLOWLOG",
    "CLIENT",
    "TIME",
];

fn is_readonly_redis_words(words: &[String]) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    let op = first.to_ascii_uppercase();
    if READONLY_REDIS_OPS.contains(&op.as_str()) {
        return true;
    }
    if op == "CONFIG" {
        return words.get(1).is_some_and(|s| s.eq_ignore_ascii_case("GET"));
    }
    if op == "OBJECT" {
        return words.get(1).is_some_and(|s| {
            s.eq_ignore_ascii_case("ENCODING")
                || s.eq_ignore_ascii_case("IDLETIME")
                || s.eq_ignore_ascii_case("FREQ")
                || s.eq_ignore_ascii_case("REFCOUNT")
        });
    }
    false
}

pub fn is_readonly_redis_command(raw_cmd: &str) -> bool {
    match split_simple_cli_words(raw_cmd) {
        Ok(words) => is_readonly_redis_words(&words),
        Err(_) => false,
    }
}

const HARD_BLOCKED_REDIS_OPS: &[&str] = &[
    "FLUSHALL",
    "FLUSHDB",
    "SHUTDOWN",
    "DEBUG",
    "REPLICAOF",
    "SLAVEOF",
    "MODULE",
    "SAVE",
    "BGSAVE",
    "BGREWRITEAOF",
    "ACL",
    "EVAL",
    "EVALSHA",
];

fn split_simple_cli_words(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            other => {
                cur.push(other);
                in_token = true;
            }
        }
    }
    if let Some(q) = quote {
        return Err(format!("命令语法错误：存在未闭合引号 `{q}`"));
    }
    if in_token {
        out.push(cur);
    }
    if out.is_empty() {
        return Err("命令不能为空".to_owned());
    }
    Ok(out)
}

pub fn evaluate_redis_command(
    raw_cmd: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let words = match split_simple_cli_words(raw_cmd) {
        Ok(w) => w,
        Err(reason) => {
            return PolicyDecision::NeedConfirm {
                reason,
                normalized_subject: raw_cmd.trim().to_owned(),
                suggested_pattern: String::new(),
                hint_rules: Vec::new(),
                unauthorizable: true,
            };
        }
    };
    let op = words[0].to_ascii_uppercase();
    let normalized = words.join(" ");

    // 1. Hard guard
    if HARD_BLOCKED_REDIS_OPS.contains(&op.as_str()) {
        return PolicyDecision::Deny {
            source: "hard_guard".to_owned(),
            reason: format!("硬护栏拦截：禁止执行高危 Redis 命令 `{op}`"),
            matched_rule: Some(format!("builtin_redis_hard_guard:{op}")),
        };
    }
    if op == "KEYS" && words.get(1).is_some_and(|p| p == "*") && opts.ai {
        return PolicyDecision::Deny {
            source: "hard_guard".to_owned(),
            reason: "硬护栏拦截：AI 禁止执行全键扫描 `KEYS *`，请改用 `SCAN 0 MATCH ... COUNT 100`"
                .to_owned(),
            matched_rule: Some("builtin_redis_hard_guard:KEYS *".to_owned()),
        };
    }

    let redis_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:"))
        .collect();

    // 2. Explicit Deny rules
    for rule in redis_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
        if glob_match(&rule.pattern, &normalized, true) || glob_match(&rule.pattern, &op, true) {
            return PolicyDecision::Deny {
                source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                reason: format!(
                    "Redis 命令被拒绝策略拦截（{} 作用域规则 `{}`）",
                    rule.scope_name, rule.pattern
                ),
                matched_rule: Some(rule.pattern.clone()),
            };
        }
    }

    // 3. Built-in readonly commands
    let is_readonly = is_readonly_redis_words(&words);
    if is_readonly {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: format!("readonly_redis:{op}"),
        };
    }

    // 4. Explicit Allow rules
    if let Some(rule) = redis_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .find(|r| glob_match(&r.pattern, &normalized, true) || glob_match(&r.pattern, &op, true))
    {
        return PolicyDecision::Allow {
            source: format!(
                "policy_allow:{}:{}",
                rule.scope_kind.as_str(),
                rule.scope_name
            ),
            matched_rule: rule.pattern.clone(),
        };
    }

    // 5. Relaxed human mode
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    let suggested = format!("{op} *");
    PolicyDecision::NeedConfirm {
        reason: format!("非只读 Redis 命令 `{op}` 尚未配置放行规则，需要人工授权"),
        normalized_subject: normalized,
        suggested_pattern: suggested.clone(),
        hint_rules: vec![suggested, op],
        unauthorizable: false,
    }
}

// ── Docker Policy Engine ───────────────────────────────────────────────────

const READONLY_DOCKER_SUBS: &[&str] = &[
    "ps", "images", "logs", "stats", "inspect", "info", "version", "top", "port", "events",
];

pub fn evaluate_docker_command(
    raw_cmd: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let words = match split_simple_cli_words(raw_cmd) {
        Ok(w) => w,
        Err(reason) => {
            return PolicyDecision::NeedConfirm {
                reason,
                normalized_subject: raw_cmd.trim().to_owned(),
                suggested_pattern: String::new(),
                hint_rules: Vec::new(),
                unauthorizable: true,
            };
        }
    };
    let effective = if words[0].eq_ignore_ascii_case("docker") && words.len() > 1 {
        &words[1..]
    } else {
        &words[..]
    };
    let sub = effective[0].to_ascii_lowercase();
    let normalized = effective.join(" ");

    // 1. Hard guard against destructive prune
    if sub == "system" && effective.get(1).is_some_and(|s| s.eq_ignore_ascii_case("prune")) {
        return PolicyDecision::Deny {
            source: "hard_guard".to_owned(),
            reason: "硬护栏拦截：禁止通过统一执行接口执行 `docker system prune`".to_owned(),
            matched_rule: Some("builtin_docker_hard_guard:system prune".to_owned()),
        };
    }

    let docker_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:"))
        .collect();

    // 2. Explicit Deny rules
    for rule in docker_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
        if glob_match(&rule.pattern, &normalized, true) || glob_match(&rule.pattern, &sub, true) {
            return PolicyDecision::Deny {
                source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                reason: format!(
                    "Docker 命令被拒绝策略拦截（{} 作用域规则 `{}`）",
                    rule.scope_name, rule.pattern
                ),
                matched_rule: Some(rule.pattern.clone()),
            };
        }
    }

    // 3. Read-only inspection subcommands
    if READONLY_DOCKER_SUBS.contains(&sub.as_str()) {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: format!("readonly_docker:{sub}"),
        };
    }

    // 4. Explicit Allow rules
    if let Some(rule) = docker_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .find(|r| glob_match(&r.pattern, &normalized, true) || glob_match(&r.pattern, &sub, true))
    {
        return PolicyDecision::Allow {
            source: format!(
                "policy_allow:{}:{}",
                rule.scope_kind.as_str(),
                rule.scope_name
            ),
            matched_rule: rule.pattern.clone(),
        };
    }

    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    let suggested = format!("{sub} *");
    PolicyDecision::NeedConfirm {
        reason: format!("非只读 Docker 命令 `{sub}` 尚未配置放行规则，需要人工授权"),
        normalized_subject: normalized,
        suggested_pattern: suggested.clone(),
        hint_rules: vec![suggested, sub],
        unauthorizable: false,
    }
}

// ── S3 Object Storage Policy Engine ────────────────────────────────────────

const READONLY_S3_SUBS: &[&str] = &["buckets", "ls", "list", "stat", "head", "cat", "get"];

/// Evaluates S3 CLI commands (`buckets`, `ls`, `stat`/`head`, `cat`, `presign`, `put`, `rm`/`delete`).
/// - Read-only commands (`buckets`, `ls`, `stat`, `head`, `cat`) are allowed by default unless
///   explicitly blocked by a `Deny` rule.
/// - Catastrophic wildcard/bucket-wipe deletions (`rm *`, `rm <bucket>/*`, `rm -rf ...`) are
///   unconditionally blocked by the built-in hard guard.
/// - Mutating / sensitive commands (`put`, `rm`, `presign`) require an explicit `Allow` rule or
///   confirmation under `--ai` / `--strict`.
pub fn evaluate_s3_command(
    command: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let words = match split_simple_cli_words(command) {
        Ok(w) => w,
        Err(reason) => {
            return PolicyDecision::NeedConfirm {
                reason,
                normalized_subject: command.trim().to_owned(),
                suggested_pattern: String::new(),
                hint_rules: Vec::new(),
                unauthorizable: true,
            };
        }
    };
    let effective = if words[0].eq_ignore_ascii_case("s3") && words.len() > 1 {
        &words[1..]
    } else {
        &words[..]
    };
    let raw_verb = effective[0].to_ascii_lowercase();
    let verb = match raw_verb.as_str() {
        "delete" | "del" => "rm",
        "upload" => "put",
        other => other,
    };

    // Detect recursive flags or target paths
    let has_recursive_flag = effective
        .iter()
        .skip(1)
        .any(|a| a == "-r" || a == "-rf" || a == "-fr" || a == "--recursive");
    let target_raw = effective
        .iter()
        .skip(1)
        .find(|a| !a.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("");
    let target_clean = target_raw
        .trim()
        .strip_prefix("s3://")
        .unwrap_or(target_raw.trim())
        .trim_start_matches('/');

    let normalized = if target_clean.is_empty() {
        verb.to_owned()
    } else {
        format!("{verb} {target_clean}")
    };

    // 1. Hard guard against catastrophic wildcard / full-bucket wipes
    if verb == "rm" {
        let is_wildcard_wipe = target_clean == "*"
            || target_clean == "**"
            || target_clean.ends_with("/*")
            || target_clean.ends_with("/**")
            || target_clean.ends_with('/');
        if has_recursive_flag || is_wildcard_wipe {
            return PolicyDecision::Deny {
                source: "hard_guard".to_owned(),
                reason: format!(
                    "硬护栏拦截：禁止对 S3 存储执行批量通配符或整桶清空删除 (`{}`)",
                    effective.join(" ")
                ),
                matched_rule: Some("builtin_s3_hard_guard:bulk_rm".to_owned()),
            };
        }
    }

    let s3_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:"))
        .collect();

    // 2. Explicit Deny rules always win
    for rule in s3_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
        if glob_match(&rule.pattern, &normalized, true)
            || glob_match(&rule.pattern, verb, true)
            || (raw_verb != verb && glob_match(&rule.pattern, &raw_verb, true))
        {
            return PolicyDecision::Deny {
                source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                reason: format!(
                    "S3 命令被拒绝策略拦截（{} 作用域规则 `{}`）",
                    rule.scope_name, rule.pattern
                ),
                matched_rule: Some(rule.pattern.clone()),
            };
        }
    }

    // 3. Built-in read-only S3 inspection commands
    if READONLY_S3_SUBS.contains(&verb) {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: format!("readonly_s3:{verb}"),
        };
    }

    // Reject unknown S3 verbs as unauthorizable
    if !matches!(verb, "put" | "rm" | "presign") {
        return PolicyDecision::NeedConfirm {
            reason: format!("未知 S3 子命令 `{raw_verb}`（支持 buckets / ls / stat / head / cat / presign / put / rm）"),
            normalized_subject: normalized,
            suggested_pattern: String::new(),
            hint_rules: Vec::new(),
            unauthorizable: true,
        };
    }

    // 4. Explicit Allow rules
    if let Some(rule) = s3_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .find(|r| {
            glob_match(&r.pattern, &normalized, true)
                || glob_match(&r.pattern, verb, true)
                || (raw_verb != verb && glob_match(&r.pattern, &raw_verb, true))
        })
    {
        return PolicyDecision::Allow {
            source: format!(
                "policy_allow:{}:{}",
                rule.scope_kind.as_str(),
                rule.scope_name
            ),
            matched_rule: rule.pattern.clone(),
        };
    }

    // 5. Relaxed mode for human non-AI usage
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    // 6. NeedConfirm with clean bucket-scoped suggested pattern
    let suggested = if let Some((bucket, _)) = target_clean.split_once('/') {
        if !bucket.is_empty() {
            format!("{verb} {bucket}/*")
        } else {
            format!("{verb} *")
        }
    } else {
        format!("{verb} *")
    };
    let broad = format!("{verb} *");
    let mut hints = vec![suggested.clone()];
    if broad != suggested {
        hints.push(broad);
    }
    PolicyDecision::NeedConfirm {
        reason: format!("敏感/写入 S3 操作 `{normalized}` 尚未配置放行规则，需要人工授权"),
        normalized_subject: normalized,
        suggested_pattern: suggested,
        hint_rules: hints,
        unauthorizable: false,
    }
}

/// Returns true if an Elasticsearch HTTP `(method, path_without_query)` is read-only.
/// In addition to `GET`/`HEAD`/`OPTIONS`, ES read-only `POST` endpoints (`_search`, `_msearch`,
/// `_count`, `_explain`, `_sql`, `_analyze`, `_mget`, etc.) are classified as read-only.
pub fn is_es_readonly_method_path(method: &str, path_without_query: &str) -> bool {
    let m = method.trim().to_ascii_uppercase();
    if matches!(m.as_str(), "GET" | "HEAD" | "OPTIONS") {
        return true;
    }
    if m != "POST" {
        return false;
    }
    let clean = path_without_query
        .split('?')
        .next()
        .unwrap_or(path_without_query)
        .trim()
        .trim_end_matches('/')
        .to_ascii_lowercase();
    matches!(
        clean.as_str(),
        "/_search"
            | "/_msearch"
            | "/_search/scroll"
            | "/_search/template"
            | "/_render/search/template"
            | "/_count"
            | "/_explain"
            | "/_validate/query"
            | "/_field_caps"
            | "/_mget"
            | "/_analyze"
            | "/_sql"
            | "/_sql/translate"
            | "/_terms_enum"
    ) || clean.ends_with("/_search")
        || clean.ends_with("/_msearch")
        || clean.ends_with("/_search/scroll")
        || clean.ends_with("/_search/template")
        || clean.ends_with("/_render/search/template")
        || clean.ends_with("/_count")
        || clean.ends_with("/_explain")
        || clean.ends_with("/_validate/query")
        || clean.ends_with("/_field_caps")
        || clean.ends_with("/_mget")
        || clean.ends_with("/_analyze")
        || clean.ends_with("/_sql")
        || clean.ends_with("/_sql/translate")
        || clean.ends_with("/_terms_enum")
}

/// Evaluates an Elasticsearch REST or shorthand command against hard guards, policy rules, and AI gates.
pub fn evaluate_es_command(
    raw_cmd: &str,
    rules: &[OpsPolicyRule],
    opts: PolicyEvalOptions,
) -> PolicyDecision {
    let parsed = match crate::elasticsearch::parse_es_command(raw_cmd) {
        Ok(p) => p,
        Err(err) => {
            return PolicyDecision::NeedConfirm {
                reason: err.to_string(),
                normalized_subject: raw_cmd.trim().to_owned(),
                suggested_pattern: String::new(),
                hint_rules: Vec::new(),
                unauthorizable: true,
            };
        }
    };

    let path_only = parsed
        .path_and_query
        .split('?')
        .next()
        .unwrap_or(&parsed.path_and_query);
    let subject = format!("{} {path_only}", parsed.method);
    let norm_path = {
        let p = path_only.trim().trim_end_matches('/').to_ascii_lowercase();
        if p.is_empty() { "/".to_owned() } else { p }
    };

    // 1. Hard safety guards (apply unconditionally to humans & AI alike)
    if parsed.method == "DELETE" {
        let first_seg = norm_path
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("");
        let is_catastrophic_delete = norm_path == "/"
            || norm_path == "/*"
            || norm_path == "/_all"
            || first_seg.contains('*')
            || first_seg.contains('?')
            || first_seg.contains(',');
        if is_catastrophic_delete {
            return PolicyDecision::Deny {
                source: "hard_guard".to_owned(),
                reason: format!(
                    "硬护栏拦截：禁止对 Elasticsearch 执行全集群或通配符/多索引批量删除 (`{subject}`)"
                ),
                matched_rule: Some("builtin_es_hard_guard:wildcard_delete".to_owned()),
            };
        }
    }
    if parsed.method == "POST"
        && (norm_path == "/_all/_delete_by_query"
            || norm_path == "/*/_delete_by_query"
            || norm_path == "/_cluster/nodes/_shutdown"
            || norm_path.starts_with("/_cluster/nodes/_shutdown/"))
    {
        return PolicyDecision::Deny {
            source: "hard_guard".to_owned(),
            reason: format!("硬护栏拦截：禁止危险集群/全量删除操作 (`{subject}`)"),
            matched_rule: Some("builtin_es_hard_guard:dangerous_post".to_owned()),
        };
    }

    let es_rules: Vec<&OpsPolicyRule> = rules
        .iter()
        .filter(|r| !r.pattern.starts_with("cp:") && !r.pattern.starts_with("secret:"))
        .collect();

    // 2. Explicit Deny rules always win
    for rule in es_rules.iter().filter(|r| r.effect == PolicyEffect::Deny) {
        if glob_match(&rule.pattern, &subject, true)
            || glob_match(&rule.pattern, &parsed.method, true)
        {
            return PolicyDecision::Deny {
                source: format!("policy_deny:{}:{}", rule.scope_kind.as_str(), rule.scope_name),
                reason: format!(
                    "Elasticsearch 操作被拒绝策略拦截（{} 作用域规则 `{}`）",
                    rule.scope_name, rule.pattern
                ),
                matched_rule: Some(rule.pattern.clone()),
            };
        }
    }

    // 3. Built-in read-only ES operations (GET/HEAD/OPTIONS + read-only POST search/count/sql/analyze)
    if is_es_readonly_method_path(&parsed.method, path_only) {
        return PolicyDecision::Allow {
            source: "builtin_readonly".to_owned(),
            matched_rule: format!("readonly_es:{}", parsed.method),
        };
    }

    // 4. Explicit Allow rules
    if let Some(rule) = es_rules
        .iter()
        .filter(|r| r.effect == PolicyEffect::Allow)
        .find(|r| {
            glob_match(&r.pattern, &subject, true) || glob_match(&r.pattern, &parsed.method, true)
        })
    {
        return PolicyDecision::Allow {
            source: format!(
                "policy_allow:{}:{}",
                rule.scope_kind.as_str(),
                rule.scope_name
            ),
            matched_rule: rule.pattern.clone(),
        };
    }

    // 5. Relaxed human mode
    if !opts.requires_write_approval() {
        return PolicyDecision::Allow {
            source: if opts.confirmed {
                "human_confirmed".to_owned()
            } else {
                "human_relaxed".to_owned()
            },
            matched_rule: "default_human".to_owned(),
        };
    }

    // 6. NeedConfirm with clean suggested pattern
    let first_seg = path_only
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("");
    let suggested = if first_seg.is_empty() {
        subject.clone()
    } else if path_only.contains("/_doc") {
        format!("{} /{first_seg}/_doc*", parsed.method)
    } else {
        format!("{} /{first_seg}*", parsed.method)
    };
    let broad = format!("{} /*", parsed.method);
    let mut hints = vec![suggested.clone()];
    if broad != suggested {
        hints.push(broad);
    }
    PolicyDecision::NeedConfirm {
        reason: format!("写入/变更 Elasticsearch 操作 `{subject}` 尚未配置放行规则，需要人工授权"),
        normalized_subject: subject,
        suggested_pattern: suggested,
        hint_rules: hints,
        unauthorizable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_rule(effect: PolicyEffect, kind: &str, pattern: &str) -> OpsPolicyRule {
        OpsPolicyRule {
            id: "pol_test".into(),
            scope_kind: PolicyScopeKind::Asset,
            scope_id: "ast_1".into(),
            scope_name: "web-01".into(),
            resource_kind: kind.into(),
            effect,
            pattern: pattern.into(),
            note: String::new(),
            created_by: "test".into(),
            created_at: 0,
        }
    }

    #[test]
    fn sql_hard_guard_blocks_delete_without_where_even_for_humans() {
        let dec = evaluate_sql_command(
            "/* comment */ DELETE FROM users;",
            &[],
            PolicyEvalOptions::default(),
        );
        assert!(matches!(dec, PolicyDecision::Deny { source, .. } if source == "hard_guard"));
    }

    #[test]
    fn sql_ai_allows_select_and_asks_for_dml_with_where() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };
        let sel = evaluate_sql_command("SELECT COUNT(*) FROM orders", &[], ai);
        assert!(matches!(sel, PolicyDecision::Allow { source, .. } if source == "builtin_readonly"));

        let upd = evaluate_sql_command("UPDATE orders SET status='ok' WHERE id=1", &[], ai);
        assert!(matches!(upd, PolicyDecision::NeedConfirm { unauthorizable: false, .. }));

        let allowed = evaluate_sql_command(
            "UPDATE orders SET status='ok' WHERE id=1",
            &[mk_rule(PolicyEffect::Allow, "mysql", "UPDATE *")],
            ai,
        );
        assert!(matches!(allowed, PolicyDecision::Allow { .. }));
    }

    #[test]
    fn shell_guards_obfuscation_unclosed_quote_and_disaster() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };
        let rm_root = evaluate_shell_command("sudo rm -rf /", &[], PolicyEvalOptions::default());
        assert!(matches!(rm_root, PolicyDecision::Deny { source, .. } if source == "hard_guard"));

        let obf = evaluate_shell_command("echo cm0gLXJmIC8= | base64 -d | sh", &[], ai);
        assert!(matches!(obf, PolicyDecision::Deny { source, .. } if source == "hard_guard"));

        let bad_quote = evaluate_shell_command("echo 'unclosed", &[], ai);
        assert!(matches!(bad_quote, PolicyDecision::NeedConfirm { unauthorizable: true, .. }));

        let ro = evaluate_shell_command("uptime && df -h && systemctl status nginx", &[], ai);
        assert!(matches!(ro, PolicyDecision::Allow { source, .. } if source == "builtin_readonly"));

        let mut_cmd = evaluate_shell_command("systemctl restart nginx", &[], ai);
        assert!(matches!(mut_cmd, PolicyDecision::NeedConfirm { suggested_pattern, .. } if suggested_pattern == "systemctl restart *"));
    }

    #[test]
    fn cp_surface_is_strictly_isolated_from_shell_rules() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };
        let shell_wildcard = vec![mk_rule(PolicyEffect::Allow, "ssh", "*")];
        let cp_write = evaluate_cp_operation("write", "/etc/nginx/app.conf", &shell_wildcard, ai);
        assert!(matches!(cp_write, PolicyDecision::NeedConfirm { .. }));

        let cp_allow = vec![mk_rule(PolicyEffect::Allow, "sftp", "cp:write:/etc/nginx/*")];
        let ok = evaluate_cp_operation("write", "/etc/nginx/app.conf", &cp_allow, ai);
        assert!(matches!(ok, PolicyDecision::Allow { .. }));

        // And cp: rule never authorizes shell commands
        let shell_cmd = evaluate_shell_command("systemctl restart nginx", &cp_allow, ai);
        assert!(matches!(shell_cmd, PolicyDecision::NeedConfirm { .. }));
    }

    #[test]
    fn shadowed_allow_detection_catches_blocking_deny() {
        let rules = vec![
            mk_rule(PolicyEffect::Deny, "ssh", "systemctl *"),
            mk_rule(PolicyEffect::Allow, "ssh", "systemctl restart nginx"),
        ];
        let shadowed = find_shadowed_allows(&rules);
        assert_eq!(shadowed.len(), 1);
        assert_eq!(shadowed[0].shadowed_by_pattern, "systemctl *");
    }

    #[test]
    fn redis_policy_hard_blocks_flushall_and_keys_star_for_ai() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };
        assert!(matches!(
            evaluate_redis_command("FLUSHALL", &[], PolicyEvalOptions::default()),
            PolicyDecision::Deny { source, .. } if source == "hard_guard"
        ));
        assert!(matches!(
            evaluate_redis_command("KEYS *", &[], ai),
            PolicyDecision::Deny { source, .. } if source == "hard_guard"
        ));
        assert!(matches!(
            evaluate_redis_command("GET user:1", &[], ai),
            PolicyDecision::Allow { source, .. } if source == "builtin_readonly"
        ));
        assert!(matches!(
            evaluate_redis_command("CONFIG GET maxmemory", &[], ai),
            PolicyDecision::Allow { source, .. } if source == "builtin_readonly"
        ));
        assert!(matches!(
            evaluate_redis_command("SET user:1 ok", &[], ai),
            PolicyDecision::NeedConfirm { suggested_pattern, .. } if suggested_pattern == "SET *"
        ));
        let allowed = evaluate_redis_command(
            "SET user:1 ok",
            &[mk_rule(PolicyEffect::Allow, "redis", "SET *")],
            ai,
        );
        assert!(matches!(allowed, PolicyDecision::Allow { .. }));
    }

    #[test]
    fn docker_policy_hard_blocks_system_prune_and_gates_writes_for_ai() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };
        assert!(matches!(
            evaluate_docker_command("docker system prune -af", &[], PolicyEvalOptions::default()),
            PolicyDecision::Deny { source, .. } if source == "hard_guard"
        ));
        assert!(matches!(
            evaluate_docker_command("ps -a", &[], ai),
            PolicyDecision::Allow { source, .. } if source == "builtin_readonly"
        ));
        assert!(matches!(
            evaluate_docker_command("restart api", &[], ai),
            PolicyDecision::NeedConfirm { suggested_pattern, .. } if suggested_pattern == "restart *"
        ));
        let allowed = evaluate_docker_command(
            "restart api",
            &[mk_rule(PolicyEffect::Allow, "docker", "restart *")],
            ai,
        );
        assert!(matches!(allowed, PolicyDecision::Allow { .. }));
    }

    #[test]
    fn s3_policy_readonly_mutations_and_hard_guards() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };

        assert_eq!(normalize_policy_kind("s3").unwrap(), "s3");
        assert_eq!(normalize_policy_kind("minio").unwrap(), "s3");

        // Read-only commands allowed under AI by default
        for cmd in ["buckets", "ls", "ls prod/logs/", "stat prod/a.txt", "head prod/a.txt", "cat prod/a.txt"] {
            assert!(
                matches!(
                    evaluate_s3_command(cmd, &[], ai),
                    PolicyDecision::Allow { ref source, .. } if source == "builtin_readonly"
                ),
                "expected readonly allow for `{cmd}`"
            );
        }

        // Explicit Deny overrides read-only
        let deny_cat = evaluate_s3_command(
            "cat prod/secrets.env",
            &[mk_rule(PolicyEffect::Deny, "s3", "cat prod/secrets*")],
            ai,
        );
        assert!(matches!(deny_cat, PolicyDecision::Deny { .. }));

        // Catastrophic bulk deletes blocked even for humans
        for bad in ["rm *", "rm prod/*", "rm -rf prod/logs", "delete prod/"] {
            assert!(
                matches!(
                    evaluate_s3_command(bad, &[], PolicyEvalOptions::default()),
                    PolicyDecision::Deny { ref source, .. } if source == "hard_guard"
                ),
                "expected hard_guard deny for `{bad}`"
            );
        }

        // Mutations require approval under AI and suggest bucket-scoped pattern
        let rm_need = evaluate_s3_command("rm prod/tmp/old.log", &[], ai);
        assert!(
            matches!(rm_need, PolicyDecision::NeedConfirm { ref suggested_pattern, unauthorizable: false, .. } if suggested_pattern == "rm prod/*")
        );
        let put_need = evaluate_s3_command("put prod/config.json '{\"ok\":true}'", &[], ai);
        assert!(
            matches!(put_need, PolicyDecision::NeedConfirm { ref suggested_pattern, .. } if suggested_pattern == "put prod/*")
        );
        let presign_need = evaluate_s3_command("presign prod/report.pdf 900", &[], ai);
        assert!(
            matches!(presign_need, PolicyDecision::NeedConfirm { ref suggested_pattern, .. } if suggested_pattern == "presign prod/*")
        );

        // Allow rule authorizes matching bucket mutation
        let rm_ok = evaluate_s3_command(
            "rm prod/tmp/old.log",
            &[mk_rule(PolicyEffect::Allow, "s3", "rm prod/*")],
            ai,
        );
        assert!(matches!(rm_ok, PolicyDecision::Allow { .. }));
    }

    #[test]
    fn es_policy_readonly_mutations_and_hard_guards() {
        let ai = PolicyEvalOptions {
            ai: true,
            ..Default::default()
        };

        assert_eq!(normalize_policy_kind("elasticsearch").unwrap(), "elasticsearch");
        assert_eq!(normalize_policy_kind("es").unwrap(), "elasticsearch");
        assert_eq!(normalize_policy_kind("opensearch").unwrap(), "elasticsearch");

        // Read-only REST & shorthands allowed under AI
        for cmd in [
            "health",
            "info",
            "indices",
            "GET /_cluster/health",
            r#"POST /orders/_search {"size":10}"#,
            r#"POST /_search {"query":{"match_all":{}}}"#,
            r#"POST /logs-*/_count {}"#,
            "sql SELECT * FROM logs LIMIT 5",
            r#"POST /_analyze {"text":"hello world"}"#,
        ] {
            assert!(
                matches!(
                    evaluate_es_command(cmd, &[], ai),
                    PolicyDecision::Allow { ref source, .. } if source == "builtin_readonly"
                ),
                "expected readonly allow for `{cmd}`"
            );
        }

        // Explicit Deny overrides read-only
        let deny_search = evaluate_es_command(
            "POST /secrets/_search {}",
            &[mk_rule(PolicyEffect::Deny, "elasticsearch", "POST /secrets/*")],
            ai,
        );
        assert!(matches!(deny_search, PolicyDecision::Deny { .. }));

        // Catastrophic deletes / shutdowns hard-blocked even for humans
        for bad in [
            "DELETE /*",
            "DELETE /_all",
            "DELETE /logs-*",
            "DELETE /idx1,idx2",
            "delete-index logs-*",
            "POST /_all/_delete_by_query {}",
            "POST /*/_delete_by_query {}",
            "POST /_cluster/nodes/_shutdown",
        ] {
            assert!(
                matches!(
                    evaluate_es_command(bad, &[], PolicyEvalOptions::default()),
                    PolicyDecision::Deny { ref source, .. } if source == "hard_guard"
                ),
                "expected hard_guard deny for `{bad}`"
            );
        }

        // Single explicit index delete is allowed for humans (not hard-blocked) and gated for AI
        assert!(matches!(
            evaluate_es_command("DELETE /my-index", &[], PolicyEvalOptions::default()),
            PolicyDecision::Allow { .. }
        ));
        assert!(matches!(
            evaluate_es_command("DELETE /my-index", &[], ai),
            PolicyDecision::NeedConfirm { unauthorizable: false, .. }
        ));

        // Write mutations require approval under AI and honor Allow rules
        let put_need = evaluate_es_command(r#"PUT /new-orders {"settings":{}}"#, &[], ai);
        assert!(
            matches!(put_need, PolicyDecision::NeedConfirm { ref suggested_pattern, unauthorizable: false, .. } if suggested_pattern == "PUT /new-orders*")
        );
        let put_ok = evaluate_es_command(
            r#"PUT /new-orders {"settings":{}}"#,
            &[mk_rule(PolicyEffect::Allow, "elasticsearch", "PUT /new-orders*")],
            ai,
        );
        assert!(matches!(put_ok, PolicyDecision::Allow { .. }));

        let doc_need = evaluate_es_command(r#"POST /orders/_doc {"id":1}"#, &[], ai);
        assert!(
            matches!(doc_need, PolicyDecision::NeedConfirm { ref suggested_pattern, .. } if suggested_pattern == "POST /orders/_doc*")
        );
    }
}
