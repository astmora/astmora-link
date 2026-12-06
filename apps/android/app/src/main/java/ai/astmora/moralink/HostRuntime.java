package ai.astmora.moralink;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Rect;
import android.hardware.display.DisplayManager;
import android.media.MediaCodec;
import android.media.MediaScannerConnection;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.provider.MediaStore;
import android.provider.Settings;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.Display;
import android.view.Surface;
import android.view.WindowManager;
import java.io.File;
import java.io.FileInputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;

public final class HostRuntime {
    private static final String TAG = "MoraLink";
    static final String PREFS = "moralink_mobile";
    static final String KEY_STANDBY_DISCOVERABLE = "standby_discoverable";
    static final String KEY_CONTROL = "host_control_v2";
    static final String KEY_FPS = "fps";

    private static final String PROMPT_CHANNEL_ID = "moralink_prompt";
    private static final int PROMPT_NOTIF_ID = 5558;
    private static final int STANDBY_FPS = 15;
    private static final int STANDBY_BITRATE = 2_000_000;
    private static final long STANDBY_FRAME_INTERVAL_MS = 250L;

    public static final class Snapshot {
        public final boolean standbyOnline;
        public final boolean sharing;
        public final boolean connected;
        public final int encWidth;
        public final int encHeight;
        public final int fps;
        public final long sentFrames;
        public final long sentAudioPackets;
        public final int rttMs;
        public final boolean controlEnabled;
        public final long actionsDispatched;
        public final long sessionEpoch;
        public final int port;
        public final String lastError;

        Snapshot(
                boolean standbyOnline,
                boolean sharing,
                boolean connected,
                int encWidth,
                int encHeight,
                int fps,
                long sentFrames,
                long sentAudioPackets,
                int rttMs,
                boolean controlEnabled,
                long actionsDispatched,
                long sessionEpoch,
                int port,
                String lastError) {
            this.standbyOnline = standbyOnline;
            this.sharing = sharing;
            this.connected = connected;
            this.encWidth = encWidth;
            this.encHeight = encHeight;
            this.fps = fps;
            this.sentFrames = sentFrames;
            this.sentAudioPackets = sentAudioPackets;
            this.rttMs = rttMs;
            this.controlEnabled = controlEnabled;
            this.actionsDispatched = actionsDispatched;
            this.sessionEpoch = sessionEpoch;
            this.port = port;
            this.lastError = lastError;
        }
    }

    private static final Object RUNTIME_LOCK = new Object();
    private static final Object STANDBY_STATE_LOCK = new Object();
    private static final Handler mainHandler = new Handler(Looper.getMainLooper());

    private static Context appContext;
    private static volatile long hostHandle = 0;
    private static volatile int runtimeGen = 0;
    private static volatile boolean sharingActive = false;
    private static volatile boolean controlEnabled = true;
    private static volatile int listenPort = 16890;
    private static volatile int physW = 0;
    private static volatile int physH = 0;
    private static volatile int encW = 0;
    private static volatile int encH = 0;
    private static volatile int reqFps = 60;
    private static volatile long lastPromptedEpoch = 0;
    private static volatile long disconnectingEpoch = 0;
    private static volatile boolean shellEngineDetected = false;
    private static volatile String lastError = "";

    private static MdnsHelper mdnsHelper;
    private static ClipboardManager clipboardManager;
    private static ClipboardManager.OnPrimaryClipChangedListener clipListener;
    private static volatile String lastClipboardText = "";

    private static Thread actionThread;
    private static Thread monitorThread;

    // 仅由 monitorThread 独占创建、绘制与释放，严禁跨线程操作 EGL/MediaCodec
    private static MediaCodec standbyEncoder;
    private static Surface standbySurface;
    private static EglSurfaceRenderer standbyRenderer;
    private static int standbyEncW = 0;
    private static int standbyEncH = 0;
    private static long standbyLastDrawMs = 0;
    private static long standbyPtsUs = 0;
    private static long standbyFrameIndex = 0;
    private static volatile boolean standbyCodecActive = false;

    private HostRuntime() {}

