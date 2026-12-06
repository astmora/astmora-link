//! Embedded MoraLink Dual AI Agent Skills (`moralink-device` + `moralink-ops`) installer & detector.
//!
//! Shared by `linkctl skill ...`, `astmora-node skill ...`, and the local Web Console
//! visual Skill Manager (`/api/local/skills`) so any device running MoraLink can turn itself
//! into an AI Agent control center for both personal devices and server/database ops.

use crate::desktop_console::default_unified_state_dir;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MORALINK_SKILL_SLUG: &str = "moralink-device";
pub const MORALINK_DEVICE_SKILL_SLUG: &str = "moralink-device";
pub const MORALINK_OPS_SKILL_SLUG: &str = "moralink-ops";
pub const MORALINK_SKILL_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const MORALINK_DEVICE_SKILL_MD: &str = include_str!("../../../skills/moralink-device/SKILL.md");
pub const MORALINK_OPS_SKILL_MD: &str = include_str!("../../../skills/moralink-ops/SKILL.md");

/// Legacy retired skill slugs automatically cleaned up when installing the dual skill pack.
const RETIRED_LEGACY_SLUGS: &[&str] = &["moralink", "moraops"];

#[derive(Debug, Clone, Copy)]
pub struct SkillPackSpec {
    pub id: &'static str,
    pub slug: &'static str,
    pub label: &'static str,
    pub markdown: &'static str,
}

pub const SKILL_PACKS: &[SkillPackSpec] = &[
    SkillPackSpec {
        id: "device",
        slug: MORALINK_DEVICE_SKILL_SLUG,
        label: "设备操控 & P2P 互联 (moralink-device)",
        markdown: MORALINK_DEVICE_SKILL_MD,
    },
    SkillPackSpec {
        id: "ops",
        slug: MORALINK_OPS_SKILL_SLUG,
        label: "服务器 & 数据库运维 (moralink-ops)",
        markdown: MORALINK_OPS_SKILL_MD,
    },
];

pub fn select_skill_packs(only: Option<&str>) -> Vec<SkillPackSpec> {
    match only.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("device") | Some("moralink-device") => vec![SKILL_PACKS[0]],
        Some("ops") | Some("moralink-ops") => vec![SKILL_PACKS[1]],
        _ => SKILL_PACKS.to_vec(),
    }
}

pub fn active_skill_slugs(only: Option<&str>) -> Vec<&'static str> {
    select_skill_packs(only).into_iter().map(|p| p.slug).collect()
}

