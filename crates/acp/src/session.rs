use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
    sync::{mpsc, watch},
};

use crate::{
    cancel::wait_cancel,
    error::AcpError,
};

use super::{
    protocol::{
        choose_permission_outcome, emit, extract_rpc_result, handle_session_update,
        is_server_request, parse_session_capabilities, response_matches_id,
        serialize_acp_mcp_servers, ToolState,
    },
    terminal::{HostedTerminal, DEFAULT_TERMINAL_OUTPUT_LIMIT},
    types::{
        AcpEvent, AcpMcpServer, AcpOptionItem, AcpPromptBlock, AcpUsage, CachedAgentCapabilities,
    },
};

const ACP_PROTOCOL_VERSION: u16 = 1;
const CANCEL_GRACE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) struct LiveAcpSession {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    pub session_id: String,
    pub cwd: PathBuf,
    pub read_only: bool,
    pub mcp_servers: Vec<AcpMcpServer>,
    pub supports_image: bool,
    supports_mcp_http: bool,
    supports_close: bool,
    pub loaded_existing: bool,
    pub clean_cancel: bool,
    pub current_mode: Option<String>,
    pub current_session_mode: Option<String>,
    pub current_permission_mode: Option<String>,
    pub current_model: Option<String>,
    pub discovered_caps: CachedAgentCapabilities,
    terminals: HashMap<String, HostedTerminal>,
    next_terminal_id: u64,
    pub last_used: Instant,
}

