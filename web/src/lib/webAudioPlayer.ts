/**
 * 低延迟 Web Audio 48kHz PCM / QOA 播放器。
 *
 * 使用标准 AudioContext + AudioBufferSourceNode 连续调度（不依赖需 HTTPS 的 AudioWorklet），
 * 因此在局域网明文 HTTP 与 HTTPS 下均可直接出声。
 */

import { decodeQoaFrame } from "./qoaDecoder";

export class WebAudioPlayer {
  private ctx: AudioContext | null = null;
  private gain: GainNode | null = null;
  private nextPlayTime = 0;
  private muted = false;
  private volume = 1.0;
  private destroyed = false;
  private userResumed = false;

  private ensureContext(sampleRate: number): AudioContext | null {
    if (this.destroyed || typeof window === "undefined") return null;
    if (!this.ctx) {
      const Ctor =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext })
          .webkitAudioContext;
      if (!Ctor) return null;
      try {
        this.ctx = new Ctor({ sampleRate, latencyHint: "interactive" });
      } catch {
        this.ctx = new Ctor();
      }
      this.gain = this.ctx.createGain();
      this.gain.gain.value = this.muted ? 0 : this.volume;
      this.gain.connect(this.ctx.destination);
      this.nextPlayTime = 0;
    }
    return this.ctx;
  }

  resume(): void {
    if (this.destroyed) return;
    this.userResumed = true;
    if (this.ctx && this.ctx.state === "suspended") {
      this.ctx.resume().catch(() => {});
    }
  }

  setMuted(muted: boolean): void {
    this.muted = muted;
    if (this.gain) {
      this.gain.gain.value = muted ? 0 : this.volume;
    }
  }

  isMuted(): boolean {
    return this.muted;
  }

  private preparePlayback(
    rate: number,
    channels: number,
    frames: number,
  ): { ctx: AudioContext; audioBuf: AudioBuffer; fadeSamples: number } | null {
    if (this.destroyed || this.muted || channels < 1 || channels > 8 || rate < 8000 || frames <= 0) {
      return null;
    }

    const ctx = this.ensureContext(rate);
    if (!ctx || !this.gain) return null;
    if (ctx.state === "suspended") {
      if (this.userResumed) {
        ctx.resume().catch(() => {});
      }
      if (ctx.state === "suspended") return null;
    }

    const now = ctx.currentTime;
    // 队列堆积 > 110ms 时直接丢弃旧包，保持低延迟音画同步
    if (this.nextPlayTime > now + 0.11) {
      return null;
    }
    let gapRecovered = false;
    if (this.nextPlayTime < now + 0.006) {
      this.nextPlayTime = now + 0.02;
      gapRecovered = true;
    }

    const audioBuf = ctx.createBuffer(channels, frames, rate);
    const fadeSamples = gapRecovered ? Math.min(frames, Math.max(16, Math.round(rate * 0.0025))) : 0;
    return { ctx, audioBuf, fadeSamples };
  }

  private scheduleBuffer(ctx: AudioContext, audioBuf: AudioBuffer): void {
    if (!this.gain) return;
    const src = ctx.createBufferSource();
    src.buffer = audioBuf;
    src.connect(this.gain);
    src.onended = () => {
      try {
        src.disconnect();
      } catch {
        /* ignore */
      }
    };
    src.start(this.nextPlayTime);
    this.nextPlayTime += audioBuf.duration;
  }

  pushPcmInt16(rate: number, channels: number, samples: Int16Array): void {
    const frames = channels > 0 ? Math.floor(samples.length / channels) : 0;
    const prep = this.preparePlayback(rate, channels, frames);
    if (!prep) return;

    const { ctx, audioBuf, fadeSamples } = prep;
    for (let ch = 0; ch < channels; ch++) {
      const dst = audioBuf.getChannelData(ch);
      for (let i = 0; i < frames; i++) {
        let sample = samples[i * channels + ch] / 32768.0;
        if (fadeSamples > 0 && i < fadeSamples) {
          sample *= i / fadeSamples;
        }
        dst[i] = sample;
      }
    }

    this.scheduleBuffer(ctx, audioBuf);
  }

  pushPcm(rate: number, channels: number, pcmBytes: Uint8Array): void {
    const frames = channels > 0 ? Math.floor(pcmBytes.byteLength / (channels * 2)) : 0;
    const prep = this.preparePlayback(rate, channels, frames);
    if (!prep) return;

    const { ctx, audioBuf, fadeSamples } = prep;
    const view = new DataView(pcmBytes.buffer, pcmBytes.byteOffset, pcmBytes.byteLength);
    for (let ch = 0; ch < channels; ch++) {
      const dst = audioBuf.getChannelData(ch);
      for (let i = 0; i < frames; i++) {
        let sample = view.getInt16((i * channels + ch) * 2, true) / 32768.0;
        if (fadeSamples > 0 && i < fadeSamples) {
          sample *= i / fadeSamples;
        }
        dst[i] = sample;
      }
    }

    this.scheduleBuffer(ctx, audioBuf);
  }

  pushQoa(frameBytes: Uint8Array): void {
    if (this.destroyed || this.muted || frameBytes.byteLength < 8) {
      return;
    }
    const decoded = decodeQoaFrame(frameBytes);
    if (!decoded) return;
    this.pushPcmInt16(decoded.rate, decoded.channels, decoded.pcm);
  }

  destroy(): void {
    this.destroyed = true;
    if (this.ctx) {
      this.ctx.close().catch(() => {});
      this.ctx = null;
      this.gain = null;
    }
  }
}
