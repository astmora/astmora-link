//! Unified ordered multi-hop proxy chain (`PeerLink` + `SSH` + `SOCKS5`) shared across
//! all networked ops drivers (SSH, MySQL, PostgreSQL, Redis, Docker TCP, and Custom HTTP).

use std::{
    collections::HashSet,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

use crate::{
    backend::{DialEndpoint, OpsBackend, ResolvedOpsAsset},
    config::ProxyHop,
    error::{OpsError, OpsResult},
    registry::OpsDriverRegistry,
};

struct ProxyLease {
    shutdown_tx: watch::Sender<bool>,
    _inner_lease: Option<Arc<dyn Send + Sync>>,
}

impl Drop for ProxyLease {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Dials `(target_host, target_port)` through the asset's configured `proxy_chain` (or falls back
/// to direct / `host_node` PeerLink tunneling when `proxy_chain` is empty).
///
/// Up to 4 ordered hops are supported with cycle detection. Each hop runs a loopback forwarder
/// bound to `127.0.0.1:0` whose lifetime is governed by the returned `DialEndpoint.lease`.
pub async fn dial_for_asset<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    raw_key: &str,
    asset: &ResolvedOpsAsset,
    target_host: &str,
    target_port: u16,
) -> OpsResult<DialEndpoint> {
    let mut visited = HashSet::new();
    visited.insert(asset.id.clone());
    dial_for_asset_inner(
        registry,
        backend,
        raw_key,
        asset,
        target_host,
        target_port,
        0,
        visited,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
fn dial_for_asset_inner<'a, B: OpsBackend>(
    registry: &'a OpsDriverRegistry,
    backend: &'a B,
    raw_key: &'a str,
    asset: &'a ResolvedOpsAsset,
    target_host: &'a str,
    target_port: u16,
    depth: u8,
    visited: HashSet<String>,
) -> Pin<Box<dyn Future<Output = OpsResult<DialEndpoint>> + Send + 'a>> {
    Box::pin(async move {
        if depth > 4 {
            return Err(OpsError::Validation(
                "代理链层级过深（最多支持 4 跳）".to_owned(),
            ));
        }

        let chain = &asset.config.proxy_chain;
        if chain.is_empty() {
            return backend
                .dial_tcp_for_asset(raw_key, asset, target_host, target_port)
                .await;
        }
        if chain.len() > 4 {
            return Err(OpsError::Validation(
                "单个资产的代理链最多支持 4 跳".to_owned(),
            ));
        }

        // Build from the last hop back to the first hop so each hop forwards into the next hop's
        // loopback listener (or directly to target_host:target_port for the final hop).
        let mut next_host = target_host.trim().to_owned();
        let mut next_port = target_port;
        let mut outer_lease: Option<Arc<dyn Send + Sync>> = None;

        for hop in chain.iter().rev() {
            match hop {
                ProxyHop::PeerLink { asset_id } => {
                    let hop_id = asset_id.trim();
                    if hop_id.is_empty() {
                        return Err(OpsError::Validation("PeerLink 代理跳缺少 assetId".to_owned()));
                    }
                    if visited.contains(hop_id) {
                        return Err(OpsError::Validation(format!(
                            "代理链检测到循环引用资产 `{hop_id}`"
                        )));
                    }
                    let hop_asset = backend.resolve_asset(raw_key, hop_id).await?;
                    let ep = backend
                        .dial_tcp_for_asset(raw_key, &hop_asset, &next_host, next_port)
                        .await?;
                    next_host = ep.dial_host;
                    next_port = ep.dial_port;
                    if let Some(l) = ep.lease {
                        outer_lease = Some(Arc::new((l, outer_lease)));
                    }
                }
                ProxyHop::SshAsset { asset_id } => {
                    let hop_id = asset_id.trim();
                    if hop_id.is_empty() {
                        return Err(OpsError::Validation("SSH 代理跳缺少 assetId".to_owned()));
                    }
                    if visited.contains(hop_id) {
                        return Err(OpsError::Validation(format!(
                            "代理链检测到循环引用 SSH 资产 `{hop_id}`"
                        )));
                    }
                    let hop_asset = backend.resolve_asset(raw_key, hop_id).await?;
                    let hop_session = registry
                        .open_ssh_session(backend, raw_key, &hop_asset, None)
                        .await?;

                    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
                        OpsError::Internal(format!("绑定 SSH 代理本地监听端口失败: {e}"))
                    })?;
                    let local_port = listener
                        .local_addr()
                        .map_err(|e| OpsError::Internal(e.to_string()))?
                        .port();
                    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
                    let dst_h = next_host.clone();
                    let dst_p = next_port;

                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                changed = shutdown_rx.changed() => {
                                    if changed.is_err() || *shutdown_rx.borrow() {
                                        break;
                                    }
                                }
                                accepted = listener.accept() => {
                                    let Ok((mut tcp_stream, peer_addr)) = accepted else {
                                        break;
                                    };
                                    let Ok(channel) = hop_session
                                        .handle
                                        .channel_open_direct_tcpip(
                                            dst_h.clone(),
                                            u32::from(dst_p),
                                            peer_addr.ip().to_string(),
                                            u32::from(peer_addr.port()),
                                        )
                                        .await
                                    else {
                                        continue;
                                    };
                                    let mut ch_stream = channel.into_stream();
                                    let mut conn_shutdown = shutdown_rx.clone();
                                    tokio::spawn(async move {
                                        tokio::select! {
                                            _ = tokio::io::copy_bidirectional(&mut tcp_stream, &mut ch_stream) => {}
                                            _ = conn_shutdown.changed() => {}
                                        }
                                    });
                                }
                            }
                        }
                        hop_session.close().await;
                    });

                    outer_lease = Some(Arc::new(ProxyLease {
                        shutdown_tx,
                        _inner_lease: outer_lease,
                    }));
                    next_host = "127.0.0.1".to_owned();
                    next_port = local_port;
                }
                ProxyHop::Socks5 {
                    host,
                    port,
                    username,
                    password,
                    credential_id,
                } => {
                    let proxy_host = host.trim().to_owned();
                    if proxy_host.is_empty() || *port == 0 {
                        return Err(OpsError::Validation(
                            "SOCKS5 代理跳必须填写有效 host 和 port".to_owned(),
                        ));
                    }
                    let (eff_user, eff_pass) = if let Some(cid) = credential_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let cred = backend.get_credential(raw_key, cid).await?;
                        let u = if !cred.username.trim().is_empty() {
                            cred.username.trim().to_owned()
                        } else {
                            username.trim().to_owned()
                        };
                        let p = cred
                            .secret
                            .password
                            .filter(|s| !s.is_empty())
                            .or_else(|| password.clone().filter(|s| !s.is_empty()));
                        (u, p)
                    } else {
                        (
                            username.trim().to_owned(),
                            password.clone().filter(|s| !s.is_empty()),
                        )
                    };

                    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
                        OpsError::Internal(format!("绑定 SOCKS5 本地桥接端口失败: {e}"))
                    })?;
                    let local_port = listener
                        .local_addr()
                        .map_err(|e| OpsError::Internal(e.to_string()))?
                        .port();
                    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
                    let proxy_port = *port;
                    let dst_h = next_host.clone();
                    let dst_p = next_port;

                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                changed = shutdown_rx.changed() => {
                                    if changed.is_err() || *shutdown_rx.borrow() {
                                        break;
                                    }
                                }
                                accepted = listener.accept() => {
                                    let Ok((mut inbound, _)) = accepted else {
                                        break;
                                    };
                                    let ph = proxy_host.clone();
                                    let dh = dst_h.clone();
                                    let u = eff_user.clone();
                                    let p = eff_pass.clone();
                                    let mut conn_shutdown = shutdown_rx.clone();
                                    tokio::spawn(async move {
                                        let Ok(mut outbound) = socks5_connect(
                                            &ph,
                                            proxy_port,
                                            &dh,
                                            dst_p,
                                            if u.is_empty() { None } else { Some(u.as_str()) },
                                            p.as_deref(),
                                        )
                                        .await
                                        else {
                                            return;
                                        };
                                        tokio::select! {
                                            _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
                                            _ = conn_shutdown.changed() => {}
                                        }
                                    });
                                }
                            }
                        }
                    });

                    outer_lease = Some(Arc::new(ProxyLease {
                        shutdown_tx,
                        _inner_lease: outer_lease,
                    }));
                    next_host = "127.0.0.1".to_owned();
                    next_port = local_port;
                }
            }
        }

        let _ = depth;
        Ok(DialEndpoint {
            dial_host: next_host,
            dial_port: next_port,
            logical_host: target_host.trim().to_owned(),
            logical_port: target_port,
            via_tunnel: true,
            lease: outer_lease,
        })
    })
}

