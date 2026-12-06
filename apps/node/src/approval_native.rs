//! Desktop background watcher for cross-device Ops human approvals (`/ws/v1/ops/approvals`).
//!
//! Keeps `MoraLink` registered as an online human approver even when the Web Console browser window
//! is closed or minimized to the system tray, deduplicating concurrent requests into a single
//! ordered queue and driving native OS tray balloons + native topmost approval dialogs.

use astmora_node_core::UnifiedDesktopState;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tracing::{debug, info};

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeApprovalCard {
    pub id: String,
    #[serde(default)]
    pub asset_name: String,
    #[serde(default)]
    pub driver_kind: String,
    #[serde(default)]
    pub command_preview: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub unauthorizable: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default = "default_waiters_count")]
    pub waiters_count: usize,
    #[serde(default)]
    pub review_mode: Option<String>,
    #[serde(default)]
    pub agent_risk_flagged: bool,
    #[serde(default)]
    pub disable_24h_grant: bool,
    #[serde(default)]
    pub risk_level: String,
    #[serde(default)]
    pub command_summary: String,
    #[serde(default)]
    pub risk_detail: String,
    #[serde(default)]
    pub recommendation: String,
}

impl NativeApprovalCard {
    /// Returns `(risk_level, command_summary, risk_detail, recommendation)`, falling back cleanly
    /// if the connected server is an older build without advisory fields.
    #[allow(dead_code)]
    pub fn effective_advisory(&self) -> (String, String, String, String) {
        if !self.command_summary.trim().is_empty() && !self.risk_detail.trim().is_empty() {
            let lv = if self.risk_level.trim().is_empty() {
                "medium".to_string()
            } else {
                self.risk_level.trim().to_ascii_lowercase()
            };
            let rec = if self.recommendation.trim().is_empty() {
                match lv.as_str() {
                    "low" => "建议允许：只读检查命令，无破坏性影响".to_string(),
                    "high" => "高危预警：请核对影响范围，必要时直接拒绝".to_string(),
                    "critical" => "强烈建议拒绝：极高破坏性/不可逆操作".to_string(),
                    _ => "谨慎确认：请核对目标资产与命令参数后决定".to_string(),
                }
            } else {
                self.recommendation.clone()
            };
            return (
                lv,
                self.command_summary.clone(),
                self.risk_detail.clone(),
                rec,
            );
        }
        // Lightweight client-side fallback for older servers.
        let lower = self.command_preview.trim().to_ascii_lowercase();
        let (lv, sum, det, rec) = if lower.contains("rm -rf")
            || lower.contains("mkfs")
            || lower.contains("drop table")
            || lower.contains("drop database")
            || lower.contains("flushall")
        {
            (
                "critical",
                "高危破坏性删除或清空操作",
                "极高风险：可能导致数据不可逆丢失。",
                "强烈建议拒绝：非明确指令请立即拒绝",
            )
        } else if lower.starts_with("docker ps")
            || lower.starts_with("docker logs")
            || lower.starts_with("docker images")
            || lower.starts_with("ls")
            || lower.starts_with("ps ")
            || lower == "ps"
            || lower.starts_with("uptime")
            || lower.starts_with("df ")
            || lower.starts_with("free")
            || lower.starts_with("systemctl status")
            || lower.starts_with("journalctl")
            || lower.starts_with("select ")
        {
            (
                "low",
                "只读状态检查或查询命令",
                "纯只读操作，不会修改系统配置或中断业务。",
                "建议允许：只读安全命令",
            )
        } else {
            (
                "medium",
                "执行远端运维命令",
                "可能产生状态变更，请人工核对命令意图后再决定。",
                "谨慎确认：核对目标资产与参数后允许",
            )
        };
        (
            lv.to_string(),
            sum.to_string(),
            det.to_string(),
            rec.to_string(),
        )
    }
}