    public static boolean isStandbyDiscoverable(Context context) {
        SharedPreferences prefs = context.getApplicationContext().getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        return prefs.getBoolean(KEY_STANDBY_DISCOVERABLE, true);
    }

    public static void setStandbyDiscoverable(Context context, boolean enabled) {
        Context appCtx = context.getApplicationContext();
        appCtx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .edit()
                .putBoolean(KEY_STANDBY_DISCOVERABLE, enabled)
                .apply();
        if (enabled) {
            ensureStandby(appCtx);
            StandbyHostService.tryStart(appCtx);
        } else if (!sharingActive) {
            StandbyHostService.stop(appCtx);
            destroyHost();
        }
    }

    public static boolean isSharingActive() {
        return sharingActive;
    }

    public static void setControlEnabled(boolean enabled) {
        controlEnabled = enabled;
        long h = hostHandle;
        if (h != 0) {
            NativeBridge.hostSetControlEnabled(h, enabled);
        }
    }

    public static boolean isShellEngineDetected() {
        return shellEngineDetected || ShellBootstrapper.isShellRunningCached();
    }

    public static void markShellEngineDetected(boolean detected) {
        shellEngineDetected = detected;
    }

    public static void applyIdentityHint(Context context) {
        if (context == null) {
            return;
        }
        String seed = "";
        try {
            String aid = Settings.Secure.getString(
                    context.getContentResolver(), Settings.Secure.ANDROID_ID);
            if (aid != null && !aid.trim().isEmpty()) {
                seed = aid.trim();
            }
        } catch (Throwable ignored) {
        }
        String model = ShellWorkarounds.friendlyDeviceName();
        NativeBridge.setIdentityHint(seed, model);
    }

    public static long ensureStandby(Context context) {
        return ensureStandbyInternal(context, false);
    }

    private static long ensureStandbyInternal(Context context, boolean forceStart) {
        Context appCtx = context.getApplicationContext();
        applyIdentityHint(appCtx);
        if (!forceStart && !isStandbyDiscoverable(appCtx) && !sharingActive) {
            return 0;
        }
        synchronized (RUNTIME_LOCK) {
            appContext = appCtx;
            SharedPreferences prefs = appCtx.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
            controlEnabled = prefs.getBoolean(KEY_CONTROL, true);
            reqFps = Math.max(1, Math.min(240, prefs.getInt(KEY_FPS, 60)));

            if (hostHandle != 0) {
                shellEngineDetected = false;
                NativeBridge.hostSetControlEnabled(hostHandle, controlEnabled);
                if (mdnsHelper == null) {
                    mdnsHelper = new MdnsHelper(appCtx);
                    mdnsHelper.registerHost(listenPort);
                }
                return hostHandle;
            }

            if (!forceStart && ShellBootstrapper.isShellRunning()) {
                shellEngineDetected = true;
                lastError = "";
                return 0;
            }

            int[] phys = queryPhysicalSizeAndDpi(appCtx);
            physW = phys[0];
            physH = phys[1];
            int[] dims = computeAlignedDims(physW, physH);
            encW = dims[0];
            encH = dims[1];

            lastError = "";
            shellEngineDetected = false;
            String[] errOut = new String[1];
            long h = NativeBridge.hostStart("0.0.0.0:16890", encW, encH, physW, physH, reqFps, 20_000_000, 8, errOut);
            if (h == 0) {
                String probeJson = NativeBridge.probeLan("127.0.0.1", "127.0.0.1", 16890, 150);
                if (probeJson != null && probeJson.contains("127.0.0.1:16890")) {
                    shellEngineDetected = true;
                    lastError = "";
                    return 0;
                }
                lastError = errOut[0] != null && !errOut[0].isEmpty() ? errOut[0] : "绑定 UDP :16890 失败";
                return 0;
            }

            hostHandle = h;
            runtimeGen++;
            final int myGen = runtimeGen;
            listenPort = NativeBridge.hostLocalPort(h);
            NativeBridge.hostSetControlEnabled(h, controlEnabled);
            File dropDir = new File(appCtx.getCacheDir(), "moralink_drop");
            //noinspection ResultOfMethodCallIgnored
            dropDir.mkdirs();
            NativeBridge.hostEnableFileDrop(h, dropDir.getAbsolutePath());

            mdnsHelper = new MdnsHelper(appCtx);
            mdnsHelper.registerHost(listenPort);

            registerClipboardWatcher(appCtx, h);

            actionThread = new Thread(() -> actionLoop(h, myGen), "moralink-host-act");
            actionThread.start();

            monitorThread = new Thread(() -> monitorLoop(h, myGen), "moralink-host-mon");
            monitorThread.start();

            return h;
        }
    }

