package ai.astmora.moralink;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.security.KeyChain;
import android.util.Base64;
import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.cert.CertificateFactory;
import java.util.Enumeration;
import java.util.Locale;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;
import org.json.JSONObject;

/**
 * Android HTTPS capture CA helper:
 * 1. Non-root user CA installation via Android KeyChain intent
 * 2. Root module-less system CA injection (tmpfs + bind mount + APEX Conscrypt nsenter for Android 7-15+)
 */
final class AndroidCertHelper {
    private static final Pattern HASH_PATTERN = Pattern.compile("^[0-9a-fA-F]{8}$");
    private static final String TMP_CACERTS_DIR = "/data/local/tmp/moralink-cacerts";
    private static final String SYSTEM_CACERTS_DIR = "/system/etc/security/cacerts";
    private static final String APEX_CACERTS_DIR = "/apex/com.android.conscrypt/cacerts";

    private AndroidCertHelper() {}

    private static String sanitizeHash(String raw) {
        if (raw == null) {
            return null;
        }
        String trimmed = raw.trim().toLowerCase(Locale.ROOT);
        return HASH_PATTERN.matcher(trimmed).matches() ? trimmed : null;
    }

    static String getCertStatusJson(Context ctx, String subjectHashOld) {
        JSONObject out = new JSONObject();
        try {
            String hash = sanitizeHash(subjectHashOld);
            String filename = hash != null ? (hash + ".0") : "";
            boolean userInstalled = false;
            boolean systemInstalled = false;

            if (!filename.isEmpty()) {
                try {
                    KeyStore ks = KeyStore.getInstance("AndroidCAStore");
                    ks.load(null, null);
                    Enumeration<String> aliases = ks.aliases();
                    while (aliases.hasMoreElements()) {
                        String alias = aliases.nextElement();
                        if (alias == null) {
                            continue;
                        }
                        if (alias.equalsIgnoreCase("user:" + filename)
                                || alias.toLowerCase(Locale.ROOT).endsWith(":" + filename)
                                        && alias.startsWith("user:")) {
                            userInstalled = true;
                        }
                        if (alias.equalsIgnoreCase("system:" + filename)) {
                            systemInstalled = true;
                        }
                    }
                } catch (Throwable ignored) {
                }

                if (!systemInstalled) {
                    if (new File(APEX_CACERTS_DIR, filename).exists()
                            || new File(SYSTEM_CACERTS_DIR, filename).exists()) {
                        systemInstalled = true;
                    }
                }
                if (!userInstalled) {
                    if (new File("/data/misc/user/0/cacerts-added", filename).exists()) {
                        userInstalled = true;
                    }
                }
            }

            boolean apexPresent = new File(APEX_CACERTS_DIR).isDirectory();
            boolean rootDetected = findSuBinary() != null;
            boolean shizukuAvail = ShellBootstrapper.isShizukuAvailable();

            out.put("ok", true);
            out.put("sdk", Build.VERSION.SDK_INT);
            out.put("hash", hash != null ? hash : "");
            out.put("android_filename", filename);
            out.put("user_installed", userInstalled);
            out.put("system_installed", systemInstalled);
            out.put("apex_conscrypt_present", apexPresent);
            out.put("root_detected", rootDetected);
            out.put("shizuku_available", shizukuAvail);
        } catch (Throwable t) {
            try {
                out.put("ok", false);
                out.put("error", t.getMessage() != null ? t.getMessage() : "status_error");
            } catch (Throwable ignored) {
            }
        }
        return out.toString();
    }

    static String installUserCaCert(Activity activity, String pemContent, String displayName) {
        JSONObject out = new JSONObject();
        try {
            if (activity == null) {
                out.put("ok", false);
                out.put("error", "missing_activity");
                return out.toString();
            }
            byte[] der = decodePemCertToDer(pemContent);
            Intent intent = KeyChain.createInstallIntent();
            intent.putExtra(KeyChain.EXTRA_CERTIFICATE, der);
            intent.putExtra(
                    KeyChain.EXTRA_NAME,
                    (displayName != null && !displayName.trim().isEmpty())
                            ? displayName.trim()
                            : "MoraLink Capture CA");
            activity.startActivity(intent);
            out.put("ok", true);
            out.put("message", "已打开系统证书安装界面，请按提示完成验证并安装（用于 VPN 和应用信任）");
        } catch (Throwable t) {
            try {
                out.put("ok", false);
                out.put("error", t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName());
            } catch (Throwable ignored) {
            }
        }
        return out.toString();
    }