fn default_waiters_count() -> usize {
    1
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ApprovalWsEnvelope {
    Snapshot {
        #[serde(default)]
        pending: Vec<NativeApprovalCard>,
    },
    Pending(NativeApprovalCard),
    Resolved {
        id: String,
    },
    Expired {
        id: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Default)]
struct QueueInner {
    items: Vec<NativeApprovalCard>,
    notified_ids: HashSet<String>,
    last_balloon_at: Option<Instant>,
}

/// Thread-safe live queue of pending human-approval cards synchronized over `/ws/v1/ops/approvals`.
#[derive(Clone, Default)]
pub struct ApprovalQueueStore {
    inner: Arc<Mutex<QueueInner>>,
}

impl ApprovalQueueStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn unix_now_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    pub fn snapshot(&self) -> Vec<NativeApprovalCard> {
        let now = Self::unix_now_secs();
        let mut g = self.inner.lock().unwrap();
        g.items.retain(|c| c.expires_at == 0 || c.expires_at > now - 1);
        g.items.clone()
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.snapshot().len()
    }

    #[allow(dead_code)]
    pub fn prune_expired(&self) -> bool {
        let now = Self::unix_now_secs();
        let mut g = self.inner.lock().unwrap();
        let before = g.items.len();
        g.items.retain(|c| c.expires_at == 0 || c.expires_at > now - 1);
        g.items.len() != before
    }

    pub fn replace_snapshot(&self, pending: Vec<NativeApprovalCard>) -> bool {
        let now = Self::unix_now_secs();
        let mut g = self.inner.lock().unwrap();
        let mut has_new = false;
        let filtered: Vec<NativeApprovalCard> = pending
            .into_iter()
            .filter(|c| c.expires_at == 0 || c.expires_at > now - 1)
            .collect();
        for c in &filtered {
            if g.notified_ids.insert(c.id.clone()) {
                has_new = true;
            }
        }
        g.items = filtered;
        if g.notified_ids.len() > 256 {
            let live: HashSet<String> = g.items.iter().map(|c| c.id.clone()).collect();
            g.notified_ids = live;
        }
        has_new
    }

    pub fn upsert(&self, card: NativeApprovalCard) -> bool {
        let mut g = self.inner.lock().unwrap();
        let is_new = g.notified_ids.insert(card.id.clone());
        if let Some(slot) = g.items.iter_mut().find(|c| c.id == card.id) {
            *slot = card;
        } else {
            g.items.push(card);
        }
        is_new
    }

    pub fn remove_by_id(&self, id: &str) -> bool {
        let mut g = self.inner.lock().unwrap();
        let before = g.items.len();
        g.items.retain(|c| c.id != id);
        g.items.len() != before
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        g.items.clear();
    }

    /// Returns true at most once per `cooldown` so concurrent bursts (e.g. 5 parallel SSH calls)
    /// produce ONE clean OS tray balloon instead of spamming 5 stacked notifications.
    pub fn take_balloon_slot(&self, cooldown: Duration) -> bool {
        let mut g = self.inner.lock().unwrap();
        let now = Instant::now();
        if g.last_balloon_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < cooldown)
        {
            return false;
        }
        g.last_balloon_at = Some(now);
        true
    }
}

pub type ApprovalNotifyCallback = Arc<dyn Fn(bool) + Send + Sync>;

fn current_server_and_key(state: &UnifiedDesktopState) -> Option<(String, String)> {
    let server = state.current_server_url()?;
    let key = state
        .config
        .read()
        .unwrap()
        .access_key
        .clone()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())?;
    Some((server.trim_end_matches('/').to_string(), key))
}

fn http_to_ws_approvals_url(server_url: &str, access_key: &str) -> String {
    let base = server_url.trim_end_matches('/');
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        format!("ws://{base}")
    };
    let encoded_tok = url_encode_query_value(access_key);
    format!("{ws_base}/ws/v1/ops/approvals?token={encoded_tok}")
}

