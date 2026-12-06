//! 轻量级局域网 TCP 文件拖放接收/发送服务（`:5556` `MDFT` 帧协议，零 async / 零外部依赖）。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAGIC: &[u8; 5] = b"MDFT\x01";
const RPC_MAGIC: &[u8; 5] = b"MDRC\x01";
const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const MAX_RPC_REQ_BYTES: usize = 64 * 1024;
const MAX_RPC_RESP_BYTES: usize = 4 * 1024 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

pub type RpcHandler = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedFile {
    pub file_name: String,
    pub saved_path: PathBuf,
    pub bytes: u64,
}

/// 清理不可信文件名：剥离目录前缀、剔除控制字符、拒绝 `.` / `..`、并在保留扩展名的前提下按 UTF-8 边界截断至 <=200 字节。
pub fn sanitize_filename(raw: &str) -> Option<String> {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('\0');
    let mut cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '\0'))
        .collect();
    let trimmed = cleaned.trim().to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    cleaned = trimmed;
    if cleaned.len() <= 200 {
        return Some(cleaned);
    }
    let (stem, ext) = match cleaned.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 24 => (s, Some(e)),
        _ => (cleaned.as_str(), None),
    };
    let reserve = ext.map_or(0, |e| e.len() + 1);
    let max_stem = 200usize.saturating_sub(reserve).max(16);
    let mut end = max_stem.min(stem.len());
    while end > 0 && !stem.is_char_boundary(end) {
        end -= 1;
    }
    let truncated_stem = stem[..end].trim_end();
    if truncated_stem.is_empty() {
        return None;
    }
    Some(match ext {
        Some(e) => format!("{truncated_stem}.{e}"),
        None => truncated_stem.to_string(),
    })
}

fn allocate_unique_dest(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    for idx in 1u32..10_000 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let cand = dir.join(candidate_name);
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{name}.dup"))
}

