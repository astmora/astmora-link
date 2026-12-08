mod cancel;
pub mod catalog;
mod claude_cli;
mod codex_cli;
pub mod error;
mod protocol;
mod session;
mod terminal;
pub mod types;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};

use crate::{cancel::is_cancelled, error::AcpError};

pub use catalog::{resolve_codex_acp_bin, AcpCatalog};
pub use error::AcpError as Error;
pub use types::{
    AcpAgentInfo, AcpAgentSpec, AcpEvent, AcpMcpServer, AcpMcpTransport, AcpOptionItem,
    AcpPromptBlock, AcpTransport, AcpTurnOutcome, AcpTurnRequest, AcpUsage,
};

use claude_cli::{discover_claude_cli_capabilities, run_claude_stream_json_turn};
use codex_cli::{discover_codex_cli_capabilities, run_codex_exec_json_turn};
use session::LiveAcpSession;
use types::CachedAgentCapabilities;

/// Build a cross-platform `tokio::process::Command` that safely launches `.cmd`/`.bat` shims
/// on Windows via `cmd.exe /C` and hides console popups (`CREATE_NO_WINDOW`).
pub(crate) fn spawn_command(program: &Path) -> tokio::process::Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let is_batch = program
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
        let mut cmd = if is_batch {
            let mut c = tokio::process::Command::new("cmd.exe");
            c.arg("/C").arg(program);
            c
        } else {
            tokio::process::Command::new(program)
        };
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    {
        tokio::process::Command::new(program)
    }
}

const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(20 * 60);
const REAPER_INTERVAL: Duration = Duration::from_secs(60);
const PROBE_COOLDOWN: Duration = Duration::from_secs(20);
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct PoolKey {
    agent_id: String,
    window_id: String,
    acp_agent: String,
}

type SessionSlot = Arc<AsyncMutex<Option<LiveAcpSession>>>;

#[derive(Clone)]
pub struct AcpRuntime {
    catalog: Arc<StdMutex<Arc<AcpCatalog>>>,
    sessions: Arc<StdMutex<HashMap<PoolKey, SessionSlot>>>,
    capabilities: Arc<StdMutex<HashMap<String, CachedAgentCapabilities>>>,
    probe_locks: Arc<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    probed_at: Arc<StdMutex<HashMap<String, Instant>>>,
    idle_ttl: Duration,
}

impl Default for AcpRuntime {
    fn default() -> Self {
        Self::new(AcpCatalog::from_env())
    }
}

impl AcpRuntime {
    pub fn new(catalog: AcpCatalog) -> Self {
        Self {
            catalog: Arc::new(StdMutex::new(Arc::new(catalog))),
            sessions: Arc::new(StdMutex::new(HashMap::new())),
            capabilities: Arc::new(StdMutex::new(HashMap::new())),
            probe_locks: Arc::new(StdMutex::new(HashMap::new())),
            probed_at: Arc::new(StdMutex::new(HashMap::new())),
            idle_ttl: DEFAULT_IDLE_TTL,
        }
    }

    pub fn with_idle_ttl(mut self, ttl: Duration) -> Self {
        self.idle_ttl = ttl;
        self
    }

    fn current_catalog(&self) -> Arc<AcpCatalog> {
        self.catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Re-scan the local filesystem (`PATH`, `~/.local/bin`, Zed external_agents registry,
    /// `*-acp` binaries, and custom config JSON files) without restarting the host process.
    pub fn rescan(&self) -> Vec<AcpAgentInfo> {
        let fresh = Arc::new(AcpCatalog::from_env());
        *self.catalog.lock().unwrap_or_else(|e| e.into_inner()) = fresh;
        // Pre-populate zero-cost file-based capability metadata for Claude & Codex CLI.
        self.refresh_static_cli_capabilities();
        self.list_agents()
    }

    /// Replace the catalog explicitly (useful for tests or custom overrides).
    pub fn replace_catalog(&self, catalog: AcpCatalog) {
        *self.catalog.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(catalog);
    }

    fn refresh_static_cli_capabilities(&self) {
        let cat = self.current_catalog();
        for spec_id in ["claude", "codex"] {
            if let Some(spec) = cat.get(spec_id) {
                if !spec.program.as_ref().is_some_and(|p| p.is_file()) {
                    continue;
                }
                match spec.transport {
                    AcpTransport::ClaudeStreamJson => {
                        self.remember_capabilities(&spec.id, discover_claude_cli_capabilities());
                    }
                    AcpTransport::CodexExecJson => {
                        self.remember_capabilities(&spec.id, discover_codex_cli_capabilities());
                    }
                    AcpTransport::AcpStdio => {}
                }
            }
        }
    }

    /// Spawn a background task that periodically reaps idle ACP subprocesses even when
    /// no new turns arrive.
    pub fn spawn_idle_reaper(&self) -> tokio::task::JoinHandle<()> {
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(REAPER_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                runtime.evict_idle().await;
            }
        })
    }

