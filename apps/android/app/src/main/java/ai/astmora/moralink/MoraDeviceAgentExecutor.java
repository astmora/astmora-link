package ai.astmora.moralink;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraManager;
import android.media.AudioManager;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.AlarmClock;
import android.provider.Settings;
import android.util.Base64;
import android.util.Log;
import android.view.Display;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.Calendar;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * 统一设备语义与系统能力执行器（运行在 MoraLink APK 进程内）：
 * - 语义感知：无障碍 UI 树（支持虚拟屏 displayId）、端侧 ML Kit OCR 与可点击节点空间对齐、多步 ui.steps；
 * - 混合执行：优先通过 `moralink.shell.host`（UID 2000）使用免 Root TRUSTED 虚拟屏与原生 InputManager 注入，
 *   无特权进程时自动降级走 APK 内无障碍手势；
 * - 系统能力：设备状态、应用/URL 启动、剪贴板、音量、亮度、手电筒、闹钟/计时/提醒、通知推送。
 */
final class MoraDeviceAgentExecutor {
    private static final String TAG = "MoraDeviceAgent";
    private static final int SHELL_LOOPBACK_PORT = 46556;
    private static final String AGENT_NOTIF_CHANNEL = "moralink_agent_notify";
    private static final AtomicInteger NOTIF_SEQ = new AtomicInteger(6100);