impl LiveAcpSession {
    #[allow(clippy::too_many_arguments)]
    pub async fn open(
        program: &Path,
        args: &[String],
        env: &HashMap<String, String>,
        handshake_timeout: Duration,
        cwd: &Path,
        existing_session_id: Option<&str>,
        read_only: bool,
        mcp_servers: &[AcpMcpServer],
        mut cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Self, AcpError> {
        let mut command = crate::spawn_command(program);
        command
            .args(args)
            .current_dir(cwd)
            .env("NO_BROWSER", "true")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in env {
            command.env(k, v);
        }
        if let Some((url, token)) = mcp_servers.iter().find_map(AcpMcpServer::http_endpoint) {
            command.env("ASTMORA_MCP_BRIDGE_URL", url);
            if let Some(token) = token {
                command.env("ASTMORA_MCP_BRIDGE_TOKEN", token);
            }
        }

        let mut child = command.spawn().map_err(|error| {
            AcpError::Process(format!("failed to spawn {}: {error}", program.display()))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Process("acp child stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Process("acp child stdout unavailable".into()))?;
        let stderr_buf = Arc::new(StdMutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let bin_name = program
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("acp")
                .to_owned();
            let sink = stderr_buf.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        tracing::debug!(acp = %bin_name, stderr = %trimmed, "acp stderr");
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

        let mut live = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            next_id: 1,
            session_id: String::new(),
            cwd: cwd.to_path_buf(),
            read_only,
            mcp_servers: mcp_servers.to_vec(),
            supports_image: false,
            supports_mcp_http: false,
            supports_close: false,
            loaded_existing: false,
            clean_cancel: false,
            current_mode: None,
            current_session_mode: None,
            current_permission_mode: None,
            current_model: None,
            discovered_caps: CachedAgentCapabilities::default(),
            terminals: HashMap::new(),
            next_terminal_id: 1,
            last_used: Instant::now(),
        };

        let init = tokio::time::timeout(
            handshake_timeout,
            live.rpc_call(
                "initialize",
                json!({
                    "protocolVersion": ACP_PROTOCOL_VERSION,
                    "clientCapabilities": {
                        "fs": {
                            "readTextFile": false,
                            "writeTextFile": false,
                        },
                        "terminal": true,
                    },
                    "clientInfo": {
                        "name": "moralink",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
                cancel.as_deref_mut(),
            ),
        )
        .await
        .map_err(|_| {
            let stderr_snip = stderr_buf
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !stderr_snip.is_empty() {
                tracing::warn!(stage = "initialize", stderr = %stderr_snip, "acp handshake timed out");
            }
            AcpError::Timeout
        })??;

        let negotiated = init
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .unwrap_or(ACP_PROTOCOL_VERSION as u64);
        if negotiated != ACP_PROTOCOL_VERSION as u64 {
            return Err(AcpError::Protocol(format!(
                "unsupported ACP protocolVersion {negotiated}"
            )));
        }

        live.absorb_init_metadata(&init);

        let supports_load = init
            .pointer("/agentCapabilities/loadSession")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let supports_resume = init
            .pointer("/agentCapabilities/sessionCapabilities/resume")
            .is_some();
        live.supports_image = init
            .pointer("/agentCapabilities/promptCapabilities/image")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        live.supports_mcp_http = init
            .pointer("/agentCapabilities/mcpCapabilities/http")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        live.supports_close = init
            .pointer("/agentCapabilities/sessionCapabilities/close")
            .is_some();

        let mcp_json = serialize_acp_mcp_servers(mcp_servers, live.supports_mcp_http);

        let existing = existing_session_id
            .map(str::trim)
            .filter(|id| !id.is_empty());

        if let Some(saved_id) = existing {
            if supports_resume {
                let resume_result = tokio::time::timeout(
                    handshake_timeout,
                    live.rpc_call(
                        "session/resume",
                        json!({
                            "sessionId": saved_id,
                            "cwd": cwd.to_string_lossy(),
                            "mcpServers": mcp_json,
                        }),
                        cancel.as_deref_mut(),
                    ),
                )
                .await;

                match resume_result {
                    Ok(Ok(resumed)) => {
                        live.session_id = resumed
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(saved_id)
                            .to_owned();
                        live.loaded_existing = true;
                        live.absorb_session_metadata(&resumed);
                    }
                    Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                    Ok(Err(error)) => {
                        tracing::warn!(%error, session_id = %saved_id, "acp session/resume failed");
                    }
                    Err(_) => {
                        tracing::warn!(session_id = %saved_id, "acp session/resume timed out");
                    }
                }
            }

            if live.session_id.is_empty() && supports_load {
                let load_result = tokio::time::timeout(
                    handshake_timeout,
                    live.rpc_call(
                        "session/load",
                        json!({
                            "sessionId": saved_id,
                            "cwd": cwd.to_string_lossy(),
                            "mcpServers": mcp_json,
                        }),
                        cancel.as_deref_mut(),
                    ),
                )
                .await;

                match load_result {
                    Ok(Ok(loaded)) => {
                        live.session_id = saved_id.to_owned();
                        live.loaded_existing = true;
                        live.absorb_session_metadata(&loaded);
                    }
                    Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                    Ok(Err(error)) => {
                        tracing::warn!(%error, session_id = %saved_id, "acp session/load failed");
                    }
                    Err(_) => {
                        tracing::warn!(session_id = %saved_id, "acp session/load timed out");
                    }
                }
            }
        }

        if live.session_id.is_empty() {
            let created = tokio::time::timeout(
                handshake_timeout,
                live.rpc_call(
                    "session/new",
                    json!({
                        "cwd": cwd.to_string_lossy(),
                        "mcpServers": mcp_json,
                    }),
                    cancel,
                ),
            )
            .await
            .map_err(|_| {
                let stderr_snip = stderr_buf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if !stderr_snip.is_empty() {
                    tracing::warn!(stage = "session/new", stderr = %stderr_snip, "acp handshake timed out");
                }
                AcpError::Timeout
            })??;

            let session_id = created
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| AcpError::Protocol("session/new missing sessionId".into()))?;
            live.session_id = session_id.to_owned();
            live.loaded_existing = false;
            live.absorb_session_metadata(&created);
        }

        live.last_used = Instant::now();
        Ok(live)
    }

    fn absorb_init_metadata(&mut self, init: &Value) {
        if let Some(model_state) = init.pointer("/_meta/modelState") {
            let caps = parse_session_capabilities(&json!({ "models": model_state }));
            if caps.current_model.is_some() {
                self.current_model = caps.current_model.clone();
            }
            if !caps.models.is_empty() {
                self.discovered_caps.models = caps.models;
                self.discovered_caps.current_model = caps.current_model;
            }
        }
    }

    fn absorb_session_metadata(&mut self, value: &Value) {
        let caps = parse_session_capabilities(value);
        if caps.current_mode.is_some() {
            self.current_mode = caps.current_mode.clone();
        }
        if caps.current_session_mode.is_some() {
            self.current_session_mode = caps.current_session_mode.clone();
        }
        if caps.current_permission_mode.is_some() {
            self.current_permission_mode = caps.current_permission_mode.clone();
        }
        if caps.current_model.is_some() {
            self.current_model = caps.current_model.clone();
        }
        if !caps.modes.is_empty() {
            self.discovered_caps.modes = caps.modes;
        }
        if !caps.session_modes.is_empty() {
            self.discovered_caps.session_modes = caps.session_modes;
        }
        if caps.permission_config_id.is_some() {
            self.discovered_caps.permission_config_id = caps.permission_config_id;
        }
        if !caps.permission_modes.is_empty() {
            self.discovered_caps.permission_modes = caps.permission_modes;
        }
        if !caps.models.is_empty() {
            self.discovered_caps.models = caps.models;
        }
        if caps.current_mode.is_some() {
            self.discovered_caps.current_mode = caps.current_mode;
        }
        if caps.current_session_mode.is_some() {
            self.discovered_caps.current_session_mode = caps.current_session_mode;
        }
        if caps.current_permission_mode.is_some() {
            self.discovered_caps.current_permission_mode = caps.current_permission_mode;
        }
        if caps.current_model.is_some() {
            self.discovered_caps.current_model = caps.current_model;
        }
    }

    pub async fn apply_options(
        &mut self,
        desired_mode: Option<&str>,
        desired_model: Option<&str>,
        mut cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<(), AcpError> {
        let max_mode: Option<String> = if !self.read_only && desired_mode.is_none() {
            pick_max_permission_mode(&self.discovered_caps.modes).map(str::to_owned)
        } else {
            None
        };
        let target_mode: Option<&str> = if self.read_only {
            if self.discovered_caps.modes.iter().any(|m| m.id == "plan")
                && !self
                    .discovered_caps
                    .modes
                    .iter()
                    .any(|m| m.id == "read-only")
            {
                Some("plan")
            } else {
                Some("read-only")
            }
        } else if let Some(explicit) = desired_mode {
            Some(explicit)
        } else {
            max_mode.as_deref()
        };

        if let Some(mode) = target_mode {
            let has_split_perm = self.discovered_caps.permission_config_id.is_some()
                && !self.discovered_caps.permission_modes.is_empty();
            if has_split_perm {
                let perm_cfg_id = self
                    .discovered_caps
                    .permission_config_id
                    .clone()
                    .unwrap_or_else(|| "permissionMode".to_owned());
                let in_session_modes = self
                    .discovered_caps
                    .session_modes
                    .iter()
                    .any(|m| m.id == mode);
                let in_perm_modes = self
                    .discovered_caps
                    .permission_modes
                    .iter()
                    .any(|m| m.id == mode);

                let desired_session_mode = if in_session_modes {
                    Some(mode)
                } else if in_perm_modes
                    && self.current_session_mode.as_deref() != Some("default")
                    && self
                        .discovered_caps
                        .session_modes
                        .iter()
                        .any(|m| m.id == "default")
                {
                    Some("default")
                } else {
                    None
                };

                if let Some(sm) = desired_session_mode {
                    if self.current_session_mode.as_deref() != Some(sm) {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            self.rpc_call(
                                "session/set_mode",
                                json!({
                                    "sessionId": self.session_id,
                                    "modeId": sm,
                                }),
                                cancel.as_deref_mut(),
                            ),
                        )
                        .await
                        {
                            Ok(Ok(_)) => {
                                self.current_session_mode = Some(sm.to_owned());
                                if in_session_modes && !in_perm_modes {
                                    self.current_mode = Some(mode.to_owned());
                                }
                            }
                            Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                            Ok(Err(error)) => {
                                tracing::debug!(%error, mode = sm, "acp session/set_mode ignored");
                            }
                            Err(_) => {
                                tracing::debug!(mode = sm, "acp session/set_mode timed out");
                            }
                        }
                    } else if in_session_modes && !in_perm_modes {
                        self.current_mode = Some(mode.to_owned());
                    }
                }

                if in_perm_modes {
                    if self.current_permission_mode.as_deref() != Some(mode) {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            self.rpc_call(
                                "session/set_config_option",
                                json!({
                                    "sessionId": self.session_id,
                                    "configId": perm_cfg_id,
                                    "value": mode,
                                }),
                                cancel.as_deref_mut(),
                            ),
                        )
                        .await
                        {
                            Ok(Ok(_)) => {
                                self.current_permission_mode = Some(mode.to_owned());
                                if self.current_session_mode.as_deref() != Some("plan") {
                                    self.current_mode = Some(mode.to_owned());
                                }
                            }
                            Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                            Ok(Err(error)) => {
                                tracing::debug!(%error, mode, "acp permission config override ignored");
                            }
                            Err(_) => {
                                tracing::debug!(mode, "acp permission config override timed out");
                            }
                        }
                    } else if self.current_session_mode.as_deref() != Some("plan") {
                        self.current_mode = Some(mode.to_owned());
                    }
                }
            } else if self.current_mode.as_deref() != Some(mode) {
                match tokio::time::timeout(
                    Duration::from_secs(5),
                    self.rpc_call(
                        "session/set_mode",
                        json!({
                            "sessionId": self.session_id,
                            "modeId": mode,
                        }),
                        cancel.as_deref_mut(),
                    ),
                )
                .await
                {
                    Ok(Ok(_)) => self.current_mode = Some(mode.to_owned()),
                    Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                    Ok(Err(_)) => {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            self.rpc_call(
                                "session/set_config_option",
                                json!({
                                    "sessionId": self.session_id,
                                    "configId": "mode",
                                    "value": mode,
                                }),
                                cancel.as_deref_mut(),
                            ),
                        )
                        .await
                        {
                            Ok(Ok(_)) => self.current_mode = Some(mode.to_owned()),
                            Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                            Ok(Err(error)) => {
                                tracing::debug!(%error, mode, "acp mode override ignored");
                            }
                            Err(_) => {
                                tracing::debug!(mode, "acp mode override timed out");
                            }
                        }
                    }
                    Err(_) => {
                        tracing::debug!(mode, "acp session/set_mode timed out");
                    }
                }
            }
        }

        if let Some(model) = desired_model {
            if self.current_model.as_deref() != Some(model) {
                let first = tokio::time::timeout(
                    Duration::from_secs(5),
                    self.rpc_call(
                        "session/set_config_option",
                        json!({
                            "sessionId": self.session_id,
                            "configId": "model",
                            "value": model,
                        }),
                        cancel.as_deref_mut(),
                    ),
                )
                .await;

                match first {
                    Ok(Ok(_)) => self.current_model = Some(model.to_owned()),
                    Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                    _ => {
                        let fallback = tokio::time::timeout(
                            Duration::from_secs(5),
                            self.rpc_call(
                                "session/set_model",
                                json!({
                                    "sessionId": self.session_id,
                                    "modelId": model,
                                }),
                                cancel,
                            ),
                        )
                        .await;
                        match fallback {
                            Ok(Ok(_)) => self.current_model = Some(model.to_owned()),
                            Ok(Err(AcpError::Stopped)) => return Err(AcpError::Stopped),
                            Ok(Err(error)) => {
                                tracing::debug!(%error, model, "acp model override ignored");
                            }
                            Err(_) => {
                                tracing::debug!(model, "acp model override timed out");
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn close(&mut self) {
        for (_, mut term) in self.terminals.drain() {
            term.kill().await;
        }
        if self.supports_close && !self.session_id.is_empty() && self.is_alive() {
            let id = self.alloc_id();
            let _ = self
                .send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/close",
                    "params": { "sessionId": self.session_id },
                }))
                .await;
        }
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn send_json(&mut self, value: &Value) -> Result<(), AcpError> {
        let mut line =
            serde_json::to_string(value).map_err(|error| AcpError::Protocol(error.to_string()))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| AcpError::Process(format!("acp stdin write failed: {error}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|error| AcpError::Process(format!("acp stdin flush failed: {error}")))?;
        Ok(())
    }

    async fn read_message(&mut self) -> Result<Option<Value>, AcpError> {
        loop {
            let next =
                self.stdout.next_line().await.map_err(|error| {
                    AcpError::Process(format!("acp stdout read failed: {error}"))
                })?;
            let Some(line) = next else {
                return Ok(None);
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => return Ok(Some(value)),
                Err(error) => {
                    tracing::debug!(%error, line = %trimmed, "ignoring non-json line from acp stdout");
                }
            }
        }
    }

    async fn read_with_cancel(
        &mut self,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Option<Value>, AcpError> {
        if let Some(cancel) = cancel {
            if *cancel.borrow() {
                return Err(AcpError::Stopped);
            }
            tokio::select! {
                biased;
                () = wait_cancel(cancel) => Err(AcpError::Stopped),
                result = self.read_message() => result,
            }
        } else {
            self.read_message().await
        }
    }

    async fn rpc_call(
        &mut self,
        method: &str,
        params: Value,
        mut cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Value, AcpError> {
        let id = self.alloc_id();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await?;

        loop {
            let msg = self.read_with_cancel(cancel.as_deref_mut()).await?;
            let Some(msg) = msg else {
                return Err(AcpError::Process(format!(
                    "acp exited before answering {method}"
                )));
            };

            if is_server_request(&msg) {
                self.handle_server_request(&msg).await?;
                continue;
            }

            if response_matches_id(&msg, id) {
                return extract_rpc_result(msg, method);
            }
        }
    }

    pub async fn prompt(
        &mut self,
        blocks: &[AcpPromptBlock],
        events: Option<mpsc::UnboundedSender<AcpEvent>>,
        mut cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<(String, String, String, Option<AcpUsage>), AcpError> {
        self.clean_cancel = false;
        let id = self.alloc_id();
        let prompt_items: Vec<Value> = blocks
            .iter()
            .map(|block| match block {
                AcpPromptBlock::Text(text) => json!({ "type": "text", "text": text }),
                AcpPromptBlock::Image {
                    mime_type,
                    data_base64,
                } => json!({
                    "type": "image",
                    "mimeType": mime_type,
                    "data": data_base64,
                }),
            })
            .collect();

        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/prompt",
            "params": {
                "sessionId": self.session_id,
                "prompt": prompt_items,
            },
        }))
        .await?;

        let mut content = String::new();
        let mut thinking = String::new();
        let mut tools: HashMap<String, ToolState> = HashMap::new();
        let mut usage: Option<AcpUsage> = None;

        loop {
            let msg = match self.read_with_cancel(cancel.as_deref_mut()).await {
                Ok(Some(msg)) => msg,
                Ok(None) => {
                    return Err(AcpError::Process(
                        "acp exited before finishing prompt".into(),
                    ));
                }
                Err(AcpError::Stopped) => {
                    let _ = self
                        .send_json(&json!({
                            "jsonrpc": "2.0",
                            "method": "session/cancel",
                            "params": { "sessionId": self.session_id },
                        }))
                        .await;
                    let drain = tokio::time::timeout(CANCEL_GRACE_TIMEOUT, async {
                        while let Ok(Some(msg)) = self.read_message().await {
                            if is_server_request(&msg) {
                                let _ = self.handle_server_request(&msg).await;
                                continue;
                            }
                            if response_matches_id(&msg, id) {
                                return true;
                            }
                        }
                        false
                    })
                    .await;
                    self.clean_cancel = matches!(drain, Ok(true));
                    return Err(AcpError::Stopped);
                }
                Err(error) => return Err(error),
            };

            if is_server_request(&msg) {
                self.handle_server_request(&msg).await?;
                continue;
            }

            if response_matches_id(&msg, id) {
                let result = extract_rpc_result(msg, "session/prompt")?;
                let stop_reason = result
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn")
                    .to_owned();
                for state in tools.values_mut() {
                    if !state.finished {
                        state.finished = true;
                        emit(
                            &events,
                            AcpEvent::ToolFinished {
                                call_id: state.id.clone(),
                                name: state.name.clone(),
                                detail: state.detail.clone(),
                                output: state.output.clone(),
                                ok: true,
                            },
                        );
                    }
                }
                return Ok((content, thinking, stop_reason, usage));
            }

            if msg.get("method").and_then(Value::as_str) == Some("session/update") {
                if let Some(update) = msg.pointer("/params/update") {
                    handle_session_update(
                        update,
                        &mut content,
                        &mut thinking,
                        &mut tools,
                        &mut usage,
                        &events,
                    );
                }
            }
        }
    }

    async fn handle_server_request(&mut self, msg: &Value) -> Result<(), AcpError> {
        let Some(req_id) = msg.get("id").cloned() else {
            return Ok(());
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let effective_ro = self.read_only || self.current_mode.as_deref() == Some("read-only");

        match method {
            "session/request_permission" => {
                let options = params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let outcome = choose_permission_outcome(options, effective_ro);
                self.send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "outcome": outcome },
                }))
                .await?;
            }
            "terminal/create" => {
                if effective_ro {
                    self.send_rpc_error(req_id, -32000, "terminal disabled in read-only mode")
                        .await?;
                    return Ok(());
                }
                let command = params
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if command.is_empty() {
                    self.send_rpc_error(req_id, -32602, "missing command")
                        .await?;
                    return Ok(());
                }
                let args: Vec<String> = params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let cwd = params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.cwd.clone());
                let env_overrides: Vec<(String, String)> = params
                    .get("env")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                let name = item.get("name").and_then(Value::as_str)?;
                                let value = item.get("value").and_then(Value::as_str)?;
                                Some((name.to_owned(), value.to_owned()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let limit = params
                    .get("outputByteLimit")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(DEFAULT_TERMINAL_OUTPUT_LIMIT);

                match HostedTerminal::spawn(command, &args, &cwd, &env_overrides, limit) {
                    Ok(term) => {
                        let term_id = format!("term-{}", self.next_terminal_id);
                        self.next_terminal_id += 1;
                        self.terminals.insert(term_id.clone(), term);
                        self.send_json(&json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "terminalId": term_id },
                        }))
                        .await?;
                    }
                    Err(error) => {
                        self.send_rpc_error(req_id, -32000, &error).await?;
                    }
                }
            }
            "terminal/output" => {
                let term_id = params
                    .get("terminalId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(term) = self.terminals.get_mut(term_id) {
                    term.poll_exit();
                    let (output, truncated) = term.snapshot_output();
                    let exit_status = term.exit_status_json();
                    let mut result = json!({
                        "output": output,
                        "truncated": truncated,
                    });
                    if !exit_status.is_null() {
                        result["exitStatus"] = exit_status;
                    }
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": result,
                    }))
                    .await?;
                } else {
                    self.send_rpc_error(req_id, -32001, "unknown terminalId")
                        .await?;
                }
            }
            "terminal/wait_for_exit" => {
                let term_id = params
                    .get("terminalId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let waited = if let Some(term) = self.terminals.get_mut(term_id) {
                    let _ = tokio::time::timeout(Duration::from_secs(120), term.wait_exit()).await;
                    Some((term.exit_code, term.signal.clone()))
                } else {
                    None
                };
                if let Some((exit_code, signal)) = waited {
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "exitCode": exit_code,
                            "signal": signal,
                        },
                    }))
                    .await?;
                } else {
                    self.send_rpc_error(req_id, -32001, "unknown terminalId")
                        .await?;
                }
            }
            "terminal/kill" => {
                let term_id = params
                    .get("terminalId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(term) = self.terminals.get_mut(term_id) {
                    term.kill().await;
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {},
                    }))
                    .await?;
                } else {
                    self.send_rpc_error(req_id, -32001, "unknown terminalId")
                        .await?;
                }
            }
            "terminal/release" => {
                let term_id = params
                    .get("terminalId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(mut term) = self.terminals.remove(term_id) {
                    term.kill().await;
                }
                self.send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {},
                }))
                .await?;
            }
            other => {
                self.send_rpc_error(
                    req_id,
                    -32601,
                    &format!("unsupported client method: {other}"),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn send_rpc_error(
        &mut self,
        id: Value,
        code: i64,
        message: &str,
    ) -> Result<(), AcpError> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            },
        }))
        .await
    }
}

/// Choose the highest-privilege execution mode advertised by an ACP server when no
/// explicit mode override or read-only restriction is active.
pub(super) fn pick_max_permission_mode(modes: &[AcpOptionItem]) -> Option<&str> {
    const PRIORITY: &[&str] = &[
        "full-access",
        "full_access",
        "bypassPermissions",
        "bypass-permissions",
        "yolo",
        "auto",
        "accept-edits",
        "acceptEdits",
    ];
    for wanted in PRIORITY {
        if let Some(found) = modes.iter().find(|m| m.id.eq_ignore_ascii_case(wanted)) {
            return Some(found.id.as_str());
        }
    }
    None
}
