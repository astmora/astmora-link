package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.app.ActivityOptions;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.os.Bundle;
import android.util.Log;
import android.view.Display;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Shell 应用发现与多屏幕流转管理器：
 * - 枚举可启动应用列表（带 15s 缓存）；
 * - 识别主屏当前前台标准 App，将指定/前台应用启动或迁移至目标 VirtualDisplay；
 * - 独立窗口关闭时仅移除该虚拟屏上的任务，禁止回流到主屏弹出打断手机当前界面。
 */
@SuppressLint("PrivateApi,BlockedPrivateApi,SoonBlockedPrivateApi,DiscouragedPrivateApi,QueryAllPackagesPermission")
public final class ShellAppManager {
    private static final String TAG = "MoraLinkShell";
    private static final long CACHE_TTL_MS = 15_000L;
    private static final int ACTIVITY_TYPE_STANDARD = 1;

    private static volatile long cachedAppsAtMs = 0L;
    private static volatile String cachedAppsJson = null;

    private ShellAppManager() {}

    public static final class AppEntry {
        public final String pkg;
        public final String label;
        public final boolean system;
        public final String component;

        AppEntry(String pkg, String label, boolean system, String component) {
            this.pkg = pkg;
            this.label = label;
            this.system = system;
            this.component = component;
        }
    }

    public static final class TaskSnapshot {
        public final int taskId;
        public final String pkg;
        public final String component;
        public final int displayId;
        public final int activityType;
        public final boolean visible;

        TaskSnapshot(int taskId, String pkg, String component, int displayId, int activityType, boolean visible) {
            this.taskId = taskId;
            this.pkg = pkg;
            this.component = component;
            this.displayId = displayId;
            this.activityType = activityType;
            this.visible = visible;
        }
    }

    public static void invalidateCache() {
        cachedAppsAtMs = 0L;
        cachedAppsJson = null;
    }

    public static String listLaunchableAppsJson(Context ctx) {
        long now = System.currentTimeMillis();
        String cached = cachedAppsJson;
        if (cached != null && (now - cachedAppsAtMs) < CACHE_TTL_MS) {
            return cached;
        }
        List<AppEntry> apps = queryLaunchableApps(ctx);
        StringBuilder sb = new StringBuilder(Math.max(256, apps.size() * 96));
        sb.append("{\"ok\":true,\"apps\":[");
        for (int i = 0; i < apps.size(); i++) {
            AppEntry e = apps.get(i);
            if (i > 0) {
                sb.append(',');
            }
            sb.append("{\"pkg\":\"").append(escapeJson(e.pkg))
                    .append("\",\"label\":\"").append(escapeJson(e.label))
                    .append("\",\"system\":").append(e.system)
                    .append(",\"component\":\"").append(escapeJson(e.component))
                    .append("\"}");
        }
        sb.append("]}");
        String json = sb.toString();
        cachedAppsJson = json;
        cachedAppsAtMs = now;
        return json;
    }

    public static String resolveAppLabel(Context ctx, String pkg) {
        if (pkg == null || pkg.isEmpty()) {
            return "";
        }
        try {
            PackageManager pm = ctx.getPackageManager();
            ApplicationInfo ai = pm.getApplicationInfo(pkg, 0);
            CharSequence cs = ai.loadLabel(pm);
            if (cs != null) {
                String s = cs.toString().trim();
                if (!s.isEmpty()) {
                    return s;
                }
            }
        } catch (Throwable ignored) {
        }
        return pkg;
    }

    /**
     * 按包名或应用显示名解析可启动应用包名（精确包名优先，其次大小写不敏感精确名称，再其次唯一包含匹配）。
     */
    public static String resolvePackageByNameOrLabel(Context ctx, String query) {
        if (query == null) {
            return null;
        }
        String q = query.trim();
        if (q.isEmpty()) {
            return null;
        }
        List<AppEntry> apps = queryLaunchableApps(ctx);
        for (AppEntry e : apps) {
            if (e.pkg.equals(q)) {
                return e.pkg;
            }
        }
        for (AppEntry e : apps) {
            if (e.label.equalsIgnoreCase(q)) {
                return e.pkg;
            }
        }
        String qLow = q.toLowerCase(Locale.ROOT);
        AppEntry partial = null;
        int partialCount = 0;
        for (AppEntry e : apps) {
            if (e.label.toLowerCase(Locale.ROOT).contains(qLow)
                    || e.pkg.toLowerCase(Locale.ROOT).contains(qLow)) {
                partial = e;
                partialCount++;
            }
        }
        if (partialCount == 1 && partial != null) {
            return partial.pkg;
        }
        if (q.contains(".") && !q.contains(" ")) {
            return q;
        }
        return null;
    }