    private final Context context;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());

    MoraDeviceAgentExecutor(Context context) {
        this.context = context.getApplicationContext();
        VirtualDisplayPipOverlay.setActionBridge(new VirtualDisplayPipOverlay.ActionBridge() {
            @Override
            public void onBringToMain(String pkg, int displayId) {
                try {
                    JSONObject req = new JSONObject();
                    req.put("cmd", "virtual.show");
                    JSONObject a = new JSONObject();
                    if (displayId > 0) a.put("displayId", displayId);
                    if (pkg != null && !pkg.isEmpty()) a.put("app", pkg);
                    req.put("arguments", a);
                    callShellRpc(req, 6000);
                } catch (Throwable ignored) {
                }
            }

            @Override
            public void onCloseVirtual(String pkg, int displayId) {
                try {
                    JSONObject req = new JSONObject();
                    req.put("cmd", "virtual.close");
                    JSONObject a = new JSONObject();
                    if (displayId > 0) a.put("displayId", displayId);
                    if (pkg != null && !pkg.isEmpty()) a.put("app", pkg);
                    req.put("arguments", a);
                    callShellRpc(req, 6000);
                } catch (Throwable ignored) {
                }
            }

            @Override
            public void onSendBackKey(int displayId) {
                try {
                    JSONObject req = new JSONObject();
                    req.put("cmd", "shell.input");
                    JSONObject a = new JSONObject();
                    a.put("operation", "back");
                    a.put("displayId", displayId);
                    req.put("arguments", a);
                    callShellRpc(req, 4000);
                } catch (Throwable ignored) {
                }
            }

            @Override
            public boolean isVirtualSessionAlive(int displayId) {
                return findVirtualSessionFromShell(displayId, "") != null;
            }

            @Override
            public boolean onCloseIfMainForeground(String pkg) {
                try {
                    JSONObject req = new JSONObject();
                    req.put("cmd", "virtual.close_if_main_foreground");
                    JSONObject a = new JSONObject();
                    a.put("pkg", pkg);
                    req.put("arguments", a);
                    JSONObject resp = callShellRpc(req, 3500);
                    return resp != null && resp.optBoolean("ok", false) && resp.optBoolean("closed", false);
                } catch (Throwable ignored) {
                    return false;
                }
            }

            @Override
            public int[] onResizeVirtual(int displayId, int width, int height) {
                try {
                    JSONObject req = new JSONObject();
                    req.put("cmd", "virtual.resize");
                    JSONObject a = new JSONObject();
                    a.put("displayId", displayId);
                    a.put("width", width);
                    a.put("height", height);
                    req.put("arguments", a);
                    JSONObject resp = callShellRpc(req, 4500);
                    if (resp != null && resp.optBoolean("ok", false)) {
                        int rw = resp.optInt("width", width);
                        int rh = resp.optInt("height", height);
                        return new int[] { rw, rh };
                    }
                } catch (Throwable ignored) {
                }
                return null;
            }

            @Override
            public boolean onSetVirtualMuted(String pkg, int displayId, boolean muted) {
                try {
                    JSONObject req = new JSONObject();
                    req.put("cmd", "virtual.mute");
                    JSONObject a = new JSONObject();
                    if (displayId > 0) a.put("displayId", displayId);
                    if (pkg != null && !pkg.isEmpty()) a.put("app", pkg);
                    a.put("muted", muted);
                    req.put("arguments", a);
                    JSONObject resp = callShellRpc(req, 4000);
                    return resp != null && resp.optBoolean("ok", false);
                } catch (Throwable ignored) {
                    return false;
                }
            }
        });
    }

    String executeJson(String reqJson) {
        try {
            JSONObject req = new JSONObject(reqJson);
            String cmd = req.optString("cmd", "").trim();
            JSONObject args = req.optJSONObject("arguments");
            if (args == null) {
                args = req;
            }
            JSONObject result = dispatch(cmd, args);
            if (!result.has("ok")) {
                result.put("ok", true);
            }
            return result.toString();
        } catch (Throwable t) {
            String msg = t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
            JSONObject err = new JSONObject();
            try {
                err.put("ok", false);
                err.put("error", msg);
            } catch (Throwable ignored) {
            }
            return err.toString();
        }
    }

    private JSONObject dispatch(String cmd, JSONObject args) throws Exception {
        switch (cmd) {
            case "device.status":
                return deviceStatus();
            case "shell.boost":
                return ShellBootstrapper.ensureStartedBlocking(context, false, 3200L);
            case "ui.snapshot":
                return uiSnapshot(args);
            case "ui.capture":
                return uiCapture(args);
            case "ui.screen":
                return uiScreen(args);
            case "ui.action":
                return uiAction(args);
            case "ui.steps":
                return uiSteps(args);
            case "virtual.pip":
                return virtualPip(args);
            case "virtual.resize":
                return virtualResize(args);
            case "virtual.mute":
                return virtualMute(args);
            case "headless.run": {
                JSONObject fwd = new JSONObject();
                fwd.put("cmd", "virtual.open");
                fwd.put("arguments", args);
                return requireShellRpc(fwd, 12_000);
            }
            case "headless.show": {
                JSONObject fwd = new JSONObject();
                fwd.put("cmd", "virtual.show");
                fwd.put("arguments", args);
                VirtualDisplayPipOverlay.hideIfDisplayMatches(args.optInt("displayId", -1));
                return requireShellRpc(fwd, 8_000);
            }
            case "headless.stop": {
                JSONObject fwd = new JSONObject();
                fwd.put("cmd", "virtual.close");
                JSONObject closeArgs = new JSONObject();
                closeArgs.put("app", args.optString("app", args.optString("package", "all")));
                fwd.put("arguments", closeArgs);
                VirtualDisplayPipOverlay.hideIfDisplayMatches(args.optInt("displayId", -1));
                return requireShellRpc(fwd, 8_000);
            }
            case "list_apps":
                return listAppsFallback();
            case "app.open":
                return openApp(args);
            case "url.open":
                return openUrl(args);
            case "clipboard.set":
                return setClipboard(args);
            case "clipboard.get":
                return getClipboard();
            case "volume.set":
                return setVolume(args);
            case "brightness.set":
                return setBrightness(args);
            case "torch.set":
                return setTorch(args);
            case "alarm.set":
                return setAlarm(args);
            case "timer.set":
                return setTimer(args);
            case "reminder.set":
                return setReminder(args);
            case "notification.post":
                return postNotification(args);
            default:
                return errObj("不支持的设备命令: " + cmd);
        }
    }

    private JSONObject deviceStatus() throws Exception {
        JSONObject status = new JSONObject();
        status.put("ok", true);
        status.put("manufacturer", Build.MANUFACTURER);
        status.put("model", Build.MODEL);
        status.put("androidVersion", Build.VERSION.RELEASE);
        status.put("sdk", Build.VERSION.SDK_INT);

        BatteryManager bm = context.getSystemService(BatteryManager.class);
        int battery = bm != null ? bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) : -1;
        Intent battIntent = context.registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
        if (battery <= 0 && battIntent != null) {
            battery = battIntent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
        }
        int plugged = battIntent == null ? 0 : battIntent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0);
        status.put("battery", battery);
        status.put("charging", plugged != 0);

        status.put("network", queryNetworkType());
        status.put("accessibilityConnected", MoraAccessibilityService.isConnected());
        status.put("overlayGranted", Settings.canDrawOverlays(context));
        status.put("allowAiAgent", MoraApplication.isAllowAiAgent(context));
        status.put("agentVirtualOnly", MoraApplication.isAgentVirtualOnly(context));
        status.put("shizukuAvailable", ShellBootstrapper.isShizukuAvailable());
        status.put("shizukuGranted", ShellBootstrapper.isShizukuGranted());
        status.put("rootDetected", ShellBootstrapper.isRootBinaryDetected());
        status.put("foregroundPackage", MoraAccessibilityService.currentForegroundPackage());

        try {
            PackageInfo pi = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            status.put("agentPackage", pi.packageName);
            status.put("agentVersion", pi.versionName);
        } catch (Throwable ignored) {
        }

        JSONObject shellStatus = callShellRpc(new JSONObject().put("cmd", "shell.status"), 3000);
        if (shellStatus != null && shellStatus.optBoolean("ok", false)) {
            status.put("shellPrivileged", true);
            status.put("screenBlanked", shellStatus.optBoolean("screenBlanked", false));
            status.put("interactive", shellStatus.optBoolean("interactive", true));
            if (shellStatus.has("display")) {
                status.put("display", shellStatus.optJSONObject("display"));
            }
            if (shellStatus.has("virtualDisplays")) {
                status.put("virtualDisplays", shellStatus.optJSONArray("virtualDisplays"));
            }
        } else {
            status.put("shellPrivileged", false);
            status.put("virtualDisplays", new JSONArray());
        }
        status.put("pip", VirtualDisplayPipOverlay.statusJson());
        return status;
    }

    private String queryNetworkType() {
        ConnectivityManager cm = context.getSystemService(ConnectivityManager.class);
        if (cm == null) {
            return "unknown";
        }
        Network net = cm.getActiveNetwork();
        NetworkCapabilities caps = net == null ? null : cm.getNetworkCapabilities(net);
        if (caps == null) {
            return "none";
        }
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) return "wifi";
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) return "cellular";
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) return "ethernet";
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) return "vpn";
        return "other";
    }

    private JSONObject uiSnapshot(JSONObject args) throws Exception {
        if (!MoraAccessibilityService.isConnected()) {
            return errObj("accessibility_disabled: 请在手机无障碍设置中启用 MoraLink 远端触控服务");
        }
        int displayId = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        VirtualDisplayPipOverlay.markAgentActivity(displayId);
        int limit = Math.max(10, Math.min(300, args.optInt("limit", 120)));
        return MoraAccessibilityService.snapshotDisplaySync(displayId, limit);
    }

    private JSONObject uiCapture(JSONObject args) throws Exception {
        int displayId = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        VirtualDisplayPipOverlay.markAgentActivity(displayId);
        int maxEdge = Math.max(240, Math.min(2400, args.optInt("maxLongEdge", 1080)));
        int quality = Math.max(20, Math.min(95, args.optInt("quality", 70)));
        boolean omitImage = args.optBoolean("omitImage", args.optBoolean("omit_image", false));

        final AtomicReference<JSONObject> snapRef = new AtomicReference<>(null);
        final CountDownLatch snapLatch = startParallelSnapshot(displayId, 120, snapRef);

        CaptureFrame frame = captureDisplayFrame(displayId, maxEdge, quality, !omitImage);
        awaitQuietly(snapLatch, 900L);
        if (frame == null) {
            return errObj("ui_capture_failed: 无法截取 displayId=" + displayId + " 画面");
        }
        try {
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("displayId", displayId);
            out.put("screenWidth", frame.screenW);
            out.put("screenHeight", frame.screenH);
            out.put("imageWidth", frame.imageW);
            out.put("imageHeight", frame.imageH);
            if (!omitImage && frame.jpegBase64 != null && !frame.jpegBase64.isEmpty()) {
                out.put("mime", "image/jpeg");
                out.put("imageBase64", frame.jpegBase64);
            }
            JSONObject snap = snapRef.get();
            if (snap != null && snap.optBoolean("ok", false)) {
                out.put("snapshotId", snap.optString("snapshotId", ""));
                out.put("foregroundPackage", snap.optString("foregroundPackage", ""));
                out.put("targets", snap.optJSONArray("targets"));
                out.put("targetCount", snap.optInt("targetCount", 0));
            }
            return out;
        } finally {
            if (frame.bitmap != null && !frame.bitmap.isRecycled()) {
                frame.bitmap.recycle();
            }
        }
    }

    private JSONObject uiScreen(JSONObject args) throws Exception {
        int displayId = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        VirtualDisplayPipOverlay.markAgentActivity(displayId);
        int lineLimit = Math.max(1, Math.min(300, args.optInt("lineLimit", 80)));
        int maxEdge = Math.max(240, Math.min(2000, args.optInt("maxLongEdge", 960)));
        int quality = Math.max(20, Math.min(95, args.optInt("quality", 65)));
        boolean omitImage = args.optBoolean("omitImage", args.optBoolean("omit_image", false));

        // Run Accessibility snapshot concurrently with display capture & OCR to eliminate serial stall.
        final AtomicReference<JSONObject> snapRef = new AtomicReference<>(null);
        final CountDownLatch snapLatch = startParallelSnapshot(displayId, 120, snapRef);

        CaptureFrame frame = captureDisplayFrame(displayId, maxEdge, quality, !omitImage);
        if (frame == null || frame.bitmap == null) {
            awaitQuietly(snapLatch, 500L);
            return errObj("ui_screen_failed: 无法截取 displayId=" + displayId + " 画面");
        }
        try {
            JSONObject ocr = MoraOcrHelper.recognizeBitmapSync(
                    frame.bitmap, frame.screenW, frame.screenH, 8000L);
            awaitQuietly(snapLatch, 900L);

            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("displayId", displayId);
            out.put("screenWidth", frame.screenW);
            out.put("screenHeight", frame.screenH);
            out.put("imageWidth", frame.imageW);
            out.put("imageHeight", frame.imageH);
            if (!omitImage && frame.jpegBase64 != null && !frame.jpegBase64.isEmpty()) {
                out.put("mime", "image/jpeg");
                out.put("imageBase64", frame.jpegBase64);
            }

            JSONObject snap = snapRef.get();
            if (snap != null && snap.optBoolean("ok", false)) {
                out.put("snapshotId", snap.optString("snapshotId", ""));
                out.put("package", snap.optString("package", ""));
                out.put("foregroundPackage", snap.optString("foregroundPackage", ""));
                out.put("targets", snap.optJSONArray("targets"));
                out.put("targetCount", snap.optInt("targetCount", 0));
            } else {
                out.put("foregroundPackage",
                        displayId == Display.DEFAULT_DISPLAY ? MoraAccessibilityService.currentForegroundPackage() : "");
                out.put("targets", new JSONArray());
                out.put("targetCount", 0);
            }

            if (ocr != null) {
                MoraOcrHelper.attachScreenLines(out, ocr, lineLimit);
            } else {
                out.put("lines", new JSONArray());
                out.put("lineCount", 0);
                out.put("ocrText", "");
                out.put("ocrTruncated", false);
            }
            return out;
        } finally {
            if (!frame.bitmap.isRecycled()) {
                frame.bitmap.recycle();
            }
        }
    }

    private CountDownLatch startParallelSnapshot(
            int displayId, int limit, AtomicReference<JSONObject> outRef) {
        CountDownLatch latch = new CountDownLatch(1);
        if (!MoraAccessibilityService.isConnected()) {
            latch.countDown();
            return latch;
        }
        Thread t = new Thread(() -> {
            try {
                outRef.set(MoraAccessibilityService.snapshotDisplaySync(displayId, limit));
            } catch (Throwable ignored) {
            } finally {
                latch.countDown();
            }
        }, "moralink-a11y-snap");
        t.setDaemon(true);
        t.start();
        return latch;
    }

    private static void awaitQuietly(CountDownLatch latch, long timeoutMs) {
        try {
            latch.await(timeoutMs, TimeUnit.MILLISECONDS);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    private JSONObject uiAction(JSONObject args) throws Exception {
        int did = args != null ? args.optInt("displayId", Display.DEFAULT_DISPLAY) : Display.DEFAULT_DISPLAY;
        if (did > Display.DEFAULT_DISPLAY && (args == null || args.optBoolean("pip", true))) {
            ensurePipVisibleForDisplay(did);
        }
        VirtualDisplayPipOverlay.markAgentActivity(did);
        MoraAccessibilityService.ShellRpcInvoker shellInvoker =
                req -> callShellRpc(req, 6000);
        boolean shellAvailable = isShellAlive();
        if (MoraAccessibilityService.isConnected()) {
            return MoraAccessibilityService.performAgentActionSync(args, shellAvailable, shellInvoker);
        }
        // 无障碍未开启时，纯坐标/滑动/按键动作仍可直通 ShellHostMain（UID 2000）执行
        if (shellAvailable) {
            emitFallbackGestureVisual(args);
            JSONObject shellReq = new JSONObject();
            shellReq.put("cmd", "shell.input");
            shellReq.put("arguments", args);
            return requireShellRpc(shellReq, 6000);
        }
        return errObj("accessibility_disabled: 无障碍未连接且特权 Shell 引擎未启动");
    }

    private JSONObject uiSteps(JSONObject args) throws Exception {
        if (!MoraAccessibilityService.isConnected()) {
            return errObj("accessibility_disabled: 批量 ui.steps 需要先开启 MoraLink 无障碍服务");
        }
        int did = args != null ? args.optInt("displayId", Display.DEFAULT_DISPLAY) : Display.DEFAULT_DISPLAY;
        if (did > Display.DEFAULT_DISPLAY && (args == null || args.optBoolean("pip", true))) {
            ensurePipVisibleForDisplay(did);
        }
        VirtualDisplayPipOverlay.markAgentActivity(did);
        MoraAccessibilityService.ShellRpcInvoker shellInvoker =
                req -> callShellRpc(req, 6000);
        return MoraAccessibilityService.performAgentStepsSync(args, isShellAlive(), shellInvoker);
    }

    private void ensurePipVisibleForDisplay(int displayId) {
        if (displayId <= Display.DEFAULT_DISPLAY || VirtualDisplayPipOverlay.isShowingDisplay(displayId)) {
            return;
        }
        try {
            JSONObject sess = findVirtualSessionFromShell(displayId, "");
            if (sess == null) {
                return;
            }
            int port = sess.optInt("port", -1);
            if (port <= 0) {
                return;
            }
            VirtualDisplayPipOverlay.showSync(
                    context,
                    displayId,
                    port,
                    sess.optString("pkg", ""),
                    sess.optString("label", ""),
                    sess.optInt("width", 1088),
                    sess.optInt("height", 2400),
                    "",
                    0,
                    0,
                    Boolean.TRUE,
                    "",
                    sess.has("muted") ? sess.optBoolean("muted", true) : Boolean.TRUE);
        } catch (Throwable ignored) {
        }
    }

    private JSONObject virtualMute(JSONObject args) throws Exception {
        JSONObject fwd = new JSONObject();
        fwd.put("cmd", "virtual.mute");
        fwd.put("arguments", args);
        JSONObject resp = requireShellRpc(fwd, 5000);
        if (resp.optBoolean("ok", false)) {
            int did = resp.optInt("displayId", -1);
            boolean muted = resp.optBoolean("muted", true);
            VirtualDisplayPipOverlay.onVirtualMutedChanged(did, muted);
        }
        return resp;
    }

    private JSONObject virtualResize(JSONObject args) throws Exception {
        JSONObject fwd = new JSONObject();
        fwd.put("cmd", "virtual.resize");
        fwd.put("arguments", args);
        JSONObject resp = requireShellRpc(fwd, 5000);
        if (resp.optBoolean("ok", false)) {
            int did = resp.optInt("displayId", -1);
            int w = resp.optInt("width", 0);
            int h = resp.optInt("height", 0);
            if (did > 0 && w > 0 && h > 0) {
                VirtualDisplayPipOverlay.onVirtualResized(did, w, h);
            }
        }
        return resp;
    }

    private JSONObject virtualPip(JSONObject args) throws Exception {
        String action = args.optString("action", "show").trim().toLowerCase();
        if ("status".equals(action)) {
            return VirtualDisplayPipOverlay.statusJson();
        }
        if ("hide".equals(action) || "close".equals(action) || "off".equals(action)) {
            return VirtualDisplayPipOverlay.hideSync();
        }
        if ("hide_if_match".equals(action)) {
            int reqDid = args.optInt("displayId", args.optInt("display_id", -1));
            VirtualDisplayPipOverlay.hideIfDisplayMatches(reqDid);
            return VirtualDisplayPipOverlay.statusJson();
        }
        if ("dock".equals(action) || "collapse".equals(action)) {
            return VirtualDisplayPipOverlay.dockSync(args.optString("side", ""));
        }
        if ("undock".equals(action) || "expand".equals(action)) {
            JSONObject cur = VirtualDisplayPipOverlay.statusJson();
            if (cur.optBoolean("visible", false)) {
                return VirtualDisplayPipOverlay.undockSync();
            }
            action = "show";
        }
        if ("caption".equals(action) || "status_text".equals(action)) {
            String text = args.optString("caption", args.optString("text", args.optString("status", "")));
            return VirtualDisplayPipOverlay.updateCaptionSync(text);
        }
        if ("show_rail".equals(action) || "rail_on".equals(action)) {
            return VirtualDisplayPipOverlay.setSideRailSync(true);
        }
        if ("hide_rail".equals(action) || "rail_off".equals(action)) {
            return VirtualDisplayPipOverlay.setSideRailSync(false);
        }
        if ("toggle".equals(action)) {
            JSONObject cur = VirtualDisplayPipOverlay.statusJson();
            if (cur.optBoolean("visible", false)) {
                return VirtualDisplayPipOverlay.hideSync();
            }
            action = "show";
        }
        if (!"show".equals(action) && !"open".equals(action) && !"on".equals(action)) {
            return errObj("不支持的 virtual.pip 动作: " + action);
        }

        int reqDisplayId = args.optInt("displayId", args.optInt("display_id", -1));
        int reqPort = args.optInt("port", -1);
        String reqApp = args.optString("app",
                args.optString("pkg",
                        args.optString("package",
                                args.optString("label", "")))).trim();
        String size = args.optString("size", "");
        int widthDp = args.optInt("widthDp", 0);
        int heightDp = args.optInt("heightDp", 0);
        Boolean interactiveOpt = args.has("interactive")
                ? Boolean.valueOf(args.optBoolean("interactive", true))
                : null;
        Boolean mutedOpt = args.has("muted")
                ? Boolean.valueOf(args.optBoolean("muted", true))
                : (args.has("mute") ? Boolean.valueOf(args.optBoolean("mute", true)) : null);
        String caption = args.optString("caption", args.optString("status", ""));

        int targetDisplayId = reqDisplayId;
        int targetPort = reqPort;
        String targetPkg = reqApp;
        String targetLabel = args.optString("label", "");
        int targetW = args.optInt("width", 1088);
        int targetH = args.optInt("height", 2400);

        if (targetDisplayId <= 0 || targetPort <= 0) {
            JSONObject sess = findVirtualSessionFromShell(reqDisplayId, reqApp);
            if (sess == null) {
                return errObj("未找到运行中的虚拟屏会话，请先使用 virtual open 启动应用");
            }
            targetDisplayId = sess.optInt("displayId", targetDisplayId);
            targetPort = sess.optInt("port", targetPort);
            targetPkg = sess.optString("pkg", targetPkg);
            targetLabel = sess.optString("label", targetLabel);
            targetW = sess.optInt("width", targetW);
            targetH = sess.optInt("height", targetH);
            if (mutedOpt == null && sess.has("muted")) {
                mutedOpt = sess.optBoolean("muted", true);
            }
        }

        return VirtualDisplayPipOverlay.showSync(
                context,
                targetDisplayId,
                targetPort,
                targetPkg,
                targetLabel,
                targetW,
                targetH,
                size,
                widthDp,
                heightDp,
                interactiveOpt,
                caption,
                mutedOpt);
    }

    private static JSONObject findVirtualSessionFromShell(int displayId, String appQuery) {
        try {
            JSONObject resp = callShellRpc(new JSONObject().put("cmd", "virtual.list"), 3000);
            if (resp == null || !resp.optBoolean("ok", false)) {
                return null;
            }
            JSONArray sessions = resp.optJSONArray("sessions");
            if (sessions == null || sessions.length() == 0) {
                return null;
            }
            String q = appQuery == null ? "" : appQuery.trim().toLowerCase();
            if (displayId > 0) {
                for (int i = 0; i < sessions.length(); i++) {
                    JSONObject s = sessions.optJSONObject(i);
                    if (s != null && s.optInt("displayId", -1) == displayId) {
                        return s;
                    }
                }
                return null;
            }
            if (!q.isEmpty()) {
                for (int i = 0; i < sessions.length(); i++) {
                    JSONObject s = sessions.optJSONObject(i);
                    if (s == null) continue;
                    String pkg = s.optString("pkg", "").toLowerCase();
                    String label = s.optString("label", "").toLowerCase();
                    if (pkg.equals(q) || label.equals(q) || pkg.contains(q) || label.contains(q)) {
                        return s;
                    }
                }
                return null;
            }
            return sessions.optJSONObject(sessions.length() - 1);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private void emitFallbackGestureVisual(JSONObject args) {
        if (args == null) {
            return;
        }
        int did = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        int[] dims = VirtualDisplayPipOverlay.getVirtualDisplayDimensions(did);
        int w = (dims != null && dims[0] > 0) ? dims[0] : 1088;
        int h = (dims != null && dims[1] > 0) ? dims[1] : 2400;
        String op = args.optString("operation", args.optString("action", "")).trim().toLowerCase();
        switch (op) {
            case "tap":
            case "long_press":
            case "longpress": {
                int x = args.optInt("x", -1);
                int y = args.optInt("y", -1);
                if (x >= 0 && y >= 0) {
                    boolean lp = !"tap".equals(op);
                    AgentGestureOverlay.showTap(did, x, y, null, w, h, lp ? "长按" : "点击", lp);
                }
                break;
            }
            case "swipe": {
                int x1 = args.optInt("x1", -1);
                int y1 = args.optInt("y1", -1);
                int x2 = args.optInt("x2", -1);
                int y2 = args.optInt("y2", -1);
                if (x1 >= 0 && y1 >= 0 && x2 >= 0 && y2 >= 0) {
                    AgentGestureOverlay.showSwipe(did, x1, y1, x2, y2, args.optInt("durationMs", 280), w, h, "滑动");
                }
                break;
            }
            case "scroll": {
                String dir = args.optString("direction", "down").trim().toLowerCase();
                if ("up".equals(dir)) {
                    AgentGestureOverlay.showSwipe(did, w / 2, (int) (h * 0.28f), w / 2, (int) (h * 0.74f), 300, w, h, "向上滚动");
                } else if ("left".equals(dir)) {
                    AgentGestureOverlay.showSwipe(did, (int) (w * 0.80f), h / 2, (int) (w * 0.20f), h / 2, 260, w, h, "向左滑动");
                } else if ("right".equals(dir)) {
                    AgentGestureOverlay.showSwipe(did, (int) (w * 0.20f), h / 2, (int) (w * 0.80f), h / 2, 260, w, h, "向右滑动");
                } else {
                    AgentGestureOverlay.showSwipe(did, w / 2, (int) (h * 0.74f), w / 2, (int) (h * 0.28f), 300, w, h, "向下滚动");
                }
                break;
            }
            case "back":
                AgentGestureOverlay.showKey(did, "‹ 返回");
                break;
            case "enter":
                AgentGestureOverlay.showKey(did, "↵ 回车");
                break;
            default:
                break;
        }
    }

    private static final class CaptureFrame {
        final Bitmap bitmap;
        final String jpegBase64;
        final int screenW;
        final int screenH;
        final int imageW;
        final int imageH;

        CaptureFrame(Bitmap bitmap, String jpegBase64, int screenW, int screenH, int imageW, int imageH) {
            this.bitmap = bitmap;
            this.jpegBase64 = jpegBase64;
            this.screenW = screenW;
            this.screenH = screenH;
            this.imageW = imageW;
            this.imageH = imageH;
        }
    }

    private CaptureFrame captureDisplayFrame(int displayId, int maxEdge, int quality, boolean encodeJpeg) {
        // 1. 物理主屏优先走 API 30+ AccessibilityService.takeScreenshot（GPU HardwareBuffer ~60-120ms，比 screencap -p 快 15-20 倍）
        if (displayId == Display.DEFAULT_DISPLAY && MoraAccessibilityService.isConnected()) {
            CaptureFrame a11yFrame = captureViaAccessibilityScreenshot(displayId, maxEdge, quality, encodeJpeg, 1800L);
            if (a11yFrame != null) {
                return a11yFrame;
            }
        }

        // 2. 虚拟屏（或主屏息屏/无障碍未就绪时）走 UID 2000 ShellHostMain（虚拟屏 GPU 抓帧 / 主屏 raw screencap）
        try {
            JSONObject capArgs = new JSONObject();
            capArgs.put("displayId", displayId);
            capArgs.put("maxLongEdge", maxEdge);
            capArgs.put("quality", quality);
            JSONObject shellReq = new JSONObject();
            shellReq.put("cmd", "shell.screencap");
            shellReq.put("arguments", capArgs);
            JSONObject resp = callShellRpc(shellReq, 6000);
            if (resp != null && resp.optBoolean("ok", false)) {
                String b64 = resp.optString("imageBase64", "");
                if (!b64.isEmpty()) {
                    byte[] bytes = Base64.decode(b64, Base64.DEFAULT);
                    Bitmap bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.length);
                    if (bmp != null) {
                        return new CaptureFrame(
                                bmp,
                                encodeJpeg ? b64 : "",
                                resp.optInt("screenWidth", bmp.getWidth()),
                                resp.optInt("screenHeight", bmp.getHeight()),
                                resp.optInt("imageWidth", bmp.getWidth()),
                                resp.optInt("imageHeight", bmp.getHeight()));
                    }
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "shell.screencap fallback: " + t.getMessage());
        }

        // 3. 兜底：若虚拟屏走 Shell 失败且无障碍已连，再试一次 takeScreenshot
        if (displayId != Display.DEFAULT_DISPLAY && MoraAccessibilityService.isConnected()) {
            return captureViaAccessibilityScreenshot(displayId, maxEdge, quality, encodeJpeg, 3000L);
        }
        return null;
    }

    private CaptureFrame captureViaAccessibilityScreenshot(
            int displayId, int maxEdge, int quality, boolean encodeJpeg, long timeoutMs) {
        Bitmap full = MoraAccessibilityService.takeScreenshotBitmapSync(displayId, timeoutMs);
        if (full == null) {
            return null;
        }
        int sw = full.getWidth();
        int sh = full.getHeight();
        float scale = Math.min(1.0f, maxEdge / (float) Math.max(1, Math.max(sw, sh)));
        Bitmap scaled = scale < 0.999f
                ? Bitmap.createScaledBitmap(
                        full, Math.max(2, Math.round(sw * scale)), Math.max(2, Math.round(sh * scale)), true)
                : full;
        if (scaled != full) {
            full.recycle();
        }
        if (!encodeJpeg) {
            return new CaptureFrame(scaled, "", sw, sh, scaled.getWidth(), scaled.getHeight());
        }
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        if (scaled.compress(Bitmap.CompressFormat.JPEG, quality, bos)) {
            String b64 = Base64.encodeToString(bos.toByteArray(), Base64.NO_WRAP);
            return new CaptureFrame(scaled, b64, sw, sh, scaled.getWidth(), scaled.getHeight());
        }
        scaled.recycle();
        return null;
    }

    private JSONObject listAppsFallback() throws Exception {
        PackageManager pm = context.getPackageManager();
        Intent probe = new Intent(Intent.ACTION_MAIN);
        probe.addCategory(Intent.CATEGORY_LAUNCHER);
        List<ResolveInfo> list = pm.queryIntentActivities(probe, 0);
        LinkedHashMap<String, JSONObject> unique = new LinkedHashMap<>();
        if (list != null) {
            for (ResolveInfo ri : list) {
                if (ri == null || ri.activityInfo == null) continue;
                String pkg = ri.activityInfo.packageName;
                if (pkg == null || unique.containsKey(pkg)) continue;
                CharSequence cs = ri.loadLabel(pm);
                String label = cs == null ? pkg : cs.toString().trim();
                JSONObject item = new JSONObject();
                item.put("pkg", pkg);
                item.put("label", label.isEmpty() ? pkg : label);
                unique.put(pkg, item);
            }
        }
        JSONArray arr = new JSONArray();
        for (JSONObject item : unique.values()) {
            arr.put(item);
        }
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("apps", arr);
        return out;
    }

    private JSONObject openApp(JSONObject args) throws Exception {
        PackageManager pm = context.getPackageManager();
        String pkg = args.optString("package", args.optString("pkg", "")).trim();
        String label = args.optString("label", args.optString("app", "")).trim();
        if (pkg.isEmpty() && !label.isEmpty()) {
            if (label.contains(".") && !label.contains(" ") && pm.getLaunchIntentForPackage(label) != null) {
                pkg = label;
            } else {
                Intent probe = new Intent(Intent.ACTION_MAIN);
                probe.addCategory(Intent.CATEGORY_LAUNCHER);
                List<ResolveInfo> list = pm.queryIntentActivities(probe, 0);
                if (list != null) {
                    for (ResolveInfo ri : list) {
                        if (ri == null || ri.activityInfo == null) continue;
                        CharSequence raw = ri.loadLabel(pm);
                        String name = raw == null ? "" : raw.toString().trim();
                        if (name.equalsIgnoreCase(label)) {
                            pkg = ri.activityInfo.packageName;
                            break;
                        }
                    }
                    if (pkg.isEmpty()) {
                        for (ResolveInfo ri : list) {
                            if (ri == null || ri.activityInfo == null) continue;
                            CharSequence raw = ri.loadLabel(pm);
                            String name = raw == null ? "" : raw.toString().trim();
                            if (name.toLowerCase().contains(label.toLowerCase())) {
                                pkg = ri.activityInfo.packageName;
                                break;
                            }
                        }
                    }
                }
            }
        }
        if (pkg.isEmpty()) {
            return errObj("app_not_found: 未找到应用 " + label);
        }
        Intent launch = pm.getLaunchIntentForPackage(pkg);
        if (launch == null) {
            return errObj("app_not_found: 无法启动包名 " + pkg);
        }
        launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(launch);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("package", pkg);
        if (!label.isEmpty()) {
            out.put("label", label);
        }
        return out;
    }

    private JSONObject openUrl(JSONObject args) throws Exception {
        String value = args.optString("url", "").trim();
        if (value.isEmpty()) {
            return errObj("url_invalid: 缺少 url");
        }
        Uri uri = Uri.parse(value);
        if (uri.getScheme() == null || uri.getScheme().trim().isEmpty()) {
            return errObj("url_invalid: 缺少协议头");
        }
        Intent intent = new Intent(Intent.ACTION_VIEW, uri);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(intent);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("url", value);
        return out;
    }

    private JSONObject setClipboard(JSONObject args) throws Exception {
        String text = args.optString("text", "");
        CountDownLatch latch = new CountDownLatch(1);
        AtomicReference<Throwable> err = new AtomicReference<>(null);
        mainHandler.post(() -> {
            try {
                ClipboardManager cm = (ClipboardManager) context.getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm != null) {
                    cm.setPrimaryClip(ClipData.newPlainText("MoraLink", text));
                }
            } catch (Throwable t) {
                err.set(t);
            } finally {
                latch.countDown();
            }
        });
        latch.await(2, TimeUnit.SECONDS);
        if (err.get() != null) {
            return errObj("clipboard_set_failed: " + err.get().getMessage());
        }
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("characters", text.length());
        return out;
    }

    private JSONObject getClipboard() throws Exception {
        CountDownLatch latch = new CountDownLatch(1);
        AtomicReference<String> holder = new AtomicReference<>("");
        mainHandler.post(() -> {
            try {
                ClipboardManager cm = (ClipboardManager) context.getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm != null) {
                    ClipData clip = cm.getPrimaryClip();
                    if (clip != null && clip.getItemCount() > 0) {
                        CharSequence cs = clip.getItemAt(0).coerceToText(context);
                        if (cs != null) {
                            holder.set(cs.toString());
                        }
                    }
                }
            } catch (Throwable ignored) {
            } finally {
                latch.countDown();
            }
        });
        latch.await(2, TimeUnit.SECONDS);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("text", holder.get());
        return out;
    }

    private JSONObject setVolume(JSONObject args) throws Exception {
        int level = args.optInt("level", -1);
        if (level < 0 || level > 100) {
            return errObj("volume_invalid: level 需在 0..100");
        }
        String streamName = args.optString("stream", "music").trim().toLowerCase();
        int stream;
        switch (streamName) {
            case "alarm":
                stream = AudioManager.STREAM_ALARM;
                break;
            case "ring":
                stream = AudioManager.STREAM_RING;
                break;
            case "notification":
                stream = AudioManager.STREAM_NOTIFICATION;
                break;
            case "system":
                stream = AudioManager.STREAM_SYSTEM;
                break;
            case "call":
                stream = AudioManager.STREAM_VOICE_CALL;
                break;
            case "media":
            case "music":
                stream = AudioManager.STREAM_MUSIC;
                break;
            default:
                return errObj("volume_invalid: 不支持的音频通道 " + streamName);
        }
        AudioManager am = (AudioManager) context.getSystemService(Context.AUDIO_SERVICE);
        if (am == null) {
            return errObj("audio_service_unavailable");
        }
        int max = am.getStreamMaxVolume(stream);
        int target = Math.max(0, Math.min(max, Math.round((level / 100f) * max)));
        am.setStreamVolume(stream, target, 0);
        int actual = max > 0 ? Math.round((am.getStreamVolume(stream) / (float) max) * 100f) : 0;
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("stream", streamName);
        out.put("level", actual);
        return out;
    }

    private JSONObject setBrightness(JSONObject args) throws Exception {
        int level = args.optInt("level", -1);
        if (level < 1 || level > 100) {
            return errObj("brightness_invalid: level 需在 1..100");
        }
        if (!Settings.System.canWrite(context)) {
            Intent settings = new Intent(Settings.ACTION_MANAGE_WRITE_SETTINGS);
            settings.setData(Uri.fromParts("package", context.getPackageName(), null));
            settings.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            context.startActivity(settings);
            return errObj("write_settings_required: 请在手机授权 MoraLink 修改系统设置");
        }
        int target = Math.max(1, Math.min(255, Math.round((level / 100f) * 254f)));
        Settings.System.putInt(context.getContentResolver(), Settings.System.SCREEN_BRIGHTNESS_MODE,
                Settings.System.SCREEN_BRIGHTNESS_MODE_MANUAL);
        Settings.System.putInt(context.getContentResolver(), Settings.System.SCREEN_BRIGHTNESS, target);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("level", level);
        return out;
    }

    private JSONObject setTorch(JSONObject args) throws Exception {
        if (context.checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            return errObj("permission_required: 需要授予 MoraLink 相机权限才能控制手电筒");
        }
        CameraManager cm = (CameraManager) context.getSystemService(Context.CAMERA_SERVICE);
        if (cm == null) {
            return errObj("camera_service_unavailable");
        }
        String torchId = null;
        for (String id : cm.getCameraIdList()) {
            Boolean hasFlash = cm.getCameraCharacteristics(id).get(CameraCharacteristics.FLASH_INFO_AVAILABLE);
            if (Boolean.TRUE.equals(hasFlash)) {
                torchId = id;
                break;
            }
        }
        if (torchId == null) {
            return errObj("camera_no_flash");
        }
        boolean enabled = args.has("enabled")
                ? args.optBoolean("enabled", true)
                : args.optBoolean("on", true);
        cm.setTorchMode(torchId, enabled);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("enabled", enabled);
        out.put("cameraId", torchId);
        return out;
    }

    private JSONObject setAlarm(JSONObject args) throws Exception {
        int hour = args.optInt("hour", -1);
        int minute = args.optInt("minute", -1);
        if (hour < 0 || hour > 23 || minute < 0 || minute > 59) {
            return errObj("alarm_invalid: hour(0..23) 或 minute(0..59) 非法");
        }
        Intent alarm = new Intent(AlarmClock.ACTION_SET_ALARM);
        alarm.putExtra(AlarmClock.EXTRA_HOUR, hour);
        alarm.putExtra(AlarmClock.EXTRA_MINUTES, minute);
        String msg = args.optString("message", args.optString("label", "")).trim();
        if (!msg.isEmpty()) {
            alarm.putExtra(AlarmClock.EXTRA_MESSAGE, msg);
        }
        alarm.putExtra(AlarmClock.EXTRA_VIBRATE, args.optBoolean("vibrate", true));
        alarm.putExtra(AlarmClock.EXTRA_SKIP_UI, args.optBoolean("skipUi", true));
        alarm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(alarm);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("hour", hour);
        out.put("minute", minute);
        return out;
    }

    private JSONObject setTimer(JSONObject args) throws Exception {
        int seconds = args.optInt("seconds", -1);
        if (seconds < 1 || seconds > 86400) {
            return errObj("timer_invalid: seconds 需在 1..86400");
        }
        Intent timer = new Intent(AlarmClock.ACTION_SET_TIMER);
        timer.putExtra(AlarmClock.EXTRA_LENGTH, seconds);
        String msg = args.optString("message", args.optString("label", "")).trim();
        if (!msg.isEmpty()) {
            timer.putExtra(AlarmClock.EXTRA_MESSAGE, msg);
        }
        timer.putExtra(AlarmClock.EXTRA_VIBRATE, args.optBoolean("vibrate", true));
        timer.putExtra(AlarmClock.EXTRA_SKIP_UI, args.optBoolean("skipUi", true));
        timer.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(timer);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("seconds", seconds);
        return out;
    }

    private JSONObject setReminder(JSONObject args) throws Exception {
        if (args.has("hour") && args.has("minute")) {
            return setAlarm(args);
        }
        int minutes = Math.max(1, args.optInt("minutes", 10));
        Calendar cal = Calendar.getInstance();
        cal.add(Calendar.MINUTE, minutes);
        JSONObject alarmArgs = new JSONObject();
        alarmArgs.put("hour", cal.get(Calendar.HOUR_OF_DAY));
        alarmArgs.put("minute", cal.get(Calendar.MINUTE));
        alarmArgs.put("message", args.optString("title", args.optString("message", "提醒")));
        return setAlarm(alarmArgs);
    }

    private JSONObject postNotification(JSONObject args) throws Exception {
        if (Build.VERSION.SDK_INT >= 33
                && context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
            return errObj("permission_required: 需要授予 MoraLink 通知权限");
        }
        String title = args.optString("title", "MoraLink 通知").trim();
        String body = args.optString("body", "").trim();
        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) {
            return errObj("notification_service_unavailable");
        }
        NotificationChannel ch = new NotificationChannel(
                AGENT_NOTIF_CHANNEL, "MoraLink Agent 通知", NotificationManager.IMPORTANCE_HIGH);
        nm.createNotificationChannel(ch);
        Notification notif = new Notification.Builder(context, AGENT_NOTIF_CHANNEL)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setSmallIcon(R.drawable.ic_stat_moralink)
                .setAutoCancel(true)
                .build();
        int id = NOTIF_SEQ.incrementAndGet();
        nm.notify(id, notif);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("notificationId", id);
        out.put("title", title);
        out.put("body", body);
        return out;
    }

    static boolean isShellAlive() {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", SHELL_LOOPBACK_PORT), 400);
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    static JSONObject callShellRpc(JSONObject req, int timeoutMs) {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", SHELL_LOOPBACK_PORT), 1200);
            s.setSoTimeout(Math.max(1000, timeoutMs));
            String line = "RPC " + req.toString().replace('\n', ' ').replace('\r', ' ') + "\n";
            OutputStream out = s.getOutputStream();
            out.write(line.getBytes(StandardCharsets.UTF_8));
            out.flush();
            BufferedReader br = new BufferedReader(
                    new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
            String resp = br.readLine();
            if (resp != null && !resp.trim().isEmpty()) {
                return new JSONObject(resp.trim());
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    private static JSONObject requireShellRpc(JSONObject req, int timeoutMs) throws Exception {
        JSONObject resp = callShellRpc(req, timeoutMs);
        if (resp == null) {
            return errObj("shell_host_unavailable: 需要先通过无线/USB ADB 启动 MoraLink Shell 特权引擎");
        }
        return resp;
    }

    private static JSONObject errObj(String msg) throws Exception {
        JSONObject out = new JSONObject();
        out.put("ok", false);
        out.put("error", msg);
        return out;
    }
}
