package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.Rect;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.IInterface;
import android.system.Os;
import android.util.Log;
import android.view.Display;
import android.view.Surface;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Shell 特权显示管理：免授权弹窗创建镜像虚拟屏、屏幕属性与旋转监听、物理屏息屏/唤醒与横竖屏旋转。
 */
@SuppressLint("PrivateApi,BlockedPrivateApi,SoonBlockedPrivateApi,DiscouragedPrivateApi")
public final class ShellDisplayControl {
    private static final String TAG = "MoraLinkShell";
    private static final int POWER_MODE_OFF = 0;
    private static final int POWER_MODE_NORMAL = 2;
    private static final long EVENT_FLAG_DISPLAY_CHANGED = 1L << 2;

    public static final class DisplaySpec {
        public final int width;
        public final int height;
        public final int rotation;
        public final int layerStack;
        public final int dpi;

        DisplaySpec(int width, int height, int rotation, int layerStack, int dpi) {
            this.width = Math.max(2, width);
            this.height = Math.max(2, height);
            this.rotation = rotation;
            this.layerStack = layerStack;
            this.dpi = dpi > 0 ? dpi : 320;
        }
    }

    public static final class MirrorHandle {
        private final VirtualDisplay virtualDisplay;
        private final IBinder surfaceControlDisplay;

        MirrorHandle(VirtualDisplay virtualDisplay, IBinder surfaceControlDisplay) {
            this.virtualDisplay = virtualDisplay;
            this.surfaceControlDisplay = surfaceControlDisplay;
        }

        public void pokeInitialFrame(int width, int height, int dpi) {
            if (virtualDisplay != null) {
                try {
                    virtualDisplay.resize(width, height, dpi ^ 1);
                } catch (Throwable ignored) {
                }
            }
        }

        public void release() {
            if (virtualDisplay != null) {
                try {
                    virtualDisplay.setSurface(null);
                } catch (Throwable ignored) {
                }
                try {
                    virtualDisplay.release();
                } catch (Throwable ignored) {
                }
            }
            if (surfaceControlDisplay != null) {
                destroySurfaceControlDisplay(surfaceControlDisplay);
            }
        }
    }

    public static final class AppDisplayHandle {
        public final VirtualDisplay virtualDisplay;
        public final int displayId;

        AppDisplayHandle(VirtualDisplay virtualDisplay, int displayId) {
            this.virtualDisplay = virtualDisplay;
            this.displayId = displayId;
        }

        public void pokeInitialFrame(int width, int height, int dpi) {
            try {
                virtualDisplay.resize(width, height, dpi ^ 1);
            } catch (Throwable ignored) {
            }
        }

        public void resize(int width, int height, int dpi) {
            try {
                virtualDisplay.resize(width, height, dpi);
            } catch (Throwable ignored) {
            }
        }

        public void setSurface(Surface surface) {
            try {
                virtualDisplay.setSurface(surface);
            } catch (Throwable ignored) {
            }
        }

        public void release() {
            try {
                virtualDisplay.setSurface(null);
            } catch (Throwable ignored) {
            }
            try {
                virtualDisplay.release();
            } catch (Throwable ignored) {
            }
        }
    }

    private static volatile boolean screenBlankedByUs = false;
    private static volatile Class<?> displayControlClass;
    private static volatile boolean displayControlLoaded = false;

    private ShellDisplayControl() {}

    public static DisplaySpec queryDisplaySpec() {
        DisplaySpec spec = queryDisplaySpecForId(Display.DEFAULT_DISPLAY);
        if (spec != null) {
            return spec;
        }
        DisplaySpec parsed = parseFromDumpsys();
        return parsed != null ? parsed : new DisplaySpec(1080, 2400, 0, 0, 400);
    }

    public static DisplaySpec queryDisplaySpecForId(int displayId) {
        try {
            Object dmg = getDisplayManagerGlobal();
            if (dmg != null) {
                Method m = dmg.getClass().getMethod("getDisplayInfo", int.class);
                Object info = m.invoke(dmg, displayId);
                if (info != null) {
                    Class<?> cls = info.getClass();
                    int w = cls.getDeclaredField("logicalWidth").getInt(info);
                    int h = cls.getDeclaredField("logicalHeight").getInt(info);
                    int rot = cls.getDeclaredField("rotation").getInt(info);
                    int layerStack = cls.getDeclaredField("layerStack").getInt(info);
                    int dpi = cls.getDeclaredField("logicalDensityDpi").getInt(info);
                    if (w > 0 && h > 0) {
                        return new DisplaySpec(w, h, rot, layerStack, dpi);
                    }
                }
            }
        } catch (Throwable t) {
            if (displayId == Display.DEFAULT_DISPLAY) {
                Log.w(TAG, "DisplayManagerGlobal.getDisplayInfo failed: " + t.getMessage());
            }
        }
        return null;
    }

