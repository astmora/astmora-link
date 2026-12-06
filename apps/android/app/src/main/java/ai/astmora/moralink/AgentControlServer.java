package ai.astmora.moralink;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.util.Log;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * 运行在 MoraLink APK 进程内的本机回环控制服务（`127.0.0.1:46557`）：
 * - 避开 Android 10+ 跨 UID（shell <-> untrusted_app）抽象 Unix Socket 的 SELinux 拦截；
 * - 承接 `android-bridge` 路由过来的 Agent 语义与系统指令（UI 树、OCR、系统 Intent、状态查询）；
 * - 响应 `ShellHostMain` 发来的 `RELEASE_PORT` 通知，优雅释放 :16890 而不杀死无障碍服务进程。
 */
final class AgentControlServer {
    private static final String TAG = "MoraAgentServer";
    static final int LOOPBACK_PORT = 46557;

    private static final Object LOCK = new Object();
    private static volatile boolean started = false;
    private static ServerSocket serverSocket;
    private static ExecutorService workerPool;
    private static MoraDeviceAgentExecutor executor;
    private static Context appContext;
    private static WifiManager.WifiLock streamWifiLock;

    private static void setStreamWifiLock(boolean enable) {
        synchronized (LOCK) {
            try {
                if (enable) {
                    if (streamWifiLock == null && appContext != null) {
                        WifiManager wm = (WifiManager) appContext.getSystemService(Context.WIFI_SERVICE);
                        if (wm != null) {
                            int mode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                                    ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                                    : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
                            streamWifiLock = wm.createWifiLock(mode, "moralink:host_ll");
                            streamWifiLock.setReferenceCounted(false);
                        }
                    }
                    if (streamWifiLock != null && !streamWifiLock.isHeld()) {
                        streamWifiLock.acquire();
                    }
                } else if (streamWifiLock != null && streamWifiLock.isHeld()) {
                    streamWifiLock.release();
                }
            } catch (Throwable ignored) {
            }
        }
    }

    private AgentControlServer() {}

    static void ensureStarted(Context context) {
        if (context == null) {
            return;
        }
        synchronized (LOCK) {
            if (started) {
                return;
            }
            Context appCtx = context.getApplicationContext();
            try {
                ServerSocket ss = new ServerSocket();
                ss.setReuseAddress(true);
                ss.bind(new InetSocketAddress(InetAddress.getByName("127.0.0.1"), LOOPBACK_PORT), 32);
                serverSocket = ss;
            } catch (Throwable t) {
                Log.w(TAG, "绑定回环控制端口 " + LOOPBACK_PORT + " 失败: " + t.getMessage());
                return;
            }
            appContext = appCtx;
            executor = new MoraDeviceAgentExecutor(appCtx);
            workerPool = Executors.newCachedThreadPool();
            started = true;
            Thread acceptThread = new Thread(AgentControlServer::acceptLoop, "moralink-agent-accept");
            acceptThread.setDaemon(true);
            acceptThread.start();
            Log.i(TAG, "MoraLink APK Agent 控制服务已就绪 (127.0.0.1:" + LOOPBACK_PORT + ")");
        }
    }

    private static void acceptLoop() {
        while (started && serverSocket != null && !serverSocket.isClosed()) {
            try {
                Socket client = serverSocket.accept();
                if (client == null) {
                    continue;
                }
                workerPool.execute(() -> handleClient(client));
            } catch (Throwable t) {
                if (!started || serverSocket == null || serverSocket.isClosed()) {
                    break;
                }
                try {
                    Thread.sleep(50L);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
        }
    }

    private static void handleClient(Socket client) {
        try (Socket s = client;
             BufferedReader br = new BufferedReader(
                     new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8))) {
            s.setSoTimeout(30_000);
            String raw = br.readLine();
            String line = raw == null ? "" : raw.trim();
            if ("RELEASE_PORT".equalsIgnoreCase(line)) {
                HostRuntime.destroyHost();
                HostRuntime.markShellEngineDetected(true);
                try {
                    OutputStream out = s.getOutputStream();
                    out.write("OK\n".getBytes(StandardCharsets.UTF_8));
                    out.flush();
                } catch (Throwable ignored) {
                }
                return;
            }
            if ("WIFI_LOCK_ON".equalsIgnoreCase(line)) {
                setStreamWifiLock(true);
                return;
            }
            if ("WIFI_LOCK_OFF".equalsIgnoreCase(line)) {
                setStreamWifiLock(false);
                return;
            }
            if (line.startsWith("RPC ")) {
                String reqJson = line.substring(4).trim();
                String respJson = executor != null
                        ? executor.executeJson(reqJson)
                        : "{\"ok\":false,\"error\":\"agent_executor_uninitialized\"}";
                String cleanResp = respJson.replace('\n', ' ').replace('\r', ' ');
                OutputStream out = s.getOutputStream();
                out.write((cleanResp + "\n").getBytes(StandardCharsets.UTF_8));
                out.flush();
            }
        } catch (Throwable t) {
            Log.w(TAG, "handleClient error: " + t.getMessage());
        }
    }
}
