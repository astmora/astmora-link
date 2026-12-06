package ai.astmora.moralink;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Queue;
import java.util.Set;

public final class MdnsHelper {
    public static final String SERVICE_TYPE = "_moralink._udp.";

    public interface DiscoveryCallback {
        void onPeerResolved(String name, String addr, String platform);
        void onPeerLost(String name);
    }

    private final Context appContext;
    private final NsdManager nsdManager;
    private NsdManager.RegistrationListener registrationListener;
    private NsdManager.DiscoveryListener discoveryListener;
    private WifiManager.MulticastLock multicastLock;

    private final Queue<NsdServiceInfo> resolveQueue = new ArrayDeque<>();
    private boolean resolving = false;

    public MdnsHelper(Context context) {
        this.appContext = context.getApplicationContext();
        this.nsdManager = (NsdManager) appContext.getSystemService(Context.NSD_SERVICE);
    }

    public static List<String> getLocalIpv4Addresses(Context context) {
        List<String> out = new ArrayList<>();
        ConnectivityManager cm = (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
        if (cm == null) {
            return out;
        }
        for (Network net : cm.getAllNetworks()) {
            LinkProperties lp = cm.getLinkProperties(net);
            if (lp == null) {
                continue;
            }
            for (LinkAddress la : lp.getLinkAddresses()) {
                InetAddress addr = la.getAddress();
                if (addr instanceof Inet4Address && !addr.isLoopbackAddress() && !addr.isLinkLocalAddress()) {
                    String ip = addr.getHostAddress();
                    if (ip != null && !out.contains(ip)) {
                        out.add(ip);
                    }
                }
            }
        }
        return out;
    }

    public synchronized void registerHost(int port) {
        unregisterHost();
        if (nsdManager == null || port <= 0) {
            return;
        }
        NsdServiceInfo info = new NsdServiceInfo();
        String friendly = Build.MODEL != null && !Build.MODEL.trim().isEmpty()
                ? Build.MODEL.trim()
                : "Android";
        String model = friendly.replaceAll("[^A-Za-z0-9._-]", "-");
        info.setServiceName("moralink-" + model);
        info.setServiceType(SERVICE_TYPE);
        info.setPort(port);
        info.setAttribute("platform", "android");
        info.setAttribute("hostname", friendly);

        registrationListener = new NsdManager.RegistrationListener() {
            @Override public void onRegistrationFailed(NsdServiceInfo serviceInfo, int errorCode) {}
            @Override public void onUnregistrationFailed(NsdServiceInfo serviceInfo, int errorCode) {}
            @Override public void onServiceRegistered(NsdServiceInfo serviceInfo) {}
            @Override public void onServiceUnregistered(NsdServiceInfo serviceInfo) {}
        };
        try {
            nsdManager.registerService(info, NsdManager.PROTOCOL_DNS_SD, registrationListener);
        } catch (Throwable ignored) {
            registrationListener = null;
        }
    }

    public synchronized void unregisterHost() {
        if (nsdManager != null && registrationListener != null) {
            try {
                nsdManager.unregisterService(registrationListener);
            } catch (Throwable ignored) {
            }
            registrationListener = null;
        }
    }

    public synchronized void startDiscovery(DiscoveryCallback callback) {
        stopDiscovery();
        if (nsdManager == null) {
            return;
        }
        acquireMulticastLock();
        final Set<String> selfIps = new HashSet<>(getLocalIpv4Addresses(appContext));
        discoveryListener = new NsdManager.DiscoveryListener() {
            @Override public void onStartDiscoveryFailed(String serviceType, int errorCode) {
                stopDiscovery();
            }

            @Override public void onStopDiscoveryFailed(String serviceType, int errorCode) {}

            @Override public void onDiscoveryStarted(String serviceType) {}

            @Override public void onDiscoveryStopped(String serviceType) {}

            @Override
            public void onServiceFound(NsdServiceInfo serviceInfo) {
                if (serviceInfo == null) {
                    return;
                }
                enqueueResolve(serviceInfo, selfIps, callback);
            }

            @Override
            public void onServiceLost(NsdServiceInfo serviceInfo) {
                if (serviceInfo != null && callback != null) {
                    callback.onPeerLost(serviceInfo.getServiceName());
                }
            }
        };
        try {
            nsdManager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, discoveryListener);
        } catch (Throwable ignored) {
            discoveryListener = null;
            releaseMulticastLock();
        }
    }

