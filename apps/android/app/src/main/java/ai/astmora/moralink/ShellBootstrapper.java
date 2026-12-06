package ai.astmora.moralink;

import android.content.Context;
import android.content.pm.PackageManager;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.util.Log;
import java.io.File;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import moe.shizuku.server.IRemoteProcess;
import moe.shizuku.server.IShizukuService;
import org.json.JSONObject;
import rikka.shizuku.Shizuku;

/**
 * 免电脑自动拉起 `ShellHostMain`（UID 2000 无感免录屏 + 平行虚拟屏引擎）：
 * 1. 优先通过 Shizuku（免 Root，支持无线调试授权，适配未 Root 手机）；
 * 2. 其次通过 Root `su` 降权至 UID 2000（完整 shell 附加组 `inet/input/sdcard_rw`），适配 APatch/Magisk/KernelSU；
 * 3. 提供实时 127.0.0.1:46556 探活，避免 APK 进程误判特权引擎状态。
 */
final class ShellBootstrapper {
    private static final String TAG = "MoraShellBoot";
    static final int SHELL_LOOPBACK_PORT = 46556;
    private static final int REQ_SHIZUKU_PERMISSION = 4201;
    private static final long STATUS_CACHE_TTL_MS = 1200L;
    private static final long AUTO_RETRY_COOLDOWN_MS = 15_000L;
    private static final long ROOT_DENIED_COOLDOWN_MS = 120_000L;

    private static final Object BOOT_LOCK = new Object();
    private static final AtomicBoolean LISTENERS_READY = new AtomicBoolean(false);
    private static final AtomicBoolean AUTO_RUNNING = new AtomicBoolean(false);
    private static final Handler MAIN_HANDLER = new Handler(Looper.getMainLooper());

    private static volatile Context savedAppContext = null;
    private static volatile long lastCheckMs = 0L;
    private static volatile boolean cachedRunning = false;
    private static volatile long lastAutoAttemptMs = 0L;
    private static volatile long lastRootDeniedMs = 0L;
    private static volatile String lastMethod = "";
    private static volatile String lastError = "";

    private ShellBootstrapper() {}

    static void initListeners(Context context) {
        if (context == null) {
            return;
        }
        Context appCtx = context.getApplicationContext();
        savedAppContext = appCtx;
        if (!LISTENERS_READY.compareAndSet(false, true)) {
            return;
        }
        try {
            Shizuku.addBinderReceivedListenerSticky(() -> {
                if ("console".equals(BuildConfig.ASTMORA_MODE)) {
                    return;
                }
                if (isShizukuGranted()) {
                    tryAutoStartAsync(appCtx, "shizuku_binder", true);
                }
            });
            Shizuku.addRequestPermissionResultListener((requestCode, grantResult) -> {
                if (requestCode == REQ_SHIZUKU_PERMISSION
                        && grantResult == PackageManager.PERMISSION_GRANTED) {
                    tryAutoStartAsync(appCtx, "shizuku_granted", true);
                }
            });
        } catch (Throwable t) {
            Log.w(TAG, "Register Shizuku listeners skipped: " + t.getMessage());
        }
    }

    static boolean isShellRunning() {
        boolean alive = probeShellPort(160);
        cachedRunning = alive;
        lastCheckMs = System.currentTimeMillis();
        HostRuntime.markShellEngineDetected(alive);
        return alive;
    }

    static boolean isShellRunningCached() {
        long now = System.currentTimeMillis();
        if ((now - lastCheckMs) < STATUS_CACHE_TTL_MS) {
            return cachedRunning;
        }
        return isShellRunning();
    }

    static boolean isShizukuAvailable() {
        try {
            return Shizuku.pingBinder();
        } catch (Throwable ignored) {
            return false;
        }
    }

    static boolean isShizukuGranted() {
        try {
            if (!Shizuku.pingBinder() || Shizuku.isPreV11()) {
                return false;
            }
            return Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED;
        } catch (Throwable ignored) {
            return false;
        }
    }