    static String injectSystemCaViaRoot(Context ctx, String pemContent, String subjectHashOld) {
        JSONObject out = new JSONObject();
        File tempFile = null;
        try {
            String hash = sanitizeHash(subjectHashOld);
            if (hash == null) {
                out.put("ok", false);
                out.put("error", "非法的证书 hash 格式");
                return out.toString();
            }
            String suBin = findSuBinary();
            if (suBin == null) {
                out.put("ok", false);
                out.put("error", "未检测到 Root su，请使用免 Root 用户证书或 LSPatch 方案");
                return out.toString();
            }

            // Validate certificate before writing to disk.
            byte[] der = decodePemCertToDer(pemContent);
            CertificateFactory cf = CertificateFactory.getInstance("X.509");
            cf.generateCertificate(new ByteArrayInputStream(der));

            File cacheDir = ctx.getCacheDir();
            tempFile = new File(cacheDir, "moralink-ca-" + hash + ".0");
            try (FileOutputStream fos = new FileOutputStream(tempFile)) {
                fos.write(pemContent.getBytes(StandardCharsets.UTF_8));
            }
            //noinspection ResultOfMethodCallIgnored
            tempFile.setReadable(true, false);

            String srcPath = shellSingleQuote(tempFile.getAbsolutePath());
            String certName = hash + ".0";
            StringBuilder sb = new StringBuilder();
            sb.append("set -e\n");
            sb.append("if [ \"$(id -u)\" != \"0\" ]; then echo 'NOT_ROOT'; exit 13; fi\n");
            sb.append("TMP_DIR=").append(shellSingleQuote(TMP_CACERTS_DIR)).append("\n");
            sb.append("mkdir -p \"$TMP_DIR\"\n");
            sb.append("if ! grep -q \" $TMP_DIR tmpfs \" /proc/mounts 2>/dev/null; then\n");
            sb.append("  mount -t tmpfs tmpfs \"$TMP_DIR\"\n");
            sb.append("fi\n");
            sb.append("if [ -d ").append(APEX_CACERTS_DIR).append(" ]; then\n");
            sb.append("  cp -f ").append(APEX_CACERTS_DIR).append("/* \"$TMP_DIR/\" 2>/dev/null || true\n");
            sb.append("else\n");
            sb.append("  cp -f ").append(SYSTEM_CACERTS_DIR).append("/* \"$TMP_DIR/\" 2>/dev/null || true\n");
            sb.append("fi\n");
            sb.append("cp -f ").append(srcPath).append(" \"$TMP_DIR/").append(certName).append("\"\n");
            sb.append("chown 0:0 \"$TMP_DIR\" \"$TMP_DIR\"/* 2>/dev/null || true\n");
            sb.append("chmod 0755 \"$TMP_DIR\"\n");
            sb.append("chmod 0644 \"$TMP_DIR\"/* 2>/dev/null || true\n");
            sb.append("chcon u:object_r:system_file:s0 \"$TMP_DIR\" \"$TMP_DIR\"/* 2>/dev/null || true\n");
            sb.append("if ! grep -q \" ").append(SYSTEM_CACERTS_DIR).append(" tmpfs \" /proc/mounts 2>/dev/null; then\n");
            sb.append("  mount --bind \"$TMP_DIR\" ").append(SYSTEM_CACERTS_DIR).append("\n");
            sb.append("fi\n");
            sb.append("APEX_INJECTED=0\n");
            sb.append("if [ -d ").append(APEX_CACERTS_DIR).append(" ]; then\n");
            sb.append("  if ! grep -q \" ").append(APEX_CACERTS_DIR).append(" tmpfs \" /proc/mounts 2>/dev/null; then\n");
            sb.append("    mount --bind \"$TMP_DIR\" ").append(APEX_CACERTS_DIR).append(" 2>/dev/null || true\n");
            sb.append("  fi\n");
            sb.append("  NSENTER=\"\"\n");
            sb.append("  if command -v nsenter >/dev/null 2>&1; then\n");
            sb.append("    NSENTER=\"nsenter\"\n");
            sb.append("  elif command -v toybox >/dev/null 2>&1 && toybox nsenter --help >/dev/null 2>&1; then\n");
            sb.append("    NSENTER=\"toybox nsenter\"\n");
            sb.append("  elif command -v busybox >/dev/null 2>&1 && busybox nsenter --help >/dev/null 2>&1; then\n");
            sb.append("    NSENTER=\"busybox nsenter\"\n");
            sb.append("  fi\n");
            sb.append("  if [ -n \"$NSENTER\" ]; then\n");
            sb.append("    PIDS=\"$(pidof zygote zygote64 system_server 2>/dev/null || true)\"\n");
            sb.append("    for p in $PIDS; do\n");
            sb.append("      if [ -e \"/proc/$p/ns/mnt\" ] && ! grep -q \" ").append(APEX_CACERTS_DIR).append(" tmpfs \" \"/proc/$p/mounts\" 2>/dev/null; then\n");
            sb.append("        $NSENTER --mount=\"/proc/$p/ns/mnt\" -- mount --bind \"$TMP_DIR\" ").append(APEX_CACERTS_DIR).append(" 2>/dev/null && APEX_INJECTED=$((APEX_INJECTED+1)) || true\n");
            sb.append("      fi\n");
            sb.append("    done\n");
            sb.append("  fi\n");
            sb.append("fi\n");
            sb.append("echo \"OK_INJECTED:$APEX_INJECTED\"\n");

            ExecResult res = runRootScript(suBin, sb.toString());
            if (res.exitCode == 0) {
                out.put("ok", true);
                out.put("hash", hash);
                out.put("android_filename", certName);
                out.put("detail", res.output.trim());
                out.put("message", "已无模块注入系统信任根证书（tmpfs + bind mount），重启被抓包 App 后立即生效，设备重启后自动还原");
            } else {
                out.put("ok", false);
                out.put("error", "Root 注入失败 (exit=" + res.exitCode + "): " + res.output.trim());
            }
        } catch (Throwable t) {
            try {
                out.put("ok", false);
                out.put("error", t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName());
            } catch (Throwable ignored) {
            }
        } finally {
            if (tempFile != null && tempFile.exists()) {
                //noinspection ResultOfMethodCallIgnored
                tempFile.delete();
            }
        }
        return out.toString();
    }

