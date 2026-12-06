package ai.astmora.moralink;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.net.IpPrefix;
import android.net.ProxyInfo;
import android.net.VpnService;
import android.os.Build;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.util.Log;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicLong;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Zero-trust Android L3 TUN VpnService sharing `MoraApplication`'s live `NodeRuntime`:
 * - Runs builder setup + `establish()` off the main thread with generation cancellation
 * - Consumes Rust `planRoutesJson` (honoring Android's 450-route Binder cap)
 * - Safely skips loopback/unspecified/multicast prefixes that `Builder.excludeRoute()` rejects
 * - Uses fast throw-route batch installation with defensive per-route fallback + EBUSY retry
 * - Excludes `ai.astmora.moralink` via `addDisallowedApplication` to prevent control/P2P loops
 * - Hands off the detached TUN fd into `NativeBridge.vpnStartFd` bound to live `NodeRuntime`
 */
public class AstmoraVpnService extends VpnService {
    private static final String TAG = "AstmoraVpn";

    public static final String ACTION_START = "ai.astmora.moralink.VPN_START";
    public static final String ACTION_STOP = "ai.astmora.moralink.VPN_STOP";
    public static final String EXTRA_LOCAL_VIP = "local_vip";
    public static final String EXTRA_EXIT_NODE = "exit_node";
    public static final String EXTRA_EXIT_NAME = "exit_name";
    public static final String EXTRA_BYPASS_LAN = "bypass_lan";
    public static final String EXTRA_BYPASS_CHINA = "bypass_china_ips";
    public static final String EXTRA_ACCEPT_ROUTES = "accept_routes";
    public static final String EXTRA_EXCLUDE_ROUTES_JSON = "exclude_routes_json";
    public static final String EXTRA_EXCLUDE_APPS_JSON = "exclude_apps_json";
    public static final String EXTRA_SUBNET_ROUTES_JSON = "subnet_routes_json";
    public static final String EXTRA_SUBNET_CIDRS_JSON = "subnet_cidrs_json";
    public static final String EXTRA_ROUTE_REQ_JSON = "route_req_json";
    public static final String EXTRA_VPN_CFG_JSON = "vpn_cfg_json";
    public static final String EXTRA_HTTP_PROXY_PORT = "http_proxy_port";

    private static final String CHANNEL_ID = "moralink_tun";
    private static final int NOTIF_ID = 5559;
    private static final int TUN_MTU = 1280;
    private static final long ESTABLISH_BUSY_TIMEOUT_MS = 3200L;
    private static final long ESTABLISH_BUSY_RETRY_MS = 160L;

    private static volatile boolean sRunning = false;
    private static volatile String sActiveVip = "";
    private static volatile String sActiveExitNode = "";
    private static volatile String sLastError = "";
    private static volatile int sActiveHttpProxyPort = 0;
    private static volatile Intent sLastStartIntent = null;

    private final ExecutorService vpnExecutor = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "moralink-vpn-worker");
        t.setDaemon(true);
        return t;
    });
    private final AtomicLong generation = new AtomicLong(0L);

    public static boolean isRunning() {
        return sRunning;
    }

    public static String getActiveVip() {
        return sActiveVip != null ? sActiveVip : "";
    }

    public static String getActiveExitNode() {
        return sActiveExitNode != null ? sActiveExitNode : "";
    }

    public static String getLastError() {
        return sLastError != null ? sLastError : "";
    }

    public static void setLastError(String err) {
        sLastError = err != null ? err : "";
    }

    public static int getActiveHttpProxyPort() {
        return sActiveHttpProxyPort;
    }

    public static Intent copyLastStartIntent() {
        Intent i = sLastStartIntent;
        return i != null ? new Intent(i) : null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null || ACTION_STOP.equals(intent.getAction())) {
            generation.incrementAndGet();
            vpnExecutor.execute(() -> {
                stopVpn();
                stopSelf();
            });
            return START_NOT_STICKY;
        }
        if (ACTION_START.equals(intent.getAction())) {
            final long gen = generation.incrementAndGet();
            final Intent copied = new Intent(intent);
            String vipHint = copied.getStringExtra(EXTRA_LOCAL_VIP);
            promoteForeground(vipHint != null && !vipHint.trim().isEmpty() ? vipHint.trim() : "正在连接…");
            vpnExecutor.execute(() -> {
                if (generation.get() != gen) {
                    return;
                }
                if (!startVpn(copied, gen)) {
                    if (generation.get() == gen) {
                        stopVpn();
                        stopSelf();
                    }
                }
            });
        }
        return START_STICKY;
    }

    private boolean startVpn(Intent intent, long gen) {
        try {
            sLastError = "";
            long handle = MoraApplication.ensureCoreStarted(this);
            if (handle == 0L) {
                sLastError = "原生内核尚未就绪";
                Log.e(TAG, "startVpn failed: core handle is 0");
                return false;
            }
            NativeBridge.vpnStop(handle);

            JSONObject coreStatus = new JSONObject(NativeBridge.statusJson(handle));
            String overlayCidr = coreStatus.isNull("overlay_cidr")
                    ? ""
                    : coreStatus.optString("overlay_cidr", "").trim();
            if (overlayCidr.isEmpty() || "null".equalsIgnoreCase(overlayCidr)) {
                overlayCidr = "10.123.45.0/24";
            }

            String localVip = intent.getStringExtra(EXTRA_LOCAL_VIP);
            if (localVip != null) {
                localVip = localVip.trim();
                if ("null".equalsIgnoreCase(localVip)) {
                    localVip = "";
                }
            }
            if (localVip == null || localVip.isEmpty()) {
                localVip = coreStatus.isNull("virtual_ip")
                        ? ""
                        : coreStatus.optString("virtual_ip", "").trim();
                if ("null".equalsIgnoreCase(localVip)) {
                    localVip = "";
                }
            }
            if (localVip.isEmpty()) {
                sLastError = "尚未获取到虚拟 IP，请先完成入网";
                Log.e(TAG, "startVpn failed: no virtual_ip");
                return false;
            }

            String exitNode = intent.getStringExtra(EXTRA_EXIT_NODE);
            exitNode = exitNode != null ? exitNode.trim() : "";
            String exitName = intent.getStringExtra(EXTRA_EXIT_NAME);
            exitName = exitName != null ? exitName.trim() : "";
            boolean bypassLan = intent.getBooleanExtra(EXTRA_BYPASS_LAN, true);
            boolean bypassChina = intent.getBooleanExtra(EXTRA_BYPASS_CHINA, true);
            boolean acceptRoutes = intent.hasExtra(EXTRA_ACCEPT_ROUTES)
                    ? intent.getBooleanExtra(EXTRA_ACCEPT_ROUTES, true)
                    : coreStatus.optBoolean("accept_routes", true);
            int httpProxyPort = intent.getIntExtra(EXTRA_HTTP_PROXY_PORT, 0);
            JSONArray excludeCidrs = parseIpv4ExcludeCidrs(intent.getStringExtra(EXTRA_EXCLUDE_ROUTES_JSON));
            List<String> excludeApps = parseExcludeApps(intent.getStringExtra(EXTRA_EXCLUDE_APPS_JSON));

            // Collect accepted SD-WAN remote LAN subnet CIDRs & entries from Intent + live Rust core.
            List<String> subnetCidrs = new ArrayList<>();
            JSONArray subnetEntries = new JSONArray();
            if (acceptRoutes) {
                mergeSubnetCidrs(subnetCidrs, intent.getStringExtra(EXTRA_SUBNET_CIDRS_JSON));
                mergeSubnetEntries(subnetCidrs, subnetEntries, intent.getStringExtra(EXTRA_SUBNET_ROUTES_JSON));
                JSONArray coreSubnetCidrs = coreStatus.optJSONArray("accepted_subnet_routes");
                if (coreSubnetCidrs != null) {
                    mergeSubnetCidrsArray(subnetCidrs, coreSubnetCidrs);
                }
                JSONArray coreSubnetEntries = coreStatus.optJSONArray("accepted_subnet_entries");
                if (coreSubnetEntries != null) {
                    mergeSubnetEntriesArray(subnetCidrs, subnetEntries, coreSubnetEntries);
                }
            }

            JSONObject bypassObj = new JSONObject();
            bypassObj.put("bypass_lan", bypassLan);
            bypassObj.put("bypass_china_ips", bypassChina);
            bypassObj.put("exclude_routes", excludeCidrs);

            String routeReqJson = intent.getStringExtra(EXTRA_ROUTE_REQ_JSON);
            if (routeReqJson == null || routeReqJson.trim().isEmpty()) {
                JSONObject platform = new JSONObject();
                platform.put("platform", "android");
                platform.put("sdk", Build.VERSION.SDK_INT);

                JSONArray mandatory = new JSONArray();
                mandatory.put(overlayCidr);
                for (String sc : subnetCidrs) {
                    mandatory.put(sc);
                }

                JSONObject req = new JSONObject();
                req.put("platform", platform);
                req.put("mandatory_routes", mandatory);
                req.put("exit_enabled", !exitNode.isEmpty());
                req.put("bypass", bypassObj);
                routeReqJson = req.toString();
            }

            JSONObject planResp = new JSONObject(NativeBridge.planRoutesJson(routeReqJson));
            if (!planResp.optBoolean("ok", false)) {
                sLastError = planResp.optString("error", "TUN 路由规划失败");
                Log.e(TAG, "planRoutesJson failed: " + sLastError);
                return false;
            }
            JSONObject plan = planResp.getJSONObject("plan");

            if (generation.get() != gen) {
                return false;
            }

            ParcelFileDescriptor pfd = establishWithRetry(localVip, plan, excludeApps, httpProxyPort, gen);
            if (pfd == null) {
                if (sLastError.isEmpty()) {
                    sLastError = "未获得系统 VPN 授权或被其他 VPN 占用";
                }
                Log.e(TAG, "builder.establish() returned null: " + sLastError);
                return false;
            }
            int detachedFd = pfd.detachFd();

            String vpnCfgJson = intent.getStringExtra(EXTRA_VPN_CFG_JSON);
            if (vpnCfgJson == null || vpnCfgJson.trim().isEmpty()) {
                JSONObject cfg = new JSONObject();
                cfg.put("local_vip", localVip);
                cfg.put("peers", new JSONArray());
                cfg.put("bypass", bypassObj);
                cfg.put("subnet_routes", subnetEntries);
                JSONArray installedArr = new JSONArray();
                for (String sc : subnetCidrs) {
                    installedArr.put(sc);
                }
                cfg.put("installed_subnet_cidrs", installedArr);
                if (!exitNode.isEmpty()) {
                    cfg.put("exit_node", exitNode);
                }
                vpnCfgJson = cfg.toString();
            }

            JSONObject vpnResp = new JSONObject(
                    NativeBridge.vpnStartFd(handle, detachedFd, TUN_MTU, vpnCfgJson));
            if (!vpnResp.optBoolean("ok", false)) {
                sLastError = vpnResp.optString("error", "启动 TUN 路由器失败");
                Log.e(TAG, "vpnStartFd failed: " + sLastError);
                return false;
            }

            int activeProxyPort = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                    && httpProxyPort > 0 && httpProxyPort <= 65535)
                    ? httpProxyPort
                    : 0;
            sRunning = true;
            sActiveVip = localVip;
            sActiveExitNode = exitNode;
            sActiveHttpProxyPort = activeProxyPort;
            sLastStartIntent = new Intent(intent);
            sLastError = "";
            String subnetTag = subnetCidrs.isEmpty() ? "" : " · " + subnetCidrs.size() + " 条子网";
            String proxyTag = activeProxyPort > 0 ? " · 透明抓包 :" + activeProxyPort : "";
            String banner = !exitNode.isEmpty()
                    ? localVip + " · 出口: " + (exitName.isEmpty() ? exitNode : exitName) + subnetTag + proxyTag
                    : localVip + " · " + overlayCidr + " 已互通" + subnetTag + proxyTag;
            promoteForeground(banner);
            Log.i(TAG, "VPN started cleanly vip=" + localVip
                    + " exit=" + (exitNode.isEmpty() ? "none" : exitNode)
                    + " subnets=" + subnetCidrs.size()
                    + " sdk=" + Build.VERSION.SDK_INT);
            return true;
        } catch (Throwable t) {
            sLastError = t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
            Log.e(TAG, "startVpn threw exception: " + sLastError, t);
            return false;
        }
    }

    private ParcelFileDescriptor establishWithRetry(
            String localVip, JSONObject plan, List<String> excludeApps, int httpProxyPort, long gen)
            throws Exception {
        long deadline = SystemClock.elapsedRealtime() + ESTABLISH_BUSY_TIMEOUT_MS;
        int attempt = 0;
        while (true) {
            if (generation.get() != gen) {
                return null;
            }
            Builder builder = buildInterface(localVip, plan, excludeApps, httpProxyPort);
            try {
                ParcelFileDescriptor pfd = builder.establish();
                if (pfd != null) {
                    return pfd;
                }
                attempt++;
                if (attempt >= 3 || SystemClock.elapsedRealtime() >= deadline) {
                    return null;
                }
                Log.w(TAG, "builder.establish() returned null, retrying attempt=" + attempt);
            } catch (RuntimeException error) {
                attempt++;
                String msg = error.getMessage() != null ? error.getMessage() : "";
                boolean retryable = msg.toLowerCase().contains("busy")
                        || msg.toLowerCase().contains("cannot create");
                if (!retryable || SystemClock.elapsedRealtime() >= deadline) {
                    throw error;
                }
                Log.w(TAG, "builder.establish() busy, retry=" + attempt + " err=" + msg);
            }
            try {
                Thread.sleep(ESTABLISH_BUSY_RETRY_MS);
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                return null;
            }
        }
    }

    private Builder buildInterface(
            String localVip, JSONObject plan, List<String> excludeApps, int httpProxyPort)
            throws Exception {
        Builder builder = new Builder()
                .setSession("MoraLink TUN")
                .setMtu(TUN_MTU)
                .addAddress(localVip, 32)
                .setBlocking(false);
        int disallowedAppsCount = 0;
        try {
            builder.addDisallowedApplication(getPackageName());
            disallowedAppsCount++;
        } catch (Exception ignored) {
        }
        if (excludeApps != null) {
            for (String pkg : excludeApps) {
                if (pkg == null || pkg.isEmpty() || pkg.equals(getPackageName())) {
                    continue;
                }
                try {
                    builder.addDisallowedApplication(pkg);
                    disallowedAppsCount++;
                } catch (Exception pkgErr) {
                    Log.d(TAG, "Skipping excluded app " + pkg + ": " + pkgErr.getMessage());
                }
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            builder.setMetered(false);
            if (httpProxyPort > 0 && httpProxyPort <= 65535) {
                builder.setHttpProxy(ProxyInfo.buildDirectProxy("127.0.0.1", httpProxyPort));
            }
        }

        int includedCount = 0;
        JSONArray included = plan.optJSONArray("included");
        if (included != null) {
            for (int i = 0; i < included.length(); i++) {
                String entry = included.getString(i);
                String[] parts = entry.split("/");
                try {
                    builder.addRoute(parts[0], Integer.parseInt(parts[1]));
                    includedCount++;
                } catch (Throwable routeErr) {
                    Log.w(TAG, "Skipping unsupported included route " + entry + ": " + routeErr.getMessage());
                }
            }
        }

        int excludedCount = 0;
        JSONArray excluded = plan.optJSONArray("excluded");
        if (excluded != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            List<IpPrefix> safePrefixes = new ArrayList<>(excluded.length());
            for (int i = 0; i < excluded.length(); i++) {
                String entry = excluded.getString(i);
                try {
                    String[] parts = entry.split("/");
                    InetAddress addr = InetAddress.getByName(parts[0]);
                    int pfx = Integer.parseInt(parts[1]);
                    if (!isSafeAndroidExcludePrefix(addr, pfx)) {
                        continue;
                    }
                    safePrefixes.add(new IpPrefix(addr, pfx));
                } catch (Throwable parseErr) {
                    Log.w(TAG, "Skipping unparseable excluded route " + entry + ": " + parseErr.getMessage());
                }
            }
            excludedCount = installExcludedRoutes(builder, safePrefixes);
        }

        int dnsCount = 0;
        JSONArray dns = plan.optJSONArray("dns_servers");
        if (dns != null) {
            for (int i = 0; i < dns.length(); i++) {
                String server = dns.getString(i);
                try {
                    builder.addDnsServer(server);
                    dnsCount++;
                } catch (Throwable dnsErr) {
                    Log.w(TAG, "Skipping DNS server " + server + ": " + dnsErr.getMessage());
                }
            }
        }

        Log.i(TAG, "Prepared VPN builder vip=" + localVip
                + " included=" + includedCount
                + " excluded=" + excludedCount
                + " dns=" + dnsCount
                + " disallowedApps=" + disallowedAppsCount);
        return builder;
    }

    private static boolean isSafeAndroidExcludePrefix(InetAddress addr, int prefixLen) {
        if (addr == null || prefixLen <= 0 || prefixLen > 32) {
            return false;
        }
        if (addr.isLoopbackAddress() || addr.isAnyLocalAddress() || addr.isMulticastAddress()) {
            return false;
        }
        byte[] b = addr.getAddress();
        if (b != null && b.length == 4) {
            int first = b[0] & 0xff;
            if (first == 0 || first == 127 || first >= 224) {
                return false;
            }
        }
        return true;
    }

    /**
     * Installs throw routes via fast batch reflection when permitted, falling back to
     * defensive per-route `Builder.excludeRoute()` (matching legacy astmora-link).
     */
    private static int installExcludedRoutes(Builder builder, List<IpPrefix> prefixes) {
        if (prefixes.isEmpty()) {
            return 0;
        }
        try {
            exemptHiddenRouteApi();
            Field mRoutesField = VpnService.Builder.class.getDeclaredField("mRoutes");
            mRoutesField.setAccessible(true);
            @SuppressWarnings("unchecked")
            List<Object> destination = (List<Object>) mRoutesField.get(builder);
            Class<?> routeInfo = Class.forName("android.net.RouteInfo");
            Constructor<?> ctor = routeInfo.getDeclaredConstructor(IpPrefix.class, int.class);
            ctor.setAccessible(true);
            Field throwTypeField = routeInfo.getDeclaredField("RTN_THROW");
            throwTypeField.setAccessible(true);
            int throwType = throwTypeField.getInt(null);
            List<Object> created = new ArrayList<>(prefixes.size());
            for (IpPrefix prefix : prefixes) {
                created.add(ctor.newInstance(prefix, throwType));
            }
            destination.addAll(created);
            return created.size();
        } catch (Throwable reflectionErr) {
            Log.i(TAG, "Batch throw routes unavailable, installing "
                    + prefixes.size() + " via excludeRoute: " + reflectionErr.getClass().getSimpleName());
        }
        int added = 0;
        for (IpPrefix prefix : prefixes) {
            try {
                builder.excludeRoute(prefix);
                added++;
            } catch (Throwable routeErr) {
                Log.w(TAG, "Skipping rejected excludeRoute " + prefix + ": " + routeErr.getMessage());
            }
        }
        return added;
    }

    private static void exemptHiddenRouteApi() {
        try {
            Method forName = Class.class.getDeclaredMethod("forName", String.class);
            Method getDeclaredMethod = Class.class.getDeclaredMethod(
                    "getDeclaredMethod", String.class, Class[].class);
            Class<?> runtimeClass = (Class<?>) forName.invoke(null, "dalvik.system.VMRuntime");
            Method getRuntime = (Method) getDeclaredMethod.invoke(runtimeClass, "getRuntime", null);
            Method setExemptions = (Method) getDeclaredMethod.invoke(
                    runtimeClass, "setHiddenApiExemptions", new Class[]{String[].class});
            Object runtime = getRuntime.invoke(null);
            setExemptions.invoke(runtime, (Object) new String[]{
                    "Landroid/net/VpnService$Builder;",
                    "Landroid/net/RouteInfo;"
            });
        } catch (Throwable ignored) {
        }
    }

    private static JSONArray parseIpv4ExcludeCidrs(String rawJson) {
        JSONArray out = new JSONArray();
        if (rawJson == null || rawJson.trim().isEmpty()) {
            return out;
        }
        try {
            JSONArray src = new JSONArray(rawJson);
            for (int i = 0; i < src.length(); i++) {
                String line = src.optString(i, "").trim();
                if (line.isEmpty() || line.startsWith("#") || line.startsWith("//") || line.startsWith(";")) {
                    continue;
                }
                String lower = line.toLowerCase();
                if (lower.startsWith("ip-cidr,")) {
                    String[] parts = lower.substring("ip-cidr,".length()).split(",");
                    lower = parts.length > 0 ? parts[0].trim() : "";
                } else if (lower.startsWith("ip:")) {
                    lower = lower.substring("ip:".length()).trim();
                }
                if (lower.matches("^\\d{1,3}(\\.\\d{1,3}){3}(/\\d{1,2})?$")) {
                    String cidr = lower.contains("/") ? lower : (lower + "/32");
                    String[] sp = cidr.split("/");
                    int pfx = Integer.parseInt(sp[1]);
                    if (pfx >= 2 && pfx <= 32) {
                        out.put(cidr);
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        return out;
    }

    private static List<String> parseExcludeApps(String rawJson) {
        List<String> out = new ArrayList<>();
        if (rawJson == null || rawJson.trim().isEmpty()) {
            return out;
        }
        try {
            JSONArray src = new JSONArray(rawJson);
            for (int i = 0; i < src.length(); i++) {
                String pkg = src.optString(i, "").trim();
                if (!pkg.isEmpty() && pkg.contains(".") && !out.contains(pkg)) {
                    out.add(pkg);
                }
            }
        } catch (Throwable ignored) {
        }
        return out;
    }

    private static boolean isValidIpv4Cidr(String s) {
        if (s == null) return false;
        String trimmed = s.trim();
        if (!trimmed.matches("^\\d{1,3}(\\.\\d{1,3}){3}/\\d{1,2}$")) {
            return false;
        }
        int slash = trimmed.indexOf('/');
        try {
            int pfx = Integer.parseInt(trimmed.substring(slash + 1));
            return pfx >= 8 && pfx <= 32;
        } catch (NumberFormatException ignored) {
            return false;
        }
    }

    private static void mergeSubnetCidrs(List<String> dst, String rawJson) {
        if (rawJson == null || rawJson.trim().isEmpty()) return;
        try {
            mergeSubnetCidrsArray(dst, new JSONArray(rawJson));
        } catch (Throwable ignored) {
        }
    }

    private static void mergeSubnetCidrsArray(List<String> dst, JSONArray src) {
        if (src == null) return;
        for (int i = 0; i < src.length(); i++) {
            String cidr = src.optString(i, "").trim();
            if (isValidIpv4Cidr(cidr) && !dst.contains(cidr)) {
                dst.add(cidr);
            }
        }
    }

    private static void mergeSubnetEntries(List<String> cidrsDst, JSONArray entriesDst, String rawJson) {
        if (rawJson == null || rawJson.trim().isEmpty()) return;
        try {
            mergeSubnetEntriesArray(cidrsDst, entriesDst, new JSONArray(rawJson));
        } catch (Throwable ignored) {
        }
    }

    private static void mergeSubnetEntriesArray(List<String> cidrsDst, JSONArray entriesDst, JSONArray src) {
        if (src == null) return;
        for (int i = 0; i < src.length(); i++) {
            JSONObject item = src.optJSONObject(i);
            if (item == null) continue;
            String cidr = item.optString("cidr", "").trim();
            String nodeId = item.optString("node_id", "").trim();
            if (!isValidIpv4Cidr(cidr) || nodeId.isEmpty()) continue;
            if (!cidrsDst.contains(cidr)) {
                cidrsDst.add(cidr);
            }
            boolean dup = false;
            for (int j = 0; j < entriesDst.length(); j++) {
                JSONObject existing = entriesDst.optJSONObject(j);
                if (existing != null
                        && cidr.equals(existing.optString("cidr"))
                        && nodeId.equals(existing.optString("node_id"))) {
                    dup = true;
                    break;
                }
            }
            if (!dup) {
                try {
                    JSONObject clean = new JSONObject();
                    clean.put("cidr", cidr);
                    clean.put("node_id", nodeId);
                    entriesDst.put(clean);
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private void promoteForeground(String detailText) {
        createNotificationChannel();
        Notification notif = buildNotification(detailText);
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
            } else {
                startForeground(NOTIF_ID, notif);
            }
        } catch (Throwable ignored) {
        }
    }

    private void createNotificationChannel() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID, "MoraLink 虚拟网卡 TUN", NotificationManager.IMPORTANCE_LOW);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
    }

    private Notification buildNotification(String detailText) {
        Intent openIntent = new Intent(this, MainActivity.class);
        openIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent contentPi = PendingIntent.getActivity(
                this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        return new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("MoraLink 虚拟网卡 TUN")
                .setContentText(detailText)
                .setSmallIcon(R.drawable.ic_stat_moralink)
                .setContentIntent(contentPi)
                .setOngoing(true)
                .build();
    }

    private void stopVpn() {
        long handle = MoraApplication.getCoreHandle();
        if (handle != 0L) {
            try {
                NativeBridge.vpnStop(handle);
            } catch (Throwable ignored) {
            }
        }
        sRunning = false;
        sActiveVip = "";
        sActiveExitNode = "";
        sActiveHttpProxyPort = 0;
        try {
            stopForeground(STOP_FOREGROUND_REMOVE);
        } catch (Throwable ignored) {
        }
    }

    @Override
    public void onRevoke() {
        sLastError = "系统 VPN 已被断开或被其他 VPN 替换";
        generation.incrementAndGet();
        vpnExecutor.execute(() -> {
            stopVpn();
            stopSelf();
        });
        super.onRevoke();
    }

    @Override
    public void onDestroy() {
        generation.incrementAndGet();
        stopVpn();
        vpnExecutor.shutdownNow();
        super.onDestroy();
    }
}
