/**
 * 双解码器自动适配引擎：
 * - WebCodecs (`VideoDecoder`)：HTTPS 或 localhost/127.0.0.1 下首选，极低延迟直接绘制到 <canvas>
 * - fMP4 + MediaSource Extensions (MSE)：普通局域网明文 HTTP (如 http://192.168.x.x:45876) 下自动启用，
 *   免自签证书弹窗，依然利用浏览器原生硬件 H.264 解码器，并主动贴紧 live-edge 控制延迟。
 */

import {
  buildAvcCRecord,
  buildFmp4InitSegment,
  buildFmp4MediaSegment,
  bytesEqual,
  codecStringFromSps,
  concatBytes,
  parseAnnexBAu,
} from "./h264Fmp4";

export type DecoderPreference = "auto" | "webcodecs" | "mse";
export type ActiveDecoderBackend = "webcodecs" | "mse" | "none";

interface PlayerCallbacks {
  onBackendChange?: (backend: ActiveDecoderBackend, reason?: string) => void;
  onResolutionChange?: (w: number, h: number) => void;
  onRequestIdr?: () => void;
  onFrameDecoded?: () => void;
  onError?: (message: string) => void;
}

const MSE_TIMESCALE = 90000;

type AnyMediaSourceCtor = typeof MediaSource;

function getMediaSourceCtor(): AnyMediaSourceCtor | null {
  if (typeof window === "undefined") return null;
  if (typeof window.MediaSource === "function") return window.MediaSource;
  const managed = (window as unknown as { ManagedMediaSource?: AnyMediaSourceCtor })
    .ManagedMediaSource;
  if (typeof managed === "function") return managed;
  return null;
}

export function isWebCodecsAvailable(): boolean {
  if (typeof window === "undefined") return false;
  return (
    typeof (window as unknown as { VideoDecoder?: unknown }).VideoDecoder === "function" &&
    typeof (window as unknown as { EncodedVideoChunk?: unknown }).EncodedVideoChunk ===
      "function"
  );
}

export function isMseAvailable(): boolean {
  return getMediaSourceCtor() !== null;
}

export class WebVideoPlayer {
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D | null;
  private video: HTMLVideoElement;
  private callbacks: PlayerCallbacks;

  private preference: DecoderPreference = "auto";
  private backend: ActiveDecoderBackend = "none";
  private webcodecsFailed = false;
  private destroyed = false;

  // Cached H.264 stream configuration
  private sps: Uint8Array | null = null;
  private pps: Uint8Array | null = null;
  private codecStr = "avc1.42e01f";
  private width = 0;
  private height = 0;
  private lastIdrAu: {
    data: Uint8Array;
    width: number;
    height: number;
    ptsUs: number;
    fps: number;
  } | null = null;

  // WebCodecs state
  private wcDecoder: VideoDecoder | null = null;
  private wcConfiguredKey = "";
  private wcWaitingKey = true;
  private wcPendingFrame: VideoFrame | null = null;
  private wcRafId = 0;
  private wcLastPaintMs = 0;
  private lastIdrReqMs = 0;

  // MSE state
  private mediaSource: MediaSource | null = null;
  private mediaSourceUrl: string | null = null;
  private sourceBuffer: SourceBuffer | null = null;
  private mseQueue: Uint8Array[] = [];
  private mseCodec = "";
  private mseInitSent = false;
  private mseWaitingKey = true;
  private mseSeq = 1;
  private mseDecodeTime = 0n;
  private mseLastPtsUs: number | null = null;
  private msePendingIdrSeek = false;
  private msePendingIdleSeek = false;
  private mseSyncTimer = 0;
  private mseLastEvictMs = 0;
  private hasNotifiedFirstFrame = false;
  private wcNotifiedFirstFrame = false;
  private mseAutoplayBlocked = false;
  private mseLastFps = 60;