fn url_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Submits a human approval decision (`allow_once` | `allow_24h` | `deny`) directly to Control Plane.
#[allow(dead_code)]
pub async fn resolve_approval_http(
    state: &UnifiedDesktopState,
    queue: &ApprovalQueueStore,
    card_id: &str,
    decision: &str,
) -> Result<(), String> {
    let Some((server_url, access_key)) = current_server_and_key(state) else {
        return Err("尚未登录控制面，无法提交审核结果".into());
    };
    let url = format!(
        "{server_url}/api/v1/ops/approvals/{}/resolve",
        url_encode_query_value(card_id)
    );
    let resp = state
        .http_client
        .post(&url)
        .header("Authorization", format!("Bearer {access_key}"))
        .header("User-Agent", "MoraLink-Desktop-Tray/0.1")
        .json(&serde_json::json!({
            "decision": decision,
            "ai": false
        }))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("提交审批请求失败: {e}"))?;

    // Optimistically remove on 2xx or 404/410 (already expired/resolved on another device).
    let status = resp.status();
    if status.is_success() || status.as_u16() == 404 || status.as_u16() == 410 {
        queue.remove_by_id(card_id);
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    Err(format!("服务端返回 HTTP {}: {}", status.as_u16(), body))
}

/// Spawns the persistent background `/ws/v1/ops/approvals` watcher.
/// Automatically reconnects across server changes, login/logout, and transient disconnects.
pub fn spawn_desktop_approval_watcher(
    state: Arc<UnifiedDesktopState>,
    queue: ApprovalQueueStore,
    mut shutdown_rx: watch::Receiver<bool>,
    on_change: ApprovalNotifyCallback,
) {
    tokio::spawn(async move {
        let mut backoff_secs: u64 = 1;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let Some((server_url, access_key)) = current_server_and_key(&state) else {
                queue.clear();
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(3)) => continue,
                }
            };

            let ws_url = http_to_ws_approvals_url(&server_url, &access_key);
            let connect_res = tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = tokio_tungstenite::connect_async(&ws_url) => res,
            };

            match connect_res {
                Ok((ws_stream, _)) => {
                    backoff_secs = 1;
                    info!(server = %server_url, "desktop native approval watcher connected");
                    let (mut tx, mut rx) = ws_stream.split();
                    let mut ping_tick = tokio::time::interval(Duration::from_secs(25));
                    ping_tick.tick().await;
                    let mut creds_tick = tokio::time::interval(Duration::from_secs(5));
                    creds_tick.tick().await;

                    loop {
                        tokio::select! {
                            _ = shutdown_rx.changed() => {
                                let _ = tx.send(TungMsg::Close(None)).await;
                                return;
                            }
                            _ = creds_tick.tick() => {
                                if current_server_and_key(&state).as_ref() != Some(&(server_url.clone(), access_key.clone())) {
                                    let _ = tx.send(TungMsg::Close(None)).await;
                                    break;
                                }
                            }
                            _ = ping_tick.tick() => {
                                if tx.send(TungMsg::Text("{\"type\":\"ping\"}".into())).await.is_err() {
                                    break;
                                }
                            }
                            frame = rx.next() => {
                                match frame {
                                    Some(Ok(TungMsg::Text(txt))) => {
                                        if let Ok(env) = serde_json::from_str::<ApprovalWsEnvelope>(&txt) {
                                            match env {
                                                ApprovalWsEnvelope::Snapshot { pending } => {
                                                    let has_new = queue.replace_snapshot(pending);
                                                    on_change(has_new);
                                                }
                                                ApprovalWsEnvelope::Pending(card) => {
                                                    let is_new = queue.upsert(card);
                                                    on_change(is_new);
                                                }
                                                ApprovalWsEnvelope::Resolved { id }
                                                | ApprovalWsEnvelope::Expired { id } => {
                                                    if queue.remove_by_id(&id) {
                                                        on_change(false);
                                                    }
                                                }
                                                ApprovalWsEnvelope::Other => {}
                                            }
                                        }
                                    }
                                    Some(Ok(TungMsg::Ping(p))) => {
                                        let _ = tx.send(TungMsg::Pong(p)).await;
                                    }
                                    Some(Ok(TungMsg::Close(_))) | None => break,
                                    Some(Err(e)) => {
                                        debug!("desktop approval watcher ws error: {e}");
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    debug!(server = %server_url, retry_secs = backoff_secs, "desktop approval watcher connect failed: {e}");
                }
            }

            tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {
                    backoff_secs = (backoff_secs * 2).min(20);
                }
            }
        }
    });
}

