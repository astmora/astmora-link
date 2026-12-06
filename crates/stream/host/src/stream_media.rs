//! Synchronous capture/encode seam. GPU resources stay on their creating thread.
use anyhow::{ensure, Context, Result};
use media::{EncodedAu, FrameSource, VideoEncoder};
use metrics::{Clock, Stage, TraceLog};
use std::{sync::Arc, time::Instant};
#[cfg(windows)]
type Source = winmedia::WgcCapture;
#[cfg(target_os = "linux")]
type Source = capture::LinuxCapture;

pub(crate) enum NextAu {
    Frame(EncodedAu),
    #[cfg_attr(not(windows), allow(dead_code))]
    Idle,
    SizeChanged,
}

pub(crate) struct StreamMedia {
    source: Option<Box<Source>>,
    encoder: Option<(Box<dyn VideoEncoder>, u16, u16, u32, u32, session::control::VideoCodec)>,
    refresh_pending: RefreshRequest,
    stats_window_start: Instant,
    stats_frames: u64,
    stats_fresh: u64,
    stats_cap_us: u64,
    stats_enc_us: u64,
    stats_bytes: u64,
}

fn open_source(opts: &crate::ServeOpts, clock: Arc<Clock>) -> Result<Box<Source>> {
    #[cfg(target_os = "linux")]
    let source = Box::new(
        capture::LinuxCapture::for_display(
            clock,
            opts.fps,
            opts.capture_display.as_deref(),
            opts.capture_cursor,
        )
        .context("连接屏幕采集")?,
    );
    #[cfg(windows)]
    let source = Box::new(
        winmedia::WgcCapture::for_display_with_cursor(
            clock,
            opts.fps,
            opts.max_width,
            opts.max_height,
            opts.capture_display.as_deref(),
            opts.capture_cursor,
        )
        .context("WGC 采集")?,
    );
    let (w, h) = source.dims();
    ensure!(w % 2 == 0 && h % 2 == 0, "encoder requires even dimensions");
    Ok(source)
}

impl StreamMedia {
    pub fn open(opts: &crate::ServeOpts, clock: Arc<Clock>) -> Result<Self> {
        #[cfg(windows)]
        winmedia::com_init();
        let source = open_source(opts, clock)?;
        Ok(Self {
            source: Some(source),
            encoder: None,
            refresh_pending: RefreshRequest::armed(),
            stats_window_start: Instant::now(),
            stats_frames: 0,
            stats_fresh: 0,
            stats_cap_us: 0,
            stats_enc_us: 0,
            stats_bytes: 0,
        })
    }

    pub fn dims(&self) -> Result<(u16, u16)> {
        Ok(self.source.as_ref().context("capture source missing")?.dims())
    }

    pub fn active_display_name(&self) -> Option<String> {
        let source = self.source.as_ref()?;
        #[cfg(target_os = "linux")]
        {
            Some(source.display_name().to_string())
        }
        #[cfg(windows)]
        {
            source.display_name().map(str::to_string)
        }
    }

    #[allow(dead_code)]
    pub fn encoder_dims(&self) -> Option<(u16, u16)> {
        self.encoder.as_ref().map(|(_, w, h, _, _, _)| (*w, *h))
    }

    pub fn active_codec(&self) -> session::control::VideoCodec {
        self.encoder.as_ref().map(|e| e.5).unwrap_or_default()
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) -> Result<()> {
        if let Some(source) = self.source.as_mut() {
            #[cfg(windows)]
            source.set_cursor_capture(enabled)?;
            #[cfg(target_os = "linux")]
            source.set_cursor_capture(enabled);
        }
        Ok(())
    }

