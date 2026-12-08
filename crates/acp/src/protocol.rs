use std::collections::HashMap;

use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::error::AcpError;

use super::types::{
    AcpEvent, AcpMcpServer, AcpMcpTransport, AcpOptionItem, AcpUsage, CachedAgentCapabilities,
};

pub const MAX_TOOL_OUTPUT_CHARS: usize = 16_000;

#[derive(Clone, Debug)]
pub(crate) struct ToolState {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub arguments: Value,
    pub output: String,
    pub started_emitted: bool,
    pub finished: bool,
}

pub(crate) fn emit(events: &Option<mpsc::UnboundedSender<AcpEvent>>, event: AcpEvent) {
    if let Some(tx) = events {
        let _ = tx.send(event);
    }
}

/// Serialize MCP servers according to ACP v1 `session/new` schema:
/// - Stdio MCP servers are baseline-supported by all ACP agents (`name`, `command`, `args`, `env`).
/// - HTTP MCP servers are included when the agent advertises `mcpCapabilities.http = true`.
pub(crate) fn serialize_acp_mcp_servers(servers: &[AcpMcpServer], supports_http: bool) -> Vec<Value> {
    servers
        .iter()
        .filter_map(|server| match &server.transport {
            AcpMcpTransport::Stdio { command, args, env } => {
                let env_arr: Vec<Value> = env
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                Some(json!({
                    "name": server.name,
                    "command": command,
                    "args": args,
                    "env": env_arr,
                }))
            }
            AcpMcpTransport::Http { url, bearer_token } => {
                if !supports_http {
                    return None;
                }
                let mut headers = Vec::new();
                if let Some(token) = bearer_token.as_deref().filter(|t| !t.is_empty()) {
                    headers.push(json!({
                        "name": "Authorization",
                        "value": format!("Bearer {token}"),
                    }));
                }
                Some(json!({
                    "type": "http",
                    "name": server.name,
                    "url": url,
                    "headers": headers,
                }))
            }
        })
        .collect()
}

pub(crate) fn is_server_request(msg: &Value) -> bool {
    msg.get("id").is_some() && msg.get("method").and_then(Value::as_str).is_some()
}

/// Match both numeric JSON-RPC response IDs and stringified numeric IDs (`"1"` for `1`).
pub(crate) fn response_matches_id(msg: &Value, id: u64) -> bool {
    if msg.get("method").is_some() {
        return false;
    }
    match msg.get("id") {
        Some(Value::Number(num)) => num.as_u64() == Some(id),
        Some(Value::String(text)) => text.trim().parse::<u64>().ok() == Some(id),
        _ => false,
    }
}

pub(crate) fn extract_rpc_result(msg: Value, method: &str) -> Result<Value, AcpError> {
    if let Some(error) = msg.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown ACP error");
        let detail = error
            .pointer("/data/message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != message);
        let code = error.get("code").and_then(Value::as_i64);
        let full = match detail {
            Some(detail) => format!("{message}: {detail}"),
            None => message.to_owned(),
        };
        return Err(AcpError::Protocol(match code {
            Some(code) => format!("{method} failed ({code}): {full}"),
            None => format!("{method} failed: {full}"),
        }));
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

pub(crate) fn choose_permission_outcome(options: &[Value], read_only: bool) -> Value {
    if read_only {
        if let Some(reject_id) = options.iter().find_map(|opt| {
            let kind = opt.get("kind").and_then(Value::as_str).unwrap_or("");
            if kind.starts_with("reject") {
                opt.get("optionId").and_then(Value::as_str)
            } else {
                None
            }
        }) {
            return json!({ "outcome": "selected", "optionId": reject_id });
        }
        return json!({ "outcome": "cancelled" });
    }

    let preferred = options
        .iter()
        .find_map(|opt| {
            let kind = opt.get("kind").and_then(Value::as_str).unwrap_or("");
            if matches!(kind, "allow_once" | "allow_always") {
                opt.get("optionId").and_then(Value::as_str)
            } else {
                None
            }
        })
        .or_else(|| {
            options
                .first()
                .and_then(|opt| opt.get("optionId"))
                .and_then(Value::as_str)
        });

    match preferred {
        Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
        None => json!({ "outcome": "cancelled" }),
    }
}

pub(crate) fn parse_session_capabilities(value: &Value) -> CachedAgentCapabilities {
    let mut caps = CachedAgentCapabilities::default();

    if let Some(current) = value
        .pointer("/modes/currentModeId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        caps.current_session_mode = Some(current.to_owned());
        caps.current_mode = Some(current.to_owned());
    }
    if let Some(modes) = value
        .pointer("/modes/availableModes")
        .and_then(Value::as_array)
    {
        for item in modes {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            let opt_item = AcpOptionItem {
                id: id.to_owned(),
                name: name.to_owned(),
            };
            caps.session_modes.push(opt_item.clone());
            caps.modes.push(opt_item);
        }
    }

    if let Some(current) = value
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        caps.current_model = Some(current.to_owned());
    }

    if let Some(options) = value.get("configOptions").and_then(Value::as_array) {
        for opt in options {
            let opt_id = opt.get("id").and_then(Value::as_str).unwrap_or("");
            let category = opt.get("category").and_then(Value::as_str).unwrap_or("");
            if opt_id == "model" || category == "model" {
                if let Some(curr) = opt
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    caps.current_model = Some(curr.to_owned());
                }
                if let Some(choices) = opt.get("options").and_then(Value::as_array) {
                    push_config_options(&mut caps.models, choices);
                }
            } else if opt_id == "mode" || category == "mode" {
                if let Some(curr) = opt
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    caps.current_mode = Some(curr.to_owned());
                }
                if let Some(choices) = opt.get("options").and_then(Value::as_array) {
                    push_config_options(&mut caps.modes, choices);
                }
            } else if opt_id == "permissionMode" || category == "_permission" {
                if !opt_id.is_empty() {
                    caps.permission_config_id = Some(opt_id.to_owned());
                }
                if let Some(curr) = opt
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    caps.current_permission_mode = Some(curr.to_owned());
                }
                if let Some(choices) = opt.get("options").and_then(Value::as_array) {
                    push_config_options(&mut caps.permission_modes, choices);
                    push_config_options(&mut caps.modes, choices);
                }
            }
        }
    }

    if caps.current_session_mode.as_deref() == Some("plan") {
        caps.current_mode = Some("plan".to_owned());
    } else if let Some(perm) = caps.current_permission_mode.as_ref() {
        if perm != "default" || caps.current_session_mode.is_none() {
            caps.current_mode = Some(perm.clone());
        }
    }

    if caps.models.is_empty() {
        if let Some(models) = value
            .pointer("/models/availableModels")
            .and_then(Value::as_array)
        {
            for item in models {
                let Some(id) = item
                    .get("modelId")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                if !caps.models.iter().any(|m| m.id == id) {
                    caps.models.push(AcpOptionItem {
                        id: id.to_owned(),
                        name: name.to_owned(),
                    });
                }
            }
        }
    }

    caps
}

