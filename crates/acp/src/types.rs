use std::{
    collections::HashMap,
    path::PathBuf,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpTransport {
    /// Standard Agent Client Protocol JSON-RPC 2.0 over stdio.
    #[default]
    AcpStdio,
    /// Native Claude Code CLI (`claude --print --output-format stream-json`).
    ClaudeStreamJson,
    /// Native OpenAI Codex CLI (`codex exec --json`).
    CodexExecJson,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpOptionItem {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgentInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub transport: AcpTransport,
    /// Discovery origin: `"builtin"`, `"zed_registry"`, `"path_scan"`, or `"custom_config"`.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command_preview: String,
    #[serde(default)]
    pub probed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<AcpOptionItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<AcpOptionItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CachedAgentCapabilities {
    pub modes: Vec<AcpOptionItem>,
    pub session_modes: Vec<AcpOptionItem>,
    pub permission_config_id: Option<String>,
    pub permission_modes: Vec<AcpOptionItem>,
    pub models: Vec<AcpOptionItem>,
    pub current_mode: Option<String>,
    pub current_session_mode: Option<String>,
    pub current_permission_mode: Option<String>,
    pub current_model: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AcpAgentSpec {
    pub id: String,
    pub name: String,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub handshake_timeout: Duration,
    pub default_modes: Vec<AcpOptionItem>,
    pub transport: AcpTransport,
    pub source: String,
}

impl AcpAgentSpec {
    pub fn info(&self) -> AcpAgentInfo {
        let available = self.program.as_ref().is_some_and(|path| path.is_file());
        let binary_path = self
            .program
            .as_ref()
            .filter(|path| path.is_file())
            .map(|p| p.to_string_lossy().to_string());
        let command_preview = self.format_command_preview();
        AcpAgentInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            available,
            transport: self.transport,
            source: self.source.clone(),
            binary_path,
            command_preview,
            probed: false,
            modes: self.default_modes.clone(),
            models: Vec::new(),
            current_mode: None,
            current_model: None,
        }
    }

    fn format_command_preview(&self) -> String {
        let bin = self
            .program
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or(&self.id);
        match self.transport {
            AcpTransport::ClaudeStreamJson => {
                format!("{bin} --print --output-format stream-json")
            }
            AcpTransport::CodexExecJson => format!("{bin} exec --json"),
            AcpTransport::AcpStdio => {
                if self.args.is_empty() {
                    bin.to_string()
                } else {
                    format!("{bin} {}", self.args.join(" "))
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AcpPromptBlock {
    Text(String),
    Image {
        mime_type: String,
        data_base64: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AcpMcpTransport {
    Http {
        url: String,
        bearer_token: Option<String>,
    },
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpMcpServer {
    pub name: String,
    pub transport: AcpMcpTransport,
}

impl AcpMcpServer {
    pub fn http(
        name: impl Into<String>,
        url: impl Into<String>,
        bearer_token: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            transport: AcpMcpTransport::Http {
                url: url.into(),
                bearer_token,
            },
        }
    }

    pub fn stdio(
        name: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            name: name.into(),
            transport: AcpMcpTransport::Stdio {
                command: command.into(),
                args,
                env,
            },
        }
    }

    pub fn http_endpoint(&self) -> Option<(&str, Option<&str>)> {
        match &self.transport {
            AcpMcpTransport::Http { url, bearer_token } => {
                Some((url.as_str(), bearer_token.as_deref()))
            }
            AcpMcpTransport::Stdio { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpUsage {
    pub used_tokens: Option<u32>,
    pub context_size: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AcpEvent {
    ThinkingDelta(String),
    AnswerDelta(String),
    ToolStarted {
        call_id: String,
        name: String,
        detail: String,
        arguments: Value,
    },
    ToolFinished {
        call_id: String,
        name: String,
        detail: String,
        output: String,
        ok: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcpTurnRequest {
    pub agent_id: String,
    pub window_id: String,
    pub acp_agent: String,
    pub cwd: PathBuf,
    pub prompt: String,
    /// Full bootstrap/rehydration prompt sent automatically whenever a brand-new external ACP
    /// session is created (first turn, post-rollover, or after `session/load` fallback).
    /// Resumed sessions receive only the lean incremental `prompt`.
    #[serde(default)]
    pub bootstrap_prompt: Option<String>,
    #[serde(default)]
    pub images: Vec<AcpPromptBlock>,
    #[serde(default)]
    pub existing_session_id: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub acp_mode: Option<String>,
    #[serde(default)]
    pub acp_model: Option<String>,
    #[serde(default)]
    pub mcp_servers: Vec<AcpMcpServer>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcpTurnOutcome {
    pub session_id: String,
    pub content: String,
    #[serde(default)]
    pub thinking: String,
    #[serde(default)]
    pub stop_reason: String,
    #[serde(default)]
    pub reused_session: bool,
    #[serde(default)]
    pub usage: Option<AcpUsage>,
    #[serde(default)]
    pub current_mode: Option<String>,
    #[serde(default)]
    pub current_model: Option<String>,
}