    pub fn start_session(
        &mut self,
        opts: &crate::ServeOpts,
        clock: Arc<Clock>,
        bitrate: u32,
        preferred_codec: session::control::VideoCodec,
    ) -> Result<session::control::VideoCodec> {
        #[cfg(windows)]
        {
            let _ = winmedia::ensure_console_session();
            // Drop any existing capture handle BEFORE reopening so DXGI Desktop Duplication
            // (which allows only one IDXGIOutputDuplication per output per process) does not
            // collide with itself with E_INVALIDARG (0x80070057).
            self.encoder = None;
            self.source = None;
            let source = open_source(opts, clock)?;
            self.source = Some(source);
        }
        #[cfg(not(windows))]
        let _ = clock;
        #[cfg(target_os = "linux")]
        if let Some(source) = self.source.as_mut() {
            source.set_fps(opts.fps);
        }
        self.refresh_pending.request(true);
        self.stats_window_start = Instant::now();
        self.stats_frames = 0;
        self.stats_fresh = 0;
        self.stats_cap_us = 0;
        self.stats_enc_us = 0;
        self.stats_bytes = 0;
        let (w, h) = self.dims()?;
        if self.encoder.as_ref().is_none_or(|(_, ew, eh, efps, br, ec)| {
            (*ew, *eh, *efps, *br, *ec) != (w, h, opts.fps, bitrate, preferred_codec)
        }) {
            let source = self.source.as_mut().context("capture source missing")?;
            let (e, actual_codec) =
                open_session_encoder_with_fallback(opts, source, w, h, bitrate, preferred_codec)?;
            self.encoder = Some((e, w, h, opts.fps, bitrate, actual_codec));
        }
        Ok(self.active_codec())
    }

    /// Release old encoder/capture handles before opening replacement display or dimensions.
    pub fn reopen(
        &mut self,
        opts: &crate::ServeOpts,
        clock: Arc<Clock>,
        bitrate: u32,
    ) -> Result<(u16, u16, session::control::VideoCodec)> {
        let prev_codec = self.active_codec();
        self.encoder = None;
        self.source = None;
        #[cfg(windows)]
        let _ = winmedia::ensure_console_session();
        let mut source = open_source(opts, clock)?;
        let (w, h) = source.dims();
        self.refresh_pending = RefreshRequest::armed();
        self.stats_window_start = Instant::now();
        self.stats_frames = 0;
        self.stats_fresh = 0;
        self.stats_cap_us = 0;
        self.stats_enc_us = 0;
        self.stats_bytes = 0;
        let (e, actual_codec) =
            open_session_encoder_with_fallback(opts, &mut source, w, h, bitrate, prev_codec)?;
        self.source = Some(source);
        self.encoder = Some((e, w, h, opts.fps, bitrate, actual_codec));
        Ok((w, h, actual_codec))
    }

    /// Prepare replacement before swapping; preserve the old encoder on failure.
    /// Successful changes request a refresh before the next emitted AU.
    pub fn set_bitrate(&mut self, opts: &crate::ServeOpts, bps: u32) -> Result<bool> {
        let (encoder, ew, eh, _efps, target, active_codec) =
            self.encoder.as_mut().context("session encoder missing")?;
        let (w, h, codec) = (*ew, *eh, *active_codec);
        let restarted = match encoder.set_bitrate(bps)? {
            media::BitrateUpdate::Unchanged => return Ok(false),
            media::BitrateUpdate::Accepted => {
                *target = bps;
                false
            }
            media::BitrateUpdate::RestartRequired => {
                let source = self.source.as_mut().context("capture source missing")?;
                let replacement = open_session_encoder(opts, source, w, h, bps, codec)?;
                *encoder = replacement;
                *target = bps;
                true
            }
        };
        if restarted {
            self.refresh_pending.request(true);
            self.stats_window_start = Instant::now();
            self.stats_frames = 0;
            self.stats_fresh = 0;
            self.stats_cap_us = 0;
            self.stats_enc_us = 0;
            self.stats_bytes = 0;
        }
        Ok(restarted)
    }

    /// Synchronize capture pacing FPS (and rebuild the encoder with prepare-before-swap
    /// semantics so rate-control VBV / sample durations match the new frame rate).
    pub fn set_fps(
        &mut self,
        opts: &crate::ServeOpts,
        fps: u32,
        override_bps: Option<u32>,
    ) -> Result<bool> {
        let fps = fps.max(1);
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(source) = self.source.as_mut() {
            source.set_fps(fps);
        }
        let Some((encoder, ew, eh, efps, target, active_codec)) = self.encoder.as_mut() else {
            return Ok(false);
        };
        let next_bps = override_bps.unwrap_or(*target);
        if *efps == fps && *target == next_bps {
            return Ok(false);
        }
        let (w, h, codec) = (*ew, *eh, *active_codec);
        let mut next_opts = opts.clone();
        next_opts.fps = fps;
        let source = self.source.as_mut().context("capture source missing")?;
        let replacement = open_session_encoder(&next_opts, source, w, h, next_bps, codec)?;
        *encoder = replacement;
        *efps = fps;
        *target = next_bps;
        self.refresh_pending.request(true);
        self.stats_window_start = Instant::now();
        self.stats_frames = 0;
        self.stats_fresh = 0;
        self.stats_cap_us = 0;
        self.stats_enc_us = 0;
        self.stats_bytes = 0;
        Ok(true)
    }

