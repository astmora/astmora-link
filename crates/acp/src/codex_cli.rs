use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
};

use crate::{cancel::wait_cancel, error::AcpError, spawn_command};

use super::{
    protocol::{emit, truncate_chars, MAX_TOOL_OUTPUT_CHARS},
    types::{
        AcpAgentSpec, AcpEvent, AcpMcpServer, AcpOptionItem, AcpTurnOutcome, AcpTurnRequest,
        AcpUsage, CachedAgentCapabilities,
    },
};

/// Native OpenAI Codex CLI transport (`codex exec --json` / `codex exec resume --json`).
/// Feeds prompt text over stdin so arbitrarily long prompts never hit OS argv length limits.
pub(crate) async fn run_codex_exec_json_turn(
    program: &Path,
    spec: &AcpAgentSpec,
    request: &AcpTurnRequest,
    events: Option<mpsc::UnboundedSender<AcpEvent>>,
    mut cancel: Option<&mut watch::Receiver<bool>>,
) -> Result<AcpTurnOutcome, AcpError> {
    let mut cmd = spawn_command(program);
    cmd.arg("exec");

    let reused_session = request
        .existing_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());

    let effective_mode = if request.read_only {
        Some("read-only")
    } else {
        request
            .acp_mode
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
    };

    if reused_session.is_some() {
        cmd.arg("resume");
    }

    cmd.arg("--json").arg("--skip-git-repo-check");

    if reused_session.is_none() {
        cmd.arg("-C").arg(&request.cwd);
        match effective_mode {
            Some("read-only" | "plan") => {
                cmd.arg("-s").arg("read-only");
            }
            Some("full-access" | "full_access" | "danger-full-access" | "yolo") => {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
            _ => {
                cmd.arg("-s").arg("workspace-write");
            }
        }
    } else if matches!(
        effective_mode,
        Some("full-access" | "full_access" | "danger-full-access" | "yolo")
    ) {
        cmd.arg("--dangerously-bypass-approvals-and-sandbox");
    }

    if let Some(model) = request
        .acp_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"))
    {
        cmd.arg("-m").arg(model);
    }

    for arg in &spec.args {
        cmd.arg(arg);
    }

    if let Some(sid) = reused_session {
        cmd.arg(sid);
    }
    cmd.arg("-");

    cmd.current_dir(&request.cwd)
        .env("NO_BROWSER", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    if let Some((url, token)) = request
        .mcp_servers
        .iter()
        .find_map(AcpMcpServer::http_endpoint)
    {
        cmd.env("ASTMORA_MCP_BRIDGE_URL", url);
        if let Some(token) = token {
            cmd.env("ASTMORA_MCP_BRIDGE_TOKEN", token);
        }
    }

    let mut child = cmd.spawn().map_err(|error| {
        AcpError::Process(format!("failed to spawn {}: {error}", program.display()))
    })?;

    let prompt_text = if reused_session.is_some() {
        request.prompt.clone()
    } else {
        request
            .bootstrap_prompt
            .clone()
            .unwrap_or_else(|| request.prompt.clone())
    };
    if let Some(mut stdin) = child.stdin.take() {
        tokio::spawn(async move {
            let _ = stdin.write_all(prompt_text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AcpError::Process("codex exec stdout unavailable".into()))?;
    let stderr_buf = Arc::new(StdMutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let sink = stderr_buf.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.len() < 4096 {
                        if !guard.is_empty() {
                            guard.push('\n');
                        }
                        guard.push_str(trimmed);
                    }
                }
            }
        });
    }

    let mut lines = BufReader::new(stdout).lines();
    let mut session_id = reused_session.map(ToOwned::to_owned).unwrap_or_default();
    let mut content = String::new();
    let mut thinking = String::new();
    let mut usage: Option<AcpUsage> = None;
    let mut turn_error: Option<String> = None;

    loop {
        let next = match cancel.as_deref_mut() {
            Some(rx) => tokio::select! {
                biased;
                () = wait_cancel(rx) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(AcpError::Stopped);
                }
                line = lines.next_line() => line,
            },
            None => lines.next_line().await,
        };

        let line = match next {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(err) => {
                let _ = child.kill().await;
                return Err(AcpError::Process(format!("read codex stdout failed: {err}")));
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "thread.started" => {
                if let Some(tid) = value
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    session_id = tid.to_owned();
                }
            }
            "item.started" => {
                if let Some(item) = value.get("item") {
                    handle_item_started(item, &events);
                }
            }
            "item.completed" => {
                if let Some(item) = value.get("item") {
                    handle_item_completed(item, &mut content, &mut thinking, &events);
                }
            }
            "turn.completed" => {
                if let Some(u) = value.get("usage") {
                    let input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let output = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let total = input.saturating_add(output);
                    if total > 0 {
                        usage = Some(AcpUsage {
                            used_tokens: Some(total.min(u32::MAX as u64) as u32),
                            context_size: None,
                        });
                    }
                }
            }
            "turn.failed" => {
                let msg = value
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("codex turn failed");
                turn_error = Some(msg.to_owned());
            }
            "error" => {
                if let Some(msg) = value.get("message").and_then(Value::as_str) {
                    turn_error = Some(msg.to_owned());
                }
            }
            _ => {}
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| AcpError::Process(format!("wait codex failed: {e}")))?;

    if let Some(err) = turn_error {
        return Err(AcpError::Process(err));
    }
    if !status.success() && content.is_empty() {
        let stderr = stderr_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let detail = if stderr.is_empty() {
            format!("codex exited with status {status}")
        } else {
            stderr
        };
        return Err(AcpError::Process(detail));
    }

    Ok(AcpTurnOutcome {
        session_id,
        content,
        thinking,
        stop_reason: "end_turn".into(),
        reused_session: reused_session.is_some(),
        usage,
        current_mode: effective_mode.map(ToOwned::to_owned),
        current_model: request.acp_model.clone(),
    })
}