    static boolean isRootBinaryDetected() {
        return findSuBinary() != null;
    }

    static String getLastMethod() {
        return lastMethod;
    }

    static String getLastError() {
        return lastError;
    }

    static void tryAutoStartAsync(Context context, String reason) {
        tryAutoStartAsync(context, reason, false);
    }

    static void tryAutoStartAsync(Context context, String reason, boolean force) {
        if (context == null || "console".equals(BuildConfig.ASTMORA_MODE)) {
            return;
        }
        Context appCtx = context.getApplicationContext();
        initListeners(appCtx);
        long now = System.currentTimeMillis();
        if (!force && (now - lastAutoAttemptMs) < AUTO_RETRY_COOLDOWN_MS) {
            return;
        }
        if (!AUTO_RUNNING.compareAndSet(false, true)) {
            return;
        }
        lastAutoAttemptMs = now;
        Thread t = new Thread(() -> {
            try {
                if (isShellRunning()) {
                    return;
                }
                if (!isShizukuGranted() && !isRootBinaryDetected()) {
                    return;
                }
                Log.i(TAG, "Auto-boosting ShellHostMain (reason=" + reason + ")");
                ensureStartedBlocking(appCtx, false, 2600L);
            } catch (Throwable err) {
                Log.w(TAG, "Auto-boost failed (" + reason + "): " + err.getMessage());
            } finally {
                AUTO_RUNNING.set(false);
            }
        }, "moralink-shell-boot");
        t.setDaemon(true);
        t.start();
    }