    public synchronized void stopDiscovery() {
        resolveQueue.clear();
        resolving = false;
        if (nsdManager != null && discoveryListener != null) {
            try {
                nsdManager.stopServiceDiscovery(discoveryListener);
            } catch (Throwable ignored) {
            }
            discoveryListener = null;
        }
        releaseMulticastLock();
    }

    private synchronized void enqueueResolve(NsdServiceInfo info, Set<String> selfIps, DiscoveryCallback callback) {
        if (discoveryListener == null) {
            return;
        }
        resolveQueue.add(info);
        if (!resolving) {
            pumpResolve(selfIps, callback);
        }
    }

    private synchronized void pumpResolve(Set<String> selfIps, DiscoveryCallback callback) {
        if (nsdManager == null || discoveryListener == null) {
            resolveQueue.clear();
            resolving = false;
            return;
        }
        NsdServiceInfo next = resolveQueue.poll();
        if (next == null) {
            resolving = false;
            return;
        }
        resolving = true;
        try {
            nsdManager.resolveService(next, new NsdManager.ResolveListener() {
                @Override
                public void onResolveFailed(NsdServiceInfo serviceInfo, int errorCode) {
                    onResolveFinished(selfIps, callback);
                }

                @Override
                public void onServiceResolved(NsdServiceInfo serviceInfo) {
                    try {
                        InetAddress host = serviceInfo.getHost();
                        int port = serviceInfo.getPort();
                        if (host instanceof Inet4Address && port > 0) {
                            String ip = host.getHostAddress();
                            if (ip != null && !selfIps.contains(ip) && callback != null) {
                                Map<String, byte[]> attrs = serviceInfo.getAttributes();
                                String platform = normalizePlatform(readAttr(attrs, "platform"));
                                String hostname = readAttr(attrs, "hostname");
                                String rawName = serviceInfo.getServiceName();
                                String cleanName = !hostname.isEmpty()
                                        ? hostname
                                        : stripMoradeskPrefix(rawName);
                                callback.onPeerResolved(cleanName, ip + ":" + port, platform);
                            }
                        }
                    } finally {
                        onResolveFinished(selfIps, callback);
                    }
                }
            });
        } catch (Throwable ignored) {
            resolving = false;
        }
    }

    private synchronized void onResolveFinished(Set<String> selfIps, DiscoveryCallback callback) {
        resolving = false;
        if (discoveryListener != null && !resolveQueue.isEmpty()) {
            pumpResolve(selfIps, callback);
        }
    }

    private void acquireMulticastLock() {
        try {
            WifiManager wm = (WifiManager) appContext.getSystemService(Context.WIFI_SERVICE);
            if (wm != null && multicastLock == null) {
                multicastLock = wm.createMulticastLock("moralink-mdns");
                multicastLock.setReferenceCounted(false);
                multicastLock.acquire();
            }
        } catch (Throwable ignored) {
        }
    }

    private void releaseMulticastLock() {
        try {
            if (multicastLock != null && multicastLock.isHeld()) {
                multicastLock.release();
            }
        } catch (Throwable ignored) {
        }
        multicastLock = null;
    }

    private static String readAttr(Map<String, byte[]> attrs, String key) {
        if (attrs == null || key == null) return "";
        byte[] raw = attrs.get(key);
        if (raw == null || raw.length == 0) return "";
        return new String(raw, StandardCharsets.UTF_8).trim();
    }

    private static String stripMoradeskPrefix(String raw) {
        if (raw == null) return "";
        String t = raw.trim();
        if (t.toLowerCase(Locale.ROOT).startsWith("moralink-")) {
            String stripped = t.substring("moralink-".length()).trim();
            if (!stripped.isEmpty()) return stripped;
        }
        return t;
    }

    static String normalizePlatform(String raw) {
        if (raw == null) return "";
        String low = raw.trim().toLowerCase(Locale.ROOT);
        if ("windows".equals(low) || "win".equals(low) || "win32".equals(low) || "win64".equals(low)) {
            return "windows";
        }
        if ("linux".equals(low) || "gnu/linux".equals(low)) {
            return "linux";
        }
        if ("android".equals(low)) {
            return "android";
        }
        if ("macos".equals(low) || "darwin".equals(low) || "osx".equals(low) || "mac".equals(low)) {
            return "macos";
        }
        return "";
    }
}
