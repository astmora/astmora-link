//! Local ACP Scanner & Streaming AI Chat Backend for MoraLink Console.
//!
//! Exposes HTTP endpoints for discovering/scanning local ACP agents & managing persistent chat
//! sessions, plus a bidirectional WebSocket endpoint (`/ws/local/acp/chat`) that streams
//! thinking traces, token deltas, and tool-call execution events in real time.

use crate::desktop_console::UnifiedDesktopState;
use crate::lan_web::check_lan_auth;
use crate::local_console::check_bearer;
use astmora_acp::{AcpAgentInfo, AcpEvent, AcpRuntime, AcpTurnRequest, AcpUsage};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

const MAX_STORED_SESSIONS: usize = 60;
const MAX_MESSAGES_PER_SESSION: usize = 200;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn default_chat_cwd() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
    {
        let p = PathBuf::from(home);
        if p.is_dir() {
            return p;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn truncate_title(prompt: &str) -> String {
    let clean: String = prompt
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    for (idx, ch) in clean.chars().enumerate() {
        if idx >= 36 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "新对话".into()
    } else {
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToolCall {
    pub call_id: String,
    pub name: String,
    pub detail: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub output: String,
    /// `"running"` | `"completed"` | `"failed"`
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredChatMessage {
    pub id: String,
    /// `"user"` | `"assistant"`
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub thinking: String,
    #[serde(default)]
    pub tools: Vec<StoredToolCall>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AcpUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredChatSession {
    pub id: String,
    pub title: String,
    pub acp_agent: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub messages: Vec<StoredChatMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSessionSummary {
    pub id: String,
    pub title: String,
    pub acp_agent: String,
    pub cwd: String,
    pub message_count: usize,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_preview: String,
}

impl StoredChatSession {
    fn summary(&self) -> ChatSessionSummary {
        let last_preview = self
            .messages
            .last()
            .map(|m| {
                let text = if !m.content.trim().is_empty() {
                    m.content.trim()
                } else if let Some(ref e) = m.error {
                    e.trim()
                } else {
                    ""
                };
                let mut out = String::new();
                for (i, ch) in text.chars().enumerate() {
                    if i >= 64 {
                        out.push('…');
                        break;
                    }
                    out.push(if ch == '\n' { ' ' } else { ch });
                }
                out
            })
            .unwrap_or_default();
        ChatSessionSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            acp_agent: self.acp_agent.clone(),
            cwd: self.cwd.clone(),
            message_count: self.messages.len(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            last_preview,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedChatStore {
    #[serde(default)]
    sessions: Vec<StoredChatSession>,
}

pub struct AcpChatState {
    pub runtime: AcpRuntime,
    store_path: PathBuf,
    default_cwd: PathBuf,
    sessions: RwLock<HashMap<String, StoredChatSession>>,
    active_cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
    last_scanned_at: AtomicI64,
}

impl AcpChatState {
    pub fn new(state_dir: &FsPath) -> Arc<Self> {
        let runtime = AcpRuntime::default();
        let _ = runtime.rescan();
        let store_path = state_dir.join("acp-chats.json");
        let sessions = load_sessions(&store_path);
        Arc::new(Self {
            runtime,
            store_path,
            default_cwd: default_chat_cwd(),
            sessions: RwLock::new(sessions),
            active_cancels: Mutex::new(HashMap::new()),
            last_scanned_at: AtomicI64::new(now_secs()),
        })
    }

    pub fn spawn_idle_reaper(&self) -> tokio::task::JoinHandle<()> {
        self.runtime.spawn_idle_reaper()
    }

    pub fn available_count(&self) -> usize {
        self.runtime
            .list_agents()
            .iter()
            .filter(|a| a.available)
            .count()
    }

    pub fn list_agents(&self) -> Vec<AcpAgentInfo> {
        self.runtime.list_agents()
    }

    pub fn rescan(&self) -> Vec<AcpAgentInfo> {
        let agents = self.runtime.rescan();
        self.last_scanned_at.store(now_secs(), Ordering::Relaxed);
        agents
    }

    pub fn default_cwd_string(&self) -> String {
        self.default_cwd.to_string_lossy().to_string()
    }

    pub fn list_session_summaries(&self) -> Vec<ChatSessionSummary> {
        let guard = self.sessions.read().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<ChatSessionSummary> = guard.values().map(|s| s.summary()).collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list
    }

    pub fn get_session(&self, session_id: &str) -> Option<StoredChatSession> {
        self.sessions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    fn persist_locked(&self, map: &HashMap<String, StoredChatSession>) {
        let mut sessions: Vec<StoredChatSession> = map.values().cloned().collect();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        if sessions.len() > MAX_STORED_SESSIONS {
            sessions.truncate(MAX_STORED_SESSIONS);
        }
        let payload = PersistedChatStore { sessions };
        if let Some(parent) = self.store_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
            let tmp = self.store_path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.store_path);
            } else {
                let _ = std::fs::write(&self.store_path, &bytes);
            }
        }
    }

    pub fn cancel_session(&self, session_id: &str) -> bool {
        let guard = self
            .active_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = guard.get(session_id) {
            let _ = tx.send(true);
            return true;
        }
        false
    }

    pub async fn delete_session(&self, session_id: &str) -> bool {
        self.cancel_session(session_id);
        self.runtime.close_window("moralink", session_id).await;
        let removed = {
            let mut guard = self.sessions.write().unwrap_or_else(|e| e.into_inner());
            let existed = guard.remove(session_id).is_some();
            if existed {
                self.persist_locked(&guard);
            }
            existed
        };
        removed
    }

    pub async fn shutdown(&self) {
        {
            let mut guard = self
                .active_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (_, tx) in guard.drain() {
                let _ = tx.send(true);
            }
        }
        self.runtime.close_all().await;
    }

    pub fn snapshot_json(&self) -> Value {
        let agents = self.list_agents();
        let available_count = agents.iter().filter(|a| a.available).count();
        let total_count = agents.len();
        json!({
            "ok": true,
            "scanned_at": self.last_scanned_at.load(Ordering::Relaxed),
            "default_cwd": self.default_cwd_string(),
            "available_count": available_count,
            "total_count": total_count,
            "active_pool_count": self.runtime.active_pool_count(),
            "agents": agents,
            "sessions": self.list_session_summaries(),
        })
    }
}

fn load_sessions(path: &FsPath) -> HashMap<String, StoredChatSession> {
    let Ok(bytes) = std::fs::read(path) else {
        return HashMap::new();
    };
    let Ok(store) = serde_json::from_slice::<PersistedChatStore>(&bytes) else {
        return HashMap::new();
    };
    store
        .sessions
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect()
}

// ── Shared inner handlers ────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct AcpScanRequest {
    #[serde(default)]
    pub probe: bool,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

async fn acp_scan_inner(acp: &AcpChatState, body: AcpScanRequest) -> Response {
    if body.force {
        acp.runtime.clear_probe_cooldown();
    }
    let _ = acp.rescan();
    let cwd = body
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| acp.default_cwd.clone());

    let mut probed_agent: Option<AcpAgentInfo> = None;
    if body.probe {
        if let Some(ref target_id) = body.agent_id {
            probed_agent = acp.runtime.probe_agent(target_id, &cwd).await;
        } else {
            // Probe available agents concurrently with a short cap so UI stays snappy.
            let candidates: Vec<String> = acp
                .list_agents()
                .into_iter()
                .filter(|a| a.available && !a.probed)
                .map(|a| a.id)
                .collect();
            let mut tasks = Vec::new();
            for id in candidates {
                let rt = acp.runtime.clone();
                let cwd_c = cwd.clone();
                tasks.push(tokio::spawn(async move {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(12),
                        rt.probe_agent(&id, &cwd_c),
                    )
                    .await;
                }));
            }
            for t in tasks {
                let _ = t.await;
            }
        }
    }

    let agents = acp.list_agents();
    let available_count = agents.iter().filter(|a| a.available).count();
    let total_count = agents.len();
    Json(json!({
        "ok": true,
        "scanned_at": acp.last_scanned_at.load(Ordering::Relaxed),
        "default_cwd": acp.default_cwd_string(),
        "available_count": available_count,
        "total_count": total_count,
        "active_pool_count": acp.runtime.active_pool_count(),
        "agents": agents,
        "probed_agent": probed_agent,
    }))
    .into_response()
}

fn push_catalog_update_to_control_plane(st: &UnifiedDesktopState) {
    if let Some(live) = st.live_node.read().unwrap().clone() {
        let agents_json: Vec<Value> = st
            .acp_chat
            .list_agents()
            .into_iter()
            .filter_map(|a| serde_json::to_value(a).ok())
            .collect();
        let _ = live.control.send_acp_catalog_update(agents_json);
    }
}

fn acp_get_session_inner(acp: &AcpChatState, session_id: &str) -> Response {
    match acp.get_session(session_id) {
        Some(session) => Json(json!({ "ok": true, "session": session })).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "session_not_found" })),
        )
            .into_response(),
    }
}

async fn acp_delete_session_inner(acp: &AcpChatState, session_id: &str) -> Response {
    let deleted = acp.delete_session(session_id).await;
    Json(json!({
        "ok": true,
        "deleted": deleted,
        "active_pool_count": acp.runtime.active_pool_count(),
    }))
    .into_response()
}

async fn acp_close_all_inner(acp: &AcpChatState) -> Response {
    let before = acp.runtime.active_pool_count();
    acp.runtime.close_all().await;
    let after = acp.runtime.active_pool_count();
    Json(json!({
        "ok": true,
        "released": before.saturating_sub(after),
        "active_pool_count": after,
    }))
    .into_response()
}

// ── Loopback Desktop Unified Console Routes ──────────────────────────────────

pub(crate) async fn unified_api_acp_agents(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    Json(st.acp_chat.snapshot_json()).into_response()
}

pub(crate) async fn unified_api_acp_scan(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    body: Option<Json<AcpScanRequest>>,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    let resp = acp_scan_inner(&st.acp_chat, body.map(|b| b.0).unwrap_or_default()).await;
    push_catalog_update_to_control_plane(&st);
    resp
}

pub(crate) async fn unified_api_acp_sessions(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    Json(json!({
        "ok": true,
        "sessions": st.acp_chat.list_session_summaries(),
    }))
    .into_response()
}

pub(crate) async fn unified_api_acp_session_get(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    acp_get_session_inner(&st.acp_chat, &session_id)
}

pub(crate) async fn unified_api_acp_session_delete(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    acp_delete_session_inner(&st.acp_chat, &session_id).await
}

pub(crate) async fn unified_api_acp_close_all(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    acp_close_all_inner(&st.acp_chat).await
}

pub(crate) async fn unified_ws_acp_chat(
    State(st): State<Arc<UnifiedDesktopState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let authed = check_bearer(&headers, &st.token)
        || query
            .get("token")
            .is_some_and(|t| t.trim() == st.token.as_str());
    if !authed {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let ws = match ws {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    ws.on_upgrade(move |socket| handle_acp_chat_ws(socket, st))
}

// ── LAN Web Console Routes (password-gated) ──────────────────────────────────

pub(crate) async fn lan_api_acp_agents(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    Json(st.acp_chat.snapshot_json()).into_response()
}

pub(crate) async fn lan_api_acp_scan(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    body: Option<Json<AcpScanRequest>>,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    let resp = acp_scan_inner(&st.acp_chat, body.map(|b| b.0).unwrap_or_default()).await;
    push_catalog_update_to_control_plane(&st);
    resp
}

pub(crate) async fn lan_api_acp_sessions(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    Json(json!({
        "ok": true,
        "sessions": st.acp_chat.list_session_summaries(),
    }))
    .into_response()
}

pub(crate) async fn lan_api_acp_session_get(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    acp_get_session_inner(&st.acp_chat, &session_id)
}

pub(crate) async fn lan_api_acp_session_delete(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    acp_delete_session_inner(&st.acp_chat, &session_id).await
}

pub(crate) async fn lan_api_acp_close_all(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    acp_close_all_inner(&st.acp_chat).await
}

pub(crate) async fn lan_ws_acp_chat(
    State(st): State<Arc<UnifiedDesktopState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let q_tok = query
        .get("lan_token")
        .or_else(|| query.get("token"))
        .cloned();
    if !check_lan_auth(&st, &headers, q_tok.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "lan_auth_required").into_response();
    }
    let ws = match ws {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    ws.on_upgrade(move |socket| handle_acp_chat_ws(socket, st))
}

// ── Bidirectional Streaming WebSocket Engine ─────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientWsCommand {
    Send {
        #[serde(default)]
        session_id: Option<String>,
        acp_agent: String,
        prompt: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        read_only: bool,
        #[serde(default)]
        context_summary: Option<String>,
    },
    Cancel {
        session_id: String,
    },
    Probe {
        acp_agent: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        force: bool,
    },
    Ping,
}

async fn handle_acp_chat_ws(socket: WebSocket, st: Arc<UnifiedDesktopState>) {
    let acp = st.acp_chat.clone();
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let writer_task = tokio::spawn(async move {
        while let Some(payload) = out_rx.recv().await {
            if ws_tx.send(Message::Text(payload.into())).await.is_err() {
                break;
            }
        }
    });

    // Send initial ready snapshot so client knows connection is live.
    send_ws_json(
        &out_tx,
        &json!({
            "type": "ready",
            "default_cwd": acp.default_cwd_string(),
            "active_pool_count": acp.runtime.active_pool_count(),
        }),
    );

    let mut owned_sessions: Vec<String> = Vec::new();

    while let Some(Ok(frame)) = ws_rx.next().await {
        let text = match frame {
            Message::Text(t) => t.to_string(),
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) | Message::Binary(_) => continue,
        };
        let cmd: ClientWsCommand = match serde_json::from_str(&text) {
            Ok(c) => c,
            Err(e) => {
                send_ws_json(
                    &out_tx,
                    &json!({ "type": "error", "error": format!("无效请求格式: {e}") }),
                );
                continue;
            }
        };

        match cmd {
            ClientWsCommand::Ping => {
                send_ws_json(&out_tx, &json!({ "type": "pong" }));
            }
            ClientWsCommand::Cancel { session_id } => {
                let cancelled = acp.cancel_session(&session_id);
                send_ws_json(
                    &out_tx,
                    &json!({
                        "type": "cancel_ack",
                        "session_id": session_id,
                        "cancelled": cancelled,
                    }),
                );
            }
            ClientWsCommand::Probe {
                acp_agent,
                cwd,
                force,
            } => {
                let st_c = st.clone();
                let acp_c = acp.clone();
                let out_c = out_tx.clone();
                tokio::spawn(async move {
                    if force {
                        acp_c.runtime.clear_probe_cooldown();
                    }
                    let dir = cwd
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .filter(|p| p.is_dir())
                        .unwrap_or_else(|| acp_c.default_cwd.clone());
                    let info = acp_c.runtime.probe_agent(&acp_agent, &dir).await;
                    push_catalog_update_to_control_plane(&st_c);
                    send_ws_json(
                        &out_c,
                        &json!({
                            "type": "agent_probed",
                            "acp_agent": acp_agent,
                            "agent": info,
                        }),
                    );
                });
            }
            ClientWsCommand::Send {
                session_id,
                acp_agent,
                prompt,
                cwd,
                mode,
                model,
                read_only,
                context_summary,
            } => {
                let trimmed_prompt = prompt.trim().to_string();
                if trimmed_prompt.is_empty() {
                    send_ws_json(
                        &out_tx,
                        &json!({ "type": "error", "error": "消息内容不能为空" }),
                    );
                    continue;
                }
                let sid = session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("chat_{}", uuid::Uuid::now_v7().simple()));

                let resolved_cwd = cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| acp.default_cwd.clone());
                let cwd_str = resolved_cwd.to_string_lossy().to_string();

                let now = now_secs();
                let turn_id = format!("turn_{}", uuid::Uuid::now_v7().simple());
                let user_msg_id = format!("msg_{}", uuid::Uuid::now_v7().simple());

                let (existing_acp_sid, is_first_turn) = {
                    let mut guard = acp.sessions.write().unwrap_or_else(|e| e.into_inner());
                    let entry = guard.entry(sid.clone()).or_insert_with(|| StoredChatSession {
                        id: sid.clone(),
                        title: truncate_title(&trimmed_prompt),
                        acp_agent: acp_agent.clone(),
                        cwd: cwd_str.clone(),
                        acp_session_id: None,
                        mode: mode.clone(),
                        model: model.clone(),
                        read_only,
                        created_at: now,
                        updated_at: now,
                        messages: Vec::new(),
                    });
                    // If user switched ACP agent or cwd on an existing chat, reset external ACP session id.
                    if entry.acp_agent != acp_agent || entry.cwd != cwd_str {
                        entry.acp_session_id = None;
                    }
                    entry.acp_agent = acp_agent.clone();
                    entry.cwd = cwd_str.clone();
                    if mode.is_some() {
                        entry.mode = mode.clone();
                    }
                    if model.is_some() {
                        entry.model = model.clone();
                    }
                    entry.read_only = read_only;
                    if entry.messages.is_empty() {
                        entry.title = truncate_title(&trimmed_prompt);
                    }
                    let first = entry.acp_session_id.is_none();
                    let prev_sid = entry.acp_session_id.clone();
                    entry.messages.push(StoredChatMessage {
                        id: user_msg_id.clone(),
                        role: "user".into(),
                        content: trimmed_prompt.clone(),
                        thinking: String::new(),
                        tools: Vec::new(),
                        created_at: now,
                        stop_reason: None,
                        error: None,
                        usage: None,
                        model: None,
                        mode: None,
                    });
                    if entry.messages.len() > MAX_MESSAGES_PER_SESSION {
                        let excess = entry.messages.len() - MAX_MESSAGES_PER_SESSION;
                        entry.messages.drain(..excess);
                    }
                    entry.updated_at = now;
                    acp.persist_locked(&guard);
                    (prev_sid, first)
                };

                // Cancel any previously running turn in the same chat session.
                acp.cancel_session(&sid);
                if !owned_sessions.contains(&sid) {
                    owned_sessions.push(sid.clone());
                }
                let (cancel_tx, mut cancel_rx) = watch::channel(false);
                {
                    let mut cancels = acp
                        .active_cancels
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    cancels.insert(sid.clone(), cancel_tx);
                }

                send_ws_json(
                    &out_tx,
                    &json!({
                        "type": "turn_started",
                        "session_id": sid,
                        "turn_id": turn_id,
                        "user_message_id": user_msg_id,
                        "acp_agent": acp_agent,
                        "cwd": cwd_str,
                    }),
                );

                let bootstrap_prompt = context_summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && is_first_turn)
                    .map(|ctx| {
                        format!(
                            "[MoraLink 控制台实时上下文]\n{ctx}\n\n[用户指令]\n{trimmed_prompt}"
                        )
                    });

                let req = AcpTurnRequest {
                    agent_id: "moralink".into(),
                    window_id: sid.clone(),
                    acp_agent: acp_agent.clone(),
                    cwd: resolved_cwd,
                    prompt: trimmed_prompt,
                    bootstrap_prompt,
                    images: Vec::new(),
                    existing_session_id: existing_acp_sid,
                    read_only,
                    acp_mode: mode.clone(),
                    acp_model: model.clone(),
                    mcp_servers: Vec::new(),
                };

                let st_c = st.clone();
                let acp_c = acp.clone();
                let out_c = out_tx.clone();
                let sid_c = sid.clone();
                let turn_id_c = turn_id.clone();
                let acp_agent_c = acp_agent.clone();

                tokio::spawn(async move {
                    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
                    let tools_acc: Arc<Mutex<Vec<StoredToolCall>>> =
                        Arc::new(Mutex::new(Vec::new()));
                    let tools_acc_fwd = tools_acc.clone();
                    let out_fwd = out_c.clone();
                    let sid_fwd = sid_c.clone();
                    let turn_fwd = turn_id_c.clone();

                    let forward_task = tokio::spawn(async move {
                        while let Some(ev) = ev_rx.recv().await {
                            match ev {
                                AcpEvent::ThinkingDelta(delta) => {
                                    send_ws_json(
                                        &out_fwd,
                                        &json!({
                                            "type": "thinking_delta",
                                            "session_id": sid_fwd,
                                            "turn_id": turn_fwd,
                                            "delta": delta,
                                        }),
                                    );
                                }
                                AcpEvent::AnswerDelta(delta) => {
                                    send_ws_json(
                                        &out_fwd,
                                        &json!({
                                            "type": "answer_delta",
                                            "session_id": sid_fwd,
                                            "turn_id": turn_fwd,
                                            "delta": delta,
                                        }),
                                    );
                                }
                                AcpEvent::ToolStarted {
                                    call_id,
                                    name,
                                    detail,
                                    arguments,
                                } => {
                                    {
                                        let mut guard = tools_acc_fwd
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        if let Some(existing) =
                                            guard.iter_mut().find(|t| t.call_id == call_id)
                                        {
                                            existing.name = name.clone();
                                            existing.detail = detail.clone();
                                            existing.arguments = arguments.clone();
                                        } else {
                                            guard.push(StoredToolCall {
                                                call_id: call_id.clone(),
                                                name: name.clone(),
                                                detail: detail.clone(),
                                                arguments: arguments.clone(),
                                                output: String::new(),
                                                status: "running".into(),
                                            });
                                        }
                                    }
                                    send_ws_json(
                                        &out_fwd,
                                        &json!({
                                            "type": "tool_started",
                                            "session_id": sid_fwd,
                                            "turn_id": turn_fwd,
                                            "call_id": call_id,
                                            "name": name,
                                            "detail": detail,
                                            "arguments": arguments,
                                        }),
                                    );
                                }
                                AcpEvent::ToolFinished {
                                    call_id,
                                    name,
                                    detail,
                                    output,
                                    ok,
                                } => {
                                    let status_str = if ok { "completed" } else { "failed" };
                                    {
                                        let mut guard = tools_acc_fwd
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        if let Some(existing) =
                                            guard.iter_mut().find(|t| t.call_id == call_id)
                                        {
                                            existing.name = name.clone();
                                            existing.detail = detail.clone();
                                            existing.output = output.clone();
                                            existing.status = status_str.into();
                                        } else {
                                            guard.push(StoredToolCall {
                                                call_id: call_id.clone(),
                                                name: name.clone(),
                                                detail: detail.clone(),
                                                arguments: json!({}),
                                                output: output.clone(),
                                                status: status_str.into(),
                                            });
                                        }
                                    }
                                    send_ws_json(
                                        &out_fwd,
                                        &json!({
                                            "type": "tool_finished",
                                            "session_id": sid_fwd,
                                            "turn_id": turn_fwd,
                                            "call_id": call_id,
                                            "name": name,
                                            "detail": detail,
                                            "output": output,
                                            "ok": ok,
                                        }),
                                    );
                                }
                            }
                        }
                    });

                    let result = acp_c
                        .runtime
                        .run_turn(req, Some(ev_tx), Some(&mut cancel_rx))
                        .await;
                    let _ = forward_task.await;

                    {
                        let mut cancels = acp_c
                            .active_cancels
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        cancels.remove(&sid_c);
                    }

                    let recorded_tools = tools_acc
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let finished_at = now_secs();

                    match result {
                        Ok(outcome) => {
                            let assistant_msg = StoredChatMessage {
                                id: turn_id_c.clone(),
                                role: "assistant".into(),
                                content: outcome.content.clone(),
                                thinking: outcome.thinking.clone(),
                                tools: recorded_tools,
                                created_at: finished_at,
                                stop_reason: Some(outcome.stop_reason.clone()),
                                error: None,
                                usage: outcome.usage.clone(),
                                model: outcome.current_model.clone(),
                                mode: outcome.current_mode.clone(),
                            };
                            {
                                let mut guard =
                                    acp_c.sessions.write().unwrap_or_else(|e| e.into_inner());
                                if let Some(sess) = guard.get_mut(&sid_c) {
                                    if !outcome.session_id.is_empty() {
                                        sess.acp_session_id = Some(outcome.session_id.clone());
                                    }
                                    if outcome.current_mode.is_some() {
                                        sess.mode = outcome.current_mode.clone();
                                    }
                                    if outcome.current_model.is_some() {
                                        sess.model = outcome.current_model.clone();
                                    }
                                    sess.updated_at = finished_at;
                                    sess.messages.push(assistant_msg);
                                    if sess.messages.len() > MAX_MESSAGES_PER_SESSION {
                                        let excess = sess.messages.len() - MAX_MESSAGES_PER_SESSION;
                                        sess.messages.drain(..excess);
                                    }
                                    acp_c.persist_locked(&guard);
                                }
                            }
                            let refreshed_agent = acp_c.runtime.get_agent(&acp_agent_c);
                            push_catalog_update_to_control_plane(&st_c);
                            send_ws_json(
                                &out_c,
                                &json!({
                                    "type": "turn_done",
                                    "session_id": sid_c,
                                    "turn_id": turn_id_c,
                                    "acp_session_id": outcome.session_id,
                                    "content": outcome.content,
                                    "thinking": outcome.thinking,
                                    "stop_reason": outcome.stop_reason,
                                    "reused_session": outcome.reused_session,
                                    "usage": outcome.usage,
                                    "current_mode": outcome.current_mode,
                                    "current_model": outcome.current_model,
                                    "agent": refreshed_agent,
                                    "active_pool_count": acp_c.runtime.active_pool_count(),
                                    "sessions": acp_c.list_session_summaries(),
                                }),
                            );
                        }
                        Err(err) => {
                            let err_str = err.to_string();
                            debug!(session_id = %sid_c, error = %err_str, "acp turn ended with error");
                            let assistant_msg = StoredChatMessage {
                                id: turn_id_c.clone(),
                                role: "assistant".into(),
                                content: String::new(),
                                thinking: String::new(),
                                tools: recorded_tools,
                                created_at: finished_at,
                                stop_reason: None,
                                error: Some(err_str.clone()),
                                usage: None,
                                model: None,
                                mode: None,
                            };
                            {
                                let mut guard =
                                    acp_c.sessions.write().unwrap_or_else(|e| e.into_inner());
                                if let Some(sess) = guard.get_mut(&sid_c) {
                                    sess.updated_at = finished_at;
                                    sess.messages.push(assistant_msg);
                                    acp_c.persist_locked(&guard);
                                }
                            }
                            send_ws_json(
                                &out_c,
                                &json!({
                                    "type": "turn_error",
                                    "session_id": sid_c,
                                    "turn_id": turn_id_c,
                                    "error": err_str,
                                    "sessions": acp_c.list_session_summaries(),
                                }),
                            );
                        }
                    }
                });
            }
        }
    }

    for sid in owned_sessions {
        acp.cancel_session(&sid);
    }
    drop(out_tx);
    let _ = writer_task.await;
}

fn send_ws_json(tx: &mpsc::UnboundedSender<String>, val: &Value) {
    match serde_json::to_string(val) {
        Ok(s) => {
            let _ = tx.send(s);
        }
        Err(e) => warn!("failed to serialize acp ws event: {e}"),
    }
}
