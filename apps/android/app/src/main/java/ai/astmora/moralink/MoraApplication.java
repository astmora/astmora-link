package ai.astmora.moralink;

import android.app.Application;
import android.content.Context;
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import org.json.JSONObject;

/**
 * Application-scoped lifecycle holder for MoraLink Android:
 * Keeps the Rust zero-trust NodeRuntime + AgentControlServer alive across Activity restarts
 * and backgrounding (cooperating with StandbyHostService).
 */
public final class MoraApplication extends Application {
    private static final Object CORE_LOCK = new Object();
    private static volatile long coreHandle = 0L;
    private static volatile boolean networkCallbackRegistered = false;
    private static final long NETWORK_POKE_DEBOUNCE_MS = 500L;
    private static final Handler MAIN_HANDLER = new Handler(Looper.getMainLooper());
    private static final Runnable POKE_RUNNABLE = () -> {
        long h = coreHandle;
        if (h != 0L) {
            try {
                NativeBridge.pokeReconnect(h);
            } catch (Throwable ignored) {
            }
        }
    };

    public static void scheduleNetworkPoke() {
        MAIN_HANDLER.removeCallbacks(POKE_RUNNABLE);
        MAIN_HANDLER.postDelayed(POKE_RUNNABLE, NETWORK_POKE_DEBOUNCE_MS);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        if (!"console".equals(BuildConfig.ASTMORA_MODE)) {
            AgentControlServer.ensureStarted(this);
            ShellBootstrapper.initListeners(this);
            ShellBootstrapper.tryAutoStartAsync(this, "app_create");
        }
        ensureCoreStarted(this);
        registerNetworkRoamCallback(this);
    }

    private static void registerNetworkRoamCallback(Context ctx) {
        if (networkCallbackRegistered || ctx == null) {
            return;
        }
        try {
            ConnectivityManager cm = (ConnectivityManager) ctx.getApplicationContext()
                    .getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm == null) {
                return;
            }
            // Watch underlying physical networks (Wi-Fi <-> 5G) even while our own VpnService is active,
            // since default-network callbacks stay pinned on the VPN transport during active TUN sessions.
            try {
                NetworkRequest physicalReq = new NetworkRequest.Builder()
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                        .build();
                cm.registerNetworkCallback(physicalReq, new ConnectivityManager.NetworkCallback() {
                    @Override
                    public void onAvailable(Network network) {
                        scheduleNetworkPoke();
                    }

                    @Override
                    public void onLost(Network network) {
                        scheduleNetworkPoke();
                    }

                    @Override
                    public void onLinkPropertiesChanged(Network network, LinkProperties linkProperties) {
                        scheduleNetworkPoke();
                    }
                });
            } catch (Throwable ignored) {
            }
            cm.registerDefaultNetworkCallback(new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    scheduleNetworkPoke();
                }

                @Override
                public void onLinkPropertiesChanged(Network network, LinkProperties linkProperties) {
                    scheduleNetworkPoke();
                }
            });
            networkCallbackRegistered = true;
        } catch (Throwable ignored) {
        }
    }

    private static final String PREFS_NAME = "moralink_prefs";
    private static final String KEY_ALLOW_AI_AGENT = "allow_ai_agent";
    private static final String KEY_AGENT_VIRTUAL_ONLY = "agent_virtual_only";

    public static long getCoreHandle() {
        return coreHandle;
    }

    public static boolean isAllowAiAgent(Context ctx) {
        if (ctx == null || "console".equals(BuildConfig.ASTMORA_MODE)) {
            return false;
        }
        return ctx.getApplicationContext()
                .getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
                .getBoolean(KEY_ALLOW_AI_AGENT, true);
    }

    public static boolean isAgentVirtualOnly(Context ctx) {
        if (ctx == null) {
            return true;
        }
        return ctx.getApplicationContext()
                .getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
                .getBoolean(KEY_AGENT_VIRTUAL_ONLY, true);
    }

    public static boolean setAiPolicy(Context ctx, boolean allowAiAgent, boolean agentVirtualOnly) {
        if (ctx == null || "console".equals(BuildConfig.ASTMORA_MODE)) {
            return false;
        }
        ctx.getApplicationContext()
                .getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
                .edit()
                .putBoolean(KEY_ALLOW_AI_AGENT, allowAiAgent)
                .putBoolean(KEY_AGENT_VIRTUAL_ONLY, agentVirtualOnly)
                .apply();
        long h = coreHandle;
        if (h != 0L) {
            try {
                return NativeBridge.updatePolicy(h, allowAiAgent, agentVirtualOnly) == 1;
            } catch (Throwable ignored) {
            }
        }
        return true;
    }

    public static long ensureCoreStarted(Context ctx) {
        if (ctx == null) {
            return 0L;
        }
        long existing = coreHandle;
        if (existing != 0L) {
            return existing;
        }
        synchronized (CORE_LOCK) {
            if (coreHandle != 0L) {
                return coreHandle;
            }
            Context appCtx = ctx.getApplicationContext();
            try {
                HostRuntime.applyIdentityHint(appCtx);
                String androidId = Settings.Secure.getString(
                        appCtx.getContentResolver(), Settings.Secure.ANDROID_ID);
                JSONObject cfg = new JSONObject();
                cfg.put("state_dir", appCtx.getFilesDir().getAbsolutePath());
                cfg.put("mode", BuildConfig.ASTMORA_MODE);
                cfg.put("node_name", ShellWorkarounds.friendlyDeviceName());
                if (!"console".equals(BuildConfig.ASTMORA_MODE)) {
                    cfg.put("inbound_mode", "unattended");
                    cfg.put("allow_ai_agent", isAllowAiAgent(appCtx));
                    cfg.put("agent_virtual_only", isAgentVirtualOnly(appCtx));
                }
                if (androidId != null && !androidId.isEmpty()) {
                    cfg.put("host_id_hint", androidId);
                }
                coreHandle = NativeBridge.start(cfg.toString());
            } catch (Throwable ignored) {
            }
            return coreHandle;
        }
    }
}
