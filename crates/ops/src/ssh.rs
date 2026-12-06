use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::Utc;
use russh::{
    Channel, ChannelMsg, Disconnect,
    client::{self, AuthResult, ChannelOpenHandle, KeyboardInteractiveAuthResponse, Msg, Session},
    keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key},
};
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};

use crate::{
    error::{OpsError, OpsResult},
    totp,
};

#[derive(Debug, Clone)]
pub enum MfaPrimaryAuth {
    Password(String),
    PrivateKey {
        private_key: String,
        passphrase: Option<String>,
    },
    KeyboardInteractive {
        password: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum SshAuthMaterial {
    None,
    Password(String),
    PrivateKey {
        private_key: String,
        passphrase: Option<String>,
    },
    Mfa {
        primary: MfaPrimaryAuth,
        totp_secret: Option<String>,
        one_time_code: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshAuthChallengePrompt {
    pub prompt: String,
    pub echo: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshAuthChallenge {
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<SshAuthChallengePrompt>,
}

pub type InteractiveChallengeResponder = Box<
    dyn FnMut(SshAuthChallenge) -> Pin<Box<dyn Future<Output = OpsResult<Vec<String>>> + Send>>
        + Send,
>;

#[derive(Debug, Clone)]
pub struct SshEndpointConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub default_dir: String,
    pub auth: SshAuthMaterial,
}

#[derive(Debug, Default)]
struct HandshakeMeta {
    key_type: String,
    fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct RemoteForwardTarget {
    pub local_host: String,
    pub local_port: u16,
    pub active_connections: Arc<AtomicUsize>,
    pub bytes_transferred: Arc<AtomicU64>,
}

#[derive(Clone)]
pub struct SshClientHandler {
    meta: Arc<StdMutex<HandshakeMeta>>,
    remote_forwards: Arc<StdMutex<HashMap<u32, RemoteForwardTarget>>>,
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let pk = server_public_key.public_key();
        let key_type = pk.algorithm().to_string();
        let fingerprint = pk.fingerprint(HashAlg::Sha256).to_string();
        if let Ok(mut guard) = self.meta.lock() {
            guard.key_type = key_type;
            guard.fingerprint = fingerprint;
        }
        // Feature-first mode: record host key fingerprint and accept; TOFU verification comes later.
        Ok(true)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let target = self.remote_forwards.lock().ok().and_then(|guard| {
            guard
                .get(&connected_port)
                .cloned()
                .or_else(|| guard.values().next().cloned())
        });
        let Some(target) = target else {
            return Ok(());
        };

        reply.accept().await;
        tokio::spawn(async move {
            let Ok(mut tcp) =
                tokio::net::TcpStream::connect((target.local_host.as_str(), target.local_port))
                    .await
            else {
                let _ = channel.close().await;
                return;
            };
            target.active_connections.fetch_add(1, Ordering::Relaxed);
            let mut ch_stream = channel.into_stream();
            if let Ok((up, down)) = tokio::io::copy_bidirectional(&mut tcp, &mut ch_stream).await {
                target
                    .bytes_transferred
                    .fetch_add(up.saturating_add(down), Ordering::Relaxed);
            }
            target.active_connections.fetch_sub(1, Ordering::Relaxed);
        });
        Ok(())
    }
}

pub struct SshConnectedSession {
    pub handle: client::Handle<SshClientHandler>,
    pub key_type: String,
    pub fingerprint: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub via_tunnel: bool,
    pub remote_forwards: Arc<StdMutex<HashMap<u32, RemoteForwardTarget>>>,
    _tunnel_lease: Option<Arc<dyn Send + Sync>>,
}

impl SshConnectedSession {
    pub async fn close(self) {
        let _ = self
            .handle
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
        drop(self._tunnel_lease);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshDiskUsage {
    pub filesystem: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub use_percent: u8,
    pub mount_point: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshProcessInfo {
    pub pid: u32,
    pub user: String,
    pub cpu_percent: String,
    pub mem_percent: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshListenPort {
    pub local_addr: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHostTelemetry {
    pub hostname: String,
    pub os_name: String,
    pub kernel: String,
    pub arch: String,
    pub uptime_seconds: u64,
    pub cpu_cores: u32,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub disks: Vec<SshDiskUsage>,
    pub top_processes: Vec<SshProcessInfo>,
    pub listen_ports: Vec<SshListenPort>,
    pub key_type: String,
    pub fingerprint: String,
    pub collected_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub permissions: String,
    pub mode: u32,
    pub modified_at: Option<i64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpDirListing {
    pub cwd: String,
    pub entries: Vec<SftpEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpFileContent {
    pub path: String,
    pub size: u64,
    pub is_binary: bool,
    pub content: Option<String>,
    pub modified_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrivateKeySecretPayload {
    private_key: String,
    #[serde(default)]
    passphrase: Option<String>,
}

pub fn parse_private_key_secret(
    raw_secret: &str,
    override_passphrase: Option<&str>,
) -> (String, Option<String>) {
    let trimmed = raw_secret.trim();
    let mut key_text = raw_secret.to_owned();
    let mut stored_passphrase: Option<String> = None;

    if trimmed.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<PrivateKeySecretPayload>(trimmed)
    {
        key_text = parsed.private_key;
        stored_passphrase = parsed.passphrase.filter(|s| !s.is_empty());
    }

    let effective_passphrase = override_passphrase
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(stored_passphrase);

    (key_text, effective_passphrase)
}

pub async fn connect_and_authenticate_via(
    cfg: &SshEndpointConfig,
    dial_host: &str,
    dial_port: u16,
    via_tunnel: bool,
    tunnel_lease: Option<Arc<dyn Send + Sync>>,
) -> OpsResult<SshConnectedSession> {
    connect_and_authenticate_via_interactive(cfg, dial_host, dial_port, via_tunnel, tunnel_lease, None)
        .await
}

pub async fn connect_and_authenticate_via_interactive(
    cfg: &SshEndpointConfig,
    dial_host: &str,
    dial_port: u16,
    via_tunnel: bool,
    tunnel_lease: Option<Arc<dyn Send + Sync>>,
    mut interactive_responder: Option<InteractiveChallengeResponder>,
) -> OpsResult<SshConnectedSession> {
    if cfg.host.trim().is_empty() && dial_host.trim().is_empty() {
        return Err(OpsError::Validation("SSH 主机地址不能为空".to_owned()));
    }
    let username = if cfg.username.trim().is_empty() {
        "root"
    } else {
        cfg.username.trim()
    };

    let meta = Arc::new(StdMutex::new(HandshakeMeta::default()));
    let remote_forwards = Arc::new(StdMutex::new(HashMap::new()));
    let handler = SshClientHandler {
        meta: meta.clone(),
        remote_forwards: remote_forwards.clone(),
    };

    let config = Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_secs(600)),
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });

    let target = (dial_host.trim(), dial_port);
    let connect_res = tokio::time::timeout(
        Duration::from_secs(10),
        client::connect(config, target, handler),
    )
    .await;

    let mut session = match connect_res {
        Ok(Ok(sess)) => sess,
        Ok(Err(err)) => {
            return Err(OpsError::DriverConnection(format!(
                "SSH 连接失败 ({}:{}): {err}",
                cfg.host, cfg.port
            )));
        }
        Err(_) => {
            return Err(OpsError::DriverConnection(format!(
                "SSH 连接超时 10s ({}:{})",
                cfg.host, cfg.port
            )));
        }
    };

    match &cfg.auth {
        SshAuthMaterial::Password(pw) => {
            let auth_res = session
                .authenticate_password(username, pw)
                .await
                .map_err(|err| {
                    OpsError::DriverConnection(format!(
                        "SSH 密码认证请求失败 ({username}@{}:{}): {err}",
                        cfg.host, cfg.port
                    ))
                })?;

            match auth_res {
                AuthResult::Success => {}
                AuthResult::Failure {
                    partial_success: true,
                    ..
                } => {
                    run_keyboard_interactive(
                        &mut session,
                        username,
                        cfg,
                        None,
                        None,
                        None,
                        &mut interactive_responder,
                    )
                    .await?;
                }
                AuthResult::Failure {
                    partial_success: false,
                    ..
                } => {
                    run_keyboard_interactive(
                        &mut session,
                        username,
                        cfg,
                        Some(pw.as_str()),
                        None,
                        None,
                        &mut interactive_responder,
                    )
                    .await
                    .map_err(|err| match err {
                        OpsError::Validation(_) => err,
                        _ => OpsError::DriverConnection(format!(
                            "SSH 密码认证失败 ({username}@{}:{})",
                            cfg.host, cfg.port
                        )),
                    })?;
                }
            }
        }
        SshAuthMaterial::PrivateKey {
            private_key,
            passphrase,
        } => {
            let auth_res = authenticate_with_private_key(
                &mut session,
                username,
                cfg,
                private_key,
                passphrase.as_deref(),
            )
            .await?;

            match auth_res {
                AuthResult::Success => {}
                AuthResult::Failure {
                    partial_success: true,
                    ..
                } => {
                    run_keyboard_interactive(
                        &mut session,
                        username,
                        cfg,
                        None,
                        None,
                        None,
                        &mut interactive_responder,
                    )
                    .await?;
                }
                AuthResult::Failure {
                    partial_success: false,
                    ..
                } => {
                    return Err(OpsError::DriverConnection(format!(
                        "SSH 私钥认证被拒绝 ({username}@{}:{})",
                        cfg.host, cfg.port
                    )));
                }
            }
        }
        SshAuthMaterial::Mfa {
            primary,
            totp_secret,
            one_time_code,
        } => match primary {
            MfaPrimaryAuth::PrivateKey {
                private_key,
                passphrase,
            } => {
                let auth_res = authenticate_with_private_key(
                    &mut session,
                    username,
                    cfg,
                    private_key,
                    passphrase.as_deref(),
                )
                .await?;
                match auth_res {
                    AuthResult::Success => {}
                    AuthResult::Failure {
                        partial_success: true,
                        ..
                    } => {
                        run_keyboard_interactive(
                            &mut session,
                            username,
                            cfg,
                            None,
                            totp_secret.as_deref(),
                            one_time_code.as_deref(),
                            &mut interactive_responder,
                        )
                        .await?;
                    }
                    AuthResult::Failure {
                        partial_success: false,
                        ..
                    } => {
                        return Err(OpsError::DriverConnection(format!(
                            "SSH MFA 首阶段私钥认证被拒绝 ({username}@{}:{})",
                            cfg.host, cfg.port
                        )));
                    }
                }
            }
            MfaPrimaryAuth::Password(pw) => {
                let auth_res = session
                    .authenticate_password(username, pw)
                    .await
                    .map_err(|err| {
                        OpsError::DriverConnection(format!(
                            "SSH MFA 首阶段密码认证请求失败 ({username}@{}:{}): {err}",
                            cfg.host, cfg.port
                        ))
                    })?;
                match auth_res {
                    AuthResult::Success => {}
                    AuthResult::Failure {
                        partial_success: true,
                        ..
                    } => {
                        run_keyboard_interactive(
                            &mut session,
                            username,
                            cfg,
                            None,
                            totp_secret.as_deref(),
                            one_time_code.as_deref(),
                            &mut interactive_responder,
                        )
                        .await?;
                    }
                    AuthResult::Failure {
                        partial_success: false,
                        ..
                    } => {
                        // Many PAM MFA setups disable plain `password` auth and perform both password
                        // and verification code via `keyboard-interactive`.
                        run_keyboard_interactive(
                            &mut session,
                            username,
                            cfg,
                            Some(pw.as_str()),
                            totp_secret.as_deref(),
                            one_time_code.as_deref(),
                            &mut interactive_responder,
                        )
                        .await?;
                    }
                }
            }
            MfaPrimaryAuth::KeyboardInteractive { password } => {
                run_keyboard_interactive(
                    &mut session,
                    username,
                    cfg,
                    password.as_deref(),
                    totp_secret.as_deref(),
                    one_time_code.as_deref(),
                    &mut interactive_responder,
                )
                .await?;
            }
        },
        SshAuthMaterial::None => {
            let auth_res = session.authenticate_none(username).await.map_err(|err| {
                OpsError::DriverConnection(format!(
                    "目标 SSH 主机需要认证凭证 ({username}@{}:{}): {err}",
                    cfg.host, cfg.port
                ))
            })?;
            if !auth_res.success() {
                return Err(OpsError::DriverConnection(
                    "目标 SSH 主机需要认证凭证，请先在「连接设置」中配置密码、私钥、MFA/2FA 或凭据"
                        .to_owned(),
                ));
            }
        }
    }

    let (key_type, fingerprint) = match meta.lock() {
        Ok(guard) => (guard.key_type.clone(), guard.fingerprint.clone()),
        Err(_) => (String::new(), String::new()),
    };

    Ok(SshConnectedSession {
        handle: session,
        key_type,
        fingerprint,
        host: cfg.host.clone(),
        port: cfg.port,
        username: username.to_owned(),
        via_tunnel,
        remote_forwards,
        _tunnel_lease: tunnel_lease,
    })
}

async fn authenticate_with_private_key(
    session: &mut client::Handle<SshClientHandler>,
    username: &str,
    cfg: &SshEndpointConfig,
    private_key: &str,
    passphrase: Option<&str>,
) -> OpsResult<AuthResult> {
    let key_pair = decode_secret_key(
        private_key.trim(),
        passphrase.filter(|s| !s.is_empty()),
    )
    .map_err(|err| {
        OpsError::DriverConnection(format!(
            "SSH 私钥解析失败（请检查 PEM/OpenSSH 格式或私钥口令 Passphrase）: {err}"
        ))
    })?;

    let rsa_hash = session
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();

    session
        .authenticate_publickey(
            username,
            PrivateKeyWithHashAlg::new(Arc::new(key_pair), rsa_hash),
        )
        .await
        .map_err(|err| {
            OpsError::DriverConnection(format!(
                "SSH 公钥认证请求失败 ({username}@{}:{}): {err}",
                cfg.host, cfg.port
            ))
        })
}

fn prompt_looks_like_otp(prompt: &str) -> bool {
    let p = prompt.to_ascii_lowercase();
    [
        "verification",
        "otp",
        "totp",
        "2fa",
        "mfa",
        "authenticator",
        "google",
        "passcode",
        "one-time",
        "token",
        "code",
        "验证",
        "动态",
        "口令",
    ]
    .iter()
    .any(|kw| p.contains(kw))
}

fn prompt_looks_like_password(prompt: &str) -> bool {
    let p = prompt.to_ascii_lowercase();
    (p.contains("password") || p.contains("密码")) && !prompt_looks_like_otp(prompt)
}

async fn run_keyboard_interactive(
    session: &mut client::Handle<SshClientHandler>,
    username: &str,
    cfg: &SshEndpointConfig,
    fallback_password: Option<&str>,
    totp_secret: Option<&str>,
    one_time_code: Option<&str>,
    interactive_responder: &mut Option<InteractiveChallengeResponder>,
) -> OpsResult<()> {
    let mut remaining_password = fallback_password
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut remaining_otp = one_time_code
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let totp_secret_clean = totp_secret.map(str::trim).filter(|s| !s.is_empty());

    let mut resp = session
        .authenticate_keyboard_interactive_start(username, None)
        .await
        .map_err(|err| {
            OpsError::DriverConnection(format!(
                "SSH Keyboard-Interactive/MFA 启动失败 ({username}@{}:{}): {err}",
                cfg.host, cfg.port
            ))
        })?;

    for _round in 0..8 {
        match resp {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Err(OpsError::DriverConnection(format!(
                    "SSH MFA/2FA 认证失败 ({username}@{}:{})，请检查密码/密钥、TOTP 密钥时间同步或动态验证码",
                    cfg.host, cfg.port
                )));
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                if prompts.is_empty() {
                    resp = session
                        .authenticate_keyboard_interactive_respond(Vec::new())
                        .await
                        .map_err(|err| {
                            OpsError::DriverConnection(format!(
                                "SSH MFA 响应失败 ({username}@{}:{}): {err}",
                                cfg.host, cfg.port
                            ))
                        })?;
                    continue;
                }

                let mut answers: Vec<Option<String>> = vec![None; prompts.len()];
                let mut missing_indices: Vec<usize> = Vec::new();

                for (idx, p) in prompts.iter().enumerate() {
                    let is_pw = prompt_looks_like_password(&p.prompt);
                    let is_otp = prompt_looks_like_otp(&p.prompt);

                    if is_pw && remaining_password.is_some() {
                        answers[idx] = remaining_password.take();
                    } else if is_otp || remaining_password.is_none() {
                        if let Some(code) = remaining_otp.take() {
                            answers[idx] = Some(code);
                        } else if let Some(secret) = totp_secret_clean {
                            let generated = totp::generate_totp_now(secret)?;
                            answers[idx] = Some(generated.code);
                        } else if !is_otp && remaining_password.is_some() {
                            answers[idx] = remaining_password.take();
                        } else {
                            missing_indices.push(idx);
                        }
                    } else if remaining_password.is_some() {
                        answers[idx] = remaining_password.take();
                    } else {
                        missing_indices.push(idx);
                    }
                }

                if !missing_indices.is_empty() {
                    let Some(responder) = interactive_responder.as_mut() else {
                        let prompt_preview = missing_indices
                            .iter()
                            .map(|&i| prompts[i].prompt.trim())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" / ");
                        return Err(OpsError::Validation(format!(
                            "目标服务器要求 MFA/2FA 动态验证（提示: {}）。请在「连接设置 → MFA/2FA」配置 TOTP 密钥以自动验证，或填写本次动态码后测试，或在终端界面实时弹窗输入。",
                            if prompt_preview.is_empty() {
                                "Verification code"
                            } else {
                                &prompt_preview
                            }
                        )));
                    };

                    let challenge = SshAuthChallenge {
                        name,
                        instructions,
                        prompts: missing_indices
                            .iter()
                            .map(|&i| SshAuthChallengePrompt {
                                prompt: prompts[i].prompt.clone(),
                                echo: prompts[i].echo,
                            })
                            .collect(),
                    };
                    let user_replies = responder(challenge).await?;
                    for (slot, reply) in missing_indices.iter().zip(user_replies.into_iter()) {
                        answers[*slot] = Some(reply);
                    }
                }

                let final_responses: Vec<String> =
                    answers.into_iter().map(|a| a.unwrap_or_default()).collect();
                resp = session
                    .authenticate_keyboard_interactive_respond(final_responses)
                    .await
                    .map_err(|err| {
                        OpsError::DriverConnection(format!(
                            "SSH MFA 验证码提交失败 ({username}@{}:{}): {err}",
                            cfg.host, cfg.port
                        ))
                    })?;
            }
        }
    }

    Err(OpsError::DriverConnection(format!(
        "SSH MFA/2FA 交互轮次过多未完成认证 ({username}@{}:{})",
        cfg.host, cfg.port
    )))
}

pub async fn exec_command(
    session: &SshConnectedSession,
    command: &str,
    timeout_secs: u64,
) -> OpsResult<SshExecResult> {
    let started = Instant::now();
    let mut channel = session
        .handle
        .channel_open_session()
        .await
        .map_err(|err| OpsError::DriverConnection(format!("打开 SSH Exec 通道失败: {err}")))?;

    channel
        .exec(true, command)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("下发 SSH 命令失败: {err}")))?;

    const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code: i32 = 0;
    let mut truncated = false;

    let read_fut = async {
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    let remain = MAX_OUTPUT_BYTES.saturating_sub(stdout.len());
                    if remain == 0 {
                        truncated = true;
                    } else if data.len() > remain {
                        stdout.extend_from_slice(&data[..remain]);
                        truncated = true;
                    } else {
                        stdout.extend_from_slice(&data);
                    }
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    let remain = MAX_OUTPUT_BYTES.saturating_sub(stderr.len());
                    if remain == 0 {
                        truncated = true;
                    } else if data.len() > remain {
                        stderr.extend_from_slice(&data[..remain]);
                        truncated = true;
                    } else {
                        stderr.extend_from_slice(&data);
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = exit_status as i32;
                }
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
    };

    if tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), read_fut)
        .await
        .is_err()
    {
        let _ = channel.close().await;
        return Err(OpsError::DriverQuery(format!(
            "SSH 命令执行超时 ({timeout_secs}s)"
        )));
    }

    Ok(SshExecResult {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub async fn collect_telemetry(session: &SshConnectedSession) -> OpsResult<SshHostTelemetry> {
    let probe_script = r#"sh -c '
echo "===META==="
hostname 2>/dev/null || echo "unknown"
uname -s 2>/dev/null || echo "Linux"
uname -r 2>/dev/null || echo ""
uname -m 2>/dev/null || echo ""
(grep -m1 "^PRETTY_NAME=" /etc/os-release 2>/dev/null | cut -d= -f2- | tr -d "\"") || uname -s
echo "===UPTIME==="
cut -d" " -f1 /proc/uptime 2>/dev/null || echo "0"
echo "===CPU==="
nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo "1"
cat /proc/loadavg 2>/dev/null || echo "0 0 0"
echo "===MEM==="
grep -E "^(MemTotal|MemAvailable|MemFree|Buffers|Cached|SwapTotal|SwapFree):" /proc/meminfo 2>/dev/null || true
echo "===DISK==="
df -P -k 2>/dev/null | head -n 20 || true
echo "===PROCS==="
ps -eo pid,user,pcpu,pmem,comm --sort=-pcpu 2>/dev/null | head -n 12 || ps -eo pid,user,comm 2>/dev/null | head -n 12 || true
echo "===PORTS==="
ss -tlnH 2>/dev/null | head -n 20 || true
'"#;

    let res = exec_command(session, probe_script, 10).await?;
    Ok(parse_telemetry_output(
        &res.stdout,
        &session.key_type,
        &session.fingerprint,
    ))
}

fn parse_telemetry_output(raw: &str, key_type: &str, fingerprint: &str) -> SshHostTelemetry {
    let mut section = "";
    let mut meta_lines = Vec::new();
    let mut uptime_line = String::new();
    let mut cpu_lines = Vec::new();
    let mut mem_lines = Vec::new();
    let mut disk_lines = Vec::new();
    let mut proc_lines = Vec::new();
    let mut port_lines = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("===") && trimmed.ends_with("===") {
            section = trimmed;
            continue;
        }
        match section {
            "===META===" => meta_lines.push(trimmed.to_owned()),
            "===UPTIME===" => {
                if uptime_line.is_empty() && !trimmed.is_empty() {
                    uptime_line = trimmed.to_owned();
                }
            }
            "===CPU===" => {
                if !trimmed.is_empty() {
                    cpu_lines.push(trimmed.to_owned());
                }
            }
            "===MEM===" => {
                if !trimmed.is_empty() {
                    mem_lines.push(trimmed.to_owned());
                }
            }
            "===DISK===" => {
                if !trimmed.is_empty() {
                    disk_lines.push(trimmed.to_owned());
                }
            }
            "===PROCS===" => {
                if !trimmed.is_empty() {
                    proc_lines.push(trimmed.to_owned());
                }
            }
            "===PORTS===" => {
                if !trimmed.is_empty() {
                    port_lines.push(trimmed.to_owned());
                }
            }
            _ => {}
        }
    }

    let hostname = meta_lines
        .first()
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    let kernel = meta_lines.get(2).cloned().unwrap_or_default();
    let arch = meta_lines.get(3).cloned().unwrap_or_default();
    let os_name = meta_lines
        .get(4)
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| meta_lines.get(1).cloned().unwrap_or_default());

    let uptime_seconds = uptime_line
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| v.max(0.0) as u64)
        .unwrap_or(0);

    let cpu_cores = cpu_lines
        .first()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let mut loads = cpu_lines
        .get(1)
        .map(|s| s.split_whitespace().collect::<Vec<_>>())
        .unwrap_or_default();
    if loads.len() < 3 {
        loads.resize(3, "0");
    }
    let load1 = loads[0].parse::<f64>().unwrap_or(0.0);
    let load5 = loads[1].parse::<f64>().unwrap_or(0.0);
    let load15 = loads[2].parse::<f64>().unwrap_or(0.0);

    let mut mem_total_kb = 0u64;
    let mut mem_avail_kb = None;
    let mut mem_free_kb = 0u64;
    let mut buffers_kb = 0u64;
    let mut cached_kb = 0u64;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;

    for line in mem_lines {
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val = parts
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        match key {
            "MemTotal:" => mem_total_kb = val,
            "MemAvailable:" => mem_avail_kb = Some(val),
            "MemFree:" => mem_free_kb = val,
            "Buffers:" => buffers_kb = val,
            "Cached:" => cached_kb = val,
            "SwapTotal:" => swap_total_kb = val,
            "SwapFree:" => swap_free_kb = val,
            _ => {}
        }
    }
    let avail_kb = mem_avail_kb
        .unwrap_or_else(|| mem_free_kb.saturating_add(buffers_kb).saturating_add(cached_kb));
    let mem_total_bytes = mem_total_kb.saturating_mul(1024);
    let mem_used_bytes = mem_total_kb.saturating_sub(avail_kb).saturating_mul(1024);
    let swap_total_bytes = swap_total_kb.saturating_mul(1024);
    let swap_used_bytes = swap_total_kb
        .saturating_sub(swap_free_kb)
        .saturating_mul(1024);

    let mut disks = Vec::new();
    for line in disk_lines.into_iter().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let fs = cols[0];
        let mount = cols[5..].join(" ");
        if mount != "/" && matches!(fs, "tmpfs" | "devtmpfs" | "udev") {
            continue;
        }
        let total_kb = cols[1].parse::<u64>().unwrap_or(0);
        let used_kb = cols[2].parse::<u64>().unwrap_or(0);
        let avail_kb = cols[3].parse::<u64>().unwrap_or(0);
        let pct = cols[4].trim_end_matches('%').parse::<u8>().unwrap_or(0);
        disks.push(SshDiskUsage {
            filesystem: fs.to_owned(),
            total_bytes: total_kb.saturating_mul(1024),
            used_bytes: used_kb.saturating_mul(1024),
            avail_bytes: avail_kb.saturating_mul(1024),
            use_percent: pct,
            mount_point: mount,
        });
    }

    let mut top_processes = Vec::new();
    for line in proc_lines.into_iter().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5 {
            top_processes.push(SshProcessInfo {
                pid: cols[0].parse::<u32>().unwrap_or(0),
                user: cols[1].to_owned(),
                cpu_percent: cols[2].to_owned(),
                mem_percent: cols[3].to_owned(),
                command: cols[4..].join(" "),
            });
        } else if cols.len() >= 3 {
            top_processes.push(SshProcessInfo {
                pid: cols[0].parse::<u32>().unwrap_or(0),
                user: cols[1].to_owned(),
                cpu_percent: "-".to_owned(),
                mem_percent: "-".to_owned(),
                command: cols[2..].join(" "),
            });
        }
    }

    let mut listen_ports = Vec::new();
    for line in port_lines {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 {
            let local = cols[3];
            if let Some((_, port_str)) = local.rsplit_once(':')
                && let Ok(port) = port_str.parse::<u16>()
            {
                listen_ports.push(SshListenPort {
                    local_addr: local.to_owned(),
                    port,
                });
            }
        }
    }

    SshHostTelemetry {
        hostname,
        os_name,
        kernel,
        arch,
        uptime_seconds,
        cpu_cores,
        load1,
        load5,
        load15,
        mem_total_bytes,
        mem_used_bytes,
        swap_total_bytes,
        swap_used_bytes,
        disks,
        top_processes,
        listen_ports,
        key_type: key_type.to_owned(),
        fingerprint: fingerprint.to_owned(),
        collected_at: Utc::now().to_rfc3339(),
    }
}

pub async fn open_sftp(session: &SshConnectedSession) -> OpsResult<SftpSession> {
    let channel = session
        .handle
        .channel_open_session()
        .await
        .map_err(|err| OpsError::DriverConnection(format!("打开 SFTP 会话通道失败: {err}")))?;

    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|err| OpsError::DriverConnection(format!("请求 SFTP 子系统失败: {err}")))?;

    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|err| OpsError::DriverConnection(format!("初始化 SFTP 会话失败: {err}")))?;
    sftp.set_timeout(120);
    Ok(sftp)
}

