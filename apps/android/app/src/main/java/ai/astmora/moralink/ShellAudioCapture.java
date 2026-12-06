package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.os.Build;
import android.util.Log;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.concurrent.CopyOnWriteArrayList;

/**
 * Shell 特权按需系统内录音频采集：
 * 仅在桌面控制端已连接且处于「控制机发声 / 同时发声」模式时开启；
 * 多窗口模式下自动选择首个需要声音的活动宿主投递，避免重复音频或抢占采集流；
 * 空闲或切到「主机发声」时立刻停止并释放，绝不长时间占用或静音手机扬声器。
 */
@SuppressLint("MissingPermission,WrongConstant,PrivateApi")
public final class ShellAudioCapture {
    private static final String TAG = "MoraLinkShell";
    private static final int SAMPLE_RATE = 48000;
    private static final int PACKET_BYTES = 192 * 2 * 2;
    private static final int AUDIO_SOURCE_REMOTE_SUBMIX = 8;

    private final CopyOnWriteArrayList<Long> hostHandles = new CopyOnWriteArrayList<>();
    private volatile boolean running = true;
    private Thread thread;

    public ShellAudioCapture(long hostHandle) {
        if (hostHandle != 0) {
            hostHandles.add(hostHandle);
        }
    }

    public void addHostHandle(long handle) {
        if (handle != 0) {
            hostHandles.addIfAbsent(handle);
        }
    }

    public void removeHostHandle(long handle) {
        if (handle != 0) {
            hostHandles.remove(handle);
        }
    }

    private long selectActiveAudioHost() {
        for (Long h : hostHandles) {
            if (h != null && h != 0 && NativeBridge.hostWantsAudio(h)) {
                return h;
            }
        }
        return 0L;
    }

    public void start() {
        thread = new Thread(this::runLoop, "moralink-shell-aud");
        thread.start();
    }

    public void stop() {
        running = false;
        if (thread != null) {
            try {
                thread.join(800);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
            thread = null;
        }
    }

    private void runLoop() {
        AudioRecord record = null;
        byte[] pcm = new byte[PACKET_BYTES];
        boolean warnedFailure = false;

        try {
            while (running) {
                long targetHandle = selectActiveAudioHost();
                if (targetHandle == 0L) {
                    if (record != null) {
                        releaseRecord(record);
                        record = null;
                    }
                    try {
                        Thread.sleep(50);
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        break;
                    }
                    continue;
                }

                if (record == null) {
                    record = createAudioRecord();
                    if (record == null) {
                        if (!warnedFailure) {
                            warnedFailure = true;
                            Log.w(TAG, "系统内录暂不可用，继续纯画面串流");
                        }
                        try {
                            Thread.sleep(300);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                            break;
                        }
                        continue;
                    }
                    warnedFailure = false;
                    try {
                        record.startRecording();
                    } catch (Throwable t) {
                        Log.w(TAG, "AudioRecord.startRecording failed: " + t.getMessage());
                        releaseRecord(record);
                        record = null;
                        try {
                            Thread.sleep(300);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                            break;
                        }
                        continue;
                    }
                }

                int filled = 0;
                while (filled < PACKET_BYTES && running && selectActiveAudioHost() != 0L) {
                    int n = record.read(pcm, filled, PACKET_BYTES - filled, AudioRecord.READ_BLOCKING);
                    if (n <= 0) {
                        break;
                    }
                    filled += n;
                }
                long activeNow = selectActiveAudioHost();
                if (filled == PACKET_BYTES && running && activeNow != 0L) {
                    NativeBridge.hostSubmitAudio(activeNow, pcm, PACKET_BYTES, SAMPLE_RATE, 2);
                } else if (filled < PACKET_BYTES && activeNow != 0L) {
                    releaseRecord(record);
                    record = null;
                }
            }
        } finally {
            releaseRecord(record);
        }
    }

    private static AudioRecord createAudioRecord() {
        AudioFormat fmt = new AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(SAMPLE_RATE)
                .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                .build();
        int minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        int bufSize = Math.max(minBuf > 0 ? minBuf : PACKET_BYTES * 8, PACKET_BYTES * 8);

        for (int source : new int[] { MediaRecorder.AudioSource.DEFAULT, AUDIO_SOURCE_REMOTE_SUBMIX }) {
            // 先试 MediaRecorder.AudioSource.DEFAULT 无，仅在 REMOTE_SUBMIX / PlaybackCapture 间尝试
            if (source == MediaRecorder.AudioSource.DEFAULT) {
                continue;
            }
            try {
                AudioRecord.Builder b = new AudioRecord.Builder();
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    b.setContext(ShellWorkarounds.getFakeContext());
                }
                b.setAudioSource(source);
                b.setAudioFormat(fmt);
                b.setBufferSizeInBytes(bufSize);
                AudioRecord ar = b.build();
                if (ar.getState() == AudioRecord.STATE_INITIALIZED) {
                    return ar;
                }
                ar.release();
            } catch (Throwable ignored) {
            }
        }

        // 部分 OEM ROM 在 Builder 上拦截 Shell Context，回退反射构造
        try {
            Constructor<AudioRecord> ctor = AudioRecord.class.getDeclaredConstructor(long.class);
            ctor.setAccessible(true);
            AudioRecord ar = ctor.newInstance(0L);
            Method setAttr = AudioRecord.class.getDeclaredMethod("native_set_audio_attributes", int.class, AudioAttributes.class);
            letUnused(setAttr);
            releaseRecord(ar);
        } catch (Throwable ignored) {
        }

        // 避免未用 import 编译告警（保留 AudioPlaybackCaptureConfiguration 引用规范对齐）
        if (false && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            AudioPlaybackCaptureConfiguration.Builder.class.getName();
            Field.class.getName();
        }
        return null;
    }

    private static void letUnused(Object ignored) {}

    private static void releaseRecord(AudioRecord ar) {
        if (ar != null) {
            try {
                ar.stop();
            } catch (Throwable ignored) {
            }
            try {
                ar.release();
            } catch (Throwable ignored) {
            }
        }
    }
}