    public static boolean isPackageForegroundOnDefaultDisplay(String pkg) {
        if (pkg == null || pkg.trim().isEmpty()) {
            return false;
        }
        String clean = pkg.trim();
        List<TaskSnapshot> tasks = queryTasks();
        if (!tasks.isEmpty()) {
            for (TaskSnapshot t : tasks) {
                if (t.displayId == Display.DEFAULT_DISPLAY
                        && t.visible
                        && clean.equals(t.pkg)
                        && (t.activityType == 0 || t.activityType == ACTIVITY_TYPE_STANDARD)) {
                    return true;
                }
            }
            return false;
        }
        // 降级读取 dumpsys Display #0 顶层前台 Activity
        CmdResult res = runCommandCapture("dumpsys", "activity", "activities");
        if (res.output == null || res.output.isEmpty()) {
            return false;
        }
        String sec = extractDisplaySection(res.output, Display.DEFAULT_DISPLAY);
        if (sec == null || sec.isEmpty()) {
            return false;
        }
        Pattern resumedPat = Pattern.compile(
                "topResumedActivity=ActivityRecord\\{[^}]*?\\s+([a-zA-Z0-9_\\.]+)/");
        Matcher mr = resumedPat.matcher(sec);
        if (mr.find() && clean.equals(mr.group(1))) {
            return true;
        }
        Pattern visTaskPat = Pattern.compile(
                "\\*\\s+Task\\{[^#]*#[0-9]+\\s+type=standard\\s+A=[0-9]+:([a-zA-Z0-9_\\.]+)[^\\n]*visible=true");
        Matcher mt = visTaskPat.matcher(sec);
        while (mt.find()) {
            if (clean.equals(mt.group(1))) {
                return true;
            }
        }
        return false;
    }

    public static boolean movePackageToDefaultDisplay(String pkg) {
        if (pkg == null || pkg.trim().isEmpty()) {
            return false;
        }
        TaskSnapshot snap = findTaskSnapshot(pkg.trim(), -1);
        if (snap == null || snap.taskId <= 0) {
            return false;
        }
        if (snap.displayId != Display.DEFAULT_DISPLAY) {
            moveTaskToDisplay(snap.taskId, Display.DEFAULT_DISPLAY);
        }
        focusAndResumeTaskOnDisplay(snap.taskId, Display.DEFAULT_DISPLAY);
        return true;
    }

    public static TaskSnapshot findTopForegroundTaskOnDefaultDisplay(Context ctx) {
        Set<String> launchers = findHomeLaunchers(ctx);
        List<TaskSnapshot> tasks = queryTasks();
        TaskSnapshot fallback = null;
        for (TaskSnapshot t : tasks) {
            if (t.displayId != Display.DEFAULT_DISPLAY || t.pkg.isEmpty()) {
                continue;
            }
            if (launchers.contains(t.pkg) || "ai.astmora.moralink".equals(t.pkg) || "com.android.shell".equals(t.pkg)) {
                continue;
            }
            if (t.activityType != 0 && t.activityType != ACTIVITY_TYPE_STANDARD) {
                continue;
            }
            if (t.visible) {
                return t;
            }
            if (fallback == null) {
                fallback = t;
            }
        }

        TaskSnapshot dumped = parseTopTaskFromDumpsys(Display.DEFAULT_DISPLAY, launchers);
        return dumped != null ? dumped : fallback;
    }

    public static String launchOrMoveAppToDisplay(
            Context ctx, String pkg, int preferredTaskId, int targetDisplayId) {
        if (pkg == null || pkg.trim().isEmpty()) {
            return "应用包名为空";
        }
        String cleanPkg = pkg.trim();
        TaskSnapshot existing = findTaskSnapshot(cleanPkg, preferredTaskId);
        if (existing != null && existing.taskId > 0) {
            if (existing.displayId != targetDisplayId) {
                moveTaskToDisplay(existing.taskId, targetDisplayId);
            }
            focusAndResumeTaskOnDisplay(existing.taskId, targetDisplayId);
            for (int i = 0; i < 4; i++) {
                if (isPackageOnDisplay(cleanPkg, targetDisplayId)) {
                    return null;
                }
                sleepQuietly(45L);
            }
        }

        String component = resolveLaunchComponent(ctx, cleanPkg);
        List<String> argv = new ArrayList<>();
        Collections.addAll(
                argv,
                "cmd", "activity", "start-activity",
                "--display", Integer.toString(targetDisplayId),
                "--windowingMode", "1",
                "-W",
                "-a", Intent.ACTION_MAIN,
                "-c", Intent.CATEGORY_LAUNCHER);
        if (existing != null) {
            argv.add("--activity-reorder-to-front");
        }
        if (component != null && !component.isEmpty()) {
            argv.add("-n");
            argv.add(component);
        } else {
            argv.add(cleanPkg);
        }
        CmdResult res = runCommandCapture(argv.toArray(new String[0]));

        TaskSnapshot post = findTaskSnapshot(cleanPkg, -1);
        if (post != null && post.taskId > 0 && post.displayId != targetDisplayId) {
            moveTaskToDisplay(post.taskId, targetDisplayId);
            focusAndResumeTaskOnDisplay(post.taskId, targetDisplayId);
            for (int i = 0; i < 4; i++) {
                if (isPackageOnDisplay(cleanPkg, targetDisplayId)) {
                    break;
                }
                sleepQuietly(60L);
            }
        }
        if (res.code != 0 && !isPackageOnDisplay(cleanPkg, targetDisplayId)) {
            return "在虚拟屏启动应用 " + cleanPkg + " 失败: " + res.output;
        }
        return null;
    }