    pub fn next(
        &mut self,
        deadline: Instant,
        force_idr: bool,
        keepalive: bool,
        clock: &Clock,
        trace: &TraceLog,
    ) -> Result<NextAu> {
        self.refresh_pending.request(force_idr);
        #[cfg(not(windows))]
        media::synthetic::wait_until(deadline);
        let start = clock.now_us();
        let source = self.source.as_mut().context("capture source missing")?;
        #[cfg(windows)]
        let (frame, meta) = match source
            .next_frame_with_refresh(deadline, self.refresh_pending.is_pending() || keepalive)
        {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(NextAu::Idle),
            Err(e) if format!("{e:#}").contains("WGC size changed") => {
                return Ok(NextAu::SizeChanged);
            }
            Err(e) => return Err(e).context("WGC capture"),
        };
        #[cfg(target_os = "linux")]
        let (frame, meta) = {
            let _ = keepalive;
            source.next_frame(deadline).context("capture ended")?
        };
        let after_cap = clock.now_us();
        trace.mark(meta.frame_id, Stage::CaptureStart, start);
        trace.mark(meta.frame_id, Stage::Source, after_cap);
        #[cfg(windows)]
        let fresh = source.last_capture_fresh();
        #[cfg(not(windows))]
        let fresh = true;
        #[cfg(windows)]
        trace.mark_capture_fresh(meta.frame_id, fresh);
        if meta.frame_id == 0 {
            eprintln!("开始编码首帧");
        }
        let source_dims = source.dims();
        let (encoder, ew, eh, _, _, _) = self.encoder.as_mut().context("session encoder missing")?;
        if source_dims != (*ew, *eh) {
            return Ok(NextAu::SizeChanged);
        }
        let enc_start = clock.now_us();
        let au = encoder.encode(frame, meta, self.refresh_pending.is_pending())?;
        let enc_end = clock.now_us();
        self.refresh_pending.produced(au.meta.idr);
        trace.mark(au.meta.frame_id, Stage::EncodeOut, enc_end);
        trace.mark_meta(au.meta.frame_id, au.meta.pts_us, au.meta.idr);

        self.stats_frames += 1;
        if fresh {
            self.stats_fresh += 1;
        }
        self.stats_cap_us += after_cap.saturating_sub(start);
        self.stats_enc_us += enc_end.saturating_sub(enc_start);
        self.stats_bytes += au.data.len() as u64;
        let elapsed = self.stats_window_start.elapsed();
        if elapsed >= std::time::Duration::from_secs(5) && self.stats_frames > 0 {
            let secs = elapsed.as_secs_f64().max(0.001);
            let n = self.stats_frames;
            eprintln!(
                "[stream-live] {}x{} fps={:.1} fresh={}/{} cap_avg={:.2}ms enc_avg={:.2}ms avg_kb={:.1} mbps={:.2}",
                ew,
                eh,
                n as f64 / secs,
                self.stats_fresh,
                n,
                (self.stats_cap_us as f64 / n as f64) / 1000.0,
                (self.stats_enc_us as f64 / n as f64) / 1000.0,
                (self.stats_bytes as f64 / n as f64) / 1024.0,
                (self.stats_bytes as f64 * 8.0 / secs) / 1_000_000.0,
            );
            self.stats_window_start = Instant::now();
            self.stats_frames = 0;
            self.stats_fresh = 0;
            self.stats_cap_us = 0;
            self.stats_enc_us = 0;
            self.stats_bytes = 0;
        }
        Ok(NextAu::Frame(au))
    }