    static JSONObject ensureStartedBlocking(
            Context context, boolean allowInteractivePrompt, long waitMs) {
        JSONObject out = new JSONObject();
        try {
            if (context == null) {
                out.put("ok", false);
                out.put("running", false);
                out.put("error", "missing_context");
                return out;
            }
            Context appCtx = context.getApplicationContext();
            initListeners(appCtx);

            synchronized (BOOT_LOCK) {
                boolean shizukuAvail = isShizukuAvailable();
                boolean shizukuGranted = isShizukuGranted();
                boolean rootAvail = isRootBinaryDetected();

                if (isShellRunning()) {
                    lastError = "";
                    if (lastMethod.isEmpty()) {
                        lastMethod = "running";
                    }
                    out.put("ok", true);
                    out.put("running", true);
                    out.put("method", lastMethod);
                    out.put("shizuku_available", shizukuAvail);
                    out.put("shizuku_granted", shizukuGranted);
                    out.put("root_detected", rootAvail);
                    out.put("message", "Shell 免弹窗特权引擎已在运行中");
                    return out;
                }

                String apkPath = resolveApkPath(appCtx);
                String pkg = appCtx.getPackageName();
                if (apkPath == null || apkPath.isEmpty()) {
                    lastError = "无法获取当前 APK 路径";
                    out.put("ok", false);
                    out.put("running", false);
                    out.put("error", lastError);
                    return out;
                }

                String attemptErr = "";

                // 1) Shizuku (non-root friendly; runs as UID 2000 shell or UID 0 root)
                if (shizukuAvail && shizukuGranted) {
                    String err = launchViaShizuku(pkg, apkPath);
                    if (err == null && waitForShellReady(waitMs)) {
                        lastMethod = "shizuku";
                        lastError = "";
                        out.put("ok", true);
                        out.put("running", true);
                        out.put("method", "shizuku");
                        out.put("shizuku_available", true);
                        out.put("shizuku_granted", true);
                        out.put("root_detected", rootAvail);
                        out.put("message", "已通过 Shizuku 启动免弹窗特权引擎");
                        return out;
                    }
                    attemptErr = err != null ? ("Shizuku: " + err) : "Shizuku 启动超时";
                }

                // 2) Root `su` -> drop cleanly to UID 2000 with shell supplementary groups
                long now = System.currentTimeMillis();
                boolean rootAllowedNow = rootAvail
                        && (allowInteractivePrompt || (now - lastRootDeniedMs) >= ROOT_DENIED_COOLDOWN_MS);
                if (rootAllowedNow) {
                    String err = launchViaRoot(pkg, apkPath);
                    if (err == null && waitForShellReady(waitMs)) {
                        lastMethod = "root";
                        lastError = "";
                        out.put("ok", true);
                        out.put("running", true);
                        out.put("method", "root");
                        out.put("shizuku_available", shizukuAvail);
                        out.put("shizuku_granted", shizukuGranted);
                        out.put("root_detected", true);
                        out.put("message", "已通过 Root 自动降权 UID 2000 启动免弹窗特权引擎");
                        return out;
                    }
                    if (err != null) {
                        if (err.contains("拒绝") || err.contains("denied") || err.contains("exit=")) {
                            lastRootDeniedMs = System.currentTimeMillis();
                        }
                        attemptErr = attemptErr.isEmpty() ? ("Root: " + err) : (attemptErr + "；Root: " + err);
                    } else {
                        attemptErr = attemptErr.isEmpty() ? "Root 启动超时" : (attemptErr + "；Root 启动超时");
                    }
                }

                // 3) If Shizuku is running on device and user explicitly tapped boost, prompt for Shizuku permission
                if (allowInteractivePrompt && shizukuAvail && !shizukuGranted) {
                    try {
                        if (!Shizuku.isPreV11()) {
                            MAIN_HANDLER.post(() -> {
                                try {
                                    Shizuku.requestPermission(REQ_SHIZUKU_PERMISSION);
                                } catch (Throwable ignored) {
                                }
                            });
                            out.put("ok", false);
                            out.put("running", false);
                            out.put("permission_requested", true);
                            out.put("shizuku_available", true);
                            out.put("shizuku_granted", false);
                            out.put("root_detected", rootAvail);
                            out.put("message", "已发起 Shizuku 授权请求，请在弹窗中允许后自动拉起特权引擎");
                            return out;
                        }
                    } catch (Throwable t) {
                        attemptErr = "请求 Shizuku 授权失败: " + t.getMessage();
                    }
                }

                String finalErr = attemptErr.isEmpty()
                        ? "未检测到已授权的 Shizuku 或 Root；请安装并授权 Shizuku，或在 APatch/Magisk 中授予 MoraLink Root 权限，或由电脑端 ADB 自动唤醒"
                        : attemptErr;
                lastError = finalErr;
                out.put("ok", false);
                out.put("running", false);
                out.put("shizuku_available", shizukuAvail);
                out.put("shizuku_granted", shizukuGranted);
                out.put("root_detected", rootAvail);
                out.put("error", finalErr);
                return out;
            }
        } catch (Throwable t) {
            try {
                out.put("ok", false);
                out.put("running", false);
                out.put("error", t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName());
            } catch (Throwable ignored) {
            }
            return out;
        }
    }

    private static String resolveApkPath(Context ctx) {
        try {
            String src = ctx.getApplicationInfo().sourceDir;
            if (src != null && !src.trim().isEmpty()) {
                return src.trim();
            }
        } catch (Throwable ignored) {
        }
        return "";
    }

    private static String shellSingleQuote(String s) {
        return "'" + s.replace("'", "'\"'\"'") + "'";
    }

