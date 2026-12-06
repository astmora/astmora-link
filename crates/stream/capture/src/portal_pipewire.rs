//! Linux PipeWire + `org.freedesktop.portal.ScreenCast` 采集后端。
//! 适用于 KDE KWin / GNOME Mutter 等无 `zwlr_screencopy`、且无 `CAP_SYS_ADMIN` 权限的会话。

use anyhow::{anyhow, Context, Result};
use media::color::packed32_to_nv12_bt709;
use media::{CpuNv12, FrameMeta, FrameSource, GpuFrame};
use metrics::Clock;
use std::collections::HashMap;
use std::os::fd::IntoRawFd;
use std::os::raw::c_int;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, OwnedFd as ZOwnedFd, OwnedValue, Value};
use zbus::MatchRule;

const MLC_PW_FMT_BGRX: c_int = 1;
const MLC_PW_FMT_RGBX: c_int = 2;
const MLC_PW_FMT_NV12: c_int = 3;

const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const PORTAL_SESSION_IFACE: &str = "org.freedesktop.portal.Session";

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

#[repr(C)]
struct MlcPwCtx {
    _private: [u8; 0],
}

#[link(name = "mlc_pipewire")]
extern "C" {
    fn mlc_pw_open(pw_fd: c_int, node_id: u32, fps: u32, out_errno: *mut c_int) -> *mut MlcPwCtx;
    fn mlc_pw_read_frame(
        ctx: *mut MlcPwCtx,
        out_buf: *mut u8,
        cap: usize,
        out_len: *mut usize,
        out_w: *mut u32,
        out_h: *mut u32,
        out_stride: *mut u32,
        out_fmt: *mut c_int,
        timeout_ms: u32,
        out_errno: *mut c_int,
    ) -> c_int;
    fn mlc_pw_close(ctx: *mut MlcPwCtx);
}

fn portal_token_path() -> Option<PathBuf> {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(
            PathBuf::from(state_home)
                .join("astmora-link")
                .join("portal-screencast.token"),
        );
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".local/state/astmora-link")
            .join("portal-screencast.token"),
    )
}

fn load_restore_token() -> Option<String> {
    let path = portal_token_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn save_restore_token(token: &str) {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return;
    }
    let Some(path) = portal_token_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&path, trimmed).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

fn next_portal_token(prefix: &str) -> String {
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{}_{}", std::process::id(), seq)
}

fn sender_segment(conn: &Connection) -> Result<String> {
    let uniq = conn
        .unique_name()
        .ok_or_else(|| anyhow!("D-Bus 会话连接缺少 unique_name"))?;
    Ok(uniq.as_str().trim_start_matches(':').replace('.', "_"))
}

fn value_as_string(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::ObjectPath(p) => Some(p.as_str().to_string()),
        Value::Value(inner) => value_as_string(inner),
        _ => None,
    }
}

fn value_as_u32(v: &Value<'_>) -> Option<u32> {
    match v {
        Value::U32(n) => Some(*n),
        Value::I32(n) if *n >= 0 => Some(*n as u32),
        Value::Value(inner) => value_as_u32(inner),
        _ => None,
    }
}

fn call_portal_request<F>(
    conn: &Connection,
    handle_token: &str,
    timeout: Duration,
    invoke: F,
) -> Result<HashMap<String, OwnedValue>>
where
    F: FnOnce(&Connection) -> Result<String>,
{
    let sender = sender_segment(conn)?;
    let expected_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{handle_token}");
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(PORTAL_REQUEST_IFACE)?
        .member("Response")?
        .path(expected_path.as_str())?
        .build();
    let iter = MessageIterator::for_match_rule(rule, conn, Some(1))
        .context("订阅 XDG Portal Request.Response 失败")?;

    let actual_path = invoke(conn)?;

    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("moralink-portal-wait".into())
        .spawn(move || {
            let mut it = iter;
            let _ = tx.send(it.next());
        })
        .context("创建 Portal 响应等待线程失败")?;

    let msg = match rx.recv_timeout(timeout) {
        Ok(Some(res)) => res.context("读取 Portal Response 消息失败")?,
        Ok(None) => return Err(anyhow!("Portal Response 通道意外关闭")),
        Err(_) => {
            let _ = conn.call_method(
                Some(PORTAL_BUS),
                actual_path.as_str(),
                Some(PORTAL_REQUEST_IFACE),
                "Close",
                &(),
            );
            return Err(anyhow!(
                "等待 XDG ScreenCast Portal 响应超时（{}s，可能需要本机桌面确认）",
                timeout.as_secs()
            ));
        }
    };

    let (code, results): (u32, HashMap<String, OwnedValue>) = msg
        .body()
        .deserialize()
        .context("解析 Portal Response 载荷失败")?;
    if code != 0 {
        return Err(anyhow!("XDG ScreenCast Portal 请求被拒绝或取消 (code={code})"));
    }
    Ok(results)
}

