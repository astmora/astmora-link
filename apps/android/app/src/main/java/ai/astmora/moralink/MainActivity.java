package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.media.projection.MediaProjectionManager;
import android.net.Uri;
import android.net.VpnService;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.webkit.JavascriptInterface;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.LinearLayout;
import android.widget.Toast;
import org.json.JSONObject;

/**
 * Unified Android Console & Streaming Host activity:
 * - Starts the Rust zero-trust NodeRuntime + loopback HTTP console inside `libastmora_jni.so`
 * - Renders the shared `web/dist` React SPA with edge-to-edge WindowInsets
 * - Activates Standby streaming host (:16890) on `full`/`node` flavors (cooperating with ShellHostMain)
 * - Bridges WebView actions to native hardware-decoded `ViewerActivity` & `HostForegroundService`
 */
public class MainActivity extends Activity {
    private static final int REQ_MEDIA_PROJECTION = 1001;
    private static final int REQ_VPN_PERMISSION = 1002;
    private static final String APPROVAL_CHANNEL_ID = "moralink_approvals";
    private static final int APPROVAL_NOTIFICATION_ID = 41001;
    private static final int COLOR_DARK_BG = 0xFF0B0D12;
    private static final int COLOR_DARK_CARD = 0xFF11151E;
    private static final int COLOR_LIGHT_BG = 0xFFF5F7FA;
    private static final int COLOR_LIGHT_CARD = 0xFFFFFFFF;

    private static final class PendingTunConfig {
        final String localVip;
        final String exitNodeId;
        final String exitName;
        final boolean bypassLan;
        final boolean bypassChina;
        final String excludeRoutesJson;
        final String excludeAppsJson;
        final boolean acceptRoutes;
        final String subnetRoutesJson;
        final String subnetCidrsJson;
        final int httpProxyPort;

        PendingTunConfig(
                String localVip,
                String exitNodeId,
                String exitName,
                boolean bypassLan,
                boolean bypassChina,
                String excludeRoutesJson,
                String excludeAppsJson,
                boolean acceptRoutes,
                String subnetRoutesJson,
                String subnetCidrsJson,
                int httpProxyPort) {
            this.localVip = localVip;
            this.exitNodeId = exitNodeId;
            this.exitName = exitName;
            this.bypassLan = bypassLan;
            this.bypassChina = bypassChina;
            this.excludeRoutesJson = excludeRoutesJson;
            this.excludeAppsJson = excludeAppsJson;
            this.acceptRoutes = acceptRoutes;
            this.subnetRoutesJson = subnetRoutesJson;
            this.subnetCidrsJson = subnetCidrsJson;
            this.httpProxyPort = httpProxyPort;
        }
    }

    private final Handler uiHandler = new Handler(Looper.getMainLooper());
    private long nativeHandle = 0L;
    private long lastExitBackMs = 0L;
    private android.window.OnBackInvokedCallback backInvokedCallback;
    private WebView webView;
    private LinearLayout rootLayout;
    private View statusSpacer;
    private View navSpacer;
    private boolean darkTheme = true;
    private PendingTunConfig pendingTunConfig = null;
    private boolean vpnPermissionRequested = false;
    private final AppUpdater.Listener updateListener = json -> uiHandler.post(() -> {
        if (webView != null) {
            webView.evaluateJavascript(
                    "(function(){try{window.__astmoraUpdateEvent&&window.__astmoraUpdateEvent(" + json + ");}catch(e){}})()",
                    null);
        }
    });

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        rootLayout = new LinearLayout(this);
        rootLayout.setOrientation(LinearLayout.VERTICAL);
        rootLayout.setBackgroundColor(COLOR_DARK_CARD);

