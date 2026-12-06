package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.SurfaceTexture;
import android.media.MediaCodec;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.provider.Settings;
import android.util.Base64;
import android.util.Log;
import android.view.Display;
import android.view.KeyEvent;
import android.view.Surface;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicIntegerArray;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * MoraLink Shell 特权被控引擎（经 `app_process64` 在 `UID 2000` 运行）：
 * - 免「屏幕录制/投射」系统弹窗，点选即连秒出流；
 * - 直通 `InputManager.injectInputEvent` 零延迟 1:1 原生触控、滑轮与物理按键；
 * - 支持手机物理屏幕息屏控机（断开或退出自动恢复亮屏，零残留）；
 * - 空闲态不建编码器与 VirtualDisplay（零功耗），仅在电脑连入期间按需编码；
 * - 内置 `:16890` TCP 拖放接收（`/sdcard/Download/MoraLink`），`.apk` 自动安装并清理临时包。
 */
@SuppressLint("SdCardPath")
public final class ShellHostMain {
    private static final String TAG = "MoraLinkShell";
    private static final String CONTROL_SOCKET = "moralink.shell.host";
    private static final int SHELL_LOOPBACK_PORT = 46556;
    private static final int AGENT_LOOPBACK_PORT = 46557;
    private static final String A11Y_SERVICE_COMPONENT =
            "ai.astmora.moralink/ai.astmora.moralink.RemoteControlService";
    private static final String DOWNLOAD_DIR = "/sdcard/Download/MoraLink";
    private static final int DEFAULT_FPS = 60;
    private static final int MAX_DYNAMIC_FPS = 240;
    private static final int DEFAULT_BITRATE = 20_000_000;
    private static final int MAX_APP_SESSIONS = 4;
    private static final int APP_PORT_MIN = 16891;
    private static final int APP_PORT_MAX = 16898;
    private static final int APP_FPS = 60;
    private static final int APP_BITRATE = 20_000_000;
    private static final int APP_MAX_EDGE = 2400;
    private static final long AGENT_VIRTUAL_IDLE_MS = 30L * 60_000L;

    private static volatile boolean stopping = false;
    private static volatile long hostHandle = 0;
    private static volatile Context appContext = null;
    private static volatile ShellAudioCapture audioCapRef = null;
    private static volatile ShellInputInjector mainInputInjector = null;
    private static final Object APP_LOCK = new Object();
    private static final ConcurrentHashMap<String, AppVirtualSession> appSessions = new ConcurrentHashMap<>();

    private ShellHostMain() {}

