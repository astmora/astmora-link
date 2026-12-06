package ai.astmora.moralink;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

/**
 * 持有活跃主控观看会话（viewerHandle + 低延迟 AudioTrack），确保切后台或同机互控不断流。
 */
public class ViewerForegroundService extends Service {
    private static final String TAG = "MoraLinkViewer";
    public static final String ACTION_CONNECT = "ai.astmora.moralink.VIEWER_CONNECT";
    public static final String ACTION_DISCONNECT = "ai.astmora.moralink.VIEWER_DISCONNECT";
    public static final String EXTRA_ADDR = "addr";
    public static final String EXTRA_FPS = "fps";
    public static final String EXTRA_BITRATE = "bitrate";
    public static final String EXTRA_AUDIO = "audio";
    public static final String EXTRA_VMODE = "vmode";
    public static final String EXTRA_REQ_W = "req_w";
    public static final String EXTRA_REQ_H = "req_h";
    public static final String EXTRA_INPUT_ONLY = "input_only";
    public static final String EXTRA_TARGET_NAME = "target_name";

    private static final String CHANNEL_ID = "moralink_viewer";
    private static final int NOTIF_ID = 5557;
    private static final int AUDIO_SAMPLE_RATE = 48000;
    private static final int AUDIO_PCM_BYTES = 192 * 2 * 2;

    public interface SessionListener {
        void onSessionReady(long handle);
        void onSessionFailed(String error);
        void onSessionEnded();
    }

    public static final class Snapshot {
        public final boolean active;
        public final boolean connecting;
        public final String addr;
        public final long handle;
        public final boolean audioEnabled;
        public final boolean inputOnly;

        Snapshot(boolean active, boolean connecting, String addr, long handle, boolean audioEnabled, boolean inputOnly) {
            this.active = active;
            this.connecting = connecting;
            this.addr = addr;
            this.handle = handle;
            this.audioEnabled = audioEnabled;
            this.inputOnly = inputOnly;
        }
    }

    private static final Object LOCK = new Object();
    private static volatile ViewerForegroundService instance;
    private static volatile SessionListener uiListener;
    private static volatile Thread uiDecodeThread;

    private volatile boolean running = false;
    private volatile boolean connecting = false;
    private volatile boolean audioEnabled = true;
    private volatile boolean inputOnly = false;
    private volatile long viewerHandle = 0;
    private volatile String targetAddr = "";
    private volatile String targetName = "";
    private volatile String lastError = "";

    private Thread connectThread;
    private Thread audioThread;
    private WifiManager.WifiLock lowLatencyWifiLock;

