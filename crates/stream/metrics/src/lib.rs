#![allow(clippy::all)]
//! 全链路延迟打点。M0 约定：同一进程内 host/client 共享一个 `Clock`，
//! 跨机阶段由客户端经反馈信道回传各跳时间戳（M3），字段从第一天就按此设计。

use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 单调微秒时钟，进程内共享；跨机场景只比较同侧差值。
pub struct Clock {
    start: Instant,
    /// `start` 对应的 UTC 墙钟毫秒。跨机比时延时，两个锚点加上外部测得的
    /// 墙钟偏移即可把两机的单调时钟换算到同一时间轴。
    base_wall_ms: u64,
}

impl Clock {
    pub fn shared() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            base_wall_ms: wall_clock_ms(),
        })
    }
    pub fn now_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
    /// 本进程单调钟零点对应的 UTC 墙钟毫秒（自证跨机时延对齐用）。
    pub fn base_wall_ms(&self) -> u64 {
        self.base_wall_ms
    }
}

/// UTC 墙钟毫秒。用 `SystemTime` 的 UNIX_EPOCH 差值，Windows/Linux 同义。
fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 一帧在各跳的时间戳（µs，同一 Clock 域）。任一跳缺失即该帧不完整。
#[derive(Clone, Debug, Default, Serialize)]
pub struct Trace {
    pub frame_id: u64,
    pub pts_us: u64,
    pub idr: bool,
    // host 侧
    pub capture_start_us: Option<u64>,
    /// WGC returned a new capture, rather than reusing the previous image.
    pub capture_fresh: Option<bool>,
    pub source_us: Option<u64>,
    pub encode_out_us: Option<u64>,
    pub send_us: Option<u64>,
    // client 侧
    pub recv_us: Option<u64>,
    pub assemble_us: Option<u64>,
    pub decode_out_us: Option<u64>,
    /// Entry to target preparation. The selected frame may decode during it.
    pub present_prepare_start_us: Option<u64>,
    /// Decoded-frame selection, after the presentation target is available.
    pub present_start_us: Option<u64>,
    pub present_us: Option<u64>,
    /// 本帧经 FEC 校验恢复
    pub fec_recovered: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Stage {
    CaptureStart,
    Source,
    EncodeOut,
    Send,
    Recv,
    Assemble,
    DecodeOut,
    PresentPrepareStart,
    PresentStart,
    Present,
}

struct Inner {
    frames: BTreeMap<u64, Trace>,
    order: VecDeque<u64>,
    cap: usize,
    dropped_frames: u64,
    fec_recovered: u64,
    network: Option<NetworkReport>,
    presentation: Option<PresentationCounters>,
    /// 本进程单调钟零点对应的 UTC 墙钟毫秒；导出时一并写出，
    /// 使跨机时延分析不依赖易失的 stdout 日志。
    clock_base_wall_ms: u64,
}

/// Full-interval decoded-frame mailbox accounting, including warmup. These
/// presentation discards are independent of network loss and decoder failures.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct PresentationCounters {
    pub enqueued_frames: u64,
    pub dequeued_frames: u64,
    pub overflow_dropped_frames: u64,
    pub superseded_frames: u64,
    pub pending_frames: u64,
    pub high_water_frames: u64,
    pub wakeup_requests: u64,
}

/// Aggregate media counts, independent of the bounded per-frame trace window.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct MediaCounters {
    pub encoded_aus: u64,
    pub encoded_bytes: u64,
    /// Planned packetization bytes, before injection/errors, without transport headers.
    pub packetized_data_bytes: u64,
    pub packetized_parity_bytes: u64,
    pub video_received_packets: u64,
    /// Accepted video datagrams, including MDS2 headers and optional tag.
    pub video_received_bytes: u64,
    pub skipped_waiting_idr_aus: u64,
    /// API success includes deterministic injected loss; transport counts distinguish it.
    pub refresh_send_attempts: u64,
    pub refresh_send_api_ok: u64,
    pub refresh_received: u64,
    pub feedback_probe_attempts: u64,
    pub feedback_report_attempts: u64,
    pub feedback_send_api_ok: u64,
    pub feedback_reports_accepted: u64,
    pub feedback_reports_rejected: u64,
    pub feedback_malformed: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct NetworkReport {
    pub scope: &'static str,
    pub transport: serde_json::Value,
    pub media: MediaCounters,
    pub assembly: Option<serde_json::Value>,
    pub feedback: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate_control: Option<serde_json::Value>,
}