/// Performs an RFC 1928 SOCKS5 TCP CONNECT handshake (with optional RFC 1929 username/password auth).
pub async fn socks5_connect(
    proxy_host: &str,
    proxy_port: u16,
    target_host: &str,
    target_port: u16,
    username: Option<&str>,
    password: Option<&str>,
) -> OpsResult<TcpStream> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(6),
        TcpStream::connect((proxy_host, proxy_port)),
    )
    .await
    .map_err(|_| {
        OpsError::DriverConnection(format!(
            "SOCKS5 代理连接超时 ({proxy_host}:{proxy_port})"
        ))
    })?
    .map_err(|e| {
        OpsError::DriverConnection(format!(
            "SOCKS5 代理连接失败 ({proxy_host}:{proxy_port}): {e}"
        ))
    })?;

    let has_auth = username.is_some_and(|u| !u.is_empty()) || password.is_some_and(|p| !p.is_empty());
    let greeting: Vec<u8> = if has_auth {
        vec![0x05, 0x02, 0x00, 0x02]
    } else {
        vec![0x05, 0x01, 0x00]
    };
    stream
        .write_all(&greeting)
        .await
        .map_err(|e| OpsError::DriverConnection(format!("SOCKS5 握手发送失败: {e}")))?;

    let mut method_resp = [0u8; 2];
    stream
        .read_exact(&mut method_resp)
        .await
        .map_err(|e| OpsError::DriverConnection(format!("SOCKS5 握手读取失败: {e}")))?;
    if method_resp[0] != 0x05 {
        return Err(OpsError::DriverConnection("SOCKS5 代理协议版本无效".to_owned()));
    }

    match method_resp[1] {
        0x00 => {}
        0x02 => {
            let u = username.unwrap_or("").as_bytes();
            let p = password.unwrap_or("").as_bytes();
            if u.len() > 255 || p.len() > 255 {
                return Err(OpsError::Validation("SOCKS5 用户名或密码过长".to_owned()));
            }
            let mut auth_req = Vec::with_capacity(3 + u.len() + p.len());
            auth_req.push(0x01);
            auth_req.push(u.len() as u8);
            auth_req.extend_from_slice(u);
            auth_req.push(p.len() as u8);
            auth_req.extend_from_slice(p);
            stream
                .write_all(&auth_req)
                .await
                .map_err(|e| OpsError::DriverConnection(format!("SOCKS5 认证发送失败: {e}")))?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .map_err(|e| OpsError::DriverConnection(format!("SOCKS5 认证读取失败: {e}")))?;
            if auth_resp[1] != 0x00 {
                return Err(OpsError::DriverConnection("SOCKS5 代理认证被拒绝".to_owned()));
            }
        }
        other => {
            return Err(OpsError::DriverConnection(format!(
                "SOCKS5 代理拒绝认证方式 (0x{other:02x})"
            )));
        }
    }

    let mut req = Vec::with_capacity(7 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(v4) = target_host.parse::<std::net::Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&v4.octets());
    } else if let Ok(v6) = target_host.parse::<std::net::Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&v6.octets());
    } else {
        let host_bytes = target_host.as_bytes();
        if host_bytes.len() > 255 {
            return Err(OpsError::Validation("SOCKS5 目标域名过长".to_owned()));
        }
        req.push(0x03);
        req.push(host_bytes.len() as u8);
        req.extend_from_slice(host_bytes);
    }
    req.extend_from_slice(&target_port.to_be_bytes());

    stream
        .write_all(&req)
        .await
        .map_err(|e| OpsError::DriverConnection(format!("SOCKS5 CONNECT 发送失败: {e}")))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| OpsError::DriverConnection(format!("SOCKS5 CONNECT 响应读取失败: {e}")))?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(OpsError::DriverConnection(format!(
            "SOCKS5 CONNECT 目标 {target_host}:{target_port} 失败 (code=0x{:02x})",
            head[1]
        )));
    }
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).await.ok();
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.ok();
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut skip).await.ok();
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).await.ok();
        }
        _ => {}
    }

    Ok(stream)
}