    private void acquireWifiLowLatencyLock() {
        try {
            if (lowLatencyWifiLock == null) {
                WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm != null) {
                    int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                            ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                            : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
                    lowLatencyWifiLock = wm.createWifiLock(mode, "moralink:viewer_ll");
                    lowLatencyWifiLock.setReferenceCounted(false);
                }
            }
            if (lowLatencyWifiLock != null && !lowLatencyWifiLock.isHeld()) {
                lowLatencyWifiLock.acquire();
            }
        } catch (Throwable ignored) {
        }
    }

    private void releaseWifiLowLatencyLock() {
        try {
            if (lowLatencyWifiLock != null && lowLatencyWifiLock.isHeld()) {
                lowLatencyWifiLock.release();
            }
        } catch (Throwable ignored) {
        }
    }

    public static Snapshot snapshot() {
        ViewerForegroundService svc = instance;
        if (svc == null || !svc.running) {
            return new Snapshot(false, false, "", 0, true, false);
        }
        return new Snapshot(true, svc.connecting, svc.targetAddr, svc.viewerHandle, svc.audioEnabled, svc.inputOnly);
    }

    public static void setUiListener(SessionListener listener) {
        uiListener = listener;
        ViewerForegroundService svc = instance;
        if (listener != null && svc != null && svc.running) {
            if (svc.viewerHandle != 0) {
                listener.onSessionReady(svc.viewerHandle);
            } else if (!svc.connecting && svc.lastError != null && !svc.lastError.isEmpty()) {
                listener.onSessionFailed(svc.lastError);
            }
        }
    }

    public static void registerDecodeThread(Thread t) {
        uiDecodeThread = t;
    }

    public static void clearDecodeThread(Thread t) {
        if (uiDecodeThread == t) {
            uiDecodeThread = null;
        }
    }

    public static void setAudioEnabled(boolean enabled) {
        ViewerForegroundService svc = instance;
        if (svc != null) {
            svc.audioEnabled = enabled;
            if (svc.viewerHandle != 0) {
                NativeBridge.viewerSetAudioEnabled(svc.viewerHandle, enabled);
            }
        }
    }

    public static void disconnect(Context context) {
        Intent stop = new Intent(context, ViewerForegroundService.class);
        stop.setAction(ACTION_DISCONNECT);
        context.startService(stop);
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null || ACTION_DISCONNECT.equals(intent.getAction())) {
            teardownSession(true);
            return START_NOT_STICKY;
        }
        if (ACTION_CONNECT.equals(intent.getAction())) {
            String addr = intent.getStringExtra(EXTRA_ADDR);
            if (addr == null || addr.trim().isEmpty()) {
                teardownSession(true);
                return START_NOT_STICKY;
            }
            int fps = intent.getIntExtra(EXTRA_FPS, 60);
            int bitrate = intent.getIntExtra(EXTRA_BITRATE, 16_000_000);
            boolean reqInputOnly = intent.getBooleanExtra(EXTRA_INPUT_ONLY, false);
            boolean audio = !reqInputOnly && intent.getBooleanExtra(EXTRA_AUDIO, true);
            int vmode = reqInputOnly ? 0 : intent.getIntExtra(EXTRA_VMODE, 0);
            int reqW = reqInputOnly ? 0 : intent.getIntExtra(EXTRA_REQ_W, 0);
            int reqH = reqInputOnly ? 0 : intent.getIntExtra(EXTRA_REQ_H, 0);
            String tName = intent.getStringExtra(EXTRA_TARGET_NAME);
            String cleanName = tName != null ? tName.trim() : "";

            synchronized (LOCK) {
                if (running
                        && addr.trim().equals(targetAddr)
                        && this.inputOnly == reqInputOnly
                        && (viewerHandle != 0 || connecting)) {
                    // 已在连接或保持同一目标会话
                    return START_NOT_STICKY;
                }
            }
            startSession(addr.trim(), fps, bitrate, audio, vmode, reqW, reqH, reqInputOnly, cleanName);
        }
        return START_NOT_STICKY;
    }

    private void startSession(
            String addr,
            int fps,
            int bitrate,
            boolean audio,
            int vmode,
            int reqW,
            int reqH,
            boolean reqInputOnly,
            String cleanTargetName) {
        teardownSession(false);

        createNotificationChannel();
        targetAddr = addr;
        targetName = cleanTargetName;
        inputOnly = reqInputOnly;
        audioEnabled = audio;
        lastError = "";
        running = true;
        connecting = true;
        instance = this;

        Notification notif = buildNotification(addr, cleanTargetName, reqInputOnly);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        } else {
            startForeground(NOTIF_ID, notif);
        }
        acquireWifiLowLatencyLock();

        connectThread = new Thread(() -> {
            Log.i(TAG, "Connecting native viewer addr=" + addr
                    + " fps=" + fps + " bitrate=" + bitrate + " vmode=" + vmode
                    + " inputOnly=" + reqInputOnly + " target=" + cleanTargetName);
            String[] errOut = new String[1];
            long handle = reqInputOnly
                    ? NativeBridge.viewerConnectInputOnly(addr, errOut)
                    : NativeBridge.viewerConnectPrefs(
                            addr, fps, bitrate, 8, audio, vmode, reqW, reqH, errOut);
            if (!running) {
                if (handle != 0) {
                    NativeBridge.viewerDestroy(handle);
                }
                return;
            }
            if (handle == 0) {
                String msg = errOut[0] != null && !errOut[0].isEmpty() ? errOut[0] : "连接失败";
                Log.e(TAG, "Native viewer connect failed addr=" + addr + " err=" + msg);
                lastError = msg;
                connecting = false;
                SessionListener l = uiListener;
                if (l != null) {
                    l.onSessionFailed(msg);
                }
                teardownSession(true);
                return;
            }
            Log.i(TAG, "Native viewer connected addr=" + addr + " handle=" + handle);
            viewerHandle = handle;
            connecting = false;

            if (!reqInputOnly) {
                audioThread = new Thread(() -> audioLoop(handle), "moralink-audio-out");
                audioThread.start();
            }

            SessionListener l = uiListener;
            if (l != null) {
                l.onSessionReady(handle);
            }
        }, "moralink-vconn");
        connectThread.start();
    }

    private void audioLoop(long handle) {
        AudioTrack track = null;
        try {
            int minBuf = AudioTrack.getMinBufferSize(
                    AUDIO_SAMPLE_RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
            int bufSize = Math.max(minBuf, AUDIO_PCM_BYTES * 6);
            AudioTrack.Builder builder = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_GAME)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                            .build())
                    .setAudioFormat(new AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(AUDIO_SAMPLE_RATE)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                            .build())
                    .setBufferSizeInBytes(bufSize)
                    .setTransferMode(AudioTrack.MODE_STREAM);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY);
            }
            track = builder.build();
            if (track.getState() != AudioTrack.STATE_INITIALIZED) {
                track.release();
                return;
            }
            track.play();

            byte[] pcm = new byte[AUDIO_PCM_BYTES * 2];
            while (running && viewerHandle == handle) {
                int n = NativeBridge.viewerPopAudio(handle, pcm, 30);
                if (n == -1) {
                    break;
                }
                if (n > 0 && audioEnabled) {
                    track.write(pcm, 0, n);
                }
            }
        } catch (Throwable ignored) {
        } finally {
            if (track != null) {
                try { track.stop(); } catch (Throwable ignored) {}
                try { track.release(); } catch (Throwable ignored) {}
            }
        }
    }

    private void teardownSession(boolean stopService) {
        synchronized (LOCK) {
            boolean wasRunning = running;
            running = false;
            connecting = false;
            if (instance == this && stopService) {
                instance = null;
            }

            long h = viewerHandle;
            viewerHandle = 0;

            if (wasRunning && stopService && (lastError == null || lastError.isEmpty())) {
                SessionListener l = uiListener;
                if (l != null) {
                    l.onSessionEnded();
                }
            }

            Thread dt = uiDecodeThread;
            uiDecodeThread = null;
            if (dt != null && dt != Thread.currentThread()) {
                dt.interrupt();
                try { dt.join(1500); } catch (InterruptedException ignored) { Thread.currentThread().interrupt(); }
            }
            joinQuietly(connectThread);
            joinQuietly(audioThread);
            connectThread = null;
            audioThread = null;

            if (h != 0) {
                NativeBridge.viewerDestroy(h);
            }
            releaseWifiLowLatencyLock();
        }
        if (stopService) {
            stopForeground(STOP_FOREGROUND_REMOVE);
            stopSelf();
        }
    }

    private static void joinQuietly(Thread t) {
        if (t != null && t != Thread.currentThread()) {
            try {
                t.join(1500);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void createNotificationChannel() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID, "MoraLink 远程连接", NotificationManager.IMPORTANCE_LOW);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
    }

    private Notification buildNotification(String addr, String name, boolean isInputOnly) {
        Intent openIntent = new Intent(this, isInputOnly ? TrackpadActivity.class : ViewerActivity.class);
        openIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT);
        PendingIntent contentPi = PendingIntent.getActivity(
                this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent discIntent = new Intent(this, ViewerForegroundService.class);
        discIntent.setAction(ACTION_DISCONNECT);
        PendingIntent discPi = PendingIntent.getService(
                this, 1, discIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        String label = (name != null && !name.isEmpty()) ? name : addr;
        String title = isInputOnly ? "MoraLink 无线键鼠已连接" : "MoraLink 远程控制中";
        String body = isInputOnly
                ? "正在操控 " + label + "（无画面 · 纯键鼠模式）"
                : "已连接 " + label + "（后台保持不断流）";

        return new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle(title)
                .setContentText(body)
                .setSmallIcon(R.drawable.ic_stat_moralink)
                .setContentIntent(contentPi)
                .addAction(new Notification.Action.Builder(null, "断开连接", discPi).build())
                .setOngoing(true)
                .build();
    }

    @Override
    public void onDestroy() {
        teardownSession(false);
        if (instance == this) {
            instance = null;
        }
        super.onDestroy();
    }
}