/// Sends a best-effort Linux desktop notification via `notify-send` when new approvals arrive.
#[cfg(target_os = "linux")]
pub fn send_linux_approval_notification(queue: &ApprovalQueueStore) {
    if !queue.take_balloon_slot(Duration::from_secs(3)) {
        return;
    }
    let items = queue.snapshot();
    let Some(first) = items.first() else {
        return;
    };
    let title = if items.len() > 1 {
        format!("MoraLink · 有 {} 条 AI 操作待人工审核", items.len())
    } else {
        format!("MoraLink · AI 操作待审核 ({})", first.asset_name)
    };
    let cmd_snip: String = first.command_preview.chars().take(120).collect();
    let body = format!(
        "[{}] {}\n请在 MoraLink 控制台确认或拒绝执行。",
        first.driver_kind.to_uppercase(),
        cmd_snip
    );
    let _ = std::process::Command::new("notify-send")
        .args(["-u", "critical", "-a", "MoraLink", &title, &body])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxDialogAction {
    AllowOnce,
    Allow24h,
    Deny,
    OpenConsole,
    Defer,
}

#[allow(dead_code)]
pub fn parse_zenity_decision(exit_code: Option<i32>, stdout: &str) -> LinuxDialogAction {
    match stdout.trim() {
        "拒绝执行" => LinuxDialogAction::Deny,
        "24小时内免审" => LinuxDialogAction::Allow24h,
        "打开主控台" => LinuxDialogAction::OpenConsole,
        _ if exit_code == Some(0) => LinuxDialogAction::AllowOnce,
        _ => LinuxDialogAction::Defer,
    }
}

#[allow(dead_code)]
pub fn parse_kdialog_decision(exit_code: Option<i32>) -> LinuxDialogAction {
    match exit_code {
        Some(0) => LinuxDialogAction::AllowOnce,
        Some(1) => LinuxDialogAction::Deny,
        _ => LinuxDialogAction::Defer,
    }
}

#[cfg(target_os = "linux")]
fn binary_exists_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
    })
}

/// Returns true if the Linux graphical environment exposes `zenity`, `kdialog`, or `notify-send`
/// so registering this daemon as an online approver actually surfaces prompts to the human user.
#[cfg(target_os = "linux")]
pub fn has_linux_approval_ui() -> bool {
    binary_exists_in_path("zenity")
        || binary_exists_in_path("kdialog")
        || binary_exists_in_path("notify-send")
}

#[cfg(target_os = "linux")]
fn format_linux_dialog_body(card: &NativeApprovalCard, total_pending: usize) -> String {
    let (risk_level, summary, risk_detail, recommendation) = card.effective_advisory();
    let risk_badge = match risk_level.as_str() {
        "low" => "低风险",
        "high" => "高风险",
        "critical" => "极高危",
        _ => "中风险",
    };
    let cmd_snip: String = card.command_preview.chars().take(420).collect();
    let mut lines = Vec::new();
    if total_pending > 1 {
        lines.push(format!("队列状态：当前共有 {} 条待审核请求", total_pending));
    }
    lines.push(format!(
        "目标资产：{} [{}]",
        card.asset_name,
        card.driver_kind.to_ascii_uppercase()
    ));
    lines.push(format!("风险等级：{}", risk_badge));
    lines.push(format!("命令用途：{}", summary));
    lines.push(format!("风险评估：{}", risk_detail));
    lines.push(format!("审核建议：{}", recommendation));
    if !card.reason.trim().is_empty() && card.reason.trim() != risk_detail.trim() {
        lines.push(format!("触发原因：{}", card.reason.trim()));
    }
    lines.push(String::new());
    lines.push("待执行命令（敏感凭据已脱敏）：".to_string());
    lines.push(cmd_snip);
    lines.join("\n")
}