/// 线程安全的轨迹日志；按 frame_id 聚合双侧打点，容量上限淘汰最老帧。
#[derive(Clone)]
pub struct TraceLog {
    inner: Arc<Mutex<Inner>>,
}

impl TraceLog {
    pub fn new(cap: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                frames: BTreeMap::new(),
                order: VecDeque::new(),
                cap,
                dropped_frames: 0,
                fec_recovered: 0,
                network: None,
                presentation: None,
                clock_base_wall_ms: 0,
            })),
        }
    }

    pub fn mark(&self, frame_id: u64, stage: Stage, ts_us: u64) {
        let mut g = self.inner.lock().unwrap();
        let inner = &mut *g;
        if !inner.frames.contains_key(&frame_id) {
            if inner.frames.len() >= inner.cap {
                if let Some(oldest) = inner.order.pop_front() {
                    inner.frames.remove(&oldest);
                }
            }
            inner.order.push_back(frame_id);
            inner.frames.insert(
                frame_id,
                Trace {
                    frame_id,
                    ..Trace::default()
                },
            );
        }
        let t = inner.frames.get_mut(&frame_id).unwrap();
        let slot = match stage {
            Stage::CaptureStart => &mut t.capture_start_us,
            Stage::Source => &mut t.source_us,
            Stage::EncodeOut => &mut t.encode_out_us,
            Stage::Send => &mut t.send_us,
            Stage::Recv => &mut t.recv_us,
            Stage::Assemble => &mut t.assemble_us,
            Stage::DecodeOut => &mut t.decode_out_us,
            Stage::PresentPrepareStart => &mut t.present_prepare_start_us,
            Stage::PresentStart => &mut t.present_start_us,
            Stage::Present => &mut t.present_us,
        };
        *slot = Some(ts_us);
    }

    pub fn mark_meta(&self, frame_id: u64, pts_us: u64, idr: bool) {
        let mut g = self.inner.lock().unwrap();
        if let Some(t) = g.frames.get_mut(&frame_id) {
            t.pts_us = pts_us;
            t.idr = idr;
        }
    }

    pub fn mark_capture_fresh(&self, frame_id: u64, fresh: bool) {
        if let Some(t) = self.inner.lock().unwrap().frames.get_mut(&frame_id) {
            t.capture_fresh = Some(fresh);
        }
    }

    pub fn mark_fec_recovered(&self, frame_id: u64) {
        let mut g = self.inner.lock().unwrap();
        g.fec_recovered += 1;
        if let Some(t) = g.frames.get_mut(&frame_id) {
            t.fec_recovered = true;
        }
    }

    /// 接收侧放弃一帧（不完整且无法恢复）。
    pub fn count_dropped(&self) {
        self.inner.lock().unwrap().dropped_frames += 1;
    }

    /// 采集阶段间掉帧：source 序列出现空洞时由 host 侧补记。
    pub fn add_dropped(&self, n: u64) {
        self.inner.lock().unwrap().dropped_frames += n;
    }

    pub fn summary(&self, warmup_frames: usize) -> Summary {
        let g = self.inner.lock().unwrap();
        let traces: Vec<&Trace> = g.frames.values().collect();
        Summary::build(&traces, g.dropped_frames, g.fec_recovered, warmup_frames)
    }

    pub fn set_presentation(&self, counters: PresentationCounters) {
        self.inner.lock().unwrap().presentation = Some(counters);
    }

    /// End-of-interval snapshot only: no per-datagram locks or JSON in hot paths.
    pub fn set_network<T: Serialize, A: Serialize>(
        &self,
        transport: T,
        media: MediaCounters,
        assembly: Option<A>,
    ) -> serde_json::Result<()> {
        self.set_network_with_feedback(transport, media, assembly, None::<()>)
    }

    pub fn set_network_with_feedback<T: Serialize, A: Serialize, F: Serialize>(
        &self,
        transport: T,
        media: MediaCounters,
        assembly: Option<A>,
        feedback: Option<F>,
    ) -> serde_json::Result<()> {
        self.set_network_with_feedback_and_bitrate(transport, media, assembly, feedback, None::<()>)
    }

    pub fn set_network_with_feedback_and_bitrate<
        T: Serialize,
        A: Serialize,
        F: Serialize,
        B: Serialize,
    >(
        &self,
        transport: T,
        media: MediaCounters,
        assembly: Option<A>,
        feedback: Option<F>,
        bitrate_control: Option<B>,
    ) -> serde_json::Result<()> {
        let report = NetworkReport {
            scope: "full_local_stream_interval_including_warmup_not_delivery_proof",
            transport: serde_json::to_value(transport)?,
            media,
            assembly: assembly.map(serde_json::to_value).transpose()?,
            feedback: feedback.map(serde_json::to_value).transpose()?,
            bitrate_control: bitrate_control.map(serde_json::to_value).transpose()?,
        };
        self.inner.lock().unwrap().network = Some(report);
        Ok(())
    }

    /// 记录本进程单调钟零点对应的 UTC 墙钟毫秒，随导出的 JSON 一起落盘。
    pub fn set_clock_base_wall_ms(&self, base_wall_ms: u64) {
        self.inner.lock().unwrap().clock_base_wall_ms = base_wall_ms;
    }

    pub fn export_json(&self, warmup_frames: usize, path: &str) -> std::io::Result<()> {
        let g = self.inner.lock().unwrap();
        let report = Report {
            clock_base_wall_ms: (g.clock_base_wall_ms != 0).then_some(g.clock_base_wall_ms),
            summary: Summary::build(
                &g.frames.values().collect::<Vec<_>>(),
                g.dropped_frames,
                g.fec_recovered,
                warmup_frames,
            ),
            traces: g.frames.values().cloned().collect(),
            network: g.network.clone(),
            presentation: g.presentation,
        };
        let f = std::fs::File::create(path)?;
        serde_json::to_writer_pretty(f, &report)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    /// 本进程单调钟零点对应的 UTC 墙钟毫秒。跨机时延分析用它把本机的
    /// 单调时钟时间戳换算到墙钟时间轴。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_base_wall_ms: Option<u64>,
    pub summary: Summary,
    pub traces: Vec<Trace>,
    pub network: Option<NetworkReport>,
    /// Full interval, including warmup; absent in headless mode.
    pub presentation: Option<PresentationCounters>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Stats {
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub n: u64,
}

fn percentile_us(mut v: Vec<u64>) -> Stats {
    if v.is_empty() {
        return Stats {
            p50_us: 0,
            p95_us: 0,
            p99_us: 0,
            max_us: 0,
            n: 0,
        };
    }
    v.sort_unstable();
    let at = |q: f64| -> u64 {
        let idx = ((v.len() as f64 - 1.0) * q).round() as usize;
        v[idx.min(v.len() - 1)]
    };
    Stats {
        p50_us: at(0.50),
        p95_us: at(0.95),
        p99_us: at(0.99),
        max_us: v[v.len() - 1],
        n: v.len() as u64,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    /// Counts before warmup exclusion, limited to the retained trace window.
    pub observed_frames: u64,
    pub decoded_frames: u64,
    pub presented_frames: u64,
    pub warmup_frames_requested: u64,
    pub warmup_frames_skipped: u64,
    pub frames_complete: u64,
    pub frames_total: u64,
    pub dropped: u64,
    pub fec_recovered: u64,
    pub idr_frames: u64,
    pub fps: f64,
    /// Host-only throughput; never inferred from client presentation.
    pub send_fps: f64,
    pub fresh_captures: u64,
    pub repeated_captures: u64,
    /// Includes deadline waiting; this is not pure capture processing time.
    pub capture_wait_us: Stats,
    pub encode_us: Stats,
    pub packetize_send_us: Stats,
    pub send_gap_us: Stats,
    pub wire_us: Stats,
    pub assemble_us: Stats,
    pub decode_us: Stats,
    /// Local decoded-frame selection wait; excludes the presentation call.
    pub present_queue_us: Stats,
    /// Target preparation to selection, including surface acquisition. May
    /// overlap decode/queue time; do not add it to those stage durations.
    pub present_prepare_us: Stats,
    /// Selection to submission, including CPU upload; not physical display.
    pub present_call_us: Stats,
    pub e2e_us: Stats,
    pub present_gap_us: Stats,
}

impl Summary {
    fn build(traces: &[&Trace], dropped: u64, fec_recovered: u64, warmup: usize) -> Summary {
        // 预热宽限：跳过前 warmup 帧再统计（v1 教训：首 8-10s 不是稳态）
        let skip = warmup.min(traces.len());
        let usable = &traces[skip..];

        fn diff(_t: &Trace, a: Option<u64>, b: Option<u64>) -> Option<u64> {
            match (a, b) {
                (Some(x), Some(y)) if y >= x => Some(y - x),
                _ => None,
            }
        }
        let collect = |f: fn(&Trace) -> Option<u64>| -> Vec<u64> {
            usable.iter().filter_map(|t| f(t)).collect()
        };

        let encode = collect(|t| diff(t, t.source_us, t.encode_out_us));
        let capture_wait = collect(|t| diff(t, t.capture_start_us, t.source_us));
        let packetize_send = collect(|t| diff(t, t.encode_out_us, t.send_us));
        let mut sends: Vec<u64> = usable.iter().filter_map(|t| t.send_us).collect();
        sends.sort_unstable();
        let send_gaps: Vec<u64> = sends.windows(2).map(|w| w[1] - w[0]).collect();
        let send_fps = match (sends.first(), sends.last()) {
            (Some(a), Some(b)) if b > a => (sends.len() - 1) as f64 * 1_000_000.0 / (b - a) as f64,
            _ => 0.0,
        };
        let wire = collect(|t| diff(t, t.send_us, t.recv_us));
        let assemble = collect(|t| diff(t, t.recv_us, t.assemble_us));
        let decode = collect(|t| diff(t, t.assemble_us, t.decode_out_us));
        let present_queue = collect(|t| diff(t, t.decode_out_us, t.present_start_us));
        let present_prepare = collect(|t| diff(t, t.present_prepare_start_us, t.present_start_us));
        let present_call = collect(|t| diff(t, t.present_start_us, t.present_us));
        let e2e = collect(|t| diff(t, t.source_us, t.present_us));

        // 呈现帧间距与 FPS：以 present_us 序列计算
        let mut presents: Vec<u64> = usable.iter().filter_map(|t| t.present_us).collect();
        presents.sort_unstable();
        let mut gaps = Vec::with_capacity(presents.len());
        for w in presents.windows(2) {
            gaps.push(w[1] - w[0]);
        }
        let fps = if presents.len() >= 2 {
            let span = presents[presents.len() - 1] - presents[0];
            if span > 0 {
                (presents.len() as f64 - 1.0) * 1_000_000.0 / span as f64
            } else {
                0.0
            }
        } else {
            0.0
        };

        Summary {
            observed_frames: traces.len() as u64,
            decoded_frames: traces.iter().filter(|t| t.decode_out_us.is_some()).count() as u64,
            presented_frames: traces.iter().filter(|t| t.present_us.is_some()).count() as u64,
            warmup_frames_requested: warmup as u64,
            warmup_frames_skipped: skip as u64,
            frames_complete: usable.iter().filter(|t| t.present_us.is_some()).count() as u64,
            frames_total: usable.len() as u64,
            dropped,
            fec_recovered,
            idr_frames: usable.iter().filter(|t| t.idr).count() as u64,
            fps,
            send_fps,
            fresh_captures: usable
                .iter()
                .filter(|t| t.capture_fresh == Some(true))
                .count() as u64,
            repeated_captures: usable
                .iter()
                .filter(|t| t.capture_fresh == Some(false))
                .count() as u64,
            capture_wait_us: percentile_us(capture_wait),
            encode_us: percentile_us(encode),
            packetize_send_us: percentile_us(packetize_send),
            send_gap_us: percentile_us(send_gaps),
            wire_us: percentile_us(wire),
            assemble_us: percentile_us(assemble),
            decode_us: percentile_us(decode),
            present_queue_us: percentile_us(present_queue),
            present_prepare_us: percentile_us(present_prepare),
            present_call_us: percentile_us(present_call),
            e2e_us: percentile_us(e2e),
            present_gap_us: percentile_us(gaps),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Stage, TraceLog};

    #[test]
    fn surface_preparation_can_start_before_the_selected_frame_is_decoded() {
        let trace = TraceLog::new(16);
        for id in 0..4 {
            let base = id * 10_000;
            trace.mark(id, Stage::PresentPrepareStart, base + 100);
            trace.mark(id, Stage::DecodeOut, base + 2_000);
            trace.mark(id, Stage::PresentStart, base + 2_000 + id * 100);
            trace.mark(id, Stage::Present, base + 2_500 + id * 100);
        }
        let s = trace.summary(1);
        assert_eq!(s.present_prepare_us.n, 3);
        assert_eq!(s.present_prepare_us.p50_us, 2_100);
        assert_eq!(s.present_prepare_us.p95_us, 2_200);
        assert_eq!(s.present_prepare_us.p99_us, 2_200);
        assert_eq!(s.present_queue_us.p95_us, 300);
        assert_eq!(s.present_call_us.p95_us, 500);
        assert_eq!(s.e2e_us.n, 0);
    }

    #[test]
    fn presentation_wait_and_call_are_local_and_exclude_warmup() {
        let trace = TraceLog::new(16);
        for id in 0..4 {
            let base = id * 10_000;
            trace.mark(id, Stage::DecodeOut, base + 1_000);
            trace.mark(id, Stage::PresentStart, base + 1_000 + id * 100);
            trace.mark(id, Stage::Present, base + 1_500 + id * 100);
        }
        let s = trace.summary(1);
        assert_eq!(s.present_queue_us.n, 3);
        assert_eq!(s.present_queue_us.p50_us, 200);
        assert_eq!(s.present_queue_us.p95_us, 300);
        assert_eq!(s.present_queue_us.p99_us, 300);
        assert_eq!(s.present_call_us.p95_us, 500);
        assert_eq!(s.e2e_us.n, 0); // No cross-machine source clock invented.
    }

    #[test]
    fn headless_or_inverted_presentation_stages_do_not_create_zero_latency_samples() {
        let trace = TraceLog::new(16);
        trace.mark(0, Stage::DecodeOut, 100);
        trace.mark(0, Stage::Present, 101); // Headless has no present call.
        trace.mark(1, Stage::DecodeOut, 200);
        trace.mark(1, Stage::PresentStart, 199);
        trace.mark(1, Stage::Present, 198);
        let s = trace.summary(0);
        assert_eq!(s.present_queue_us.n, 0);
        assert_eq!(s.present_prepare_us.n, 0);
        assert_eq!(s.present_call_us.n, 0);
    }

    #[test]
    fn presentation_counters_survive_trace_eviction_and_warmup() {
        let trace = TraceLog::new(1);
        trace.mark(0, Stage::DecodeOut, 10);
        trace.mark(1, Stage::DecodeOut, 20);
        trace.set_presentation(super::PresentationCounters {
            enqueued_frames: 2,
            dequeued_frames: 1,
            superseded_frames: 1,
            high_water_frames: 2,
            wakeup_requests: 1,
            ..Default::default()
        });
        let path = std::env::temp_dir().join(format!(
            "moradesk-presentation-test-{}.json",
            std::process::id()
        ));
        trace.export_json(100, path.to_str().unwrap()).unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report["summary"]["frames_complete"], 0);
        assert_eq!(report["presentation"]["enqueued_frames"], 2);
        assert_eq!(report["presentation"]["superseded_frames"], 1);
        assert_eq!(report["summary"]["dropped"], 0);
    }

    #[test]
    fn network_export_is_full_interval_even_when_warmup_excludes_all_frames() {
        let trace = TraceLog::new(1);
        trace.mark(1, Stage::Recv, 10);
        trace.mark(2, Stage::Recv, 20); // evicts first per-frame trace only
        trace
            .set_network(
                serde_json::json!({"recv_socket_bytes": 1236, "elapsed_us": 1000}),
                super::MediaCounters {
                    video_received_packets: 1,
                    ..Default::default()
                },
                Some(serde_json::json!({"pending_aus": 1})),
            )
            .unwrap();
        let path = std::env::temp_dir().join(format!(
            "moradesk-network-export-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        trace.export_json(300, path.to_str().unwrap()).unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report["summary"]["frames_complete"], 0);
        assert_eq!(report["traces"].as_array().unwrap().len(), 1);
        assert_eq!(report["network"]["transport"]["recv_socket_bytes"], 1236);
        assert_eq!(report["network"]["media"]["video_received_packets"], 1);
        assert_eq!(report["network"]["assembly"]["pending_aus"], 1);
        assert!(report["network"]["scope"]
            .as_str()
            .unwrap()
            .contains("including_warmup"));
    }

    #[test]
    fn host_120fps_does_not_require_present_timestamps() {
        let trace = TraceLog::new(32);
        for id in 0..5 {
            let t = 1_000 + id * 8_333;
            trace.mark(id, Stage::CaptureStart, t);
            trace.mark(id, Stage::Source, t + 100);
            trace.mark_capture_fresh(id, id % 2 == 0);
            trace.mark(id, Stage::EncodeOut, t + 2_100);
            trace.mark(id, Stage::Send, t + 2_400);
        }
        let s = trace.summary(1);
        assert!((s.send_fps - 120.0).abs() < 0.01);
        assert_eq!(s.fps, 0.0);
        assert_eq!(s.fresh_captures, 2);
        assert_eq!(s.repeated_captures, 2);
        assert_eq!(s.capture_wait_us.p95_us, 100);
        assert_eq!(s.encode_us.p95_us, 2_000);
        assert_eq!(s.packetize_send_us.p95_us, 300);
        assert_eq!(s.send_gap_us.n, 3);
        assert_eq!(trace.summary(300).send_gap_us.n, 0);
    }

    #[test]
    fn warmup_does_not_hide_observed_decode_or_present_counts() {
        let trace = TraceLog::new(32);
        for id in 0..3 {
            trace.mark(id, Stage::Recv, 1_000 + id * 17_000);
            trace.mark(id, Stage::Assemble, 1_100 + id * 17_000);
            trace.mark(id, Stage::DecodeOut, 2_000 + id * 17_000);
            trace.mark(id, Stage::Present, 3_000 + id * 17_000);
        }
        let summary = serde_json::to_value(trace.summary(300)).unwrap();
        assert_eq!(summary["observed_frames"], 3);
        assert_eq!(summary["decoded_frames"], 3);
        assert_eq!(summary["presented_frames"], 3);
        assert_eq!(summary["warmup_frames_requested"], 300);
        assert_eq!(summary["warmup_frames_skipped"], 3);
        assert_eq!(summary["frames_complete"], 0);

        let summary = serde_json::to_value(trace.summary(1)).unwrap();
        assert_eq!(summary["observed_frames"], 3);
        assert_eq!(summary["warmup_frames_skipped"], 1);
        assert_eq!(summary["frames_complete"], 2);
        assert_eq!(summary["decode_us"]["n"], 2);
        assert_eq!(summary["present_gap_us"]["p95_us"], 17_000);
    }

    #[test]
    fn empty_trace_is_distinct_from_warmup_only_trace() {
        let summary = serde_json::to_value(TraceLog::new(32).summary(300)).unwrap();
        assert_eq!(summary["observed_frames"], 0);
        assert_eq!(summary["decoded_frames"], 0);
        assert_eq!(summary["presented_frames"], 0);
        assert_eq!(summary["warmup_frames_skipped"], 0);
    }
}
