package ai.astmora.moralink;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;

/**
 * Unified JNI bridge for MoraLink Android (`libastmora_jni.so`):
 * - Zero-trust Link core (`start`, `statusJson`, `vpnStartFd`, `remoteTake/Complete`)
 * - 60fps H.264/Audio streaming Host & Viewer + ShellHost VirtualDisplay engine (`host*`, `viewer*`)
 * Includes APK-extraction fallback so `app_process64` (`ShellHostMain`) can load `libastmora_jni.so`.
 */
public final class NativeBridge {
    static {
        loadNativeLibrary();
    }

    private static void loadNativeLibrary() {
        try {
            System.loadLibrary("astmora_jni");
            return;
        } catch (UnsatisfiedLinkError firstErr) {
            String cp = System.getProperty("java.class.path", "");
            if (cp != null && !cp.isEmpty()) {
                for (String entry : cp.split(File.pathSeparator)) {
                    if (entry == null || !entry.endsWith(".apk")) {
                        continue;
                    }
                    File apkFile = new File(entry);
                    File dir = apkFile.getParentFile();
                    if (dir != null) {
                        File extracted = new File(dir, "lib/arm64/libastmora_jni.so");
                        if (extracted.isFile()) {
                            try {
                                System.load(extracted.getAbsolutePath());
                                return;
                            } catch (UnsatisfiedLinkError ignored) {
                            }
                        }
                    }
                    try {
                        System.load(entry + "!/lib/arm64-v8a/libastmora_jni.so");
                        return;
                    } catch (UnsatisfiedLinkError ignored) {
                    }
                    File tmpLib = extractSoFromApk(apkFile);
                    if (tmpLib != null) {
                        try {
                            System.load(tmpLib.getAbsolutePath());
                            return;
                        } catch (UnsatisfiedLinkError ignored) {
                        }
                    }
                }
            }
            throw firstErr;
        }
    }

