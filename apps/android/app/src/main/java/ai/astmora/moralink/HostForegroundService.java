package ai.astmora.moralink;

import android.Manifest;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.content.res.Configuration;
import android.graphics.SurfaceTexture;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionConfig;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Looper;
import android.os.Process;
import android.util.Log;
import android.view.Surface;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;

public class HostForegroundService extends Service {
    public static final String ACTION_START = "ai.astmora.moralink.HOST_START";
    public static final String ACTION_STOP = "ai.astmora.moralink.HOST_STOP";
    public static final String EXTRA_RESULT_CODE = "result_code";
    public static final String EXTRA_RESULT_DATA = "result_data";
    public static final String EXTRA_FPS = "fps";
    public static final String EXTRA_BITRATE = "bitrate";
    public static final String EXTRA_CONTROL_ENABLED = "control_enabled";

    private static final String TAG = "MoraLink";
    private static final String CHANNEL_ID = "moralink_host";
    private static final int NOTIF_ID = 5556;
    private static final int AUDIO_SAMPLE_RATE = 48000;
    private static final int AUDIO_PACKET_BYTES = 192 * 2 * 2;

    public static final class Snapshot {
        public final boolean running;
        public final boolean standbyOnline;
        public final boolean connected;
        public final int encWidth;
        public final int encHeight;
        public final int fps;
        public final long sentFrames;
        public final long sentAudioPackets;
        public final int rttMs;
        public final boolean controlEnabled;
        public final long actionsDispatched;
        public final int port;
        public final String lastError;

        Snapshot(
                boolean running,
                boolean standbyOnline,
                boolean connected,
                int encWidth,
                int encHeight,
                int fps,
                long sentFrames,
                long sentAudioPackets,
                int rttMs,
                boolean controlEnabled,
                long actionsDispatched,
                int port,
                String lastError) {
            this.running = running;
            this.standbyOnline = standbyOnline;
            this.connected = connected;
            this.encWidth = encWidth;
            this.encHeight = encHeight;
            this.fps = fps;
            this.sentFrames = sentFrames;
            this.sentAudioPackets = sentAudioPackets;
            this.rttMs = rttMs;
            this.controlEnabled = controlEnabled;
            this.actionsDispatched = actionsDispatched;
            this.port = port;
            this.lastError = lastError;
        }
    }

    private static volatile HostForegroundService activeService;
    private static volatile String lastServiceError = "";

    public static boolean isSharing() {
        HostForegroundService svc = activeService;
        return svc != null && svc.running;
    }

    public static Snapshot snapshot() {
        boolean sharing = isSharing();
        HostRuntime.Snapshot rt = HostRuntime.snapshot(sharing);
        String err = (lastServiceError != null && !lastServiceError.isEmpty()) ? lastServiceError : rt.lastError;
        return new Snapshot(
                sharing,
                rt.standbyOnline,
                rt.connected,
                rt.encWidth,
                rt.encHeight,
                rt.fps,
                rt.sentFrames,
                rt.sentAudioPackets,
                rt.rttMs,
                rt.controlEnabled,
                rt.actionsDispatched,
                rt.port,
                err);
    }

    public static void setControlEnabled(boolean enabled) {
        HostForegroundService svc = activeService;
        if (svc != null) {
            svc.controlEnabled = enabled;
        }
        HostRuntime.setControlEnabled(enabled);
    }

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final Object frameSync = new Object();
    private volatile boolean running = false;
    private volatile boolean controlEnabled = true;
    private volatile long hostHandle = 0;
    private volatile int listenPort = 16890;
    private volatile int physW = 0;
    private volatile int physH = 0;
    private volatile int encW = 0;
    private volatile int encH = 0;
    private volatile int physDpi = 320;
    private int reqFps = 60;
    private int reqBitrate = 20_000_000;

    private volatile boolean frameAvailable = false;
    private volatile boolean pendingReconfig = false;
    private int pendingEncW = 0;
    private int pendingEncH = 0;
    private int pendingPhysW = 0;
    private int pendingPhysH = 0;
    private int pendingDpi = 320;