fn handle_item_started(item: &Value, events: &Option<mpsc::UnboundedSender<AcpEvent>>) {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("codex-tool")
        .to_owned();
    match kind {
        "command_execution" => {
            let command = item
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            emit(
                events,
                AcpEvent::ToolStarted {
                    call_id: id,
                    name: "bash".into(),
                    detail: command.clone(),
                    arguments: json!({ "command": command }),
                },
            );
        }
        "mcp_tool_call" => {
            let name = item
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("mcp_tool")
                .to_owned();
            let args = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
            emit(
                events,
                AcpEvent::ToolStarted {
                    call_id: id,
                    name: name.clone(),
                    detail: name,
                    arguments: args,
                },
            );
        }
        "file_change" => {
            emit(
                events,
                AcpEvent::ToolStarted {
                    call_id: id,
                    name: "edit".into(),
                    detail: "file_change".into(),
                    arguments: item.get("changes").cloned().unwrap_or_else(|| json!([])),
                },
            );
        }
        _ => {}
    }
}

fn handle_item_completed(
    item: &Value,
    content: &mut String,
    thinking: &mut String,
    events: &Option<mpsc::UnboundedSender<AcpEvent>>,
) {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("codex-tool")
        .to_owned();
    match kind {
        "agent_message" => {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    if !content.is_empty() {
                        content.push('\n');
                        emit(events, AcpEvent::AnswerDelta("\n".into()));
                    }
                    content.push_str(text);
                    emit(events, AcpEvent::AnswerDelta(text.to_owned()));
                }
            }
        }
        "reasoning" => {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    if !thinking.is_empty() {
                        thinking.push('\n');
                        emit(events, AcpEvent::ThinkingDelta("\n".into()));
                    }
                    thinking.push_str(text);
                    emit(events, AcpEvent::ThinkingDelta(text.to_owned()));
                }
            }
        }
        "command_execution" => {
            let command = item
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let output = item
                .get("aggregated_output")
                .and_then(Value::as_str)
                .unwrap_or("");
            let exit_code = item.get("exit_code").and_then(Value::as_i64).unwrap_or(0);
            emit(
                events,
                AcpEvent::ToolFinished {
                    call_id: id,
                    name: "bash".into(),
                    detail: command,
                    output: truncate_chars(output.to_owned(), MAX_TOOL_OUTPUT_CHARS),
                    ok: exit_code == 0,
                },
            );
        }
        "mcp_tool_call" => {
            let name = item
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("mcp_tool")
                .to_owned();
            let ok = item.get("error").is_none()
                && item.get("status").and_then(Value::as_str) != Some("failed");
            let output = item
                .get("result")
                .or_else(|| item.get("error"))
                .map(|v| v.to_string())
                .unwrap_or_default();
            emit(
                events,
                AcpEvent::ToolFinished {
                    call_id: id,
                    name: name.clone(),
                    detail: name,
                    output: truncate_chars(output, MAX_TOOL_OUTPUT_CHARS),
                    ok,
                },
            );
        }
        "file_change" => {
            let ok = item.get("status").and_then(Value::as_str) != Some("failed");
            let output = item
                .get("changes")
                .map(|v| v.to_string())
                .unwrap_or_default();
            emit(
                events,
                AcpEvent::ToolFinished {
                    call_id: id,
                    name: "edit".into(),
                    detail: "file_change".into(),
                    output: truncate_chars(output, MAX_TOOL_OUTPUT_CHARS),
                    ok,
                },
            );
        }
        _ => {}
    }
}