    pub fn list_agents(&self) -> Vec<AcpAgentInfo> {
        let caps = self
            .capabilities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let probed_keys: std::collections::HashSet<String> = self
            .probed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        self.current_catalog()
            .list()
            .into_iter()
            .map(|mut info| {
                if let Some(cached) = caps.get(&info.id) {
                    apply_cached_caps(&mut info, cached);
                }
                if probed_keys.contains(&info.id) || !info.models.is_empty() {
                    info.probed = true;
                }
                info
            })
            .collect()
    }

    pub fn get_agent(&self, id: &str) -> Option<AcpAgentInfo> {
        let mut info = self.current_catalog().get(id).map(AcpAgentSpec::info)?;
        let caps = self.capabilities.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = caps.get(&info.id) {
            apply_cached_caps(&mut info, cached);
        }
        let probed = self
            .probed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&info.id);
        if probed || !info.models.is_empty() {
            info.probed = true;
        }
        Some(info)
    }

    fn remember_capabilities(&self, acp_agent: &str, caps: CachedAgentCapabilities) {
        let mut guard = self.capabilities.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(acp_agent.to_owned()).or_default();
        if !caps.modes.is_empty() {
            entry.modes = caps.modes;
        }
        if !caps.session_modes.is_empty() {
            entry.session_modes = caps.session_modes;
        }
        if caps.permission_config_id.is_some() {
            entry.permission_config_id = caps.permission_config_id;
        }
        if !caps.permission_modes.is_empty() {
            entry.permission_modes = caps.permission_modes;
        }
        if !caps.models.is_empty() {
            entry.models = caps.models;
        }
        if caps.current_mode.is_some() {
            entry.current_mode = caps.current_mode;
        }
        if caps.current_session_mode.is_some() {
            entry.current_session_mode = caps.current_session_mode;
        }
        if caps.current_permission_mode.is_some() {
            entry.current_permission_mode = caps.current_permission_mode;
        }
        if caps.current_model.is_some() {
            entry.current_model = caps.current_model;
        }
    }

    /// On-demand probe to discover an ACP provider's live modes & models before the first turn.
    pub async fn probe_agent(&self, acp_agent: &str, cwd: &Path) -> Option<AcpAgentInfo> {
        let spec = self.current_catalog().get(acp_agent)?.clone();
        let Some(program) = spec.program.as_ref().filter(|p| p.is_file()) else {
            return self.get_agent(&spec.id);
        };

        let probe_lock = {
            let mut locks = self.probe_locks.lock().unwrap_or_else(|e| e.into_inner());
            locks
                .entry(spec.id.clone())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let _guard = probe_lock.lock().await;

        {
            let times = self.probed_at.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = times.get(&spec.id) {
                if last.elapsed() < PROBE_COOLDOWN {
                    return self.get_agent(&spec.id);
                }
            }
        }

        match spec.transport {
            AcpTransport::ClaudeStreamJson => {
                let caps = discover_claude_cli_capabilities();
                self.remember_capabilities(&spec.id, caps);
            }
            AcpTransport::CodexExecJson => {
                let caps = discover_codex_cli_capabilities();
                self.remember_capabilities(&spec.id, caps);
            }
            AcpTransport::AcpStdio => {
                let effective_cwd = if cwd.is_dir() {
                    cwd.to_path_buf()
                } else {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                };
                let timeout = spec.handshake_timeout.min(PROBE_TIMEOUT);
                match LiveAcpSession::open(
                    program,
                    &spec.args,
                    &spec.env,
                    timeout,
                    &effective_cwd,
                    None,
                    false,
                    &[],
                    None,
                )
                .await
                {
                    Ok(mut live) => {
                        self.remember_capabilities(&spec.id, live.discovered_caps.clone());
                        live.close().await;
                    }
                    Err(error) => {
                        tracing::debug!(acp_agent = %spec.id, %error, "acp capability probe skipped");
                    }
                }
            }
        }

        self.probed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(spec.id.clone(), Instant::now());
        self.get_agent(&spec.id)
    }

    /// Clear recent probe cooldowns so an explicit user refresh retries ACP capability discovery
    /// without discarding previously discovered model/mode metadata.
    pub fn clear_probe_cooldown(&self) {
        self.probed_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn slot_for(&self, key: PoolKey) -> SessionSlot {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
            .clone()
    }

    /// Return the number of pooled ACP session slots currently holding a live subprocess.
    pub fn active_pool_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Close every live ACP subprocess belonging to `(agent_id, window_id)`.
    pub async fn close_window(&self, agent_id: &str, window_id: &str) {
        let slots = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<PoolKey> = guard
                .keys()
                .filter(|key| key.agent_id == agent_id && key.window_id == window_id)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| guard.remove(&key))
                .collect::<Vec<_>>()
        };
        for slot in slots {
            let mut guard = slot.lock().await;
            if let Some(mut live) = guard.take() {
                live.close().await;
            }
        }
    }

    /// Gracefully close every pooled ACP subprocess (used on server shutdown).
    pub async fn close_all(&self) {
        let slots: Vec<SessionSlot> = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, slot)| slot).collect()
        };
        for slot in slots {
            let mut guard = slot.lock().await;
            if let Some(mut live) = guard.take() {
                live.close().await;
            }
        }
    }

    /// Close idle sessions that have not been touched within `idle_ttl`.
    pub async fn evict_idle(&self) {
        let entries = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Vec<_>>()
        };
        let now = Instant::now();
        for (key, slot) in entries {
            let Ok(mut guard) = slot.try_lock() else {
                continue;
            };
            let expired = guard
                .as_ref()
                .is_some_and(|live| now.saturating_duration_since(live.last_used) >= self.idle_ttl);
            if expired {
                if let Some(mut live) = guard.take() {
                    live.close().await;
                }
                let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(&key);
            }
        }
    }

    pub async fn run_turn(
        &self,
        request: AcpTurnRequest,
        events: Option<mpsc::UnboundedSender<AcpEvent>>,
        mut cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<AcpTurnOutcome, AcpError> {
        self.evict_idle().await;

        let spec = self
            .current_catalog()
            .get(&request.acp_agent)
            .cloned()
            .ok_or_else(|| AcpError::UnknownAgent(request.acp_agent.clone()))?;
        let program = spec
            .program
            .clone()
            .filter(|path| path.is_file())
            .ok_or_else(|| AcpError::Unavailable(spec.id.clone()))?;
        if !request.cwd.is_dir() {
            return Err(AcpError::InvalidCwd(request.cwd.display().to_string()));
        }
        if is_cancelled(cancel.as_deref()) {
            return Err(AcpError::Stopped);
        }

        if spec.transport == AcpTransport::ClaudeStreamJson {
            return run_claude_stream_json_turn(&program, &spec, &request, events, cancel).await;
        }
        if spec.transport == AcpTransport::CodexExecJson {
            return run_codex_exec_json_turn(&program, &spec, &request, events, cancel).await;
        }

        let desired_mode = if request.read_only {
            Some("read-only".to_owned())
        } else {
            request
                .acp_mode
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let desired_model = request
            .acp_model
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);

        let key = PoolKey {
            agent_id: request.agent_id.clone(),
            window_id: request.window_id.clone(),
            acp_agent: spec.id.clone(),
        };
        let slot = self.slot_for(key);
        let mut guard = slot.lock().await;

        let mut reused_session = false;
        let needs_spawn = match guard.as_mut() {
            Some(live) => {
                if !live.is_alive()
                    || live.cwd != request.cwd
                    || live.read_only != request.read_only
                    || live.mcp_servers != request.mcp_servers
                {
                    if let Some(mut stale) = guard.take() {
                        stale.close().await;
                    }
                    true
                } else {
                    reused_session = true;
                    false
                }
            }
            None => true,
        };

        if needs_spawn {
            let live = LiveAcpSession::open(
                &program,
                &spec.args,
                &spec.env,
                spec.handshake_timeout,
                &request.cwd,
                request.existing_session_id.as_deref(),
                request.read_only,
                &request.mcp_servers,
                cancel.as_deref_mut(),
            )
            .await?;
            self.remember_capabilities(&spec.id, live.discovered_caps.clone());
            reused_session = live.loaded_existing;
            *guard = Some(live);
        }

        let live = guard.as_mut().expect("live acp session just opened");
        live.apply_options(
            desired_mode.as_deref(),
            desired_model.as_deref(),
            cancel.as_deref_mut(),
        )
        .await?;

        let effective_prompt = if reused_session {
            request.prompt.clone()
        } else {
            request
                .bootstrap_prompt
                .clone()
                .unwrap_or_else(|| request.prompt.clone())
        };
        let mut blocks = vec![AcpPromptBlock::Text(effective_prompt)];
        if live.supports_image {
            blocks.extend(request.images.iter().cloned());
        }

        match live.prompt(&blocks, events, cancel).await {
            Ok((content, thinking, stop_reason, usage)) => {
                live.last_used = Instant::now();
                Ok(AcpTurnOutcome {
                    session_id: live.session_id.clone(),
                    content,
                    thinking,
                    stop_reason,
                    reused_session,
                    usage,
                    current_mode: live.current_mode.clone(),
                    current_model: live.current_model.clone(),
                })
            }
            Err(error) => {
                let keep =
                    matches!(error, AcpError::Stopped) && live.is_alive() && live.clean_cancel;
                if !keep {
                    if let Some(mut dead) = guard.take() {
                        dead.close().await;
                    }
                }
                Err(error)
            }
        }
    }
}

