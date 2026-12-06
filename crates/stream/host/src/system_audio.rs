//! 进程级系统声音采集。整个进程只打开一次环回，会话结束不关掉它。
//! 采集线程只往队列里放 PCM，发送在画面线程上做，避免环回初始化或 UDP 发送把画面卡住。
//! 打开失败或发送失败只记日志。

use std::collections::VecDeque;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
#[cfg(windows)]
use std::time::{Duration, Instant};

const QUEUE_CAP: usize = 24;
const PACKETS_PER_TICK: usize = 16;

struct Queue {
    inner: Mutex<VecDeque<Vec<u8>>>,
}

impl Queue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(QUEUE_CAP)),
        }
    }

    #[cfg(any(windows, target_os = "linux", test))]
    fn push(&self, body: &[u8]) {
        let mut queue = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        if queue.len() == QUEUE_CAP {
            queue.pop_front();
        }
        queue.push_back(body.to_vec());
    }

    fn pop(&self) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .pop_front()
    }
}

pub struct SystemAudio {
    stop: Arc<AtomicBool>,
    queue: Arc<Queue>,
    join: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    child: Arc<Mutex<Option<Child>>>,
}

impl SystemAudio {
    /// 在编码管线已经建好、第一帧还没送进去之前调用。设备打不开就返回空队列。
    pub fn start() -> Self {
        #[cfg(windows)]
        {
            return start_windows();
        }
        #[cfg(target_os = "linux")]
        {
            return start_linux();
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Self {
                stop: Arc::new(AtomicBool::new(true)),
                queue: Arc::new(Queue::new()),
                join: None,
            }
        }
    }

    /// 画面线程每拍调用。一次最多取几包，声音追不上就丢掉最旧的。
    pub fn drain(&self, mut send: impl FnMut(&[u8])) {
        for _ in 0..PACKETS_PER_TICK {
            let Some(body) = self.queue.pop() else {
                break;
            };
            send(&body);
        }
    }
}