fn push_config_options(target: &mut Vec<AcpOptionItem>, choices: &[Value]) {
    for choice in choices {
        if let Some(nested) = choice.get("options").and_then(Value::as_array) {
            push_config_options(target, nested);
            continue;
        }
        let Some(id) = choice
            .get("value")
            .or_else(|| choice.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = choice
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        if !target.iter().any(|existing| existing.id == id) {
            target.push(AcpOptionItem {
                id: id.to_owned(),
                name: name.to_owned(),
            });
        }
    }
}

pub(crate) fn handle_session_update(
    update: &Value,
    content: &mut String,
    thinking: &mut String,
    tools: &mut HashMap<String, ToolState>,
    usage: &mut Option<AcpUsage>,
    events: &Option<mpsc::UnboundedSender<AcpEvent>>,
) {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");

    match kind {
        "agent_message_chunk" => {
            if let Some(text) = extract_chunk_text(update) {
                if is_codex_metadata_warning(&text) {
                    tracing::debug!(warning = %text, "ignoring codex-acp metadata warning");
                } else {
                    content.push_str(&text);
                    emit(events, AcpEvent::AnswerDelta(text));
                }
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = extract_chunk_text(update) {
                thinking.push_str(&text);
                emit(events, AcpEvent::ThinkingDelta(text));
            }
        }
        "usage_update" => {
            let used = update.get("used").and_then(Value::as_u64).map(|v| v as u32);
            let size = update.get("size").and_then(Value::as_u64).map(|v| v as u32);
            if used.is_some() || size.is_some() {
                *usage = Some(AcpUsage {
                    used_tokens: used,
                    context_size: size,
                });
            }
        }
        "tool_call" | "tool_call_update" => {
            let Some(call_id) = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                return;
            };
            let entry = tools
                .entry(call_id.to_owned())
                .or_insert_with(|| ToolState {
                    id: call_id.to_owned(),
                    name: "acp_tool".to_owned(),
                    detail: String::new(),
                    arguments: json!({}),
                    output: String::new(),
                    started_emitted: false,
                    finished: false,
                });

            if let Some(title) = update
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                entry.detail = title.to_owned();
            }
            if let Some(name) = update
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| update.get("kind").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                entry.name = name.to_owned();
            } else if entry.name == "acp_tool" && !entry.detail.is_empty() {
                entry.name = entry.detail.clone();
            }
            if let Some(raw_input) = update.get("rawInput").filter(|v| !v.is_null()) {
                entry.arguments = raw_input.clone();
            }
            let output = extract_tool_output(update);
            if !output.is_empty() {
                entry.output = output;
            }

            if !entry.started_emitted {
                entry.started_emitted = true;
                emit(
                    events,
                    AcpEvent::ToolStarted {
                        call_id: entry.id.clone(),
                        name: entry.name.clone(),
                        detail: entry.detail.clone(),
                        arguments: entry.arguments.clone(),
                    },
                );
            }

            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            if matches!(status, "completed" | "failed") && !entry.finished {
                entry.finished = true;
                emit(
                    events,
                    AcpEvent::ToolFinished {
                        call_id: entry.id.clone(),
                        name: entry.name.clone(),
                        detail: entry.detail.clone(),
                        output: entry.output.clone(),
                        ok: status == "completed",
                    },
                );
            }
        }
        _ => {}
    }
}

fn extract_chunk_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) == Some("text") {
        let text = content.get("text").and_then(Value::as_str)?;
        if !text.is_empty() {
            return Some(text.to_owned());
        }
    }
    None
}

fn is_codex_metadata_warning(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with("Model metadata for `")
        && trimmed.contains("not found. Defaulting to fallback metadata")
}

fn extract_tool_output(update: &Value) -> String {
    let mut text = String::new();
    if let Some(items) = update.get("content").and_then(Value::as_array) {
        for item in items {
            let piece = match item.get("type").and_then(Value::as_str).unwrap_or("") {
                "content" => item
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                "diff" => item
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|path| format!("diff {path}")),
                "terminal" => Some("terminal".to_owned()),
                _ => None,
            };
            if let Some(piece) = piece.filter(|p| !p.trim().is_empty()) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&piece);
            }
        }
    }
    if text.is_empty() {
        if let Some(raw_output) = update.get("rawOutput").filter(|v| !v.is_null()) {
            text = match raw_output {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
        }
    }
    truncate_chars(text, MAX_TOOL_OUTPUT_CHARS)
}

pub(crate) fn truncate_chars(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}