    public static long beginLiveShare(
            Context context, int liveEncW, int liveEncH, int livePhysW, int livePhysH, boolean liveControl) {
        Context appCtx = context.getApplicationContext();
        sharingActive = true;
        wakeMonitorAndWaitStandbyReleased();
        cancelPromptNotification(appCtx);

        long h = ensureStandbyInternal(appCtx, true);
        if (h == 0) {
            sharingActive = false;
            return 0;
        }

        wakeMonitorAndWaitStandbyReleased();
        synchronized (RUNTIME_LOCK) {
            physW = livePhysW;
            physH = livePhysH;
            encW = liveEncW;
            encH = liveEncH;
            controlEnabled = liveControl;
        }
        NativeBridge.hostSetControlEnabled(h, liveControl);
        NativeBridge.hostResetEncoder(h);
        NativeBridge.hostUpdateGeometry(h, liveEncW, liveEncH, livePhysW, livePhysH);
        return h;
    }

    public static void updateLiveGeometry(long handle, int liveEncW, int liveEncH, int livePhysW, int livePhysH) {
        if (handle == 0) {
            return;
        }
        synchronized (RUNTIME_LOCK) {
            physW = livePhysW;
            physH = livePhysH;
            encW = liveEncW;
            encH = liveEncH;
        }
        NativeBridge.hostUpdateGeometry(handle, liveEncW, liveEncH, livePhysW, livePhysH);
    }

    public static void endLiveShare(Context context) {
        Context appCtx = context.getApplicationContext();
        cancelPromptNotification(appCtx);

        long h = hostHandle;
        if (h != 0) {
            long[] stats = new long[10];
            if (NativeBridge.hostStats(h, stats)) {
                lastPromptedEpoch = Math.max(lastPromptedEpoch, stats[9]);
                disconnectingEpoch = Math.max(disconnectingEpoch, stats[9]);
            }
            NativeBridge.hostResetEncoder(h);
            NativeBridge.hostDisconnectPeer(h);
        }
        sharingActive = false;
        synchronized (STANDBY_STATE_LOCK) {
            STANDBY_STATE_LOCK.notifyAll();
        }

        if (!isStandbyDiscoverable(appCtx)) {
            StandbyHostService.stop(appCtx);
            destroyHost();
        } else {
            StandbyHostService.tryStart(appCtx);
        }
    }

    public static void onSharePromptDeclined(Context context) {
        Context appCtx = context.getApplicationContext();
        cancelPromptNotification(appCtx);
        if (sharingActive) {
            return;
        }
        long h = hostHandle;
        if (h != 0) {
            long[] stats = new long[10];
            if (NativeBridge.hostStats(h, stats)) {
                lastPromptedEpoch = Math.max(lastPromptedEpoch, stats[9]);
                disconnectingEpoch = Math.max(disconnectingEpoch, stats[9]);
            }
            NativeBridge.hostResetEncoder(h);
            NativeBridge.hostDisconnectPeer(h);
        }
        synchronized (STANDBY_STATE_LOCK) {
            STANDBY_STATE_LOCK.notifyAll();
        }
    }

    public static void destroyHost() {
        Thread act;
        Thread mon;
        long h;
        synchronized (RUNTIME_LOCK) {
            sharingActive = false;
            h = hostHandle;
            hostHandle = 0;
            runtimeGen++;
            act = actionThread;
            mon = monitorThread;
            actionThread = null;
            monitorThread = null;

            if (mdnsHelper != null) {
                mdnsHelper.unregisterHost();
                mdnsHelper = null;
            }
            if (clipboardManager != null && clipListener != null) {
                ClipboardManager cm = clipboardManager;
                ClipboardManager.OnPrimaryClipChangedListener listener = clipListener;
                clipListener = null;
                mainHandler.post(() -> {
                    try { cm.removePrimaryClipChangedListener(listener); } catch (Throwable ignored) {}
                });
            }
        }
        synchronized (STANDBY_STATE_LOCK) {
            STANDBY_STATE_LOCK.notifyAll();
        }
        if (h != 0) {
            NativeBridge.hostDestroy(h);
        }
        joinQuietly(act);
        joinQuietly(mon);
        if (appContext != null) {
            cancelPromptNotification(appContext);
        }
    }

