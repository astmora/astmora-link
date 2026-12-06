use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use crate::error::{OpsError, OpsResult};

pub enum DockerExecStream {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    Tcp(tokio::net::TcpStream),
}

impl AsyncRead for DockerExecStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tcp(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for DockerExecStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tcp(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_flush(cx),
            Self::Tcp(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tcp(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DockerEndpointConfig {
    pub endpoint: String,
    pub ssh_asset_id: Option<String>,
}

/// Parses a `tcp://host:port`, `http://host:port`, or `host:port` endpoint into `(host, port)`.
/// Returns `None` for `unix://` sockets.
pub fn parse_tcp_endpoint(endpoint: &str) -> Option<(String, u16)> {
    let ep = endpoint.trim();
    if ep.is_empty() || ep.starts_with("unix://") {
        return None;
    }
    let stripped = ep
        .strip_prefix("tcp://")
        .or_else(|| ep.strip_prefix("http://"))
        .unwrap_or(ep);
    let authority = stripped.split('/').next().unwrap_or(stripped).trim();
    if authority.is_empty() {
        return None;
    }
    if let Some((host, port_s)) = authority.rsplit_once(':')
        && let Ok(port) = port_s.parse::<u16>()
        && port > 0
    {
        return Some((host.trim_matches(['[', ']']).to_owned(), port));
    }
    Some((authority.to_owned(), 2375))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerSystemInfo {
    pub version: String,
    pub api_version: String,
    pub os: String,
    pub arch: String,
    pub kernel_version: String,
    pub containers: i64,
    pub containers_running: i64,
    pub containers_paused: i64,
    pub containers_stopped: i64,
    pub images: i64,
    pub mem_total: i64,
    pub ncpu: i64,
    pub server_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerContainerPort {
    pub private_port: u16,
    pub public_port: Option<u16>,
    pub protocol: String,
    pub ip: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerContainerSummary {
    pub id: String,
    pub short_id: String,
    pub names: Vec<String>,
    pub image: String,
    pub state: String,
    pub status: String,
    pub created: i64,
    pub ports: Vec<DockerContainerPort>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerContainerStats {
    pub cpu_percent: f64,
    pub mem_usage_bytes: u64,
    pub mem_limit_bytes: u64,
    pub mem_percent: f64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub pids: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerImageSummary {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub size: i64,
    pub created: i64,
}

async fn docker_http_request(
    endpoint: &str,
    method: &str,
    path: &str,
) -> OpsResult<(u16, Vec<u8>)> {
    docker_http_request_with_body(endpoint, method, path, None).await
}

async fn connect_docker_stream(endpoint: &str) -> OpsResult<(DockerExecStream, String)> {
    let ep = endpoint.trim();
    if let Some(socket_path) = ep.strip_prefix("unix://") {
        #[cfg(unix)]
        {
            let stream = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::UnixStream::connect(socket_path),
            )
            .await
            .map_err(|_| {
                OpsError::DriverConnection(format!("Docker Socket 连接超时 ({socket_path})"))
            })?
            .map_err(|err| {
                OpsError::DriverConnection(format!("Docker Socket 连接失败 ({socket_path}): {err}"))
            })?;
            Ok((DockerExecStream::Unix(stream), "localhost".to_owned()))
        }
        #[cfg(not(unix))]
        {
            let _ = socket_path;
            Err(OpsError::Validation(
                "当前系统不支持 Docker Unix Socket".to_owned(),
            ))
        }
    } else {
        let stripped = ep
            .strip_prefix("tcp://")
            .or_else(|| ep.strip_prefix("http://"))
            .unwrap_or(ep);
        let addr = stripped.split('/').next().unwrap_or(stripped).to_owned();
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect(&addr),
        )
        .await
        .map_err(|_| OpsError::DriverConnection(format!("Docker TCP 连接超时 ({addr})")))?
        .map_err(|err| {
            OpsError::DriverConnection(format!("Docker TCP 连接失败 ({addr}): {err}"))
        })?;
        Ok((DockerExecStream::Tcp(stream), addr))
    }
}

async fn docker_http_request_with_body(
    endpoint: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> OpsResult<(u16, Vec<u8>)> {
    let (mut stream, host_header) = connect_docker_stream(endpoint).await?;
    send_and_read_http(&mut stream, &host_header, method, path, body).await
}

async fn send_and_read_http<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host_header: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> OpsResult<(u16, Vec<u8>)> {
    let req_bytes = match body {
        Some(payload) => {
            let head = format!(
                "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: MoraLink/2.0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let mut buf = head.into_bytes();
            buf.extend_from_slice(payload);
            buf
        }
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: MoraLink/2.0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes(),
    };
    stream
        .write_all(&req_bytes)
        .await
        .map_err(|err| OpsError::DriverConnection(format!("Docker API 请求发送失败: {err}")))?;

    let mut raw = Vec::new();
    let read_res =
        tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw)).await;
    match read_res {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => {
            return Err(OpsError::DriverConnection(format!(
                "Docker API 响应读取失败: {err}"
            )));
        }
        Err(_) => {
            return Err(OpsError::DriverConnection(
                "Docker API 响应超时 10s".to_owned(),
            ));
        }
    }

    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(OpsError::DriverQuery("无效的 Docker HTTP 响应头".to_owned()));
    };
    let head_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head_str.lines();
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);

    let is_chunked = lines.any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });

    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_raw)
    } else {
        body_raw.to_vec()
    };

    Ok((status_code, body))
}

fn decode_chunked_body(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < input.len() {
        let Some(rel_crlf) = input[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&input[pos..pos + rel_crlf]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_crlf + 2;
        if chunk_len == 0 {
            break;
        }
        let end = (pos + chunk_len).min(input.len());
        out.extend_from_slice(&input[pos..end]);
        pos = end;
        if pos + 2 <= input.len() && &input[pos..pos + 2] == b"\r\n" {
            pos += 2;
        }
    }
    out
}

async fn docker_json_with_body(
    endpoint: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> OpsResult<Value> {
    let (status, resp_body) = docker_http_request_with_body(endpoint, method, path, body).await?;
    if status >= 400 {
        let msg = serde_json::from_slice::<Value>(&resp_body)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&resp_body).into_owned());
        return Err(OpsError::DriverQuery(format!(
            "Docker API 返回 HTTP {status}: {msg}"
        )));
    }
    if resp_body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&resp_body)
        .map_err(|err| OpsError::DriverQuery(format!("Docker JSON 解析失败: {err}")))
}

