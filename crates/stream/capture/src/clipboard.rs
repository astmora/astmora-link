//! Linux Wayland 剪贴板监听与写入（zwlr_data_control_unstable_v1）。
//! 隐私约定：剪贴板内容绝不写入日志。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
const PREFERRED_MIMES: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
    "TEXT",
];

pub struct ClipboardWatcher {
    stop: Arc<AtomicBool>,
    latest_local: Arc<Mutex<Option<String>>>,
    cmd_tx: mpsc::Sender<String>,
    join: Option<JoinHandle<()>>,
}

impl ClipboardWatcher {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let latest_local = Arc::new(Mutex::new(None));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let stop_flag = stop.clone();
        let out_slot = latest_local.clone();
        let join = std::thread::Builder::new()
            .name("moradesk-clip".into())
            .spawn(move || run_wayland_loop(stop_flag, out_slot, cmd_rx))
            .ok();
        Self {
            stop,
            latest_local,
            cmd_tx,
            join,
        }
    }

    pub fn poll_local(&self) -> Option<String> {
        self.latest_local
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn set_remote(&self, text: String) {
        let _ = self.cmd_tx.send(text);
    }
}

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct ClipState {
    manager: Option<ZwlrDataControlManagerV1>,
    seat: Option<WlSeat>,
    device: Option<ZwlrDataControlDeviceV1>,
    offers: HashMap<ObjectId, Vec<String>>,
    offer_proxies: HashMap<ObjectId, ZwlrDataControlOfferV1>,
    active_source: Option<ZwlrDataControlSourceV1>,
    owned_text: Option<String>,
    latest_local: Arc<Mutex<Option<String>>>,
}

impl Dispatch<WlRegistry, ()> for ClipState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "zwlr_data_control_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for ClipState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for ClipState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for ClipState {
    wayland_client::event_created_child!(ClipState, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);

    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                let oid = id.id();
                state.offers.insert(oid.clone(), Vec::new());
                state.offer_proxies.insert(oid, id);
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                let Some(offer) = id else {
                    return;
                };
                let oid = offer.id();
                let mimes = state.offers.remove(&oid).unwrap_or_default();
                let _ = state.offer_proxies.remove(&oid);
                if state.active_source.is_some() {
                    offer.destroy();
                    return;
                }
                let chosen = PREFERRED_MIMES
                    .iter()
                    .find(|&&wanted| mimes.iter().any(|m| m == wanted))
                    .copied();
                let Some(mime) = chosen else {
                    offer.destroy();
                    return;
                };
                let Ok((reader, writer)) = std::io::pipe() else {
                    offer.destroy();
                    return;
                };
                offer.receive(mime.to_string(), writer.as_fd());
                let _ = conn.flush();
                drop(writer);
                offer.destroy();
                let slot = state.latest_local.clone();
                let _ = std::thread::Builder::new()
                    .name("moradesk-clip-rd".into())
                    .spawn(move || {
                        let mut buf = Vec::new();
                        let Ok(n) = reader
                            .take((MAX_CLIPBOARD_BYTES + 1) as u64)
                            .read_to_end(&mut buf)
                        else {
                            return;
                        };
                        if n == 0 || n > MAX_CLIPBOARD_BYTES {
                            return;
                        }
                        if let Ok(text) = String::from_utf8(buf) {
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some(text);
                            }
                        }
                    });
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                if let Some(offer) = id {
                    let oid = offer.id();
                    state.offers.remove(&oid);
                    state.offer_proxies.remove(&oid);
                    offer.destroy();
                }
            }
            zwlr_data_control_device_v1::Event::Finished => {
                state.device = None;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for ClipState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offers.entry(proxy.id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for ClipState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                if state
                    .active_source
                    .as_ref()
                    .is_some_and(|s| s.id() == proxy.id())
                {
                    if let Some(bytes) = state.owned_text.clone().map(String::into_bytes) {
                        write_fd_detached(fd, bytes);
                    }
                }
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                proxy.destroy();
                if state
                    .active_source
                    .as_ref()
                    .is_some_and(|s| s.id() == proxy.id())
                {
                    state.active_source = None;
                    state.owned_text = None;
                }
            }
            _ => {}
        }
    }
}

fn write_fd_detached(fd: OwnedFd, bytes: Vec<u8>) {
    let _ = std::thread::Builder::new()
        .name("moradesk-clip-wr".into())
        .spawn(move || {
            let mut file = std::fs::File::from(fd);
            let _ = file.write_all(&bytes);
        });
}

fn apply_remote_selection(
    state: &mut ClipState,
    qh: &QueueHandle<ClipState>,
    conn: &Connection,
    text: String,
) {
    let (Some(manager), Some(device)) = (&state.manager, &state.device) else {
        return;
    };
    if let Some(prev) = state.active_source.take() {
        prev.destroy();
    }
    let source = manager.create_data_source(qh, ());
    for &mime in PREFERRED_MIMES {
        source.offer(mime.to_string());
    }
    state.owned_text = Some(text);
    device.set_selection(Some(&source));
    state.active_source = Some(source);
    let _ = conn.flush();
}

fn run_wayland_loop(
    stop: Arc<AtomicBool>,
    latest_local: Arc<Mutex<Option<String>>>,
    cmd_rx: mpsc::Receiver<String>,
) {
    let Ok(conn) = crate::display::connect_wayland() else {
        return;
    };
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = ClipState {
        manager: None,
        seat: None,
        device: None,
        offers: HashMap::new(),
        offer_proxies: HashMap::new(),
        active_source: None,
        owned_text: None,
        latest_local,
    };
    if queue.roundtrip(&mut state).is_err() {
        return;
    }
    let (Some(manager), Some(seat)) = (&state.manager, &state.seat) else {
        return;
    };
    state.device = Some(manager.get_data_device(seat, &qh, ()));
    if queue.roundtrip(&mut state).is_err() {
        return;
    }

    while !stop.load(Ordering::Relaxed) && state.device.is_some() {
        let mut latest_cmd = None;
        while let Ok(text) = cmd_rx.try_recv() {
            latest_cmd = Some(text);
        }
        if let Some(text) = latest_cmd {
            apply_remote_selection(&mut state, &qh, &conn, text);
        }
        if queue.dispatch_pending(&mut state).is_err() {
            break;
        }
        if conn.flush().is_err() {
            break;
        }
        if let Some(guard) = queue.prepare_read() {
            let conn_fd = guard.connection_fd();
            let mut fds = [rustix::event::PollFd::new(
                &conn_fd,
                rustix::event::PollFlags::IN,
            )];
            match rustix::event::poll(&mut fds, 100) {
                Ok(n) if n > 0 => {
                    let _ = guard.read();
                }
                Ok(_) => drop(guard),
                Err(rustix::io::Errno::INTR) => drop(guard),
                Err(_) => break,
            }
        }
    }
    if let Some(src) = state.active_source.take() {
        src.destroy();
    }
    if let Some(dev) = state.device.take() {
        dev.destroy();
    }
    if let Some(mgr) = state.manager.take() {
        mgr.destroy();
    }
    let _ = conn.flush();
}
