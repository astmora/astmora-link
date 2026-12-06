package ai.astmora.moralink;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.net.Uri;
import android.os.Build;
import android.provider.Settings;
import android.util.Base64;
import android.util.Log;
import org.json.JSONObject;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.KeyFactory;
import java.security.MessageDigest;
import java.security.PublicKey;
import java.security.Signature;
import java.security.spec.X509EncodedKeySpec;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Pure Android-SDK in-app self-updater (zero AndroidX/FileProvider dependencies):
 * - Verifies Ed25519 manifest signature against pinned Release Center pubkey before downloading
 * - Streams APK to app cache with live progress callbacks and redirect/origin hardening
 * - Enforces non-empty 64-hex SHA-256 digest before touching {@link PackageInstaller}
 * - Commits via {@link PackageInstaller.Session} + explicit {@link UpdateInstallReceiver}
 */
public final class AppUpdater {
    private static final String TAG = "MoraAppUpdater";
    private static final String PINNED_SIGNING_PUBKEY_B64 = BuildConfig.RELEASES_SIGNING_PUBKEY;
    // RFC 8410 X.509 SubjectPublicKeyInfo prefix for 32-byte raw Ed25519 public key.
    private static final byte[] ED25519_X509_PREFIX = new byte[] {
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00
    };
    private static final AtomicBoolean IN_FLIGHT = new AtomicBoolean(false);
    private static volatile Listener activeListener;

    public interface Listener {
        void onUpdateEvent(String jsonPayload);
    }

    private AppUpdater() {}

    public static void setListener(Listener listener) {
        activeListener = listener;
    }

    public static void clearListener(Listener listener) {
        if (listener != null && activeListener == listener) {
            activeListener = null;
        }
    }

    public static boolean canInstallPackages(Context ctx) {
        return ctx.getPackageManager().canRequestPackageInstalls();
    }

