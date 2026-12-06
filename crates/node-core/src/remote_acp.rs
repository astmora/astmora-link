//! Remote ACP host embedded in `NodeRuntime`.
//!
//! Scans locally installed ACP agents (`claude`, `codex`, `gemini`, plus custom `acp-agents.json` and `*-acp` binaries on PATH),
//! enforces `LocalSovereigntyPolicy` Dual-Lock permissions (`Capability::Observe` for probe/scan,
//! `Capability::Exec` for running turns), and streams real-time ACP events back over the node's
//! persistent control-plane WebSocket channel.

use crate::client::ControlClient;
use astmora_acp::{AcpEvent, AcpRuntime, AcpTurnRequest};
use astmora_identity::{Capability, CapabilitySet, InboundConfirmation, LocalSovereigntyPolicy};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use tracing::debug;

#[derive(Clone)]
pub struct RemoteAcpHost {
    runtime: AcpRuntime,
    default_cwd: PathBuf,
    read_only: bool,
    active_turns: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
}

impl RemoteAcpHost {
    pub fn new(runtime: AcpRuntime, default_cwd: PathBuf, read_only: bool) -> Self {
        Self {
            runtime,
            default_cwd,
            read_only,
            active_turns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn runtime(&self) -> &AcpRuntime {
        &self.runtime
    }

    pub fn list_agents_json(&self) -> Vec<Value> {
        self.runtime
            .list_agents()
            .into_iter()
            .filter_map(|info| serde_json::to_value(info).ok())
            .collect()
    }

    pub fn rescan_agents_json(&self) -> Vec<Value> {
        self.runtime
            .rescan()
            .into_iter()
            .filter_map(|info| serde_json::to_value(info).ok())
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_probe(
        &self,
        control: Arc<ControlClient>,
        policy: LocalSovereigntyPolicy,
        request_id: String,
        acp_agent: Option<String>,
        refresh: bool,
        granted_caps: CapabilitySet,
        ai: bool,
    ) {
        let perms = match policy.evaluate_inbound(
            &granted_caps,
            &[],
            None,
            false,
            ai,
            InboundConfirmation::None,
        ) {
            Ok(p) => p,
            Err(err) => {
                let _ = control.send_acp_probe_result(
                    request_id,
                    None,
                    Vec::new(),
                    Some(err.to_string()),
                );
                return;
            }
        };
        if !perms.caps.satisfies(Capability::Observe) {
            let _ = control.send_acp_probe_result(
                request_id,
                None,
                Vec::new(),
                Some("permission denied for remote ACP probe (requires Observe)".into()),
            );
            return;
        }

        let host = self.clone();
        tokio::spawn(async move {
            if refresh {
                host.runtime.clear_probe_cooldown();
            }
            let cwd = host.effective_default_cwd();
            let probed = match acp_agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(target_id) => {
                    if refresh && host.runtime.get_agent(target_id).is_none() {
                        let _ = host.runtime.rescan();
                    }
                    host.runtime
                        .probe_agent(target_id, &cwd)
                        .await
                        .and_then(|info| serde_json::to_value(info).ok())
                }
                None => {
                    let _ = host.runtime.rescan();
                    None
                }
            };
            let all_agents = host.list_agents_json();
            let _ = control.send_acp_probe_result(request_id, probed, all_agents, None);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_turn_start(
        &self,
        control: Arc<ControlClient>,
        policy: LocalSovereigntyPolicy,
        turn_id: String,
        raw_request: Value,
        granted_caps: CapabilitySet,
        ai: bool,
    ) {
        let perms = match policy.evaluate_inbound(
            &granted_caps,
            &[],
            None,
            false,
            ai,
            InboundConfirmation::None,
        ) {
            Ok(p) => p,
            Err(err) => {
                let _ = control.send_acp_turn_done(
                    turn_id,
                    false,
                    None,
                    Some(err.to_string()),
                    Vec::new(),
                );
                return;
            }
        };
        if !perms.caps.satisfies(Capability::Exec) {
            let _ = control.send_acp_turn_done(
                turn_id,
                false,
                None,
                Some("permission denied for remote ACP execution (requires Exec)".into()),
                Vec::new(),
            );
            return;
        }

        let Ok(mut request) = serde_json::from_value::<AcpTurnRequest>(raw_request) else {
            let _ = control.send_acp_turn_done(
                turn_id,
                false,
                None,
                Some("invalid acp_turn_start request payload".into()),
                Vec::new(),
            );
            return;
        };

        if !request.cwd.is_dir() {
            request.cwd = self.effective_default_cwd();
        }
        if self.read_only {
            request.read_only = true;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.active_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(turn_id.clone(), cancel_tx);

        let host = self.clone();
        tokio::spawn(async move {
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
            let fwd_ctrl = control.clone();
            let fwd_turn_id = turn_id.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    if let Ok(ev_json) = serde_json::to_value(ev)
                        && fwd_ctrl.send_acp_event(fwd_turn_id.clone(), ev_json).is_err()
                    {
                        break;
                    }
                }
            });

            let result = host
                .runtime
                .run_turn(request, Some(ev_tx), Some(&mut cancel_rx))
                .await;
            let _ = fwd.await;

            host.active_turns
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&turn_id);

            let updated_agents = host.list_agents_json();
            match result {
                Ok(outcome) => {
                    let outcome_json = serde_json::to_value(outcome).ok();
                    let _ = control.send_acp_turn_done(
                        turn_id,
                        true,
                        outcome_json,
                        None,
                        updated_agents,
                    );
                }
                Err(err) => {
                    debug!(%turn_id, error = %err, "remote ACP turn ended with error");
                    let _ = control.send_acp_turn_done(
                        turn_id,
                        false,
                        None,
                        Some(err.to_string()),
                        updated_agents,
                    );
                }
            }
        });
    }

    pub fn handle_turn_cancel(&self, turn_id: &str) {
        if let Some(tx) = self
            .active_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(turn_id)
        {
            let _ = tx.send(true);
        }
    }

    pub fn handle_session_close(&self, agent_id: String, window_id: String) {
        let runtime = self.runtime.clone();
        tokio::spawn(async move {
            runtime.close_window(&agent_id, &window_id).await;
        });
    }

    pub fn cancel_all_turns(&self) {
        let senders: Vec<watch::Sender<bool>> = {
            let mut guard = self.active_turns.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, tx)| tx).collect()
        };
        for tx in senders {
            let _ = tx.send(true);
        }
    }

    fn effective_default_cwd(&self) -> PathBuf {
        if self.default_cwd.is_dir() {
            self.default_cwd.clone()
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        }
    }
}