    public static Snapshot snapshot(boolean liveSharing) {
        long h = hostHandle;
        if (h == 0) {
            return new Snapshot(false, liveSharing, false, encW, encH, reqFps, 0, 0, -1,
                    controlEnabled, 0, 0, listenPort, lastError);
        }
        long[] stats = new long[10];
        if (!NativeBridge.hostStats(h, stats)) {
            return new Snapshot(true, liveSharing, false, encW, encH, reqFps, 0, 0, -1,
                    controlEnabled, 0, 0, listenPort, lastError);
        }
        return new Snapshot(
                true,
                liveSharing,
                stats[0] != 0,
                (int) stats[1],
                (int) stats[2],
                (int) stats[3],
                stats[4],
                stats[5],
                (int) stats[6],
                stats[7] != 0,
                stats[8],
                stats[9],
                listenPort,
                lastError);
    }

    static int[] queryPhysicalSizeAndDpi(Context ctx) {
        DisplayManager dispMgr = (DisplayManager) ctx.getSystemService(Context.DISPLAY_SERVICE);
        Display display = dispMgr != null ? dispMgr.getDisplay(Display.DEFAULT_DISPLAY) : null;
        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
        int dpi = dm.densityDpi > 0 ? dm.densityDpi : 320;
        if (display != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                Context dctx = ctx.createDisplayContext(display);
                WindowManager wm = dctx.getSystemService(WindowManager.class);
                if (wm != null) {
                    Rect bounds = wm.getMaximumWindowMetrics().getBounds();
                    if (bounds.width() > 0 && bounds.height() > 0) {
                        return new int[] { bounds.width(), bounds.height(), dpi };
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        if (display != null) {
            try {
                DisplayMetrics real = new DisplayMetrics();
                @SuppressWarnings("deprecation")
                Runnable query = () -> display.getRealMetrics(real);
                query.run();
                if (real.widthPixels > 0 && real.heightPixels > 0) {
                    return new int[] {
                            real.widthPixels,
                            real.heightPixels,
                            real.densityDpi > 0 ? real.densityDpi : dpi
                    };
                }
            } catch (Throwable ignored) {
            }
        }
        return new int[] { Math.max(720, dm.widthPixels), Math.max(1280, dm.heightPixels), dpi };
    }

    static int[] computeAlignedDims(int pw, int ph) {
        return computeAlignedDims(pw, ph, 2400);
    }

    static int[] computeAlignedDims(int pw, int ph, int maxLongEdge) {
        int[] dims = NativeBridge.computeEncodeDims(pw, ph, maxLongEdge);
        if (dims == null || dims.length != 2) {
            dims = ViewportMath.computeEncodeDims(pw, ph, maxLongEdge);
        }
        return dims;
    }

    private static void syncPendingRemoteClipboard(long h) {
        String remoteClip = NativeBridge.hostTakeClipboard(h);
        if (remoteClip != null && !remoteClip.isEmpty()) {
            lastClipboardText = remoteClip;
            Context ctx = appContext;
            if (ctx != null) {
                mainHandler.post(() -> applyRemoteClipboard(ctx, remoteClip));
            }
        }
    }

    private static void drainReceivedDropFiles(long h) {
        String pathStr = NativeBridge.hostTakeReceivedFile(h);
        if (pathStr == null || pathStr.isEmpty()) {
            return;
        }
        Context ctx = appContext;
        File src = new File(pathStr);
        if (!src.isFile() || ctx == null) {
            return;
        }
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ContentResolver cr = ctx.getContentResolver();
                ContentValues cv = new ContentValues();
                cv.put(MediaStore.Downloads.DISPLAY_NAME, src.getName());
                cv.put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/MoraLink");
                cv.put(MediaStore.Downloads.IS_PENDING, 1);
                Uri uri = cr.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, cv);
                if (uri != null) {
                    try (FileInputStream in = new FileInputStream(src);
                         OutputStream out = cr.openOutputStream(uri)) {
                        if (out != null) {
                            byte[] buf = new byte[65536];
                            int n;
                            while ((n = in.read(buf)) > 0) {
                                out.write(buf, 0, n);
                            }
                        }
                    }
                    cv.clear();
                    cv.put(MediaStore.Downloads.IS_PENDING, 0);
                    cr.update(uri, cv, null, null);
                    //noinspection ResultOfMethodCallIgnored
                    src.delete();
                }
            } else {
                MediaScannerConnection.scanFile(ctx, new String[] { pathStr }, null, null);
            }
        } catch (Throwable t) {
            Log.w(TAG, "保存拖放文件到 Download/MoraLink 失败: " + t.getMessage());
        }
    }