fn extract_stream_node_id(
    results: &HashMap<String, OwnedValue>,
    preferred_display: Option<&str>,
) -> Result<(u32, Option<(u32, u32)>)> {
    let streams_val = results
        .get("streams")
        .ok_or_else(|| anyhow!("Portal Start 未返回 streams"))?;
    let val: &Value<'_> = streams_val;
    let Value::Array(arr) = val else {
        return Err(anyhow!("Portal streams 字段格式非数组"));
    };

    let mut chosen: Option<(u32, Option<(u32, u32)>)> = None;
    for item in arr.iter() {
        let Value::Structure(fields) = item else {
            continue;
        };
        let slices = fields.fields();
        if slices.is_empty() {
            continue;
        }
        let Some(node_id) = value_as_u32(&slices[0]) else {
            continue;
        };
        let mut size_hint = None;
        let mut id_match = preferred_display.is_none();
        if slices.len() > 1 {
            if let Value::Dict(dict) = &slices[1] {
                for (k, v) in dict.iter() {
                    if let Some(key_str) = value_as_string(k) {
                        if key_str == "id" || key_str == "mapping_id" {
                            if let (Some(want), Some(have)) = (preferred_display, value_as_string(v))
                            {
                                if have.eq_ignore_ascii_case(want) {
                                    id_match = true;
                                }
                            }
                        } else if key_str == "size" {
                            let inner = match v {
                                Value::Value(b) => b.as_ref(),
                                other => other,
                            };
                            if let Value::Structure(sf) = inner {
                                let sf_fields = sf.fields();
                                if sf_fields.len() >= 2 {
                                    if let (Some(w), Some(h)) =
                                        (value_as_u32(&sf_fields[0]), value_as_u32(&sf_fields[1]))
                                    {
                                        if w >= 2 && h >= 2 {
                                            size_hint = Some((w, h));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if id_match {
            return Ok((node_id, size_hint));
        }
        if chosen.is_none() {
            chosen = Some((node_id, size_hint));
        }
    }
    chosen.ok_or_else(|| anyhow!("Portal Start 未返回有效视频流节点"))
}

pub struct PortalPipeWireCapture {
    ctx: *mut MlcPwCtx,
    dbus_conn: Connection,
    session_path: String,
    clock: Arc<Clock>,
    fps: u32,
    frame_id: u64,
    raw_buf: Vec<u8>,
    nv12: Vec<u8>,
    width: usize,
    height: usize,
    display_name: String,
}

unsafe impl Send for PortalPipeWireCapture {}

impl Drop for PortalPipeWireCapture {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            unsafe { mlc_pw_close(self.ctx) };
            self.ctx = ptr::null_mut();
        }
        let _ = self.dbus_conn.call_method(
            Some(PORTAL_BUS),
            self.session_path.as_str(),
            Some(PORTAL_SESSION_IFACE),
            "Close",
            &(),
        );
    }
}

impl PortalPipeWireCapture {
    pub fn connect(clock: Arc<Clock>, fps: u32) -> Result<Self> {
        Self::for_display(clock, fps, None, false)
    }

    pub fn for_display(
        clock: Arc<Clock>,
        fps: u32,
        display_name: Option<&str>,
        _capture_cursor: bool,
    ) -> Result<Self> {
        let conn = Connection::session().context("连接 D-Bus 会话总线失败")?;

        let htok1 = next_portal_token("ml_req");
        let stok1 = next_portal_token("ml_sess");
        let create_res = call_portal_request(&conn, &htok1, Duration::from_secs(15), |c| {
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(htok1.as_str()));
            opts.insert("session_handle_token", Value::from(stok1.as_str()));
            let reply = c
                .call_method(
                    Some(PORTAL_BUS),
                    PORTAL_PATH,
                    Some(PORTAL_SCREENCAST_IFACE),
                    "CreateSession",
                    &(opts,),
                )
                .context("ScreenCast.CreateSession 调用失败")?;
            let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize()?;
            Ok(path.as_str().to_string())
        })?;

        let session_path = create_res
            .get("session_handle")
            .and_then(|v| value_as_string(v))
            .ok_or_else(|| anyhow!("CreateSession 未返回 session_handle"))?;

        let cleanup_session = || {
            let _ = conn.call_method(
                Some(PORTAL_BUS),
                session_path.as_str(),
                Some(PORTAL_SESSION_IFACE),
                "Close",
                &(),
            );
        };

        let htok2 = next_portal_token("ml_sel");
        let saved_token = load_restore_token();
        if let Err(e) = call_portal_request(&conn, &htok2, Duration::from_secs(15), |c| {
            let sess_obj = ObjectPath::try_from(session_path.as_str())?;
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(htok2.as_str()));
            opts.insert("types", Value::from(1u32));
            opts.insert("multiple", Value::from(false));
            opts.insert("cursor_mode", Value::from(2u32));
            opts.insert("persist_mode", Value::from(2u32));
            if let Some(ref tok) = saved_token {
                opts.insert("restore_token", Value::from(tok.as_str()));
            }
            let reply = c
                .call_method(
                    Some(PORTAL_BUS),
                    PORTAL_PATH,
                    Some(PORTAL_SCREENCAST_IFACE),
                    "SelectSources",
                    &(sess_obj, opts),
                )
                .context("ScreenCast.SelectSources 调用失败")?;
            let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize()?;
            Ok(path.as_str().to_string())
        }) {
            cleanup_session();
            return Err(e);
        }

        let htok3 = next_portal_token("ml_start");
        let start_res = match call_portal_request(&conn, &htok3, Duration::from_secs(25), |c| {
            let sess_obj = ObjectPath::try_from(session_path.as_str())?;
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(htok3.as_str()));
            let reply = c
                .call_method(
                    Some(PORTAL_BUS),
                    PORTAL_PATH,
                    Some(PORTAL_SCREENCAST_IFACE),
                    "Start",
                    &(sess_obj, "", opts),
                )
                .context("ScreenCast.Start 调用失败")?;
            let path: zbus::zvariant::OwnedObjectPath = reply.body().deserialize()?;
            Ok(path.as_str().to_string())
        }) {
            Ok(r) => r,
            Err(e) => {
                cleanup_session();
                return Err(e);
            }
        };

        if let Some(new_tok) = start_res
            .get("restore_token")
            .and_then(|v| value_as_string(v))
        {
            save_restore_token(&new_tok);
        }

        let (node_id, size_hint) = match extract_stream_node_id(&start_res, display_name) {
            Ok(v) => v,
            Err(e) => {
                cleanup_session();
                return Err(e);
            }
        };

        let fd_reply = match (|| -> Result<ZOwnedFd> {
            let sess_obj = ObjectPath::try_from(session_path.as_str())?;
            let opts: HashMap<&str, Value<'_>> = HashMap::new();
            let reply = conn.call_method(
                Some(PORTAL_BUS),
                PORTAL_PATH,
                Some(PORTAL_SCREENCAST_IFACE),
                "OpenPipeWireRemote",
                &(sess_obj, opts),
            )?;
            Ok(reply.body().deserialize()?)
        })() {
            Ok(fd) => fd,
            Err(e) => {
                cleanup_session();
                return Err(e).context("ScreenCast.OpenPipeWireRemote 调用失败");
            }
        };

        let std_fd: std::os::fd::OwnedFd = fd_reply.into();
        let raw_fd = std_fd.into_raw_fd();
        let target_fps = fps.max(1);
        let mut err: c_int = 0;
        let pw_ctx = unsafe { mlc_pw_open(raw_fd, node_id, target_fps, &mut err) };
        if pw_ctx.is_null() {
            cleanup_session();
            let os_err = std::io::Error::from_raw_os_error(err);
            return Err(anyhow!("初始化 PipeWire 视频流失败: {os_err} (errno={err})"));
        }

        let (init_w, init_h) = size_hint.unwrap_or((1920, 1080));
        let raw_cap = (init_w as usize) * (init_h as usize) * 4;
        let mut cap = Self {
            ctx: pw_ctx,
            dbus_conn: conn,
            session_path,
            clock,
            fps: target_fps,
            frame_id: 0,
            raw_buf: vec![0u8; raw_cap.max(4096)],
            nv12: Vec::new(),
            width: init_w as usize,
            height: init_h as usize,
            display_name: display_name
                .map(str::to_string)
                .unwrap_or_else(|| format!("pipewire-{node_id}")),
        };
        cap.capture_once(3000)
            .context("等待 PipeWire ScreenCast 首帧超时")?;
        Ok(cap)
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn set_cursor_capture(&mut self, _enabled: bool) {}

    pub fn set_fps(&mut self, fps: u32) {
        self.fps = fps.max(1);
    }

    fn capture_once(&mut self, wait_ms: u32) -> Result<()> {
        let mut out_len: usize = 0;
        let mut w: u32 = 0;
        let mut h: u32 = 0;
        let mut stride: u32 = 0;
        let mut fmt: c_int = 0;
        let mut err: c_int = 0;
        let mut rc = unsafe {
            mlc_pw_read_frame(
                self.ctx,
                self.raw_buf.as_mut_ptr(),
                self.raw_buf.len(),
                &mut out_len,
                &mut w,
                &mut h,
                &mut stride,
                &mut fmt,
                wait_ms,
                &mut err,
            )
        };
        if rc != 0 && err == libc::ENOBUFS && out_len > self.raw_buf.len() {
            self.raw_buf.resize(out_len, 0);
            rc = unsafe {
                mlc_pw_read_frame(
                    self.ctx,
                    self.raw_buf.as_mut_ptr(),
                    self.raw_buf.len(),
                    &mut out_len,
                    &mut w,
                    &mut h,
                    &mut stride,
                    &mut fmt,
                    0,
                    &mut err,
                )
            };
        }
        if rc != 0 {
            let os_err = std::io::Error::from_raw_os_error(err);
            return Err(anyhow!("PipeWire 读取视频帧失败: {os_err} (errno={err})"));
        }

        let cap_w = (w as usize) & !1;
        let cap_h = (h as usize) & !1;
        anyhow::ensure!(cap_w >= 2 && cap_h >= 2, "PipeWire 帧尺寸无效: {w}x{h}");
        self.width = cap_w;
        self.height = cap_h;

        let stride = stride as usize;
        let slice = &self.raw_buf[..out_len];
        match fmt {
            MLC_PW_FMT_BGRX => {
                packed32_to_nv12_bt709(slice, stride, cap_w, cap_h, true, false, &mut self.nv12);
            }
            MLC_PW_FMT_RGBX => {
                packed32_to_nv12_bt709(slice, stride, cap_w, cap_h, false, false, &mut self.nv12);
            }
            MLC_PW_FMT_NV12 => {
                let need = cap_w * cap_h * 3 / 2;
                if self.nv12.len() != need {
                    self.nv12.resize(need, 0);
                }
                for row in 0..cap_h {
                    let src_off = row * stride;
                    let dst_off = row * cap_w;
                    self.nv12[dst_off..dst_off + cap_w]
                        .copy_from_slice(&slice[src_off..src_off + cap_w]);
                }
                let src_uv_base = cap_h * stride;
                let dst_uv_base = cap_w * cap_h;
                for row in 0..cap_h / 2 {
                    let src_off = src_uv_base + row * stride;
                    let dst_off = dst_uv_base + row * cap_w;
                    self.nv12[dst_off..dst_off + cap_w]
                        .copy_from_slice(&slice[src_off..src_off + cap_w]);
                }
            }
            other => return Err(anyhow!("不支持的 PipeWire 像素格式 id={other}")),
        }
        Ok(())
    }
}

impl FrameSource for PortalPipeWireCapture {
    fn next_frame(&mut self, deadline: Instant) -> Option<(GpuFrame, FrameMeta)> {
        media::synthetic::wait_until(deadline);
        if let Err(e) = self.capture_once(200) {
            eprintln!("PipeWire 采集失败: {e:#}");
            return None;
        }
        let id = self.frame_id;
        self.frame_id += 1;
        Some((
            GpuFrame::CpuNv12(CpuNv12 {
                data: Arc::new(self.nv12.clone()),
                width: self.width as u16,
                height: self.height as u16,
            }),
            FrameMeta {
                frame_id: id,
                pts_us: self.clock.now_us(),
                idr: false,
            },
        ))
    }

    fn dims(&self) -> (u16, u16) {
        (self.width as u16, self.height as u16)
    }

    fn fps(&self) -> u32 {
        self.fps
    }
}
