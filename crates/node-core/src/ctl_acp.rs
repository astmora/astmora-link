//! Remote ACP CLI subcommands (`moralink acp ...`) over the MoraLink control plane.
//!
//! Exposes:
//! - `moralink acp list <asset>`
//! - `moralink acp probe <asset> <acp_agent>`
//! - `moralink acp close <asset> --agent-id <id> --window-id <wid>`
//! - `moralink acp turn <asset>` (NDJSON streaming over stdin/stdout)

use crate::client::{HttpControlClient, NodeCoreError};
use crate::ctl_ops::resolve_asset_summary;
use clap::{Args, Subcommand};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::io::Write as _;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::{
    Error as WsError, Message, client::IntoClientRequest, http::HeaderValue,
};
use uuid::Uuid;

#[derive(Args, Debug)]
pub struct AcpArgs {
    #[command(subcommand)]
    pub sub: AcpSubCmd,
}

#[derive(Subcommand, Debug)]
pub enum AcpSubCmd {
    /// List available ACP agents on a target asset.
    List {
        asset: String,
        #[arg(long)]
        refresh: bool,
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
    },
    /// Probe an ACP agent on a target asset for supported modes and models.
    Probe {
        asset: String,
        acp_agent: String,
        #[arg(long)]
        refresh: bool,
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
    },
    /// Close pooled ACP subprocesses for `(agent_id, window_id)` on a target asset.
    Close {
        asset: String,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        window_id: String,
    },
    /// Run a streaming Remote ACP turn (reads request JSON from stdin, emits NDJSON events on stdout).
    Turn {
        asset: String,
        #[arg(long, env = "ASTMORA_AI", default_value_t = false)]
        ai: bool,
        #[arg(long)]
        turn_id: Option<String>,
    },
}