    static String removeSystemCaViaRoot(String subjectHashOld) {
        JSONObject out = new JSONObject();
        try {
            String hash = sanitizeHash(subjectHashOld);
            if (hash == null) {
                out.put("ok", false);
                out.put("error", "非法的证书 hash 格式");
                return out.toString();
            }
            String suBin = findSuBinary();
            if (suBin == null) {
                out.put("ok", false);
                out.put("error", "未检测到 Root su");
                return out.toString();
            }
            String certName = hash + ".0";
            StringBuilder sb = new StringBuilder();
            sb.append("TMP_DIR=").append(shellSingleQuote(TMP_CACERTS_DIR)).append("\n");
            sb.append("rm -f \"$TMP_DIR/").append(certName).append("\" 2>/dev/null || true\n");
            sb.append("NSENTER=\"\"\n");
            sb.append("if command -v nsenter >/dev/null 2>&1; then\n");
            sb.append("  NSENTER=\"nsenter\"\n");
            sb.append("elif command -v toybox >/dev/null 2>&1 && toybox nsenter --help >/dev/null 2>&1; then\n");
            sb.append("  NSENTER=\"toybox nsenter\"\n");
            sb.append("elif command -v busybox >/dev/null 2>&1 && busybox nsenter --help >/dev/null 2>&1; then\n");
            sb.append("  NSENTER=\"busybox nsenter\"\n");
            sb.append("fi\n");
            sb.append("if [ -n \"$NSENTER\" ]; then\n");
            sb.append("  for p in $(pidof zygote zygote64 system_server 2>/dev/null || true); do\n");
            sb.append("    if grep -q \" ").append(APEX_CACERTS_DIR).append(" tmpfs \" \"/proc/$p/mounts\" 2>/dev/null; then\n");
            sb.append("      $NSENTER --mount=\"/proc/$p/ns/mnt\" -- umount -l ").append(APEX_CACERTS_DIR).append(" 2>/dev/null || true\n");
            sb.append("    fi\n");
            sb.append("  done\n");
            sb.append("fi\n");
            sb.append("if grep -q \" ").append(APEX_CACERTS_DIR).append(" tmpfs \" /proc/mounts 2>/dev/null; then\n");
            sb.append("  umount -l ").append(APEX_CACERTS_DIR).append(" 2>/dev/null || true\n");
            sb.append("fi\n");
            sb.append("if grep -q \" ").append(SYSTEM_CACERTS_DIR).append(" tmpfs \" /proc/mounts 2>/dev/null; then\n");
            sb.append("  umount -l ").append(SYSTEM_CACERTS_DIR).append(" 2>/dev/null || true\n");
            sb.append("fi\n");
            sb.append("if grep -q \" $TMP_DIR tmpfs \" /proc/mounts 2>/dev/null; then\n");
            sb.append("  umount -l \"$TMP_DIR\" 2>/dev/null || true\n");
            sb.append("fi\n");
            sb.append("rmdir \"$TMP_DIR\" 2>/dev/null || true\n");
            sb.append("exit 0\n");

            ExecResult res = runRootScript(suBin, sb.toString());
            if (res.exitCode == 0) {
                out.put("ok", true);
                out.put("message", "已卸载系统证书临时挂载并还原系统信任库");
            } else {
                out.put("ok", false);
                out.put("error", "卸载失败 (exit=" + res.exitCode + "): " + res.output.trim());
            }
        } catch (Throwable t) {
            try {
                out.put("ok", false);
                out.put("error", t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName());
            } catch (Throwable ignored) {
            }
        }
        return out.toString();
    }