    public static AppDisplayHandle createAppVirtualDisplay(
            Context ctx, String name, int width, int height, int dpi, Surface surface) {
        DisplayManager dm = (DisplayManager) ctx.getSystemService(Context.DISPLAY_SERVICE);
        if (dm == null) {
            throw new IllegalStateException("无法获取 DisplayManager 服务");
        }
        int fPublic = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_PUBLIC", 1 << 0);
        int fPresentation = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_PRESENTATION", 1 << 1);
        int fOwnContent = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_OWN_CONTENT_ONLY", 1 << 3);
        int fSupportsTouch = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_SUPPORTS_TOUCH", 1 << 6);
        int fRotatesWithContent = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_ROTATES_WITH_CONTENT", 1 << 7);
        int fDestroyContentOnRemoval = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_DESTROY_CONTENT_ON_REMOVAL", 1 << 8);
        int fTrusted = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_TRUSTED", 1 << 10);
        int fOwnGroup = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_OWN_DISPLAY_GROUP", 1 << 11);
        int fAlwaysUnlocked = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_ALWAYS_UNLOCKED", 1 << 12);
        int fTouchFeedbackDisabled = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_TOUCH_FEEDBACK_DISABLED", 1 << 13);
        int fOwnFocus = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_OWN_FOCUS", 1 << 14);
        int fStealTopFocusDisabled = getDisplayFlag("VIRTUAL_DISPLAY_FLAG_STEAL_TOP_FOCUS_DISABLED", 0);

        int[] tiers = new int[] {
            fPublic | fOwnContent | fSupportsTouch | fRotatesWithContent | fDestroyContentOnRemoval
                    | fTrusted | fOwnGroup | fAlwaysUnlocked | fTouchFeedbackDisabled
                    | fOwnFocus | fStealTopFocusDisabled,
            fPublic | fOwnContent | fSupportsTouch | fRotatesWithContent | fDestroyContentOnRemoval | fTrusted,
            fPublic | fPresentation | fOwnContent | fSupportsTouch | fRotatesWithContent | fDestroyContentOnRemoval,
            fPublic | fPresentation | fOwnContent | fSupportsTouch | fRotatesWithContent,
        };

        Throwable lastErr = null;
        for (int flags : tiers) {
            try {
                VirtualDisplay vd = dm.createVirtualDisplay(name, width, height, dpi, surface, flags);
                if (vd != null && vd.getDisplay() != null && vd.getDisplay().getDisplayId() > Display.DEFAULT_DISPLAY) {
                    int did = vd.getDisplay().getDisplayId();
                    Log.i(TAG, "createAppVirtualDisplay(" + name + ") ok: displayId=" + did
                            + " " + width + "x" + height + "@" + dpi + "dpi flags=0x" + Integer.toHexString(flags));
                    return new AppDisplayHandle(vd, did);
                }
                if (vd != null) {
                    vd.release();
                }
            } catch (Throwable t) {
                lastErr = t;
                Log.w(TAG, "createAppVirtualDisplay(flags=0x" + Integer.toHexString(flags) + ") 失败: " + t.getMessage());
            }
        }
        throw new IllegalStateException("创建应用独立 VirtualDisplay 失败", lastErr);
    }

    private static int getDisplayFlag(String fieldName, int fallback) {
        try {
            Field f = DisplayManager.class.getField(fieldName);
            return f.getInt(null);
        } catch (Throwable ignored) {
            return fallback;
        }
    }