    public static void ensurePackageOnDisplay(
            @SuppressWarnings("unused") Context ctx, String pkg, int targetDisplayId) {
        if (pkg == null || pkg.isEmpty() || targetDisplayId <= Display.DEFAULT_DISPLAY) {
            return;
        }
        if (isPackageOnDisplay(pkg, targetDisplayId)) {
            return;
        }
        TaskSnapshot snap = findTaskSnapshot(pkg, -1);
        if (snap != null && snap.taskId > 0 && snap.displayId != targetDisplayId) {
            moveTaskToDisplay(snap.taskId, targetDisplayId);
            focusAndResumeTaskOnDisplay(snap.taskId, targetDisplayId);
        }
    }

    public static void removeTasksOnDisplay(int virtualDisplayId) {
        if (virtualDisplayId <= Display.DEFAULT_DISPLAY) {
            return;
        }
        List<TaskSnapshot> tasks = queryTasks();
        Set<Integer> removedIds = new HashSet<>();
        for (TaskSnapshot t : tasks) {
            if (t.displayId == virtualDisplayId && t.taskId > 0 && removedIds.add(t.taskId)) {
                removeTaskById(t.taskId);
            }
        }
        for (int tid : parseTaskIdsOnDisplayFromDumpsys(virtualDisplayId)) {
            if (tid > 0 && removedIds.add(tid)) {
                removeTaskById(tid);
            }
        }
    }