fn format_unix_mode(mode: u32, kind: &str) -> String {
    let type_char = match kind {
        "dir" => 'd',
        "symlink" => 'l',
        _ => '-',
    };
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    let mut out = String::with_capacity(10);
    out.push(type_char);
    for (mask, ch) in bits {
        out.push(if mode & mask != 0 { ch } else { '-' });
    }
    out
}

pub fn normalize_sftp_path(raw: &str) -> OpsResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(OpsError::Validation("SFTP 路径不能为空或包含空字符".to_owned()));
    }
    Ok(trimmed.to_owned())
}

pub async fn sftp_list_dir(
    sftp: &SftpSession,
    path: Option<&str>,
    default_dir: &str,
) -> OpsResult<SftpDirListing> {
    let raw_target = path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = default_dir.trim();
            if d.is_empty() { None } else { Some(d) }
        })
        .unwrap_or(".");

    let cwd = sftp.canonicalize(raw_target).await.unwrap_or_else(|_| {
        if raw_target == "." {
            "/".to_owned()
        } else {
            raw_target.to_owned()
        }
    });

    let read_dir = sftp
        .read_dir(&cwd)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取目录 `{cwd}` 失败: {err}")))?;

    let mut entries = Vec::new();
    for entry in read_dir {
        let name = entry.file_name();
        let meta = entry.metadata();
        let ft = entry.file_type();
        let kind = if ft.is_dir() {
            "dir"
        } else if ft.is_symlink() {
            "symlink"
        } else if ft.is_file() {
            "file"
        } else {
            "other"
        };
        let mode = meta.permissions.unwrap_or(0);
        entries.push(SftpEntry {
            name,
            path: entry.path(),
            kind: kind.to_owned(),
            size: meta.size.unwrap_or(0),
            permissions: format_unix_mode(mode, kind),
            mode,
            modified_at: meta.mtime.map(i64::from),
            uid: meta.uid,
            gid: meta.gid,
        });
    }

    entries.sort_by(|a, b| {
        let a_dir = a.kind == "dir";
        let b_dir = b.kind == "dir";
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    Ok(SftpDirListing { cwd, entries })
}

pub async fn sftp_read_file(
    sftp: &SftpSession,
    path: &str,
    max_bytes: u64,
) -> OpsResult<SftpFileContent> {
    let meta = sftp
        .metadata(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("获取文件 `{path}` 信息失败: {err}")))?;
    if meta.is_dir() {
        return Err(OpsError::Validation(
            "目标路径是目录，无法作为文件打开".to_owned(),
        ));
    }
    let size = meta.size.unwrap_or(0);
    if size > max_bytes {
        return Err(OpsError::Validation(
            "文件超过 2 MiB 在线编辑上限，请直接下载查看".to_owned(),
        ));
    }

    let bytes = sftp
        .read(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取文件 `{path}` 失败: {err}")))?;
    let is_binary =
        bytes.iter().take(8192).any(|b| *b == 0) || std::str::from_utf8(&bytes).is_err();
    let content = if is_binary {
        None
    } else {
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };

    Ok(SftpFileContent {
        path: path.to_owned(),
        size: bytes.len() as u64,
        is_binary,
        content,
        modified_at: meta.mtime.map(i64::from),
    })
}

pub async fn sftp_open_create(
    sftp: &SftpSession,
    path: &str,
) -> OpsResult<russh_sftp::client::fs::File> {
    sftp.create(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("打开远程文件 `{path}` 写入失败: {err}")))
}