pub(crate) fn discover_codex_cli_capabilities() -> CachedAgentCapabilities {
    let codex_home = resolve_codex_home();
    discover_codex_cli_capabilities_from(codex_home.as_deref())
}

fn resolve_codex_home() -> Option<std::path::PathBuf> {
    if let Some(raw) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(raw));
    }
    super::catalog::home_dir().map(|h| h.join(".codex"))
}

pub(crate) fn discover_codex_cli_capabilities_from(
    codex_home: Option<&Path>,
) -> CachedAgentCapabilities {
    let mut current_model: Option<String> = None;
    let mut explicit_catalog_path: Option<std::path::PathBuf> = None;

    if let Some(dir) = codex_home {
        if let Ok(raw) = std::fs::read_to_string(dir.join("config.toml")) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                // Only inspect top-level keys before the first [section] header.
                if trimmed.starts_with('[') {
                    break;
                }
                let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                    continue;
                };
                let key = raw_key.trim();
                let val = strip_toml_string(raw_val);
                if val.is_empty() {
                    continue;
                }
                if key == "model" {
                    current_model = Some(val);
                } else if key == "model_catalog_json" {
                    let p = std::path::PathBuf::from(&val);
                    explicit_catalog_path = Some(if p.is_absolute() { p } else { dir.join(p) });
                }
            }
        }
    }

    let mut models: Vec<AcpOptionItem> = Vec::new();
    if let Some(explicit) = explicit_catalog_path.as_deref() {
        models = load_codex_models_from_json(explicit);
    }
    if models.is_empty() {
        if let Some(dir) = codex_home {
            for filename in ["models.json", "models_cache.json", "model_catalog.json"] {
                let loaded = load_codex_models_from_json(&dir.join(filename));
                if !loaded.is_empty() {
                    models = loaded;
                    break;
                }
            }
        }
    }

    if let Some(ref cur) = current_model {
        if !models.iter().any(|m| m.id == *cur) {
            models.insert(
                0,
                AcpOptionItem {
                    id: cur.clone(),
                    name: cur.clone(),
                },
            );
        }
    }

    CachedAgentCapabilities {
        modes: vec![
            AcpOptionItem {
                id: "read-only".into(),
                name: "只读".into(),
            },
            AcpOptionItem {
                id: "auto".into(),
                name: "默认".into(),
            },
            AcpOptionItem {
                id: "full-access".into(),
                name: "完全访问".into(),
            },
        ],
        models,
        current_mode: Some("auto".into()),
        current_model,
        ..CachedAgentCapabilities::default()
    }
}

fn strip_toml_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].trim().to_owned();
        }
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            return rest[..end].trim().to_owned();
        }
    }
    trimmed
        .split('#')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_owned()
}

fn load_codex_models_from_json(path: &Path) -> Vec<AcpOptionItem> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(arr) = value.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let visibility = item
            .get("visibility")
            .and_then(Value::as_str)
            .unwrap_or("list");
        if visibility.eq_ignore_ascii_case("hide") {
            continue;
        }
        let Some(slug) = item
            .get("slug")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if out.iter().any(|existing: &AcpOptionItem| existing.id == slug) {
            continue;
        }
        let name = item
            .get("display_name")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(slug);
        out.push(AcpOptionItem {
            id: slug.to_owned(),
            name: name.to_owned(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_real_codex_models_without_confusing_model_provider() {
        let dir = std::env::temp_dir().join(format!(
            "moralink-codex-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "model_provider = \"custom\"\nmodel = \"MiniMax-M3.1-Flash\"\n[model_providers.custom]\nmodel = \"ignored-section-model\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("models.json"),
            r#"{"models":[
                {"slug":"gpt-6-astra","display_name":"GPT-6 Astra","visibility":"list"},
                {"slug":"hidden-one","display_name":"Hidden","visibility":"hide"},
                {"slug":"glm-5.3","display_name":"glm-5.3","visibility":"list"}
            ]}"#,
        )
        .unwrap();

        let caps = discover_codex_cli_capabilities_from(Some(&dir));
        assert_eq!(caps.current_model.as_deref(), Some("MiniMax-M3.1-Flash"));
        let ids: Vec<&str> = caps.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["MiniMax-M3.1-Flash", "gpt-6-astra", "glm-5.3"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