        statusSpacer = new View(this);
        statusSpacer.setBackgroundColor(COLOR_DARK_CARD);
        rootLayout.addView(statusSpacer, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0));

        webView = new WebView(this);
        webView.setBackgroundColor(COLOR_DARK_BG);
        rootLayout.addView(webView, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        navSpacer = new View(this);
        navSpacer.setBackgroundColor(COLOR_DARK_CARD);
        rootLayout.addView(navSpacer, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0));

        rootLayout.setOnApplyWindowInsetsListener((v, insets) -> {
            int topPx;
            int bottomNavPx;
            int imePx;
            int leftPx;
            int rightPx;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                android.graphics.Insets topBars = insets.getInsets(
                        WindowInsets.Type.statusBars() | WindowInsets.Type.displayCutout());
                android.graphics.Insets navBars = insets.getInsets(WindowInsets.Type.navigationBars());
                android.graphics.Insets imeBars = insets.getInsets(WindowInsets.Type.ime());
                topPx = topBars.top;
                bottomNavPx = navBars.bottom;
                imePx = imeBars.bottom;
                leftPx = Math.max(topBars.left, navBars.left);
                rightPx = Math.max(topBars.right, navBars.right);
            } else {
                topPx = insets.getSystemWindowInsetTop();
                bottomNavPx = insets.getSystemWindowInsetBottom();
                imePx = 0;
                leftPx = insets.getSystemWindowInsetLeft();
                rightPx = insets.getSystemWindowInsetRight();
            }

            int effTop = topPx > dp(32) ? topPx - dp(4) : topPx;
            int effBottom = imePx > bottomNavPx ? imePx : bottomNavPx;
            int bgCol = darkTheme ? COLOR_DARK_BG : COLOR_LIGHT_BG;
            int cardCol = darkTheme ? COLOR_DARK_CARD : COLOR_LIGHT_CARD;
            navSpacer.setBackgroundColor(imePx > bottomNavPx ? bgCol : cardCol);

            boolean changed = false;
            ViewGroup.LayoutParams topLp = statusSpacer.getLayoutParams();
            if (topLp.height != effTop) {
                topLp.height = effTop;
                statusSpacer.setLayoutParams(topLp);
                changed = true;
            }
            ViewGroup.LayoutParams navLp = navSpacer.getLayoutParams();
            if (navLp.height != effBottom) {
                navLp.height = effBottom;
                navSpacer.setLayoutParams(navLp);
                changed = true;
            }
            if (v.getPaddingLeft() != leftPx || v.getPaddingRight() != rightPx) {
                v.setPadding(leftPx, 0, rightPx, 0);
                changed = true;
            }
            if (changed) {
                v.requestLayout();
            }
            return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    ? WindowInsets.CONSUMED
                    : insets.consumeSystemWindowInsets();
        });

        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(true);
        settings.setBuiltInZoomControls(false);
        settings.setDisplayZoomControls(false);
        webView.setWebViewClient(new WebViewClient());
        webView.addJavascriptInterface(new AndroidJsBridge(), "MoraLinkAndroid");
        AppUpdater.setListener(updateListener);
        setContentView(rootLayout);
        applySystemBarColors(true);
        rootLayout.post(rootLayout::requestApplyInsets);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            backInvokedCallback = this::handleBackNavigation;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, backInvokedCallback);
        }

        try {
            nativeHandle = MoraApplication.ensureCoreStarted(this);
            if (nativeHandle != 0L) {
                JSONObject status = new JSONObject(NativeBridge.statusJson(nativeHandle));
                String url = status.optString("console_url", "");
                String token = status.optString("console_token", "");
                if (!url.isEmpty()) {
                    webView.loadUrl(url + "/?token=" + token);
                }
            }
        } catch (Exception ignored) {
            webView.loadData("<h3>MoraLink native core failed to start</h3>", "text/html", "utf-8");
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (nativeHandle != 0L) {
            try {
                NativeBridge.pokeReconnect(nativeHandle);
            } catch (Throwable ignored) {
            }
        }
        if (!"console".equals(BuildConfig.ASTMORA_MODE)) {
            AgentControlServer.ensureStarted(this);
            ShellBootstrapper.tryAutoStartAsync(this, "resume");
            if (HostRuntime.isStandbyDiscoverable(this)) {
                HostRuntime.ensureStandby(this);
                StandbyHostService.tryStart(this);
            }
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        handleBackNavigation();
    }

    private void handleBackNavigation() {
        if (webView != null) {
            webView.evaluateJavascript(
                    "(function(){try{return window.__astmoraHandleBack?Boolean(window.__astmoraHandleBack()):false;}catch(e){return false;}})()",
                    value -> {
                        if ("true".equals(value)) {
                            return;
                        }
                        if (webView.canGoBack()) {
                            webView.goBack();
                            return;
                        }
                        long now = System.currentTimeMillis();
                        if (now - lastExitBackMs < 1800L) {
                            moveTaskToBack(true);
                        } else {
                            lastExitBackMs = now;
                            Toast.makeText(MainActivity.this, "再按一次退到后台（节点保持在线）", Toast.LENGTH_SHORT).show();
                        }
                    });
            return;
        }
        moveTaskToBack(true);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_VPN_PERMISSION) {
            PendingTunConfig cfg = pendingTunConfig;
            pendingTunConfig = null;
            vpnPermissionRequested = false;
            if (resultCode == RESULT_OK && cfg != null) {
                launchVpnService(
                        cfg.localVip,
                        cfg.exitNodeId,
                        cfg.exitName,
                        cfg.bypassLan,
                        cfg.bypassChina,
                        cfg.excludeRoutesJson,
                        cfg.excludeAppsJson,
                        cfg.acceptRoutes,
                        cfg.subnetRoutesJson,
                        cfg.subnetCidrsJson,
                        cfg.httpProxyPort);
            } else if (resultCode != RESULT_OK) {
                AstmoraVpnService.setLastError("用户取消了系统 VPN 授权");
            }
            return;
        }
        if (requestCode == REQ_MEDIA_PROJECTION && resultCode == RESULT_OK && data != null) {
            Intent svc = new Intent(this, HostForegroundService.class);
            svc.setAction(HostForegroundService.ACTION_START);
            svc.putExtra(HostForegroundService.EXTRA_RESULT_CODE, resultCode);
            svc.putExtra(HostForegroundService.EXTRA_RESULT_DATA, data);
            svc.putExtra(HostForegroundService.EXTRA_FPS, 60);
            svc.putExtra(HostForegroundService.EXTRA_BITRATE, 16_000_000);
            svc.putExtra(HostForegroundService.EXTRA_CONTROL_ENABLED, true);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(svc);
            } else {
                startService(svc);
            }
        }
    }

    private void launchVpnService(
            String localVip,
            String exitNodeId,
            String exitName,
            boolean bypassLan,
            boolean bypassChina,
            String excludeRoutesJson,
            String excludeAppsJson,
            boolean acceptRoutes,
            String subnetRoutesJson,
            String subnetCidrsJson,
            int httpProxyPort) {
        Intent svc = new Intent(this, AstmoraVpnService.class);
        svc.setAction(AstmoraVpnService.ACTION_START);
        if (localVip != null && !localVip.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_LOCAL_VIP, localVip);
        }
        if (exitNodeId != null && !exitNodeId.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_EXIT_NODE, exitNodeId);
        }
        if (exitName != null && !exitName.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_EXIT_NAME, exitName);
        }
        svc.putExtra(AstmoraVpnService.EXTRA_BYPASS_LAN, bypassLan);
        svc.putExtra(AstmoraVpnService.EXTRA_BYPASS_CHINA, bypassChina);
        svc.putExtra(AstmoraVpnService.EXTRA_ACCEPT_ROUTES, acceptRoutes);
        if (excludeRoutesJson != null && !excludeRoutesJson.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_EXCLUDE_ROUTES_JSON, excludeRoutesJson);
        }
        if (excludeAppsJson != null && !excludeAppsJson.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_EXCLUDE_APPS_JSON, excludeAppsJson);
        }
        if (subnetRoutesJson != null && !subnetRoutesJson.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_SUBNET_ROUTES_JSON, subnetRoutesJson);
        }
        if (subnetCidrsJson != null && !subnetCidrsJson.isEmpty()) {
            svc.putExtra(AstmoraVpnService.EXTRA_SUBNET_CIDRS_JSON, subnetCidrsJson);
        }
        if (httpProxyPort > 0 && httpProxyPort <= 65535) {
            svc.putExtra(AstmoraVpnService.EXTRA_HTTP_PROXY_PORT, httpProxyPort);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(svc);
        } else {
            startService(svc);
        }
    }

    @Override
    protected void onDestroy() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && backInvokedCallback != null) {
            try {
                getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backInvokedCallback);
            } catch (Throwable ignored) {}
            backInvokedCallback = null;
        }
        // Core handle is owned by MoraApplication so background NodeRuntime stays online.
        AppUpdater.clearListener(updateListener);
        nativeHandle = 0L;
        super.onDestroy();
    }

    private void applySystemBarColors(boolean dark) {
        darkTheme = dark;
        int bgCol = dark ? COLOR_DARK_BG : COLOR_LIGHT_BG;
        int cardCol = dark ? COLOR_DARK_CARD : COLOR_LIGHT_CARD;
        if (rootLayout != null) rootLayout.setBackgroundColor(cardCol);
        if (statusSpacer != null) statusSpacer.setBackgroundColor(cardCol);
        if (navSpacer != null) navSpacer.setBackgroundColor(cardCol);
        if (webView != null) webView.setBackgroundColor(bgCol);
        getWindow().setStatusBarColor(cardCol);
        getWindow().setNavigationBarColor(cardCol);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController wic = getWindow().getInsetsController();
            if (wic != null) {
                int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                wic.setSystemBarsAppearance(dark ? 0 : mask, mask);
            }
        }
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private final class AndroidJsBridge {
        @JavascriptInterface
        public void setSystemBarTheme(boolean dark) {
            uiHandler.post(() -> applySystemBarColors(dark));
        }

        @JavascriptInterface
        public int getPreferredFitMode() {
            return getSharedPreferences(ViewerActivity.PREFS_NAME, MODE_PRIVATE)
                    .getInt(ViewerActivity.PREF_FIT_MODE, ViewportMath.FIT_CONTAIN);
        }

        @JavascriptInterface
        public void setPreferredFitMode(int fitMode) {
            int clamped = fitMode == ViewportMath.FIT_COVER
                    ? ViewportMath.FIT_COVER
                    : (fitMode == ViewportMath.FIT_STRETCH ? ViewportMath.FIT_STRETCH : ViewportMath.FIT_CONTAIN);
            getSharedPreferences(ViewerActivity.PREFS_NAME, MODE_PRIVATE)
                    .edit()
                    .putInt(ViewerActivity.PREF_FIT_MODE, clamped)
                    .apply();
        }
        @JavascriptInterface
        public void openViewer(String addr, int fps, int bitrateMbps, boolean audioEnabled, int virtualDisplayMode, boolean autoRes) {
            openViewerEx(addr, fps, bitrateMbps, audioEnabled, virtualDisplayMode, autoRes, "", "", "");
        }

        @JavascriptInterface
        public void openViewerEx(
                String addr,
                int fps,
                int bitrateMbps,
                boolean audioEnabled,
                int virtualDisplayMode,
                boolean autoRes,
                String targetName,
                String targetPlatform,
                String linkLabel) {
            if (addr == null || addr.trim().isEmpty()) {
                return;
            }
            uiHandler.post(() -> {
                Intent it = new Intent(MainActivity.this, ViewerActivity.class);
                it.putExtra(ViewerActivity.EXTRA_ADDR, addr.trim());
                it.putExtra(ViewerActivity.EXTRA_FPS, fps > 0 ? fps : 60);
                it.putExtra(ViewerActivity.EXTRA_BITRATE, (bitrateMbps > 0 ? bitrateMbps : 10) * 1_000_000);
                it.putExtra(ViewerActivity.EXTRA_AUDIO, audioEnabled);
                it.putExtra(ViewerActivity.EXTRA_VMODE, Math.max(0, Math.min(2, virtualDisplayMode)));
                it.putExtra(ViewerActivity.EXTRA_AUTO_RES, autoRes);
                if (targetName != null && !targetName.trim().isEmpty()) {
                    it.putExtra(ViewerActivity.EXTRA_TARGET_NAME, targetName.trim());
                }
                if (targetPlatform != null && !targetPlatform.trim().isEmpty()) {
                    it.putExtra(ViewerActivity.EXTRA_TARGET_PLATFORM, targetPlatform.trim());
                }
                if (linkLabel != null && !linkLabel.trim().isEmpty()) {
                    it.putExtra(ViewerActivity.EXTRA_LINK_LABEL, linkLabel.trim());
                }
                startActivity(it);
            });
        }

        @JavascriptInterface
        public void openTrackpad(
                String addr,
                String targetName,
                String targetPlatform,
                String linkLabel) {
            if (addr == null || addr.trim().isEmpty()) {
                return;
            }
            uiHandler.post(() -> {
                Intent it = new Intent(MainActivity.this, TrackpadActivity.class);
                it.putExtra(TrackpadActivity.EXTRA_ADDR, addr.trim());
                if (targetName != null && !targetName.trim().isEmpty()) {
                    it.putExtra(TrackpadActivity.EXTRA_TARGET_NAME, targetName.trim());
                }
                if (targetPlatform != null && !targetPlatform.trim().isEmpty()) {
                    it.putExtra(TrackpadActivity.EXTRA_TARGET_PLATFORM, targetPlatform.trim());
                }
                if (linkLabel != null && !linkLabel.trim().isEmpty()) {
                    it.putExtra(TrackpadActivity.EXTRA_LINK_LABEL, linkLabel.trim());
                }
                startActivity(it);
            });
        }

        @JavascriptInterface
        public void startScreenShare() {
            if ("console".equals(BuildConfig.ASTMORA_MODE)) {
                return;
            }
            uiHandler.post(() -> {
                MediaProjectionManager mpm = (MediaProjectionManager) getSystemService(Context.MEDIA_PROJECTION_SERVICE);
                if (mpm != null) {
                    startActivityForResult(mpm.createScreenCaptureIntent(), REQ_MEDIA_PROJECTION);
                }
            });
        }

        @JavascriptInterface
        public void stopScreenShare() {
            uiHandler.post(() -> {
                Intent svc = new Intent(MainActivity.this, HostForegroundService.class);
                svc.setAction(HostForegroundService.ACTION_STOP);
                startService(svc);
            });
        }

        @JavascriptInterface
        public void startTun(String localVip, String exitNodeId) {
            final PendingTunConfig req = new PendingTunConfig(
                    localVip != null ? localVip.trim() : "",
                    exitNodeId != null ? exitNodeId.trim() : "",
                    "",
                    true,
                    true,
                    "[]",
                    "[]",
                    true,
                    "[]",
                    "[]",
                    AstmoraVpnService.getActiveHttpProxyPort());
            uiHandler.post(() -> startOrRequestVpn(req));
        }

        @JavascriptInterface
        public void startTunWithConfig(String configJson) {
            String vip = "";
            String exit = "";
            String exitName = "";
            boolean bypassLan = true;
            boolean bypassChina = true;
            String excludeJson = "[]";
            String excludeAppsJson = "[]";
            boolean acceptRoutes = true;
            String subnetRoutesJson = "[]";
            String subnetCidrsJson = "[]";
            int httpProxyPort = AstmoraVpnService.getActiveHttpProxyPort();
            try {
                JSONObject o = new JSONObject(configJson != null ? configJson : "{}");
                vip = o.optString("local_vip", "").trim();
                exit = o.optString("exit_node", "").trim();
                exitName = o.optString("exit_name", "").trim();
                bypassLan = o.optBoolean("bypass_lan", true);
                bypassChina = o.optBoolean("bypass_china_ips", true);
                acceptRoutes = o.optBoolean("accept_routes", true);
                if (o.has("http_proxy_port")) {
                    httpProxyPort = o.optInt("http_proxy_port", 0);
                }
                if (o.has("exclude_routes")) {
                    excludeJson = o.getJSONArray("exclude_routes").toString();
                }
                if (o.has("exclude_apps")) {
                    excludeAppsJson = o.getJSONArray("exclude_apps").toString();
                }
                if (o.has("subnet_routes")) {
                    subnetRoutesJson = o.getJSONArray("subnet_routes").toString();
                }
                if (o.has("subnet_cidrs")) {
                    subnetCidrsJson = o.getJSONArray("subnet_cidrs").toString();
                }
            } catch (Throwable ignored) {
            }
            final PendingTunConfig req = new PendingTunConfig(
                    vip,
                    exit,
                    exitName,
                    bypassLan,
                    bypassChina,
                    excludeJson,
                    excludeAppsJson,
                    acceptRoutes,
                    subnetRoutesJson,
                    subnetCidrsJson,
                    httpProxyPort);
            uiHandler.post(() -> startOrRequestVpn(req));
        }

        private void startOrRequestVpn(PendingTunConfig req) {
            AstmoraVpnService.setLastError("");
            Intent prep = VpnService.prepare(MainActivity.this);
            if (prep != null) {
                pendingTunConfig = req;
                if (!vpnPermissionRequested) {
                    vpnPermissionRequested = true;
                    startActivityForResult(prep, REQ_VPN_PERMISSION);
                }
            } else {
                pendingTunConfig = null;
                vpnPermissionRequested = false;
                launchVpnService(
                        req.localVip,
                        req.exitNodeId,
                        req.exitName,
                        req.bypassLan,
                        req.bypassChina,
                        req.excludeRoutesJson,
                        req.excludeAppsJson,
                        req.acceptRoutes,
                        req.subnetRoutesJson,
                        req.subnetCidrsJson,
                        req.httpProxyPort);
            }
        }

        @JavascriptInterface
        public void stopTun() {
            uiHandler.post(() -> {
                Intent svc = new Intent(MainActivity.this, AstmoraVpnService.class);
                svc.setAction(AstmoraVpnService.ACTION_STOP);
                startService(svc);
            });
        }

        @JavascriptInterface
        public String getHostStatusJson() {
            try {
                HostRuntime.Snapshot snap = HostRuntime.snapshot(HostRuntime.isSharingActive());
                boolean coreVpnActive = false;
                boolean coreNodeRunning = false;
                String coreVip = "";
                long h = MoraApplication.getCoreHandle();
                if (h != 0L) {
                    try {
                        JSONObject coreSt = new JSONObject(NativeBridge.statusJson(h));
                        coreVpnActive = coreSt.optBoolean("vpn_active", false);
                        coreNodeRunning = coreSt.optBoolean("node_running", false);
                        if (!coreSt.isNull("virtual_ip")) {
                            String v = coreSt.optString("virtual_ip", "").trim();
                            if (!"null".equalsIgnoreCase(v)) {
                                coreVip = v;
                            }
                        }
                    } catch (Throwable ignored) {
                    }
                }
                String activeVip = AstmoraVpnService.getActiveVip();
                if (activeVip.isEmpty() || "null".equalsIgnoreCase(activeVip)) {
                    activeVip = coreVip;
                }
                boolean shellLive = ShellBootstrapper.isShellRunningCached();
                JSONObject o = new JSONObject();
                o.put("ok", true);
                o.put("standby_online", snap.standbyOnline);
                o.put("sharing", snap.sharing);
                o.put("connected", snap.connected);
                o.put("shell_engine", shellLive || HostRuntime.isShellEngineDetected());
                o.put("shizuku_available", ShellBootstrapper.isShizukuAvailable());
                o.put("shizuku_granted", ShellBootstrapper.isShizukuGranted());
                o.put("root_detected", ShellBootstrapper.isRootBinaryDetected());
                o.put("shell_boost_method", ShellBootstrapper.getLastMethod());
                o.put("shell_boost_error", ShellBootstrapper.getLastError());
                o.put("accessibility_enabled", MoraAccessibilityService.isConnected());
                o.put("overlay_granted", Settings.canDrawOverlays(MainActivity.this));
                o.put("allow_ai_agent", MoraApplication.isAllowAiAgent(MainActivity.this));
                o.put("agent_virtual_only", MoraApplication.isAgentVirtualOnly(MainActivity.this));
                o.put("node_running", coreNodeRunning);
                o.put("tun_active", AstmoraVpnService.isRunning() || coreVpnActive);
                o.put("tun_vip", activeVip);
                o.put("tun_exit_node", AstmoraVpnService.getActiveExitNode());
                o.put("tun_http_proxy_port", AstmoraVpnService.getActiveHttpProxyPort());
                o.put("sdk_int", Build.VERSION.SDK_INT);
                o.put("tun_error", AstmoraVpnService.getLastError());
                o.put("tun_prepared", VpnService.prepare(MainActivity.this) == null);
                o.put("port", snap.port > 0 ? snap.port : 16890);
                o.put("enc_width", snap.encWidth);
                o.put("enc_height", snap.encHeight);
                o.put("fps", snap.fps);
                o.put("rtt_ms", snap.rttMs);
                o.put("last_error", snap.lastError != null ? snap.lastError : "");
                return o.toString();
            } catch (Exception e) {
                return "{\"ok\":false}";
            }
        }

        @JavascriptInterface
        public String boostShellEngine() {
            if ("console".equals(BuildConfig.ASTMORA_MODE)) {
                return "{\"ok\":false,\"error\":\"当前为纯主控版 APK\"}";
            }
            return ShellBootstrapper.ensureStartedBlocking(MainActivity.this, true, 3200L).toString();
        }

        @JavascriptInterface
        public String setAiPolicy(boolean allowAiAgent, boolean agentVirtualOnly) {
            if ("console".equals(BuildConfig.ASTMORA_MODE)) {
                return "{\"ok\":false,\"error\":\"当前为纯主控版 APK\"}";
            }
            boolean applied = MoraApplication.setAiPolicy(
                    MainActivity.this, allowAiAgent, agentVirtualOnly);
            try {
                JSONObject o = new JSONObject();
                o.put("ok", applied);
                o.put("allow_ai_agent", MoraApplication.isAllowAiAgent(MainActivity.this));
                o.put("agent_virtual_only", MoraApplication.isAgentVirtualOnly(MainActivity.this));
                return o.toString();
            } catch (Exception e) {
                return "{\"ok\":false}";
            }
        }

        @JavascriptInterface
        public void openAccessibilitySettings() {
            uiHandler.post(() -> {
                try {
                    Intent it = new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS);
                    it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    startActivity(it);
                } catch (Throwable ignored) {
                }
            });
        }

        @JavascriptInterface
        public void openOverlaySettings() {
            uiHandler.post(() -> {
                try {
                    Intent it = new Intent(
                            Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                            Uri.parse("package:" + getPackageName()));
                    it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    startActivity(it);
                } catch (Throwable ignored) {
                }
            });
        }

        @JavascriptInterface
        public String getAppVersionJson() {
            return AppUpdater.getVersionInfoJson(MainActivity.this);
        }

        @JavascriptInterface
        public void downloadAndInstallUpdate(String downloadUrl, String expectedSha256, String authToken) {
            uiHandler.post(() -> AppUpdater.startDownloadAndInstall(
                    MainActivity.this, downloadUrl, expectedSha256, authToken));
        }

        @JavascriptInterface
        public void downloadAndInstallManifest(String manifestJson, String authToken) {
            uiHandler.post(() -> AppUpdater.startDownloadAndInstallManifest(
                    MainActivity.this, manifestJson, authToken));
        }

        @JavascriptInterface
        public void openInstallPermissionSettings() {
            uiHandler.post(() -> AppUpdater.openUnknownSourcesSettings(MainActivity.this));
        }

        @JavascriptInterface
        public String getNetcapCertStatusJson(String subjectHashOld) {
            return AndroidCertHelper.getCertStatusJson(MainActivity.this, subjectHashOld);
        }

        @JavascriptInterface
        public String installNetcapUserCert(String pemContent) {
            return AndroidCertHelper.installUserCaCert(
                    MainActivity.this, pemContent, "MoraLink Capture CA");
        }

        @JavascriptInterface
        public String injectNetcapSystemCertRoot(String pemContent, String subjectHashOld) {
            return AndroidCertHelper.injectSystemCaViaRoot(
                    MainActivity.this, pemContent, subjectHashOld);
        }

        @JavascriptInterface
        public String removeNetcapSystemCertRoot(String subjectHashOld) {
            return AndroidCertHelper.removeSystemCaViaRoot(subjectHashOld);
        }

        @JavascriptInterface
        public void notifyApproval(String title, String body, int count) {
            uiHandler.post(() -> {
                try {
                    NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
                    if (nm == null) {
                        return;
                    }
                    if (count <= 0) {
                        nm.cancel(APPROVAL_NOTIFICATION_ID);
                        return;
                    }
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        NotificationChannel ch = new NotificationChannel(
                                APPROVAL_CHANNEL_ID,
                                "AI 操作审核提醒",
                                NotificationManager.IMPORTANCE_HIGH);
                        ch.setDescription("MoraLink AI 运维实时人工审核通知");
                        nm.createNotificationChannel(ch);
                    }
                    Intent openIntent = new Intent(MainActivity.this, MainActivity.class);
                    openIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
                    int piFlags = PendingIntent.FLAG_UPDATE_CURRENT;
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                        piFlags |= PendingIntent.FLAG_IMMUTABLE;
                    }
                    PendingIntent pi = PendingIntent.getActivity(MainActivity.this, 41, openIntent, piFlags);
                    String effTitle = (title != null && !title.trim().isEmpty())
                            ? title.trim()
                            : ("MoraLink · 有 " + count + " 条 AI 操作待审核");
                    String effBody = (body != null && !body.trim().isEmpty())
                            ? body.trim()
                            : "请在 MoraLink 主控台确认或拒绝执行";
                    Notification.Builder builder = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O)
                            ? new Notification.Builder(MainActivity.this, APPROVAL_CHANNEL_ID)
                            : new Notification.Builder(MainActivity.this);
                    Notification n = builder
                            .setSmallIcon(R.drawable.ic_stat_moralink)
                            .setContentTitle(effTitle)
                            .setContentText(effBody)
                            .setStyle(new Notification.BigTextStyle().bigText(effBody))
                            .setAutoCancel(true)
                            .setContentIntent(pi)
                            .setPriority(Notification.PRIORITY_HIGH)
                            .build();
                    nm.notify(APPROVAL_NOTIFICATION_ID, n);
                } catch (Throwable ignored) {
                }
            });
        }

        @JavascriptInterface
        public String setVpnHttpProxyPort(int port) {
            try {
                int normalized = (port > 0 && port <= 65535) ? port : 0;
                if (normalized > 0 && Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                    return new JSONObject()
                            .put("ok", false)
                            .put("error", "需要 Android 10 (API 29) 及以上才支持 VPN 透明 HTTP 代理，请在 Wi-Fi 设置中手动填写代理")
                            .toString();
                }
                if (normalized == 0 && !AstmoraVpnService.isRunning()) {
                    return new JSONObject()
                            .put("ok", true)
                            .put("http_proxy_port", 0)
                            .put("vpn_running", false)
                            .toString();
                }

                Intent prev = AstmoraVpnService.copyLastStartIntent();
                String vip = prev != null ? nonNullTrim(prev.getStringExtra(AstmoraVpnService.EXTRA_LOCAL_VIP)) : "";
                if (vip.isEmpty()) {
                    vip = AstmoraVpnService.getActiveVip();
                }
                if (vip.isEmpty()) {
                    long h = MoraApplication.getCoreHandle();
                    if (h != 0L) {
                        try {
                            JSONObject coreSt = new JSONObject(NativeBridge.statusJson(h));
                            if (!coreSt.isNull("virtual_ip")) {
                                String v = coreSt.optString("virtual_ip", "").trim();
                                if (!"null".equalsIgnoreCase(v)) {
                                    vip = v;
                                }
                            }
                        } catch (Throwable ignored) {
                        }
                    }
                }
                if (vip.isEmpty()) {
                    return new JSONObject()
                            .put("ok", false)
                            .put("error", "节点尚未分配虚拟 IP（请先入网或启动完整版节点后再开启 VPN 透明代理）")
                            .toString();
                }

                String exit = prev != null ? nonNullTrim(prev.getStringExtra(AstmoraVpnService.EXTRA_EXIT_NODE)) : "";
                String exitName = prev != null ? nonNullTrim(prev.getStringExtra(AstmoraVpnService.EXTRA_EXIT_NAME)) : "";
                boolean bypassLan = prev == null || prev.getBooleanExtra(AstmoraVpnService.EXTRA_BYPASS_LAN, true);
                boolean bypassChina = prev == null || prev.getBooleanExtra(AstmoraVpnService.EXTRA_BYPASS_CHINA, true);
                boolean acceptRoutes = prev == null || prev.getBooleanExtra(AstmoraVpnService.EXTRA_ACCEPT_ROUTES, true);
                String excludeRoutesJson = nonEmptyOr(prev != null ? prev.getStringExtra(AstmoraVpnService.EXTRA_EXCLUDE_ROUTES_JSON) : null, "[]");
                String excludeAppsJson = nonEmptyOr(prev != null ? prev.getStringExtra(AstmoraVpnService.EXTRA_EXCLUDE_APPS_JSON) : null, "[]");
                String subnetRoutesJson = nonEmptyOr(prev != null ? prev.getStringExtra(AstmoraVpnService.EXTRA_SUBNET_ROUTES_JSON) : null, "[]");
                String subnetCidrsJson = nonEmptyOr(prev != null ? prev.getStringExtra(AstmoraVpnService.EXTRA_SUBNET_CIDRS_JSON) : null, "[]");

                final PendingTunConfig req = new PendingTunConfig(
                        vip,
                        exit,
                        exitName,
                        bypassLan,
                        bypassChina,
                        excludeRoutesJson,
                        excludeAppsJson,
                        acceptRoutes,
                        subnetRoutesJson,
                        subnetCidrsJson,
                        normalized);
                boolean needsPerm = VpnService.prepare(MainActivity.this) != null;
                uiHandler.post(() -> startOrRequestVpn(req));
                return new JSONObject()
                        .put("ok", true)
                        .put("http_proxy_port", normalized)
                        .put("needs_permission", needsPerm)
                        .toString();
            } catch (Throwable t) {
                try {
                    return new JSONObject()
                            .put("ok", false)
                            .put("error", t.getMessage() != null ? t.getMessage() : "配置 VPN 透明代理失败")
                            .toString();
                } catch (Throwable ignored) {
                    return "{\"ok\":false}";
                }
            }
        }
    }

    private static String nonNullTrim(String s) {
        return s == null ? "" : s.trim();
    }

    private static String nonEmptyOr(String s, String fallback) {
        if (s == null) return fallback;
        String t = s.trim();
        return t.isEmpty() ? fallback : t;
    }
}