pub async fn sftp_open_read(
    sftp: &SftpSession,
    path: &str,
) -> OpsResult<(String, Option<u64>, russh_sftp::client::fs::File)> {
    let meta = sftp
        .metadata(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取文件 `{path}` 属性失败: {err}")))?;
    if meta.is_dir() {
        return Err(OpsError::Validation("不能直接下载目录".to_owned()));
    }
    let file = sftp
        .open(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("打开远程文件 `{path}` 读取失败: {err}")))?;
    let file_name = path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download.bin")
        .to_owned();
    Ok((file_name, meta.size, file))
}

pub async fn sftp_write_file(sftp: &SftpSession, path: &str, data: &[u8]) -> OpsResult<u64> {
    sftp.write(path, data)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("写入远程文件 `{path}` 失败: {err}")))?;
    Ok(data.len() as u64)
}

pub async fn sftp_download_file(
    sftp: &SftpSession,
    path: &str,
    max_bytes: u64,
) -> OpsResult<(String, Vec<u8>)> {
    let meta = sftp
        .metadata(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("读取文件 `{path}` 属性失败: {err}")))?;
    if meta.is_dir() {
        return Err(OpsError::Validation("不能直接下载目录".to_owned()));
    }
    let size = meta.size.unwrap_or(0);
    if size > max_bytes {
        return Err(OpsError::Validation(format!(
            "文件过大（{} MiB），超过单次 64 MiB 下载限制",
            size / (1024 * 1024)
        )));
    }
    let bytes = sftp
        .read(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("下载文件 `{path}` 失败: {err}")))?;
    let file_name = path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download.bin")
        .to_owned();
    Ok((file_name, bytes))
}