    pub fn end_session(&mut self, broken: bool) -> Result<()> {
        if broken {
            self.encoder = None;
        }
        Ok(())
    }
}

fn open_session_encoder_with_fallback(
    opts: &crate::ServeOpts,
    source: &mut Source,
    w: u16,
    h: u16,
    bitrate: u32,
    preferred: session::control::VideoCodec,
) -> Result<(Box<dyn VideoEncoder>, session::control::VideoCodec)> {
    if preferred == session::control::VideoCodec::Hevc {
        match open_session_encoder(opts, source, w, h, bitrate, preferred) {
            Ok(enc) => return Ok((enc, session::control::VideoCodec::Hevc)),
            Err(e) => {
                eprintln!("[encode] HEVC 硬件编码不可用，自动回退 H.264: {e:#}");
            }
        }
    }
    let enc = open_session_encoder(
        opts,
        source,
        w,
        h,
        bitrate,
        session::control::VideoCodec::H264,
    )?;
    Ok((enc, session::control::VideoCodec::H264))
}

fn open_session_encoder(
    opts: &crate::ServeOpts,
    source: &mut Source,
    w: u16,
    h: u16,
    bitrate: u32,
    codec: session::control::VideoCodec,
) -> Result<Box<dyn VideoEncoder>> {
    #[cfg(target_os = "linux")]
    let _ = source;
    #[cfg(target_os = "linux")]
    let encoder = crate::open_encoder(
        opts.va_device.as_deref(),
        w,
        h,
        opts.fps,
        bitrate,
        if opts.adaptive_bitrate {
            vaapi::RateControl::BitratePriority
        } else {
            vaapi::RateControl::default()
        },
        codec,
    )?;
    #[cfg(windows)]
    let encoder = {
        let win_codec = match codec {
            session::control::VideoCodec::H264 => winmedia::VideoCodec::H264,
            session::control::VideoCodec::Hevc => winmedia::VideoCodec::Hevc,
        };
        let enc = unsafe {
            winmedia::MftEncoder::new_with_d3d_and_codec(
                w.into(),
                h.into(),
                opts.fps,
                bitrate,
                source.dxgi_manager(),
                win_codec,
            )?
        };
        source.set_gpu_output(enc.is_d3d11_hardware())?;
        enc
    };
    Ok(Box::new(encoder))
}

/// Capture timeouts do not acknowledge a refresh; only an actual IDR AU (or
/// exhausting the bounded retry window for encoders with 1-2 frames of async
/// pipeline latency) clears it.
const MAX_REFRESH_RETRIES: u8 = 4;

#[derive(Default)]
struct RefreshRequest {
    remaining: u8,
}

impl RefreshRequest {
    fn armed() -> Self {
        Self {
            remaining: MAX_REFRESH_RETRIES,
        }
    }

    fn is_pending(&self) -> bool {
        self.remaining > 0
    }

    fn request(&mut self, requested: bool) {
        if requested {
            self.remaining = MAX_REFRESH_RETRIES;
        }
    }

    fn produced(&mut self, is_idr: bool) {
        if is_idr {
            self.remaining = 0;
        } else {
            self.remaining = self.remaining.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_survives_idle_and_is_rearmed_for_reconnect() {
        let mut pending = RefreshRequest::default();
        pending.request(true);
        for _ in 0..4 {
            pending.request(false);
            assert!(pending.is_pending());
        }
        pending.produced(true);
        assert!(!pending.is_pending());
        pending.request(true);
        assert!(pending.is_pending());
    }

    #[test]
    fn refresh_retries_when_async_encoder_emits_pipelined_non_idr_first() {
        let mut pending = RefreshRequest::default();
        pending.request(true);
        // Pipelined P-frame emitted before forced IDR takes effect
        pending.produced(false);
        assert!(pending.is_pending());
        // Actual IDR emitted on next frame clears pending immediately
        pending.produced(true);
        assert!(!pending.is_pending());
    }

    #[test]
    fn refresh_eventually_expires_if_encoder_never_marks_idr() {
        let mut pending = RefreshRequest::armed();
        for _ in 0..MAX_REFRESH_RETRIES {
            assert!(pending.is_pending());
            pending.produced(false);
        }
        assert!(!pending.is_pending());
    }
}