async fn docker_json(endpoint: &str, method: &str, path: &str) -> OpsResult<Value> {
    docker_json_with_body(endpoint, method, path, None).await
}

pub async fn get_info(endpoint: &str) -> OpsResult<DockerSystemInfo> {
    let ver = docker_json(endpoint, "GET", "/version").await?;
    let info = docker_json(endpoint, "GET", "/info").await?;

    Ok(DockerSystemInfo {
        version: ver
            .get("Version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        api_version: ver
            .get("ApiVersion")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        os: info
            .get("OperatingSystem")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        arch: info
            .get("Architecture")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        kernel_version: info
            .get("KernelVersion")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        containers: info.get("Containers").and_then(Value::as_i64).unwrap_or(0),
        containers_running: info
            .get("ContainersRunning")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        containers_paused: info
            .get("ContainersPaused")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        containers_stopped: info
            .get("ContainersStopped")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        images: info.get("Images").and_then(Value::as_i64).unwrap_or(0),
        mem_total: info.get("MemTotal").and_then(Value::as_i64).unwrap_or(0),
        ncpu: info.get("NCPU").and_then(Value::as_i64).unwrap_or(0),
        server_name: info
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or("docker")
            .to_owned(),
    })
}

pub async fn list_containers(endpoint: &str) -> OpsResult<Vec<DockerContainerSummary>> {
    let val = docker_json(endpoint, "GET", "/containers/json?all=1").await?;
    let arr = val.as_array().cloned().unwrap_or_default();

    Ok(arr
        .into_iter()
        .map(|item| {
            let id = item
                .get("Id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let short_id: String = id.chars().take(12).collect();
            let names = item
                .get("Names")
                .and_then(Value::as_array)
                .map(|ns| {
                    ns.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim_start_matches('/').to_owned())
                        .collect()
                })
                .unwrap_or_default();
            let ports = item
                .get("Ports")
                .and_then(Value::as_array)
                .map(|ps| {
                    ps.iter()
                        .map(|p| DockerContainerPort {
                            private_port: p
                                .get("PrivatePort")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as u16,
                            public_port: p
                                .get("PublicPort")
                                .and_then(Value::as_u64)
                                .map(|v| v as u16),
                            protocol: p
                                .get("Type")
                                .and_then(Value::as_str)
                                .unwrap_or("tcp")
                                .to_owned(),
                            ip: p.get("IP").and_then(Value::as_str).map(str::to_owned),
                        })
                        .collect()
                })
                .unwrap_or_default();

            DockerContainerSummary {
                id,
                short_id,
                names,
                image: item
                    .get("Image")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                state: item
                    .get("State")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned(),
                status: item
                    .get("Status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                created: item.get("Created").and_then(Value::as_i64).unwrap_or(0),
                ports,
            }
        })
        .collect())
}

pub async fn container_action(
    endpoint: &str,
    container_id: &str,
    action: &str,
) -> OpsResult<()> {
    let cid = container_id.trim();
    if cid.is_empty() || cid.contains('/') || cid.contains("..") {
        return Err(OpsError::Validation("无效的容器 ID".to_owned()));
    }
    let (method, path) = match action {
        "start" => ("POST", format!("/containers/{cid}/start")),
        "stop" => ("POST", format!("/containers/{cid}/stop")),
        "restart" => ("POST", format!("/containers/{cid}/restart")),
        "pause" => ("POST", format!("/containers/{cid}/pause")),
        "unpause" => ("POST", format!("/containers/{cid}/unpause")),
        "remove" | "rm" => ("DELETE", format!("/containers/{cid}?force=true")),
        other => {
            return Err(OpsError::Validation(format!(
                "不支持的容器操作 `{other}`"
            )));
        }
    };

    let (status, body) = docker_http_request(endpoint, method, &path).await?;
    if status >= 400 {
        let msg = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        return Err(OpsError::DriverQuery(format!(
            "容器操作 `{action}` 失败 (HTTP {status}): {msg}"
        )));
    }
    Ok(())
}

pub async fn container_logs(
    endpoint: &str,
    container_id: &str,
    tail: usize,
) -> OpsResult<String> {
    let cid = container_id.trim();
    if cid.is_empty() || cid.contains('/') || cid.contains("..") {
        return Err(OpsError::Validation("无效的容器 ID".to_owned()));
    }
    let tail = tail.clamp(10, 2000);
    let (status, body) = docker_http_request(
        endpoint,
        "GET",
        &format!("/containers/{cid}/logs?stdout=1&stderr=1&tail={tail}&timestamps=1"),
    )
    .await?;
    if status >= 400 {
        return Err(OpsError::DriverQuery(format!(
            "读取容器日志失败 (HTTP {status}): {}",
            String::from_utf8_lossy(&body)
        )));
    }
    Ok(decode_docker_log_stream(&body))
}

fn decode_docker_log_stream(raw: &[u8]) -> String {
    let mut pos = 0;
    let mut out = Vec::new();
    let mut looks_multiplexed = false;
    while pos + 8 <= raw.len() {
        let stream_type = raw[pos];
        if (stream_type == 1 || stream_type == 2) && raw[pos + 1..pos + 4] == [0, 0, 0] {
            let len =
                u32::from_be_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]])
                    as usize;
            if pos + 8 + len <= raw.len() {
                looks_multiplexed = true;
                out.extend_from_slice(&raw[pos + 8..pos + 8 + len]);
                pos += 8 + len;
                continue;
            }
        }
        break;
    }
    if looks_multiplexed && pos == raw.len() {
        String::from_utf8_lossy(&out).into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

pub async fn container_stats(
    endpoint: &str,
    container_id: &str,
) -> OpsResult<DockerContainerStats> {
    let cid = container_id.trim();
    if cid.is_empty() || cid.contains('/') || cid.contains("..") {
        return Err(OpsError::Validation("无效的容器 ID".to_owned()));
    }
    let v = docker_json(
        endpoint,
        "GET",
        &format!("/containers/{cid}/stats?stream=false"),
    )
    .await?;

    let cpu_total = v["cpu_stats"]["cpu_usage"]["total_usage"]
        .as_f64()
        .unwrap_or(0.0);
    let pre_cpu_total = v["precpu_stats"]["cpu_usage"]["total_usage"]
        .as_f64()
        .unwrap_or(0.0);
    let sys_cpu = v["cpu_stats"]["system_cpu_usage"].as_f64().unwrap_or(0.0);
    let pre_sys_cpu = v["precpu_stats"]["system_cpu_usage"]
        .as_f64()
        .unwrap_or(0.0);
    let online_cpus = v["cpu_stats"]["online_cpus"]
        .as_f64()
        .filter(|c| *c > 0.0)
        .unwrap_or(1.0);
    let cpu_delta = cpu_total - pre_cpu_total;
    let sys_delta = sys_cpu - pre_sys_cpu;
    let cpu_percent = if cpu_delta > 0.0 && sys_delta > 0.0 {
        (cpu_delta / sys_delta) * online_cpus * 100.0
    } else {
        0.0
    };

    let mem_usage_bytes = v["memory_stats"]["usage"].as_u64().unwrap_or(0);
    let mem_limit_bytes = v["memory_stats"]["limit"].as_u64().unwrap_or(0);
    let mem_percent = if mem_limit_bytes > 0 {
        (mem_usage_bytes as f64 / mem_limit_bytes as f64) * 100.0
    } else {
        0.0
    };

    let mut net_rx_bytes = 0u64;
    let mut net_tx_bytes = 0u64;
    if let Some(nets) = v.get("networks").and_then(Value::as_object) {
        for iface in nets.values() {
            net_rx_bytes = net_rx_bytes.saturating_add(iface["rx_bytes"].as_u64().unwrap_or(0));
            net_tx_bytes = net_tx_bytes.saturating_add(iface["tx_bytes"].as_u64().unwrap_or(0));
        }
    }
    let pids = v["pids_stats"]["current"].as_u64().unwrap_or(0);

    Ok(DockerContainerStats {
        cpu_percent,
        mem_usage_bytes,
        mem_limit_bytes,
        mem_percent,
        net_rx_bytes,
        net_tx_bytes,
        pids,
    })
}

pub async fn list_images(endpoint: &str) -> OpsResult<Vec<DockerImageSummary>> {
    let val = docker_json(endpoint, "GET", "/images/json").await?;
    let arr = val.as_array().cloned().unwrap_or_default();
    Ok(arr
        .into_iter()
        .map(|item| DockerImageSummary {
            id: item
                .get("Id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            repo_tags: item
                .get("RepoTags")
                .and_then(Value::as_array)
                .map(|tags| {
                    tags.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            size: item.get("Size").and_then(Value::as_i64).unwrap_or(0),
            created: item.get("Created").and_then(Value::as_i64).unwrap_or(0),
        })
        .collect())
}

pub async fn container_inspect(endpoint: &str, container_id: &str) -> OpsResult<Value> {
    let cid = container_id.trim();
    if cid.is_empty() || cid.contains('/') || cid.contains("..") {
        return Err(OpsError::Validation("无效的容器 ID".to_owned()));
    }
    docker_json(endpoint, "GET", &format!("/containers/{cid}/json")).await
}

pub async fn remove_image(endpoint: &str, image_id: &str) -> OpsResult<()> {
    let img = image_id.trim();
    if img.is_empty() || img.contains('/') || img.contains("..") {
        return Err(OpsError::Validation("无效的镜像 ID".to_owned()));
    }
    let (status, body) =
        docker_http_request(endpoint, "DELETE", &format!("/images/{img}?force=1")).await?;
    if status >= 400 {
        let msg = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        return Err(OpsError::DriverQuery(format!(
            "删除镜像失败 (HTTP {status}): {msg}"
        )));
    }
    Ok(())
}

/// Dispatches high-level Docker CLI-like subcommands directly against the Docker Engine HTTP API.
/// Used by `/api/v1/ops/exec` when targeting a direct Unix/TCP Docker asset (without SSH delegation).
pub async fn execute_api_command(endpoint: &str, raw_cmd: &str) -> OpsResult<(String, Value)> {
    let words: Vec<String> = crate::redis::split_redis_args(raw_cmd)?;
    let eff = if words[0].eq_ignore_ascii_case("docker") && words.len() > 1 {
        &words[1..]
    } else {
        &words[..]
    };
    let sub = eff[0].to_ascii_lowercase();
    match sub.as_str() {
        "ps" => {
            let list = list_containers(endpoint).await?;
            let show_all = eff.iter().any(|a| a == "-a" || a == "--all");
            let filtered: Vec<_> = list
                .into_iter()
                .filter(|c| show_all || c.state.eq_ignore_ascii_case("running"))
                .collect();
            let mut lines = vec!["CONTAINER ID\tNAMES\tIMAGE\tSTATE\tSTATUS".to_owned()];
            for c in &filtered {
                lines.push(format!(
                    "{}\t{}\t{}\t{}\t{}",
                    c.short_id,
                    c.names.join(","),
                    c.image,
                    c.state,
                    c.status
                ));
            }
            Ok((lines.join("\n"), json!(filtered)))
        }
        "images" => {
            let imgs = list_images(endpoint).await?;
            let mut lines = vec!["IMAGE ID\tTAGS\tSIZE".to_owned()];
            for img in &imgs {
                let short: String = img
                    .id
                    .strip_prefix("sha256:")
                    .unwrap_or(&img.id)
                    .chars()
                    .take(12)
                    .collect();
                lines.push(format!(
                    "{short}\t{}\t{}B",
                    img.repo_tags.join(","),
                    img.size
                ));
            }
            Ok((lines.join("\n"), json!(imgs)))
        }
        "info" | "version" => {
            let info = get_info(endpoint).await?;
            let text = format!(
                "Docker {} (API {}) | {} {} | containers: {} running / {} total | images: {}",
                info.version,
                info.api_version,
                info.os,
                info.arch,
                info.containers_running,
                info.containers,
                info.images
            );
            Ok((text, json!(info)))
        }
        "logs" => {
            let mut tail = 200usize;
            let mut cid: Option<&str> = None;
            let mut idx = 1;
            while idx < eff.len() {
                if eff[idx] == "--tail" || eff[idx] == "-n" {
                    if let Some(n) = eff.get(idx + 1).and_then(|s| s.parse::<usize>().ok()) {
                        tail = n;
                    }
                    idx += 2;
                    continue;
                } else if let Some(val) = eff[idx].strip_prefix("--tail=") {
                    if let Ok(n) = val.parse::<usize>() {
                        tail = n;
                    }
                } else if !eff[idx].starts_with('-') {
                    cid = Some(&eff[idx]);
                }
                idx += 1;
            }
            let cid = cid.ok_or_else(|| OpsError::Validation("logs 命令缺少容器 ID".to_owned()))?;
            let text = container_logs(endpoint, cid, tail).await?;
            Ok((text.clone(), json!({ "container": cid, "logs": text })))
        }
        "inspect" => {
            let cid = eff
                .iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .ok_or_else(|| OpsError::Validation("inspect 命令缺少容器 ID".to_owned()))?;
            let val = container_inspect(endpoint, cid).await?;
            let text = serde_json::to_string_pretty(&val).unwrap_or_default();
            Ok((text, val))
        }
        "stats" => {
            let cid = eff
                .iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .ok_or_else(|| OpsError::Validation("stats 命令缺少容器 ID".to_owned()))?;
            let st = container_stats(endpoint, cid).await?;
            let text = format!(
                "CPU: {:.2}% | MEM: {} / {} ({:.2}%) | NET RX/TX: {}/{} | PIDs: {}",
                st.cpu_percent,
                st.mem_usage_bytes,
                st.mem_limit_bytes,
                st.mem_percent,
                st.net_rx_bytes,
                st.net_tx_bytes,
                st.pids
            );
            Ok((text, json!(st)))
        }
        "start" | "stop" | "restart" | "pause" | "unpause" | "rm" | "remove" => {
            let cid = eff
                .iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .ok_or_else(|| OpsError::Validation(format!("{sub} 命令缺少容器 ID")))?;
            container_action(endpoint, cid, &sub).await?;
            let msg = format!("Docker `{sub}` {cid}: OK");
            Ok((msg.clone(), json!({ "ok": true, "action": sub, "container": cid })))
        }
        "rmi" => {
            let img = eff
                .iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .ok_or_else(|| OpsError::Validation("rmi 命令缺少镜像 ID".to_owned()))?;
            remove_image(endpoint, img).await?;
            let msg = format!("Docker `rmi` {img}: OK");
            Ok((msg.clone(), json!({ "ok": true, "action": "rmi", "image": img })))
        }
        other => Err(OpsError::Validation(format!(
            "Docker Engine API 直连暂不支持子命令 `{other}`（支持 ps/images/info/version/logs/inspect/stats/start/stop/restart/pause/unpause/rm/rmi；如需完整 CLI 可配置 sshAssetId）"
        ))),
    }
}