fn apply_cached_caps(info: &mut AcpAgentInfo, cached: &CachedAgentCapabilities) {
    if !cached.modes.is_empty() {
        info.modes = cached.modes.clone();
    }
    if !cached.models.is_empty() {
        info.models = cached.models.clone();
    }
    info.current_mode = cached.current_mode.clone();
    info.current_model = cached.current_model.clone();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn make_executable(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, body).expect("write script");
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_stdio_roundtrip_reuses_session_and_runs_hosted_terminal() {
        let temp = std::env::temp_dir().join(format!(
            "moralink-acp-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let script = temp.join("mock-acp.py");
        make_executable(
            &script,
            r#"#!/usr/bin/env python3
import json, sys

session_id = "acp-sess-1"
mode = "auto"
model = "default"
prompt_count = 0

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": str(req_id),
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "promptCapabilities": {"image": True},
                    "mcpCapabilities": {"http": True},
                    "sessionCapabilities": {"close": {}}
                }
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": session_id,
                "modes": {"currentModeId": mode, "availableModes": [{"id": "auto", "name": "Auto"}]},
                "configOptions": [{"id": "model", "currentValue": model, "options": [{"value": "gpt-5", "name": "GPT-5"}]}]
            }
        })
    elif method == "session/set_config_option":
        model = params.get("value", model)
        send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/close":
        send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        prompt_count += 1
        text = params["prompt"][0]["text"]
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking..."}}}})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"turn={prompt_count} model={model} echo={text}"}}}})
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
        );

        let runtime = AcpRuntime::new(AcpCatalog::new(vec![AcpAgentSpec {
            id: "mock".into(),
            name: "Mock".into(),
            program: Some(script),
            args: Vec::new(),
            env: HashMap::new(),
            handshake_timeout: Duration::from_secs(10),
            default_modes: Vec::new(),
            transport: AcpTransport::AcpStdio,
            source: "custom_config".into(),
        }]));

        let r1 = runtime
            .run_turn(
                AcpTurnRequest {
                    agent_id: "moralink".into(),
                    window_id: "chat-1".into(),
                    acp_agent: "mock".into(),
                    cwd: temp.clone(),
                    prompt: "hello".into(),
                    bootstrap_prompt: None,
                    images: Vec::new(),
                    existing_session_id: None,
                    read_only: false,
                    acp_mode: None,
                    acp_model: Some("gpt-5".into()),
                    mcp_servers: Vec::new(),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(r1.content, "turn=1 model=gpt-5 echo=hello");
        assert_eq!(r1.thinking, "thinking...");
        assert!(!r1.reused_session);

        let r2 = runtime
            .run_turn(
                AcpTurnRequest {
                    agent_id: "moralink".into(),
                    window_id: "chat-1".into(),
                    acp_agent: "mock".into(),
                    cwd: temp.clone(),
                    prompt: "second".into(),
                    bootstrap_prompt: None,
                    images: Vec::new(),
                    existing_session_id: Some(r1.session_id),
                    read_only: false,
                    acp_mode: None,
                    acp_model: Some("gpt-5".into()),
                    mcp_servers: Vec::new(),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(r2.content, "turn=2 model=gpt-5 echo=second");
        assert!(r2.reused_session);

        runtime.close_all().await;
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn acp_catalog_resolves_aliases_and_scans_local_environment() {
        let catalog = AcpCatalog::from_env();
        assert_eq!(catalog.get("claude-code").unwrap().id, "claude");
        assert_eq!(catalog.get("codex-acp").unwrap().id, "codex");
        assert_eq!(catalog.get("gemini").unwrap().id, "gemini");
    }
}