    private static String buildLaunchScript(
            String pkg, String apkPath, boolean dropToShellUid, String suBin) {
        String qPkg = shellSingleQuote(pkg);
        String qApk = shellSingleQuote(apkPath);
        String coreCmd = "CLASSPATH=" + qApk
                + " setsid /system/bin/app_process64 /system/bin --nice-name=moralink_shell"
                + " ai.astmora.moralink.ShellHostMain </dev/null >/data/local/tmp/moralink-shell.log 2>&1 &";
        StringBuilder sb = new StringBuilder();
        sb.append("cmd deviceidle whitelist +").append(qPkg).append(" >/dev/null 2>&1 || true\n");
        sb.append("cmd activity stop-service ").append(qPkg).append("/.HostForegroundService >/dev/null 2>&1 || true\n");
        if (dropToShellUid) {
            String qCore = shellSingleQuote(coreCmd);
            String qSu = (suBin != null && !suBin.isEmpty()) ? shellSingleQuote(suBin) : "su";
            // APatch / Magisk / KernelSU compatible UID 2000 + shell supplementary groups drop.
            sb.append("if [ \"$(id -u)\" = \"0\" ]; then\n");
            sb.append("  ").append(qSu)
                    .append(" -g 2000 -G 1004 -G 1007 -G 1011 -G 1015 -G 1028 -G 3003 -G 3006 2000 -c ")
                    .append(qCore).append(" >/dev/null 2>&1 \\\n");
            sb.append("  || ").append(qSu).append(" 2000 -c ").append(qCore).append(" >/dev/null 2>&1 \\\n");
            sb.append("  || sh -c ").append(qCore).append("\n");
            sb.append("else\n");
            sb.append("  sh -c ").append(qCore).append("\n");
            sb.append("fi\n");
        } else {
            sb.append(coreCmd).append("\n");
        }
        return sb.toString();
    }

    private static String launchViaShizuku(String pkg, String apkPath) {
        IRemoteProcess proc = null;
        try {
            IBinder binder = Shizuku.getBinder();
            if (binder == null || !binder.pingBinder()) {
                return "Shizuku Binder 不可用";
            }
            IShizukuService svc = IShizukuService.Stub.asInterface(binder);
            if (svc == null) {
                return "无法绑定 IShizukuService";
            }
            boolean isRootUid = false;
            try {
                isRootUid = svc.getUid() == 0;
            } catch (Throwable ignored) {
            }
            String script = buildLaunchScript(pkg, apkPath, isRootUid, findSuBinary());
            proc = svc.newProcess(new String[] { "/system/bin/sh", "-c", script }, null, null);
            if (proc == null) {
                return "Shizuku.newProcess 返回空";
            }
            try {
                proc.waitFor();
            } catch (Throwable ignored) {
            }
            return null;
        } catch (Throwable t) {
            return t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
        } finally {
            if (proc != null) {
                try {
                    proc.destroy();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private static String launchViaRoot(String pkg, String apkPath) {
        String suBin = findSuBinary();
        if (suBin == null) {
            return "未找到 su";
        }
        Process proc = null;
        try {
            ProcessBuilder pb = new ProcessBuilder(suBin);
            pb.redirectErrorStream(true);
            proc = pb.start();
            String script = "if [ \"$(id -u)\" != \"0\" ]; then exit 13; fi\n"
                    + buildLaunchScript(pkg, apkPath, true, suBin)
                    + "exit 0\n";
            try (OutputStream os = proc.getOutputStream()) {
                os.write(script.getBytes(StandardCharsets.UTF_8));
                os.flush();
            }
            boolean finished = proc.waitFor(5, TimeUnit.SECONDS);
            if (!finished) {
                proc.destroyForcibly();
                return "su 执行超时（可能等待授权弹窗）";
            }
            int code = proc.exitValue();
            if (code != 0) {
                return "Root 未授权或执行失败 (exit=" + code + ")";
            }
            return null;
        } catch (Throwable t) {
            return t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
        } finally {
            if (proc != null) {
                try {
                    proc.destroy();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private static String findSuBinary() {
        String[] candidates = {
            "/system/bin/su",
            "/system/xbin/su",
            "/sbin/su",
            "/data/adb/ap/bin/su",
            "/data/adb/ksu/bin/su",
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

    private static boolean waitForShellReady(long maxWaitMs) {
        long deadline = System.currentTimeMillis() + Math.max(800L, maxWaitMs);
        while (System.currentTimeMillis() < deadline) {
            if (isShellRunning()) {
                return true;
            }
            try {
                Thread.sleep(150L);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            }
        }
        return isShellRunning();
    }

    private static boolean probeShellPort(int timeoutMs) {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", SHELL_LOOPBACK_PORT), timeoutMs);
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }
}