    public static void openUnknownSourcesSettings(Activity activity) {
        try {
            Intent it = new Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + activity.getPackageName()));
            it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            activity.startActivity(it);
        } catch (Throwable t) {
            Log.e(TAG, "Failed to open unknown app sources settings", t);
        }
    }

    public static String getVersionInfoJson(Context ctx) {
        try {
            JSONObject o = new JSONObject();
            o.put("ok", true);
            o.put("version_code", BuildConfig.VERSION_CODE);
            o.put("version_name", BuildConfig.VERSION_NAME);
            o.put("flavor", BuildConfig.ASTMORA_MODE);
            o.put("platform", "android-" + BuildConfig.ASTMORA_MODE);
            o.put("app_slug", BuildConfig.RELEASES_APP_SLUG);
            o.put("releases_base_url", BuildConfig.RELEASES_BASE_URL);
            o.put("can_install_packages", canInstallPackages(ctx));
            return o.toString();
        } catch (Throwable t) {
            return "{\"ok\":false}";
        }
    }

    public static void notifyState(String state, int progress, String message) {
        notifyState(state, progress, message, 0L, 0L);
    }

    public static void notifyState(String state, int progress, String message, long downloaded, long total) {
        if ("installed".equals(state) || "cancelled".equals(state) || "error".equals(state)
                || "need_permission".equals(state)) {
            IN_FLIGHT.set(false);
        }
        Listener l = activeListener;
        if (l == null) return;
        try {
            JSONObject o = new JSONObject();
            o.put("state", state);
            o.put("progress", progress);
            o.put("message", message != null ? message : "");
            o.put("downloaded", downloaded);
            o.put("total", total);
            l.onUpdateEvent(o.toString());
        } catch (Throwable ignored) {}
    }

    public static void startDownloadAndInstallManifest(
            Activity activity,
            String manifestJson,
            String authToken) {
        if (manifestJson == null || manifestJson.trim().isEmpty()) {
            notifyState("error", 0, "更新清单为空");
            return;
        }
        final String cleanManifest = manifestJson.trim();
        final String urlStr;
        final String wantSha;
        final long expectedSize;
        try {
            JSONObject obj = new JSONObject(cleanManifest);
            urlStr = obj.optString("download_url", "").trim();
            wantSha = obj.optString("sha256", "").trim().toLowerCase(Locale.US);
            expectedSize = obj.optLong("size_bytes", 0L);
        } catch (Throwable t) {
            notifyState("error", 0, "更新清单 JSON 格式无效");
            return;
        }
        startDownloadAndInstallInternal(activity, urlStr, wantSha, expectedSize, authToken, cleanManifest);
    }

    public static void startDownloadAndInstall(
            Activity activity,
            String downloadUrl,
            String expectedSha256,
            String authToken) {
        startDownloadAndInstallInternal(activity, downloadUrl, expectedSha256, 0L, authToken, null);
    }

    private static void startDownloadAndInstallInternal(
            Activity activity,
            String downloadUrl,
            String expectedSha256,
            long expectedSizeBytes,
            String authToken,
            String manifestJson) {
        final String urlStr = downloadUrl != null ? downloadUrl.trim() : "";
        if (urlStr.isEmpty()) {
            notifyState("error", 0, "下载地址为空");
            return;
        }
        try {
            validateHttpScheme(new URL(urlStr));
        } catch (Throwable t) {
            notifyState("error", 0, t.getMessage() != null ? t.getMessage() : "不支持的下载地址协议");
            return;
        }
        final String wantSha = expectedSha256 != null ? expectedSha256.trim().toLowerCase(Locale.US) : "";
        if (!isValidSha256Hex(wantSha)) {
            notifyState("error", 0, "更新包缺少有效的 64 位 SHA-256 校验值，已拒绝安装");
            return;
        }
        if (!canInstallPackages(activity)) {
            notifyState("need_permission", 0, "请先在系统设置中允许「安装未知应用」，返回后重试");
            openUnknownSourcesSettings(activity);
            return;
        }
        if (!IN_FLIGHT.compareAndSet(false, true)) {
            notifyState("downloading", 0, "已有更新任务正在进行中");
            return;
        }

        final Context appCtx = activity.getApplicationContext();
        final String token = authToken != null ? authToken.trim() : "";

        Thread worker = new Thread(() -> {
            File apkFile = null;
            try {
                if (manifestJson != null && !manifestJson.isEmpty()) {
                    notifyState("verifying", 0, "正在校验发布中心 Ed25519 数字签名…");
                    verifyManifestSignatureOrThrow(manifestJson);
                }

                notifyState("downloading", 0, "正在连接发布中心…");
                File updateDir = new File(appCtx.getCacheDir(), "updates");
                if (!updateDir.exists()) {
                    //noinspection ResultOfMethodCallIgnored
                    updateDir.mkdirs();
                }
                apkFile = new File(updateDir, "pending-update.apk");
                if (apkFile.exists()) {
                    //noinspection ResultOfMethodCallIgnored
                    apkFile.delete();
                }

                HttpURLConnection conn = openWithRedirects(urlStr, token, 5);
                int code = conn.getResponseCode();
                if (code < 200 || code >= 300) {
                    conn.disconnect();
                    throw new IllegalStateException("下载失败 (HTTP " + code + ")");
                }
                long total = conn.getContentLengthLong();
                if (total <= 0 && expectedSizeBytes > 0) {
                    total = expectedSizeBytes;
                }
                MessageDigest md = MessageDigest.getInstance("SHA-256");
                long downloaded = 0L;
                long lastEmitMs = 0L;
                int lastPct = -1;

                try (InputStream in = conn.getInputStream();
                     FileOutputStream out = new FileOutputStream(apkFile)) {
                    byte[] buf = new byte[32 * 1024];
                    int n;
                    while ((n = in.read(buf)) > 0) {
                        out.write(buf, 0, n);
                        md.update(buf, 0, n);
                        downloaded += n;
                        long now = System.currentTimeMillis();
                        int pct = total > 0 ? (int) Math.min(99L, (downloaded * 100L) / total) : 0;
                        if (pct != lastPct && (now - lastEmitMs >= 150L || pct == 99)) {
                            lastPct = pct;
                            lastEmitMs = now;
                            notifyState("downloading", pct, "正在下载安装包…", downloaded, total);
                        }
                    }
                    out.flush();
                } finally {
                    conn.disconnect();
                }

                if (downloaded <= 0) {
                    throw new IllegalStateException("下载到的安装包为空");
                }
                if (expectedSizeBytes > 0 && downloaded != expectedSizeBytes) {
                    throw new SecurityException("安装包大小与签名清单不一致，已拒绝安装");
                }

                notifyState("verifying", 99, "正在校验 SHA-256 完整性…", downloaded, downloaded);
                String actualSha = bytesToHex(md.digest());
                if (!wantSha.equals(actualSha)) {
                    throw new SecurityException("安装包 SHA-256 校验失败，已拒绝安装");
                }

                notifyState("installing", 100, "校验通过，正在调起系统安装器…", downloaded, downloaded);
                commitPackageSession(appCtx, apkFile);
            } catch (Throwable t) {
                Log.e(TAG, "In-app update failed", t);
                notifyState("error", 0, t.getMessage() != null ? t.getMessage() : t.toString());
            } finally {
                // Always release IN_FLIGHT once commitPackageSession hands off (or fails) so
                // dismissing the OS install sheet or a BAL block never permanently locks updates.
                IN_FLIGHT.set(false);
                if (apkFile != null && apkFile.exists()) {
                    //noinspection ResultOfMethodCallIgnored
                    apkFile.delete();
                }
            }
        }, "mora-app-updater");
        worker.setDaemon(true);
        worker.start();
    }

    private static void verifyManifestSignatureOrThrow(String manifestJson) throws Exception {
        try {
            String rawReply = NativeBridge.verifyReleaseManifest(manifestJson);
            JSONObject reply = new JSONObject(rawReply != null ? rawReply : "{}");
            if (reply.optBoolean("ok", false)) {
                return;
            }
            throw new SecurityException(reply.optString("error", "更新清单 Ed25519 签名校验失败"));
        } catch (UnsatisfiedLinkError linkErr) {
            Log.w(TAG, "Native verifyReleaseManifest unavailable, trying Java Ed25519 fallback", linkErr);
            verifyManifestSignatureJavaFallback(manifestJson);
        }
    }

    private static void verifyManifestSignatureJavaFallback(String manifestJson) throws Exception {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            throw new SecurityException("当前原生库不支持 Ed25519 验签，请更新完整安装包");
        }
        JSONObject m = new JSONObject(manifestJson);
        String sigB64 = m.optString("signature", "").trim();
        if (sigB64.isEmpty()) {
            throw new SecurityException("更新清单缺少 Ed25519 数字签名，已拒绝安装");
        }
        String pinnedPk = PINNED_SIGNING_PUBKEY_B64 != null ? PINNED_SIGNING_PUBKEY_B64.trim() : "";
        if (pinnedPk.isEmpty()) {
            throw new SecurityException("未配置受信任的发布签名公钥（构建时请配置 releasesSigningPubkey），已拒绝安装");
        }
        String advertisedPk = m.optString("signing_pubkey", "").trim();
        if (!advertisedPk.isEmpty() && !advertisedPk.equals(pinnedPk)) {
            throw new SecurityException("更新中心签名公钥与内置受信任公钥不一致，已拒绝安装");
        }
        String app = m.optString("app", "").trim();
        if (app.isEmpty()) app = BuildConfig.RELEASES_APP_SLUG;
        String channel = m.optString("channel", "").trim();
        if (channel.isEmpty()) channel = "stable";
        int versionCode = m.optInt("version_code", 0);
        String versionName = m.optString("version_name", "").trim();
        String platform = m.optString("platform", "").trim();
        String sha256 = m.optString("sha256", "").trim().toLowerCase(Locale.US);
        long sizeBytes = m.optLong("size_bytes", 0L);

        String payload = "astmora-release-v1\n"
                + app + "\n"
                + channel + "\n"
                + versionCode + "\n"
                + versionName + "\n"
                + platform + "\n"
                + sha256 + "\n"
                + sizeBytes;

        byte[] rawPk = Base64.decode(pinnedPk, Base64.DEFAULT);
        if (rawPk.length != 32) {
            throw new SecurityException("内置签名公钥长度无效");
        }
        byte[] x509Pk = new byte[ED25519_X509_PREFIX.length + rawPk.length];
        System.arraycopy(ED25519_X509_PREFIX, 0, x509Pk, 0, ED25519_X509_PREFIX.length);
        System.arraycopy(rawPk, 0, x509Pk, ED25519_X509_PREFIX.length, rawPk.length);

        PublicKey pubKey = KeyFactory.getInstance("Ed25519").generatePublic(new X509EncodedKeySpec(x509Pk));
        byte[] sigBytes = Base64.decode(sigB64, Base64.DEFAULT);
        Signature verifier = Signature.getInstance("Ed25519");
        verifier.initVerify(pubKey);
        verifier.update(payload.getBytes(StandardCharsets.UTF_8));
        if (!verifier.verify(sigBytes)) {
            throw new SecurityException("更新包 Ed25519 数字签名校验失败，已中止安装");
        }
    }

    private static boolean isValidSha256Hex(String sha) {
        if (sha == null || sha.length() != 64) {
            return false;
        }
        for (int i = 0; i < 64; i++) {
            char c = sha.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
            if (!hex) {
                return false;
            }
        }
        return true;
    }

    private static void validateHttpScheme(URL url) {
        String proto = url.getProtocol();
        if (!"http".equalsIgnoreCase(proto) && !"https".equalsIgnoreCase(proto)) {
            throw new SecurityException("仅允许 http/https 下载协议，已拒绝: " + proto);
        }
    }

    private static boolean isSameOrigin(URL a, URL b) {
        if (a == null || b == null) return false;
        String pa = a.getProtocol();
        String pb = b.getProtocol();
        String ha = a.getHost();
        String hb = b.getHost();
        if (pa == null || pb == null || ha == null || hb == null) return false;
        int portA = a.getPort() != -1 ? a.getPort() : a.getDefaultPort();
        int portB = b.getPort() != -1 ? b.getPort() : b.getDefaultPort();
        return pa.equalsIgnoreCase(pb) && ha.equalsIgnoreCase(hb) && portA == portB;
    }

    private static HttpURLConnection openWithRedirects(String urlStr, String token, int maxRedirects) throws Exception {
        URL initialUrl = new URL(urlStr);
        validateHttpScheme(initialUrl);
        String current = initialUrl.toString();
        boolean allowAuth = !token.isEmpty();
        for (int i = 0; i <= maxRedirects; i++) {
            URL target = new URL(current);
            validateHttpScheme(target);
            HttpURLConnection conn = (HttpURLConnection) target.openConnection();
            conn.setInstanceFollowRedirects(false);
            conn.setConnectTimeout(15_000);
            conn.setReadTimeout(30_000);
            conn.setRequestProperty("User-Agent", "MoraLink-Android/" + BuildConfig.VERSION_NAME);
            if (allowAuth && isSameOrigin(initialUrl, target)) {
                conn.setRequestProperty("Authorization", "Bearer " + token);
            }
            int code = conn.getResponseCode();
            if (code == 301 || code == 302 || code == 303 || code == 307 || code == 308) {
                String loc = conn.getHeaderField("Location");
                conn.disconnect();
                if (loc == null || loc.isEmpty()) {
                    throw new IllegalStateException("重定向缺少 Location 头");
                }
                URL nextUrl = new URL(target, loc);
                validateHttpScheme(nextUrl);
                if (!isSameOrigin(initialUrl, nextUrl)) {
                    allowAuth = false;
                }
                current = nextUrl.toString();
                continue;
            }
            return conn;
        }
        throw new IllegalStateException("下载重定向次数过多");
    }

    private static void commitPackageSession(Context ctx, File apkFile) throws Exception {
        PackageInstaller installer = ctx.getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setSize(apkFile.length());
        params.setAppPackageName(ctx.getPackageName());
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
        }

        int sessionId = installer.createSession(params);
        try (PackageInstaller.Session session = installer.openSession(sessionId)) {
            try (InputStream in = new FileInputStream(apkFile);
                 OutputStream out = session.openWrite("base.apk", 0, apkFile.length())) {
                byte[] buf = new byte[64 * 1024];
                int n;
                while ((n = in.read(buf)) > 0) {
                    out.write(buf, 0, n);
                }
                session.fsync(out);
            }
            Intent callbackIntent = new Intent(ctx, UpdateInstallReceiver.class);
            int flags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                flags |= PendingIntent.FLAG_MUTABLE;
            }
            PendingIntent pi = PendingIntent.getBroadcast(ctx, sessionId, callbackIntent, flags);
            session.commit(pi.getIntentSender());
        } catch (Throwable t) {
            try {
                installer.abandonSession(sessionId);
            } catch (Throwable ignored) {}
            throw t;
        }
    }

    private static String bytesToHex(byte[] bytes) {
        StringBuilder sb = new StringBuilder(bytes.length * 2);
        for (byte b : bytes) {
            sb.append(String.format(Locale.US, "%02x", b & 0xff));
        }
        return sb.toString();
    }
}
