package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.annotation.TargetApi;
import android.app.Application;
import android.app.Instrumentation;
import android.content.AttributionSource;
import android.content.ContentResolver;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.pm.ApplicationInfo;
import android.os.Build;
import android.os.Looper;
import android.os.Process;
import android.util.Log;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;

/**
 * 为 `app_process` Shell 特权进程初始化 Android 系统上下文、解除隐藏 API 限制并伪装 `com.android.shell`。
 */
@SuppressLint("PrivateApi,BlockedPrivateApi,SoonBlockedPrivateApi,DiscouragedPrivateApi")
public final class ShellWorkarounds {
    private static final String TAG = "MoraLinkShell";
    public static final String PACKAGE_NAME = "com.android.shell";

    private static Class<?> activityThreadClass;
    private static Object activityThread;
    private static FakeContext fakeContext;
    private static boolean initialized = false;

    private ShellWorkarounds() {}

    public static synchronized void apply() {
        if (initialized) {
            return;
        }
        exemptHiddenApis();
        prepareMainLooper();
        initActivityThread();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            fillConfigurationController();
        }
        fillAppInfo();
        Context sysCtx = getSystemContext();
        fakeContext = new FakeContext(sysCtx);
        fillAppContext(fakeContext);
        initialized = true;
    }

    public static Context getFakeContext() {
        apply();
        return fakeContext;
    }

    public static String friendlyDeviceName() {
        String brand = Build.BRAND != null ? Build.BRAND.trim() : "";
        String model = Build.MODEL != null ? Build.MODEL.trim() : "";
        if (model.isEmpty()) {
            return brand.isEmpty() ? "Android" : brand;
        }
        if (brand.isEmpty() || model.toLowerCase().contains(brand.toLowerCase())) {
            return model;
        }
        String capBrand = brand.substring(0, 1).toUpperCase() + brand.substring(1);
        return capBrand + " " + model;
    }

    private static void exemptHiddenApis() {
        try {
            Class<?> vmRuntimeCls = Class.forName("dalvik.system.VMRuntime");
            Method getRuntime = vmRuntimeCls.getDeclaredMethod("getRuntime");
            Object runtime = getRuntime.invoke(null);
            Method exempt = vmRuntimeCls.getDeclaredMethod("setHiddenApiExemptions", String[].class);
            exempt.invoke(runtime, (Object) new String[] { "L" });
        } catch (Throwable t) {
            Log.w(TAG, "setHiddenApiExemptions skipped: " + t.getMessage());
        }
    }

    private static void prepareMainLooper() {
        if (Looper.getMainLooper() == null) {
            try {
                Looper.prepareMainLooper();
            } catch (Throwable ignored) {
            }
        }
    }

    private static void initActivityThread() {
        try {
            activityThreadClass = Class.forName("android.app.ActivityThread");
            Constructor<?> ctor = activityThreadClass.getDeclaredConstructor();
            ctor.setAccessible(true);
            activityThread = ctor.newInstance();

            Field sCurrentField = activityThreadClass.getDeclaredField("sCurrentActivityThread");
            sCurrentField.setAccessible(true);
            sCurrentField.set(null, activityThread);

            Field mSysField = activityThreadClass.getDeclaredField("mSystemThread");
            mSysField.setAccessible(true);
            mSysField.setBoolean(activityThread, true);
        } catch (Throwable t) {
            throw new IllegalStateException("初始化 ActivityThread 失败", t);
        }
    }

    private static void fillConfigurationController() {
        try {
            Class<?> cfgCtrlCls = Class.forName("android.app.ConfigurationController");
            Class<?> atInternalCls = Class.forName("android.app.ActivityThreadInternal");
            Constructor<?> ctor = cfgCtrlCls.getDeclaredConstructor(atInternalCls);
            ctor.setAccessible(true);
            Object cfgCtrl = ctor.newInstance(activityThread);

            Field f = activityThreadClass.getDeclaredField("mConfigurationController");
            f.setAccessible(true);
            f.set(activityThread, cfgCtrl);
        } catch (Throwable t) {
            Log.w(TAG, "fillConfigurationController skipped: " + t.getMessage());
        }
    }

    private static void fillAppInfo() {
        try {
            Class<?> appBindCls = Class.forName("android.app.ActivityThread$AppBindData");
            Constructor<?> ctor = appBindCls.getDeclaredConstructor();
            ctor.setAccessible(true);
            Object bindData = ctor.newInstance();

            ApplicationInfo appInfo = new ApplicationInfo();
            appInfo.packageName = PACKAGE_NAME;

            Field appInfoField = appBindCls.getDeclaredField("appInfo");
            appInfoField.setAccessible(true);
            appInfoField.set(bindData, appInfo);

            Field boundField = activityThreadClass.getDeclaredField("mBoundApplication");
            boundField.setAccessible(true);
            boundField.set(activityThread, bindData);
        } catch (Throwable t) {
            Log.w(TAG, "fillAppInfo skipped: " + t.getMessage());
        }
    }

    private static Context getSystemContext() {
        try {
            Method m = activityThreadClass.getDeclaredMethod("getSystemContext");
            return (Context) m.invoke(activityThread);
        } catch (Throwable t) {
            throw new IllegalStateException("获取 SystemContext 失败", t);
        }
    }

    private static void fillAppContext(Context ctx) {
        try {
            Application app = Instrumentation.newApplication(Application.class, ctx);
            Field f = activityThreadClass.getDeclaredField("mInitialApplication");
            f.setAccessible(true);
            f.set(activityThread, app);
        } catch (Throwable t) {
            Log.w(TAG, "fillAppContext skipped: " + t.getMessage());
        }
    }

    static Object getSystemServiceBinder(String serviceName) {
        try {
            Class<?> sm = Class.forName("android.os.ServiceManager");
            Method getService = sm.getMethod("getService", String.class);
            return getService.invoke(null, serviceName);
        } catch (Throwable t) {
            return null;
        }
    }

    private static final class FakeContext extends ContextWrapper {
        FakeContext(Context base) {
            super(base);
        }

        @Override
        public String getPackageName() {
            return PACKAGE_NAME;
        }

        @Override
        public String getOpPackageName() {
            return PACKAGE_NAME;
        }

        @TargetApi(Build.VERSION_CODES.S)
        @Override
        public AttributionSource getAttributionSource() {
            AttributionSource.Builder builder = new AttributionSource.Builder(Process.SHELL_UID);
            builder.setPackageName(PACKAGE_NAME);
            return builder.build();
        }

        @SuppressWarnings("unused")
        public int getDeviceId() {
            return 0;
        }

        @Override
        public Context getApplicationContext() {
            return this;
        }

        @Override
        public Context createPackageContext(String packageName, int flags) {
            return this;
        }

        @Override
        public ContentResolver getContentResolver() {
            ContentResolver cr = super.getContentResolver();
            try {
                Field f = ContentResolver.class.getDeclaredField("mPackageName");
                f.setAccessible(true);
                f.set(cr, PACKAGE_NAME);
            } catch (Throwable ignored) {
            }
            return cr;
        }

        @Override
        public Object getSystemService(String name) {
            Object service = super.getSystemService(name);
            if (service == null) {
                return null;
            }
            if (Context.CLIPBOARD_SERVICE.equals(name)
                    || "semclipboard".equals(name)
                    || Context.ACTIVITY_SERVICE.equals(name)
                    || Context.DISPLAY_SERVICE.equals(name)) {
                try {
                    Field field = service.getClass().getDeclaredField("mContext");
                    field.setAccessible(true);
                    field.set(service, this);
                } catch (Throwable ignored) {
                }
            }
            return service;
        }
    }
}
