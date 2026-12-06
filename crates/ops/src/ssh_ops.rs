//! Extended SSH operational drivers:
//! - Key pair generation (Ed25519 / RSA 4096) & idempotent `ssh-copy-id` deployment
//! - Fast `/proc` live metrics sampler (for real-time sparkline charts)
//! - Process manager (`ps` + `kill`)
//! - Systemd service manager (`systemctl list-units` + `start/stop/restart/enable/disable`)
//! - Docker container manager (`docker ps -a` + `start/stop/restart/pause/unpause/rm`)
//! - SFTP batch `.tar.gz` archiving & online archive extraction

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use russh::{
    ChannelMsg,
    keys::{
        HashAlg, PrivateKey, decode_secret_key,
        ssh_key::{
            Cipher, Kdf, LineEnding,
            private::{Ed25519Keypair, KeypairData},
        },
    },
};
use serde::Serialize;

use crate::{
    error::{OpsError, OpsResult},
    ssh::{SshConnectedSession, exec_command},
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedSshKeypair {
    pub algorithm: String,
    pub private_key: String,
    pub public_key: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployKeyResult {
    pub installed: bool,
    pub already_present: bool,
    pub public_key: String,
    pub fingerprint: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshLiveMetrics {
    pub cpu_total: u64,
    pub cpu_idle: u64,
    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub mem_percent: f64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    pub load1: f64,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshProcessDetail {
    pub pid: u32,
    pub ppid: u32,
    pub user: String,
    pub cpu_percent: f64,
    pub mem_percent: f64,
    pub rss_kb: u64,
    pub stat: String,
    pub elapsed: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshSystemdUnit {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshSystemdListResult {
    pub available: bool,
    pub message: Option<String>,
    pub units: Vec<SshSystemdUnit>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshDockerContainer {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
    pub running_for: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshDockerListResult {
    pub available: bool,
    pub message: Option<String>,
    pub containers: Vec<SshDockerContainer>,
}

fn shell_escape(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

// ── Key Generation & Public Key Deployment (`ssh-copy-id`) ─────────────────

pub fn generate_ssh_keypair(
    algorithm: &str,
    comment: Option<&str>,
    passphrase: Option<&str>,
) -> OpsResult<GeneratedSshKeypair> {
    let alg = algorithm.trim().to_ascii_lowercase();
    let comment_str = comment
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("astmora-link")
        .to_owned();
    let pass_clean = passphrase.filter(|s| !s.is_empty());

    if alg == "rsa4096" || alg == "rsa" {
        return generate_rsa_via_ssh_keygen(&comment_str, pass_clean);
    }

    let mut seed = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    let kp = Ed25519Keypair::from_seed(&seed);
    let mut priv_key = PrivateKey::new(KeypairData::Ed25519(kp), comment_str)
        .map_err(|e| OpsError::Internal(format!("生成 Ed25519 私钥失败: {e}")))?;

    let public_key = priv_key
        .public_key()
        .to_openssh()
        .map_err(|e| OpsError::Internal(format!("导出 OpenSSH 公钥失败: {e}")))?;
    let fingerprint = priv_key.public_key().fingerprint(HashAlg::Sha256).to_string();

    if let Some(pw) = pass_clean {
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let checkint = rand::rngs::OsRng.next_u32();
        let kdf = Kdf::Bcrypt {
            salt: salt.to_vec(),
            rounds: 16,
        };
        priv_key = priv_key
            .encrypt_with(Cipher::Aes256Ctr, kdf, checkint, pw)
            .map_err(|e| OpsError::Internal(format!("使用口令加密私钥失败: {e}")))?;
    }

    let pem = priv_key
        .to_openssh(LineEnding::LF)
        .map_err(|e| OpsError::Internal(format!("导出 OpenSSH 私钥失败: {e}")))?
        .to_string();

    Ok(GeneratedSshKeypair {
        algorithm: "ed25519".to_owned(),
        private_key: pem,
        public_key,
        fingerprint,
    })
}

fn generate_rsa_via_ssh_keygen(
    comment: &str,
    passphrase: Option<&str>,
) -> OpsResult<GeneratedSshKeypair> {
    let tmp_dir = std::env::temp_dir().join(format!("astmora-keygen-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| OpsError::Internal(format!("创建临时目录失败: {e}")))?;
    let key_path = tmp_dir.join("id_rsa");
    let pub_path = tmp_dir.join("id_rsa.pub");

    let output = std::process::Command::new("ssh-keygen")
        .arg("-t")
        .arg("rsa")
        .arg("-b")
        .arg("4096")
        .arg("-C")
        .arg(comment)
        .arg("-N")
        .arg(passphrase.unwrap_or(""))
        .arg("-f")
        .arg(&key_path)
        .arg("-q")
        .output();

    let res = match output {
        Ok(out) if out.status.success() => {
            let private_key = std::fs::read_to_string(&key_path)
                .map_err(|e| OpsError::Internal(format!("读取生成私钥失败: {e}")))?;
            let public_key = std::fs::read_to_string(&pub_path)
                .map_err(|e| OpsError::Internal(format!("读取生成公钥失败: {e}")))?
                .trim()
                .to_owned();
            let decoded = decode_secret_key(&private_key, passphrase)
                .map_err(|e| OpsError::Internal(format!("校验生成 RSA 私钥失败: {e}")))?;
            let fingerprint = decoded.public_key().fingerprint(HashAlg::Sha256).to_string();
            Ok(GeneratedSshKeypair {
                algorithm: "rsa4096".to_owned(),
                private_key,
                public_key,
                fingerprint,
            })
        }
        Ok(out) => Err(OpsError::Internal(format!(
            "ssh-keygen 生成 RSA 失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
        Err(_) => Err(OpsError::Validation(
            "服务端未安装 ssh-keygen，请改用内置纯 Rust Ed25519 算法生成密钥对".to_owned(),
        )),
    };

    let _ = std::fs::remove_dir_all(&tmp_dir);
    res
}

pub fn derive_openssh_public_key(
    private_key: &str,
    passphrase: Option<&str>,
) -> OpsResult<(String, String)> {
    let key = decode_secret_key(
        private_key.trim(),
        passphrase.filter(|s| !s.is_empty()),
    )
    .map_err(|e| OpsError::Validation(format!("解析私钥失败（请检查格式或 Passphrase）: {e}")))?;
    let pub_key = key
        .public_key()
        .to_openssh()
        .map_err(|e| OpsError::Internal(format!("推导 OpenSSH 公钥失败: {e}")))?;
    let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    Ok((pub_key, fp))
}

pub async fn deploy_public_key(
    session: &SshConnectedSession,
    public_key_line: &str,
    fingerprint: String,
) -> OpsResult<DeployKeyResult> {
    let line = public_key_line.trim();
    if line.is_empty() || line.contains('\n') || line.contains('\r') {
        return Err(OpsError::Validation("公钥格式无效（必须为单行 OpenSSH 公钥）".to_owned()));
    }
    if !(line.starts_with("ssh-")
        || line.starts_with("ecdsa-")
        || line.starts_with("sk-ssh-")
        || line.starts_with("sk-ecdsa-"))
    {
        return Err(OpsError::Validation(
            "公钥必须以 ssh-ed25519 / ssh-rsa / ecdsa-sha2-* 开头".to_owned(),
        ));
    }

    let escaped = shell_escape(line);
    let script = format!(
        "mkdir -p ~/.ssh && chmod 700 ~/.ssh && touch ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys && \
         if grep -qxF -- {escaped} ~/.ssh/authorized_keys 2>/dev/null; then echo ALREADY_PRESENT; \
         else printf '%s\\n' {escaped} >> ~/.ssh/authorized_keys && echo INSTALLED; fi"
    );
    let res = exec_command(session, &script, 15).await?;
    if res.exit_code != 0 {
        return Err(OpsError::DriverQuery(format!(
            "部署公钥失败 (exit {}): {}",
            res.exit_code,
            res.stderr.trim()
        )));
    }
    let already = res.stdout.contains("ALREADY_PRESENT");
    Ok(DeployKeyResult {
        installed: true,
        already_present: already,
        public_key: line.to_owned(),
        fingerprint,
        message: if already {
            "公钥已存在于远端 ~/.ssh/authorized_keys，无需重复写入".to_owned()
        } else {
            "公钥已成功写入远端 ~/.ssh/authorized_keys（权限 0700/0600），可立即切换免密登录".to_owned()
        },
    })
}

// ── Live Metrics Sampler (for Real-Time Sparkline Charts) ──────────────────

pub async fn collect_live_metrics(session: &SshConnectedSession) -> OpsResult<SshLiveMetrics> {
    let script = r#"
awk '/^cpu /{t=0; for(i=2;i<=NF;i++) t+=$i; print "CPU=" t "," ($5+$6); exit}' /proc/stat 2>/dev/null
awk '/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} /^MemFree:/{f=$2} END{avail=(a>0?a:f); print "MEM=" t*1024 "," (t-avail)*1024}' /proc/meminfo 2>/dev/null
awk 'NR>2{gsub(/:/, " "); if($1!="" && $1!="lo"){rx+=$2; tx+=$10}} END{printf "NET=%.0f,%.0f\n", rx+0, tx+0}' /proc/net/dev 2>/dev/null
awk '$3 !~ /^(loop|ram|dm-)/ && $3 ~ /^(sd[a-z]+|vd[a-z]+|xvd[a-z]+|nvme[0-9]+n[0-9]+|mmcblk[0-9]+)$/{r+=$6; w+=$10} END{printf "DISK=%.0f,%.0f\n", r*512, w*512}' /proc/diskstats 2>/dev/null
awk '{print "LOAD=" $1}' /proc/loadavg 2>/dev/null
"#;

    let res = exec_command(session, script, 6).await?;
    let mut cpu_total = 0u64;
    let mut cpu_idle = 0u64;
    let mut mem_total_bytes = 0u64;
    let mut mem_used_bytes = 0u64;
    let mut net_rx_bytes = 0u64;
    let mut net_tx_bytes = 0u64;
    let mut disk_read_bytes = 0u64;
    let mut disk_write_bytes = 0u64;
    let mut load1 = 0.0f64;

    for line in res.stdout.lines() {
        if let Some(v) = line.strip_prefix("CPU=")
            && let Some((a, b)) = v.split_once(',')
        {
            cpu_total = a.trim().parse().unwrap_or(0);
            cpu_idle = b.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("MEM=")
            && let Some((a, b)) = v.split_once(',')
        {
            mem_total_bytes = a.trim().parse().unwrap_or(0);
            mem_used_bytes = b.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("NET=")
            && let Some((a, b)) = v.split_once(',')
        {
            net_rx_bytes = a.trim().parse().unwrap_or(0);
            net_tx_bytes = b.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("DISK=")
            && let Some((a, b)) = v.split_once(',')
        {
            disk_read_bytes = a.trim().parse().unwrap_or(0);
            disk_write_bytes = b.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("LOAD=") {
            load1 = v.trim().parse().unwrap_or(0.0);
        }
    }

    let mem_percent = if mem_total_bytes > 0 {
        ((mem_used_bytes as f64 / mem_total_bytes as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    Ok(SshLiveMetrics {
        cpu_total,
        cpu_idle,
        mem_total_bytes,
        mem_used_bytes,
        mem_percent,
        net_rx_bytes,
        net_tx_bytes,
        disk_read_bytes,
        disk_write_bytes,
        load1,
        timestamp_ms,
    })
}

// ── Process Manager ────────────────────────────────────────────────────────

pub async fn list_processes(session: &SshConnectedSession) -> OpsResult<Vec<SshProcessDetail>> {
    let cmd = "(ps -eo pid=,ppid=,user=,%cpu=,%mem=,rss=,stat=,etime=,args= --sort=-%cpu 2>/dev/null || ps -eo pid=,ppid=,user=,%cpu=,%mem=,rss=,stat=,etime=,args= 2>/dev/null) | head -n 100";
    let res = exec_command(session, cmd, 10).await?;
    let mut out = Vec::new();
    for line in res.stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.splitn(9, char::is_whitespace).collect();
        // Filter empty tokens produced by multi-space padding
        let mut iter = trimmed.split_whitespace();
        let Some(pid_s) = iter.next() else { continue };
        let Some(ppid_s) = iter.next() else { continue };
        let Some(user) = iter.next() else { continue };
        let Some(cpu_s) = iter.next() else { continue };
        let Some(mem_s) = iter.next() else { continue };
        let Some(rss_s) = iter.next() else { continue };
        let Some(stat) = iter.next() else { continue };
        let Some(elapsed) = iter.next() else { continue };
        let command: String = iter.collect::<Vec<_>>().join(" ");
        let _ = parts;
        // Skip our own transient ps probe process so real workload stays on top
        if command.starts_with("ps -eo pid=,ppid=") {
            continue;
        }
        let Ok(pid) = pid_s.parse::<u32>() else {
            continue;
        };
        out.push(SshProcessDetail {
            pid,
            ppid: ppid_s.parse().unwrap_or(0),
            user: user.to_owned(),
            cpu_percent: cpu_s.parse().unwrap_or(0.0),
            mem_percent: mem_s.parse().unwrap_or(0.0),
            rss_kb: rss_s.parse().unwrap_or(0),
            stat: stat.to_owned(),
            elapsed: elapsed.to_owned(),
            command,
        });
    }
    Ok(out)
}

pub fn validate_kill_process_args(pid: u32, signal: &str) -> OpsResult<&'static str> {
    if pid <= 1 {
        return Err(OpsError::Validation(
            "禁止向 PID <= 1 的系统核心进程发送信号".to_owned(),
        ));
    }
    let sig = match signal.trim().to_ascii_uppercase().as_str() {
        "KILL" | "9" | "SIGKILL" => "KILL",
        "HUP" | "1" | "SIGHUP" => "HUP",
        "INT" | "2" | "SIGINT" => "INT",
        "TERM" | "15" | "SIGTERM" | "" => "TERM",
        other => {
            return Err(OpsError::Validation(format!("不支持的进程信号 `{other}`")));
        }
    };
    Ok(sig)
}

pub async fn kill_process(
    session: &SshConnectedSession,
    pid: u32,
    signal: &str,
) -> OpsResult<String> {
    let sig = validate_kill_process_args(pid, signal)?;
    let res = exec_command(session, &format!("kill -{sig} {pid}"), 8).await?;
    if res.exit_code != 0 {
        return Err(OpsError::DriverQuery(format!(
            "kill -{sig} {pid} 失败: {}",
            res.stderr.trim()
        )));
    }
    Ok(format!("已向进程 {pid} 发送 SIG{sig}"))
}

// ── Systemd Service Manager ────────────────────────────────────────────────

pub async fn list_systemd_services(
    session: &SshConnectedSession,
) -> OpsResult<SshSystemdListResult> {
    let script = r#"
if ! command -v systemctl >/dev/null 2>&1; then
  echo "__NO_SYSTEMD__"
  exit 0
fi
systemctl list-units --type=service --all --no-pager --no-legend --plain 2>&1 | head -n 220
"#;
    let res = exec_command(session, script, 10).await?;
    if res.stdout.contains("__NO_SYSTEMD__") {
        return Ok(SshSystemdListResult {
            available: false,
            message: Some("目标主机未安装 systemd".to_owned()),
            units: Vec::new(),
        });
    }
    if res.exit_code != 0 && res.stdout.trim().is_empty() {
        return Ok(SshSystemdListResult {
            available: false,
            message: Some(res.stderr.trim().to_owned()),
            units: Vec::new(),
        });
    }

    let mut units = Vec::new();
    for line in res.stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains(".service") {
            continue;
        }
        let mut iter = trimmed.split_whitespace();
        let Some(unit) = iter.next() else { continue };
        let Some(load) = iter.next() else { continue };
        let Some(active) = iter.next() else { continue };
        let Some(sub) = iter.next() else { continue };
        let description = iter.collect::<Vec<_>>().join(" ");
        units.push(SshSystemdUnit {
            unit: unit.to_owned(),
            load: load.to_owned(),
            active: active.to_owned(),
            sub: sub.to_owned(),
            description,
        });
    }

    // Sort: failed first, then active/running, then rest alphabetically
    units.sort_by(|a, b| {
        let rank = |u: &SshSystemdUnit| -> u8 {
            if u.active == "failed" {
                0
            } else if u.active == "active" {
                1
            } else {
                2
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.unit.cmp(&b.unit))
    });

    Ok(SshSystemdListResult {
        available: true,
        message: None,
        units,
    })
}

pub fn validate_service_action_args(unit: &str, action: &str) -> OpsResult<(String, &'static str)> {
    let u = unit.trim();
    if u.is_empty()
        || !u
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | ':'))
    {
        return Err(OpsError::Validation("无效的 systemd 服务名".to_owned()));
    }
    let act = match action.trim().to_ascii_lowercase().as_str() {
        "start" => "start",
        "stop" => "stop",
        "restart" => "restart",
        "reload" => "reload",
        "enable" => "enable",
        "disable" => "disable",
        other => {
            return Err(OpsError::Validation(format!("不支持的服务操作 `{other}`")));
        }
    };
    Ok((u.to_owned(), act))
}

pub async fn control_systemd_service(
    session: &SshConnectedSession,
    unit: &str,
    action: &str,
) -> OpsResult<String> {
    let (u, act) = validate_service_action_args(unit, action)?;
    let escaped = shell_escape(&u);
    let res = exec_command(session, &format!("systemctl {act} -- {escaped}"), 20).await?;
    if res.exit_code != 0 {
        return Err(OpsError::DriverQuery(format!(
            "systemctl {act} {u} 失败: {}",
            res.stderr.trim()
        )));
    }
    Ok(format!("已执行 systemctl {act} {u}"))
}

// ── Docker Container Manager ───────────────────────────────────────────────

pub async fn list_docker_containers(
    session: &SshConnectedSession,
) -> OpsResult<SshDockerListResult> {
    let script = r#"
if ! command -v docker >/dev/null 2>&1; then
  echo "__NO_DOCKER__"
  exit 0
fi
docker ps -a --format '{{.ID}}	{{.Names}}	{{.Image}}	{{.State}}	{{.Status}}	{{.Ports}}	{{.RunningFor}}' 2>&1
"#;
    let res = exec_command(session, script, 10).await?;
    if res.stdout.contains("__NO_DOCKER__") {
        return Ok(SshDockerListResult {
            available: false,
            message: Some("目标主机未安装 Docker".to_owned()),
            containers: Vec::new(),
        });
    }
    if res.exit_code != 0 {
        let msg = if !res.stderr.trim().is_empty() {
            res.stderr.trim().to_owned()
        } else {
            res.stdout.trim().to_owned()
        };
        return Ok(SshDockerListResult {
            available: false,
            message: Some(if msg.is_empty() {
                "Docker 守护进程不可访问或无权限".to_owned()
            } else {
                msg
            }),
            containers: Vec::new(),
        });
    }

    let mut containers = Vec::new();
    for line in res.stdout.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 5 {
            continue;
        }
        containers.push(SshDockerContainer {
            id: parts[0].trim().to_owned(),
            name: parts[1].trim().to_owned(),
            image: parts[2].trim().to_owned(),
            state: parts[3].trim().to_owned(),
            status: parts[4].trim().to_owned(),
            ports: parts.get(5).copied().unwrap_or("").trim().to_owned(),
            running_for: parts.get(6).copied().unwrap_or("").trim().to_owned(),
        });
    }

    Ok(SshDockerListResult {
        available: true,
        message: None,
        containers,
    })
}

pub fn validate_docker_action_args(
    container_id: &str,
    action: &str,
) -> OpsResult<(String, &'static str)> {
    let cid = container_id.trim();
    if cid.is_empty()
        || !cid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(OpsError::Validation("无效的容器 ID 或名称".to_owned()));
    }
    let act = match action.trim().to_ascii_lowercase().as_str() {
        "start" => "start",
        "stop" => "stop",
        "restart" => "restart",
        "pause" => "pause",
        "unpause" => "unpause",
        "rm" => "rm",
        other => {
            return Err(OpsError::Validation(format!("不支持的容器操作 `{other}`")));
        }
    };
    Ok((cid.to_owned(), act))
}

pub async fn control_docker_container(
    session: &SshConnectedSession,
    container_id: &str,
    action: &str,
) -> OpsResult<String> {
    let (cid, act) = validate_docker_action_args(container_id, action)?;
    let cmd = match act {
        "rm" => format!("docker rm -f -- {}", shell_escape(&cid)),
        other => format!("docker {other} -- {}", shell_escape(&cid)),
    };
    let res = exec_command(session, &cmd, 30).await?;
    if res.exit_code != 0 {
        return Err(OpsError::DriverQuery(format!(
            "Docker 操作失败: {}",
            res.stderr.trim()
        )));
    }
    Ok(format!("容器 {cid} 已执行 {act}"))
}

// ── SFTP Online Extract & Batch .tar.gz Archive Download ───────────────────

pub async fn sftp_extract_archive(
    session: &SshConnectedSession,
    archive_path: &str,
    dest_dir: Option<&str>,
) -> OpsResult<String> {
    let path = archive_path.trim();
    if path.is_empty() {
        return Err(OpsError::Validation("压缩包路径不能为空".to_owned()));
    }
    let dir = dest_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            path.rsplit_once('/')
                .map(|(p, _)| if p.is_empty() { "/" } else { p })
                .unwrap_or(".")
                .to_owned()
        });

    let lower = path.to_ascii_lowercase();
    let p_esc = shell_escape(path);
    let d_esc = shell_escape(&dir);
    let cmd = if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        format!("mkdir -p -- {d_esc} && tar -xzf {p_esc} -C {d_esc}")
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        format!("mkdir -p -- {d_esc} && tar -xJf {p_esc} -C {d_esc}")
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
        format!("mkdir -p -- {d_esc} && tar -xjf {p_esc} -C {d_esc}")
    } else if lower.ends_with(".tar") {
        format!("mkdir -p -- {d_esc} && tar -xf {p_esc} -C {d_esc}")
    } else if lower.ends_with(".zip") {
        format!("mkdir -p -- {d_esc} && unzip -o {p_esc} -d {d_esc}")
    } else {
        return Err(OpsError::Validation(
            "仅支持在线解压 .tar.gz / .tgz / .tar.xz / .tar.bz2 / .tar / .zip".to_owned(),
        ));
    };

    let res = exec_command(session, &cmd, 60).await?;
    if res.exit_code != 0 {
        return Err(OpsError::DriverQuery(format!(
            "在线解压失败 (exit {}): {}",
            res.exit_code,
            res.stderr.trim()
        )));
    }
    Ok(format!("已解压到 {dir}"))
}

pub async fn sftp_archive_tar_gz(
    session: &SshConnectedSession,
    paths: &[String],
) -> OpsResult<(Vec<u8>, String)> {
    const MAX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
    let clean: Vec<String> = paths
        .iter()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if clean.is_empty() {
        return Err(OpsError::Validation("请至少选择一个远程文件或目录进行打包下载".to_owned()));
    }

    // Check if all selected paths share a single parent directory for cleaner archive layout
    let parents: Vec<&str> = clean
        .iter()
        .map(|p| {
            p.rsplit_once('/')
                .map(|(dir, _)| if dir.is_empty() { "/" } else { dir })
                .unwrap_or("/")
        })
        .collect();
    let first_parent = parents[0];
    let same_parent = parents.iter().all(|&p| p == first_parent);

    let cmd = if same_parent {
        let names = clean
            .iter()
            .map(|p| {
                let base = p.rsplit('/').next().unwrap_or(p);
                shell_escape(base)
            })
            .collect::<Vec<_>>()
            .join(" ");
        format!("tar -czf - -C {} -- {names}", shell_escape(first_parent))
    } else {
        let escaped = clean
            .iter()
            .map(|p| shell_escape(p))
            .collect::<Vec<_>>()
            .join(" ");
        format!("tar -czf - -- {escaped}")
    };

    let mut channel = session
        .handle
        .channel_open_session()
        .await
        .map_err(|e| OpsError::DriverConnection(format!("打开打包通道失败: {e}")))?;
    channel
        .exec(true, cmd)
        .await
        .map_err(|e| OpsError::DriverConnection(format!("启动 tar 打包失败: {e}")))?;

    let mut out = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code: i32 = 0;

    let read_res = tokio::time::timeout(Duration::from_secs(90), async {
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    if out.len() + data.len() > MAX_ARCHIVE_BYTES {
                        return Err(OpsError::Validation(
                            "打包文件超过 128 MiB 在线下载上限，请缩小选择范围".to_owned(),
                        ));
                    }
                    out.extend_from_slice(&data);
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    if stderr.len() < 4096 {
                        stderr.extend_from_slice(&data);
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = exit_status as i32;
                }
                ChannelMsg::Close | ChannelMsg::Eof => break,
                _ => {}
            }
        }
        Ok(())
    })
    .await;

    let _ = channel.close().await;
    match read_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(err),
        Err(_) => return Err(OpsError::DriverQuery("远端打包下载超时 (90s)".to_owned())),
    }

    if exit_code != 0 && out.is_empty() {
        return Err(OpsError::DriverQuery(format!(
            "tar 打包失败 (exit {exit_code}): {}",
            String::from_utf8_lossy(&stderr).trim()
        )));
    }

    let archive_name = if clean.len() == 1 {
        let base = clean[0].rsplit('/').next().unwrap_or("archive");
        format!("{base}.tar.gz")
    } else {
        format!("sftp-bundle-{}.tar.gz", clean.len())
    };
    Ok((out, archive_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_parses_ed25519_keypairs_with_and_without_passphrase() {
        let kp = generate_ssh_keypair("ed25519", Some("test@mora"), None).unwrap();
        assert!(kp.private_key.contains("BEGIN OPENSSH PRIVATE KEY"));
        assert!(kp.public_key.starts_with("ssh-ed25519 "));
        assert!(kp.public_key.contains("test@mora"));
        assert!(kp.fingerprint.starts_with("SHA256:"));
        let (derived_pub, derived_fp) = derive_openssh_public_key(&kp.private_key, None).unwrap();
        assert_eq!(derived_fp, kp.fingerprint);
        assert!(derived_pub.starts_with("ssh-ed25519 "));

        let enc = generate_ssh_keypair("ed25519", Some("enc@mora"), Some("my-secret-pass")).unwrap();
        assert!(derive_openssh_public_key(&enc.private_key, None).is_err());
        let (_, fp2) = derive_openssh_public_key(&enc.private_key, Some("my-secret-pass")).unwrap();
        assert_eq!(fp2, enc.fingerprint);
    }
}