    public static MirrorHandle createMirrorDisplay(String name, int width, int height, Surface surface) {
        try {
            Method createVd = android.hardware.display.DisplayManager.class.getMethod(
                    "createVirtualDisplay",
                    String.class, int.class, int.class, int.class, Surface.class);
            VirtualDisplay vd = (VirtualDisplay) createVd.invoke(
                    null, name, width, height, Display.DEFAULT_DISPLAY, surface);
            if (vd != null) {
                return new MirrorHandle(vd, null);
            }
        } catch (Throwable t) {
            Log.w(TAG, "DisplayManager.createVirtualDisplay failed, trying SurfaceControl: " + t);
        }

        try {
            DisplaySpec spec = queryDisplaySpec();
            Class<?> scCls = Class.forName("android.view.SurfaceControl");
            boolean secure = Build.VERSION.SDK_INT < Build.VERSION_CODES.R
                    || (Build.VERSION.SDK_INT == Build.VERSION_CODES.R && !"S".equals(Build.VERSION.CODENAME));
            IBinder token = (IBinder) scCls.getMethod("createDisplay", String.class, boolean.class)
                    .invoke(null, name, secure);
            scCls.getMethod("openTransaction").invoke(null);
            try {
                scCls.getMethod("setDisplaySurface", IBinder.class, Surface.class)
                        .invoke(null, token, surface);
                scCls.getMethod("setDisplayProjection", IBinder.class, int.class, Rect.class, Rect.class)
                        .invoke(null, token, 0,
                                new Rect(0, 0, spec.width, spec.height),
                                new Rect(0, 0, width, height));
                scCls.getMethod("setDisplayLayerStack", IBinder.class, int.class)
                        .invoke(null, token, spec.layerStack);
            } finally {
                scCls.getMethod("closeTransaction").invoke(null);
            }
            return new MirrorHandle(null, token);
        } catch (Throwable t) {
            throw new IllegalStateException("免弹窗镜像 VirtualDisplay 与 SurfaceControl 均失败", t);
        }
    }

    public static Object registerDisplayListener(Handler handler, Runnable onChanged) {
        return registerDisplayListenerForId(Display.DEFAULT_DISPLAY, handler, onChanged);
    }

    public static Object registerDisplayListenerForId(int targetDisplayId, Handler handler, Runnable onChanged) {
        try {
            Object dmg = getDisplayManagerGlobal();
            if (dmg == null) {
                return null;
            }
            Class<?> listenerCls = Class.forName("android.hardware.display.DisplayManager$DisplayListener");
            Object proxy = Proxy.newProxyInstance(
                    ClassLoader.getSystemClassLoader(),
                    new Class<?>[] { listenerCls },
                    (p, method, args) -> {
                        if ("onDisplayChanged".equals(method.getName())
                                && args != null && args.length >= 1
                                && ((Integer) args[0]) == targetDisplayId) {
                            onChanged.run();
                        } else if ("toString".equals(method.getName())) {
                            return "MoraLinkShellDisplayListener#" + targetDisplayId;
                        }
                        return null;
                    });
            try {
                dmg.getClass()
                        .getMethod("registerDisplayListener", listenerCls, Handler.class, long.class, String.class)
                        .invoke(dmg, proxy, handler, EVENT_FLAG_DISPLAY_CHANGED, ShellWorkarounds.PACKAGE_NAME);
            } catch (NoSuchMethodException e1) {
                try {
                    dmg.getClass()
                            .getMethod("registerDisplayListener", listenerCls, Handler.class, long.class)
                            .invoke(dmg, proxy, handler, EVENT_FLAG_DISPLAY_CHANGED);
                } catch (NoSuchMethodException e2) {
                    dmg.getClass()
                            .getMethod("registerDisplayListener", listenerCls, Handler.class)
                            .invoke(dmg, proxy, handler);
                }
            }
            return proxy;
        } catch (Throwable t) {
            Log.w(TAG, "registerDisplayListener skipped: " + t.getMessage());
            return null;
        }
    }

    public static void unregisterDisplayListener(Object proxy) {
        if (proxy == null) {
            return;
        }
        try {
            Object dmg = getDisplayManagerGlobal();
            Class<?> listenerCls = Class.forName("android.hardware.display.DisplayManager$DisplayListener");
            if (dmg != null) {
                dmg.getClass().getMethod("unregisterDisplayListener", listenerCls).invoke(dmg, proxy);
            }
        } catch (Throwable ignored) {
        }
    }

    public static boolean isScreenBlanked() {
        return screenBlankedByUs;
    }

    public static boolean setScreenPowerMode(boolean on) {
        int mode = on ? POWER_MODE_NORMAL : POWER_MODE_OFF;
        boolean ok = false;
        try {
            Class<?> scCls = Class.forName("android.view.SurfaceControl");
            Method setMode = scCls.getMethod("setDisplayPowerMode", IBinder.class, int.class);

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                long[] ids = getPhysicalDisplayIds(scCls);
                if (ids != null && ids.length > 0) {
                    boolean allOk = true;
                    for (long id : ids) {
                        IBinder token = getPhysicalDisplayToken(scCls, id);
                        if (token != null) {
                            setMode.invoke(null, token, mode);
                        } else {
                            allOk = false;
                        }
                    }
                    ok = allOk;
                }
            }

            if (!ok) {
                IBinder builtin = getBuiltInDisplayToken(scCls);
                if (builtin != null) {
                    setMode.invoke(null, builtin, mode);
                    ok = true;
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "setScreenPowerMode(" + on + ") failed: " + t.getMessage());
        }

        if (!ok && Build.VERSION.SDK_INT >= 35) {
            try {
                Object dmg = getDisplayManagerGlobal();
                if (dmg != null) {
                    Method reqPower = dmg.getClass().getMethod("requestDisplayPower", int.class, boolean.class);
                    ok = (boolean) reqPower.invoke(dmg, Display.DEFAULT_DISPLAY, on);
                }
            } catch (Throwable ignored) {
            }
        }

        if (ok) {
            screenBlankedByUs = !on;
        }
        return ok;
    }