fn print_val(val: &impl serde::Serialize, pretty: bool) {
    let s = if pretty {
        serde_json::to_string_pretty(val).unwrap_or_default()
    } else {
        serde_json::to_string(val).unwrap_or_default()
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{s}");
}

async fn resolve_asset_id_via_catalog(
    http: &HttpControlClient,
    access_key: &str,
    query: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let assets = http.list_assets(access_key).await?;
    let found = resolve_asset_summary(&assets, query).map_err(std::io::Error::other)?;
    Ok(found.id.clone())
}

pub async fn list_acp_with_fallback(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    refresh: bool,
    ai: bool,
) -> Result<Value, Box<dyn std::error::Error>> {
    match http.list_acp_agents(access_key, asset, refresh, ai).await {
        Ok(val) => Ok(val),
        Err(NodeCoreError::ServerHttp { status: 404, .. }) => {
            let resolved = resolve_asset_id_via_catalog(http, access_key, asset).await?;
            if resolved == asset.trim() {
                return Err(Box::new(std::io::Error::other(format!(
                    "asset '{asset}' not found (404)"
                ))));
            }
            Ok(http
                .list_acp_agents(access_key, &resolved, refresh, ai)
                .await?)
        }
        Err(err) => Err(Box::new(err)),
    }
}

pub async fn probe_acp_with_fallback(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    acp_agent: &str,
    refresh: bool,
    ai: bool,
) -> Result<Value, Box<dyn std::error::Error>> {
    match http
        .probe_acp_agent(access_key, asset, acp_agent, refresh, ai)
        .await
    {
        Ok(val) => Ok(val),
        Err(NodeCoreError::ServerHttp { status: 404, .. }) => {
            let resolved = resolve_asset_id_via_catalog(http, access_key, asset).await?;
            if resolved == asset.trim() {
                return Err(Box::new(std::io::Error::other(format!(
                    "asset '{asset}' not found (404)"
                ))));
            }
            Ok(http
                .probe_acp_agent(access_key, &resolved, acp_agent, refresh, ai)
                .await?)
        }
        Err(err) => Err(Box::new(err)),
    }
}

pub async fn close_acp_with_fallback(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    agent_id: &str,
    window_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    match http
        .close_acp_window(access_key, asset, agent_id, window_id)
        .await
    {
        Ok(val) => Ok(val),
        Err(NodeCoreError::ServerHttp { status: 404, .. }) => {
            let resolved = resolve_asset_id_via_catalog(http, access_key, asset).await?;
            if resolved == asset.trim() {
                return Err(Box::new(std::io::Error::other(format!(
                    "asset '{asset}' not found (404)"
                ))));
            }
            Ok(http
                .close_acp_window(access_key, &resolved, agent_id, window_id)
                .await?)
        }
        Err(err) => Err(Box::new(err)),
    }
}

pub async fn run_acp_command(
    http: &HttpControlClient,
    access_key: &str,
    args: AcpArgs,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match args.sub {
        AcpSubCmd::List { asset, refresh, ai } => {
            let val = list_acp_with_fallback(http, access_key, &asset, refresh, ai).await?;
            print_val(&val, pretty);
        }
        AcpSubCmd::Probe {
            asset,
            acp_agent,
            refresh,
            ai,
        } => {
            let val =
                probe_acp_with_fallback(http, access_key, &asset, &acp_agent, refresh, ai).await?;
            print_val(&val, pretty);
        }
        AcpSubCmd::Close {
            asset,
            agent_id,
            window_id,
        } => {
            let val =
                close_acp_with_fallback(http, access_key, &asset, &agent_id, &window_id).await?;
            print_val(&val, pretty);
        }
        AcpSubCmd::Turn { asset, ai, turn_id } => {
            run_acp_turn_stream(
                http,
                access_key,
                &asset,
                ai,
                turn_id,
                tokio::io::stdin(),
                tokio::io::stdout(),
            )
            .await?;
        }
    }
    Ok(())
}

async fn connect_acp_ws(
    http: &HttpControlClient,
    access_key: &str,
    asset_id: &str,
    ai: bool,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsError,
> {
    let ws_url = http
        .acp_ws_url(asset_id, ai)
        .map_err(|e| WsError::Io(std::io::Error::other(e.to_string())))?;
    let mut ws_req = ws_url.into_client_request()?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {}", access_key.trim()))
        .map_err(|e| WsError::Io(std::io::Error::other(format!("invalid access key: {e}"))))?;
    ws_req.headers_mut().insert("Authorization", auth_val);

    let (ws_stream, _) = tokio::time::timeout(
        Duration::from_secs(12),
        tokio_tungstenite::connect_async(ws_req),
    )
    .await
    .map_err(|_| WsError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, "WS connect timeout")))??;
    Ok(ws_stream)
}

