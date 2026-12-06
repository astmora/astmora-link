use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
};

use crate::{
    cancel::wait_cancel,
    error::AcpError,
};

use super::{
    protocol::{emit, truncate_chars, MAX_TOOL_OUTPUT_CHARS},
    types::{
        AcpAgentSpec, AcpEvent, AcpMcpServer, AcpMcpTransport, AcpOptionItem, AcpTurnOutcome,
        AcpTurnRequest, AcpUsage, CachedAgentCapabilities,
    },
};

/// Native Claude Code CLI transport (`claude --print --verbose --output-format stream-json`).
/// Feeds prompt text over stdin so arbitrarily long prompts never hit Linux `E2BIG` argv limits.
pub(crate) async fn run_claude_stream_json_turn(
    program: &Path,
    spec: &AcpAgentSpec,
    request: &AcpTurnRequest,
    events: Option<mpsc::UnboundedSender<AcpEvent>>,
    mut cancel: Option<&mut watch::Receiver<bool>>,
) -> Result<AcpTurnOutcome, AcpError> {
    let mut cmd = crate::spawn_command(program);
    cmd.arg("--print")
        .arg("--verbose")
        .arg("--output-format")
        .arg("stream-json")
        .arg("--include-partial-messages")
        .args(&spec.args)
        .current_dir(&request.cwd)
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

    let reused_session = request
        .existing_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    if let Some(sid) = reused_session {
        cmd.arg("--resume").arg(sid);
    }

    let effective_mode = if request.read_only {
        Some("plan")
    } else {
        request
            .acp_mode
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| match m {
                "read-only" => "plan",
                "auto" => "acceptEdits",
                "full-access" | "full_access" | "yolo" => "bypassPermissions",
                other => other,
            })
            .or(Some("bypassPermissions"))
    };
    if let Some(mode) = effective_mode {
        cmd.arg("--permission-mode").arg(mode);
    }

    if let Some(model) = request
        .acp_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        cmd.arg("--model").arg(model);
    }

    if !request.mcp_servers.is_empty() {
        let mut servers_map = serde_json::Map::new();
        for server in &request.mcp_servers {
            match &server.transport {
                AcpMcpTransport::Http { url, bearer_token } => {
                    let mut headers = serde_json::Map::new();
                    if let Some(token) = bearer_token.as_deref().filter(|t| !t.is_empty()) {
                        headers.insert("Authorization".into(), json!(format!("Bearer {token}")));
                    }
                    servers_map.insert(
                        server.name.clone(),
                        json!({
                            "type": "http",
                            "url": url,
                            "headers": headers,
                        }),
                    );
                }
                AcpMcpTransport::Stdio { command, args, env } => {
                    let env_map: serde_json::Map<String, Value> = env
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect();
                    servers_map.insert(
                        server.name.clone(),
                        json!({
                            "command": command,
                            "args": args,
                            "env": env_map,
                        }),
                    );
                }
            }
        }
        let mcp_json = json!({ "mcpServers": servers_map }).to_string();
        cmd.arg("--mcp-config").arg(mcp_json);
    }

    let mut child = cmd.spawn().map_err(|error| {
        AcpError::Process(format!("failed to spawn {}: {error}", program.display()))
    })?;

    // Deliver prompt via stdin and close EOF cleanly to prevent argv E2BIG on large contexts.
    // Fresh sessions use `bootstrap_prompt` when provided; `--resume` sessions use incremental `prompt`.
    if let Some(mut stdin) = child.stdin.take() {
        let effective_prompt = if reused_session.is_some() {
            request.prompt.clone()
        } else {
            request
                .bootstrap_prompt
                .clone()
                .unwrap_or_else(|| request.prompt.clone())
        };
        let prompt_bytes = effective_prompt.into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&prompt_bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AcpError::Process("claude stdout unavailable".into()))?;
    let stderr_buf = Arc::new(StdMutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let sink = stderr_buf.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() < 4096 {
                    if !guard.is_empty() {
                        guard.push('\n');
                    }
                    guard.push_str(line.trim());
                }
            }
        });
    }

    let mut lines = BufReader::new(stdout).lines();
    let mut session_id = reused_session.unwrap_or("").to_owned();
    let mut discovered_model: Option<String> = None;
    let mut content = String::new();
    let mut thinking = String::new();
    let mut streamed_text = false;
    let mut active_tools: HashMap<String, (String, String)> = HashMap::new();
    let mut usage: Option<AcpUsage> = None;
    let mut stop_reason = "end_turn".to_owned();
    let mut error_text: Option<String> = None;

    loop {
        let next = if let Some(rx) = cancel.as_deref_mut() {
            if *rx.borrow() {
                let _ = child.start_kill();
                return Err(AcpError::Stopped);
            }
            tokio::select! {
                biased;
                () = wait_cancel(rx) => {
                    let _ = child.start_kill();
                    return Err(AcpError::Stopped);
                }
                line = lines.next_line() => line,
            }
        } else {
            lines.next_line().await
        };

        let line = match next {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                return Err(AcpError::Process(format!(
                    "claude stdout read failed: {error}"
                )));
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(sid) = msg
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            session_id = sid.to_owned();
        }
        match msg.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => {
                if msg.get("subtype").and_then(Value::as_str) == Some("init") {
                    if let Some(m) = msg
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        discovered_model = Some(m.to_owned());
                    }
                }
            }
            "stream_event" => {
                if let Some(delta) = msg.pointer("/event/delta") {
                    match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    streamed_text = true;
                                    content.push_str(text);
                                    emit(&events, AcpEvent::AnswerDelta(text.to_owned()));
                                }
                            }
                        }
                        "thinking_delta" => {
                            if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    thinking.push_str(text);
                                    emit(&events, AcpEvent::ThinkingDelta(text.to_owned()));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "assistant" => {
                if let Some(blocks) = msg.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str).unwrap_or("") {
                            "text" if !streamed_text => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        content.push_str(text);
                                        emit(&events, AcpEvent::AnswerDelta(text.to_owned()));
                                    }
                                }
                            }
                            "tool_use" => {
                                let call_id = block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_owned();
                                let args = block.get("input").cloned().unwrap_or_else(|| json!({}));
                                if !call_id.is_empty() && !active_tools.contains_key(&call_id) {
                                    active_tools
                                        .insert(call_id.clone(), (name.clone(), name.clone()));
                                    emit(
                                        &events,
                                        AcpEvent::ToolStarted {
                                            call_id,
                                            name: name.clone(),
                                            detail: name,
                                            arguments: args,
                                        },
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                if let Some(blocks) = msg.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let call_id = block
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let is_err = block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let out_text = match block.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(other) => other.to_string(),
                                None => String::new(),
                            };
                            if let Some((name, detail)) = active_tools.remove(&call_id) {
                                emit(
                                    &events,
                                    AcpEvent::ToolFinished {
                                        call_id,
                                        name,
                                        detail,
                                        output: truncate_chars(out_text, MAX_TOOL_OUTPUT_CHARS),
                                        ok: !is_err,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            "result" => {
                if msg.get("is_error").and_then(Value::as_bool) == Some(true) {
                    error_text = msg
                        .get("result")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| Some("Claude execution returned an error".to_owned()));
                } else if content.trim().is_empty() {
                    if let Some(text) = msg.get("result").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            content = text.to_owned();
                            emit(&events, AcpEvent::AnswerDelta(content.clone()));
                        }
                    }
                }
                if let Some(sub) = msg.get("subtype").and_then(Value::as_str) {
                    stop_reason = sub.to_owned();
                }
                if let Some(u) = msg.get("usage") {
                    let input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let cache_read = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let output = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let total = input + cache_read + output;
                    if total > 0 {
                        usage = Some(AcpUsage {
                            used_tokens: Some(total as u32),
                            context_size: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    for (call_id, (name, detail)) in active_tools.drain() {
        emit(
            &events,
            AcpEvent::ToolFinished {
                call_id,
                name,
                detail,
                output: String::new(),
                ok: true,
            },
        );
    }

    let status = child
        .wait()
        .await
        .map_err(|error| AcpError::Process(format!("claude wait failed: {error}")))?;
    if let Some(err) = error_text {
        return Err(AcpError::Protocol(err));
    }
    if !status.success() && content.trim().is_empty() {
        let stderr_text = stderr_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
        return Err(AcpError::Process(if stderr_text.is_empty() {
            format!("claude exited with status {status}")
        } else {
            format!("claude exited with status {status}: {stderr_text}")
        }));
    }

    Ok(AcpTurnOutcome {
        session_id,
        content,
        thinking,
        stop_reason,
        reused_session: reused_session.is_some(),
        usage,
        current_mode: effective_mode.map(str::to_owned),
        current_model: request.acp_model.clone().or(discovered_model),
    })
}

pub(crate) fn discover_claude_cli_capabilities() -> CachedAgentCapabilities {
    let mut caps = CachedAgentCapabilities::default();
    let mut configured_model: Option<String> = None;
    if let Some(home) = crate::catalog::home_dir() {
        if let Ok(raw) = std::fs::read_to_string(home.join(".claude/settings.json")) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                if let Some(m) = parsed
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    configured_model = Some(m.to_owned());
                }
            }
        }
    }
    if let Some(ref model) = configured_model {
        caps.current_model = Some(model.clone());
        caps.models.push(AcpOptionItem {
            id: model.clone(),
            name: model.clone(),
        });
    }
    for (id, name) in [
        ("sonnet", "Claude Sonnet"),
        ("opus", "Claude Opus"),
        ("haiku", "Claude Haiku"),
    ] {
        if !caps.models.iter().any(|item| item.id == id) {
            caps.models.push(AcpOptionItem {
                id: id.to_owned(),
                name: name.to_owned(),
            });
        }
    }
    caps
}