pub fn render_skills_markdown(only: Option<&str>) -> String {
    let packs = select_skill_packs(only);
    if packs.len() == 1 {
        return packs[0].markdown.to_owned();
    }
    packs
        .iter()
        .map(|p| format!("<!-- ===== {} ===== -->\n{}", p.slug, p.markdown))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillPackSummary {
    pub id: String,
    pub slug: String,
    pub label: String,
    pub byte_len: usize,
    pub preview_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSkillTarget {
    pub id: String,
    pub label: String,
    pub skills_root: String,
    pub skill_file: String,
    pub device_installed: bool,
    pub device_up_to_date: bool,
    pub ops_installed: bool,
    pub ops_up_to_date: bool,
    pub detected: bool,
    pub installed: bool,
    pub up_to_date: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillActionResult {
    pub id: String,
    pub label: String,
    pub slug: String,
    pub skill_file: String,
    pub ok: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillStatusSnapshot {
    pub ok: bool,
    pub slug: String,
    pub version: String,
    pub byte_len: usize,
    pub skills: Vec<SkillPackSummary>,
    pub targets: Vec<AgentSkillTarget>,
    pub ctl_profile_ready: bool,
    pub ctl_profile_server: Option<String>,
    pub linkctl_cli_path: Option<String>,
    pub astmora_node_path: Option<String>,
    pub preview_md: String,
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

struct KnownAgentSpec {
    id: &'static str,
    label: &'static str,
    detect_rel: &'static str,
    skills_rel: &'static str,
}

const KNOWN_AGENTS: &[KnownAgentSpec] = &[
    KnownAgentSpec {
        id: "antigravity",
        label: "Antigravity / Gemini CLI",
        detect_rel: ".gemini",
        skills_rel: ".gemini/skills",
    },
    KnownAgentSpec {
        id: "claude-code",
        label: "Claude Code",
        detect_rel: ".claude",
        skills_rel: ".claude/skills",
    },
    KnownAgentSpec {
        id: "codex",
        label: "OpenAI Codex",
        detect_rel: ".codex",
        skills_rel: ".codex/skills",
    },
    KnownAgentSpec {
        id: "grok",
        label: "Grok CLI",
        detect_rel: ".grok",
        skills_rel: ".grok/skills",
    },
    KnownAgentSpec {
        id: "agents",
        label: "Universal Agent Skills (.agents)",
        detect_rel: ".agents",
        skills_rel: ".agents/skills",
    },
    KnownAgentSpec {
        id: "opencode",
        label: "OpenCode",
        detect_rel: ".config/opencode",
        skills_rel: ".config/opencode/skills",
    },
    KnownAgentSpec {
        id: "cursor",
        label: "Cursor",
        detect_rel: ".cursor",
        skills_rel: ".cursor/skills",
    },
    KnownAgentSpec {
        id: "trae",
        label: "Trae",
        detect_rel: ".trae",
        skills_rel: ".trae/skills",
    },
];

fn normalize_text(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

fn inspect_skill_file(skill_file: &Path, expected_md: &str) -> (bool, bool) {
    match std::fs::read_to_string(skill_file) {
        Ok(existing) => {
            let same = normalize_text(&existing) == normalize_text(expected_md);
            (true, same)
        }
        Err(_) => (false, false),
    }
}

pub fn list_agent_skill_targets() -> Vec<AgentSkillTarget> {
    let Some(home) = user_home_dir() else {
        return Vec::new();
    };
    KNOWN_AGENTS
        .iter()
        .map(|spec| {
            let detect_dir = home.join(spec.detect_rel);
            let skills_root = home.join(spec.skills_rel);
            let dev_file = skills_root.join(MORALINK_DEVICE_SKILL_SLUG).join("SKILL.md");
            let ops_file = skills_root.join(MORALINK_OPS_SKILL_SLUG).join("SKILL.md");
            let detected = detect_dir.exists();
            let (device_installed, device_up_to_date) =
                inspect_skill_file(&dev_file, MORALINK_DEVICE_SKILL_MD);
            let (ops_installed, ops_up_to_date) =
                inspect_skill_file(&ops_file, MORALINK_OPS_SKILL_MD);
            AgentSkillTarget {
                id: spec.id.to_string(),
                label: spec.label.to_string(),
                skills_root: skills_root.to_string_lossy().to_string(),
                skill_file: format!(
                    "{}/{{moralink-device,moralink-ops}}/SKILL.md",
                    skills_root.to_string_lossy()
                ),
                device_installed,
                device_up_to_date,
                ops_installed,
                ops_up_to_date,
                detected,
                installed: device_installed && ops_installed,
                up_to_date: device_up_to_date && ops_up_to_date,
            }
        })
        .collect()
}

pub fn find_binary_on_path(bin_name: &str) -> Option<String> {
    #[cfg(windows)]
    let names = [format!("{bin_name}.exe"), bin_name.to_string()];
    #[cfg(not(windows))]
    let names = [bin_name.to_string()];

    if let Some(home) = user_home_dir() {
        for n in &names {
            let cand = home.join(".local/bin").join(n);
            if cand.is_file() {
                return Some(cand.to_string_lossy().to_string());
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for n in &names {
                let cand = dir.join(n);
                if cand.is_file() {
                    return Some(cand.to_string_lossy().to_string());
                }
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            for n in &names {
                let cand = parent.join(n);
                if cand.is_file() {
                    return Some(cand.to_string_lossy().to_string());
                }
            }
        }
        if let Some(stem) = exe.file_stem().and_then(|s| s.to_str())
            && stem.eq_ignore_ascii_case(bin_name)
        {
            return Some(exe.to_string_lossy().to_string());
        }
    }
    #[cfg(windows)]
    {
        let unified = default_unified_state_dir();
        for n in &names {
            let cand = unified.join(n);
            if cand.is_file() {
                return Some(cand.to_string_lossy().to_string());
            }
        }
    }
    None
}

pub fn read_global_ctl_profile_server() -> Option<String> {
    let mut dirs = vec![default_unified_state_dir()];
    if let Some(home) = user_home_dir() {
        dirs.push(home.join(".moralink"));
        dirs.push(home.join(".local/share/astmora-link/node"));
        dirs.push(home.join(".local/share/astmora-link"));
        dirs.push(home.join(".config/astmora-link"));
    }
    for dir in dirs {
        for fname in ["profile.json", "desktop.json"] {
            if let Ok(bytes) = std::fs::read(dir.join(fname))
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(s) = val
                    .get("server_url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && val
                    .get("access_key")
                    .and_then(|v| v.as_str())
                    .is_some_and(|k| !k.trim().is_empty())
            {
                return Some(s.to_string());
            }
        }
    }
    None
}

pub fn write_global_ctl_profile(server_url: &str, access_key: &str) -> Result<Vec<String>, String> {
    let s = server_url.trim().trim_end_matches('/');
    let k = access_key.trim();
    if s.is_empty() || k.is_empty() {
        return Err("server_url 和 access_key 不能为空".into());
    }
    let payload = serde_json::json!({
        "server_url": s,
        "access_key": k,
    });
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;

    let mut targets = vec![default_unified_state_dir()];
    if let Some(home) = user_home_dir() {
        let ctl_home = home.join(".moralink");
        if !targets.iter().any(|p| p == &ctl_home) {
            targets.push(ctl_home);
        }
    }

    let mut written = Vec::new();
    for dir in targets {
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建目录失败 {}: {e}", dir.display()))?;
        let path = dir.join("profile.json");
        write_private_bytes(&path, &bytes)
            .map_err(|e| format!("写入 {} 失败: {e}", path.display()))?;
        written.push(path.to_string_lossy().to_string());
    }
    Ok(written)
}

fn write_private_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

pub fn build_skill_status_snapshot() -> SkillStatusSnapshot {
    let targets = list_agent_skill_targets();
    let ctl_server = read_global_ctl_profile_server();
    let skills: Vec<SkillPackSummary> = SKILL_PACKS
        .iter()
        .map(|p| SkillPackSummary {
            id: p.id.to_string(),
            slug: p.slug.to_string(),
            label: p.label.to_string(),
            byte_len: p.markdown.len(),
            preview_md: p.markdown.to_string(),
        })
        .collect();
    let combined_md = render_skills_markdown(None);
    SkillStatusSnapshot {
        ok: true,
        slug: "moralink-device + moralink-ops".to_string(),
        version: MORALINK_SKILL_VERSION.to_string(),
        byte_len: combined_md.len(),
        skills,
        targets,
        ctl_profile_ready: ctl_server.is_some(),
        ctl_profile_server: ctl_server,
        linkctl_cli_path: find_binary_on_path("linkctl"),
        astmora_node_path: find_binary_on_path("astmora-node"),
        preview_md: combined_md,
    }
}

pub fn install_moralink_skills(
    agent_ids: Option<&[String]>,
    custom_dir: Option<&Path>,
    install_all_known: bool,
) -> Vec<SkillActionResult> {
    install_moralink_skills_filtered(agent_ids, custom_dir, install_all_known, None)
}

pub fn install_moralink_skills_filtered(
    agent_ids: Option<&[String]>,
    custom_dir: Option<&Path>,
    install_all_known: bool,
    only: Option<&str>,
) -> Vec<SkillActionResult> {
    let packs = select_skill_packs(only);
    let clean_legacy = only.is_none();

    if let Some(dir) = custom_dir {
        if clean_legacy {
            cleanup_retired_legacy_skills(dir);
        }
        return packs
            .iter()
            .map(|p| {
                let skill_file = dir.join(p.slug).join("SKILL.md");
                install_one("custom", "Custom Directory", p.slug, &skill_file, p.markdown)
            })
            .collect();
    }

    let targets = list_agent_skill_targets();
    let chosen: Vec<AgentSkillTarget> = if let Some(ids) = agent_ids
        && !ids.is_empty()
    {
        let lowered: Vec<String> = ids.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
        targets
            .into_iter()
            .filter(|t| lowered.contains(&t.id))
            .collect()
    } else if install_all_known {
        targets
    } else {
        let detected: Vec<AgentSkillTarget> =
            targets.iter().filter(|t| t.detected).cloned().collect();
        if !detected.is_empty() {
            detected
        } else {
            targets
                .into_iter()
                .filter(|t| t.id == "antigravity" || t.id == "agents")
                .collect()
        }
    };

    let mut results = Vec::new();
    for t in chosen {
        let root = Path::new(&t.skills_root);
        if clean_legacy {
            cleanup_retired_legacy_skills(root);
        }
        for p in &packs {
            let skill_file = root.join(p.slug).join("SKILL.md");
            results.push(install_one(&t.id, &t.label, p.slug, &skill_file, p.markdown));
        }
    }
    results
}

fn cleanup_retired_legacy_skills(skills_root: &Path) {
    for legacy in RETIRED_LEGACY_SLUGS {
        let legacy_dir = skills_root.join(legacy);
        let legacy_file = legacy_dir.join("SKILL.md");
        if legacy_file.is_file() {
            let _ = std::fs::remove_file(&legacy_file);
            let _ = std::fs::remove_dir(&legacy_dir);
        }
    }
}

fn install_one(
    id: &str,
    label: &str,
    slug: &str,
    skill_file: &Path,
    markdown: &str,
) -> SkillActionResult {
    let (existed, up_to_date) = inspect_skill_file(skill_file, markdown);
    if existed && up_to_date {
        return SkillActionResult {
            id: id.to_string(),
            label: label.to_string(),
            slug: slug.to_string(),
            skill_file: skill_file.to_string_lossy().to_string(),
            ok: true,
            status: "up_to_date".into(),
            error: None,
        };
    }
    if let Some(parent) = skill_file.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return SkillActionResult {
            id: id.to_string(),
            label: label.to_string(),
            slug: slug.to_string(),
            skill_file: skill_file.to_string_lossy().to_string(),
            ok: false,
            status: "error".into(),
            error: Some(format!("创建目录失败: {e}")),
        };
    }
    match std::fs::write(skill_file, markdown) {
        Ok(()) => SkillActionResult {
            id: id.to_string(),
            label: label.to_string(),
            slug: slug.to_string(),
            skill_file: skill_file.to_string_lossy().to_string(),
            ok: true,
            status: if existed { "updated" } else { "installed" }.into(),
            error: None,
        },
        Err(e) => SkillActionResult {
            id: id.to_string(),
            label: label.to_string(),
            slug: slug.to_string(),
            skill_file: skill_file.to_string_lossy().to_string(),
            ok: false,
            status: "error".into(),
            error: Some(e.to_string()),
        },
    }
}

pub fn uninstall_moralink_skills(
    agent_ids: Option<&[String]>,
    custom_dir: Option<&Path>,
) -> Vec<SkillActionResult> {
    uninstall_moralink_skills_filtered(agent_ids, custom_dir, None)
}

pub fn uninstall_moralink_skills_filtered(
    agent_ids: Option<&[String]>,
    custom_dir: Option<&Path>,
    only: Option<&str>,
) -> Vec<SkillActionResult> {
    let packs = select_skill_packs(only);

    if let Some(dir) = custom_dir {
        if only.is_none() {
            cleanup_retired_legacy_skills(dir);
        }
        return packs
            .iter()
            .map(|p| {
                let skill_file = dir.join(p.slug).join("SKILL.md");
                uninstall_one("custom", "Custom Directory", p.slug, &skill_file)
            })
            .collect();
    }

    let targets = list_agent_skill_targets();
    let chosen: Vec<AgentSkillTarget> = if let Some(ids) = agent_ids
        && !ids.is_empty()
    {
        let lowered: Vec<String> = ids.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
        targets
            .into_iter()
            .filter(|t| lowered.contains(&t.id))
            .collect()
    } else {
        targets
            .into_iter()
            .filter(|t| t.device_installed || t.ops_installed)
            .collect()
    };

    let mut results = Vec::new();
    for t in chosen {
        let root = Path::new(&t.skills_root);
        if only.is_none() {
            cleanup_retired_legacy_skills(root);
        }
        for p in &packs {
            let skill_file = root.join(p.slug).join("SKILL.md");
            results.push(uninstall_one(&t.id, &t.label, p.slug, &skill_file));
        }
    }
    results
}

fn uninstall_one(id: &str, label: &str, slug: &str, skill_file: &Path) -> SkillActionResult {
    if !skill_file.exists() {
        return SkillActionResult {
            id: id.to_string(),
            label: label.to_string(),
            slug: slug.to_string(),
            skill_file: skill_file.to_string_lossy().to_string(),
            ok: true,
            status: "not_installed".into(),
            error: None,
        };
    }
    match std::fs::remove_file(skill_file) {
        Ok(()) => {
            if let Some(parent) = skill_file.parent() {
                let _ = std::fs::remove_dir(parent);
            }
            SkillActionResult {
                id: id.to_string(),
                label: label.to_string(),
                slug: slug.to_string(),
                skill_file: skill_file.to_string_lossy().to_string(),
                ok: true,
                status: "removed".into(),
                error: None,
            }
        }
        Err(e) => SkillActionResult {
            id: id.to_string(),
            label: label.to_string(),
            slug: slug.to_string(),
            skill_file: skill_file.to_string_lossy().to_string(),
            ok: false,
            status: "error".into(),
            error: Some(e.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_update_cleanup_legacy_and_uninstall_dual_skills() {
        let tmp = std::env::temp_dir().join(format!(
            "moralink_dual_skill_test_{}",
            uuid::Uuid::now_v7().simple()
        ));
        // Seed legacy retired skill dirs (`moralink` & `moraops`)
        for legacy in RETIRED_LEGACY_SLUGS {
            let dir = tmp.join(legacy);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), "legacy").unwrap();
        }

        let res1 = install_moralink_skills(None, Some(&tmp), false);
        assert_eq!(res1.len(), 2);
        assert!(res1.iter().all(|r| r.ok && r.status == "installed"));
        assert!(tmp.join("moralink-device/SKILL.md").is_file());
        assert!(tmp.join("moralink-ops/SKILL.md").is_file());
        // Legacy retired directories should be cleaned automatically
        assert!(!tmp.join("moralink/SKILL.md").exists());
        assert!(!tmp.join("moraops/SKILL.md").exists());

        let res2 = install_moralink_skills(None, Some(&tmp), false);
        assert_eq!(res2.len(), 2);
        assert!(res2.iter().all(|r| r.ok && r.status == "up_to_date"));

        let res_ops_only = uninstall_moralink_skills_filtered(None, Some(&tmp), Some("ops"));
        assert_eq!(res_ops_only.len(), 1);
        assert_eq!(res_ops_only[0].slug, "moralink-ops");
        assert!(!tmp.join("moralink-ops/SKILL.md").exists());
        assert!(tmp.join("moralink-device/SKILL.md").is_file());

        let res3 = uninstall_moralink_skills(None, Some(&tmp));
        assert!(res3.iter().all(|r| r.ok));
        assert!(!tmp.join("moralink-device/SKILL.md").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