#[cfg(target_os = "linux")]
async fn wait_child_until_card_gone(
    child: &mut tokio::process::Child,
    queue: &ApprovalQueueStore,
    card_id: &str,
    notify_rx: &mut watch::Receiver<u64>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Option<Option<i32>> {
    loop {
        tokio::select! {
            status = child.wait() => {
                return Some(status.ok().and_then(|s| s.code()));
            }
            _ = notify_rx.changed() => {
                if !queue.snapshot().iter().any(|c| c.id == card_id) {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return None;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                if !queue.snapshot().iter().any(|c| c.id == card_id) {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return None;
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return None;
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn prompt_linux_native_dialog(
    card: &NativeApprovalCard,
    total_pending: usize,
    queue: &ApprovalQueueStore,
    notify_rx: &mut watch::Receiver<u64>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Option<LinuxDialogAction> {
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let now = ApprovalQueueStore::unix_now_secs();
    let remaining = if card.expires_at > 0 {
        (card.expires_at - now).max(1)
    } else {
        60
    };
    let title = format!(
        "MoraLink 人工审核 · {} (剩余 {}s)",
        card.asset_name, remaining
    );
    let body = format_linux_dialog_body(card, total_pending);

    if binary_exists_in_path("zenity") {
        let mut cmd = Command::new("zenity");
        cmd.args([
            "--question",
            "--no-markup",
            "--width=560",
            "--title",
            &title,
            "--text",
            &body,
            "--ok-label=允许本次执行",
            "--cancel-label=稍后在主控台处理",
            "--extra-button=拒绝执行",
        ]);
        if !(card.unauthorizable || card.disable_24h_grant) {
            cmd.arg("--extra-button=24小时内免审");
        }
        cmd.arg("--extra-button=打开主控台");
        cmd.arg(format!("--timeout={}", remaining.min(120)));
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

        if let Ok(mut child) = cmd.spawn() {
            let mut stdout_pipe = child.stdout.take();
            let exit_opt =
                wait_child_until_card_gone(&mut child, queue, &card.id, notify_rx, shutdown_rx)
                    .await?;
            let mut out_str = String::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_string(&mut out_str).await;
            }
            return Some(parse_zenity_decision(exit_opt, &out_str));
        }
    }

    if binary_exists_in_path("kdialog") {
        let mut cmd = Command::new("kdialog");
        cmd.args([
            "--title",
            &title,
            "--yesnocancel",
            &body,
            "--yes-label",
            "允许本次执行",
            "--no-label",
            "拒绝执行",
            "--cancel-label",
            "稍后在主控台处理",
        ]);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        if let Ok(mut child) = cmd.spawn() {
            let exit_opt =
                wait_child_until_card_gone(&mut child, queue, &card.id, notify_rx, shutdown_rx)
                    .await?;
            return Some(parse_kdialog_decision(exit_opt));
        }
    }

    None
}

/// Drives native interactive Linux approval dialogs (`zenity` -> `kdialog` -> `notify-send` fallback),
/// closing stale dialogs automatically whenever a card is resolved or expires on another device.
#[cfg(target_os = "linux")]
pub fn spawn_linux_approval_driver(
    state: Arc<UnifiedDesktopState>,
    queue: ApprovalQueueStore,
    console_url: String,
    mut notify_rx: watch::Receiver<u64>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut deferred_ids: HashSet<String> = HashSet::new();
        let mut notified_fallback_ids: HashSet<String> = HashSet::new();
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let items = queue.snapshot();
            let live_ids: HashSet<String> = items.iter().map(|c| c.id.clone()).collect();
            deferred_ids.retain(|id| live_ids.contains(id));
            notified_fallback_ids.retain(|id| live_ids.contains(id));

            let next_card = items
                .iter()
                .find(|c| !deferred_ids.contains(&c.id))
                .cloned();
            if let Some(card) = next_card {
                let has_interactive_tool =
                    binary_exists_in_path("zenity") || binary_exists_in_path("kdialog");
                if has_interactive_tool {
                    match prompt_linux_native_dialog(
                        &card,
                        items.len(),
                        &queue,
                        &mut notify_rx,
                        &mut shutdown_rx,
                    )
                    .await
                    {
                        Some(LinuxDialogAction::AllowOnce) => {
                            let _ =
                                resolve_approval_http(&state, &queue, &card.id, "allow_once").await;
                            continue;
                        }
                        Some(LinuxDialogAction::Allow24h) => {
                            let _ =
                                resolve_approval_http(&state, &queue, &card.id, "allow_24h").await;
                            continue;
                        }
                        Some(LinuxDialogAction::Deny) => {
                            let _ = resolve_approval_http(&state, &queue, &card.id, "deny").await;
                            continue;
                        }
                        Some(LinuxDialogAction::OpenConsole) => {
                            let _ = std::process::Command::new("xdg-open")
                                .arg(&console_url)
                                .stdin(std::process::Stdio::null())
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .spawn();
                            deferred_ids.insert(card.id);
                            continue;
                        }
                        Some(LinuxDialogAction::Defer) => {
                            deferred_ids.insert(card.id);
                            continue;
                        }
                        None => {
                            // Card disappeared remotely or shutting down; re-evaluate queue immediately.
                            continue;
                        }
                    }
                } else if binary_exists_in_path("notify-send")
                    && !notified_fallback_ids.contains(&card.id)
                {
                    notified_fallback_ids.insert(card.id);
                    send_linux_approval_notification(&queue);
                }
            }

            tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = notify_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_card(id: &str, expires_at: i64) -> NativeApprovalCard {
        NativeApprovalCard {
            id: id.to_string(),
            asset_name: "relay-47".to_string(),
            driver_kind: "ssh".to_string(),
            command_preview: "systemctl status nginx".to_string(),
            reason: "全审核模式".to_string(),
            unauthorizable: false,
            created_at: expires_at - 60,
            expires_at,
            waiters_count: 1,
            review_mode: Some("all".to_string()),
            agent_risk_flagged: false,
            disable_24h_grant: true,
            risk_level: String::new(),
            command_summary: String::new(),
            risk_detail: String::new(),
            recommendation: String::new(),
        }
    }

    #[test]
    fn queue_dedupes_prunes_and_throttles_balloons() {
        let q = ApprovalQueueStore::new();
        let future = ApprovalQueueStore::unix_now_secs() + 120;
        assert!(q.upsert(sample_card("a1", future)));
        // Duplicate upsert for same ID should NOT trigger a new arrival notification.
        assert!(!q.upsert(sample_card("a1", future)));
        assert!(q.upsert(sample_card("a2", future)));
        assert_eq!(q.len(), 2);

        // Throttled balloon slot: first succeeds, immediate second is suppressed.
        assert!(q.take_balloon_slot(Duration::from_secs(3)));
        assert!(!q.take_balloon_slot(Duration::from_secs(3)));

        assert!(q.remove_by_id("a1"));
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn ws_url_encodes_token_and_switches_scheme() {
        assert_eq!(
            http_to_ws_approvals_url("https://moralink.example/", "ak_1+2/3"),
            "wss://moralink.example/ws/v1/ops/approvals?token=ak_1%2B2%2F3"
        );
        assert_eq!(
            http_to_ws_approvals_url("http://198.51.100.18:16888", "tok_abc"),
            "ws://198.51.100.18:16888/ws/v1/ops/approvals?token=tok_abc"
        );
    }

    #[test]
    fn linux_dialog_parsers_map_buttons_and_cancel_safely() {
        assert_eq!(
            parse_zenity_decision(Some(0), ""),
            LinuxDialogAction::AllowOnce
        );
        assert_eq!(
            parse_zenity_decision(Some(1), "拒绝执行\n"),
            LinuxDialogAction::Deny
        );
        assert_eq!(
            parse_zenity_decision(Some(1), "24小时内免审\n"),
            LinuxDialogAction::Allow24h
        );
        assert_eq!(
            parse_zenity_decision(Some(1), "打开主控台\n"),
            LinuxDialogAction::OpenConsole
        );
        // Cancel / Esc / window close / timeout must NEVER accidentally deny or approve.
        assert_eq!(parse_zenity_decision(Some(1), ""), LinuxDialogAction::Defer);
        assert_eq!(parse_zenity_decision(Some(5), ""), LinuxDialogAction::Defer);
        assert_eq!(parse_zenity_decision(None, ""), LinuxDialogAction::Defer);

        assert_eq!(parse_kdialog_decision(Some(0)), LinuxDialogAction::AllowOnce);
        assert_eq!(parse_kdialog_decision(Some(1)), LinuxDialogAction::Deny);
        assert_eq!(parse_kdialog_decision(Some(2)), LinuxDialogAction::Defer);
        assert_eq!(parse_kdialog_decision(None), LinuxDialogAction::Defer);
    }
}