impl Drop for SystemAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(join) = self.join.take() {
            if join.join().is_err() {
                eprintln!("系统声音线程异常退出，画面继续");
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn start_linux() -> SystemAudio {
    let stop = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(Queue::new());
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let flag = Arc::clone(&stop);
    let queued = Arc::clone(&queue);
    let child_ref = Arc::clone(&child_slot);
    let join = std::thread::Builder::new()
        .name("moradesk-audio".into())
        .spawn(move || run_linux(flag, queued, child_ref))
        .map_err(|err| eprintln!("系统声音线程未启动，画面继续: {err}"))
        .ok();
    SystemAudio {
        stop,
        queue,
        join,
        child: child_slot,
    }
}

#[cfg(target_os = "linux")]
fn run_linux(stop: Arc<AtomicBool>, queue: Arc<Queue>, child_slot: Arc<Mutex<Option<Child>>>) {
    let mut seq = 0u32;
    let mut pcm = [0u8; wire::audio::PCM_BYTES];
    let mut pkt = Vec::with_capacity(wire::audio::AUDIO_HEADER_LEN + wire::audio::PCM_BYTES);
    let mut announced = false;
    let mut last_err: Option<String> = None;
    let runtime = capture::runtime_dir();

    while !stop.load(Ordering::Relaxed) {
        let mut cmd = Command::new("pw-cat");
        cmd.args([
            "--record",
            "-P",
            r#"{"stream.capture.sink":true}"#,
            "--raw",
            "--latency",
            "12ms",
            "--format",
            "s16",
            "--rate",
            "48000",
            "--channels",
            "2",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
            cmd.env("XDG_RUNTIME_DIR", &runtime);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("pw-cat 启动失败: {e}");
                if last_err.as_deref() != Some(msg.as_str()) {
                    eprintln!("系统声音采集不可用（画面继续）: {msg}");
                    last_err = Some(msg);
                }
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                continue;
            }
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            break;
        };
        *child_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        if !announced {
            println!("系统声音采集：PipeWire 监听输出 (pw-cat 48000 Hz 2ch s16)");
            announced = true;
        }
        last_err = None;
        while !stop.load(Ordering::Relaxed) {
            match stdout.read_exact(&mut pcm) {
                Ok(()) => {
                    if wire::audio::encode(
                        seq,
                        wire::audio::SAMPLE_RATE,
                        wire::audio::CHANNELS,
                        &pcm,
                        &mut pkt,
                    )
                    .is_ok()
                    {
                        queue.push(&pkt);
                    }
                    seq = seq.wrapping_add(1);
                }
                Err(e) => {
                    if !stop.load(Ordering::Relaxed) {
                        let msg = format!("pw-cat 读取中断: {e}");
                        if last_err.as_deref() != Some(msg.as_str()) {
                            eprintln!("系统声音采集重连中（画面继续）: {msg}");
                            last_err = Some(msg);
                        }
                    }
                    break;
                }
            }
        }
        if let Some(mut c) = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if !stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

#[cfg(windows)]
fn start_windows() -> SystemAudio {
    let stop = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(Queue::new());
    let ready = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let queued = Arc::clone(&queue);
    let ready_flag = Arc::clone(&ready);
    let join = std::thread::Builder::new()
        .name("moradesk-audio".into())
        .spawn(move || run(flag, queued, ready_flag))
        .map_err(|err| eprintln!("系统声音线程未启动，画面继续: {err}"))
        .ok();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready.load(Ordering::Relaxed) && Instant::now() < deadline {
        if join.as_ref().is_some_and(|handle| handle.is_finished()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !ready.load(Ordering::Relaxed) {
        eprintln!("系统声音采集未就绪，画面继续");
    }
    SystemAudio { stop, queue, join }
}

#[cfg(windows)]
fn run(stop: Arc<AtomicBool>, queue: Arc<Queue>, ready: Arc<AtomicBool>) {
    let mut last_err: Option<String> = None;
    while !stop.load(Ordering::Relaxed) {
        let mut on_ready = || {
            last_err = None;
            ready.store(true, Ordering::Relaxed);
        };
        let result = winmedia::capture_render_loopback(&stop, &mut on_ready, |body| {
            queue.push(body);
            !stop.load(Ordering::Relaxed)
        });
        ready.store(true, Ordering::Relaxed);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match result {
            Ok(()) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                let msg = format!("{err:#}");
                if last_err.as_deref() != Some(msg.as_str()) {
                    eprintln!("系统声音采集暂不可用（自动重试中），画面继续: {msg}");
                    last_err = Some(msg);
                }
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_keeps_newest_when_full() {
        let queue = Queue::new();
        for n in 0..QUEUE_CAP + 3 {
            queue.push(&[n as u8]);
        }
        let mut got = Vec::new();
        while let Some(body) = queue.pop() {
            got.push(body[0]);
        }
        assert_eq!(got, (3..QUEUE_CAP as u8 + 3).collect::<Vec<_>>());
    }

    #[test]
    fn drain_emits_up_to_packets_per_tick() {
        let audio = SystemAudio {
            stop: Arc::new(AtomicBool::new(true)),
            queue: Arc::new(Queue::new()),
            join: None,
            #[cfg(target_os = "linux")]
            child: Arc::new(Mutex::new(None)),
        };
        for n in 0..QUEUE_CAP {
            audio.queue.push(&[n as u8]);
        }
        let mut first = Vec::new();
        audio.drain(|body| first.push(body[0]));
        assert_eq!(first, (0..PACKETS_PER_TICK as u8).collect::<Vec<_>>());
        let mut rest = Vec::new();
        audio.drain(|body| rest.push(body[0]));
        assert_eq!(
            rest,
            (PACKETS_PER_TICK as u8..QUEUE_CAP as u8).collect::<Vec<_>>()
        );
    }
}
