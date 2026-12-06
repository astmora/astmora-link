use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
};

pub const DEFAULT_TERMINAL_OUTPUT_LIMIT: usize = 128 * 1024;

/// Client-hosted terminal backing ACP `terminal/*` RPC callbacks.
pub(crate) struct HostedTerminal {
    child: Child,
    output: Arc<StdMutex<TerminalOutputBuf>>,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
}

struct TerminalOutputBuf {
    bytes: Vec<u8>,
    truncated: bool,
    limit: usize,
}

impl TerminalOutputBuf {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            truncated: false,
            limit: limit.max(4096),
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > self.limit {
            let excess = self.bytes.len() - self.limit;
            self.bytes.drain(..excess);
            self.truncated = true;
        }
    }
}

impl HostedTerminal {
    pub fn spawn(
        command: &str,
        args: &[String],
        cwd: &Path,
        env_overrides: &[(String, String)],
        output_limit: usize,
    ) -> Result<Self, String> {
        let mut cmd = if args.is_empty() {
            let mut sh = Command::new("sh");
            sh.arg("-lc").arg(command);
            sh
        } else {
            let mut direct = Command::new(command);
            direct.args(args);
            direct
        };
        cmd.current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in env_overrides {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|error| format!("failed to spawn terminal command '{command}': {error}"))?;
        let output = Arc::new(StdMutex::new(TerminalOutputBuf::new(output_limit)));

        if let Some(mut stdout) = child.stdout.take() {
            let sink = output.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stdout.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(&buf[..n]);
                }
            });
        }
        if let Some(mut stderr) = child.stderr.take() {
            let sink = output.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(&buf[..n]);
                }
            });
        }

        Ok(Self {
            child,
            output,
            exit_code: None,
            signal: None,
        })
    }

    pub fn poll_exit(&mut self) {
        if self.exit_code.is_some() || self.signal.is_some() {
            return;
        }
        if let Ok(Some(status)) = self.child.try_wait() {
            self.record_status(status);
        }
    }

    pub async fn wait_exit(&mut self) {
        if self.exit_code.is_some() || self.signal.is_some() {
            return;
        }
        if let Ok(status) = self.child.wait().await {
            self.record_status(status);
        }
    }

    fn record_status(&mut self, status: std::process::ExitStatus) {
        self.exit_code = status.code();
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                self.signal = Some(sig.to_string());
            }
        }
    }

    pub fn exit_status_json(&self) -> Value {
        if self.exit_code.is_none() && self.signal.is_none() {
            return Value::Null;
        }
        json!({
            "exitCode": self.exit_code,
            "signal": self.signal,
        })
    }

    pub fn snapshot_output(&self) -> (String, bool) {
        let guard = self.output.lock().unwrap_or_else(|e| e.into_inner());
        (
            String::from_utf8_lossy(&guard.bytes).into_owned(),
            guard.truncated,
        )
    }

    pub async fn kill(&mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.wait_exit()).await;
    }
}
