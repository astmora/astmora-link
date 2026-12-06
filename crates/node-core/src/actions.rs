//! Declarative Action RPC registry ("control anything") hosted by every `Node`/`Agent`.

use astmora_control_proto::{ActionInvokeRequest, ActionInvokeResponse, ActionSpec};
use astmora_identity::{Capability, EffectivePermissions, NodeId};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

pub type BoxActionFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;

/// Extensible plugin trait implemented by built-in actions (`node.status`, `sys.exec`),
/// mobile actions (`ui.screen`, `ui.click`, `virtual.open`), and custom IoT plugins.
pub trait ActionExecutor: Send + Sync {
    fn spec(&self) -> ActionSpec;
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a>;
}

/// Convenience closure-backed action for quick IoT / custom plugin registration.
pub struct FnAction<F> {
    spec: ActionSpec,
    func: F,
}

impl<F> FnAction<F>
where
    F: Fn(&ActionInvokeRequest) -> Result<Value, String> + Send + Sync + 'static,
{
    pub fn new(spec: ActionSpec, func: F) -> Self {
        Self { spec, func }
    }
}

impl<F> ActionExecutor for FnAction<F>
where
    F: Fn(&ActionInvokeRequest) -> Result<Value, String> + Send + Sync + 'static,
{
    fn spec(&self) -> ActionSpec {
        self.spec.clone()
    }

    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let res = (self.func)(req);
        Box::pin(async move { res })
    }
}

#[derive(Clone)]
pub struct ActionRegistry {
    handlers: Arc<RwLock<HashMap<String, Arc<dyn ActionExecutor>>>>,
}

impl Default for ActionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionRegistry {
    pub fn new() -> Self {
        Self {
            handlers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Creates a registry pre-populated with standard node actions (`node.status`, `sys.exec`,
    /// `sys.shell`, `fs.*`, and platform remote-control actions).
    pub fn with_defaults(node_id: NodeId, node_name: String) -> Self {
        let reg = Self::new();
        let started_at = Instant::now();
        let name_clone = node_name.clone();
        let fs_cfg = crate::fs_hands::FsHandsConfig::from_env();
        let ws_root_str = fs_cfg.workspace_root.display().to_string();
        let fs_read_only = fs_cfg.read_only;
        let has_hands = matches!(
            crate::remote::host_platform(),
            astmora_control_proto::Platform::Windows
                | astmora_control_proto::Platform::Linux
                | astmora_control_proto::Platform::Macos
        );
        reg.register(Arc::new(FnAction::new(
            ActionSpec {
                name: "node.status".into(),
                description: "Inspect node runtime health, OS/arch, workspace root, and uptime".into(),
                params_schema: json!({"type": "object", "properties": {}}),
                dangerous: false,
                required_cap: Capability::Observe,
            },
            move |_req| {
                Ok(json!({
                    "node_id": node_id.to_string(),
                    "name": name_clone,
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "uptime_secs": started_at.elapsed().as_secs(),
                    "hands": has_hands,
                    "workspace": ws_root_str,
                    "read_only": fs_read_only,
                }))
            },
        )));
        reg.register(Arc::new(SysExecAction));
        crate::fs_hands::install_for(&reg, crate::remote::host_platform(), fs_cfg);
        crate::remote::install(&reg);
        reg
    }

    pub fn register(&self, handler: Arc<dyn ActionExecutor>) {
        let name = handler.spec().name;
        self.handlers.write().unwrap().insert(name, handler);
    }

    pub fn specs(&self) -> Vec<ActionSpec> {
        let mut out: Vec<ActionSpec> = self
            .handlers
            .read()
            .unwrap()
            .values()
            .map(|h| h.spec())
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Enforces Dual-Lock `EffectivePermissions` before executing any registered action.
    pub async fn invoke(
        &self,
        req: &ActionInvokeRequest,
        permissions: &EffectivePermissions,
    ) -> ActionInvokeResponse {
        let started = Instant::now();
        let handler = self.handlers.read().unwrap().get(&req.action).cloned();
        let Some(handler) = handler else {
            return ActionInvokeResponse {
                request_id: req.request_id.clone(),
                ok: false,
                result: None,
                error: Some(format!("unknown action '{}'", req.action)),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        };

        let spec = handler.spec();
        if !permissions.allows_action(&spec.name, spec.required_cap) {
            return ActionInvokeResponse {
                request_id: req.request_id.clone(),
                ok: false,
                result: None,
                error: Some(format!(
                    "permission denied for action '{}' (requires {:?})",
                    spec.name, spec.required_cap
                )),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }

        if permissions.virtual_display_only
            && spec.required_cap == Capability::Control
            && (req.action.starts_with("ui.") || req.action == "input.action")
        {
            let target_display = req.virtual_display.or_else(|| {
                req.params
                    .get("displayId")
                    .or_else(|| req.params.get("display_id"))
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
            });
            if !target_display.is_some_and(|did| did > 0) {
                return ActionInvokeResponse {
                    request_id: req.request_id.clone(),
                    ok: false,
                    result: None,
                    error: Some(
                        "local policy restricts AI UI control to virtual_display (pass displayId > 0)"
                            .into(),
                    ),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        }

        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 120_000));
        let outcome = tokio::time::timeout(timeout, handler.execute(req)).await;
        let duration_ms = started.elapsed().as_millis() as u64;

        match outcome {
            Ok(Ok(val)) => ActionInvokeResponse {
                request_id: req.request_id.clone(),
                ok: true,
                result: Some(val),
                error: None,
                duration_ms,
            },
            Ok(Err(err)) => ActionInvokeResponse {
                request_id: req.request_id.clone(),
                ok: false,
                result: None,
                error: Some(err),
                duration_ms,
            },
            Err(_) => ActionInvokeResponse {
                request_id: req.request_id.clone(),
                ok: false,
                result: None,
                error: Some("action execution timed out".into()),
                duration_ms,
            },
        }
    }
}

struct SysExecAction;

impl ActionExecutor for SysExecAction {
    fn spec(&self) -> ActionSpec {
        ActionSpec {
            name: "sys.exec".into(),
            description: "Execute a command on a server/desktop asset".into(),
            params_schema: json!({
                "type": "object",
                "required": ["program"],
                "properties": {
                    "program": {"type": "string"},
                    "args": {"type": "array", "items": {"type": "string"}}
                }
            }),
            dangerous: true,
            required_cap: Capability::Exec,
        }
    }

    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        Box::pin(async move {
            let program = req
                .params
                .get("program")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing 'program' string parameter".to_string())?;
            let args: Vec<String> = req
                .params
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let mut cmd = tokio::process::Command::new(program);
            cmd.args(&args);
            #[cfg(target_os = "windows")]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let output = cmd
                .output()
                .await
                .map_err(|e| format!("failed to spawn '{program}': {e}"))?;

            Ok(json!({
                "exit_code": output.status.code().unwrap_or(-1),
                "stdout": String::from_utf8_lossy(&output.stdout),
                "stderr": String::from_utf8_lossy(&output.stderr),
            }))
        })
    }
}