    private static File extractSoFromApk(File apkFile) {
        if (apkFile == null || !apkFile.isFile()) {
            return null;
        }
        try (ZipFile zip = new ZipFile(apkFile)) {
            ZipEntry soEntry = zip.getEntry("lib/arm64-v8a/libastmora_jni.so");
            if (soEntry == null) {
                return null;
            }
            File dir = new File("/data/local/tmp/moralink-lib");
            if (!dir.isDirectory() && !dir.mkdirs()) {
                return null;
            }
            File out = new File(dir, "libastmora_jni-" + apkFile.lastModified() + ".so");
            if (out.isFile() && out.length() == soEntry.getSize()) {
                return out;
            }
            try (InputStream in = zip.getInputStream(soEntry);
                 FileOutputStream fos = new FileOutputStream(out)) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) > 0) {
                    fos.write(buf, 0, n);
                }
            }
            out.setReadable(true, false);
            out.setExecutable(true, false);
            return out;
        } catch (Throwable ignored) {
            return null;
        }
    }

    private NativeBridge() {}

    // ===== Link Zero-Trust Core & VPN =====
    public static native String bundleId();
    public static native String planRoutesJson(String reqJson);
    public static native String verifyReleaseManifest(String manifestJson);
    public static native long start(String cfgJson);
    public static native String statusJson(long handle);
    public static native int pokeReconnect(long handle);
    public static native int updatePolicy(long handle, boolean allowAiAgent, boolean agentVirtualOnly);
    public static native String vpnStartFd(long handle, int tunFd, int mtu, String vpnCfgJson);
    public static native int vpnStop(long handle);
    public static native void stop(long handle);
    public static native String remoteTake(int waitMs);
    public static native int remoteComplete(String requestId, String resultJson);

    // ===== MoraLink 60fps Streaming Host / Viewer / Shell Engine =====
    public static void setIdentityHint(String seed, String hostname) {
        nativeSetIdentityHint(seed, hostname);
    }

    public static String probeLan(String localIpv4Csv, String extraTargetsCsv, int port, int timeoutMs) {
        return nativeProbeLan(localIpv4Csv, extraTargetsCsv, port, timeoutMs);
    }

    public static int[] computeEncodeDims(int physW, int physH, int maxLongEdge) {
        return nativeComputeEncodeDims(physW, physH, maxLongEdge);
    }

    public static byte[][] extractSpsPps(byte[] au) {
        return nativeExtractSpsPps(au);
    }

    public static long viewerConnect(String addr, int fps, int bitrate, int parity, boolean audioEnabled, String[] errOut) {
        return nativeViewerConnect(addr, fps, bitrate, parity, audioEnabled, errOut);
    }

    public static long viewerConnectPrefs(
            String addr,
            int fps,
            int bitrate,
            int parity,
            boolean audioEnabled,
            int virtualDisplayMode,
            int reqW,
            int reqH,
            String[] errOut) {
        return nativeViewerConnectPrefs(
                addr, fps, bitrate, parity, audioEnabled, virtualDisplayMode, reqW, reqH, errOut);
    }

    public static long viewerConnectInputOnly(String addr, String[] errOut) {
        return nativeViewerConnectInputOnly(addr, errOut);
    }

    public static int viewerPopVideo(long handle, ByteBuffer directBuf, long[] metaOut, int timeoutMs) {
        return nativeViewerPopVideo(handle, directBuf, metaOut, timeoutMs);
    }

    public static void viewerMarkDecoded(long handle, int frameId, long decodeUs) {
        nativeViewerMarkDecoded(handle, frameId, decodeUs);
    }

    public static int viewerPopAudio(long handle, byte[] pcmOut, int timeoutMs) {
        return nativeViewerPopAudio(handle, pcmOut, timeoutMs);
    }

    public static void viewerRequestIdr(long handle) {
        nativeViewerRequestIdr(handle);
    }

    public static boolean viewerSendPointer(long handle, int x, int y) {
        return nativeViewerSendPointer(handle, x, y);
    }

    public static boolean viewerSendRelativePointer(long handle, int dx, int dy) {
        return nativeViewerSendRelativePointer(handle, dx, dy);
    }

    public static boolean viewerSendButton(long handle, int button, boolean pressed) {
        return nativeViewerSendButton(handle, button, pressed);
    }

    public static boolean viewerSendWheel(long handle, int delta) {
        return nativeViewerSendWheel(handle, delta);
    }

    public static boolean viewerSendKey(long handle, int scanCode, boolean pressed) {
        return nativeViewerSendKey(handle, scanCode, pressed);
    }

    public static boolean viewerSendReset(long handle) {
        return nativeViewerSendReset(handle);
    }

    public static boolean viewerSelectNextDisplay(long handle) {
        return nativeViewerSelectNextDisplay(handle);
    }

    public static boolean viewerSelectDisplay(long handle, String name) {
        return nativeViewerSelectDisplay(handle, name);
    }

    public static boolean viewerRequestResolution(long handle, int w, int h, int scale) {
        return nativeViewerRequestResolution(handle, w, h, scale);
    }

    public static boolean viewerSetAudioEnabled(long handle, boolean enabled) {
        return nativeViewerSetAudioEnabled(handle, enabled);
    }

    public static boolean viewerSetStreamParams(long handle, int fps, int bitrate, int parity) {
        return nativeViewerSetStreamParams(handle, fps, bitrate, parity);
    }

    public static boolean viewerOfferClipboard(long handle, String text) {
        return nativeViewerOfferClipboard(handle, text);
    }

    public static boolean viewerPasteText(long handle, String text) {
        return nativeViewerPasteText(handle, text);
    }

    public static String viewerTakeClipboard(long handle) {
        return nativeViewerTakeClipboard(handle);
    }

    public static String viewerDisplaysJson(long handle) {
        return nativeViewerDisplaysJson(handle);
    }

    public static boolean viewerStats(long handle, long[] out) {
        return nativeViewerStats(handle, out);
    }

    public static void viewerDestroy(long handle) {
        nativeViewerDestroy(handle);
    }

    public static long hostStart(String bindAddr, int encW, int encH, int physW, int physH, int fps, int bitrate, int parity, String[] errOut) {
        return nativeHostStart(bindAddr, encW, encH, physW, physH, fps, bitrate, parity, errOut);
    }

    public static boolean hostUpdateGeometry(long handle, int encW, int encH, int physW, int physH) {
        return nativeHostUpdateGeometry(handle, encW, encH, physW, physH);
    }

    public static void hostResetEncoder(long handle) {
        nativeHostResetEncoder(handle);
    }

    public static void hostDisconnectPeer(long handle) {
        nativeHostDisconnectPeer(handle);
    }

    public static boolean hostOfferClipboard(long handle, String text) {
        return nativeHostOfferClipboard(handle, text);
    }

    public static String hostTakeClipboard(long handle) {
        return nativeHostTakeClipboard(handle);
    }

    public static boolean hostSubmitVideo(long handle, ByteBuffer buf, int offset, int len, long ptsUs, boolean isIdr, boolean isCodecConfig) {
        if (buf == null || len <= 0) {
            return false;
        }
        if (buf.isDirect()) {
            return nativeHostSubmitVideoDirect(handle, buf, offset, len, ptsUs, isIdr, isCodecConfig);
        }
        byte[] tmp = new byte[len];
        ByteBuffer dup = buf.duplicate();
        dup.position(offset);
        dup.limit(offset + len);
        dup.get(tmp, 0, len);
        return nativeHostSubmitVideoBytes(handle, tmp, len, ptsUs, isIdr, isCodecConfig);
    }

    public static boolean hostSubmitAudio(long handle, byte[] pcm, int len, int rate, int channels) {
        return nativeHostSubmitAudio(handle, pcm, len, rate, channels);
    }

    public static boolean hostTakeIdrRequest(long handle) {
        return nativeHostTakeIdrRequest(handle);
    }

    public static int hostTakeBitrateUpdate(long handle) {
        return nativeHostTakeBitrateUpdate(handle);
    }

    public static int hostTakeFpsUpdate(long handle) {
        return nativeHostTakeFpsUpdate(handle);
    }

    public static void hostSetControlEnabled(long handle, boolean enabled) {
        nativeHostSetControlEnabled(handle, enabled);
    }

    public static boolean hostPopAction(long handle, int[] out, int timeoutMs) {
        return nativeHostPopAction(handle, out, timeoutMs);
    }

    public static boolean hostStats(long handle, long[] out) {
        return nativeHostStats(handle, out);
    }

    public static boolean hostWantsAudio(long handle) {
        return nativeHostWantsAudio(handle);
    }

    public static boolean hostEnableFileDrop(long handle, String dir) {
        return nativeHostEnableFileDrop(handle, dir);
    }

    public static String hostTakeReceivedFile(long handle) {
        return nativeHostTakeReceivedFile(handle);
    }

    public static int hostLocalPort(long handle) {
        return nativeHostLocalPort(handle);
    }

    public static void hostDestroy(long handle) {
        nativeHostDestroy(handle);
    }

    private static native void nativeSetIdentityHint(String seed, String hostname);
    private static native String nativeProbeLan(String localIpv4Csv, String extraTargetsCsv, int port, int timeoutMs);
    private static native int[] nativeComputeEncodeDims(int physW, int physH, int maxLongEdge);
    private static native byte[][] nativeExtractSpsPps(byte[] au);

    private static native long nativeViewerConnect(String addr, int fps, int bitrate, int parity, boolean audioEnabled, String[] errOut);
    private static native long nativeViewerConnectPrefs(
            String addr, int fps, int bitrate, int parity, boolean audioEnabled,
            int virtualDisplayMode, int reqW, int reqH, String[] errOut);
    private static native long nativeViewerConnectInputOnly(String addr, String[] errOut);
    private static native int nativeViewerPopVideo(long handle, ByteBuffer directBuf, long[] metaOut, int timeoutMs);
    private static native void nativeViewerMarkDecoded(long handle, int frameId, long decodeUs);
    private static native int nativeViewerPopAudio(long handle, byte[] pcmOut, int timeoutMs);
    private static native void nativeViewerRequestIdr(long handle);
    private static native boolean nativeViewerSendPointer(long handle, int x, int y);
    private static native boolean nativeViewerSendRelativePointer(long handle, int dx, int dy);
    private static native boolean nativeViewerSendButton(long handle, int button, boolean pressed);
    private static native boolean nativeViewerSendWheel(long handle, int delta);
    private static native boolean nativeViewerSendKey(long handle, int scanCode, boolean pressed);
    private static native boolean nativeViewerSendReset(long handle);
    private static native boolean nativeViewerSelectNextDisplay(long handle);
    private static native boolean nativeViewerSelectDisplay(long handle, String name);
    private static native boolean nativeViewerRequestResolution(long handle, int w, int h, int scale);
    private static native boolean nativeViewerSetAudioEnabled(long handle, boolean enabled);
    private static native boolean nativeViewerSetStreamParams(long handle, int fps, int bitrate, int parity);
    private static native boolean nativeViewerOfferClipboard(long handle, String text);
    private static native boolean nativeViewerPasteText(long handle, String text);
    private static native String nativeViewerTakeClipboard(long handle);
    private static native String nativeViewerDisplaysJson(long handle);
    private static native boolean nativeViewerStats(long handle, long[] out);
    private static native void nativeViewerDestroy(long handle);

    private static native long nativeHostStart(String bindAddr, int encW, int encH, int physW, int physH, int fps, int bitrate, int parity, String[] errOut);
    private static native boolean nativeHostUpdateGeometry(long handle, int encW, int encH, int physW, int physH);
    private static native void nativeHostResetEncoder(long handle);
    private static native void nativeHostDisconnectPeer(long handle);
    private static native boolean nativeHostOfferClipboard(long handle, String text);
    private static native String nativeHostTakeClipboard(long handle);
    private static native boolean nativeHostSubmitVideoDirect(long handle, ByteBuffer directBuf, int offset, int len, long ptsUs, boolean isIdr, boolean isCodecConfig);
    private static native boolean nativeHostSubmitVideoBytes(long handle, byte[] data, int len, long ptsUs, boolean isIdr, boolean isCodecConfig);
    private static native boolean nativeHostSubmitAudio(long handle, byte[] pcm, int len, int rate, int channels);
    private static native boolean nativeHostTakeIdrRequest(long handle);
    private static native int nativeHostTakeBitrateUpdate(long handle);
    private static native int nativeHostTakeFpsUpdate(long handle);
    private static native void nativeHostSetControlEnabled(long handle, boolean enabled);
    private static native boolean nativeHostPopAction(long handle, int[] out, int timeoutMs);
    private static native boolean nativeHostStats(long handle, long[] out);
    private static native boolean nativeHostWantsAudio(long handle);
    private static native boolean nativeHostEnableFileDrop(long handle, String dir);
    private static native String nativeHostTakeReceivedFile(long handle);
    private static native int nativeHostLocalPort(long handle);
    private static native void nativeHostDestroy(long handle);
}