    private static byte[] decodePemCertToDer(String pemContent) {
        if (pemContent == null || pemContent.trim().isEmpty()) {
            throw new IllegalArgumentException("证书内容为空");
        }
        String cleaned = pemContent
                .replace("-----BEGIN CERTIFICATE-----", "")
                .replace("-----END CERTIFICATE-----", "")
                .replaceAll("\\s+", "");
        byte[] der = Base64.decode(cleaned, Base64.DEFAULT);
        if (der == null || der.length == 0) {
            throw new IllegalArgumentException("证书 Base64 解码失败");
        }
        return der;
    }

    private static String findSuBinary() {
        String[] candidates = {
            "/system/bin/su",
            "/system/xbin/su",
            "/sbin/su",
            "/debug_ramdisk/su",
            "/data/adb/ksu/bin/su",
            "/data/adb/ap/bin/su",
            "/vendor/bin/su",
            "/su/bin/su"
        };
        for (String path : candidates) {
            try {
                File f = new File(path);
                if (f.exists() && f.canExecute()) {
                    return path;
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static String shellSingleQuote(String value) {
        return "'" + value.replace("'", "'\"'\"'") + "'";
    }

    private static final class ExecResult {
        final int exitCode;
        final String output;

        ExecResult(int exitCode, String output) {
            this.exitCode = exitCode;
            this.output = output;
        }
    }

    private static ExecResult runRootScript(String suBin, String script) throws Exception {
        Process proc = null;
        try {
            ProcessBuilder pb = new ProcessBuilder(suBin);
            pb.redirectErrorStream(true);
            proc = pb.start();
            try (OutputStream os = proc.getOutputStream()) {
                os.write(script.getBytes(StandardCharsets.UTF_8));
                os.flush();
            }
            StringBuilder out = new StringBuilder();
            try (InputStream is = proc.getInputStream()) {
                byte[] buf = new byte[1024];
                int n;
                while ((n = is.read(buf)) != -1) {
                    out.append(new String(buf, 0, n, StandardCharsets.UTF_8));
                    if (out.length() > 8192) {
                        break;
                    }
                }
            }
            boolean finished = proc.waitFor(10, TimeUnit.SECONDS);
            if (!finished) {
                proc.destroyForcibly();
                return new ExecResult(-1, "su timeout");
            }
            return new ExecResult(proc.exitValue(), out.toString());
        } finally {
            if (proc != null) {
                try {
                    proc.destroy();
                } catch (Throwable ignored) {
                }
            }
        }
    }
}