    private static void actionLoop(long h, int myGen) {
        int[] act = new int[7];
        while (hostHandle == h && runtimeGen == myGen) {
            syncPendingRemoteClipboard(h);
            drainReceivedDropFiles(h);
            if (NativeBridge.hostPopAction(h, act, 80)) {
                syncPendingRemoteClipboard(h);
                drainReceivedDropFiles(h);
                MoraAccessibilityService acc = MoraAccessibilityService.current();
                if (acc == null) {
                    continue;
                }
                int kind = act[0];
                if (kind == 1) {
                    acc.performTap(act[1], act[2], act[5]);
                } else if (kind == 2) {
                    acc.performSwipe(act[1], act[2], act[3], act[4], act[5]);
                } else if (kind == 3) {
                    acc.performGlobal(act[6]);
                } else if (kind == 4) {
                    acc.performTouchDown(act[1], act[2]);
                } else if (kind == 5) {
                    acc.performTouchMove(act[1], act[2]);
                } else if (kind == 6) {
                    acc.performTouchUp(act[1], act[2]);
                } else if (kind == 7) {
                    acc.performTouchCancel();
                } else if (kind == 8) {
                    acc.performWheel(act[1], act[2], act[3]);
                } else if (kind == 9) {
                    final int op = act[6];
                    final int cp = act[1];
                    final String fallbackPaste = lastClipboardText;
                    mainHandler.post(() -> acc.performEdit(op, cp, fallbackPaste));
                } else if (kind == 10) {
                    acc.performPinch(act[1], act[2], act[3]);
                }
            }
        }
    }