pub struct FileDropServer {
    local_addr: SocketAddr,
    local_stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl FileDropServer {
    pub fn bind(
        bind_addr: &str,
        out_dir: PathBuf,
        stop: Arc<AtomicBool>,
        on_complete: impl Fn(ReceivedFile) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::bind_with_rpc(bind_addr, out_dir, stop, on_complete, None)
    }

    pub fn bind_with_rpc(
        bind_addr: &str,
        out_dir: PathBuf,
        stop: Arc<AtomicBool>,
        on_complete: impl Fn(ReceivedFile) + Send + Sync + 'static,
        rpc_handler: Option<RpcHandler>,
    ) -> io::Result<Self> {
        fs::create_dir_all(&out_dir)?;
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let local_stop = Arc::new(AtomicBool::new(false));
        let callback = Arc::new(on_complete);
        let seq = Arc::new(AtomicU64::new(1));

        let join = thread::Builder::new()
            .name("moradesk-fdrop".into())
            .spawn({
                let local_stop = Arc::clone(&local_stop);
                move || {
                    while !stop.load(Ordering::Relaxed) && !local_stop.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((stream, _peer)) => {
                                let out_dir = out_dir.clone();
                                let cb = Arc::clone(&callback);
                                let rpc = rpc_handler.clone();
                                let id = seq.fetch_add(1, Ordering::Relaxed);
                                let _ = thread::Builder::new()
                                    .name("moradesk-fdrop-rx".into())
                                    .spawn(move || {
                                        handle_client(stream, &out_dir, id, &*cb, rpc.as_deref())
                                    });
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(60));
                            }
                            Err(_) => {
                                thread::sleep(Duration::from_millis(80));
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            local_addr,
            local_stop,
            join: Some(join),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for FileDropServer {
    fn drop(&mut self) {
        self.local_stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn write_response(stream: &mut TcpStream, ok: bool, msg: &str) {
    let bytes = msg.as_bytes();
    let len = u16::try_from(bytes.len().min(512)).unwrap_or(512);
    let mut header = [0u8; 3];
    header[0] = if ok { 0 } else { 1 };
    header[1..3].copy_from_slice(&len.to_be_bytes());
    let _ = stream.write_all(&header);
    if len > 0 {
        let _ = stream.write_all(&bytes[..usize::from(len)]);
    }
    let _ = stream.flush();
}

fn write_rpc_response(stream: &mut TcpStream, ok: bool, payload: &str) {
    let bytes = payload.as_bytes();
    let len = u32::try_from(bytes.len().min(MAX_RPC_RESP_BYTES)).unwrap_or(MAX_RPC_RESP_BYTES as u32);
    let mut header = [0u8; 5];
    header[0] = if ok { 0 } else { 1 };
    header[1..5].copy_from_slice(&len.to_be_bytes());
    let _ = stream.write_all(&header);
    if len > 0 {
        let _ = stream.write_all(&bytes[..len as usize]);
    }
    let _ = stream.flush();
}

struct PartCleanup(Option<PathBuf>);

impl PartCleanup {
    fn disarm(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for PartCleanup {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

fn handle_client(
    mut stream: TcpStream,
    out_dir: &Path,
    seq_id: u64,
    on_complete: &dyn Fn(ReceivedFile),
    rpc_handler: Option<&(dyn Fn(&str) -> Result<String, String> + Send + Sync)>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_nodelay(true);

    let mut magic = [0u8; 5];
    if stream.read_exact(&mut magic).is_err() {
        return;
    }
    if &magic == RPC_MAGIC {
        handle_rpc(&mut stream, rpc_handler);
        return;
    }
    if &magic != MAGIC {
        write_response(&mut stream, false, "协议头无效");
        return;
    }

    let mut len_buf = [0u8; 2];
    if stream.read_exact(&mut len_buf).is_err() {
        write_response(&mut stream, false, "读取文件名长度失败");
        return;
    }
    let name_len = u16::from_be_bytes(len_buf) as usize;
    if name_len == 0 || name_len > 255 {
        write_response(&mut stream, false, "文件名长度非法");
        return;
    }
    let mut name_buf = vec![0u8; name_len];
    if stream.read_exact(&mut name_buf).is_err() {
        write_response(&mut stream, false, "读取文件名失败");
        return;
    }
    let Ok(raw_name) = std::str::from_utf8(&name_buf) else {
        write_response(&mut stream, false, "文件名不是合法 UTF-8");
        return;
    };
    let Some(clean_name) = sanitize_filename(raw_name) else {
        write_response(&mut stream, false, "文件名包含非法字符");
        return;
    };

    let mut size_buf = [0u8; 8];
    if stream.read_exact(&mut size_buf).is_err() {
        write_response(&mut stream, false, "读取文件大小失败");
        return;
    }
    let total_size = u64::from_be_bytes(size_buf);
    if total_size > MAX_FILE_SIZE {
        write_response(&mut stream, false, "单文件超过 2 GiB 上限");
        return;
    }

    if fs::create_dir_all(out_dir).is_err() {
        write_response(&mut stream, false, "创建下载目录失败");
        return;
    }

    let part_path = out_dir.join(format!(".mdft-{}-{}.part", std::process::id(), seq_id));
    let mut cleanup = PartCleanup(Some(part_path.clone()));

    let mut part_file = match OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&part_path)
    {
        Ok(f) => f,
        Err(e) => {
            write_response(&mut stream, false, &format!("创建临时文件失败: {e}"));
            return;
        }
    };

    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut remaining = total_size;
    while remaining > 0 {
        let want = usize::try_from(remaining.min(CHUNK_BYTES as u64)).unwrap_or(CHUNK_BYTES);
        match stream.read(&mut buf[..want]) {
            Ok(0) => {
                write_response(&mut stream, false, "连接提前中断");
                return;
            }
            Ok(n) => {
                if part_file.write_all(&buf[..n]).is_err() {
                    write_response(&mut stream, false, "写入文件失败");
                    return;
                }
                remaining -= n as u64;
            }
            Err(e) => {
                write_response(&mut stream, false, &format!("接收数据失败: {e}"));
                return;
            }
        }
    }
    if part_file.flush().is_err() {
        write_response(&mut stream, false, "刷盘失败");
        return;
    }
    drop(part_file);

    let dest_path = allocate_unique_dest(out_dir, &clean_name);
    if fs::rename(&part_path, &dest_path).is_err() {
        if fs::copy(&part_path, &dest_path).is_err() {
            write_response(&mut stream, false, "保存目标文件失败");
            return;
        }
        let _ = fs::remove_file(&part_path);
    }
    let _ = cleanup.disarm();

    let final_name = dest_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&clean_name)
        .to_string();
    write_response(&mut stream, true, &final_name);
    on_complete(ReceivedFile {
        file_name: final_name,
        saved_path: dest_path,
        bytes: total_size,
    });
}

fn handle_rpc(
    stream: &mut TcpStream,
    rpc_handler: Option<&(dyn Fn(&str) -> Result<String, String> + Send + Sync)>,
) {
    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).is_err() {
        write_rpc_response(stream, false, "读取 RPC 请求长度失败");
        return;
    }
    let req_len = u32::from_be_bytes(len_buf) as usize;
    if req_len == 0 || req_len > MAX_RPC_REQ_BYTES {
        write_rpc_response(stream, false, "RPC 请求长度非法");
        return;
    }
    let mut req_buf = vec![0u8; req_len];
    if stream.read_exact(&mut req_buf).is_err() {
        write_rpc_response(stream, false, "读取 RPC 请求体失败");
        return;
    }
    let Ok(req_str) = std::str::from_utf8(&req_buf) else {
        write_rpc_response(stream, false, "RPC 请求体不是合法 UTF-8");
        return;
    };
    let Some(handler) = rpc_handler else {
        write_rpc_response(stream, false, "当前被控端未启用特权多窗口引擎");
        return;
    };
    match handler(req_str) {
        Ok(resp) => write_rpc_response(stream, true, &resp),
        Err(err) => write_rpc_response(stream, false, &err),
    }
}

/// 阻塞式向被控端 `:5556`（同端口 TCP `MDRC\x01`）发送控制 RPC 并返回 UTF-8 响应。
pub fn send_rpc_blocking(
    peer: SocketAddr,
    req_json: &str,
    timeout: Duration,
) -> io::Result<String> {
    let req_bytes = req_json.as_bytes();
    if req_bytes.is_empty() || req_bytes.len() > MAX_RPC_REQ_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "RPC 请求为空或超过 64 KiB 上限",
        ));
    }
    let req_len = u32::try_from(req_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "RPC 请求过长"))?;
    let mut stream = TcpStream::connect_timeout(&peer, timeout.min(CONNECT_TIMEOUT))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_nodelay(true);

    stream.write_all(RPC_MAGIC)?;
    stream.write_all(&req_len.to_be_bytes())?;
    stream.write_all(req_bytes)?;
    stream.flush()?;

    let mut resp_hdr = [0u8; 5];
    stream.read_exact(&mut resp_hdr)?;
    let resp_len = u32::from_be_bytes([resp_hdr[1], resp_hdr[2], resp_hdr[3], resp_hdr[4]]) as usize;
    if resp_len > MAX_RPC_RESP_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "RPC 响应超过 2 MiB 上限",
        ));
    }
    let mut resp_buf = vec![0u8; resp_len];
    if resp_len > 0 {
        stream.read_exact(&mut resp_buf)?;
    }
    let msg = String::from_utf8_lossy(&resp_buf).into_owned();
    if resp_hdr[0] == 0 {
        Ok(msg)
    } else {
        Err(io::Error::other(if msg.is_empty() {
            "对端 RPC 调用失败".to_string()
        } else {
            msg
        }))
    }
}

/// 阻塞式向被控端 `:5556`（同端口 TCP）发送本地文件并报告进度。
pub fn send_file_blocking(
    peer: SocketAddr,
    path: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> io::Result<String> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "仅支持发送普通文件",
        ));
    }
    let total_size = meta.len();
    if total_size > MAX_FILE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "文件超过 2 GiB 上限",
        ));
    }
    let raw_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "文件名不是合法 UTF-8"))?;
    let clean_name = sanitize_filename(raw_name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "文件名非法"))?;
    let name_bytes = clean_name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "文件名过长"))?;

    let mut file = File::open(path)?;
    let mut stream = TcpStream::connect_timeout(&peer, CONNECT_TIMEOUT)?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_nodelay(true);

    stream.write_all(MAGIC)?;
    stream.write_all(&name_len.to_be_bytes())?;
    stream.write_all(name_bytes)?;
    stream.write_all(&total_size.to_be_bytes())?;

    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut sent = 0u64;
    on_progress(0, total_size);
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        sent += n as u64;
        on_progress(sent, total_size);
    }
    stream.flush()?;

    let mut resp_hdr = [0u8; 3];
    stream.read_exact(&mut resp_hdr)?;
    let msg_len = u16::from_be_bytes([resp_hdr[1], resp_hdr[2]]) as usize;
    let mut msg_buf = vec![0u8; msg_len];
    if msg_len > 0 {
        stream.read_exact(&mut msg_buf)?;
    }
    let msg = String::from_utf8_lossy(&msg_buf).into_owned();
    if resp_hdr[0] == 0 {
        Ok(msg)
    } else {
        Err(io::Error::other(if msg.is_empty() {
            "对端拒收文件".to_string()
        } else {
            msg
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("moradesk-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_filename_blocks_traversal_and_preserves_utf8_extension() {
        assert_eq!(sanitize_filename("../../etc/passwd"), Some("passwd".to_string()));
        assert_eq!(
            sanitize_filename(r"C:\Users\demo\桌面报告.pdf"),
            Some("桌面报告.pdf".to_string())
        );
        assert_eq!(sanitize_filename(".."), None);
        assert_eq!(sanitize_filename("   "), None);
        assert_eq!(sanitize_filename("\0\n"), None);

        let long_cjk = format!("{}.tar.gz", "中文测试".repeat(40));
        let cleaned = sanitize_filename(&long_cjk).expect("truncated UTF-8 name");
        assert!(cleaned.len() <= 200);
        assert!(cleaned.ends_with(".gz"));
    }

    #[test]
    fn loopback_transfer_handles_duplicates_and_cleans_truncated_part_files() {
        let root = unique_temp_dir("fdrop");
        let src_dir = root.join("src");
        let out_dir = root.join("out");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let src_path = src_dir.join("sample-测试.bin");
        let payload: Vec<u8> = (0..(256 * 1024 + 17)).map(|i| (i % 251) as u8).collect();
        fs::write(&src_path, &payload).unwrap();

        let received = Arc::new(Mutex::new(Vec::<ReceivedFile>::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let srv = FileDropServer::bind("127.0.0.1:0", out_dir.clone(), Arc::clone(&stop), {
            let received = Arc::clone(&received);
            move |rf| {
                received.lock().unwrap().push(rf);
            }
        })
        .unwrap();

        let mut progress_hits = 0usize;
        let saved_name_1 = send_file_blocking(srv.local_addr(), &src_path, |sent, total| {
            assert!(sent <= total);
            progress_hits += 1;
        })
        .unwrap();
        assert_eq!(saved_name_1, "sample-测试.bin");
        assert!(progress_hits >= 2);
        assert_eq!(fs::read(out_dir.join(&saved_name_1)).unwrap(), payload);

        // 同名第二次发送自动生成 `(1)` 副本，不覆盖原文件
        let saved_name_2 = send_file_blocking(srv.local_addr(), &src_path, |_, _| {}).unwrap();
        assert_eq!(saved_name_2, "sample-测试 (1).bin");
        assert_eq!(fs::read(out_dir.join(&saved_name_2)).unwrap(), payload);

        // 模拟发送半截断流：服务端应拒绝并在释放时彻底清理 `.part` 文件
        {
            let mut s = TcpStream::connect(srv.local_addr()).unwrap();
            s.write_all(MAGIC).unwrap();
            s.write_all(&(8u16.to_be_bytes())).unwrap();
            s.write_all(b"half.dat").unwrap();
            s.write_all(&(4096u64.to_be_bytes())).unwrap();
            s.write_all(&[1u8; 64]).unwrap();
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        thread::sleep(Duration::from_millis(80));
        let entries: Vec<String> = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert!(entries.iter().all(|n| !n.ends_with(".part")), "leftover .part: {entries:?}");
        assert_eq!(received.lock().unwrap().len(), 2);

        drop(srv);
        stop.store(true, Ordering::Relaxed);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rpc_multiplexing_coexists_with_file_drop_on_same_listener() {
        let root = unique_temp_dir("rpcmux");
        let src_path = root.join("hello.txt");
        fs::write(&src_path, b"hello mdft").unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let rpc: RpcHandler = Arc::new(|req| {
            if req.contains("ping") {
                Ok(r#"{"ok":true,"pong":1}"#.to_string())
            } else {
                Err("unknown cmd".to_string())
            }
        });
        let srv = FileDropServer::bind_with_rpc(
            "127.0.0.1:0",
            root.join("out"),
            Arc::clone(&stop),
            |_| {},
            Some(rpc),
        )
        .unwrap();

        let saved = send_file_blocking(srv.local_addr(), &src_path, |_, _| {}).unwrap();
        assert_eq!(saved, "hello.txt");

        let ok_resp =
            send_rpc_blocking(srv.local_addr(), r#"{"cmd":"ping"}"#, Duration::from_secs(2))
                .unwrap();
        assert_eq!(ok_resp, r#"{"ok":true,"pong":1}"#);

        let err = send_rpc_blocking(srv.local_addr(), r#"{"cmd":"bad"}"#, Duration::from_secs(2))
            .unwrap_err();
        assert!(err.to_string().contains("unknown cmd"), "got {err}");

        drop(srv);
        stop.store(true, Ordering::Relaxed);
        let _ = fs::remove_dir_all(&root);
    }
}