  constructor(
    canvas: HTMLCanvasElement,
    video: HTMLVideoElement,
    preference: DecoderPreference,
    callbacks: PlayerCallbacks
  ) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d", { alpha: false, desynchronized: true });
    this.video = video;
    this.preference = preference;
    this.callbacks = callbacks;
    this.selectBackend(preference);
  }

  getActiveBackend(): ActiveDecoderBackend {
    return this.backend;
  }

  setPreference(pref: DecoderPreference): void {
    if (this.preference === pref) return;
    this.preference = pref;
    if (pref === "webcodecs") {
      this.webcodecsFailed = false;
    }
    this.selectBackend(pref);
    if (this.lastIdrAu) {
      const snap = this.lastIdrAu;
      this.pushAu(snap.data, snap.width, snap.height, snap.ptsUs, true, snap.fps);
    } else {
      this.callbacks.onRequestIdr?.();
    }
  }

  private selectBackend(pref: DecoderPreference): void {
    this.teardownWebCodecs();
    this.teardownMse();

    const canWc = isWebCodecsAvailable() && !this.webcodecsFailed;
    const canMse = isMseAvailable();

    let next: ActiveDecoderBackend = "none";
    let reason = "";
    if (pref === "webcodecs" && canWc) {
      next = "webcodecs";
      reason = "手动选择 WebCodecs";
    } else if (pref === "mse" && canMse) {
      next = "mse";
      reason = "手动选择 MSE";
    } else if (canWc) {
      next = "webcodecs";
      reason = "安全上下文 · WebCodecs 硬解";
    } else if (canMse) {
      next = "mse";
      reason =
        typeof window !== "undefined" && !window.isSecureContext
          ? "局域网 HTTP · 自动 fMP4/MSE 硬解"
          : "自动 fMP4/MSE 硬解";
    }

    this.backend = next;
    this.callbacks.onBackendChange?.(next, reason);
    if (next === "none") {
      this.callbacks.onError?.("当前浏览器既不支持 WebCodecs 也不支持 MediaSource (MSE) H.264 解码");
    }
  }

  pushAu(
    annexB: Uint8Array,
    width: number,
    height: number,
    ptsUs: number,
    isIdrFlag: boolean,
    fps = 60
  ): void {
    if (this.destroyed || this.backend === "none") return;

    const parsed = parseAnnexBAu(annexB);
    const isIdr = isIdrFlag || parsed.hasIdr;

    let configChanged = false;
    if (parsed.sps && !bytesEqual(parsed.sps, this.sps)) {
      this.sps = new Uint8Array(parsed.sps);
      this.codecStr = codecStringFromSps(this.sps);
      configChanged = true;
    }
    if (parsed.pps && !bytesEqual(parsed.pps, this.pps)) {
      this.pps = new Uint8Array(parsed.pps);
      configChanged = true;
    }
    if (width > 0 && height > 0 && (width !== this.width || height !== this.height)) {
      this.width = width;
      this.height = height;
      configChanged = true;
      this.callbacks.onResolutionChange?.(width, height);
    }

    if (isIdr && this.sps && this.pps) {
      this.lastIdrAu = {
        data: new Uint8Array(annexB),
        width: this.width || width,
        height: this.height || height,
        ptsUs,
        fps,
      };
    }

    if (!parsed.hasVcl || parsed.avccSample.length === 0) {
      return;
    }
    if (!this.sps || !this.pps) {
      if (isIdr) {
        this.callbacks.onRequestIdr?.();
      }
      return;
    }

    if (this.backend === "webcodecs") {
      this.feedWebCodecs(parsed.avccSample, ptsUs, isIdr, configChanged);
    } else if (this.backend === "mse") {
      this.feedMse(parsed.avccSample, ptsUs, isIdr, configChanged, fps);
    }
  }

  private requestIdrThrottled(): void {
    const now = performance.now();
    if (now - this.lastIdrReqMs >= 350) {
      this.lastIdrReqMs = now;
      this.callbacks.onRequestIdr?.();
    }
  }

  private presentWebCodecsFrame(frame: VideoFrame): void {
    try {
      if (this.destroyed) return;
      const fw = frame.displayWidth || frame.codedWidth;
      const fh = frame.displayHeight || frame.codedHeight;
      if (fw > 0 && fh > 0 && (this.canvas.width !== fw || this.canvas.height !== fh)) {
        this.canvas.width = fw;
        this.canvas.height = fh;
      }
      this.ctx?.drawImage(frame, 0, 0);
      this.wcLastPaintMs = performance.now();
      if (!this.wcNotifiedFirstFrame) {
        this.wcNotifiedFirstFrame = true;
        this.callbacks.onFrameDecoded?.();
      }
    } finally {
      frame.close();
    }
  }

  private scheduleWebCodecsPresent(): void {
    if (this.wcRafId) return;
    this.wcRafId = requestAnimationFrame(() => {
      this.wcRafId = 0;
      const frame = this.wcPendingFrame;
      this.wcPendingFrame = null;
      if (!frame) return;
      this.presentWebCodecsFrame(frame);
    });
  }

  private feedWebCodecs(
    avccSample: Uint8Array,
    ptsUs: number,
    isIdr: boolean,
    configChanged: boolean
  ): void {
    if (!this.sps || !this.pps) return;
    const configKey = `${this.codecStr}:${this.width}x${this.height}:${this.sps.length}:${this.pps.length}`;

    if (!this.wcDecoder || this.wcDecoder.state === "closed" || configChanged || this.wcConfiguredKey !== configKey) {
      this.teardownWebCodecs();
      try {
        const avcC = buildAvcCRecord(this.sps, this.pps);
        const decoder = new VideoDecoder({
          output: (frame: VideoFrame) => {
            if (this.destroyed) {
              frame.close();
              return;
            }
            // Paint immediately on first frame after idle (>=45ms gap -> 0ms click/keystroke response),
            // and align continuous 60fps streams to VSync via single-slot RAF mailbox so window drags
            // and scrolling stay completely judder-free (matching native wgpu VSync presentation).
            const now = performance.now();
            if (!this.wcRafId && !this.wcPendingFrame && now - this.wcLastPaintMs >= 45) {
              this.presentWebCodecsFrame(frame);
              return;
            }
            if (this.wcPendingFrame) {
              this.wcPendingFrame.close();
            }
            this.wcPendingFrame = frame;
            this.scheduleWebCodecsPresent();
          },
          error: (err: DOMException) => {
            this.fallbackFromWebCodecs(`WebCodecs 解码异常 (${err.message || err.name})，已自动切至 MSE`);
          },
        });
        const baseConfig: VideoDecoderConfig = {
          codec: this.codecStr,
          description: avcC,
          optimizeForLatency: true,
        };
        try {
          decoder.configure({
            ...baseConfig,
            hardwareAcceleration: "prefer-hardware",
          });
        } catch {
          decoder.configure({
            ...baseConfig,
            hardwareAcceleration: "no-preference",
          });
        }
        this.wcDecoder = decoder;
        this.wcConfiguredKey = configKey;
        this.wcWaitingKey = true;
      } catch (e) {
        this.fallbackFromWebCodecs(
          `WebCodecs 初始化失败 (${e instanceof Error ? e.message : String(e)})，已自动切至 MSE`
        );
        return;
      }
    }

    if (this.wcWaitingKey) {
      if (!isIdr) return;
      this.wcWaitingKey = false;
    }

    if (!this.wcDecoder || this.wcDecoder.state !== "configured") return;

    // 防止后台标签或解码严重积压：超阈值立即 reset 排空旧帧再等新 IDR，避免新 IDR 排在陈旧队列后
    if (this.wcDecoder.decodeQueueSize > 6 || (isIdr && this.wcDecoder.decodeQueueSize > 2)) {
      try {
        const avcC = buildAvcCRecord(this.sps, this.pps);
        this.wcDecoder.reset();
        this.wcDecoder.configure({
          codec: this.codecStr,
          description: avcC,
          optimizeForLatency: true,
          hardwareAcceleration: "prefer-hardware",
        });
      } catch {
        this.teardownWebCodecs();
        this.requestIdrThrottled();
        return;
      }
      if (!isIdr) {
        this.wcWaitingKey = true;
        this.requestIdrThrottled();
        return;
      }
    }

    try {
      const chunk = new EncodedVideoChunk({
        type: isIdr ? "key" : "delta",
        timestamp: ptsUs,
        data: avccSample,
      });
      this.wcDecoder.decode(chunk);
    } catch (e) {
      this.fallbackFromWebCodecs(
        `WebCodecs 喂帧失败 (${e instanceof Error ? e.message : String(e)})，已自动切至 MSE`
      );
    }
  }

  private fallbackFromWebCodecs(reason: string): void {
    if (this.destroyed) return;
    this.webcodecsFailed = true;
    this.teardownWebCodecs();
    if (isMseAvailable()) {
      this.backend = "mse";
      this.callbacks.onBackendChange?.("mse", reason);
      if (this.lastIdrAu) {
        const snap = this.lastIdrAu;
        this.pushAu(snap.data, snap.width, snap.height, snap.ptsUs, true, snap.fps);
      } else {
        this.callbacks.onRequestIdr?.();
      }
    } else {
      this.backend = "none";
      this.callbacks.onBackendChange?.("none", reason);
      this.callbacks.onError?.(reason);
    }
  }

  private ensureMseOpened(codecStr: string): void {
    if (this.mediaSource && this.mseCodec === codecStr) {
      return;
    }
    this.teardownMse();

    const MSCtor = getMediaSourceCtor();
    if (!MSCtor) {
      this.callbacks.onError?.("浏览器不支持 MediaSource (MSE)");
      return;
    }

    const mime = `video/mp4; codecs="${codecStr}"`;
    if (typeof MSCtor.isTypeSupported === "function" && !MSCtor.isTypeSupported(mime)) {
      const fallbackMime = 'video/mp4; codecs="avc1.42e01f"';
      if (!MSCtor.isTypeSupported(fallbackMime)) {
        this.callbacks.onError?.(`浏览器 MSE 不支持 H.264 编码配置 (${mime})`);
        return;
      }
    }

    const ms = new MSCtor();
    this.mediaSource = ms;
    this.mseCodec = codecStr;
    this.mseInitSent = false;
    this.mseWaitingKey = true;
    this.mseSeq = 1;
    this.mseDecodeTime = 0n;
    this.mseLastPtsUs = null;
    this.msePendingIdrSeek = false;
    this.hasNotifiedFirstFrame = false;
    this.mseQueue = [];

    ms.addEventListener("sourceopen", () => {
      if (this.destroyed || this.mediaSource !== ms) return;
      try {
        const sb = ms.addSourceBuffer(
          typeof MSCtor.isTypeSupported === "function" && MSCtor.isTypeSupported(mime)
            ? mime
            : 'video/mp4; codecs="avc1.42e01f"'
        );
        sb.mode = "segments";
        sb.addEventListener("updateend", () => {
          this.onMseUpdateEnd();
        });
        sb.addEventListener("error", () => {
          // 发生缓冲区错误时重建并请求 IDR
          this.mseCodec = "";
          this.callbacks.onRequestIdr?.();
        });
        this.sourceBuffer = sb;
        if (this.sps && this.pps && !this.mseInitSent) {
          // Prepend init segment ahead of any IDR/media segments queued while waiting for sourceopen!
          this.enqueueMseInit(true);
        }
        this.pumpMseQueue();
      } catch (e) {
        this.callbacks.onError?.(
          `MSE SourceBuffer 初始化失败: ${e instanceof Error ? e.message : String(e)}`
        );
      }
    });

    const isManaged =
      typeof window !== "undefined" &&
      ms instanceof ((window as unknown as { ManagedMediaSource?: AnyMediaSourceCtor }).ManagedMediaSource ?? Function);
    this.video.muted = true;
    this.video.playsInline = true;
    this.video.autoplay = true;
    if (isManaged) {
      (this.video as unknown as { disableRemotePlayback?: boolean }).disableRemotePlayback = true;
      this.video.srcObject = ms as unknown as MediaProvider;
    } else {
      const url = URL.createObjectURL(ms);
      this.mediaSourceUrl = url;
      this.video.src = url;
    }
    this.video.play().catch(() => {
      /* 某些浏览器需用户首次交互后由组件触发 play() */
    });
    this.startMseSyncLoop();
  }

  private enqueueMseInit(prepend = false): void {
    if (!this.sps || !this.pps) return;
    const initSeg = buildFmp4InitSegment(
      this.sps,
      this.pps,
      this.width || 1920,
      this.height || 1080,
      MSE_TIMESCALE
    );
    if (prepend) {
      this.mseQueue.unshift(initSeg);
    } else {
      this.mseQueue.push(initSeg);
    }
    this.mseInitSent = true;
  }

  private feedMse(
    avccSample: Uint8Array,
    ptsUs: number,
    isIdr: boolean,
    configChanged: boolean,
    fps: number
  ): void {
    if (!this.sps || !this.pps) return;
    this.mseLastFps = Math.max(15, Math.min(240, fps || 60));

    if (!this.mediaSource || this.mseCodec !== this.codecStr) {
      this.ensureMseOpened(this.codecStr);
    } else if (configChanged && this.sourceBuffer) {
      this.enqueueMseInit(false);
      this.mseWaitingKey = true;
      this.mseLastPtsUs = null;
    }

    if (this.mseWaitingKey) {
      if (!isIdr) return;
      this.mseWaitingKey = false;
      if (this.sourceBuffer && !this.mseInitSent) {
        this.enqueueMseInit(true);
      }
    }

    // 防止后台标签页或慢解码器导致队列积压（控制在 4 帧以内）
    if (this.mseQueue.length > 4) {
      this.mseQueue = [];
      this.mseWaitingKey = true;
      this.mseLastPtsUs = null;
      this.callbacks.onRequestIdr?.();
      if (!isIdr) return;
      this.mseWaitingKey = false;
      if (this.sourceBuffer) {
        this.enqueueMseInit();
      }
    }

    // 交互式远控桌面（尤其 Windows WGC 静帧省电模式）经常在点击/打字时稀疏出帧：
    // 严格限制单帧 fMP4 时长上限，避免大帧时长把 <video> 缓冲尾端推远；
    // 绝不在非 IDR 帧上强制 seek `currentTime`（那会触发 Chrome 回溯上一个关键帧重解整个 GOP 导致明显卡顿）。
    const nominalTicks = Math.max(
      375,
      Math.round(MSE_TIMESCALE / Math.max(15, Math.min(240, fps)))
    );
    const maxInteractiveTicks = Math.round(nominalTicks * 1.35);
    let durTicks = nominalTicks;
    if (this.mseLastPtsUs !== null && ptsUs > this.mseLastPtsUs) {
      const dtUs = ptsUs - this.mseLastPtsUs;
      if (dtUs >= 4_000 && dtUs <= 50_000) {
        durTicks = Math.min(
          maxInteractiveTicks,
          Math.round((dtUs * MSE_TIMESCALE) / 1_000_000)
        );
      }
    }
    this.mseLastPtsUs = ptsUs;
    if (isIdr) {
      this.msePendingIdrSeek = true;
    }

    const seg = buildFmp4MediaSegment(
      this.mseSeq++,
      this.mseDecodeTime,
      durTicks,
      avccSample,
      isIdr
    );
    this.mseDecodeTime += BigInt(durTicks);

    this.mseQueue.push(seg);
    this.pumpMseQueue();
  }

  private pumpMseQueue(): void {
    const sb = this.sourceBuffer;
    const ms = this.mediaSource;
    if (!sb || !ms || ms.readyState !== "open" || sb.updating) return;

    // 周期清理历史缓冲，避免长会话触发 QuotaExceededError
    const now = performance.now();
    if (now - this.mseLastEvictMs > 4000 && sb.buffered.length > 0) {
      const start = sb.buffered.start(0);
      const cur = this.video.currentTime;
      if (cur - start > 6.0) {
        this.mseLastEvictMs = now;
        try {
          sb.remove(start, cur - 2.0);
          return;
        } catch {
          /* ignore */
        }
      }
    }

    if (this.mseQueue.length === 0) return;
    // 合并待喂入的所有 fMP4 分片一次 appendBuffer，显著降低移动浏览器 Blink↔GPU IPC 开销
    const batch =
      this.mseQueue.length === 1 ? this.mseQueue[0] : concatBytes(this.mseQueue);
    this.mseQueue = [];
    try {
      sb.appendBuffer(batch);
    } catch (err) {
      // QuotaExceededError 时立即尝试裁剪并重试
      if (sb.buffered.length > 0 && !sb.updating) {
        const start = sb.buffered.start(0);
        const end = sb.buffered.end(sb.buffered.length - 1);
        if (end - start > 1.0) {
          this.mseQueue.unshift(batch);
          try {
            sb.remove(start, Math.max(start + 0.5, end - 0.5));
            return;
          } catch {
            /* fallthrough */
          }
        }
      }
      if (err instanceof Error && err.name !== "InvalidStateError") {
        this.mseCodec = "";
        this.callbacks.onRequestIdr?.();
      }
    }
  }

  private onMseUpdateEnd(): void {
    if (this.destroyed) return;
    if (!this.hasNotifiedFirstFrame) {
      this.hasNotifiedFirstFrame = true;
      this.callbacks.onFrameDecoded?.();
    }
    const idrSeek = this.msePendingIdrSeek;
    const idleSeek = this.msePendingIdleSeek;
    this.msePendingIdrSeek = false;
    this.msePendingIdleSeek = false;
    this.syncMseLiveEdge(idrSeek, idleSeek);
    this.pumpMseQueue();
  }

  private syncMseLiveEdge(justAppendedIdr = false, afterIdleGap = false): void {
    if (this.backend !== "mse") return;
    const v = this.video;
    if (v.buffered.length === 0) return;
    const end = v.buffered.end(v.buffered.length - 1);
    const lag = end - v.currentTime;
    if (v.paused && !this.mseAutoplayBlocked) {
      v.play().catch(() => {
        this.mseAutoplayBlocked = true;
      });
    }
    // 关键：Chrome MSE 对非 IDR 帧设置 `currentTime` 会强制清空解码器并从上一个关键帧重解整个 GOP，
    // 造成数百毫秒顿挫！因此仅在刚追加 IDR（零代价单帧解码）或严重滞后（>0.8s）时 seek，
    // 日常滞后一律靠无刷新的平滑 `playbackRate` 追平，既紧贴实时边缘又杜绝 seek 掉帧。
    const seekMargin = Math.max(0.008, 0.5 / this.mseLastFps);
    if (lag < -0.05 || (justAppendedIdr && lag > 0.035)) {
      try {
        v.currentTime = Math.max(0, end - seekMargin);
        v.playbackRate = 1.0;
      } catch {
        /* ignore */
      }
    } else if (lag > 0.8) {
      this.requestIdrThrottled();
      try {
        v.currentTime = Math.max(0, end - seekMargin);
        v.playbackRate = 1.0;
      } catch {
        /* ignore */
      }
    } else if (lag > 0.25) {
      this.requestIdrThrottled();
      v.playbackRate = 2.5;
    } else if (lag > 0.14) {
      v.playbackRate = 1.8;
    } else if (lag > 0.08) {
      v.playbackRate = 1.35;
    } else if (lag > 0.04) {
      v.playbackRate = 1.15;
    } else if (lag > 0.02) {
      v.playbackRate = 1.05;
    } else if (v.playbackRate !== 1.0) {
      v.playbackRate = 1.0;
    }
    void afterIdleGap;
  }

  private startMseSyncLoop(): void {
    if (this.mseSyncTimer) window.clearInterval(this.mseSyncTimer);
    this.mseSyncTimer = window.setInterval(() => {
      if (this.destroyed || this.backend !== "mse" || document.hidden) return;
      this.syncMseLiveEdge(false, false);
    }, 35);
  }

  ensurePlaying(): void {
    this.mseAutoplayBlocked = false;
    if (this.backend === "mse" && this.video.paused) {
      this.video.play().catch(() => {});
    }
  }

  private teardownWebCodecs(): void {
    if (this.wcRafId) {
      cancelAnimationFrame(this.wcRafId);
      this.wcRafId = 0;
    }
    if (this.wcPendingFrame) {
      this.wcPendingFrame.close();
      this.wcPendingFrame = null;
    }
    if (this.wcDecoder) {
      try {
        if (this.wcDecoder.state !== "closed") {
          this.wcDecoder.close();
        }
      } catch {
        /* ignore */
      }
      this.wcDecoder = null;
    }
    this.wcConfiguredKey = "";
    this.wcWaitingKey = true;
    this.wcNotifiedFirstFrame = false;
  }

  private teardownMse(): void {
    if (this.mseSyncTimer) {
      window.clearInterval(this.mseSyncTimer);
      this.mseSyncTimer = 0;
    }
    this.mseQueue = [];
    this.sourceBuffer = null;
    this.mseInitSent = false;
    this.mseWaitingKey = true;
    this.mseCodec = "";
    this.mseLastPtsUs = null;
    this.msePendingIdrSeek = false;
    this.msePendingIdleSeek = false;
    this.hasNotifiedFirstFrame = false;
    if (this.mediaSource) {
      try {
        if (this.mediaSource.readyState === "open") {
          this.mediaSource.endOfStream();
        }
      } catch {
        /* ignore */
      }
      this.mediaSource = null;
    }
    if (this.mediaSourceUrl) {
      URL.revokeObjectURL(this.mediaSourceUrl);
      this.mediaSourceUrl = null;
    }
    this.video.srcObject = null;
    this.video.removeAttribute("src");
    this.video.load();
  }

  destroy(): void {
    this.destroyed = true;
    this.lastIdrAu = null;
    this.teardownWebCodecs();
    this.teardownMse();
  }
}