    public static void restoreScreenPowerIfNeeded() {
        if (screenBlankedByUs) {
            setScreenPowerMode(true);
            screenBlankedByUs = false;
        }
    }

    public static boolean isInteractive() {
        try {
            IBinder b = (IBinder) ShellWorkarounds.getSystemServiceBinder("power");
            if (b == null) {
                return true;
            }
            Class<?> stub = Class.forName("android.os.IPowerManager$Stub");
            IInterface pm = (IInterface) stub.getMethod("asInterface", IBinder.class).invoke(null, b);
            return (boolean) pm.getClass().getMethod("isInteractive").invoke(pm);
        } catch (Throwable t) {
            return true;
        }
    }

    public static void toggleRotation() {
        toggleRotationForDisplay(Display.DEFAULT_DISPLAY);
    }

    public static void toggleRotationForDisplay(int displayId) {
        try {
            IBinder b = (IBinder) ShellWorkarounds.getSystemServiceBinder("window");
            if (b == null) {
                return;
            }
            Class<?> stub = Class.forName("android.view.IWindowManager$Stub");
            IInterface wm = (IInterface) stub.getMethod("asInterface", IBinder.class).invoke(null, b);
            boolean autoRotate = false;
            try {
                autoRotate = !((boolean) wm.getClass().getMethod("isDisplayRotationFrozen", int.class).invoke(wm, displayId));
            } catch (NoSuchMethodException e0) {
                if (displayId == Display.DEFAULT_DISPLAY) {
                    autoRotate = !((boolean) wm.getClass().getMethod("isRotationFrozen").invoke(wm));
                }
            }
            DisplaySpec cur = queryDisplaySpecForId(displayId);
            int curRot = cur != null ? cur.rotation : 0;
            int nextRot = (curRot & 1) ^ 1;
            try {
                wm.getClass().getMethod("freezeDisplayRotation", int.class, int.class, String.class)
                        .invoke(wm, displayId, nextRot, "MoraLink");
            } catch (NoSuchMethodException e1) {
                try {
                    wm.getClass().getMethod("freezeDisplayRotation", int.class, int.class)
                            .invoke(wm, displayId, nextRot);
                } catch (NoSuchMethodException e2) {
                    if (displayId == Display.DEFAULT_DISPLAY) {
                        wm.getClass().getMethod("freezeRotation", int.class).invoke(wm, nextRot);
                    }
                }
            }
            if (autoRotate) {
                try {
                    wm.getClass().getMethod("thawDisplayRotation", int.class, String.class)
                            .invoke(wm, displayId, "MoraLink");
                } catch (NoSuchMethodException e1) {
                    try {
                        wm.getClass().getMethod("thawDisplayRotation", int.class)
                                .invoke(wm, displayId);
                    } catch (NoSuchMethodException e2) {
                        if (displayId == Display.DEFAULT_DISPLAY) {
                            wm.getClass().getMethod("thawRotation").invoke(wm);
                        }
                    }
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "toggleRotation(" + displayId + ") failed: " + t.getMessage());
        }
    }

    private static Object getDisplayManagerGlobal() {
        try {
            Class<?> dmgCls = Class.forName("android.hardware.display.DisplayManagerGlobal");
            return dmgCls.getDeclaredMethod("getInstance").invoke(null);
        } catch (Throwable t) {
            return null;
        }
    }

    private static void destroySurfaceControlDisplay(IBinder token) {
        try {
            Class<?> scCls = Class.forName("android.view.SurfaceControl");
            scCls.getMethod("destroyDisplay", IBinder.class).invoke(null, token);
        } catch (Throwable ignored) {
        }
    }

    private static Class<?> getDisplayControlClass() {
        if (!displayControlLoaded) {
            synchronized (ShellDisplayControl.class) {
                if (!displayControlLoaded) {
                    displayControlLoaded = true;
                    try {
                        Class<?> factory = Class.forName("com.android.internal.os.ClassLoaderFactory");
                        Method createCl = factory.getDeclaredMethod(
                                "createClassLoader",
                                String.class, String.class, String.class,
                                ClassLoader.class, int.class, boolean.class, String.class);
                        String sysCp = Os.getenv("SYSTEMSERVERCLASSPATH");
                        if (sysCp != null && !sysCp.isEmpty()) {
                            ClassLoader cl = (ClassLoader) createCl.invoke(
                                    null, sysCp, null, null, ClassLoader.getSystemClassLoader(), 0, true, null);
                            Class<?> cls = cl.loadClass("com.android.server.display.DisplayControl");
                            Method loadLib = Runtime.class.getDeclaredMethod("loadLibrary0", Class.class, String.class);
                            loadLib.setAccessible(true);
                            loadLib.invoke(Runtime.getRuntime(), cls, "android_servers");
                            displayControlClass = cls;
                        }
                    } catch (Throwable t) {
                        Log.w(TAG, "DisplayControl load skipped: " + t.getMessage());
                    }
                }
            }
        }
        return displayControlClass;
    }

    private static long[] getPhysicalDisplayIds(Class<?> scCls) {
        try {
            Method m = scCls.getMethod("getPhysicalDisplayIds");
            return (long[]) m.invoke(null);
        } catch (NoSuchMethodException ignored) {
        } catch (Throwable t) {
            Log.w(TAG, "SurfaceControl.getPhysicalDisplayIds error: " + t.getMessage());
        }
        Class<?> dc = getDisplayControlClass();
        if (dc != null) {
            try {
                return (long[]) dc.getMethod("getPhysicalDisplayIds").invoke(null);
            } catch (Throwable t) {
                Log.w(TAG, "DisplayControl.getPhysicalDisplayIds error: " + t.getMessage());
            }
        }
        return null;
    }

    private static IBinder getPhysicalDisplayToken(Class<?> scCls, long physicalId) {
        try {
            Method m = scCls.getMethod("getPhysicalDisplayToken", long.class);
            return (IBinder) m.invoke(null, physicalId);
        } catch (NoSuchMethodException ignored) {
        } catch (Throwable t) {
            Log.w(TAG, "SurfaceControl.getPhysicalDisplayToken error: " + t.getMessage());
        }
        Class<?> dc = getDisplayControlClass();
        if (dc != null) {
            try {
                return (IBinder) dc.getMethod("getPhysicalDisplayToken", long.class).invoke(null, physicalId);
            } catch (Throwable t) {
                Log.w(TAG, "DisplayControl.getPhysicalDisplayToken error: " + t.getMessage());
            }
        }
        return null;
    }

    private static IBinder getBuiltInDisplayToken(Class<?> scCls) {
        try {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                return (IBinder) scCls.getMethod("getBuiltInDisplay", int.class).invoke(null, 0);
            }
            return (IBinder) scCls.getMethod("getInternalDisplayToken").invoke(null);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static DisplaySpec parseFromDumpsys() {
        Process proc = null;
        try {
            proc = new ProcessBuilder("dumpsys", "display").start();
            StringBuilder sb = new StringBuilder();
            try (BufferedReader br = new BufferedReader(new InputStreamReader(proc.getInputStream()))) {
                String line;
                while ((line = br.readLine()) != null) {
                    sb.append(line).append('\n');
                }
            }
            Pattern regex = Pattern.compile(
                    "mOverrideDisplayInfo=DisplayInfo\\{\".*?, displayId 0.*?, real ([0-9]+) x ([0-9]+).*?, "
                            + "rotation ([0-9]+).*?, density ([0-9]+).*?, layerStack ([0-9]+)");
            Matcher m = regex.matcher(sb.toString());
            if (m.find()) {
                return new DisplaySpec(
                        Integer.parseInt(m.group(1)),
                        Integer.parseInt(m.group(2)),
                        Integer.parseInt(m.group(3)),
                        Integer.parseInt(m.group(5)),
                        Integer.parseInt(m.group(4)));
            }
        } catch (Throwable ignored) {
        } finally {
            if (proc != null) {
                proc.destroy();
            }
        }
        return null;
    }

    @SuppressWarnings("unused")
    private static int parseDisplayFlags(String text) {
        if (text == null) {
            return 0;
        }
        int flags = 0;
        Matcher m = Pattern.compile("FLAG_[A-Z_]+").matcher(text);
        while (m.find()) {
            try {
                Field f = Display.class.getDeclaredField(m.group());
                flags |= f.getInt(null);
            } catch (Throwable ignored) {
            }
        }
        return flags;
    }
}