pub async fn sftp_mkdir(sftp: &SftpSession, path: &str) -> OpsResult<()> {
    sftp.create_dir(path)
        .await
        .map_err(|err| OpsError::DriverQuery(format!("创建目录 `{path}` 失败: {err}")))
}

pub async fn sftp_rename(sftp: &SftpSession, old_path: &str, new_path: &str) -> OpsResult<()> {
    match sftp.posix_rename(old_path, new_path).await {
        Ok(true) => Ok(()),
        Ok(false) | Err(_) => sftp
            .rename(old_path, new_path)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("重命名 `{old_path}` 失败: {err}"))),
    }
}

pub async fn sftp_delete(sftp: &SftpSession, path: &str, is_dir: bool) -> OpsResult<()> {
    if is_dir {
        sftp.remove_dir(path)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("删除目录 `{path}` 失败: {err}")))
    } else {
        sftp.remove_file(path)
            .await
            .map_err(|err| OpsError::DriverQuery(format!("删除文件 `{path}` 失败: {err}")))
    }
}

/// Deletes a file or directory; if removing a non-empty directory fails via SFTP `rmdir`,
/// falls back to `rm -rf -- '<path>'` over the same SSH session.
pub async fn sftp_delete_recursive(
    session: &SshConnectedSession,
    sftp: &SftpSession,
    path: &str,
    is_dir: bool,
) -> OpsResult<()> {
    if !is_dir {
        return sftp_delete(sftp, path, false).await;
    }
    if sftp.remove_dir(path).await.is_ok() {
        return Ok(());
    }
    if path.trim() == "/" {
        return Err(OpsError::Validation("禁止删除根目录 `/`".to_owned()));
    }
    let escaped = format!("'{}'", path.replace('\'', "'\\''"));
    let res = exec_command(session, &format!("rm -rf -- {escaped}"), 30).await?;
    if res.exit_code == 0 {
        Ok(())
    } else {
        Err(OpsError::DriverQuery(format!(
            "删除目录 `{path}` 失败: {}",
            if res.stderr.trim().is_empty() {
                format!("exit={}", res.exit_code)
            } else {
                res.stderr.trim().to_owned()
            }
        )))
    }
}

pub async fn sftp_chmod(sftp: &SftpSession, path: &str, mode: u32) -> OpsResult<()> {
    let attrs = russh_sftp::protocol::FileAttributes {
        permissions: Some(mode & 0o7777),
        ..Default::default()
    };
    sftp.set_metadata(path, attrs).await.map_err(|err| {
        OpsError::DriverQuery(format!(
            "修改 `{path}` 权限为 {:o} 失败: {err}",
            mode & 0o7777
        ))
    })
}