    private static void monitorLoop(long h, int myGen) {
        long[] stats = new long[10];
        boolean wasConnected = false;
        while (hostHandle == h && runtimeGen == myGen) {
            if (!NativeBridge.hostStats(h, stats)) {
                break;
            }
            boolean connected = stats[0] != 0;
            int curW = (int) stats[1];
            int curH = (int) stats[2];
            long epoch = stats[9];

            if (connected && !sharingActive && epoch > disconnectingEpoch) {
                if (epoch > lastPromptedEpoch) {
                    lastPromptedEpoch = epoch;
                    Context ctx = appContext;
                    if (ctx != null) {
                        triggerSharePrompt(ctx);
                    }
                }
                stepStandbyVideoOnMonitor(h, curW > 0 ? curW : encW, curH > 0 ? curH : encH);
            } else {
                releaseStandbyCodecOnMonitor();
                if (wasConnected && !connected) {
                    Context ctx = appContext;
                    if (ctx != null) {
                        cancelPromptNotification(ctx);
                    }
                }
            }
            wasConnected = connected;

            synchronized (STANDBY_STATE_LOCK) {
                if (hostHandle != h || runtimeGen != myGen) {
                    break;
                }
                long waitMs = (connected && !sharingActive && epoch > disconnectingEpoch) ? 40L : 200L;
                try {
                    STANDBY_STATE_LOCK.wait(waitMs);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
        }
        releaseStandbyCodecOnMonitor();
    }

    private static void wakeMonitorAndWaitStandbyReleased() {
        long deadline = System.currentTimeMillis() + 800L;
        synchronized (STANDBY_STATE_LOCK) {
            STANDBY_STATE_LOCK.notifyAll();
            while (standbyCodecActive && Thread.currentThread() != monitorThread) {
                long rem = deadline - System.currentTimeMillis();
                if (rem <= 0) {
                    break;
                }
                try {
                    STANDBY_STATE_LOCK.wait(rem);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
        }
    }

    private static void stepStandbyVideoOnMonitor(long h, int w, int hgt) {
        if (sharingActive || hostHandle != h || w < 64 || hgt < 64) {
            releaseStandbyCodecOnMonitor();
            return;
        }
        try {
            if (standbyEncoder == null || standbyRenderer == null || standbyEncW != w || standbyEncH != hgt) {
                releaseStandbyCodecOnMonitor();
                MediaCodec codec = HostForegroundService.createHardwareAvcEncoder(
                        w, hgt, STANDBY_FPS, STANDBY_BITRATE);
                Surface surf = codec.createInputSurface();
                codec.start();
                EglSurfaceRenderer renderer = EglSurfaceRenderer.createForBanner(surf, w, hgt);
                standbyEncoder = codec;
                standbySurface = surf;
                standbyRenderer = renderer;
                standbyEncW = w;
                standbyEncH = hgt;
                standbyLastDrawMs = 0;
                standbyPtsUs = 0;
                standbyFrameIndex = 0;
                synchronized (STANDBY_STATE_LOCK) {
                    standbyCodecActive = true;
                }
            }

            boolean idrDue = NativeBridge.hostTakeIdrRequest(h);
            long nowMs = System.currentTimeMillis();
            if (idrDue || (nowMs - standbyLastDrawMs) >= STANDBY_FRAME_INTERVAL_MS) {
                if (idrDue && standbyFrameIndex > 0) {
                    Bundle params = new Bundle();
                    params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                    standbyEncoder.setParameters(params);
                }
                standbyRenderer.drawBannerAndSwap(System.nanoTime());
                standbyLastDrawMs = nowMs;
                standbyFrameIndex++;
            }

            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            for (int i = 0; i < 6; i++) {
                if (sharingActive || hostHandle != h) {
                    releaseStandbyCodecOnMonitor();
                    return;
                }
                int idx = standbyEncoder.dequeueOutputBuffer(info, 5_000);
                if (idx < 0) {
                    break;
                }
                try {
                    if (info.size > 0) {
                        ByteBuffer buf = standbyEncoder.getOutputBuffer(idx);
                        if (buf != null && !sharingActive && hostHandle == h) {
                            boolean isCodecConfig = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0;
                            boolean isIdr = (info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0;
                            long pts = info.presentationTimeUs > 0 ? info.presentationTimeUs : standbyPtsUs;
                            standbyPtsUs = pts + 250_000L;
                            NativeBridge.hostSubmitVideo(
                                    h, buf, info.offset, info.size, pts, isIdr, isCodecConfig);
                        }
                    }
                } finally {
                    standbyEncoder.releaseOutputBuffer(idx, false);
                }
            }
        } catch (Throwable t) {
            Log.e(TAG, "待机硬编提示初始化或渲染失败", t);
            lastError = "待机硬编提示初始化失败: " + t.getMessage();
            releaseStandbyCodecOnMonitor();
        }
    }

    private static void releaseStandbyCodecOnMonitor() {
        boolean hadActive = standbyCodecActive
                || standbyRenderer != null
                || standbyEncoder != null
                || standbySurface != null;
        if (standbyRenderer != null) {
            try { standbyRenderer.release(); } catch (Throwable ignored) {}
            standbyRenderer = null;
        }
        if (standbyEncoder != null) {
            try { standbyEncoder.stop(); } catch (Throwable ignored) {}
            try { standbyEncoder.release(); } catch (Throwable ignored) {}
            standbyEncoder = null;
        }
        if (standbySurface != null) {
            try { standbySurface.release(); } catch (Throwable ignored) {}
            standbySurface = null;
        }
        standbyEncW = 0;
        standbyEncH = 0;
        if (hadActive || standbyCodecActive) {
            synchronized (STANDBY_STATE_LOCK) {
                standbyCodecActive = false;
                STANDBY_STATE_LOCK.notifyAll();
            }
        }
    }

    private static void triggerSharePrompt(Context ctx) {
        Intent promptIntent = new Intent(ctx, SharePromptActivity.class);
        promptIntent.addFlags(
                Intent.FLAG_ACTIVITY_NEW_TASK
                        | Intent.FLAG_ACTIVITY_CLEAR_TASK
                        | Intent.FLAG_ACTIVITY_NO_ANIMATION);

        postPromptNotification(ctx, promptIntent);

        boolean launched = false;
        MoraAccessibilityService acc = MoraAccessibilityService.current();
        if (acc != null) {
            try {
                acc.startActivity(promptIntent);
                launched = true;
            } catch (Throwable ignored) {
            }
        }
        if (!launched) {
            try {
                ctx.startActivity(promptIntent);
            } catch (Throwable ignored) {
            }
        }
    }

    private static void postPromptNotification(Context ctx, Intent promptIntent) {
        NotificationManager nm = (NotificationManager) ctx.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) {
            return;
        }
        NotificationChannel ch = new NotificationChannel(
                PROMPT_CHANNEL_ID, "MoraLink 远控授权请求", NotificationManager.IMPORTANCE_HIGH);
        ch.setDescription("当局域网电脑请求连接手机屏幕时弹出授权提醒");
        ch.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
        nm.createNotificationChannel(ch);

        PendingIntent pi = PendingIntent.getActivity(
                ctx,
                PROMPT_NOTIF_ID,
                promptIntent,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Notification notif = new Notification.Builder(ctx, PROMPT_CHANNEL_ID)
                .setContentTitle("收到局域网远控连接请求")
                .setContentText("点击此处授权开始共享手机屏幕")
                .setSmallIcon(R.drawable.ic_stat_moralink)
                .setCategory(Notification.CATEGORY_CALL)
                .setContentIntent(pi)
                .setFullScreenIntent(pi, true)
                .setAutoCancel(true)
                .setTimeoutAfter(25_000L)
                .build();
        try {
            nm.notify(PROMPT_NOTIF_ID, notif);
        } catch (Throwable ignored) {
        }
    }

    static void cancelPromptNotification(Context ctx) {
        NotificationManager nm = (NotificationManager) ctx.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            try { nm.cancel(PROMPT_NOTIF_ID); } catch (Throwable ignored) {}
        }
    }

    private static void registerClipboardWatcher(Context ctx, long h) {
        mainHandler.post(() -> {
            if (hostHandle != h) {
                return;
            }
            clipboardManager = (ClipboardManager) ctx.getSystemService(Context.CLIPBOARD_SERVICE);
            if (clipboardManager == null) {
                return;
            }
            if (clipListener != null) {
                try { clipboardManager.removePrimaryClipChangedListener(clipListener); } catch (Throwable ignored) {}
            }
            clipListener = () -> {
                long curH = hostHandle;
                if (curH == 0 || clipboardManager == null) {
                    return;
                }
                try {
                    ClipData clip = clipboardManager.getPrimaryClip();
                    if (clip == null || clip.getItemCount() == 0) {
                        return;
                    }
                    CharSequence seq = clip.getItemAt(0).coerceToText(ctx);
                    if (seq == null) {
                        return;
                    }
                    String text = seq.toString();
                    if (!text.isEmpty() && !text.equals(lastClipboardText)) {
                        lastClipboardText = text;
                        NativeBridge.hostOfferClipboard(curH, text);
                    }
                } catch (Throwable ignored) {
                }
            };
            clipboardManager.addPrimaryClipChangedListener(clipListener);
        });
    }

    private static void applyRemoteClipboard(Context ctx, String text) {
        if (clipboardManager == null) {
            clipboardManager = (ClipboardManager) ctx.getSystemService(Context.CLIPBOARD_SERVICE);
        }
        if (clipboardManager == null || text.equals(lastClipboardText)) {
            return;
        }
        try {
            lastClipboardText = text;
            clipboardManager.setPrimaryClip(ClipData.newPlainText("MoraLink", text));
        } catch (Throwable ignored) {
        }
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
}