    private static boolean removeTaskById(int taskId) {
        if (taskId <= 0) {
            return false;
        }
        try {
            Object atm = getActivityTaskManagerService();
            if (atm != null) {
                try {
                    Object res = atm.getClass().getMethod("removeTask", int.class).invoke(atm, taskId);
                    if (!(res instanceof Boolean) || (Boolean) res) {
                        return true;
                    }
                } catch (NoSuchMethodException ignored) {
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "ActivityTaskManager.removeTask(" + taskId + ") 失败: " + t.getMessage());
        }
        CmdResult res = runCommandCapture("cmd", "activity", "stack", "remove", Integer.toString(taskId));
        return res.code == 0;
    }

    public static int findTaskIdByPackage(String pkg) {
        TaskSnapshot t = findTaskSnapshot(pkg, -1);
        return t != null ? t.taskId : -1;
    }

    private static TaskSnapshot findTaskSnapshot(String pkg, int preferredTaskId) {
        TaskSnapshot fromAtm = findTaskInList(queryTasks(), pkg, preferredTaskId);
        if (fromAtm != null) {
            return fromAtm;
        }
        // Android 16/17 上 ActivityTaskManager.getTasks() 可能遗漏主屏后台任务栈，降级解析 dumpsys
        return findTaskInList(parseAllTasksFromDumpsys(), pkg, preferredTaskId);
    }

    private static TaskSnapshot findTaskInList(
            List<TaskSnapshot> tasks, String pkg, int preferredTaskId) {
        if (tasks == null || tasks.isEmpty()) {
            return null;
        }
        if (preferredTaskId > 0) {
            for (TaskSnapshot t : tasks) {
                if (t.taskId == preferredTaskId
                        && (pkg == null || pkg.isEmpty() || pkg.equals(t.pkg))) {
                    return t;
                }
            }
        }
        if (pkg == null || pkg.isEmpty()) {
            return null;
        }
        TaskSnapshot fallback = null;
        for (TaskSnapshot t : tasks) {
            if (pkg.equals(t.pkg) && t.taskId > 0) {
                if (t.visible) {
                    return t;
                }
                if (fallback == null) {
                    fallback = t;
                }
            }
        }
        return fallback;
    }

    private static boolean isPackageOnDisplay(String pkg, int displayId) {
        for (TaskSnapshot t : queryTasks()) {
            if (t.displayId == displayId && pkg.equals(t.pkg) && t.taskId > 0) {
                return true;
            }
        }
        for (TaskSnapshot t : parseAllTasksFromDumpsys()) {
            if (t.displayId == displayId && pkg.equals(t.pkg) && t.taskId > 0) {
                return true;
            }
        }
        return false;
    }

    private static boolean isTaskOnDisplay(int taskId, int displayId) {
        if (taskId <= 0) {
            return false;
        }
        for (TaskSnapshot t : queryTasks()) {
            if (t.taskId == taskId && t.displayId == displayId) {
                return true;
            }
        }
        for (TaskSnapshot t : parseAllTasksFromDumpsys()) {
            if (t.taskId == taskId && t.displayId == displayId) {
                return true;
            }
        }
        return false;
    }

    private static List<AppEntry> queryLaunchableApps(Context ctx) {
        Map<String, AppEntry> byPkg = new HashMap<>();
        try {
            PackageManager pm = ctx.getPackageManager();
            Intent main = new Intent(Intent.ACTION_MAIN);
            main.addCategory(Intent.CATEGORY_LAUNCHER);
            List<ResolveInfo> resolved = pm.queryIntentActivities(main, 0);
            if (resolved != null) {
                for (ResolveInfo ri : resolved) {
                    ActivityInfo ai = ri.activityInfo;
                    if (ai == null || ai.packageName == null) {
                        continue;
                    }
                    String pkg = ai.packageName.trim();
                    if (pkg.isEmpty() || "ai.astmora.moralink".equals(pkg) || "com.android.shell".equals(pkg)) {
                        continue;
                    }
                    if (byPkg.containsKey(pkg)) {
                        continue;
                    }
                    boolean sys = ai.applicationInfo != null
                            && (ai.applicationInfo.flags & (ApplicationInfo.FLAG_SYSTEM | ApplicationInfo.FLAG_UPDATED_SYSTEM_APP)) != 0;
                    String label = "";
                    try {
                        CharSequence cs = ri.loadLabel(pm);
                        if (cs != null) {
                            label = cs.toString().trim();
                        }
                    } catch (Throwable ignored) {
                    }
                    if (label.isEmpty() && ai.applicationInfo != null) {
                        try {
                            CharSequence cs = ai.applicationInfo.loadLabel(pm);
                            if (cs != null) {
                                label = cs.toString().trim();
                            }
                        } catch (Throwable ignored) {
                        }
                    }
                    if (label.isEmpty()) {
                        label = pkg;
                    }
                    String comp = new ComponentName(pkg, ai.name).flattenToShortString();
                    byPkg.put(pkg, new AppEntry(pkg, label, sys, comp));
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "PackageManager.queryIntentActivities 失败，尝试 cmd 兜底: " + t.getMessage());
        }

        if (byPkg.isEmpty()) {
            CmdResult res = runCommandCapture(
                    "cmd", "package", "query-activities", "--brief",
                    "-a", Intent.ACTION_MAIN, "-c", Intent.CATEGORY_LAUNCHER);
            if (res.code == 0 && res.output != null) {
                for (String rawLine : res.output.split("\n")) {
                    String line = rawLine.trim();
                    int slash = line.indexOf('/');
                    if (slash <= 0 || line.contains(" ")) {
                        continue;
                    }
                    String pkg = line.substring(0, slash);
                    if ("ai.astmora.moralink".equals(pkg) || "com.android.shell".equals(pkg)) {
                        continue;
                    }
                    if (!byPkg.containsKey(pkg)) {
                        byPkg.put(pkg, new AppEntry(pkg, resolveAppLabel(ctx, pkg), false, line));
                    }
                }
            }
        }

        List<AppEntry> list = new ArrayList<>(byPkg.values());
        Collections.sort(list, (a, b) -> {
            int c = Boolean.compare(a.system, b.system);
            if (c != 0) {
                return c;
            }
            c = a.label.toLowerCase(Locale.ROOT).compareTo(b.label.toLowerCase(Locale.ROOT));
            if (c != 0) {
                return c;
            }
            return a.pkg.compareTo(b.pkg);
        });
        return list;
    }

    private static String resolveLaunchComponent(Context ctx, String pkg) {
        try {
            PackageManager pm = ctx.getPackageManager();
            Intent main = new Intent(Intent.ACTION_MAIN);
            main.addCategory(Intent.CATEGORY_LAUNCHER);
            main.setPackage(pkg);
            List<ResolveInfo> list = pm.queryIntentActivities(main, 0);
            if (list != null && !list.isEmpty() && list.get(0).activityInfo != null) {
                ActivityInfo ai = list.get(0).activityInfo;
                return new ComponentName(ai.packageName, ai.name).flattenToShortString();
            }
        } catch (Throwable ignored) {
        }
        CmdResult res = runCommandCapture(
                "cmd", "package", "resolve-activity", "--brief",
                "-a", Intent.ACTION_MAIN, "-c", Intent.CATEGORY_LAUNCHER, pkg);
        if (res.code == 0 && res.output != null) {
            for (String rawLine : res.output.split("\n")) {
                String line = rawLine.trim();
                if (line.startsWith(pkg + "/") && !line.contains(" ")) {
                    return line;
                }
            }
        }
        return null;
    }

    private static Set<String> findHomeLaunchers(Context ctx) {
        Set<String> set = new HashSet<>();
        set.add("com.miui.home");
        set.add("com.android.launcher");
        set.add("com.android.launcher3");
        set.add("com.oppo.launcher");
        set.add("com.coloros.launcher");
        set.add("com.oplus.launcher");
        set.add("com.google.android.apps.nexuslauncher");
        try {
            PackageManager pm = ctx.getPackageManager();
            Intent home = new Intent(Intent.ACTION_MAIN);
            home.addCategory(Intent.CATEGORY_HOME);
            List<ResolveInfo> list = pm.queryIntentActivities(home, 0);
            if (list != null) {
                for (ResolveInfo ri : list) {
                    if (ri.activityInfo != null && ri.activityInfo.packageName != null) {
                        set.add(ri.activityInfo.packageName);
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        return set;
    }

    private static Object getActivityTaskManagerService() {
        try {
            Class<?> cls = Class.forName("android.app.ActivityTaskManager");
            return cls.getMethod("getService").invoke(null);
        } catch (Throwable ignored) {
        }
        try {
            Object binder = ShellWorkarounds.getSystemServiceBinder("activity_task");
            if (binder != null) {
                Class<?> stub = Class.forName("android.app.IActivityTaskManager$Stub");
                return stub.getMethod("asInterface", android.os.IBinder.class).invoke(null, binder);
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    @SuppressWarnings("unchecked")
    private static List<TaskSnapshot> queryTasks() {
        List<TaskSnapshot> out = new ArrayList<>();
        try {
            Object atm = getActivityTaskManagerService();
            if (atm == null) {
                return out;
            }
            List<?> raw = null;
            try {
                Method m = atm.getClass().getMethod("getTasks", int.class);
                raw = (List<?>) m.invoke(atm, 24);
            } catch (NoSuchMethodException e1) {
                try {
                    Method m = atm.getClass().getMethod(
                            "getTasks", int.class, boolean.class, boolean.class, int.class);
                    raw = (List<?>) m.invoke(atm, 24, false, false, -1);
                } catch (NoSuchMethodException ignored) {
                }
            }
            if (raw == null) {
                return out;
            }
            for (Object info : raw) {
                if (info == null) {
                    continue;
                }
                int taskId = readIntFieldOrMethod(info, "taskId", "id", -1);
                int displayId = readDisplayId(info);
                boolean visible = readBoolFieldOrMethod(info, "isVisible", "visible", false);
                int activityType = readActivityType(info);
                ComponentName top = readComponentField(info, "topActivity");
                if (top == null) {
                    top = readComponentField(info, "baseActivity");
                }
                String pkg = top != null ? top.getPackageName() : "";
                String comp = top != null ? top.flattenToShortString() : "";
                out.add(new TaskSnapshot(taskId, pkg, comp, displayId, activityType, visible));
            }
        } catch (Throwable t) {
            Log.w(TAG, "ActivityTaskManager.getTasks 失败: " + t.getMessage());
        }
        return out;
    }

    private static boolean moveTaskToDisplay(int taskId, int targetDisplayId) {
        if (taskId <= 0) {
            return false;
        }
        boolean invoked = false;
        try {
            Object atm = getActivityTaskManagerService();
            if (atm != null) {
                try {
                    atm.getClass().getMethod("moveRootTaskToDisplay", int.class, int.class)
                            .invoke(atm, taskId, targetDisplayId);
                    invoked = true;
                } catch (NoSuchMethodException e1) {
                    try {
                        atm.getClass().getMethod("moveStackToDisplay", int.class, int.class)
                                .invoke(atm, taskId, targetDisplayId);
                        invoked = true;
                    } catch (NoSuchMethodException ignored) {
                    }
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "moveRootTaskToDisplay(" + taskId + " -> " + targetDisplayId + ") 失败: " + t.getMessage());
        }
        if (invoked) {
            sleepQuietly(40L);
            if (isTaskOnDisplay(taskId, targetDisplayId)) {
                return true;
            }
        }
        CmdResult res = runCommandCapture(
                "cmd", "activity", "display", "move-stack",
                Integer.toString(taskId), Integer.toString(targetDisplayId));
        return res.code == 0 || isTaskOnDisplay(taskId, targetDisplayId);
    }

    private static void focusAndResumeTaskOnDisplay(int taskId, int targetDisplayId) {
        if (taskId <= 0) {
            return;
        }
        try {
            Object atm = getActivityTaskManagerService();
            if (atm == null) {
                return;
            }
            Bundle opts = ActivityOptions.makeBasic()
                    .setLaunchDisplayId(targetDisplayId)
                    .toBundle();
            try {
                atm.getClass().getMethod("startActivityFromRecents", int.class, Bundle.class)
                        .invoke(atm, taskId, opts);
            } catch (Throwable ignored) {
            }
            try {
                atm.getClass().getMethod("setFocusedRootTask", int.class)
                        .invoke(atm, taskId);
            } catch (Throwable ignored) {
            }
        } catch (Throwable ignored) {
        }
    }

    private static Field findField(Class<?> cls, String name) {
        if (cls == null || name == null) {
            return null;
        }
        for (Class<?> c = cls; c != null && c != Object.class; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f;
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static int readIntFieldOrMethod(Object obj, String f1, String f2, int fallback) {
        Class<?> c = obj.getClass();
        for (String name : new String[] { f1, f2 }) {
            Field f = findField(c, name);
            if (f != null) {
                try {
                    return f.getInt(obj);
                } catch (Throwable ignored) {
                }
            }
        }
        return fallback;
    }

    private static int readDisplayId(Object info) {
        Field f = findField(info.getClass(), "displayId");
        if (f != null) {
            try {
                return f.getInt(info);
            } catch (Throwable ignored) {
            }
        }
        try {
            Object res = info.getClass().getMethod("getDisplayId").invoke(info);
            if (res instanceof Integer) {
                return (Integer) res;
            }
        } catch (Throwable ignored) {
        }
        return Display.DEFAULT_DISPLAY;
    }

    private static boolean readBoolFieldOrMethod(Object info, String mName, String fName, boolean fallback) {
        Class<?> c = info.getClass();
        try {
            Object v = c.getMethod(mName).invoke(info);
            if (v instanceof Boolean) {
                return (Boolean) v;
            }
        } catch (Throwable ignored) {
        }
        for (String fn : new String[] { mName, fName }) {
            Field f = findField(c, fn);
            if (f != null) {
                try {
                    return f.getBoolean(info);
                } catch (Throwable ignored) {
                }
            }
        }
        return fallback;
    }

    private static int readActivityType(Object info) {
        try {
            Field cfgField = findField(info.getClass(), "configuration");
            Object cfg = cfgField != null ? cfgField.get(info) : null;
            if (cfg != null) {
                Field winCfgField = findField(cfg.getClass(), "windowConfiguration");
                Object winCfg = winCfgField != null ? winCfgField.get(cfg) : null;
                if (winCfg != null) {
                    Object res = winCfg.getClass().getMethod("getActivityType").invoke(winCfg);
                    if (res instanceof Integer) {
                        return (Integer) res;
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        try {
            Field f = findField(info.getClass(), "topActivityType");
            Object topType = f != null ? f.get(info) : null;
            if (topType instanceof Integer) {
                return (Integer) topType;
            }
        } catch (Throwable ignored) {
        }
        return ACTIVITY_TYPE_STANDARD;
    }

    private static ComponentName readComponentField(Object info, String name) {
        try {
            Field f = findField(info.getClass(), name);
            Object v = f != null ? f.get(info) : null;
            if (v instanceof ComponentName) {
                return (ComponentName) v;
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    private static void sleepQuietly(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    private static TaskSnapshot parseTopTaskFromDumpsys(int targetDisplayId, Set<String> launchers) {
        CmdResult res = runCommandCapture("dumpsys", "activity", "activities");
        if (res.output == null || res.output.isEmpty()) {
            return null;
        }
        String section = extractDisplaySection(res.output, targetDisplayId);
        if (section == null || section.isEmpty()) {
            return null;
        }
        Pattern resumedPat = Pattern.compile("topResumedActivity=ActivityRecord\\{[^}]*?\\s+([a-zA-Z0-9_\\.]+/[a-zA-Z0-9_\\.\\$]+)\\s+t([0-9]+)");
        Matcher mr = resumedPat.matcher(section);
        if (mr.find()) {
            String comp = mr.group(1);
            int tid = Integer.parseInt(mr.group(2));
            String pkg = comp.substring(0, comp.indexOf('/'));
            if (!launchers.contains(pkg) && !"ai.astmora.moralink".equals(pkg) && !"com.android.shell".equals(pkg)) {
                return new TaskSnapshot(tid, pkg, comp, targetDisplayId, ACTIVITY_TYPE_STANDARD, true);
            }
        }
        Pattern taskPat = Pattern.compile("\\*\\s+Task\\{[^#]*#([0-9]+)\\s+type=standard\\s+A=[0-9]+:([a-zA-Z0-9_\\.]+)[^\\n]*visible=true");
        Matcher mt = taskPat.matcher(section);
        if (mt.find()) {
            int tid = Integer.parseInt(mt.group(1));
            String pkg = mt.group(2);
            if (!launchers.contains(pkg) && !"ai.astmora.moralink".equals(pkg) && !"com.android.shell".equals(pkg)) {
                return new TaskSnapshot(tid, pkg, "", targetDisplayId, ACTIVITY_TYPE_STANDARD, true);
            }
        }
        return null;
    }

    private static List<TaskSnapshot> parseAllTasksFromDumpsys() {
        List<TaskSnapshot> out = new ArrayList<>();
        CmdResult res = runCommandCapture("dumpsys", "activity", "activities");
        if (res.output == null || res.output.isEmpty()) {
            return out;
        }
        int curDisplayId = -1;
        Pattern dispPat = Pattern.compile("^Display #([0-9]+)\\b");
        Pattern taskPat = Pattern.compile(
                "^\\s{2,4}\\*\\s+Task\\{[^#]*#([0-9]+)\\s+type=([a-zA-Z0-9_-]+)\\s+(?:A=[0-9]+:|I=)([a-zA-Z0-9_\\.]+)(?:/[^\\s]+)?[^\\n]*visible=(true|false)");
        for (String line : res.output.split("\n")) {
            String trimmed = line.trim();
            if (trimmed.startsWith("Display #")) {
                Matcher dm = dispPat.matcher(trimmed);
                if (dm.find()) {
                    try {
                        curDisplayId = Integer.parseInt(dm.group(1));
                    } catch (NumberFormatException ignored) {
                        curDisplayId = -1;
                    }
                }
                continue;
            }
            if (curDisplayId < 0) {
                continue;
            }
            if (trimmed.startsWith("ResumedActivity:")
                    || trimmed.startsWith("mFocusedApp=")
                    || trimmed.startsWith("topDisplayFocusedRootTask=")
                    || trimmed.startsWith("ActivityTaskSupervisor")
                    || trimmed.startsWith("Recent tasks")
                    || trimmed.startsWith("TaskOrganizerController")) {
                curDisplayId = -1;
                continue;
            }
            Matcher tm = taskPat.matcher(line);
            if (tm.find()) {
                try {
                    int tid = Integer.parseInt(tm.group(1));
                    String typeStr = tm.group(2);
                    String pkg = tm.group(3);
                    boolean vis = "true".equals(tm.group(4));
                    int actType = "standard".equals(typeStr) ? ACTIVITY_TYPE_STANDARD : 0;
                    out.add(new TaskSnapshot(tid, pkg, "", curDisplayId, actType, vis));
                } catch (NumberFormatException ignored) {
                }
            }
        }
        return out;
    }

    private static List<Integer> parseTaskIdsOnDisplayFromDumpsys(int targetDisplayId) {
        List<Integer> ids = new ArrayList<>();
        CmdResult res = runCommandCapture("dumpsys", "activity", "activities");
        if (res.output == null || res.output.isEmpty()) {
            return ids;
        }
        String section = extractDisplaySection(res.output, targetDisplayId);
        if (section == null || section.isEmpty()) {
            return ids;
        }
        Matcher m = Pattern.compile(
                        "^\\s{2,4}\\*\\s+Task\\{[^#]*#([0-9]+)\\s+type=",
                        Pattern.MULTILINE)
                .matcher(section);
        while (m.find()) {
            try {
                ids.add(Integer.parseInt(m.group(1)));
            } catch (NumberFormatException ignored) {
            }
        }
        return ids;
    }

    public static final int ORIENTATION_LOCK_NONE = 0;
    public static final int ORIENTATION_LOCK_PORTRAIT = 1;
    public static final int ORIENTATION_LOCK_LANDSCAPE = 2;

    /**
     * 查询指定虚拟屏栈顶 Activity 是否声明了固定方向锁定（竖屏/横屏），
     * 用于自动重排分辨率时避免触发 Android WindowManager 黑边（Letterbox）。
     */
    public static int queryTopActivityOrientationLock(int displayId) {
        if (displayId <= Display.DEFAULT_DISPLAY) {
            return ORIENTATION_LOCK_NONE;
        }
        CmdResult res = runCommandCapture("dumpsys", "activity", "activities");
        if (res.output == null || res.output.isEmpty()) {
            return ORIENTATION_LOCK_NONE;
        }
        String section = extractDisplaySection(res.output, displayId);
        if (section == null || section.isEmpty()) {
            return ORIENTATION_LOCK_NONE;
        }
        boolean inTopActivity = false;
        String overrideOri = null;
        String requestedOri = null;
        for (String line : section.split("\n")) {
            String trimmed = line.trim();
            if (trimmed.startsWith("* Hist  #0:")) {
                inTopActivity = true;
                continue;
            }
            if (inTopActivity && trimmed.startsWith("* Hist  #")) {
                break;
            }
            if (!inTopActivity) {
                continue;
            }
            if (trimmed.startsWith("overrideOrientation=")) {
                overrideOri = trimmed.substring("overrideOrientation=".length()).trim();
            } else if (trimmed.startsWith("requestedOrientation=")) {
                requestedOri = trimmed.substring("requestedOrientation=".length()).trim();
            }
        }
        int lock = parseOrientationLockValue(overrideOri);
        if (lock != ORIENTATION_LOCK_NONE) {
            return lock;
        }
        return parseOrientationLockValue(requestedOri);
    }

    private static int parseOrientationLockValue(String val) {
        if (val == null || val.isEmpty()) {
            return ORIENTATION_LOCK_NONE;
        }
        String upper = val.toUpperCase(Locale.US);
        if (upper.contains("PORTRAIT")) {
            return ORIENTATION_LOCK_PORTRAIT;
        }
        if (upper.contains("LANDSCAPE")) {
            return ORIENTATION_LOCK_LANDSCAPE;
        }
        return ORIENTATION_LOCK_NONE;
    }

    private static String extractDisplaySection(String dump, int displayId) {
        if (dump == null || dump.isEmpty()) {
            return null;
        }
        String marker = "Display #" + displayId + " ";
        StringBuilder sb = null;
        for (String line : dump.split("\n")) {
            String trimmed = line.trim();
            if (sb == null) {
                if (trimmed.startsWith(marker)) {
                    sb = new StringBuilder();
                    sb.append(line).append('\n');
                }
                continue;
            }
            if (trimmed.startsWith("Display #")
                    || trimmed.startsWith("ResumedActivity:")
                    || trimmed.startsWith("mFocusedApp=")
                    || trimmed.startsWith("topDisplayFocusedRootTask=")
                    || trimmed.startsWith("ActivityTaskSupervisor")
                    || trimmed.startsWith("Recent tasks")
                    || trimmed.startsWith("TaskOrganizerController")
                    || line.startsWith("      * Task{")) {
                break;
            }
            sb.append(line).append('\n');
        }
        return sb != null ? sb.toString() : null;
    }

    public static String escapeJson(String s) {
        if (s == null) {
            return "";
        }
        StringBuilder sb = new StringBuilder(s.length() + 8);
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"':
                    sb.append("\\\"");
                    break;
                case '\\':
                    sb.append("\\\\");
                    break;
                case '\b':
                    sb.append("\\b");
                    break;
                case '\f':
                    sb.append("\\f");
                    break;
                case '\n':
                    sb.append("\\n");
                    break;
                case '\r':
                    sb.append("\\r");
                    break;
                case '\t':
                    sb.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        sb.append(String.format(Locale.US, "\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
                    break;
            }
        }
        return sb.toString();
    }

    private static final class CmdResult {
        final int code;
        final String output;

        CmdResult(int code, String output) {
            this.code = code;
            this.output = output;
        }
    }

    private static CmdResult runCommandCapture(String... argv) {
        Process p = null;
        try {
            p = new ProcessBuilder(argv).redirectErrorStream(true).start();
            StringBuilder sb = new StringBuilder();
            try (BufferedReader br = new BufferedReader(
                    new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = br.readLine()) != null) {
                    if (sb.length() > 0) {
                        sb.append('\n');
                    }
                    sb.append(line);
                }
            }
            int code = p.waitFor();
            return new CmdResult(code, sb.toString());
        } catch (Throwable t) {
            return new CmdResult(-1, t.getMessage() != null ? t.getMessage() : "exec error");
        } finally {
            if (p != null) {
                p.destroy();
            }
        }
    }
}
