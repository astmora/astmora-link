//! 48 kHz 立体声 s16 系统音频播放：Linux 走 `pw-cat`，Windows 走原生共享模式 WASAPI。播放失败不影响画面。

#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
#[cfg(target_os = "linux")]
use std::sync::atomic::Ordering;
#[cfg(target_os = "linux")]
use std::sync::mpsc::Receiver;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;
#[cfg(any(target_os = "linux", windows))]
use std::thread;
use std::thread::JoinHandle;
#[cfg(target_os = "linux")]
use wire::audio::{self, Pace};

pub struct AudioOut {
    tx: Option<SyncSender<Vec<u8>>>,
    join: Option<JoinHandle<()>>,
}

impl AudioOut {
    pub fn start(enabled: Arc<AtomicBool>) -> Self {
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = &enabled;
        #[cfg(target_os = "linux")]
        {
            let (tx, rx) = std::sync::mpsc::sync_channel(32);
            match thread::Builder::new()
                .name("moradesk-audio-play".into())
                .spawn(move || play(rx, enabled))
            {
                Ok(join) => {
                    return Self {
                        tx: Some(tx),
                        join: Some(join),
                    };
                }
                Err(err) => eprintln!("系统声音播放未启动，画面继续: {err}"),
            }
        }
        #[cfg(windows)]
        {
            let (tx, rx) = std::sync::mpsc::sync_channel(32);
            match thread::Builder::new()
                .name("moradesk-audio-play".into())
                .spawn(move || winmedia::audio_playback::run_playback(rx, enabled))
            {
                Ok(join) => {
                    return Self {
                        tx: Some(tx),
                        join: Some(join),
                    };
                }
                Err(err) => eprintln!("系统声音播放未启动，画面继续: {err}"),
            }
        }
        Self {
            tx: None,
            join: None,
        }
    }

    pub fn push(&self, body: Vec<u8>) {
        let Some(tx) = &self.tx else {
            return;
        };
        match tx.try_send(body) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(target_os = "linux")]
fn play(rx: Receiver<Vec<u8>>, enabled: Arc<AtomicBool>) {
    let mut child = match Command::new("pw-cat")
        .args([
            "-p",
            "--raw",
            "--latency",
            "24ms",
            "--format",
            "s16",
            "--rate",
            "48000",
            "--channels",
            "2",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("系统声音播放未启动，画面继续: {err}");
            return;
        }
    };
    let Some(mut stdin) = child.stdin.take() else {
        eprintln!("系统声音播放未启动，画面继续: pw-cat 没有标准输入");
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    eprintln!("系统声音播放已启动（pw-cat 48 kHz stereo）");
    let silence = [0u8; audio::PCM_BYTES];
    let mut expected = None;
    let mut announced = false;
    let mut bad_logged = false;
    while let Ok(body) = rx.recv() {
        if !enabled.load(Ordering::Relaxed) {
            expected = None;
            continue;
        }
        let packet = match audio::decode(&body) {
            Ok(packet) => packet,
            Err(_) => {
                if !bad_logged {
                    eprintln!("系统声音包无法解析，画面继续");
                    bad_logged = true;
                }
                continue;
            }
        };
        if packet.rate != audio::SAMPLE_RATE || packet.channels != audio::CHANNELS {
            if !bad_logged {
                eprintln!(
                    "系统声音格式不支持: {} Hz {} ch，画面继续",
                    packet.rate, packet.channels
                );
                bad_logged = true;
            }
            expected = None;
            continue;
        }
        let (pace, next) = audio::pace(expected, packet.seq);
        match pace {
            Pace::Drop => continue,
            Pace::Play { silence_packets } => {
                let mut failed = false;
                for _ in 0..silence_packets {
                    if stdin.write_all(&silence).is_err() {
                        failed = true;
                        break;
                    }
                }
                if failed || stdin.write_all(packet.pcm).is_err() {
                    eprintln!("系统声音播放中断，画面继续");
                    break;
                }
                expected = next;
                if !announced {
                    eprintln!("系统声音：正在播放");
                    announced = true;
                }
            }
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    if let Some(mut stderr) = child.stderr.take() {
        let mut tail = String::new();
        let _ = stderr.read_to_string(&mut tail);
        if !tail.trim().is_empty() {
            eprintln!("pw-cat: {}", tail.trim());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_without_a_player_does_not_block() {
        let audio = AudioOut {
            tx: None,
            join: None,
        };
        audio.push(vec![1, 2, 3]);
    }
}