    public static void main(String[] args) {
        String cmd = (args != null && args.length > 0) ? args[0].trim() : "";
        if ("--status".equals(cmd)) {
            System.out.println(isRunning() ? "RUNNING" : "STOPPED");
            System.exit(isRunning() ? 0 : 1);
            return;
        }
        if ("--stop".equals(cmd)) {
            boolean sent = sendControl("STOP\n");
            System.out.println(sent ? "STOP_SENT" : "NOT_RUNNING");
            System.exit(0);
            return;
        }

        // 避免重复实例争抢 :16890：先礼貌通知旧 Shell 实例退出，并停止 APK 内嵌待机/分享服务
        if (isRunning()) {
            sendControl("STOP\n");
            long deadline = System.currentTimeMillis() + 800L;
            while (isRunning() && System.currentTimeMillis() < deadline) {
                sleepQuietly(40L);
            }
        }
        stopAppServices();

        LocalServerSocket controlServer = null;
        try {
            controlServer = new LocalServerSocket(CONTROL_SOCKET);
        } catch (Throwable t) {
            Log.e(TAG, "无法绑定控制套接字 " + CONTROL_SOCKET + ": " + t.getMessage());
            System.exit(2);
            return;
        }

        ShellWorkarounds.apply();
        Context ctx = ShellWorkarounds.getFakeContext();
        appContext = ctx;

        String androidId = readAndroidId(ctx);
        String friendlyName = ShellWorkarounds.friendlyDeviceName();
        NativeBridge.setIdentityHint(androidId, friendlyName);

        ShellDisplayControl.DisplaySpec spec = ShellDisplayControl.queryDisplaySpec();
        int physW = spec.width;
        int physH = spec.height;
        int[] dims = HostRuntime.computeAlignedDims(physW, physH, 2400);

        String[] errOut = new String[1];
        long h = 0L;
        for (int attempt = 0; attempt < 6; attempt++) {
            errOut[0] = null;
            h = NativeBridge.hostStart(
                    "0.0.0.0:16890",
                    dims[0],
                    dims[1],
                    physW,
                    physH,
                    DEFAULT_FPS,
                    DEFAULT_BITRATE,
                    8,
                    errOut);
            if (h != 0L) {
                break;
            }
            String errMsg = errOut[0] != null ? errOut[0] : "";
            if (!errMsg.contains("Address already in use") && !errMsg.contains("os error 98")) {
                break;
            }
            Log.w(TAG, "UDP :16890 仍被占用，尝试唤醒并重试 (" + (attempt + 1) + "/6): " + errMsg);
            wakeAppProcess();
            sendToAgentControlWaitReply("RELEASE_PORT\n", 800);
            sleepQuietly(180L);
        }
        if (h == 0) {
            Log.e(TAG, "Shell 被控端绑定 UDP :16890 失败: " + errOut[0]);
            try {
                controlServer.close();
            } catch (Throwable ignored) {
            }
            System.exit(3);
            return;
        }
        final long finalHostHandle = h;
        hostHandle = finalHostHandle;
        NativeBridge.hostSetControlEnabled(finalHostHandle, true);
        NativeBridge.hostEnableFileDrop(finalHostHandle, DOWNLOAD_DIR);

        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            stopping = true;
            stopAllAppSessions();
            ShellVirtualAudioMuter.unmuteAll();
            ShellDisplayControl.restoreScreenPowerIfNeeded();
            long hh = hostHandle;
            hostHandle = 0;
            if (hh != 0) {
                NativeBridge.hostDestroy(hh);
            }
        }, "moralink-shell-shutdown"));

        final LocalServerSocket srvRef = controlServer;
        Thread ctrlThread = new Thread(() -> controlAcceptLoop(srvRef), "moralink-shell-ctrl");
        ctrlThread.setDaemon(true);
        ctrlThread.start();

        ServerSocket tcpCtrlServer = null;
        try {
            tcpCtrlServer = new ServerSocket();
            tcpCtrlServer.setReuseAddress(true);
            tcpCtrlServer.bind(new InetSocketAddress(InetAddress.getByName("127.0.0.1"), SHELL_LOOPBACK_PORT), 32);
            final ServerSocket tcpRef = tcpCtrlServer;
            Thread tcpCtrlThread = new Thread(() -> tcpControlAcceptLoop(tcpRef), "moralink-shell-tcp-ctrl");
            tcpCtrlThread.setDaemon(true);
            tcpCtrlThread.start();
        } catch (Throwable t) {
            Log.w(TAG, "绑定回环 TCP 控制端口 " + SHELL_LOOPBACK_PORT + " 失败: " + t.getMessage());
        }

        ShellInputInjector inputInjector = new ShellInputInjector(ctx);
        mainInputInjector = inputInjector;
        Thread actionThread = new Thread(() -> actionAndFileLoop(ctx, finalHostHandle, inputInjector), "moralink-shell-act");
        actionThread.start();

        Thread wakeThread = new Thread(ShellHostMain::ensureAppAgentReady, "moralink-shell-wake");
        wakeThread.setDaemon(true);
        wakeThread.start();

        ShellClipboardBridge clipBridge = new ShellClipboardBridge(ctx, h);
        clipBridge.start();

        ShellAudioCapture audioCap = new ShellAudioCapture(h);
        audioCapRef = audioCap;
        audioCap.start();

        Log.i(TAG, "MoraLink Shell 特权引擎已启动 (" + friendlyName + ", " + dims[0] + "x" + dims[1] + "@60)");
        System.out.println("MORALINK_SHELL_READY " + friendlyName + " " + dims[0] + "x" + dims[1]);
        System.out.flush();

        runSessionSupervisor(h);

        stopping = true;
        stopAllAppSessions();
        ShellVirtualAudioMuter.unmuteAll();
        ShellDisplayControl.restoreScreenPowerIfNeeded();
        audioCap.stop();
        audioCapRef = null;
        clipBridge.stop();
        hostHandle = 0;
        NativeBridge.hostDestroy(h);
        joinQuietly(actionThread);
        try {
            controlServer.close();
        } catch (Throwable ignored) {
        }
        if (tcpCtrlServer != null) {
            try {
                tcpCtrlServer.close();
            } catch (Throwable ignored) {
            }
        }
    }

    private static void tcpControlAcceptLoop(ServerSocket server) {
        while (!stopping && !server.isClosed()) {
            try {
                final Socket client = server.accept();
                if (client == null) {
                    continue;
                }
                Thread t = new Thread(() -> handleTcpControlClient(client), "moralink-shell-tcp-rpc");
                t.setDaemon(true);
                t.start();
            } catch (Throwable ignored) {
                if (stopping || server.isClosed()) {
                    break;
                }
                sleepQuietly(40L);
            }
        }
    }

    private static void handleTcpControlClient(Socket client) {
        try (Socket s = client;
             BufferedReader br = new BufferedReader(
                     new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8))) {
            s.setSoTimeout(15_000);
            String raw = br.readLine();
            String line = raw != null ? raw.trim() : "";
            if ("STOP".equalsIgnoreCase(line)) {
                stopping = true;
                return;
            }
            if (line.startsWith("RPC ")) {
                String resp = handleRpcRequest(line.substring(4).trim());
                String cleanResp = resp.replace('\n', ' ').replace('\r', ' ');
                OutputStream out = s.getOutputStream();
                out.write((cleanResp + "\n").getBytes(StandardCharsets.UTF_8));
                out.flush();
            }
        } catch (Throwable ignored) {
        }
    }

    private static void controlAcceptLoop(LocalServerSocket server) {
        while (!stopping) {
            try {
                final LocalSocket client = server.accept();
                if (client == null) {
                    continue;
                }
                Thread t = new Thread(() -> handleControlClient(client), "moralink-shell-rpc");
                t.setDaemon(true);
                t.start();
            } catch (Throwable ignored) {
                if (stopping) {
                    break;
                }
                sleepQuietly(40L);
            }
        }
    }

    private static void handleControlClient(LocalSocket client) {
        try (LocalSocket c = client;
             BufferedReader br = new BufferedReader(
                     new InputStreamReader(c.getInputStream(), StandardCharsets.UTF_8))) {
            String raw = br.readLine();
            String line = raw != null ? raw.trim() : "";
            if ("STOP".equalsIgnoreCase(line)) {
                stopping = true;
                return;
            }
            if (line.startsWith("RPC ")) {
                String resp = handleRpcRequest(line.substring(4).trim());
                OutputStream out = c.getOutputStream();
                out.write((resp + "\n").getBytes(StandardCharsets.UTF_8));
                out.flush();
            }
        } catch (Throwable ignored) {
        }
    }

    private static String errJson(String msg) {
        return "{\"ok\":false,\"error\":\"" + ShellAppManager.escapeJson(msg) + "\"}";
    }

    private static String handleRpcRequest(String reqJson) {
        Context ctx = appContext;
        if (ctx == null) {
            return errJson("Shell 特权引擎尚未就绪");
        }
        try {
            JSONObject req = new JSONObject(reqJson);
            String cmd = req.optString("cmd", "").trim();
            JSONObject args = req.optJSONObject("arguments");
            if (args == null) {
                args = req;
            }
            if ("list_apps".equals(cmd)) {
                return ShellAppManager.listLaunchableAppsJson(ctx);
            }
            if ("open_app".equals(cmd)) {
                String pkg = req.optString("pkg", args.optString("pkg", "")).trim();
                if (pkg.isEmpty()) {
                    return errJson("缺少应用包名 pkg");
                }
                boolean showPip = args.optBoolean("pip", false);
                boolean muteAudio = args.optBoolean("mute", true);
                return openOrReuseAppWindow(ctx, pkg, -1, false, showPip, muteAudio);
            }
            if ("detach_top_app".equals(cmd)) {
                ShellAppManager.TaskSnapshot top = ShellAppManager.findTopForegroundTaskOnDefaultDisplay(ctx);
                if (top == null || top.pkg.isEmpty()) {
                    return errJson("当前处于桌面或没有可独立分身的前台应用");
                }
                boolean showPip = args.optBoolean("pip", true);
                boolean muteAudio = args.optBoolean("mute", true);
                return openOrReuseAppWindow(ctx, top.pkg, top.taskId, true, showPip, muteAudio);
            }
            if ("virtual.open".equals(cmd)) {
                String query = args.optString("app",
                        args.optString("pkg",
                                args.optString("package",
                                        args.optString("label", "")))).trim();
                if (query.isEmpty()) {
                    return errJson("缺少目标应用名或包名 app");
                }
                String resolved = ShellAppManager.resolvePackageByNameOrLabel(ctx, query);
                if (resolved == null || resolved.isEmpty()) {
                    return errJson("未找到匹配的可启动应用: " + query);
                }
                boolean showPip = args.optBoolean("pip", true);
                boolean muteAudio = args.optBoolean("mute", true);
                return openOrReuseAppWindow(ctx, resolved, -1, true, showPip, muteAudio);
            }
            if ("virtual.mute".equals(cmd)) {
                return setVirtualSessionMute(ctx, args);
            }
            if ("virtual.list".equals(cmd)) {
                return listVirtualSessionsJson();
            }
            if ("virtual.show".equals(cmd)) {
                return showVirtualSessionOnMain(ctx, args);
            }
            if ("virtual.close".equals(cmd)) {
                return closeVirtualSessions(ctx, args);
            }
            if ("virtual.resize".equals(cmd)) {
                return resizeVirtualSession(ctx, args);
            }
            if ("virtual.close_if_main_foreground".equals(cmd)) {
                return closeVirtualIfMainForeground(ctx, args);
            }
            if ("display.power".equals(cmd)) {
                boolean on = args.optBoolean("on", true);
                boolean ok = ShellDisplayControl.setScreenPowerMode(on);
                JSONObject res = new JSONObject();
                res.put("ok", ok);
                res.put("on", on);
                res.put("screenBlanked", ShellDisplayControl.isScreenBlanked());
                if (!ok) {
                    res.put("error", "设置物理屏电源状态失败");
                }
                return res.toString();
            }
            if ("shell.status".equals(cmd)) {
                return buildShellStatusJson();
            }
            if ("shell.input".equals(cmd)) {
                return handleShellInput(ctx, args);
            }
            if ("shell.screencap".equals(cmd)) {
                return handleShellScreencap(args);
            }
            if ("wake_agent".equals(cmd)) {
                ensureAppAgentReady();
                JSONObject res = new JSONObject();
                res.put("ok", true);
                res.put("agentReady", isAgentRunning());
                return res.toString();
            }
            return errJson("不支持的控制命令: " + cmd);
        } catch (Throwable t) {
            String msg = t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
            return errJson("RPC 执行失败: " + msg);
        }
    }

    private static String listVirtualSessionsJson() throws Exception {
        pruneStaleAppSessions();
        JSONArray arr = new JSONArray();
        for (AppVirtualSession s : appSessions.values()) {
            if (!s.isAlive()) {
                continue;
            }
            JSONObject item = new JSONObject();
            item.put("pkg", s.pkg);
            item.put("label", s.label);
            item.put("displayId", s.displayId);
            item.put("port", s.port);
            item.put("width", s.currentWidth);
            item.put("height", s.currentHeight);
            item.put("agentManaged", s.agentManaged);
            item.put("muted", s.muted);
            item.put("audioMuteActive", ShellVirtualAudioMuter.isMuted(s.pkg) && ShellVirtualAudioMuter.isPolicyActive());
            arr.put(item);
        }
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("sessions", arr);
        out.put("count", arr.length());
        out.put("audioMuteBackend", ShellVirtualAudioMuter.statusSummary());
        return out.toString();
    }

    private static String setVirtualSessionMute(Context ctx, JSONObject args) throws Exception {
        pruneStaleAppSessions();
        AppVirtualSession target = findVirtualSession(ctx, args);
        if (target == null) {
            if (appSessions.size() == 1) {
                target = appSessions.values().iterator().next();
            } else {
                return errJson("未找到匹配的运行中虚拟屏会话");
            }
        }
        boolean muted = args.optBoolean("muted", args.optBoolean("mute", true));
        target.muted = muted;
        boolean applied;
        if (muted) {
            applied = ShellVirtualAudioMuter.mutePackage(ctx, target.pkg);
        } else {
            ShellVirtualAudioMuter.unmutePackage(target.pkg);
            applied = true;
        }
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("pkg", target.pkg);
        out.put("label", target.label);
        out.put("displayId", target.displayId);
        out.put("muted", target.muted);
        out.put("audioMuteActive", ShellVirtualAudioMuter.isMuted(target.pkg) && ShellVirtualAudioMuter.isPolicyActive());
        out.put("applied", applied);
        out.put("audioMuteBackend", ShellVirtualAudioMuter.statusSummary());
        return out.toString();
    }

    private static String showVirtualSessionOnMain(Context ctx, JSONObject args) throws Exception {
        pruneStaleAppSessions();
        AppVirtualSession target = findVirtualSession(ctx, args);
        if (target == null) {
            return errJson("未找到匹配的运行中虚拟屏会话");
        }
        target.touchActivity();
        boolean moved = ShellAppManager.movePackageToDefaultDisplay(target.pkg);
        if (!moved) {
            return errJson("无法将该应用迁回主屏: " + target.pkg);
        }
        // 任务迁回物理主屏后自动恢复音频并回收空虚拟屏会话（不会误删 Display #0 上的任务）
        ShellVirtualAudioMuter.unmutePackage(target.pkg);
        notifyAgentPipHideAsync(target.displayId);
        appSessions.remove(target.pkg, target);
        target.requestStopAndJoin();
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("pkg", target.pkg);
        out.put("label", target.label);
        out.put("displayId", Display.DEFAULT_DISPLAY);
        out.put("virtualClosed", true);
        return out.toString();
    }

    private static String closeVirtualIfMainForeground(Context ctx, JSONObject args) throws Exception {
        pruneStaleAppSessions();
        String pkg = args.optString("pkg", args.optString("app", "")).trim();
        if (pkg.isEmpty()) {
            return errJson("缺少 pkg 参数");
        }
        AppVirtualSession target = appSessions.get(pkg);
        if (target == null || !target.isAlive()) {
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("closed", false);
            return out.toString();
        }
        if (!target.isPastLaunchGracePeriod()) {
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("closed", false);
            out.put("reason", "launch_grace");
            return out.toString();
        }
        if (!ShellAppManager.isPackageForegroundOnDefaultDisplay(pkg)) {
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("closed", false);
            out.put("reason", "not_main_foreground");
            return out.toString();
        }
        Log.i(TAG, "检测到物理主屏已前台打开同应用 [" + pkg + "]，自动关闭虚拟屏 displayId=" + target.displayId);
        appSessions.remove(target.pkg, target);
        target.requestStopAndJoin();
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("closed", true);
        out.put("pkg", target.pkg);
        out.put("displayId", target.displayId);
        return out.toString();
    }

    private static String resizeVirtualSession(Context ctx, JSONObject args) throws Exception {
        pruneStaleAppSessions();
        AppVirtualSession target = findVirtualSession(ctx, args);
        if (target == null && appSessions.size() == 1) {
            target = appSessions.values().iterator().next();
        }
        if (target == null || !target.isAlive()) {
            return errJson("未找到匹配的运行中虚拟屏会话");
        }
        int reqW = args.optInt("width", 0);
        int reqH = args.optInt("height", 0);
        if (reqW <= 0 || reqH <= 0) {
            return errJson("缺少合法的 width / height 参数");
        }
        int[] applied = target.requestResize(reqW, reqH, 3000L);
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("pkg", target.pkg);
        out.put("label", target.label);
        out.put("displayId", target.displayId);
        out.put("port", target.port);
        out.put("width", applied[0]);
        out.put("height", applied[1]);
        return out.toString();
    }

    private static String closeVirtualSessions(Context ctx, JSONObject args) throws Exception {
        String query = args.optString("app",
                args.optString("pkg",
                        args.optString("package", ""))).trim();
        int displayId = args.optInt("displayId", -1);
        JSONArray closed = new JSONArray();
        if ("all".equalsIgnoreCase(query) || "*".equals(query)) {
            List<AppVirtualSession> list = new ArrayList<>(appSessions.values());
            for (AppVirtualSession s : list) {
                closed.put(s.pkg);
                s.requestStopAndJoin();
            }
            appSessions.clear();
        } else {
            AppVirtualSession target = findVirtualSession(ctx, args);
            if (target == null) {
                if (query.isEmpty() && displayId <= 0 && appSessions.size() == 1) {
                    target = appSessions.values().iterator().next();
                } else {
                    return errJson("未找到要关闭的虚拟屏会话");
                }
            }
            closed.put(target.pkg);
            appSessions.remove(target.pkg, target);
            target.requestStopAndJoin();
        }
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("closed", closed);
        return out.toString();
    }

    private static AppVirtualSession findVirtualSession(Context ctx, JSONObject args) {
        int displayId = args.optInt("displayId", -1);
        if (displayId > 0) {
            for (AppVirtualSession s : appSessions.values()) {
                if (s.isAlive() && s.displayId == displayId) {
                    return s;
                }
            }
        }
        String query = args.optString("app",
                args.optString("pkg",
                        args.optString("package",
                                args.optString("label", "")))).trim();
        if (!query.isEmpty()) {
            try {
                int asDisplay = Integer.parseInt(query);
                if (asDisplay > 0) {
                    for (AppVirtualSession s : appSessions.values()) {
                        if (s.isAlive() && s.displayId == asDisplay) {
                            return s;
                        }
                    }
                }
            } catch (NumberFormatException ignored) {
            }
            AppVirtualSession direct = appSessions.get(query);
            if (direct != null && direct.isAlive()) {
                return direct;
            }
            String resolved = ShellAppManager.resolvePackageByNameOrLabel(ctx, query);
            if (resolved != null) {
                AppVirtualSession byResolved = appSessions.get(resolved);
                if (byResolved != null && byResolved.isAlive()) {
                    return byResolved;
                }
            }
            for (AppVirtualSession s : appSessions.values()) {
                if (s.isAlive() && s.label.equalsIgnoreCase(query)) {
                    return s;
                }
            }
        }
        return null;
    }

    private static String buildShellStatusJson() throws Exception {
        pruneStaleAppSessions();
        ShellDisplayControl.DisplaySpec spec = ShellDisplayControl.queryDisplaySpec();
        JSONObject disp = new JSONObject();
        disp.put("width", spec.width);
        disp.put("height", spec.height);
        disp.put("dpi", spec.dpi);
        disp.put("rotation", spec.rotation);

        JSONArray vds = new JSONArray();
        for (AppVirtualSession s : appSessions.values()) {
            if (!s.isAlive()) continue;
            JSONObject item = new JSONObject();
            item.put("pkg", s.pkg);
            item.put("label", s.label);
            item.put("displayId", s.displayId);
            item.put("port", s.port);
            item.put("width", s.currentWidth);
            item.put("height", s.currentHeight);
            item.put("agentManaged", s.agentManaged);
            vds.put(item);
        }

        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("shellPrivileged", true);
        out.put("screenBlanked", ShellDisplayControl.isScreenBlanked());
        out.put("interactive", ShellDisplayControl.isInteractive());
        out.put("display", disp);
        out.put("virtualDisplays", vds);
        return out.toString();
    }

    private static String handleShellInput(Context ctx, JSONObject args) throws Exception {
        int displayId = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        String op = args.optString("operation", args.optString("action", "")).trim().toLowerCase();
        if (op.isEmpty()) {
            return errJson("缺少输入动作 operation");
        }

        ShellInputInjector injector;
        int w;
        int h;
        if (displayId > Display.DEFAULT_DISPLAY) {
            AppVirtualSession sess = null;
            for (AppVirtualSession s : appSessions.values()) {
                if (s.isAlive() && s.displayId == displayId) {
                    sess = s;
                    break;
                }
            }
            if (sess == null) {
                return errJson("目标虚拟屏不存在或已关闭: displayId=" + displayId);
            }
            sess.touchActivity();
            injector = sess.getOrCreateRpcInjector(ctx);
            w = sess.currentWidth;
            h = sess.currentHeight;
        } else {
            if (mainInputInjector == null) {
                mainInputInjector = new ShellInputInjector(ctx, Display.DEFAULT_DISPLAY);
            }
            injector = mainInputInjector;
            ShellDisplayControl.DisplaySpec spec = ShellDisplayControl.queryDisplaySpec();
            w = spec.width;
            h = spec.height;
        }

        if ("tap".equals(op) || "click".equals(op) || "long_press".equals(op) || "longtap".equals(op)) {
            int x = args.optInt("x", -1);
            int y = args.optInt("y", -1);
            if (x < 0 || y < 0) {
                return errJson("tap 缺少有效坐标 x/y");
            }
            boolean longPress = "long_press".equals(op) || "longtap".equals(op) || args.optBoolean("longPress", false);
            injector.tap(x, y, w, h, longPress);
        } else if ("swipe".equals(op)) {
            int x1 = args.optInt("x1", -1);
            int y1 = args.optInt("y1", -1);
            int x2 = args.optInt("x2", -1);
            int y2 = args.optInt("y2", -1);
            int dur = args.optInt("durationMs", 280);
            if (x1 < 0 || y1 < 0 || x2 < 0 || y2 < 0) {
                return errJson("swipe 缺少有效坐标 x1/y1/x2/y2");
            }
            injector.swipe(x1, y1, x2, y2, dur, w, h);
        } else if ("scroll".equals(op) || "scrollforward".equals(op) || "scrollbackward".equals(op)) {
            String dir = args.optString("direction",
                    "scrollbackward".equals(op) ? "up" : "down");
            injector.scrollDirection(dir, w, h);
        } else if ("type".equals(op) || "settext".equals(op) || "cleartext".equals(op)) {
            String text = "cleartext".equals(op) ? "" : args.optString("text", "");
            boolean clear = args.optBoolean("clear", "settext".equals(op) || "cleartext".equals(op));
            boolean submit = args.optBoolean("submit", false);
            if (clear) {
                injector.pressNamedKey("select_all");
                sleepQuietly(40L);
                injector.pressNamedKey("del");
                sleepQuietly(40L);
            }
            if (!text.isEmpty()) {
                ClipboardManager cm = getClipboard(ctx);
                if (cm != null) {
                    ShellClipboardBridge.applyRemote(cm, text);
                    sleepQuietly(60L);
                }
                injector.pressNamedKey("paste");
                sleepQuietly(80L);
            }
            if (submit) {
                injector.pressNamedKey("enter");
            }
        } else {
            if (!injector.pressNamedKey(op)) {
                return errJson("不支持的底层输入动作: " + op);
            }
        }

        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("method", "shell_input_manager");
        out.put("displayId", displayId);
        out.put("operation", op);
        return out.toString();
    }

    private static String handleShellScreencap(JSONObject args) throws Exception {
        int displayId = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        int maxEdge = Math.max(240, Math.min(2400, args.optInt("maxLongEdge", 960)));
        int quality = Math.max(20, Math.min(95, args.optInt("quality", 65)));

        Bitmap bmp;
        int screenW;
        int screenH;

        if (displayId > Display.DEFAULT_DISPLAY) {
            AppVirtualSession sess = null;
            for (AppVirtualSession s : appSessions.values()) {
                if (s.isAlive() && s.displayId == displayId) {
                    sess = s;
                    break;
                }
            }
            if (sess == null) {
                return errJson("目标虚拟屏不存在或已关闭: displayId=" + displayId);
            }
            sess.touchActivity();
            screenW = sess.currentWidth;
            screenH = sess.currentHeight;
            bmp = sess.captureFrame(maxEdge, 3500L);
            if (bmp == null) {
                return errJson("虚拟屏尚未渲染出可用帧");
            }
        } else {
            ShellDisplayControl.DisplaySpec spec = ShellDisplayControl.queryDisplaySpec();
            screenW = spec.width;
            screenH = spec.height;
            bmp = captureDefaultDisplayBitmap(maxEdge);
            if (bmp == null) {
                return errJson("主屏 screencap 截屏失败");
            }
        }

        try {
            ByteArrayOutputStream bos = new ByteArrayOutputStream();
            if (!bmp.compress(Bitmap.CompressFormat.JPEG, quality, bos)) {
                return errJson("截图 JPEG 压缩失败");
            }
            String b64 = Base64.encodeToString(bos.toByteArray(), Base64.NO_WRAP);
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("displayId", displayId);
            out.put("screenWidth", screenW);
            out.put("screenHeight", screenH);
            out.put("imageWidth", bmp.getWidth());
            out.put("imageHeight", bmp.getHeight());
            out.put("mime", "image/jpeg");
            out.put("imageBase64", b64);
            return out.toString();
        } finally {
            bmp.recycle();
        }
    }

    private static Bitmap captureDefaultDisplayBitmap(int maxEdge) {
        // Fast path: raw `screencap` (RGBA_8888 without PNG CPU compression: ~180ms vs ~2200ms on 2K OLED).
        Bitmap fast = captureDefaultDisplayRaw(maxEdge);
        if (fast != null) {
            return fast;
        }
        Process p = null;
        try {
            p = new ProcessBuilder("screencap", "-p").start();
            ByteArrayOutputStream raw = new ByteArrayOutputStream(256 * 1024);
            try (InputStream is = p.getInputStream()) {
                byte[] buf = new byte[32768];
                int n;
                while ((n = is.read(buf)) > 0) {
                    raw.write(buf, 0, n);
                }
            }
            p.waitFor(5, TimeUnit.SECONDS);
            byte[] png = raw.toByteArray();
            if (png.length < 16) {
                return null;
            }
            Bitmap full = BitmapFactory.decodeByteArray(png, 0, png.length);
            if (full == null) {
                return null;
            }
            int fw = full.getWidth();
            int fh = full.getHeight();
            float scale = Math.min(1.0f, maxEdge / (float) Math.max(1, Math.max(fw, fh)));
            if (scale >= 0.999f) {
                return full;
            }
            Bitmap scaled = Bitmap.createScaledBitmap(
                    full, Math.max(2, Math.round(fw * scale)), Math.max(2, Math.round(fh * scale)), true);
            if (scaled != full) {
                full.recycle();
            }
            return scaled;
        } catch (Throwable t) {
            Log.w(TAG, "captureDefaultDisplayBitmap failed: " + t.getMessage());
            return null;
        } finally {
            if (p != null) {
                p.destroy();
            }
        }
    }

    private static Bitmap captureDefaultDisplayRaw(int maxEdge) {
        Process p = null;
        try {
            p = new ProcessBuilder("screencap").start();
            ByteArrayOutputStream raw = new ByteArrayOutputStream(4 * 1024 * 1024);
            try (InputStream is = p.getInputStream()) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = is.read(buf)) > 0) {
                    raw.write(buf, 0, n);
                }
            }
            p.waitFor(4, TimeUnit.SECONDS);
            byte[] bytes = raw.toByteArray();
            if (bytes.length < 16) {
                return null;
            }
            int fw = readLeInt32(bytes, 0);
            int fh = readLeInt32(bytes, 4);
            int format = readLeInt32(bytes, 8);
            // PIXEL_FORMAT_RGBA_8888 == 1
            if (format != 1 || fw < 16 || fh < 16 || fw > 8192 || fh > 8192) {
                return null;
            }
            long expectedPixels = (long) fw * (long) fh * 4L;
            int headerLen = (int) (bytes.length - expectedPixels);
            // Android < 12 uses 12-byte header (w,h,fmt); Android 12+ adds 4-byte colorSpace (16 bytes).
            if (headerLen != 12 && headerLen != 16) {
                return null;
            }
            float scale = Math.min(1.0f, maxEdge / (float) Math.max(1, Math.max(fw, fh)));
            int dstW = Math.max(2, Math.round(fw * scale));
            int dstH = Math.max(2, Math.round(fh * scale));
            int[] argb = new int[dstW * dstH];
            for (int y = 0; y < dstH; y++) {
                int sy = Math.min(fh - 1, (int) ((long) y * fh / dstH));
                int srcRowOff = headerLen + sy * fw * 4;
                int dstRowOff = y * dstW;
                for (int x = 0; x < dstW; x++) {
                    int sx = Math.min(fw - 1, (int) ((long) x * fw / dstW));
                    int off = srcRowOff + (sx << 2);
                    int r = bytes[off] & 0xFF;
                    int g = bytes[off + 1] & 0xFF;
                    int b = bytes[off + 2] & 0xFF;
                    int a = bytes[off + 3] & 0xFF;
                    argb[dstRowOff + x] = (a << 24) | (r << 16) | (g << 8) | b;
                }
            }
            return Bitmap.createBitmap(argb, dstW, dstH, Bitmap.Config.ARGB_8888);
        } catch (Throwable t) {
            Log.w(TAG, "captureDefaultDisplayRaw fallback: " + t.getMessage());
            return null;
        } finally {
            if (p != null) {
                p.destroy();
            }
        }
    }

    private static int readLeInt32(byte[] b, int off) {
        return (b[off] & 0xFF)
                | ((b[off + 1] & 0xFF) << 8)
                | ((b[off + 2] & 0xFF) << 16)
                | ((b[off + 3] & 0xFF) << 24);
    }

    private static void pruneStaleAppSessions() {
        List<String> stale = new ArrayList<>();
        for (ConcurrentHashMap.Entry<String, AppVirtualSession> e : appSessions.entrySet()) {
            if (!e.getValue().isAlive()) {
                stale.add(e.getKey());
            }
        }
        for (String k : stale) {
            appSessions.remove(k);
        }
    }

    private static String openOrReuseAppWindow(
            Context ctx,
            String pkg,
            int preferredTaskId,
            boolean agentManaged,
            boolean showPip,
            boolean muteAudio) {
        synchronized (APP_LOCK) {
            pruneStaleAppSessions();

            AppVirtualSession existing = appSessions.get(pkg);
            if (existing != null && existing.isAlive()) {
                if (agentManaged) {
                    existing.promoteToAgentManaged();
                }
                existing.touchActivity();
                existing.markLaunchedNow();
                existing.muted = muteAudio;
                boolean muteActive = false;
                if (muteAudio) {
                    muteActive = ShellVirtualAudioMuter.mutePackage(ctx, pkg);
                } else {
                    ShellVirtualAudioMuter.unmutePackage(pkg);
                }
                String launchErr = ShellAppManager.launchOrMoveAppToDisplay(
                        ctx, pkg, preferredTaskId, existing.displayId);
                if (launchErr != null) {
                    return errJson(launchErr);
                }
                String label = ShellAppManager.resolveAppLabel(ctx, pkg);
                if (showPip) {
                    notifyAgentPipShowAsync(
                            existing.displayId, existing.port, pkg, label,
                            existing.currentWidth, existing.currentHeight, muteAudio);
                }
                return "{\"ok\":true,\"port\":" + existing.port
                        + ",\"pkg\":\"" + ShellAppManager.escapeJson(pkg)
                        + "\",\"label\":\"" + ShellAppManager.escapeJson(label)
                        + "\",\"display_id\":" + existing.displayId
                        + ",\"displayId\":" + existing.displayId
                        + ",\"width\":" + existing.currentWidth
                        + ",\"height\":" + existing.currentHeight
                        + ",\"muted\":" + muteAudio
                        + ",\"audioMuteActive\":" + muteActive
                        + ",\"audioMuteBackend\":\"" + ShellAppManager.escapeJson(ShellVirtualAudioMuter.statusSummary())
                        + "\",\"pipAutoShown\":" + showPip
                        + ",\"reused\":true}";
            }

            if (appSessions.size() >= MAX_APP_SESSIONS) {
                return errJson("最多同时打开 " + MAX_APP_SESSIONS + " 个独立应用小窗，请先关闭其中一个");
            }

            String label = ShellAppManager.resolveAppLabel(ctx, pkg);
            boolean muteActive = false;
            if (muteAudio) {
                muteActive = ShellVirtualAudioMuter.mutePackage(ctx, pkg);
            }
            AppVirtualSession session;
            try {
                session = AppVirtualSession.start(ctx, pkg, label, preferredTaskId, agentManaged);
                session.muted = muteAudio;
            } catch (Throwable t) {
                ShellVirtualAudioMuter.unmutePackage(pkg);
                return errJson(t.getMessage() != null ? t.getMessage() : "创建独立应用小窗失败");
            }
            appSessions.put(pkg, session);

            String launchErr = ShellAppManager.launchOrMoveAppToDisplay(
                    ctx, pkg, preferredTaskId, session.displayId);
            if (launchErr != null) {
                appSessions.remove(pkg, session);
                session.requestStopAndJoin();
                ShellVirtualAudioMuter.unmutePackage(pkg);
                return errJson(launchErr);
            }

            if (showPip) {
                notifyAgentPipShowAsync(
                        session.displayId, session.port, pkg, label,
                        session.currentWidth, session.currentHeight, muteAudio);
            }

            return "{\"ok\":true,\"port\":" + session.port
                    + ",\"pkg\":\"" + ShellAppManager.escapeJson(pkg)
                    + "\",\"label\":\"" + ShellAppManager.escapeJson(label)
                    + "\",\"display_id\":" + session.displayId
                    + ",\"displayId\":" + session.displayId
                    + ",\"width\":" + session.currentWidth
                    + ",\"height\":" + session.currentHeight
                    + ",\"muted\":" + muteAudio
                    + ",\"audioMuteActive\":" + muteActive
                    + ",\"audioMuteBackend\":\"" + ShellAppManager.escapeJson(ShellVirtualAudioMuter.statusSummary())
                    + "\",\"pipAutoShown\":" + showPip
                    + ",\"reused\":false}";
        }
    }

    private static void notifyAgentPipShowAsync(
            int displayId, int port, String pkg, String label, int width, int height, boolean muted) {
        Thread t = new Thread(() -> {
            try {
                JSONObject pipArgs = new JSONObject();
                pipArgs.put("action", "show");
                pipArgs.put("displayId", displayId);
                pipArgs.put("port", port);
                pipArgs.put("pkg", pkg);
                pipArgs.put("label", label);
                pipArgs.put("width", width);
                pipArgs.put("height", height);
                pipArgs.put("interactive", true);
                pipArgs.put("muted", muted);
                JSONObject req = new JSONObject();
                req.put("cmd", "virtual.pip");
                req.put("arguments", pipArgs);
                sendAgentLoopbackRpc(req.toString(), 3000);
            } catch (Throwable ignored) {
            }
        }, "moralink-pip-autoshow");
        t.setDaemon(true);
        t.start();
    }

    private static void notifyAgentPipHideAsync(int displayId) {
        if (displayId <= 0) {
            return;
        }
        Thread t = new Thread(() -> {
            try {
                JSONObject pipArgs = new JSONObject();
                pipArgs.put("action", "hide_if_match");
                pipArgs.put("displayId", displayId);
                JSONObject req = new JSONObject();
                req.put("cmd", "virtual.pip");
                req.put("arguments", pipArgs);
                sendAgentLoopbackRpc(req.toString(), 2000);
            } catch (Throwable ignored) {
            }
        }, "moralink-pip-autohide");
        t.setDaemon(true);
        t.start();
    }

    private static void sendAgentLoopbackRpc(String jsonBody, int timeoutMs) {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", 46557), Math.min(timeoutMs, 1500));
            s.setSoTimeout(timeoutMs);
            OutputStream out = s.getOutputStream();
            out.write(("RPC " + jsonBody.replace('\n', ' ').replace('\r', ' ') + "\n")
                    .getBytes(StandardCharsets.UTF_8));
            out.flush();
            BufferedReader br = new BufferedReader(
                    new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
            br.readLine();
        } catch (Throwable ignored) {
        }
    }

    private static void stopAllAppSessions() {
        List<AppVirtualSession> list = new ArrayList<>(appSessions.values());
        for (AppVirtualSession s : list) {
            s.requestStopAndJoin();
        }
        appSessions.clear();
    }

    private static void actionAndFileLoop(Context ctx, long h, ShellInputInjector injector) {
        int[] act = new int[7];
        ClipboardManager cm = getClipboard(ctx);
        while (!stopping && hostHandle == h) {
            String remoteClip = NativeBridge.hostTakeClipboard(h);
            if (remoteClip != null && !remoteClip.isEmpty() && cm != null) {
                ShellClipboardBridge.applyRemote(cm, remoteClip);
            }
            String recvFile = NativeBridge.hostTakeReceivedFile(h);
            if (recvFile != null && !recvFile.isEmpty()) {
                handleReceivedFile(recvFile);
            }
            if (NativeBridge.hostPopAction(h, act, 80)) {
                String clipNow = NativeBridge.hostTakeClipboard(h);
                if (clipNow != null && !clipNow.isEmpty() && cm != null) {
                    ShellClipboardBridge.applyRemote(cm, clipNow);
                }
                ShellDisplayControl.DisplaySpec spec = ShellDisplayControl.queryDisplaySpec();
                injector.dispatchAction(act, spec.width, spec.height);
            }
        }
    }

    private static void handleReceivedFile(String pathStr) {
        try {
            runCommandQuiet(
                    "am", "broadcast",
                    "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE",
                    "-d", "file://" + pathStr);
            if (pathStr.toLowerCase().endsWith(".apk")) {
                File src = new File(pathStr);
                if (src.isFile()) {
                    File staging = new File("/data/local/tmp/moralink_drop_install.apk");
                    try (FileInputStream in = new FileInputStream(src);
                         FileOutputStream out = new FileOutputStream(staging)) {
                        byte[] buf = new byte[65536];
                        int n;
                        while ((n = in.read(buf)) > 0) {
                            out.write(buf, 0, n);
                        }
                    }
                    runCommandQuiet("cmd", "package", "install", "-r", staging.getAbsolutePath());
                    ShellAppManager.invalidateCache();
                    // 清理临时安装拷贝，保留用户 Download/MoraLink 内的原文件
                    //noinspection ResultOfMethodCallIgnored
                    staging.delete();
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "处理接收文件通知失败: " + t.getMessage());
        }
    }

    private static void runSessionSupervisor(long h) {
        long[] stats = new long[10];
        boolean wasConnected = false;
        while (!stopping && hostHandle == h) {
            if (!NativeBridge.hostStats(h, stats)) {
                break;
            }
            boolean connected = stats[0] != 0;
            if (connected) {
                wasConnected = true;
                runActiveStreamingSession(h);
                ShellDisplayControl.restoreScreenPowerIfNeeded();
                continue;
            }
            if (wasConnected) {
                wasConnected = false;
                ShellDisplayControl.restoreScreenPowerIfNeeded();
            }
            sleepQuietly(40L);
        }
    }

    private static void runActiveStreamingSession(long h) {
        try {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_DISPLAY);
        } catch (Throwable ignored) {
        }
        sendToAgentControl("WIFI_LOCK_ON\n");
        // 确保 Android 内部逻辑合成处于交互唤醒状态（物理背光仍可通过息屏控机关闭）
        if (!ShellDisplayControl.isInteractive()) {
            try {
                new ShellInputInjector(ShellWorkarounds.getFakeContext())
                        .injectKeyPress(KeyEvent.KEYCODE_WAKEUP, 0);
                sleepQuietly(120L);
            } catch (Throwable ignored) {
            }
        }

        final Object frameSync = new Object();
        final AtomicBoolean frameAvailable = new AtomicBoolean(false);
        final AtomicBoolean displayChanged = new AtomicBoolean(false);
        final AtomicBoolean active = new AtomicBoolean(true);

        HandlerThread stThread = new HandlerThread("moralink-shell-st");
        stThread.start();
        Handler stHandler = new Handler(stThread.getLooper());
        Object displayListener = ShellDisplayControl.registerDisplayListener(stHandler, () -> {
            displayChanged.set(true);
            synchronized (frameSync) {
                frameSync.notifyAll();
            }
        });

        final SurfaceTexture.OnFrameAvailableListener frameListener = st -> {
            frameAvailable.set(true);
            synchronized (frameSync) {
                frameSync.notifyAll();
            }
        };

        MediaCodec enc = null;
        Surface encSurf = null;
        EglSurfaceRenderer renderer = null;
        ShellDisplayControl.MirrorHandle mirror = null;
        Thread drainThread = null;
        AtomicBoolean drainActive = new AtomicBoolean(false);
        AtomicReference<Throwable> drainErr = new AtomicReference<>(null);
        long[] stats = new long[10];

        try {
            ShellDisplayControl.DisplaySpec spec = ShellDisplayControl.queryDisplaySpec();
            int curPhysW = spec.width;
            int curPhysH = spec.height;
            int[] dimsOut = new int[2];
            enc = HostForegroundService.createEncoderWithFallback(
                    curPhysW, curPhysH, DEFAULT_FPS, DEFAULT_BITRATE, dimsOut);
            int curEncW = dimsOut[0];
            int curEncH = dimsOut[1];
            NativeBridge.hostUpdateGeometry(h, curEncW, curEncH, curPhysW, curPhysH);

            encSurf = enc.createInputSurface();
            enc.start();
            drainActive.set(true);
            drainThread = startEncoderDrainThread(enc, h, active, drainActive, drainErr, frameSync);

            renderer = EglSurfaceRenderer.createForExternalCapture(
                    encSurf, curEncW, curEncH, stHandler, frameListener);
            mirror = ShellDisplayControl.createMirrorDisplay(
                    "MoraLinkShell", curEncW, curEncH, renderer.getCaptureSurface());

            boolean hasLatchedFrame = false;
            boolean dirtyFrame = false;
            boolean pendingIdr = true;
            boolean pokedInitial = false;
            boolean settleIdrArmed = false;
            int motionFrames = 0;
            long startNs = System.nanoTime();
            long lastSwapNs = 0L;
            long lastNewFrameNs = 0L;
            long lastSettleIdrNs = 0L;
            int activeTargetFps = DEFAULT_FPS;

            while (!stopping && hostHandle == h) {
                if (!NativeBridge.hostStats(h, stats) || stats[0] == 0) {
                    break;
                }
                Throwable asyncErr = drainErr.get();
                if (asyncErr != null) {
                    throw asyncErr;
                }

                if (displayChanged.getAndSet(false)) {
                    ShellDisplayControl.DisplaySpec nextSpec = ShellDisplayControl.queryDisplaySpec();
                    int[] nextDims = HostRuntime.computeAlignedDims(nextSpec.width, nextSpec.height, 2400);
                    if (nextSpec.width != curPhysW || nextSpec.height != curPhysH
                            || nextDims[0] != curEncW || nextDims[1] != curEncH) {
                        if (mirror != null) {
                            mirror.release();
                            mirror = null;
                        }
                        if (renderer != null) {
                            renderer.release();
                            renderer = null;
                        }
                        drainActive.set(false);
                        joinQuietly(drainThread);
                        drainThread = null;
                        try {
                            enc.stop();
                        } catch (Throwable ignored) {
                        }
                        try {
                            enc.release();
                        } catch (Throwable ignored) {
                        }
                        enc = null;
                        try {
                            encSurf.release();
                        } catch (Throwable ignored) {
                        }
                        encSurf = null;

                        int[] rebuilt = new int[2];
                        enc = HostForegroundService.createEncoderWithFallback(
                                nextSpec.width, nextSpec.height, DEFAULT_FPS, DEFAULT_BITRATE, rebuilt);
                        curPhysW = nextSpec.width;
                        curPhysH = nextSpec.height;
                        curEncW = rebuilt[0];
                        curEncH = rebuilt[1];
                        encSurf = enc.createInputSurface();
                        enc.start();

                        drainErr.set(null);
                        drainActive.set(true);
                        drainThread = startEncoderDrainThread(enc, h, active, drainActive, drainErr, frameSync);

                        renderer = EglSurfaceRenderer.createForExternalCapture(
                                encSurf, curEncW, curEncH, stHandler, frameListener);
                        mirror = ShellDisplayControl.createMirrorDisplay(
                                "MoraLinkShell", curEncW, curEncH, renderer.getCaptureSurface());
                        NativeBridge.hostUpdateGeometry(h, curEncW, curEncH, curPhysW, curPhysH);

                        frameAvailable.set(false);
                        hasLatchedFrame = false;
                        dirtyFrame = false;
                        pendingIdr = true;
                        pokedInitial = false;
                        settleIdrArmed = false;
                        startNs = System.nanoTime();
                        lastSwapNs = 0L;
                        lastNewFrameNs = 0L;
                    }
                }

                int pendingFps = NativeBridge.hostTakeFpsUpdate(h);
                if (pendingFps >= 15 && pendingFps <= MAX_DYNAMIC_FPS) {
                    activeTargetFps = pendingFps;
                } else if (stats[3] > 0) {
                    activeTargetFps = (int) Math.max(15, Math.min(MAX_DYNAMIC_FPS, stats[3]));
                }
                long framePeriodNs = 1_000_000_000L / Math.max(1, activeTargetFps);
                long marginNs = Math.min(1_500_000L, framePeriodNs / 6L);
                long minFrameIntervalNs = Math.max(2_000_000L, framePeriodNs - marginNs);

                synchronized (frameSync) {
                    if (!frameAvailable.get() && !displayChanged.get()
                            && !stopping && drainErr.get() == null) {
                        long waitMs;
                        if (hasLatchedFrame && pendingIdr) {
                            waitMs = 2L;
                        } else if (hasLatchedFrame && dirtyFrame && lastSwapNs != 0L) {
                            long remNs = minFrameIntervalNs - (System.nanoTime() - lastSwapNs);
                            waitMs = remNs > 0L ? Math.max(1L, (remNs + 999_999L) / 1_000_000L) : 1L;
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
                if (stopping || drainErr.get() != null) {
                    break;
                }

                long nowNs = System.nanoTime();
                boolean gotNew = frameAvailable.getAndSet(false);
                if (gotNew) {
                    renderer.latchTexImage();
                    hasLatchedFrame = true;
                    dirtyFrame = true;
                    lastNewFrameNs = nowNs;
                    motionFrames++;
                    if (motionFrames >= 24) {
                        settleIdrArmed = true;
                    }
                } else if (!hasLatchedFrame
                        && !pokedInitial
                        && mirror != null
                        && (nowNs - startNs) >= 80_000_000L) {
                    pokedInitial = true;
                    mirror.pokeInitialFrame(curEncW, curEncH, spec.dpi);
                } else if (hasLatchedFrame
                        && settleIdrArmed
                        && (nowNs - lastNewFrameNs) >= 350_000_000L
                        && (nowNs - lastSettleIdrNs) >= 10_000_000_000L) {
                    settleIdrArmed = false;
                    motionFrames = 0;
                    lastSettleIdrNs = nowNs;
                    pendingIdr = true;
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
                if (nextFps >= 15 && nextFps <= MAX_DYNAMIC_FPS) {
                    activeTargetFps = nextFps;
                    long nextPeriodNs = 1_000_000_000L / Math.max(1, activeTargetFps);
                    long nextMarginNs = Math.min(1_500_000L, nextPeriodNs / 6L);
                    minFrameIntervalNs = Math.max(2_000_000L, nextPeriodNs - nextMarginNs);
                }

                boolean keepaliveDue = hasLatchedFrame
                        && (lastSwapNs == 0L || (nowNs - lastSwapNs) >= 250_000_000L);
                boolean idrReady = pendingIdr && hasLatchedFrame;
                boolean pacedNewReady = dirtyFrame && hasLatchedFrame
                        && (lastSwapNs == 0L || (nowNs - lastSwapNs) >= minFrameIntervalNs);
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
            Log.e(TAG, "Shell 免弹窗硬编采集会话异常: " + t.getMessage(), t);
            sleepQuietly(150L);
        } finally {
            sendToAgentControl("WIFI_LOCK_OFF\n");
            active.set(false);
            drainActive.set(false);
            ShellDisplayControl.unregisterDisplayListener(displayListener);
            joinQuietly(drainThread);
            if (mirror != null) {
                mirror.release();
            }
            if (renderer != null) {
                try {
                    renderer.release();
                } catch (Throwable ignored) {
                }
            }
            if (enc != null) {
                try {
                    enc.stop();
                } catch (Throwable ignored) {
                }
                try {
                    enc.release();
                } catch (Throwable ignored) {
                }
            }
            if (encSurf != null) {
                try {
                    encSurf.release();
                } catch (Throwable ignored) {
                }
            }
            stThread.quitSafely();
        }
    }

    private static Thread startEncoderDrainThread(
            MediaCodec codec,
            long hostH,
            AtomicBoolean sessionActive,
            AtomicBoolean drainActive,
            AtomicReference<Throwable> drainErr,
            Object frameSync) {
        Thread t = new Thread(() -> {
            try {
                android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY);
            } catch (Throwable ignored) {
            }
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            try {
                while (!stopping && sessionActive.get() && drainActive.get()) {
                    int idx = codec.dequeueOutputBuffer(info, 10_000);
                    if (idx < 0) {
                        continue;
                    }
                    try {
                        if (info.size > 0 && !stopping && sessionActive.get() && drainActive.get()) {
                            ByteBuffer buf = codec.getOutputBuffer(idx);
                            if (buf != null) {
                                boolean isCodecConfig = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0;
                                boolean isIdr = (info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0;
                                NativeBridge.hostSubmitVideo(
                                        hostH, buf, info.offset, info.size,
                                        info.presentationTimeUs, isIdr, isCodecConfig);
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
                if (!stopping && sessionActive.get() && drainActive.get()) {
                    drainErr.compareAndSet(null, err);
                    synchronized (frameSync) {
                        frameSync.notifyAll();
                    }
                }
            }
        }, "moralink-shell-enc-out");
        t.start();
        return t;
    }

    private static final class ShellClipboardBridge {
        private final ClipboardManager cm;
        private final long hostHandle;
        private volatile boolean active = true;
        private static volatile String lastText = "";
        private Thread poller;

        ShellClipboardBridge(Context ctx, long hostHandle) {
            this.cm = getClipboard(ctx);
            this.hostHandle = hostHandle;
        }

        void start() {
            if (cm == null) {
                return;
            }
            poller = new Thread(() -> {
                while (!stopping && active) {
                    try {
                        ClipData clip = cm.getPrimaryClip();
                        if (clip != null && clip.getItemCount() > 0) {
                            CharSequence cs = clip.getItemAt(0).getText();
                            String cur = cs != null ? cs.toString() : "";
                            if (!cur.isEmpty() && !cur.equals(lastText)) {
                                lastText = cur;
                                NativeBridge.hostOfferClipboard(hostHandle, cur);
                            }
                        }
                    } catch (Throwable ignored) {
                    }
                    sleepQuietly(250L);
                }
            }, "moralink-shell-clip");
            poller.setDaemon(true);
            poller.start();
        }

        void stop() {
            active = false;
            joinQuietly(poller);
        }

        static void applyRemote(ClipboardManager cm, String text) {
            if (cm == null || text == null || text.equals(lastText)) {
                return;
            }
            try {
                lastText = text;
                cm.setPrimaryClip(ClipData.newPlainText("MoraLink", text));
            } catch (Throwable ignored) {
            }
        }
    }

    private static ClipboardManager getClipboard(Context ctx) {
        try {
            return (ClipboardManager) ctx.getSystemService(Context.CLIPBOARD_SERVICE);
        } catch (Throwable ignored) {
            return null;
        }
    }

    @SuppressLint("HardwareIds")
    private static String readAndroidId(Context ctx) {
        try {
            String id = Settings.Secure.getString(ctx.getContentResolver(), Settings.Secure.ANDROID_ID);
            if (id != null && !id.trim().isEmpty()) {
                return id.trim();
            }
        } catch (Throwable ignored) {
        }
        return ShellWorkarounds.friendlyDeviceName();
    }

    private static boolean isRunning() {
        try (LocalSocket s = new LocalSocket()) {
            s.connect(new LocalSocketAddress(CONTROL_SOCKET, LocalSocketAddress.Namespace.ABSTRACT));
            return true;
        } catch (Throwable ignored) {
        }
        // Cross-SELinux-domain fallback (e.g. `u:r:shell:s0` probing `u:r:magisk:s0` instance)
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", SHELL_LOOPBACK_PORT), 250);
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static boolean sendControl(String msg) {
        try (LocalSocket s = new LocalSocket()) {
            s.connect(new LocalSocketAddress(CONTROL_SOCKET, LocalSocketAddress.Namespace.ABSTRACT));
            OutputStream out = s.getOutputStream();
            out.write(msg.getBytes(StandardCharsets.UTF_8));
            out.flush();
            return true;
        } catch (Throwable ignored) {
        }
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", SHELL_LOOPBACK_PORT), 400);
            OutputStream out = s.getOutputStream();
            out.write(msg.getBytes(StandardCharsets.UTF_8));
            out.flush();
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static void stopAppServices() {
        // Release UDP :16890 cleanly via AgentControlServer without killing StandbyHostService,
        // which keeps MoraLink's zero-trust NodeRuntime & PeerLink Ch1 in foreground priority
        // so Android's cached-app freezer never throttles or freezes the P2P tunnel.
        // If OEM freezer (e.g. ColorOS Hans) has frozen the APK process, TCP accept sits queued
        // until a synchronous Binder call (content query) unfreezes the process.
        if (!sendToAgentControlWaitReply("RELEASE_PORT\n", 350)) {
            wakeAppProcess();
            sendToAgentControlWaitReply("RELEASE_PORT\n", 1200);
        }
        runCommandQuiet("cmd", "activity", "stop-service", "ai.astmora.moralink/.HostForegroundService");
        sleepQuietly(120L);
    }

    private static void wakeAppProcess() {
        // Synchronous Binder ContentProvider ping silently unfreezes OEM-frozen app processes
        // without launching any Activity or disturbing the user's current screen.
        runCommandQuiet("content", "query", "--uri", "content://ai.astmora.moralink.shizuku");
    }

    private static boolean sendToAgentControlWaitReply(String msg, int readTimeoutMs) {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", AGENT_LOOPBACK_PORT), Math.min(readTimeoutMs, 600));
            s.setSoTimeout(Math.max(150, readTimeoutMs));
            OutputStream out = s.getOutputStream();
            out.write(msg.getBytes(StandardCharsets.UTF_8));
            out.flush();
            BufferedReader br = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
            String reply = br.readLine();
            return reply != null && reply.trim().startsWith("OK");
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static boolean isAgentRunning() {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", AGENT_LOOPBACK_PORT), 400);
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static boolean sendToAgentControl(String msg) {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", AGENT_LOOPBACK_PORT), 600);
            OutputStream out = s.getOutputStream();
            out.write(msg.getBytes(StandardCharsets.UTF_8));
            out.flush();
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    /**
     * 唤醒 MoraLink APK 进程以启动本机 Agent 控制套接字（不绕过系统无障碍/受限设置授权）。
     */
    private static void ensureAppAgentReady() {
        try {
            if (!isAgentRunning()) {
                runCommandQuiet(
                        "am", "broadcast",
                        "-n", "ai.astmora.moralink/.AgentWakeReceiver",
                        "-a", "ai.astmora.moralink.WAKE_AGENT");
            }
            // Ensure StandbyHostService stays in foreground priority so NodeRuntime + Ch1 P2P
            // are never demoted to /background or frozen by Android's cached-app freezer.
            runCommandQuiet(
                    "am", "start-foreground-service",
                    "-n", "ai.astmora.moralink/.StandbyHostService",
                    "-a", "ai.astmora.moralink.STANDBY_START");
        } catch (Throwable t) {
            Log.w(TAG, "ensureAppAgentReady skipped: " + t.getMessage());
        }
    }

    private static String runCommandOutput(String... argv) {
        Process p = null;
        try {
            p = new ProcessBuilder(argv).redirectErrorStream(true).start();
            StringBuilder sb = new StringBuilder();
            try (BufferedReader br = new BufferedReader(
                    new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = br.readLine()) != null) {
                    if (sb.length() > 0) sb.append('\n');
                    sb.append(line);
                }
            }
            p.waitFor(4, TimeUnit.SECONDS);
            return sb.toString();
        } catch (Throwable ignored) {
            return "";
        } finally {
            if (p != null) {
                p.destroy();
            }
        }
    }

    private static void runCommandQuiet(String... argv) {
        Process p = null;
        try {
            p = new ProcessBuilder(argv).redirectErrorStream(true).start();
            p.waitFor();
        } catch (Throwable ignored) {
        } finally {
            if (p != null) {
                p.destroy();
            }
        }
    }

    private static void sleepQuietly(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    private static void joinQuietly(Thread t) {
        if (t != null && t != Thread.currentThread()) {
            try {
                t.join(800);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private static MediaCodec createAppEncoderWithFallback(
            int physW, int physH, int[] outDims) throws Exception {
        int[] edges = new int[] { APP_MAX_EDGE, 2160, 1920, 1600, 1280 };
        Exception lastErr = null;
        for (int edge : edges) {
            int[] dims = HostRuntime.computeAlignedDims(physW, physH, edge);
            try {
                MediaCodec codec = HostForegroundService.createHardwareAvcEncoder(
                        dims[0], dims[1], APP_FPS, APP_BITRATE);
                outDims[0] = dims[0];
                outDims[1] = dims[1];
                return codec;
            } catch (Exception e) {
                lastErr = e;
            } catch (Throwable t) {
                lastErr = new Exception(t);
            }
        }
        throw lastErr != null ? lastErr : new IllegalStateException("无法创建应用窗口硬件编码器");
    }

    private static final class AppVirtualSession {
        final String pkg;
        final String label;
        final int lastTaskId;
        volatile boolean agentManaged;
        volatile boolean muted = true;
        volatile int displayId = -1;
        volatile int port = 0;
        volatile long hostH = 0;
        volatile int currentWidth = 0;
        volatile int currentHeight = 0;
        volatile long lastActivityMs = System.currentTimeMillis();
        private volatile boolean stopRequested = false;
        private volatile boolean alive = true;
        private Thread sessionThread;
        private final Object frameSync = new Object();
        private final Object capReqLock = new Object();
        private volatile int pendingCapMaxEdge = 0;
        private volatile CountDownLatch pendingCapLatch = null;
        private volatile Bitmap pendingCapBitmap = null;
        private volatile ShellInputInjector rpcInjector = null;

        private volatile long lastLaunchMs = System.currentTimeMillis();
        private final Object resizeReqLock = new Object();
        private volatile int pendingResizeW = 0;
        private volatile int pendingResizeH = 0;
        private volatile CountDownLatch pendingResizeLatch = null;

        private AppVirtualSession(String pkg, String label, int lastTaskId, boolean agentManaged) {
            this.pkg = pkg;
            this.label = label;
            this.lastTaskId = lastTaskId;
            this.agentManaged = agentManaged;
            this.lastLaunchMs = System.currentTimeMillis();
        }

        void markLaunchedNow() {
            this.lastLaunchMs = System.currentTimeMillis();
        }

        boolean isPastLaunchGracePeriod() {
            return (System.currentTimeMillis() - this.lastLaunchMs) >= 2_500L;
        }

        void promoteToAgentManaged() {
            this.agentManaged = true;
            touchActivity();
        }

        void touchActivity() {
            this.lastActivityMs = System.currentTimeMillis();
        }

        synchronized ShellInputInjector getOrCreateRpcInjector(Context ctx) {
            if (rpcInjector == null) {
                rpcInjector = new ShellInputInjector(ctx, displayId);
            }
            return rpcInjector;
        }

        Bitmap captureFrame(int maxLongEdge, long timeoutMs) {
            touchActivity();
            synchronized (capReqLock) {
                CountDownLatch latch = new CountDownLatch(1);
                pendingCapBitmap = null;
                pendingCapMaxEdge = maxLongEdge;
                pendingCapLatch = latch;
                synchronized (frameSync) {
                    frameSync.notifyAll();
                }
                try {
                    latch.await(Math.max(500L, timeoutMs), TimeUnit.MILLISECONDS);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                } finally {
                    pendingCapLatch = null;
                }
                Bitmap out = pendingCapBitmap;
                pendingCapBitmap = null;
                return out;
            }
        }

        int[] requestResize(int reqW, int reqH, long timeoutMs) {
            touchActivity();
            int safeW = Math.max(480, Math.min(2400, reqW));
            int safeH = Math.max(480, Math.min(2400, reqH));
            int[] aligned = HostRuntime.computeAlignedDims(safeW, safeH, APP_MAX_EDGE);
            int targetW = Math.max(480, (aligned[0] / 16) * 16);
            int targetH = Math.max(480, (aligned[1] / 16) * 16);

            // 若应用声明了固定方向（如锁竖屏的设置/抖音），跨方向拖拽时自动收敛到无黑边极限画布：
            // 锁竖屏最宽给 1:1 正方形（Android 判定为 port，100% 铺满无左右黑边）；
            // 锁横屏最高给宽略大于高的近正方形（保持 land，100% 铺满无上下黑边）。
            if (targetW > targetH) {
                int lock = ShellAppManager.queryTopActivityOrientationLock(displayId);
                if (lock == ShellAppManager.ORIENTATION_LOCK_PORTRAIT) {
                    int side = Math.max(480, Math.min(1280, Math.max(targetW, targetH)));
                    side = (side / 16) * 16;
                    targetW = side;
                    targetH = side;
                    Log.i(TAG, "检测到锁竖屏应用 [" + pkg + "]，横幅重排收敛至无黑边 1:1 画布: "
                            + targetW + "x" + targetH);
                }
            } else if (targetH > targetW) {
                int lock = ShellAppManager.queryTopActivityOrientationLock(displayId);
                if (lock == ShellAppManager.ORIENTATION_LOCK_LANDSCAPE) {
                    int side = Math.max(512, Math.min(1280, Math.max(targetW, targetH)));
                    side = (side / 16) * 16;
                    targetW = side;
                    targetH = Math.max(480, side - 16);
                    Log.i(TAG, "检测到锁横屏应用 [" + pkg + "]，竖幅重排收敛至无黑边横幅画布: "
                            + targetW + "x" + targetH);
                }
            }

            if (targetW == currentWidth && targetH == currentHeight) {
                return new int[] { currentWidth, currentHeight };
            }
            synchronized (resizeReqLock) {
                CountDownLatch latch = new CountDownLatch(1);
                pendingResizeW = targetW;
                pendingResizeH = targetH;
                pendingResizeLatch = latch;
                synchronized (frameSync) {
                    frameSync.notifyAll();
                }
                try {
                    latch.await(Math.max(500L, timeoutMs), TimeUnit.MILLISECONDS);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                } finally {
                    pendingResizeLatch = null;
                }
                return new int[] { currentWidth, currentHeight };
            }
        }

        boolean isAlive() {
            return alive && !stopRequested && !stopping;
        }

        void requestStopAndJoin() {
            stopRequested = true;
            synchronized (frameSync) {
                frameSync.notifyAll();
            }
            joinQuietly(sessionThread);
        }

        static AppVirtualSession start(
                Context ctx, String pkg, String label, int preferredTaskId, boolean agentManaged) throws Exception {
            AppVirtualSession sess = new AppVirtualSession(pkg, label, preferredTaskId, agentManaged);
            CountDownLatch ready = new CountDownLatch(1);
            AtomicReference<Throwable> startErr = new AtomicReference<>(null);
            sess.sessionThread = new Thread(
                    () -> sess.run(ctx, ready, startErr),
                    "moralink-app-" + shortPkgName(pkg));
            sess.sessionThread.start();
            if (!ready.await(5000L, TimeUnit.MILLISECONDS)) {
                sess.requestStopAndJoin();
                throw new IllegalStateException("初始化应用独立虚拟屏超时");
            }
            Throwable err = startErr.get();
            if (err != null) {
                sess.requestStopAndJoin();
                throw new IllegalStateException(
                        err.getMessage() != null ? err.getMessage() : "启动应用独立虚拟屏失败", err);
            }
            return sess;
        }

        private void run(Context ctx, CountDownLatch ready, AtomicReference<Throwable> startErr) {
            final AtomicBoolean frameAvailable = new AtomicBoolean(false);
            final AtomicBoolean displayChanged = new AtomicBoolean(false);
            final AtomicBoolean active = new AtomicBoolean(true);

            HandlerThread stThread = new HandlerThread("moralink-app-st");
            stThread.start();
            Handler stHandler = new Handler(stThread.getLooper());
            Object displayListener = null;

            final SurfaceTexture.OnFrameAvailableListener frameListener = st -> {
                frameAvailable.set(true);
                synchronized (frameSync) {
                    frameSync.notifyAll();
                }
            };

            MediaCodec enc = null;
            Surface encSurf = null;
            EglSurfaceRenderer renderer = null;
            ShellDisplayControl.AppDisplayHandle appDisplay = null;
            Thread drainThread = null;
            Thread actionThread = null;
            AtomicBoolean drainActive = new AtomicBoolean(false);
            AtomicReference<Throwable> drainErr = new AtomicReference<>(null);
            long hh = 0;

            try {
                ShellDisplayControl.DisplaySpec baseSpec = ShellDisplayControl.queryDisplaySpec();
                int[] dimsOut = new int[2];
                enc = createAppEncoderWithFallback(baseSpec.width, baseSpec.height, dimsOut);
                int curEncW = dimsOut[0];
                int curEncH = dimsOut[1];
                this.currentWidth = curEncW;
                this.currentHeight = curEncH;
                int appDpi = computeScaledDpi(baseSpec.dpi, curEncW, baseSpec.width);

                encSurf = enc.createInputSurface();
                enc.start();
                renderer = EglSurfaceRenderer.createForExternalCapture(
                        encSurf, curEncW, curEncH, stHandler, frameListener);

                String vdName = "MoraLinkApp-" + shortPkgName(pkg);
                appDisplay = ShellDisplayControl.createAppVirtualDisplay(
                        ctx, vdName, curEncW, curEncH, appDpi, renderer.getCaptureSurface());
                this.displayId = appDisplay.displayId;

                hh = startBoundAppHost(curEncW, curEncH);
                this.hostH = hh;
                this.port = NativeBridge.hostLocalPort(hh);
                NativeBridge.hostSetControlEnabled(hh, true);
                ShellAudioCapture cap = audioCapRef;
                if (cap != null) {
                    cap.addHostHandle(hh);
                }

                drainActive.set(true);
                drainThread = startEncoderDrainThread(enc, hh, active, drainActive, drainErr, frameSync);

                final int vdId = appDisplay.displayId;
                final long hRef = hh;
                final AtomicIntegerArray curDims = new AtomicIntegerArray(new int[] { curEncW, curEncH });
                actionThread = new Thread(() -> {
                    ShellInputInjector injector = new ShellInputInjector(ctx, vdId);
                    ClipboardManager cm = getClipboard(ctx);
                    int[] act = new int[7];
                    while (!stopping && !stopRequested && active.get()) {
                        String remoteClip = NativeBridge.hostTakeClipboard(hRef);
                        if (remoteClip != null && !remoteClip.isEmpty() && cm != null) {
                            ShellClipboardBridge.applyRemote(cm, remoteClip);
                        }
                        if (NativeBridge.hostPopAction(hRef, act, 80)) {
                            injector.dispatchAction(act, curDims.get(0), curDims.get(1));
                        }
                    }
                }, "moralink-app-act-" + vdId);
                actionThread.start();

                displayListener = ShellDisplayControl.registerDisplayListenerForId(vdId, stHandler, () -> {
                    displayChanged.set(true);
                    synchronized (frameSync) {
                        frameSync.notifyAll();
                    }
                });

                String startMsg = "启动应用独立小窗 [" + label + " / " + pkg + "] displayId=" + vdId
                        + " -> :" + this.port + " (" + curEncW + "x" + curEncH + "@" + appDpi + "dpi)";
                Log.i(TAG, startMsg);
                System.out.println("MORADESK_APP_OPEN " + pkg + " display=" + vdId
                        + " port=" + this.port + " " + curEncW + "x" + curEncH + "@" + appDpi + "dpi");
                System.out.flush();
                ready.countDown();

                boolean hasLatchedFrame = false;
                boolean pendingIdr = true;
                boolean pokedInitial = false;
                boolean rescuedTrampoline = false;
                boolean settleIdrArmed = false;
                boolean waitingResizeFrame = false;
                int motionFrames = 0;
                long startNs = System.nanoTime();
                long lastSwapNs = 0L;
                long lastNewFrameNs = 0L;
                long lastSettleIdrNs = 0L;
                long createdMs = System.currentTimeMillis();
                long lastConnectedMs = createdMs;
                long lastMainConflictCheckMs = createdMs;
                boolean everConnected = false;
                long[] stats = new long[10];

                while (!stopping && !stopRequested) {
                    if (!NativeBridge.hostStats(hh, stats)) {
                        break;
                    }
                    long nowMs = System.currentTimeMillis();
                    if ((nowMs - lastMainConflictCheckMs) >= 650L && isPastLaunchGracePeriod()) {
                        lastMainConflictCheckMs = nowMs;
                        if (ShellAppManager.isPackageForegroundOnDefaultDisplay(pkg)) {
                            Log.i(TAG, "检测到物理主屏前台已打开同应用 [" + pkg + "]，自动关闭虚拟屏 displayId=" + vdId);
                            break;
                        }
                    }
                    if (stats[0] != 0) {
                        everConnected = true;
                        lastConnectedMs = nowMs;
                        lastActivityMs = nowMs;
                    } else if (agentManaged) {
                        if ((nowMs - lastActivityMs) >= AGENT_VIRTUAL_IDLE_MS) {
                            Log.i(TAG, "Agent 虚拟屏空闲超 30 分钟，自动回收: " + pkg);
                            break;
                        }
                    } else {
                        if (!everConnected && (nowMs - createdMs) >= 12_000L) {
                            Log.i(TAG, "应用小窗 12s 未连入，自动回收: " + pkg);
                            break;
                        }
                        if (everConnected && (nowMs - lastConnectedMs) >= 600L) {
                            Log.i(TAG, "应用小窗观看端已断开，关闭虚拟屏并清理窗口任务: " + pkg);
                            break;
                        }
                    }
                    Throwable asyncErr = drainErr.get();
                    if (asyncErr != null) {
                        throw asyncErr;
                    }

                    int targetResizeW = 0;
                    int targetResizeH = 0;
                    CountDownLatch resizeLatch = pendingResizeLatch;
                    if (resizeLatch != null && pendingResizeW > 0 && pendingResizeH > 0) {
                        targetResizeW = pendingResizeW;
                        targetResizeH = pendingResizeH;
                        displayChanged.set(false);
                    } else if (displayChanged.getAndSet(false)) {
                        ShellDisplayControl.DisplaySpec nextSpec = ShellDisplayControl.queryDisplaySpecForId(vdId);
                        if (nextSpec != null) {
                            int[] nextDims = HostRuntime.computeAlignedDims(
                                    nextSpec.width, nextSpec.height, APP_MAX_EDGE);
                            if (nextDims[0] != curEncW || nextDims[1] != curEncH) {
                                targetResizeW = nextSpec.width;
                                targetResizeH = nextSpec.height;
                            }
                        }
                    }

                    if (targetResizeW > 0 && targetResizeH > 0) {
                        try {
                            appDisplay.setSurface(null);
                            renderer.release();
                            renderer = null;
                            drainActive.set(false);
                            joinQuietly(drainThread);
                            drainThread = null;
                            try {
                                enc.stop();
                            } catch (Throwable ignored) {
                            }
                            try {
                                enc.release();
                            } catch (Throwable ignored) {
                            }
                            enc = null;
                            try {
                                encSurf.release();
                            } catch (Throwable ignored) {
                            }
                            encSurf = null;

                            int[] rebuilt = new int[2];
                            enc = createAppEncoderWithFallback(targetResizeW, targetResizeH, rebuilt);
                            curEncW = rebuilt[0];
                            curEncH = rebuilt[1];
                            this.currentWidth = curEncW;
                            this.currentHeight = curEncH;
                            curDims.set(0, curEncW);
                            curDims.set(1, curEncH);
                            appDpi = computeScaledDpi(
                                    baseSpec.dpi,
                                    Math.min(curEncW, curEncH),
                                    Math.min(baseSpec.width, baseSpec.height));

                            encSurf = enc.createInputSurface();
                            enc.start();
                            drainErr.set(null);
                            drainActive.set(true);
                            drainThread = startEncoderDrainThread(
                                    enc, hh, active, drainActive, drainErr, frameSync);

                            renderer = EglSurfaceRenderer.createForExternalCapture(
                                    encSurf, curEncW, curEncH, stHandler, frameListener);
                            // 先挂接新 Surface 再触发 resize，确保 Activity 重排后的第一帧直接落入 SurfaceTexture 而不被丢弃
                            appDisplay.setSurface(renderer.getCaptureSurface());
                            appDisplay.resize(curEncW, curEncH, appDpi);
                            NativeBridge.hostUpdateGeometry(hh, curEncW, curEncH, curEncW, curEncH);
                            Log.i(TAG, "虚拟屏热重排完成 [" + pkg + "] displayId=" + vdId
                                    + " -> " + curEncW + "x" + curEncH + "@" + appDpi + "dpi");

                            frameAvailable.set(false);
                            displayChanged.set(false);
                            hasLatchedFrame = false;
                            waitingResizeFrame = true;
                            pendingIdr = true;
                            pokedInitial = false;
                            rescuedTrampoline = false;
                            settleIdrArmed = false;
                            startNs = System.nanoTime();
                            lastSwapNs = 0L;
                            lastNewFrameNs = 0L;
                        } finally {
                            if (resizeLatch != null) {
                                pendingResizeLatch = null;
                                resizeLatch.countDown();
                            }
                        }
                    } else if (resizeLatch != null) {
                        pendingResizeLatch = null;
                        resizeLatch.countDown();
                    }

                    synchronized (frameSync) {
                        if (!frameAvailable.get() && !displayChanged.get()
                                && pendingCapLatch == null && pendingResizeLatch == null
                                && !stopping && !stopRequested && drainErr.get() == null) {
                            long waitMs = hasLatchedFrame ? (pendingIdr ? 2L : 10L) : 15L;
                            try {
                                frameSync.wait(waitMs);
                            } catch (InterruptedException e) {
                                Thread.currentThread().interrupt();
                                break;
                            }
                        }
                    }
                    if (stopping || stopRequested || drainErr.get() != null) {
                        break;
                    }

                    long nowNs = System.nanoTime();
                    boolean gotNew = frameAvailable.getAndSet(false);
                    if (gotNew) {
                        renderer.latchTexImage();
                        lastNewFrameNs = nowNs;
                        motionFrames++;
                        if (motionFrames >= 6) {
                            settleIdrArmed = true;
                        }
                        if (!hasLatchedFrame) {
                            hasLatchedFrame = true;
                            waitingResizeFrame = false;
                            pendingIdr = true;
                        }
                    }

                    CountDownLatch capLatch = pendingCapLatch;
                    if (capLatch != null && hasLatchedFrame) {
                        pendingCapBitmap = renderer.captureExternalBitmap(pendingCapMaxEdge);
                        pendingCapLatch = null;
                        capLatch.countDown();
                    }

                    if (!gotNew && !hasLatchedFrame) {
                        long pokeDelayNs = waitingResizeFrame ? 260_000_000L : 80_000_000L;
                        if (!pokedInitial && (nowNs - startNs) >= pokeDelayNs) {
                            pokedInitial = true;
                            appDisplay.pokeInitialFrame(curEncW, curEncH, appDpi);
                        }
                        if (!rescuedTrampoline && (nowNs - startNs) >= 700_000_000L) {
                            rescuedTrampoline = true;
                            ShellAppManager.ensurePackageOnDisplay(ctx, pkg, vdId);
                        }
                    } else if (!gotNew && settleIdrArmed
                            && (nowNs - lastNewFrameNs) >= 400_000_000L
                            && (nowNs - lastSettleIdrNs) >= 8_000_000_000L) {
                        settleIdrArmed = false;
                        motionFrames = 0;
                        lastSettleIdrNs = nowNs;
                        pendingIdr = true;
                    }
                    if (NativeBridge.hostTakeIdrRequest(hh)) {
                        pendingIdr = true;
                    }
                    int nextBitrate = NativeBridge.hostTakeBitrateUpdate(hh);
                    if (nextBitrate >= 500_000) {
                        try {
                            Bundle brParams = new Bundle();
                            brParams.putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, nextBitrate);
                            enc.setParameters(brParams);
                        } catch (Throwable ignored) {
                        }
                    }

                    int nextFps = NativeBridge.hostTakeFpsUpdate(hh);
                    int appTargetFps = APP_FPS;
                    if (nextFps >= 15 && nextFps <= MAX_DYNAMIC_FPS) {
                        appTargetFps = nextFps;
                    } else if (stats[3] > 0) {
                        appTargetFps = (int) Math.max(15, Math.min(MAX_DYNAMIC_FPS, stats[3]));
                    }
                    long appPeriodNs = 1_000_000_000L / Math.max(1, appTargetFps);
                    long appMarginNs = Math.min(1_500_000L, appPeriodNs / 6L);
                    long appMinIntervalNs = Math.max(2_000_000L, appPeriodNs - appMarginNs);
                    if (hasLatchedFrame) {
                        boolean keepaliveDue = (lastSwapNs == 0L || (nowNs - lastSwapNs) >= 250_000_000L);
                        boolean pacedGotNew = gotNew && (lastSwapNs == 0L || (nowNs - lastSwapNs) >= appMinIntervalNs);
                        if (pendingIdr || pacedGotNew || keepaliveDue) {
                            if (pendingIdr) {
                                Bundle params = new Bundle();
                                params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                                enc.setParameters(params);
                                pendingIdr = false;
                            }
                            renderer.drawExternalAndSwap(nowNs);
                            lastSwapNs = nowNs;
                        }
                    } else if ((nowNs - startNs) >= (waitingResizeFrame ? 1_200_000_000L : 100_000_000L)) {
                        boolean clearKeepalive = (lastSwapNs == 0L || (nowNs - lastSwapNs) >= 250_000_000L);
                        if (pendingIdr || clearKeepalive) {
                            if (pendingIdr) {
                                Bundle params = new Bundle();
                                params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                                enc.setParameters(params);
                                pendingIdr = false;
                            }
                            renderer.drawClearAndSwap(nowNs);
                            lastSwapNs = nowNs;
                        }
                    }
                }
            } catch (Throwable t) {
                startErr.compareAndSet(null, t);
                ready.countDown();
                Log.e(TAG, "应用独立小窗异常 (" + pkg + "): " + t.getMessage(), t);
            } finally {
                alive = false;
                active.set(false);
                drainActive.set(false);
                appSessions.remove(pkg, this);
                ShellVirtualAudioMuter.unmutePackage(pkg);
                if (displayId > 0) {
                    notifyAgentPipHideAsync(displayId);
                }
                ShellDisplayControl.unregisterDisplayListener(displayListener);
                joinQuietly(actionThread);
                joinQuietly(drainThread);

                if (displayId > 0) {
                    ShellAppManager.removeTasksOnDisplay(displayId);
                }
                if (appDisplay != null) {
                    appDisplay.release();
                }
                System.out.println("MORADESK_APP_CLOSE " + pkg + " display=" + displayId);
                System.out.flush();
                if (renderer != null) {
                    try {
                        renderer.release();
                    } catch (Throwable ignored) {
                    }
                }
                if (enc != null) {
                    try {
                        enc.stop();
                    } catch (Throwable ignored) {
                    }
                    try {
                        enc.release();
                    } catch (Throwable ignored) {
                    }
                }
                if (encSurf != null) {
                    try {
                        encSurf.release();
                    } catch (Throwable ignored) {
                    }
                }
                ShellAudioCapture cap = audioCapRef;
                if (cap != null && hh != 0) {
                    cap.removeHostHandle(hh);
                }
                if (hh != 0) {
                    NativeBridge.hostDestroy(hh);
                }
                stThread.quitSafely();
            }
        }

        private static long startBoundAppHost(int encW, int encH) {
            String[] errOut = new String[1];
            for (int p = APP_PORT_MIN; p <= APP_PORT_MAX; p++) {
                boolean held = false;
                for (AppVirtualSession s : appSessions.values()) {
                    if (s.port == p && s.isAlive()) {
                        held = true;
                        break;
                    }
                }
                if (held) {
                    continue;
                }
                long h = NativeBridge.hostStart(
                        "0.0.0.0:" + p, encW, encH, encW, encH, APP_FPS, APP_BITRATE, 8, errOut);
                if (h != 0) {
                    return h;
                }
            }
            long h = NativeBridge.hostStart(
                    "0.0.0.0:0", encW, encH, encW, encH, APP_FPS, APP_BITRATE, 8, errOut);
            if (h == 0) {
                throw new IllegalStateException("绑定应用独立小窗 UDP 端口失败: " + errOut[0]);
            }
            return h;
        }

        private static int computeScaledDpi(int baseDpi, int encEdge, int baseEdge) {
            if (baseEdge <= 0) {
                return Math.max(160, baseDpi);
            }
            return Math.max(160, Math.round((float) baseDpi * encEdge / (float) baseEdge));
        }

        private static String shortPkgName(String pkg) {
            if (pkg == null || pkg.isEmpty()) {
                return "app";
            }
            int idx = pkg.lastIndexOf('.');
            String tail = (idx >= 0 && idx + 1 < pkg.length()) ? pkg.substring(idx + 1) : pkg;
            return tail.length() > 16 ? tail.substring(0, 16) : tail;
        }
    }
}