    private MediaProjection mediaProjection;
    private MediaProjection.Callback projectionCallback;
    private AudioRecord audioRecord;

    private HandlerThread stThread;
    private Handler stHandler;
    private Thread encodeThread;
    private Thread audioThread;

    static Intent createScreenCaptureIntent(MediaProjectionManager mpm) {
        if (Build.VERSION.SDK_INT >= 34) {
            return mpm.createScreenCaptureIntent(
                    MediaProjectionConfig.createConfigForDefaultDisplay());
        }
        return mpm.createScreenCaptureIntent();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null || ACTION_STOP.equals(intent.getAction())) {
            stopSharing();
            return START_NOT_STICKY;
        }
        if (ACTION_START.equals(intent.getAction())) {
            if (running) {
                stopSharing();
            }
            int resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED);
            Intent resultData = getResultDataExtra(intent);
            reqFps = Math.max(1, Math.min(240, intent.getIntExtra(EXTRA_FPS, 60)));
            reqBitrate = Math.max(500_000, Math.min(100_000_000, intent.getIntExtra(EXTRA_BITRATE, 20_000_000)));
            controlEnabled = intent.getBooleanExtra(EXTRA_CONTROL_ENABLED, true);
            if (resultCode != Activity.RESULT_OK || resultData == null) {
                lastServiceError = "未获得屏幕采集授权";
                stopSelf();
                return START_NOT_STICKY;
            }
            startSharing(resultCode, resultData, reqFps, reqBitrate);
        }
        return START_NOT_STICKY;
    }

    @SuppressWarnings("deprecation")
    private static Intent getResultDataExtra(Intent intent) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            return intent.getParcelableExtra(EXTRA_RESULT_DATA, Intent.class);
        }
        return intent.getParcelableExtra(EXTRA_RESULT_DATA);
    }

    private void startSharing(int resultCode, Intent resultData, int fps, int bitrate) {
        lastServiceError = "";
        createNotificationChannel();
        Notification notif = buildNotification();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION);
        } else {
            startForeground(NOTIF_ID, notif);
        }

        MediaProjectionManager mpm = (MediaProjectionManager) getSystemService(Context.MEDIA_PROJECTION_SERVICE);
        if (mpm == null) {
            lastServiceError = "系统不支持 MediaProjection";
            stopSharing();
            return;
        }
        mediaProjection = mpm.getMediaProjection(resultCode, resultData);
        if (mediaProjection == null) {
            lastServiceError = "获取 MediaProjection 失败";
            stopSharing();
            return;
        }

        projectionCallback = new MediaProjection.Callback() {
            @Override
            public void onStop() {
                mainHandler.post(() -> stopSharing());
            }
        };
        mediaProjection.registerCallback(projectionCallback, mainHandler);

        int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
        physW = phys[0];
        physH = phys[1];
        physDpi = phys[2];

        int[] dims = HostRuntime.computeAlignedDims(physW, physH);
        encW = dims[0];
        encH = dims[1];

        hostHandle = HostRuntime.beginLiveShare(this, encW, encH, physW, physH, controlEnabled);
        if (hostHandle == 0) {
            HostRuntime.Snapshot rt = HostRuntime.snapshot(false);
            lastServiceError = rt.lastError != null && !rt.lastError.isEmpty() ? rt.lastError : "启动 UDP :16890 失败";
            stopSharing();
            return;
        }
        listenPort = NativeBridge.hostLocalPort(hostHandle);

        stThread = new HandlerThread("moralink-st-cb");
        stThread.start();
        stHandler = new Handler(stThread.getLooper());

        frameAvailable = false;
        pendingReconfig = false;
        running = true;
        activeService = this;

        encodeThread = new Thread(this::encodeLoop, "moralink-hw-enc");
        encodeThread.start();

        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            audioThread = new Thread(this::audioCaptureLoop, "moralink-audio-cap");
            audioThread.start();
        }
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        if (!running || hostHandle == 0) {
            return;
        }
        int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
        int newPhysW = phys[0];
        int newPhysH = phys[1];
        int dpi = phys[2];
        int[] dims = HostRuntime.computeAlignedDims(newPhysW, newPhysH);
        int newEncW = dims[0];
        int newEncH = dims[1];
        if (newEncW == encW && newEncH == encH && newPhysW == physW && newPhysH == physH) {
            return;
        }

        synchronized (frameSync) {
            pendingEncW = newEncW;
            pendingEncH = newEncH;
            pendingPhysW = newPhysW;
            pendingPhysH = newPhysH;
            pendingDpi = dpi;
            pendingReconfig = true;
            frameSync.notifyAll();
        }
    }

    static MediaCodec createHardwareAvcEncoder(int w, int h, int fps, int bitrate) throws IOException {
        String hwName = findHardwareCodecName(MediaFormat.MIMETYPE_VIDEO_AVC, true);
        if (hwName == null) {
            throw new IOException("未检测到硬件 H.264 编码器");
        }
        int[] profileLevel = findBestAvcProfileLevel(hwName);
        if (profileLevel != null) {
            MediaCodec highCodec = MediaCodec.createByCodecName(hwName);
            try {
                MediaFormat highFmt = buildEncoderFormat(
                        w, h, fps, bitrate, profileLevel[0], profileLevel[1], true);
                highCodec.configure(highFmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
                return highCodec;
            } catch (Throwable ignored) {
                highCodec.release();
            }
        }
        MediaCodec codec = MediaCodec.createByCodecName(hwName);
        MediaFormat baseFmt = buildEncoderFormat(w, h, fps, bitrate, -1, -1, true);
        try {
            codec.configure(baseFmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
            return codec;
        } catch (Throwable firstErr) {
            codec.release();
            MediaCodec retryCodec = MediaCodec.createByCodecName(hwName);
            MediaFormat fallbackFmt = buildEncoderFormat(w, h, fps, bitrate, -1, -1, false);
            retryCodec.configure(fallbackFmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
            return retryCodec;
        }
    }

    private static int[] findBestAvcProfileLevel(String codecName) {
        try {
            MediaCodecList list = new MediaCodecList(MediaCodecList.REGULAR_CODECS);
            for (MediaCodecInfo info : list.getCodecInfos()) {
                if (!info.isEncoder() || !codecName.equals(info.getName())) {
                    continue;
                }
                MediaCodecInfo.CodecCapabilities caps =
                        info.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC);
                if (caps == null || caps.profileLevels == null) {
                    return null;
                }
                int bestHighLevel = -1;
                int bestMainLevel = -1;
                for (MediaCodecInfo.CodecProfileLevel pl : caps.profileLevels) {
                    if (pl.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileHigh
                            && pl.level > bestHighLevel) {
                        bestHighLevel = pl.level;
                    } else if (pl.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileMain
                            && pl.level > bestMainLevel) {
                        bestMainLevel = pl.level;
                    }
                }
                if (bestHighLevel > 0) {
                    int lvl = Math.min(bestHighLevel, MediaCodecInfo.CodecProfileLevel.AVCLevel51);
                    return new int[] { MediaCodecInfo.CodecProfileLevel.AVCProfileHigh, lvl };
                }
                if (bestMainLevel > 0) {
                    int lvl = Math.min(bestMainLevel, MediaCodecInfo.CodecProfileLevel.AVCLevel51);
                    return new int[] { MediaCodecInfo.CodecProfileLevel.AVCProfileMain, lvl };
                }
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    static MediaCodec createEncoderWithFallback(
            int physW, int physH, int fps, int bitrate, int[] outDims) throws IOException {
        int[] edges = new int[] { 2400, 1920, 1600 };
        IOException lastErr = null;
        for (int edge : edges) {
            int[] dims = HostRuntime.computeAlignedDims(physW, physH, edge);
            try {
                MediaCodec codec = createHardwareAvcEncoder(dims[0], dims[1], fps, bitrate);
                outDims[0] = dims[0];
                outDims[1] = dims[1];
                return codec;
            } catch (IOException e) {
                lastErr = e;
            } catch (Throwable t) {
                lastErr = new IOException(t);
            }
        }
        throw lastErr != null ? lastErr : new IOException("未检测到可用的硬件 H.264 编码器");
    }

    private static MediaFormat buildEncoderFormat(
            int w, int h, int fps, int bitrate, int profile, int level, boolean withOptionalTuning) {
        MediaFormat fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h);
        fmt.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        fmt.setInteger(MediaFormat.KEY_BIT_RATE, bitrate);
        fmt.setInteger(MediaFormat.KEY_FRAME_RATE, fps);
        // 5 秒 GOP 避免每秒强插大体积 IDR 在 Wi-Fi/隧道上造成周期性组装尖峰（丢包/首帧走按需 Refresh IDR）
        fmt.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 5);
        fmt.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709);
        fmt.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED);
        fmt.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO);
        if (profile > 0 && level > 0) {
            fmt.setInteger(MediaFormat.KEY_PROFILE, profile);
            fmt.setInteger(MediaFormat.KEY_LEVEL, level);
        }
        if (withOptionalTuning) {
            fmt.setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0);
            fmt.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 250_000L);
            fmt.setInteger(MediaFormat.KEY_PRIORITY, 0);
            fmt.setInteger(MediaFormat.KEY_OPERATING_RATE, fps);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
            }
        }
        return fmt;
    }

    public static String findHardwareCodecName(String mime, boolean encoder) {
        MediaCodecList list = new MediaCodecList(MediaCodecList.REGULAR_CODECS);
        for (MediaCodecInfo info : list.getCodecInfos()) {
            if (info.isEncoder() != encoder) {
                continue;
            }
            if (info.isSoftwareOnly()) {
                continue;
            }
            for (String type : info.getSupportedTypes()) {
                if (type.equalsIgnoreCase(mime)) {
                    return info.getName();
                }
            }
        }
        return null;
    }

    private Thread startEncoderDrainThread(
            MediaCodec codec,
            long hostH,
            AtomicBoolean drainActive,
            AtomicReference<Throwable> drainErr) {
        Thread t = new Thread(() -> {
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY);
            } catch (Throwable ignored) {
            }
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            try {
                while (running && drainActive.get()) {
                    int idx = codec.dequeueOutputBuffer(info, 10_000);
                    if (idx < 0) {
                        continue;
                    }
                    try {
                        if (info.size > 0 && running && drainActive.get()) {
                            ByteBuffer buf = codec.getOutputBuffer(idx);
                            if (buf != null) {
                                boolean isCodecConfig = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0;
                                boolean isIdr = (info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0;
                                NativeBridge.hostSubmitVideo(
                                        hostH, buf, info.offset, info.size, info.presentationTimeUs, isIdr, isCodecConfig);
                            }
                        }
                    } finally {
                        try {
                            codec.releaseOutputBuffer(idx, false);
                        } catch (Throwable ignored) {
                        }
                    }
                }
            } catch (Throwable err) {
                if (running && drainActive.get()) {
                    drainErr.compareAndSet(null, err);
                    synchronized (frameSync) {
                        frameSync.notifyAll();
                    }
                }
            }
        }, "moralink-enc-out");
        t.start();
        return t;
    }

    private void encodeLoop() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_DISPLAY);
        } catch (Throwable ignored) {
        }
        MediaCodec enc = null;
        Surface encSurf = null;
        EglSurfaceRenderer renderer = null;
        VirtualDisplay vd = null;
        Thread drainThread = null;
        AtomicBoolean drainActive = new AtomicBoolean(false);
        AtomicReference<Throwable> drainErr = new AtomicReference<>(null);

        final SurfaceTexture.OnFrameAvailableListener frameListener = st -> {
            synchronized (frameSync) {
                frameAvailable = true;
                frameSync.notifyAll();
            }
        };

        try {
            long initHost = hostHandle;
            int[] dimsOut = new int[2];
            enc = createEncoderWithFallback(physW, physH, reqFps, reqBitrate, dimsOut);
            int curEncW = dimsOut[0];
            int curEncH = dimsOut[1];
            int curDpi = physDpi;
            if (curEncW != encW || curEncH != encH) {
                encW = curEncW;
                encH = curEncH;
                HostRuntime.updateLiveGeometry(initHost, curEncW, curEncH, physW, physH);
            }
            encSurf = enc.createInputSurface();
            enc.start();

            drainActive.set(true);
            drainThread = startEncoderDrainThread(enc, initHost, drainActive, drainErr);

            renderer = EglSurfaceRenderer.createForExternalCapture(
                    encSurf, curEncW, curEncH, stHandler, frameListener);

            MediaProjection mp = mediaProjection;
            if (mp == null) {
                throw new IllegalStateException("MediaProjection 已失效");
            }
            vd = mp.createVirtualDisplay(
                    "MoraLinkHost",
                    curEncW,
                    curEncH,
                    curDpi,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    renderer.getCaptureSurface(),
                    null,
                    stHandler);

            boolean hasLatchedFrame = false;
            boolean dirtyFrame = false;
            boolean pendingIdr = true;
            boolean pokedInitialResize = false;
            long startNs = System.nanoTime();
            long lastSwapNs = 0;
            long[] hostStats = new long[10];
            int activeTargetFps = Math.max(15, Math.min(240, reqFps));

            while (running) {
                Throwable asyncErr = drainErr.get();
                if (asyncErr != null) {
                    throw asyncErr;
                }
                long h = hostHandle;
                if (h == 0) {
                    break;
                }

                if (pendingReconfig) {
                    int newPhysW;
                    int newPhysH;
                    int newDpi;
                    synchronized (frameSync) {
                        pendingReconfig = false;
                        newPhysW = pendingPhysW;
                        newPhysH = pendingPhysH;
                        newDpi = pendingDpi;
                        frameAvailable = false;
                    }
                    vd.setSurface(null);
                    renderer.release();
                    renderer = null;
                    drainActive.set(false);
                    joinQuietly(drainThread);
                    drainThread = null;
                    try { enc.stop(); } catch (Throwable ignored) {}
                    try { enc.release(); } catch (Throwable ignored) {}
                    enc = null;
                    try { encSurf.release(); } catch (Throwable ignored) {}
                    encSurf = null;

                    int[] nextDims = new int[2];
                    enc = createEncoderWithFallback(newPhysW, newPhysH, reqFps, reqBitrate, nextDims);
                    int newEncW = nextDims[0];
                    int newEncH = nextDims[1];
                    encSurf = enc.createInputSurface();
                    enc.start();

                    drainErr.set(null);
                    drainActive.set(true);
                    drainThread = startEncoderDrainThread(enc, h, drainActive, drainErr);

                    renderer = EglSurfaceRenderer.createForExternalCapture(
                            encSurf, newEncW, newEncH, stHandler, frameListener);
                    vd.resize(newEncW, newEncH, newDpi);
                    vd.setSurface(renderer.getCaptureSurface());

                    curEncW = newEncW;
                    curEncH = newEncH;
                    curDpi = newDpi;
                    physW = newPhysW;
                    physH = newPhysH;
                    encW = newEncW;
                    encH = newEncH;
                    hasLatchedFrame = false;
                    dirtyFrame = false;
                    pendingIdr = true;
                    pokedInitialResize = false;
                    startNs = System.nanoTime();
                    lastSwapNs = 0;
                    HostRuntime.updateLiveGeometry(h, curEncW, curEncH, newPhysW, newPhysH);
                }

                int pendingFps = NativeBridge.hostTakeFpsUpdate(h);
                if (pendingFps >= 15 && pendingFps <= 240) {
                    activeTargetFps = pendingFps;
                } else if (NativeBridge.hostStats(h, hostStats) && hostStats[3] > 0) {
                    activeTargetFps = (int) Math.max(15, Math.min(240, hostStats[3]));
                }
                long framePeriodNs = 1_000_000_000L / Math.max(1, activeTargetFps);
                long marginNs = Math.min(1_500_000L, framePeriodNs / 6L);
                long minFrameIntervalNs = Math.max(2_000_000L, framePeriodNs - marginNs);

                synchronized (frameSync) {
                    if (!frameAvailable && !pendingReconfig && running && drainErr.get() == null) {
                        long waitMs;
                        if (hasLatchedFrame && pendingIdr) {
                            waitMs = 2L;
                        } else if (hasLatchedFrame && dirtyFrame && lastSwapNs != 0) {
                            long remNs = minFrameIntervalNs - (System.nanoTime() - lastSwapNs);
                            waitMs = remNs > 0 ? Math.max(1L, (remNs + 999_999L) / 1_000_000L) : 1L;
                        } else {
                            waitMs = hasLatchedFrame ? 10L : 15L;
                        }
                        try {
                            frameSync.wait(waitMs);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                            break;
                        }
                    }
                }
                if (!running) {
                    break;
                }
                if (drainErr.get() != null) {
                    throw drainErr.get();
                }

                boolean gotNew = false;
                synchronized (frameSync) {
                    if (frameAvailable) {
                        frameAvailable = false;
                        gotNew = true;
                    }
                }
                if (gotNew) {
                    renderer.latchTexImage();
                    hasLatchedFrame = true;
                    dirtyFrame = true;
                } else if (!hasLatchedFrame
                        && !pokedInitialResize
                        && (System.nanoTime() - startNs) >= 80_000_000L) {
                    pokedInitialResize = true;
                    vd.resize(curEncW, curEncH, curDpi ^ 1);
                }

                if (NativeBridge.hostTakeIdrRequest(h)) {
                    pendingIdr = true;
                }
                int nextBitrate = NativeBridge.hostTakeBitrateUpdate(h);
                if (nextBitrate >= 500_000) {
                    try {
                        Bundle brParams = new Bundle();
                        brParams.putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, nextBitrate);
                        enc.setParameters(brParams);
                    } catch (Throwable ignored) {
                    }
                }
                int nextFps = NativeBridge.hostTakeFpsUpdate(h);
                if (nextFps >= 15 && nextFps <= 240) {
                    activeTargetFps = nextFps;
                    long nextPeriodNs = 1_000_000_000L / Math.max(1, activeTargetFps);
                    long nextMarginNs = Math.min(1_500_000L, nextPeriodNs / 6L);
                    minFrameIntervalNs = Math.max(2_000_000L, nextPeriodNs - nextMarginNs);
                }

                long nowNs = System.nanoTime();
                boolean keepaliveDue = hasLatchedFrame
                        && (lastSwapNs == 0 || (nowNs - lastSwapNs) >= 250_000_000L);
                boolean idrReady = pendingIdr && hasLatchedFrame;
                boolean pacedNewReady = dirtyFrame && hasLatchedFrame
                        && (lastSwapNs == 0 || (nowNs - lastSwapNs) >= minFrameIntervalNs);
                if (idrReady || pacedNewReady || keepaliveDue) {
                    if (idrReady) {
                        Bundle params = new Bundle();
                        params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                        enc.setParameters(params);
                        pendingIdr = false;
                    }
                    renderer.drawExternalAndSwap(nowNs);
                    lastSwapNs = nowNs;
                    dirtyFrame = false;
                }
            }
        } catch (Throwable t) {
            Log.e(TAG, "实时硬编采集循环异常", t);
            if (running) {
                lastServiceError = "屏幕采集/硬编异常: " + t.getMessage();
                mainHandler.post(this::stopSharing);
            }
        } finally {
            drainActive.set(false);
            joinQuietly(drainThread);
            if (vd != null) {
                try { vd.setSurface(null); } catch (Throwable ignored) {}
                try { vd.release(); } catch (Throwable ignored) {}
            }
            if (renderer != null) {
                try { renderer.release(); } catch (Throwable ignored) {}
            }
            if (enc != null) {
                try { enc.stop(); } catch (Throwable ignored) {}
                try { enc.release(); } catch (Throwable ignored) {}
            }
            if (encSurf != null) {
                try { encSurf.release(); } catch (Throwable ignored) {}
            }
        }
    }

    private void audioCaptureLoop() {
        MediaProjection mp = mediaProjection;
        if (mp == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            return;
        }
        try {
            AudioPlaybackCaptureConfiguration capCfg = new AudioPlaybackCaptureConfiguration.Builder(mp)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                    .addMatchingUsage(AudioAttributes.USAGE_GAME)
                    .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                    .build();
            AudioFormat fmt = new AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(AUDIO_SAMPLE_RATE)
                    .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                    .build();
            int minBuf = AudioRecord.getMinBufferSize(
                    AUDIO_SAMPLE_RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT);
            int bufSize = Math.max(minBuf, AUDIO_PACKET_BYTES * 8);
            audioRecord = new AudioRecord.Builder()
                    .setAudioFormat(fmt)
                    .setBufferSizeInBytes(bufSize)
                    .setAudioPlaybackCaptureConfig(capCfg)
                    .build();
            if (audioRecord.getState() != AudioRecord.STATE_INITIALIZED) {
                audioRecord.release();
                audioRecord = null;
                return;
            }
            audioRecord.startRecording();
        } catch (Throwable ignored) {
            if (audioRecord != null) {
                try { audioRecord.release(); } catch (Throwable ignored2) {}
                audioRecord = null;
            }
            return;
        }

        byte[] pcm = new byte[AUDIO_PACKET_BYTES];
        while (running) {
            AudioRecord ar = audioRecord;
            long h = hostHandle;
            if (ar == null || h == 0) {
                break;
            }
            int filled = 0;
            while (filled < AUDIO_PACKET_BYTES && running) {
                int r = ar.read(pcm, filled, AUDIO_PACKET_BYTES - filled, AudioRecord.READ_BLOCKING);
                if (r <= 0) {
                    break;
                }
                filled += r;
            }
            if (filled == AUDIO_PACKET_BYTES && running) {
                NativeBridge.hostSubmitAudio(h, pcm, AUDIO_PACKET_BYTES, AUDIO_SAMPLE_RATE, 2);
            }
        }
    }

    private synchronized void stopSharing() {
        running = false;
        if (activeService == this) {
            activeService = null;
        }
        synchronized (frameSync) {
            frameSync.notifyAll();
        }

        if (audioRecord != null) {
            try { audioRecord.stop(); } catch (Throwable ignored) {}
        }

        joinQuietly(encodeThread);
        joinQuietly(audioThread);
        encodeThread = null;
        audioThread = null;

        if (stThread != null) {
            stThread.quitSafely();
            stThread = null;
            stHandler = null;
        }
        if (audioRecord != null) {
            try { audioRecord.release(); } catch (Throwable ignored) {}
            audioRecord = null;
        }
        if (mediaProjection != null) {
            if (projectionCallback != null) {
                try { mediaProjection.unregisterCallback(projectionCallback); } catch (Throwable ignored) {}
                projectionCallback = null;
            }
            try { mediaProjection.stop(); } catch (Throwable ignored) {}
            mediaProjection = null;
        }
        hostHandle = 0;
        HostRuntime.endLiveShare(this);

        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
    }

    private static void joinQuietly(Thread t) {
        if (t != null && t != Thread.currentThread()) {
            try {
                t.join(1000);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void createNotificationChannel() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID, "MoraLink 屏幕共享", NotificationManager.IMPORTANCE_LOW);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
    }

    private Notification buildNotification() {
        Intent openIntent = new Intent(this, MainActivity.class);
        openIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent contentPi = PendingIntent.getActivity(
                this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent stopIntent = new Intent(this, HostForegroundService.class);
        stopIntent.setAction(ACTION_STOP);
        PendingIntent stopPi = PendingIntent.getService(
                this, 1, stopIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        return new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("MoraLink 屏幕共享中")
                .setContentText("UDP :" + listenPort + (controlEnabled ? " · 允许远端触控" : " · 仅观看"))
                .setSmallIcon(R.drawable.ic_stat_moralink)
                .setContentIntent(contentPi)
                .addAction(new Notification.Action.Builder(null, "停止共享", stopPi).build())
                .setOngoing(true)
                .build();
    }

    @Override
    public void onDestroy() {
        stopSharing();
        super.onDestroy();
    }
}