async fn connect_acp_ws_with_fallback(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    ai: bool,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Box<dyn std::error::Error>,
> {
    match connect_acp_ws(http, access_key, asset, ai).await {
        Ok(stream) => Ok(stream),
        Err(WsError::Http(resp)) if resp.status().as_u16() == 404 => {
            let resolved = resolve_asset_id_via_catalog(http, access_key, asset).await?;
            if resolved == asset.trim() {
                return Err(Box::new(std::io::Error::other(format!(
                    "asset '{asset}' not found (404)"
                ))));
            }
            Ok(connect_acp_ws(http, access_key, &resolved, ai).await?)
        }
        Err(err) => Err(Box::new(err)),
    }
}

pub async fn run_acp_turn_stream<R, W>(
    http: &HttpControlClient,
    access_key: &str,
    asset: &str,
    ai: bool,
    turn_id_override: Option<String>,
    stdin: R,
    mut stdout: W,
) -> Result<(), Box<dyn std::error::Error>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(stdin).lines();
    let first_line = loop {
        match lines.next_line().await? {
            Some(line) => {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    break trimmed.to_owned();
                }
            }
            None => {
                return Err("missing ACP turn request JSON on stdin".into());
            }
        }
    };

    let first_val: Value = serde_json::from_str(&first_line)?;
    let (turn_id, request) =
        if first_val.get("type").and_then(Value::as_str) == Some("acp_turn_start") {
            let req = first_val
                .get("request")
                .cloned()
                .ok_or("acp_turn_start frame missing `request`")?;
            let tid = turn_id_override
                .or_else(|| {
                    first_val
                        .get("turnId")
                        .or_else(|| first_val.get("turn_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| format!("ml-acp-{}", Uuid::now_v7().simple()));
            (tid, req)
        } else {
            let tid = turn_id_override
                .unwrap_or_else(|| format!("ml-acp-{}", Uuid::now_v7().simple()));
            (tid, first_val)
        };

    let ws_stream = connect_acp_ws_with_fallback(http, access_key, asset, ai).await?;
    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    let start_frame = json!({
        "type": "acp_turn_start",
        "turnId": turn_id,
        "request": request,
    });
    ws_tx.send(Message::Text(start_frame.to_string())).await?;

    let mut stdin_open = true;
    loop {
        tokio::select! {
            biased;
            line_res = lines.next_line(), if stdin_open => {
                match line_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                            let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
                            let op = val.get("op").and_then(Value::as_str).unwrap_or("");
                            let frame_tid = val
                                .get("turnId")
                                .or_else(|| val.get("turn_id"))
                                .and_then(Value::as_str);
                            if (kind == "acp_turn_cancel" || op == "cancel")
                                && frame_tid.is_none_or(|t| t == turn_id)
                            {
                                let cancel_frame = json!({
                                    "type": "acp_turn_cancel",
                                    "turnId": turn_id,
                                });
                                let _ = ws_tx
                                    .send(Message::Text(cancel_frame.to_string()))
                                    .await;
                            }
                        }
                    }
                    Ok(None) | Err(_) => {
                        // Stdin EOF must NOT cancel the turn; keep streaming WS until acp_turn_done.
                        stdin_open = false;
                    }
                }
            }
            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws_tx.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Text(text))) => {
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
                        let frame_tid = val
                            .get("turnId")
                            .or_else(|| val.get("turn_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if matches!(kind, "acp_event" | "acp_turn_done") && frame_tid == turn_id {
                            let mut out_line = serde_json::to_string(&val)?;
                            out_line.push('\n');
                            stdout.write_all(out_line.as_bytes()).await?;
                            stdout.flush().await?;
                            if kind == "acp_turn_done" {
                                let _ = ws_tx.close().await;
                                return Ok(());
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        let err_frame = json!({
                            "type": "acp_turn_done",
                            "turnId": turn_id,
                            "ok": false,
                            "error": "MoraLink 节点在 ACP 轮次完成前断开了连接",
                        });
                        let mut out_line = serde_json::to_string(&err_frame)?;
                        out_line.push('\n');
                        stdout.write_all(out_line.as_bytes()).await?;
                        stdout.flush().await?;
                        return Ok(());
                    }
                    Some(Err(err)) => {
                        let err_frame = json!({
                            "type": "acp_turn_done",
                            "turnId": turn_id,
                            "ok": false,
                            "error": format!("读取 MoraLink 远程 ACP 流失败: {err}"),
                        });
                        let mut out_line = serde_json::to_string(&err_frame)?;
                        out_line.push('\n');
                        stdout.write_all(out_line.as_bytes()).await?;
                        stdout.flush().await?;
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{
            Path as AxumPath, State,
            ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade},
        },
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct MockAcpState {
        expected_key: String,
        closes: Arc<Mutex<Vec<(String, String)>>>,
        saw_cancel: Arc<Mutex<bool>>,
    }

    async fn mock_assets(
        State(st): State<MockAcpState>,
        headers: HeaderMap,
    ) -> Result<Json<Value>, StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != format!("Bearer {}", st.expected_key) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(json!([{
            "id": "asset-pc-1",
            "kind": "desktop",
            "name": "Office-Linux",
            "alias": "office",
            "is_primary_node": true,
            "online": true,
            "target_proto": "tcp"
        }])))
    }

    async fn mock_acp_list(
        State(st): State<MockAcpState>,
        AxumPath(asset_id): AxumPath<String>,
        headers: HeaderMap,
    ) -> Result<Json<Value>, StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != format!("Bearer {}", st.expected_key) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if asset_id != "asset-pc-1" {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(Json(json!({
            "ok": true,
            "online": true,
            "agents": [{ "id": "codex", "available": true }]
        })))
    }

    async fn mock_acp_probe(
        State(st): State<MockAcpState>,
        AxumPath(asset_id): AxumPath<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Result<Json<Value>, StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != format!("Bearer {}", st.expected_key) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if asset_id != "asset-pc-1" {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(Json(json!({
            "ok": true,
            "agent": { "id": body["acp_agent"], "probed": true },
            "agents": [{ "id": body["acp_agent"], "probed": true }]
        })))
    }

    async fn mock_acp_close(
        State(st): State<MockAcpState>,
        AxumPath(asset_id): AxumPath<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Result<Json<Value>, StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != format!("Bearer {}", st.expected_key) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if asset_id != "asset-pc-1" {
            return Err(StatusCode::NOT_FOUND);
        }
        st.closes.lock().unwrap().push((
            body["agent_id"].as_str().unwrap_or("").to_owned(),
            body["window_id"].as_str().unwrap_or("").to_owned(),
        ));
        Ok(Json(json!({ "ok": true, "delivered": true })))
    }

    async fn mock_acp_ws(
        State(st): State<MockAcpState>,
        AxumPath(asset_id): AxumPath<String>,
        headers: HeaderMap,
        ws: WebSocketUpgrade,
    ) -> Result<impl IntoResponse, StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != format!("Bearer {}", st.expected_key) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if asset_id != "asset-pc-1" {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(ws.on_upgrade(move |socket| handle_mock_ws(socket, st)))
    }

    async fn handle_mock_ws(socket: WebSocket, st: MockAcpState) {
        let (mut tx, mut rx) = socket.split();
        let _ = tx
            .send(AxumWsMsg::Text(
                json!({ "type": "ready", "online": true }).to_string().into(),
            ))
            .await;
        while let Some(Ok(AxumWsMsg::Text(raw))) = rx.next().await {
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            match val.get("type").and_then(Value::as_str) {
                Some("acp_turn_start") => {
                    let tid = val["turnId"].as_str().unwrap_or("").to_owned();
                    let prompt = val["request"]["prompt"].as_str().unwrap_or("").to_owned();
                    if prompt == "wait-cancel" {
                        let _ = tx
                            .send(AxumWsMsg::Text(
                                json!({
                                    "type": "acp_event",
                                    "turnId": tid,
                                    "event": { "kind": "thinking_delta", "delta": "waiting" }
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        continue;
                    }
                    let _ = tx
                        .send(AxumWsMsg::Text(
                            json!({
                                "type": "acp_event",
                                "turnId": tid,
                                "event": { "kind": "answer_delta", "delta": "hi" }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    let _ = tx
                        .send(AxumWsMsg::Text(
                            json!({
                                "type": "acp_turn_done",
                                "turnId": tid,
                                "ok": true,
                                "outcome": { "content": "hi" }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    break;
                }
                Some("acp_turn_cancel") => {
                    *st.saw_cancel.lock().unwrap() = true;
                    let tid = val["turnId"].as_str().unwrap_or("").to_owned();
                    let _ = tx
                        .send(AxumWsMsg::Text(
                            json!({
                                "type": "acp_turn_done",
                                "turnId": tid,
                                "ok": false,
                                "error": "stopped"
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    break;
                }
                _ => {}
            }
        }
    }

    async fn spawn_mock_server() -> (String, MockAcpState, tokio::task::JoinHandle<()>) {
        let state = MockAcpState {
            expected_key: "mlk_test".into(),
            ..Default::default()
        };
        let app = Router::new()
            .route("/api/v1/assets", get(mock_assets))
            .route("/api/v1/assets/{id}/acp/agents", get(mock_acp_list))
            .route("/api/v1/assets/{id}/acp/probe", post(mock_acp_probe))
            .route("/api/v1/assets/{id}/acp/close", post(mock_acp_close))
            .route("/ws/v1/assets/{id}/acp", get(mock_acp_ws))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), state, handle)
    }

    #[tokio::test]
    async fn acp_list_probe_close_and_streaming_turn_work_with_alias_fallback() {
        let (base_url, st, srv) = spawn_mock_server().await;
        let http = HttpControlClient::new(&base_url);

        let list = list_acp_with_fallback(&http, "mlk_test", "office", false, true)
            .await
            .unwrap();
        assert_eq!(list["agents"][0]["id"], "codex");

        let probed = probe_acp_with_fallback(&http, "mlk_test", "asset-pc-1", "codex", true, true)
            .await
            .unwrap();
        assert_eq!(probed["agent"]["probed"], true);

        let closed = close_acp_with_fallback(&http, "mlk_test", "Office-Linux", "codex", "main")
            .await
            .unwrap();
        assert_eq!(closed["ok"], true);
        assert_eq!(st.closes.lock().unwrap().len(), 1);

        // 1. Streaming turn succeeds even when stdin hits EOF immediately after start line.
        let input = serde_json::to_string(&json!({
            "type": "acp_turn_start",
            "turnId": "t-1",
            "request": { "acp_agent": "codex", "prompt": "hello" }
        }))
        .unwrap()
            + "\n";
        let mut out_buf = Vec::new();
        run_acp_turn_stream(
            &http,
            "mlk_test",
            "office",
            true,
            None,
            std::io::Cursor::new(input),
            &mut out_buf,
        )
        .await
        .unwrap();
        let out_str = String::from_utf8(out_buf).unwrap();
        let lines: Vec<Value> = out_str
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["type"], "acp_event");
        assert_eq!(lines[1]["type"], "acp_turn_done");
        assert_eq!(lines[1]["ok"], true);

        // 2. Streaming turn forwards acp_turn_cancel frame.
        let (mut tx_in, rx_in) = tokio::io::duplex(1024);
        let (tx_out, rx_out) = tokio::io::duplex(4096);
        let http_clone = HttpControlClient::new(&base_url);
        let turn_task = tokio::spawn(async move {
            run_acp_turn_stream(
                &http_clone,
                "mlk_test",
                "asset-pc-1",
                true,
                None,
                rx_in,
                tx_out,
            )
            .await
            .unwrap();
        });
        let start_line = serde_json::to_string(&json!({
            "type": "acp_turn_start",
            "turnId": "t-cancel",
            "request": { "acp_agent": "codex", "prompt": "wait-cancel" }
        }))
        .unwrap()
            + "\n";
        tx_in.write_all(start_line.as_bytes()).await.unwrap();
        tx_in.flush().await.unwrap();

        let mut out_lines = BufReader::new(rx_out).lines();
        let ev1: Value = serde_json::from_str(&out_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(ev1["type"], "acp_event");

        let cancel_line = serde_json::to_string(&json!({
            "type": "acp_turn_cancel",
            "turnId": "t-cancel"
        }))
        .unwrap()
            + "\n";
        tx_in.write_all(cancel_line.as_bytes()).await.unwrap();
        tx_in.flush().await.unwrap();

        let done: Value = serde_json::from_str(&out_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(done["type"], "acp_turn_done");
        assert_eq!(done["ok"], false);
        assert_eq!(done["error"], "stopped");
        assert!(*st.saw_cancel.lock().unwrap());
        turn_task.await.unwrap();

        srv.abort();
    }
}
